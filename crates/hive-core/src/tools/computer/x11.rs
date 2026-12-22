//! X11 backend: screenshots with `GetImage` and input with the XTEST extension.
//!
//! This sees and drives the X server it connects to. Under a Wayland session that is XWayland,
//! which only holds the X11 applications, so Wayland sessions use the portal backend instead.
//!
//! The pointer space is the root window, which spans every monitor; the monitors come from RandR
//! (`GetMonitors`), and a server without RandR is one monitor covering the root. X11 coordinates
//! are physical pixels, so a monitor's pixel size is its size.
use super::{Button, ComputerPolicy, Monitor, Shot, encode_png, keys};
use crate::{Error, Result};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        screensaver::ConnectionExt as _,
        xproto::{self, ConnectionExt as _, ImageFormat, ImageOrder},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

fn err(error: impl std::fmt::Display) -> Error {
    Error::State(format!("x11: {error}"))
}

struct Keymap {
    first: u8,
    per: usize,
    syms: Vec<u32>,
}

pub(crate) struct X11 {
    conn: Arc<RustConnection>,
    root: u32,
    keymap: Mutex<Keymap>,
    /// Shift keycodes pressed on behalf of a key that needed them: (keysym, shift keycode).
    shifted: Mutex<Vec<(u32, u8)>>,
}

impl X11 {
    pub(super) fn connect(policy: &ComputerPolicy) -> Result<Self> {
        let (conn, screen) = RustConnection::connect(policy.display.as_deref()).map_err(err)?;
        let root = conn.setup().roots[screen].root;
        conn.xtest_get_version(2, 2)
            .map_err(err)?
            .reply()
            .map_err(|_| err("the server has no XTEST extension, so it cannot be driven"))?;
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let map = conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        Ok(Self {
            conn: Arc::new(conn),
            root,
            keymap: Mutex::new(Keymap {
                first: min,
                per: usize::from(map.keysyms_per_keycode),
                syms: map.keysyms,
            }),
            shifted: Mutex::default(),
        })
    }

    fn root_size(&self) -> Result<(u32, u32)> {
        let geometry = self
            .conn
            .get_geometry(self.root)
            .map_err(err)?
            .reply()
            .map_err(err)?;
        Ok((u32::from(geometry.width), u32::from(geometry.height)))
    }

    /// From the MIT-SCREEN-SAVER extension; `None` on a server without it.
    pub(super) fn idle_ms(&self) -> Option<u64> {
        let info = self
            .conn
            .screensaver_query_info(self.root)
            .ok()?
            .reply()
            .ok()?;
        Some(u64::from(info.ms_since_user_input))
    }

    pub(super) async fn monitors(&self) -> Result<Vec<Monitor>> {
        let root = self.root_size()?;
        let whole = || Monitor {
            id: "screen".into(),
            name: "Pantalla".into(),
            x: 0,
            y: 0,
            width: root.0,
            height: root.1,
            pixel_width: root.0,
            pixel_height: root.1,
            primary: true,
        };
        // No RandR (some nested or virtual servers): the root is the one monitor.
        let Ok(reply) = self
            .conn
            .randr_get_monitors(self.root, true)
            .map_err(err)
            .and_then(|cookie| cookie.reply().map_err(err))
        else {
            return Ok(vec![whole()]);
        };
        let mut monitors = Vec::new();
        for info in reply.monitors {
            let name = self
                .conn
                .get_atom_name(info.name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                .unwrap_or_else(|| format!("monitor-{}", monitors.len()));
            let (x, y) = (info.x.max(0) as u32, info.y.max(0) as u32);
            // Clip to the root, which is all XTEST and GetImage can reach.
            let width = u32::from(info.width).min(root.0.saturating_sub(x));
            let height = u32::from(info.height).min(root.1.saturating_sub(y));
            if width == 0 || height == 0 {
                continue;
            }
            monitors.push(Monitor {
                id: name.clone(),
                name,
                x,
                y,
                width,
                height,
                pixel_width: width,
                pixel_height: height,
                primary: info.primary,
            });
        }
        if monitors.is_empty() {
            monitors.push(whole());
        }
        Ok(monitors)
    }

    pub(super) async fn capture(&self, monitor: &Monitor) -> Result<Shot> {
        let conn = self.conn.clone();
        let root = self.root;
        let to16 = |v: u32| i16::try_from(v).map_err(|_| err("monitor outside the X11 range"));
        let (x, y) = (to16(monitor.x)?, to16(monitor.y)?);
        let (w, h) = (
            u16::try_from(monitor.width).map_err(|_| err("monitor too large"))?,
            u16::try_from(monitor.height).map_err(|_| err("monitor too large"))?,
        );
        tokio::task::spawn_blocking(move || -> Result<Shot> {
            let image = conn
                .get_image(ImageFormat::Z_PIXMAP, root, x, y, w, h, !0)
                .map_err(err)?
                .reply()
                .map_err(|e| {
                    // XWayland keeps no picture of the desktop: its root cannot be read.
                    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                        err("this is a Wayland session, where X11 (XWayland) cannot capture the screen; use the portal backend (or auto)")
                    } else {
                        err(e)
                    }
                })?;
            let setup = conn.setup();
            let bits = setup
                .pixmap_formats
                .iter()
                .find(|f| f.depth == image.depth)
                .map_or(0, |f| f.bits_per_pixel);
            if bits != 32 || setup.image_byte_order != ImageOrder::LSB_FIRST {
                return Err(err(format!(
                    "unsupported pixel format ({bits} bits per pixel)"
                )));
            }
            let (w, h) = (usize::from(w), usize::from(h));
            if image.data.len() < w * h * 4 {
                return Err(err("short image"));
            }
            let mut rgb = Vec::with_capacity(w * h * 3);
            for pixel in image.data.as_chunks::<4>().0.iter().take(w * h) {
                rgb.extend([pixel[2], pixel[1], pixel[0]]);
            }
            Ok(Shot {
                png: encode_png(&rgb, w as u32, h as u32)?,
            })
        })
        .await
        .map_err(|_| err("screenshot task failed"))?
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.conn
            .xtest_fake_input(kind, detail, 0, self.root, x, y, 0)
            .map_err(err)?;
        self.conn.flush().map_err(err)
    }

