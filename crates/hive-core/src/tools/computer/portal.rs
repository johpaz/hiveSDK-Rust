//! Wayland backend: the xdg desktop portals over D-Bus.
//!
//! A Wayland client cannot capture the screen or inject input on its own; the desktop offers
//! `RemoteDesktop` (input) and `ScreenCast` (the output the pointer coordinates refer to) and asks
//! the person for consent when the session starts. Screenshots use the `Screenshot` portal.
//! Declining the dialog is an error, never a retry.
use super::{Button, ComputerPolicy, Monitor, Shot};
use crate::{Error, Result};
use futures_util::StreamExt;
use std::{collections::HashMap, path::PathBuf};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

fn err(error: impl std::fmt::Display) -> Error {
    Error::State(format!("portal: {error}"))
}

type Options<'a> = HashMap<&'a str, Value<'a>>;
type Results = HashMap<String, OwnedValue>;

pub(crate) struct Portal {
    conn: Connection,
    session: OwnedObjectPath,
    stream: u32,
    size: (u32, u32),
    /// Where the shared monitor sits on the desktop, when the portal says so. The Screenshot
    /// portal captures the whole desktop; with several monitors only this one is the pointer's.
    position: Option<(i32, i32)>,
}

impl Portal {
    pub(super) async fn connect(policy: &ComputerPolicy) -> Result<Self> {
        let conn = Connection::session()
            .await
            .map_err(|e| err(format!("no desktop session bus ({e})")))?;
        let restore = policy
            .restore_token_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| text.trim().to_owned())
            .filter(|token| !token.is_empty() && token.len() < 256);

        let mut options = Options::new();
        options.insert("session_handle_token", Value::from(token("s")));
        let created = request(
            &conn,
            "RemoteDesktop",
            "CreateSession",
            |opts| ((opts,), ()),
            options,
        )
        .await?;
        let session: OwnedObjectPath = created
            .get("session_handle")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .and_then(|p| OwnedObjectPath::try_from(p).ok())
            .ok_or_else(|| err("CreateSession returned no session"))?;

        // Keyboard and pointer, and remember the grant when a token file was configured.
        let mut devices = Options::new();
        devices.insert("types", Value::from(3u32));
        devices.insert(
            "persist_mode",
            Value::from(
                if restore.is_some() || policy.restore_token_path.is_some() {
                    2u32
                } else {
                    0u32
                },
            ),
        );
        if let Some(token) = &restore {
            devices.insert("restore_token", Value::from(token.as_str()));
        }
        request(
            &conn,
            "RemoteDesktop",
            "SelectDevices",
            |opts| ((&session, opts), ()),
            devices,
        )
        .await?;

        let mut sources = Options::new();
        sources.insert("types", Value::from(1u32)); // monitors
        sources.insert("multiple", Value::from(false));
        sources.insert("cursor_mode", Value::from(2u32)); // pointer shown in the stream
        request(
            &conn,
            "ScreenCast",
            "SelectSources",
            |opts| ((&session, opts), ()),
            sources,
        )
        .await?;

