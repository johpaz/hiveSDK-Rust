//! An in-memory desktop for tests (also offered to hosts, hidden, as `ScriptedDesktop`): records
//! what it was asked to do and shows a generated screen.
use super::{Button, Monitor, Shot};
use crate::{Error, Result};
use std::{sync::Mutex, time::Duration};

pub(crate) struct Fake {
    pub size: (u32, u32),
    pub events: Mutex<Vec<String>>,
    /// Make the next input hang this long (to test timeouts and cancellation).
    pub stall: Mutex<Option<Duration>>,
    /// Size of the PNG it returns (a HiDPI capture is bigger than the pointer space).
    pub capture: (u32, u32),
    /// The monitors it reports; one covering `size` (at `capture` pixels) when empty.
    pub monitors: Mutex<Vec<Monitor>>,
    /// What the system's idle clock says (ms since the last input); `None`: it does not say.
    pub idle: Mutex<Option<u64>>,
}

impl Fake {
    pub fn new(size: (u32, u32)) -> Self {
        Self {
            size,
            events: Mutex::default(),
            stall: Mutex::default(),
            capture: size,
            monitors: Mutex::default(),
            idle: Mutex::default(),
        }
    }
    pub fn idle_ms(&self) -> Option<u64> {
        *self.idle.lock().unwrap()
    }
    pub fn monitors(&self) -> Result<Vec<Monitor>> {
        let listed = self.monitors.lock().unwrap().clone();
        if !listed.is_empty() {
            return Ok(listed);
        }
        Ok(vec![Monitor {
            id: "fake-0".into(),
            name: "Fake".into(),
            x: 0,
            y: 0,
            width: self.size.0,
            height: self.size.1,
            pixel_width: self.capture.0,
            pixel_height: self.capture.1,
            primary: true,
        }])
    }
    /// The monitor at its own resolution.
    pub fn capture(&self, monitor: &Monitor) -> Result<Shot> {
        self.image(monitor.pixel_width, monitor.pixel_height)
    }
    pub fn log(&self, text: String) {
        self.events.lock().unwrap().push(text);
    }
    pub fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
    fn image(&self, w: u32, h: u32) -> Result<Shot> {
        use image_codec::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
        // A gradient so a JPEG is not trivially tiny and crops can be told apart.
        let mut pixels = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.extend([
                    (x * 255 / w.max(1)) as u8,
                    (y * 255 / h.max(1)) as u8,
                    ((x ^ y) & 0xff) as u8,
                ]);
            }
        }
        let mut png = vec![];
        PngEncoder::new(&mut png)
            .write_image(&pixels, w, h, ExtendedColorType::Rgb8)
            .map_err(|_| Error::State("fake encode".into()))?;
        Ok(Shot { png })
    }
    fn maybe_stall(&self) -> Option<Duration> {
        *self.stall.lock().unwrap()
    }
    pub fn motion(&self, x: u32, y: u32) -> Result<()> {
        self.log(format!("move {x} {y}"));
        Ok(())
    }
    pub fn button(&self, button: Button, down: bool) -> Result<()> {
        self.log(format!(
            "button {button:?} {}",
            if down { "down" } else { "up" }
        ));
        Ok(())
    }
    pub fn scroll(&self, dx: i32, dy: i32) -> Result<()> {
        self.log(format!("scroll {dx} {dy}"));
        Ok(())
    }
    pub fn key(&self, keysym: u32, down: bool) -> Result<()> {
        self.log(format!(
            "key {keysym:#x} {}",
            if down { "down" } else { "up" }
        ));
        let _ = self.maybe_stall();
        Ok(())
    }
}