    pub(super) async fn motion(&self, x: u32, y: u32) -> Result<()> {
        self.fake(
            xproto::MOTION_NOTIFY_EVENT,
            0,
            x.min(32767) as i16,
            y.min(32767) as i16,
        )
    }

    pub(super) async fn button(&self, button: Button, down: bool) -> Result<()> {
        let detail = match button {
            Button::Left => 1,
            Button::Middle => 2,
            Button::Right => 3,
        };
        self.fake(
            if down {
                xproto::BUTTON_PRESS_EVENT
            } else {
                xproto::BUTTON_RELEASE_EVENT
            },
            detail,
            0,
            0,
        )
    }

    pub(super) async fn scroll(&self, dx: i32, dy: i32) -> Result<()> {
        for (amount, negative, positive) in [(dy, 4u8, 5u8), (dx, 6, 7)] {
            let button = if amount < 0 { negative } else { positive };
            for _ in 0..amount.unsigned_abs() {
                self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
                self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0)?;
            }
        }
        Ok(())
    }

    /// `(keycode, needs_shift)` for a keysym from the current keymap, if any key produces it.
    fn lookup(&self, keysym: u32) -> Option<(u8, bool)> {
        let map = self.keymap.lock().ok()?;
        for (index, row) in map.syms.chunks(map.per.max(1)).enumerate() {
            let code = map.first.checked_add(u8::try_from(index).ok()?)?;
            if row.first() == Some(&keysym) {
                return Some((code, false));
            }
            if row.get(1) == Some(&keysym) {
                return Some((code, true));
            }
        }
        None
    }

    pub(super) async fn key(&self, keysym: u32, down: bool) -> Result<()> {
        let (code, shift) = match self.lookup(keysym) {
            Some(found) => found,
            None => (self.remap_spare(keysym).await?, false),
        };
        if down {
            if shift {
                let (shift_code, _) = self
                    .lookup(keys::SHIFT_L)
                    .ok_or_else(|| err("no Shift key in the keymap"))?;
                self.fake(xproto::KEY_PRESS_EVENT, shift_code, 0, 0)?;
                self.shifted
                    .lock()
                    .map_err(|_| err("state poisoned"))?
                    .push((keysym, shift_code));
            }
            self.fake(xproto::KEY_PRESS_EVENT, code, 0, 0)
        } else {
            self.fake(xproto::KEY_RELEASE_EVENT, code, 0, 0)?;
            let released = {
                let mut shifted = self.shifted.lock().map_err(|_| err("state poisoned"))?;
                shifted
                    .iter()
                    .position(|(sym, _)| *sym == keysym)
                    .map(|i| shifted.remove(i))
            };
            if let Some((_, shift_code)) = released {
                self.fake(xproto::KEY_RELEASE_EVENT, shift_code, 0, 0)?;
            }
            Ok(())
        }
    }

    /// A keysym no key produces (an emoji, an accent the layout lacks): borrow an unused keycode,
    /// map it to the keysym and use it. It stays mapped (harmless, and the next use finds it).
    async fn remap_spare(&self, keysym: u32) -> Result<u8> {
        let (code, per) = {
            let map = self.keymap.lock().map_err(|_| err("state poisoned"))?;
            let index = map
                .syms
                .chunks(map.per.max(1))
                .rposition(|row| row.iter().all(|s| *s == 0))
                .ok_or_else(|| err("no free keycode to type this character"))?;
            (map.first + index as u8, map.per.max(1))
        };
        self.conn
            .change_keyboard_mapping(1, code, per as u8, &vec![keysym; per])
            .map_err(err)?;
        self.conn.sync().map_err(err)?;
        if let Ok(mut map) = self.keymap.lock() {
            let at = usize::from(code - map.first) * per;
            for slot in &mut map.syms[at..at + per] {
                *slot = keysym;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok(code)
    }
}