        let started = request(
            &conn,
            "RemoteDesktop",
            "Start",
            |opts| ((&session, "", opts), ()),
            Options::new(),
        )
        .await?;
        let Stream {
            node: stream,
            size,
            position,
        } = first_stream(&started)?;
        // The dialog lets the person share the screen without "remote interaction"; the portal
        // then refuses every pointer and keyboard call. When input was asked for, say so now, and
        // forget the remembered grant so the next start shows the dialog again.
        let granted: Option<u32> = started
            .get("devices")
            .and_then(|v| v.try_clone().ok()?.try_into().ok());
        if policy.allow_input && granted.is_some_and(|devices| devices & 3 != 3) {
            if let Some(path) = &policy.restore_token_path {
                let _ = std::fs::remove_file(path);
            }
            let _ = conn
                .call_method(
                    Some(DEST),
                    session.as_str(),
                    Some("org.freedesktop.portal.Session"),
                    "Close",
                    &(),
                )
                .await;
            return Err(Error::State(format!(
                "portal: the screen was shared without control of the pointer and keyboard (granted devices: {}). Try again and, in the desktop's dialog, turn on remote interaction (\"Allow remote interaction\"); the saved permission was cleared so the dialog will show again",
                granted.unwrap_or_default()
            )));
        }
        if let (Some(path), Some(token)) = (
            &policy.restore_token_path,
            started
                .get("restore_token")
                .and_then(|v| String::try_from(v.try_clone().ok()?).ok()),
        ) {
            save_token(path, &token);
        }
        Ok(Self {
            conn,
            session,
            stream,
            size,
            position,
        })
    }

    /// GNOME's idle clock (`org.gnome.Mutter.IdleMonitor`), which counts every real input device.
    /// Other desktops do not offer one to applications: `None`, and only the buttons pause the agent.
    pub(super) async fn idle_ms(&self) -> Option<u64> {
        let reply = self
            .conn
            .call_method(
                Some("org.gnome.Mutter.IdleMonitor"),
                "/org/gnome/Mutter/IdleMonitor/Core",
                Some("org.gnome.Mutter.IdleMonitor"),
                "GetIdletime",
                &(),
            )
            .await
            .ok()?;
        reply.body().deserialize::<u64>().ok()
    }

    /// The one monitor the person shared in the desktop's dialog: the only one the portal lets
    /// the pointer reach. Its pixel size is that of the stream; the capture may be finer (HiDPI).
    pub(super) fn monitors(&self) -> Result<Vec<Monitor>> {
        Ok(vec![Monitor {
            id: "shared".into(),
            name: "Pantalla compartida en el diálogo del sistema".into(),
            x: 0,
            y: 0,
            width: self.size.0,
            height: self.size.1,
            pixel_width: self.size.0,
            pixel_height: self.size.1,
            primary: true,
        }])
    }

    pub(super) async fn close(&self) {
        let _ = self
            .conn
            .call_method(
                Some(DEST),
                self.session.as_str(),
                Some("org.freedesktop.portal.Session"),
                "Close",
                &(),
            )
            .await;
    }

    pub(super) async fn screenshot(&self) -> Result<Shot> {
        let mut options = Options::new();
        options.insert("interactive", Value::from(false));
        let results = request(
            &self.conn,
            "Screenshot",
            "Screenshot",
            |opts| (("", opts), ()),
            options,
        )
        .await?;
        let uri = results
            .get("uri")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .ok_or_else(|| err("the Screenshot portal returned no file"))?;
        let path = file_uri_path(&uri)
            .ok_or_else(|| err("the Screenshot portal returned an unusable location"))?;
        let (size, position) = (self.size, self.position);
        tokio::task::spawn_blocking(move || {
            let png = std::fs::read(&path)
                .map_err(|e| err(format!("could not read the screenshot ({e})")))?;
            // The portal made this file for us; do not leave screenshots lying around.
            if path.extension().is_some_and(|e| e == "png") {
                let _ = std::fs::remove_file(&path);
            }
            Ok(Shot {
                png: to_shared_monitor(png, size, position)?,
            })
        })
        .await
        .map_err(|_| err("screenshot task failed"))?
    }

    async fn notify(
        &self,
        method: &str,
        body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
    ) -> Result<()> {
        self.conn
            .call_method(
                Some(DEST),
                PATH,
                Some("org.freedesktop.portal.RemoteDesktop"),
                method,
                body,
            )
            .await
            .map(|_| ())
            .map_err(|e| err(format!("{method}: {e}")))
    }

    pub(super) async fn motion(&self, x: u32, y: u32) -> Result<()> {
        self.notify(
            "NotifyPointerMotionAbsolute",
            &(
                &self.session,
                Options::new(),
                self.stream,
                f64::from(x),
                f64::from(y),
            ),
        )
        .await
    }

    pub(super) async fn button(&self, button: Button, down: bool) -> Result<()> {
        let code: i32 = match button {
            Button::Left => 0x110,
            Button::Right => 0x111,
            Button::Middle => 0x112,
        };
        self.notify(
            "NotifyPointerButton",
            &(&self.session, Options::new(), code, u32::from(down)),
        )
        .await
    }

    pub(super) async fn scroll(&self, dx: i32, dy: i32) -> Result<()> {
        for (axis, steps) in [(0u32, dy), (1u32, dx)] {
            if steps != 0 {
                self.notify(
                    "NotifyPointerAxisDiscrete",
                    &(&self.session, Options::new(), axis, steps),
                )
                .await?;
            }
        }
        Ok(())
    }

    pub(super) async fn key(&self, keysym: u32, down: bool) -> Result<()> {
        self.notify(
            "NotifyKeyboardKeysym",
            &(
                &self.session,
                Options::new(),
                keysym as i32,
                u32::from(down),
            ),
        )
        .await
    }
}

fn token(prefix: &str) -> String {
    format!("hive_{prefix}_{}", uuid::Uuid::new_v4().simple())
}

/// Call a portal method that answers through a `Request` object, and wait for its `Response`.
/// The signal is subscribed before the call: the answer can arrive before the call returns.
async fn request<'a, B>(
    conn: &Connection,
    interface: &str,
    method: &str,
    body: impl FnOnce(Options<'a>) -> (B, ()),
    mut options: Options<'a>,
) -> Result<Results>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let handle_token = token("r");
    options.insert("handle_token", Value::from(handle_token.clone()));
    let sender = conn
        .unique_name()
        .map(|n| n.as_str().trim_start_matches(':').replace('.', "_"))
        .ok_or_else(|| err("no unique name on the bus"))?;
    let request_path = format!("{PATH}/request/{sender}/{handle_token}");
    let proxy = Proxy::new(conn, DEST, request_path, "org.freedesktop.portal.Request")
        .await
        .map_err(err)?;
    let mut responses = proxy.receive_signal("Response").await.map_err(err)?;
    let (body, ()) = body(options);
    conn.call_method(
        Some(DEST),
        PATH,
        Some(format!("org.freedesktop.portal.{interface}").as_str()),
        method,
        &body,
    )
    .await
    .map_err(|e| err(format!("{interface}.{method}: {e}")))?;
    let message = responses
        .next()
        .await
        .ok_or_else(|| err("the portal closed without answering"))?;
    let (code, results): (u32, Results) = message.body().deserialize().map_err(err)?;
    match code {
        0 => Ok(results),
        1 => Err(Error::State(
            "the person declined the desktop's permission request".into(),
        )),
        _ => Err(err(format!("{interface}.{method} failed"))),
    }
}

/// The Screenshot portal captures the whole desktop, but the pointer moves on the one monitor that
/// was shared. With several monitors, cut the capture down to that monitor so the model's
/// coordinates and the clicks agree. A capture with the monitor's proportions (one monitor, maybe
/// HiDPI) is left whole: scaling it later is enough.
fn to_shared_monitor(
    png: Vec<u8>,
    size: (u32, u32),
    position: Option<(i32, i32)>,
) -> Result<Vec<u8>> {
    let Some(info) = crate::image::info(&png) else {
        return Ok(png);
    };
    let (iw, ih) = (u64::from(info.width), u64::from(info.height));
    let (sw, sh) = (u64::from(size.0), u64::from(size.1));
    // Same proportions within 1%: the capture is the shared monitor.
    if (iw * sh).abs_diff(ih * sw) * 100 <= iw * sh {
        return Ok(png);
    }
    let fits =
        position.filter(|&(x, y)| x >= 0 && y >= 0 && x as u64 + sw <= iw && y as u64 + sh <= ih);
    let Some((x, y)) = fits else {
        return Err(err(format!(
            "the screenshot ({iw}x{ih}) covers more than the shared monitor ({sw}x{sh}) and that monitor could not be located in it"
        )));
    };
    crate::image_transform::apply(
        &png,
        &crate::image_transform::Transform {
            crop: Some(crate::image_transform::Crop {
                x: x as u32,
                y: y as u32,
                width: size.0,
                height: size.1,
            }),
            format: Some(crate::image_transform::Format::Png),
            ..Default::default()
        },
    )
    .map(|t| t.bytes)
}

/// The PipeWire node of the shared monitor, its size and, when the portal says, its position.
struct Stream {
    node: u32,
    size: (u32, u32),
    position: Option<(i32, i32)>,
}

fn first_stream(results: &Results) -> Result<Stream> {
    let streams = results
        .get("streams")
        .ok_or_else(|| err("no screen was shared"))?;
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = streams
        .try_clone()
        .map_err(err)?
        .try_into()
        .map_err(|_| err("unreadable stream list"))?;
    let (node, props) = streams
        .into_iter()
        .next()
        .ok_or_else(|| err("no screen was shared"))?;
    let (w, h): (i32, i32) = props
        .get("size")
        .and_then(|v| v.try_clone().ok()?.try_into().ok())
        .ok_or_else(|| err("the shared screen has no size"))?;
    if w <= 0 || h <= 0 {
        return Err(err("the shared screen has an empty size"));
    }
    let position: Option<(i32, i32)> = props
        .get("position")
        .and_then(|v| v.try_clone().ok()?.try_into().ok());
    Ok(Stream {
        node,
        size: (w as u32, h as u32),
        position,
    })
}

fn save_token(path: &PathBuf, token: &str) {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    if let Ok(mut file) = options.open(path) {
        let _ = file.write_all(token.as_bytes());
    }
}

/// `file:///home/a%20b/x.png` → `/home/a b/x.png`.
fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let path = PathBuf::from(String::from_utf8(out).ok()?);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::{file_uri_path, to_shared_monitor};

    /// A desktop of two monitors side by side: the left one red, the right one blue.
    fn two_monitors(left: (u32, u32), right: (u32, u32)) -> Vec<u8> {
        let (w, h) = (left.0 + right.0, left.1.max(right.1));
        let img = image_codec::RgbaImage::from_fn(w, h, |x, _| {
            if x < left.0 {
                image_codec::Rgba([255, 0, 0, 255])
            } else {
                image_codec::Rgba([0, 0, 255, 255])
            }
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image_codec::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn decode(png: &[u8]) -> image_codec::RgbaImage {
        image_codec::load_from_memory(png).unwrap().to_rgba8()
    }

    #[test]
    fn a_desktop_capture_is_cut_to_the_shared_monitor() {
        // The real layout this was found on: 1600x900 on the left, 1360x768 shared on the right.
        let desktop = two_monitors((160, 90), (136, 76));
        let shot = decode(&to_shared_monitor(desktop.clone(), (136, 76), Some((160, 0))).unwrap());
        assert_eq!(shot.dimensions(), (136, 76));
        assert!(shot.pixels().all(|p| p.0 == [0, 0, 255, 255]));
        let left = decode(&to_shared_monitor(desktop, (160, 90), Some((0, 0))).unwrap());
        assert_eq!(left.dimensions(), (160, 90));
        assert!(left.pixels().all(|p| p.0 == [255, 0, 0, 255]));
    }

    #[test]
    fn a_single_monitor_capture_is_kept_whole_even_at_another_scale() {
        let one = two_monitors((200, 100), (0, 100));
        assert_eq!(
            to_shared_monitor(one.clone(), (200, 100), None).unwrap(),
            one
        );
        // HiDPI: twice the logical size, same proportions.
        assert_eq!(
            to_shared_monitor(one.clone(), (100, 50), Some((0, 0))).unwrap(),
            one
        );
    }

    #[test]
    fn a_wider_capture_without_a_usable_position_is_refused_not_misaligned() {
        let desktop = two_monitors((160, 90), (136, 76));
        assert!(to_shared_monitor(desktop.clone(), (136, 76), None).is_err());
        assert!(to_shared_monitor(desktop, (136, 76), Some((250, 0))).is_err());
    }

    #[test]
    fn file_uris_are_decoded_and_must_be_absolute_local_paths() {
        assert_eq!(
            file_uri_path("file:///home/a%20b/x.png").unwrap().to_str(),
            Some("/home/a b/x.png")
        );
        assert_eq!(
            file_uri_path("file://localhost/tmp/x.png")
                .unwrap()
                .to_str(),
            Some("/tmp/x.png")
        );
        assert!(file_uri_path("https://example.com/x.png").is_none());
        assert!(file_uri_path("file:///x%zz").is_none());
    }
}
