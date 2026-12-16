//! Scenes without a clip from Gemini: graphics cards drawn here (free, with the exact text) and still pictures
//! with a camera move.
//!
//! The TypeScript gateway draws the cards in a headless browser. This one has no browser to depend on, so the
//! cards are drawn by ffmpeg's subtitle engine (libass), which handles text, shapes, blur and animation; the
//! frames are rendered straight at the final size and the same card kinds, identity colors and timings apply.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]
use super::identity::PRESETS;
use super::media::{ENCODERS, MediaError, MediaResult, Scratch, args, ass, esc, ffmpeg, fmt_time};
use serde_json::Value;

/// Short side in pixels for each resolution: the size the clips of Gemini have.
pub(crate) fn short_side(resolution: &str) -> u32 {
    match resolution {
        "360p" => 360,
        "1080p" => 1080,
        "4k" => 2160,
        _ => 720,
    }
}

/// `(width, height)` of the canvas for an aspect ratio and a short side.
pub(crate) fn canvas_for(aspect: &str, short: u32) -> (u32, u32) {
    if aspect == "16:9" {
        ((short as f64 * 16.0 / 9.0).round() as u32, short)
    } else {
        (short, (short as f64 * 16.0 / 9.0).round() as u32)
    }
}

/// Font size by text length, so that no title overflows nor ends up tiny.
fn fit(len: usize, sizes: &[(usize, f64)], fallback: f64) -> f64 {
    sizes
        .iter()
        .find(|(max, _)| len <= *max)
        .map_or(fallback, |(_, s)| *s)
}

fn font(kind: &str) -> &'static str {
    match kind {
        "sans" => "DejaVu Sans",
        "serif" => "DejaVu Serif",
        _ => "Montserrat",
    }
}

fn is_dark(bg: &str) -> bool {
    super::identity::luminance(bg) < 0.25
}

fn text_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn rect(w: f64, h: f64) -> String {
    format!("m 0 0 l {w:.0} 0 l {w:.0} {h:.0} l 0 {h:.0}")
}

/// A rectangle with rounded corners as an ASS drawing.
fn rrect(w: f64, h: f64, r: f64) -> String {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.5523;
    format!(
        "m {r:.0} 0 l {:.0} 0 b {:.0} 0 {w:.0} {:.0} {w:.0} {r:.0} l {w:.0} {:.0} b {w:.0} {:.0} {:.0} {h:.0} {:.0} {h:.0} l {r:.0} {h:.0} b {:.0} {h:.0} 0 {:.0} 0 {:.0} l 0 {r:.0} b 0 {:.0} {:.0} 0 {r:.0} 0",
        w - r,
        w - r + k,
        r - k,
        h - r,
        h - r + k,
        w - r + k,
        w - r,
        r - k,
        h - r + k,
        h - r,
        r - k,
        r - k
    )
}

fn circle(d: f64) -> String {
    rrect(d, d, d / 2.0)
}

struct Card<'a> {
    w: f64,
    h: f64,
    u: f64,
    t_end: f64,
    accent: String,
    fg: String,
    bg: String,
    head: &'static str,
    body: &'static str,
    /// Text color over an accent fill: dark on dark identities, white otherwise.
    on_accent: String,
    events: Vec<String>,
    id: &'a Value,
}

impl Card<'_> {
    fn ev(&mut self, layer: u8, start: f64, style: &str, body: String) {
        self.events.push(format!(
            "Dialogue: {layer},{},{},{style},,0,0,0,,{body}",
            fmt_time(start),
            fmt_time(self.t_end)
        ));
    }

    /// A text block: fades and rises in at `t0`, fades out at the end of the card. Returns the estimated height.
    fn text(
        &mut self,
        style: &str,
        t0: f64,
        x: f64,
        y: f64,
        size: f64,
        usable: f64,
        s: &str,
        extra: &str,
    ) -> f64 {
        let lines = ((s.chars().count() as f64 * size * 0.56) / usable)
            .ceil()
            .max(1.0);
        let rise = 46.0 * self.u;
        self.ev(
            3,
            t0,
            style,
            format!(
                "{{\\an7\\fs{:.0}\\fad(350,350)\\move({x:.0},{:.0},{x:.0},{y:.0},0,600){extra}}}{}",
                size,
                y + rise,
                esc(s)
            ),
        );
        lines * size * 1.18
    }

    fn shape(
        &mut self,
        layer: u8,
        t0: f64,
        x: f64,
        y: f64,
        color: &str,
        alpha: u8,
        path: &str,
        extra: &str,
    ) {
        self.ev(layer, t0, "Shape", format!("{{\\an7\\pos({x:.0},{y:.0})\\bord0\\shad0\\1c{color}\\1a&H{alpha:02X}&\\fad(300,350){extra}\\p1}}{path}{{\\p0}}"));
    }
}

fn build_ass(card: &Value, id: &Value, w: u32, h: u32, seconds: f64) -> String {
    let (wf, hf) = (w as f64, h as f64);
    let vertical = hf > wf;
    let u = wf.min(hf) / 720.0;
    let color = |k: &str| ass(id[k].as_str().unwrap_or("#000000"), 0);
    let dark = is_dark(id["bg"].as_str().unwrap_or("#000000"));
    let mut c = Card {
        w: wf,
        h: hf,
        u,
        t_end: seconds,
        accent: color("accent"),
        fg: color("fg"),
        bg: color("bg"),
        head: font(id["heading_font"].as_str().unwrap_or("montserrat")),
        body: font(id["body_font"].as_str().unwrap_or("montserrat")),
        on_accent: if dark {
            ass(id["bg"].as_str().unwrap_or("#000000"), 0)
        } else {
            "&H00FFFFFF".into()
        },
        events: vec![],
        id,
    };
    let pad = (if vertical { 64.0 } else { 96.0 }) * u;
    // Room below for the subtitles, which sit at the bottom of the reel.
    let bottom_pad = (if vertical { 210.0 } else { 130.0 }) * u;
    let usable = wf - pad * 2.0;
    let gap = 34.0 * u;
    let kind = text_of(card, "kind");
    let title = text_of(card, "title");
    let sub = text_of(card, "sub");
    let value = text_of(card, "value");

    // Soft glow behind the content, a hairline on top and a faint ghost word.
    let glow_d = 900.0 * u;
    // The glow drifts slowly for the whole card: with only the entrance animation the picture stood still for seconds
    // while the narration went on, and it felt stuck.
    {
        let (x0, y0) = (
            wf / 2.0 - glow_d / 2.0 - 70.0 * u,
            hf * 0.46 - glow_d / 2.0 - 40.0 * u,
        );
        let (x1, y1) = (x0 + 140.0 * u, y0 + 80.0 * u);
        let (accent, alpha) = (c.accent.clone(), if dark { 0xC7 } else { 0xD6 });
        let ms = (seconds * 1000.0).round() as i64;
        c.ev(0, 0.0, "Shape", format!("{{\\an7\\move({x0:.0},{y0:.0},{x1:.0},{y1:.0},0,{ms})\\bord0\\shad0\\1c{accent}\\1a&H{alpha:02X}&\\fad(300,350)\\blur{:.0}\\p1}}{}{{\\p0}}", 140.0 * u, circle(glow_d)));
    }
    c.shape(
        0,
        0.0,
        pad,
        pad - 20.0 * u,
        &c.fg.clone(),
        0xE0,
        &rect(usable, 2.0 * u),
        "",
    );
    let ghost: String = title
        .split_whitespace()
        .chain(value.split_whitespace())
        .find(|w| w.chars().filter(|c| c.is_alphanumeric()).count() >= 3)
        .unwrap_or("")
        .chars()
        .take(9)
        .collect::<String>()
        .to_uppercase();
    if !ghost.is_empty() {
        let size = (if vertical { 330.0 } else { 260.0 }) * u;
        let (head, fg) = (c.head, c.fg.clone());
        c.ev(1, 0.0, "Shape", {
            let y = hf - (if vertical { 150.0 } else { 40.0 }) * u + size * 0.15;
            let ms = (seconds * 1000.0).round() as i64;
            format!("{{\\an1\\move({:.0},{y:.0},{:.0},{y:.0},0,{ms})\\fn{head}\\fs{size:.0}\\b1\\bord0\\shad0\\1c{fg}\\1a&HF5&\\fad(400,350)}}{}", -30.0 * u, 50.0 * u, esc(&ghost))
        });
    }

    // Content blocks, stacked and centered vertically between the top margin and the subtitle zone.
    struct Block {
        height: f64,
        draw: Box<dyn Fn(&mut Card, f64)>,
    }
    let mut blocks: Vec<Block> = vec![];
    let head = c.head;
    let body = c.body;
    let acc = c.accent.clone();
    let fg = c.fg.clone();
    let on_acc = c.on_accent.clone();
    let est = |s: &str, size: f64, width: f64| {
        ((s.chars().count() as f64 * size * 0.56) / width)
            .ceil()
            .max(1.0)
            * size
            * 1.18
    };

    match kind {
        "title" => {
            let size = fit(
                title.chars().count(),
                &[(22, 118.0), (44, 96.0), (70, 78.0)],
                64.0,
            ) * u
                * if vertical { 1.0 } else { 0.9 };
            blocks.push(Block {
                height: 10.0 * u,
                draw: Box::new({
                    let a = acc.clone();
                    move |c, y| {
                        c.shape(
                            2,
                            0.15,
                            pad,
                            y,
                            &a,
                            0,
                            &rrect(120.0 * u, 10.0 * u, 5.0 * u),
                            "\\fscx10\\t(0,700,\\fscx100)",
                        )
                    }
                }),
            });
            let t = title.to_owned();
            let hh = est(&t, size, usable);
            blocks.push(Block {
                height: hh,
                draw: Box::new({
                    let fg = fg.clone();
                    move |c, y| {
                        c.text(
                            "Body",
                            0.3,
                            pad,
                            y,
                            size,
                            usable,
                            &t,
                            &format!("\\fn{head}\\b1\\1c{fg}"),
                        );
                    }
                }),
            });
            if !sub.is_empty() {
                let s = sub.to_owned();
                let sz = 38.0 * u;
                blocks.push(Block {
                    height: est(&s, sz, usable),
                    draw: Box::new({
                        let fg = fg.clone();
                        move |c, y| {
                            c.text(
                                "Body",
                                0.75,
                                pad,
                                y,
                                sz,
                                usable,
                                &s,
                                &format!("\\fn{body}\\b0\\1c{fg}\\1a&H38&"),
                            );
                        }
                    }),
                });
            }
        }
        "stat" => {
            let digits = value.chars().count().max(1) as f64;
            let size = fit(
                value.chars().count(),
                &[(3, 250.0), (5, 190.0), (7, 150.0)],
                112.0,
            )
            .min(usable / u / (digits * 0.62))
                * u
                * if vertical { 1.0 } else { 0.8 };
            let numeric: Option<f64> = {
                let digits_only: String = value
                    .chars()
                    .filter(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
                    .collect();
                digits_only.replace('.', "").replace(',', ".").parse().ok()
            };
            let fill = card["fill"].as_f64().or_else(|| {
                (value.contains('%'))
                    .then_some(numeric)
                    .flatten()
                    .map(|n| n.min(100.0))
            });
            let v = value.to_owned();
            blocks.push(Block { height: size * 0.95, draw: Box::new({ let a = acc.clone(); move |c, y| { c.text("Body", 0.2, pad, y, size, usable * 2.0, &v, &format!("\\fn{head}\\b1\\1c{a}\\fscx60\\fscy60\\t(0,500,\\fscx108\\fscy108)\\t(500,760,\\fscx100\\fscy100)")); } }) });
            match fill {
                Some(f) => blocks.push(Block {
                    height: 22.0 * u,
                    draw: Box::new({
                        let (a, fg) = (acc.clone(), fg.clone());
                        move |c, y| {
                            c.shape(
                                2,
                                0.2,
                                pad,
                                y,
                                &fg,
                                0xDC,
                                &rrect(usable, 22.0 * u, 12.0 * u),
                                "",
                            );
                            c.shape(
                                3,
                                0.5,
                                pad,
                                y,
                                &a,
                                0,
                                &rrect((usable * f / 100.0).max(22.0 * u), 22.0 * u, 12.0 * u),
                                "\\fscx2\\t(0,1100,\\fscx100)",
                            );
                        }
                    }),
                }),
                None => blocks.push(Block {
                    height: 10.0 * u,
                    draw: Box::new({
                        let a = acc.clone();
                        move |c, y| {
                            c.shape(
                                2,
                                0.5,
                                pad,
                                y,
                                &a,
                                0,
                                &rrect(120.0 * u, 10.0 * u, 5.0 * u),
                                "\\fscx10\\t(0,600,\\fscx100)",
                            )
                        }
                    }),
                }),
            }
            if !title.is_empty() {
                let s = title.to_owned();
                let sz = 46.0 * u;
                blocks.push(Block {
                    height: est(&s, sz, usable),
                    draw: Box::new({
                        let fg = fg.clone();
                        move |c, y| {
                            c.text(
                                "Body",
                                0.9,
                                pad,
                                y,
                                sz,
                                usable,
                                &s,
                                &format!("\\fn{body}\\b1\\1c{fg}"),
                            );
                        }
                    }),
                });
            }
            if !sub.is_empty() {
                let s = sub.to_owned();
                let sz = 32.0 * u;
                blocks.push(Block {
                    height: est(&s, sz, usable),
                    draw: Box::new({
                        let fg = fg.clone();
                        move |c, y| {
                            c.text(
                                "Body",
                                1.2,
                                pad,
                                y,
                                sz,
                                usable,
                                &s,
                                &format!("\\fn{body}\\b0\\1c{fg}\\1a&H38&"),
                            );
                        }
                    }),
                });
            }
        }
        "list" => {
            let items: Vec<String> = card["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect();
            let size = match items.len() {
                0..=3 => 50.0,
                4 => 44.0,
                _ => 38.0,
            } * u;
            if !title.is_empty() {
                let s = title.to_owned();
                let sz = 58.0 * u;
                blocks.push(Block {
                    height: est(&s, sz, usable),
                    draw: Box::new({
                        let fg = fg.clone();
                        move |c, y| {
                            c.text(
                                "Body",
                                0.15,
                                pad,
                                y,
                                sz,
                                usable,
                                &s,
                                &format!("\\fn{head}\\b1\\1c{fg}"),
                            );
                        }
                    }),
                });
                blocks.push(Block {
                    height: 10.0 * u,
                    draw: Box::new({
                        let a = acc.clone();
                        move |c, y| {
                            c.shape(
                                2,
                                0.3,
                                pad,
                                y,
                                &a,
                                0,
                                &rrect(90.0 * u, 10.0 * u, 5.0 * u),
                                "\\fscx10\\t(0,600,\\fscx100)",
                            )
                        }
                    }),
                });
            }
            let d = 76.0 * u;
            for (k, it) in items.into_iter().enumerate() {
                let t0 = 0.55 + k as f64 * 0.38;
                let row_h = d.max(est(&it, size, usable - d - 26.0 * u));
                let (a, fg, on) = (acc.clone(), fg.clone(), on_acc.clone());
                blocks.push(Block { height: row_h, draw: Box::new(move |c, y| {
                    c.shape(2, t0, pad, y + (row_h - d) / 2.0, &a, 0, &circle(d), "");
                    c.ev(3, t0, "Body", format!("{{\\an5\\pos({:.0},{:.0})\\fn{head}\\b1\\fs{:.0}\\1c{on}\\bord0\\shad0\\fad(300,350)}}{}", pad + d / 2.0, y + row_h / 2.0, 40.0 * u, k + 1));
                    c.text("Body", t0, pad + d + 26.0 * u, y + (row_h - est(&it, size, usable - d - 26.0 * u)) / 2.0, size, usable - d - 26.0 * u, &it, &format!("\\fn{body}\\b1\\1c{fg}"));
                }) });
            }
        }
        "quote" => {
            let size = fit(title.chars().count(), &[(50, 66.0), (100, 56.0)], 46.0) * u;
            let serif = id["heading_font"] == "serif";
            blocks.push(Block {
                height: 150.0 * u,
                draw: Box::new({
                    let a = acc.clone();
                    move |c, y| {
                        c.text(
                            "Body",
                            0.1,
                            pad,
                            y - 40.0 * u,
                            260.0 * u,
                            usable,
                            "“",
                            &format!(
                                "\\fn{}\\b0\\1c{a}\\fscx60\\fscy60\\t(0,500,\\fscx100\\fscy100)",
                                font("serif")
                            ),
                        );
                    }
                }),
            });
            let t = title.to_owned();
            blocks.push(Block {
                height: est(&t, size, usable) * 1.05,
                draw: Box::new({
                    let fg = fg.clone();
                    move |c, y| {
                        c.text(
                            "Body",
                            0.4,
                            pad,
                            y,
                            size,
                            usable,
                            &t,
                            &format!(
                                "\\fn{head}\\b{}\\i{}\\1c{fg}",
                                if serif { 0 } else { 1 },
                                i32::from(serif)
                            ),
                        );
                    }
                }),
            });
            if !sub.is_empty() {
                let s = format!("— {sub}");
                let sz = 34.0 * u;
                blocks.push(Block {
                    height: est(&s, sz, usable),
                    draw: Box::new({
                        let fg = fg.clone();
                        move |c, y| {
                            c.text(
                                "Body",
                                1.2,
                                pad,
                                y,
                                sz,
                                usable,
                                &s,
                                &format!("\\fn{body}\\b0\\1c{fg}\\1a&H38&"),
                            );
                        }
                    }),
                });
            }
        }
        "compare" => {
            let cols: Vec<(String, String)> = card["columns"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    (
                        text_of(c, "label").to_owned(),
                        text_of(c, "text").to_owned(),
                    )
                })
                .collect();
            if !title.is_empty() {
                let s = title.to_owned();
                let sz = 54.0 * u;
                blocks.push(Block {
                    height: est(&s, sz, usable),
                    draw: Box::new({
                        let fg = fg.clone();
                        move |c, y| {
                            c.text(
                                "Body",
                                0.1,
                                pad,
                                y,
                                sz,
                                usable,
                                &s,
                                &format!("\\fn{head}\\b1\\1c{fg}"),
                            );
                        }
                    }),
                });
            }
            let ts = (if vertical { 40.0 } else { 34.0 }) * u;
            let (panel_w, inner) = if vertical {
                (usable, usable - 68.0 * u)
            } else {
                (
                    (usable - 24.0 * u) / 2.0,
                    (usable - 24.0 * u) / 2.0 - 68.0 * u,
                )
            };
            let panel_h = |t: &str| 34.0 * u * 2.0 + 36.0 * u * 1.3 + 14.0 * u + est(t, ts, inner);
            let h_a = panel_h(&cols[0].1);
            let h_b = panel_h(&cols[1].1);
            let total = if vertical {
                h_a + h_b + 24.0 * u + 0.0
            } else {
                h_a.max(h_b)
            };
            let (a_col, b_col) = (cols[0].clone(), cols[1].clone());
            let (fgc, accc, onc) = (fg.clone(), acc.clone(), on_acc.clone());
            blocks.push(Block { height: total, draw: Box::new(move |c, y| {
                let panel = |c: &mut Card, x: f64, y: f64, w: f64, hgt: f64, t0: f64, hot: bool, col: &(String, String)| {
                    let (fillc, alpha, txt) = if hot { (accc.clone(), 0, onc.clone()) } else { (fgc.clone(), 0xEB, fgc.clone()) };
                    c.shape(2, t0, x, y, &fillc, alpha, &rrect(w, hgt, 26.0 * u), "");
                    c.text("Body", t0, x + 34.0 * u, y + 34.0 * u, 36.0 * u, w - 68.0 * u, &col.0.to_uppercase(), &format!("\\fn{head}\\b1\\1c{txt}\\1a&H1A&\\fsp3"));
                    c.text("Body", t0, x + 34.0 * u, y + 34.0 * u + 36.0 * u * 1.3 + 14.0 * u, ts, w - 68.0 * u, &col.1, &format!("\\fn{body}\\b1\\1c{txt}"));
                };
                if vertical {
                    panel(c, pad, y, panel_w, h_a, 0.45, false, &a_col);
                    panel(c, pad, y + h_a + 24.0 * u, panel_w, h_b, 0.7, true, &b_col);
                    let d = 92.0 * u;
                    c.shape(4, 0.9, pad + panel_w / 2.0 - d / 2.0, y + h_a + 12.0 * u - d / 2.0, &fgc, 0, &circle(d), "");
                    c.ev(5, 0.9, "Body", format!("{{\\an5\\pos({:.0},{:.0})\\fn{head}\\b1\\fs{:.0}\\1c{}\\bord0\\shad0\\fad(300,350)}}VS", pad + panel_w / 2.0, y + h_a + 12.0 * u, 34.0 * u, c.bg));
                } else {
                    panel(c, pad, y, panel_w, total, 0.45, false, &a_col);
                    panel(c, pad + panel_w + 24.0 * u, y, panel_w, total, 0.7, true, &b_col);
                    let d = 92.0 * u;
                    c.shape(4, 0.9, pad + panel_w + 12.0 * u - d / 2.0, y + total / 2.0 - d / 2.0, &fgc, 0, &circle(d), "");
                    c.ev(5, 0.9, "Body", format!("{{\\an5\\pos({:.0},{:.0})\\fn{head}\\b1\\fs{:.0}\\1c{}\\bord0\\shad0\\fad(300,350)}}VS", pad + panel_w + 12.0 * u, y + total / 2.0, 34.0 * u, c.bg));
                }
            }) });
        }
        _ => {
            // "cta"
            let size = fit(title.chars().count(), &[(22, 104.0), (44, 84.0)], 66.0)
                * u
                * if vertical { 1.0 } else { 0.9 };
            let t = title.to_owned();
            blocks.push(Block {
                height: est(&t, size, usable),
                draw: Box::new({
                    let fg = fg.clone();
                    move |c, y| {
                        c.text(
                            "Body",
                            0.2,
                            pad,
                            y,
                            size,
                            usable,
                            &t,
                            &format!("\\fn{head}\\b1\\1c{fg}"),
                        );
                    }
                }),
            });
            if !sub.is_empty() {
                let s = sub.to_owned();
                let sz = 42.0 * u;
                let pill_w = (s.chars().count() as f64 * sz * 0.62 + 88.0 * u).min(usable);
                let pill_h = sz * 1.18 + 40.0 * u;
                blocks.push(Block { height: pill_h, draw: Box::new({ let (a, on) = (acc.clone(), on_acc.clone()); move |c, y| {
                    c.shape(2, 0.8, pad, y, &a, 0, &rrect(pill_w, pill_h, 70.0 * u), "\\fscx60\\fscy60\\t(0,450,\\fscx105\\fscy105)\\t(450,650,\\fscx100\\fscy100)");
                    c.text("Body", 0.8, pad + 44.0 * u, y + 20.0 * u, sz, pill_w - 88.0 * u, &s, &format!("\\fn{head}\\b1\\1c{on}"));
                } }) });
            }
        }
    }

    let total: f64 = blocks.iter().map(|b| b.height).sum::<f64>()
        + gap * (blocks.len().saturating_sub(1)) as f64;
    let avail = hf - pad - bottom_pad;
    let mut y = pad + ((avail - total) / 2.0).max(0.0);
    for b in &blocks {
        (b.draw)(&mut c, y);
        y += b.height + gap;
    }
    let _ = (c.w, c.h, c.id);

    let mut out = vec![
        "[Script Info]".to_owned(), "ScriptType: v4.00+".into(), format!("PlayResX: {w}"), format!("PlayResY: {h}"), "WrapStyle: 0".into(), "ScaledBorderAndShadow: yes".into(), String::new(),
        "[V4+ Styles]".into(),
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding".into(),
        format!("Style: Body,{},40,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,7,{:.0},{:.0},0,1", c.body, pad, pad),
        "Style: Shape,Montserrat,40,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1".into(),
        String::new(), "[Events]".into(), "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text".into(),
    ];
    out.extend(c.events);
    out.push(String::new());
    out.join("\n")
}

/// Draws a card as an MP4 clip (no audio) of `seconds` seconds at the size of the Gemini clips of that resolution.
pub(crate) async fn render_card(
    card: &Value,
    identity: &Value,
    aspect: &str,
    seconds: f64,
    resolution: &str,
) -> MediaResult<Vec<u8>> {
    let seconds = seconds.max(1.0);
    let (w, h) = canvas_for(aspect, short_side(resolution));
    let s = Scratch::new("card")?;
    s.write(
        "card.ass",
        build_ass(card, identity, w, h, seconds).as_bytes(),
    )?;
    let bg = identity["bg"]
        .as_str()
        .unwrap_or("#0F1218")
        .trim_start_matches('#')
        .to_owned();
    let mut last = String::new();
    for enc in ENCODERS {
        let _ = std::fs::remove_file(s.path("out.mp4"));
        let mut a = args(&["-y", "-f", "lavfi", "-i"]);
        a.push(format!("color=c=0x{bg}:s={w}x{h}:r=24:d={seconds:.3}"));
        a.extend(args(&["-vf", "ass=card.ass"]));
        a.extend(args(enc));
        a.extend(args(&[
            "-r",
            "24",
            "-an",
            "-movflags",
            "+faststart",
            "out.mp4",
        ]));
        let (ok, err) = ffmpeg(&a, Some(s.dir())).await?;
        if ok {
            return s.read("out.mp4");
        }
        last = err;
    }
    Err(MediaError(format!("No se pudo dibujar la tarjeta: {last}")))
}

// ─── moving pictures ─────────────────────────────────────────────────────────

pub(crate) const MOTIONS: [&str; 4] = ["zoom_in", "zoom_out", "pan_left", "pan_right"];

/// Camera move of scene `index`: they alternate so that consecutive scenes do not feel the same.
pub(crate) fn motion_for(index: usize) -> &'static str {
    MOTIONS[index % MOTIONS.len()]
}

/// The ffmpeg filter of a move. `n` is the total number of frames; it works at double size so the zoom does not shake.
pub(crate) fn motion_filter(motion: &str, w: u32, h: u32, n: u32, fps: u32) -> String {
    let last = n.saturating_sub(1).max(1);
    let z = match motion {
        "zoom_out" => format!("z='1.14-0.14*on/{last}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)'"),
        "pan_left" => format!("z='1.14':x='(iw-iw/zoom)*(1-on/{last})':y='ih/2-(ih/zoom/2)'"),
        "pan_right" => format!("z='1.14':x='(iw-iw/zoom)*on/{last}':y='ih/2-(ih/zoom/2)'"),
        _ => format!("z='1+0.14*on/{last}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)'"),
    };
    format!(
        "scale={}:{}:force_original_aspect_ratio=increase,crop={}:{},zoompan={z}:d={n}:s={w}x{h}:fps={fps},format=yuv420p",
        w * 2,
        h * 2,
        w * 2,
        h * 2
    )
}

/// A still picture as an MP4 clip (no audio) with a camera move.
pub(crate) async fn animate_still(
    image: &[u8],
    aspect: &str,
    seconds: f64,
    resolution: &str,
    motion: &str,
) -> MediaResult<Vec<u8>> {
    let fps = 24;
    let (w, h) = canvas_for(aspect, short_side(resolution));
    let n = ((seconds * fps as f64).round() as u32).max(1);
    let s = Scratch::new("still")?;
    s.write("in.img", image)?;
    let mut last = String::new();
    for enc in ENCODERS {
        let _ = std::fs::remove_file(s.path("out.mp4"));
        let mut a = args(&["-y", "-i", "in.img", "-vf"]);
        a.push(motion_filter(motion, w, h, n, fps));
        a.extend(args(&["-frames:v", &n.to_string(), "-r", &fps.to_string()]));
        a.extend(args(enc));
        a.extend(args(&["-an", "-movflags", "+faststart", "out.mp4"]));
        let (ok, err) = ffmpeg(&a, Some(s.dir())).await?;
        if ok {
            return s.read("out.mp4");
        }
        last = err;
    }
    Err(MediaError(format!(
        "No se pudo animar la imagen: {}",
        last.chars()
            .rev()
            .take(200)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
    )))
}

/// The request for a supporting picture: what the Director wrote, the visual identity and the rules that work best for text.
pub(crate) fn image_scene_prompt(prompt: &str, id: &Value, aspect: &str) -> String {
    let mood = PRESETS
        .iter()
        .find(|p| Some(p.preset) == id["preset"].as_str())
        .map(|p| p.mood);
    [
        prompt.trim().to_owned(),
        format!(
            "Composition for a short {} video. Cohesive visual identity: background tone {}, text color {}, one accent color {}{}.",
            if aspect == "16:9" { "horizontal" } else { "vertical" },
            text_of(id, "bg"), text_of(id, "fg"), text_of(id, "accent"),
            mood.map_or(String::new(), |m| format!("; mood: {m}"))
        ),
        "No people or faces unless the description asks for them. Any text in the image must be exactly the text in quotes in the description, in correct Spanish with accents, large, high contrast and short.".into(),
        "Keep the lower fifth of the frame calm and uncluttered (subtitles go there).".into(),
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn identity() -> Value {
        super::super::identity::normalize(&json!({"preset":"swiss"}))
    }

    #[test]
    fn canvas_sizes_follow_the_clips_of_gemini() {
        assert_eq!(canvas_for("9:16", short_side("360p")), (360, 640));
        assert_eq!(canvas_for("9:16", short_side("720p")), (720, 1280));
        assert_eq!(canvas_for("16:9", short_side("1080p")), (1920, 1080));
        assert_eq!(canvas_for("9:16", short_side("4k")), (2160, 3840));
    }

    #[test]
    fn cameras_alternate_and_each_move_is_a_distinct_filter() {
        assert_eq!(
            (0..5).map(motion_for).collect::<Vec<_>>(),
            vec!["zoom_in", "zoom_out", "pan_left", "pan_right", "zoom_in"]
        );
        let filters: Vec<String> = MOTIONS
            .iter()
            .map(|m| motion_filter(m, 360, 640, 72, 24))
            .collect();
        for (i, f) in filters.iter().enumerate() {
            assert!(
                f.contains("zoompan=")
                    && f.contains("d=72")
                    && f.contains("s=360x640")
                    && f.starts_with("scale=720:1280"),
                "{f}"
            );
            assert!(filters.iter().enumerate().all(|(j, g)| i == j || f != g));
        }
    }

    #[test]
    fn the_picture_request_carries_the_identity_and_the_text_rules() {
        let p = image_scene_prompt("Infografía de 3 pasos", &identity(), "9:16");
        assert!(p.starts_with("Infografía de 3 pasos"));
        assert!(p.contains("vertical video") && p.contains("#0F1218") && p.contains("#2F6BFF"));
        assert!(p.contains("exactly the text in quotes") && p.contains("lower fifth"));
        assert!(p.contains("mood: Preciso y limpio"));
        assert!(image_scene_prompt("x", &identity(), "16:9").contains("horizontal"));
    }

    #[test]
    fn every_kind_of_card_builds_a_script_with_its_text() {
        let id = identity();
        let cards = [
            (
                json!({"kind":"title","title":"Aprende IA hoy","sub":"en 5 minutos"}),
                vec!["Aprende IA hoy", "en 5 minutos"],
            ),
            (
                json!({"kind":"stat","value":"73 %","title":"adoptan IA","sub":"según el estudio"}),
                vec!["73 %", "adoptan IA", "según el estudio"],
            ),
            (
                json!({"kind":"list","title":"Tres pasos","items":["Aprende","Aplica","Comparte"]}),
                vec!["Tres pasos", "Aprende", "Aplica", "Comparte"],
            ),
            (
                json!({"kind":"quote","title":"La mejor forma de predecir el futuro es crearlo","sub":"Peter Drucker"}),
                vec!["predecir el futuro", "Peter Drucker"],
            ),
            (
                json!({"kind":"compare","title":"Antes y después","columns":[{"label":"Antes","text":"A mano"},{"label":"Después","text":"Con IA"}]}),
                vec![
                    "Antes y después",
                    "ANTES",
                    "A mano",
                    "DESPUÉS",
                    "Con IA",
                    "VS",
                ],
            ),
            (
                json!({"kind":"cta","title":"Sígueme","sub":"@hiveagents"}),
                vec!["Sígueme", "@hiveagents"],
            ),
        ];
        for (card, texts) in cards {
            let ass = build_ass(&card, &id, 720, 1280, 3.0);
            for t in texts {
                assert!(ass.contains(t), "{} falta «{t}»", card["kind"]);
            }
            assert!(ass.contains("PlayResX: 720") && ass.contains("Dialogue:"));
            assert!(
                ass.contains("&H00FF6B2F"),
                "the accent color of the identity (BGR of #2F6BFF): {}",
                card["kind"]
            );
            assert!(
                !ass.contains("NaN") && !ass.contains("inf"),
                "{}",
                card["kind"]
            );
        }
    }

    #[test]
    fn a_percentage_fills_the_bar_and_a_plain_number_does_not() {
        let id = identity();
        let with_bar = build_ass(&json!({"kind":"stat","value":"73 %"}), &id, 720, 1280, 3.0);
        let without = build_ass(&json!({"kind":"stat","value":"3x"}), &id, 720, 1280, 3.0);
        assert!(with_bar.matches("\\p1").count() > without.matches("\\p1").count());
        let forced = build_ass(
            &json!({"kind":"stat","value":"3x","fill":50}),
            &id,
            720,
            1280,
            3.0,
        );
        assert!(forced.matches("\\p1").count() > without.matches("\\p1").count());
    }

    /// Mean and standard deviation of the luminance of a frame at second `t`.
    async fn frame_stats(path: &std::path::Path, t: f64) -> (f64, f64) {
        let out = tokio::process::Command::new("ffmpeg")
            .args(["-v", "error", "-ss", &format!("{t}"), "-i"])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                "scale=72:128,format=gray",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .await
            .unwrap();
        let px: Vec<f64> = out.stdout.iter().map(|b| *b as f64).collect();
        let mean = px.iter().sum::<f64>() / px.len() as f64;
        (
            mean,
            (px.iter().map(|p| (p - mean).powi(2)).sum::<f64>() / px.len() as f64).sqrt(),
        )
    }

    #[tokio::test]
    async fn real_ffmpeg_draws_every_card_at_the_clip_size_and_the_content_appears_in_time() {
        if !super::super::media::have_ffmpeg() {
            return;
        }
        let id = identity();
        for card in [
            json!({"kind":"title","title":"Aprende IA hoy","sub":"en 5 minutos"}),
            json!({"kind":"stat","value":"73 %","title":"adoptan IA"}),
            json!({"kind":"list","title":"Tres pasos","items":["Aprende","Aplica","Comparte"]}),
            json!({"kind":"quote","title":"La mejor forma de predecir el futuro es crearlo","sub":"Peter Drucker"}),
            json!({"kind":"compare","columns":[{"label":"Antes","text":"A mano"},{"label":"Después","text":"Con IA"}]}),
            json!({"kind":"cta","title":"Sígueme","sub":"@hiveagents"}),
        ] {
            let bytes = render_card(&card, &id, "9:16", 3.0, "360p").await.unwrap();
            let s = Scratch::new("cardtest").unwrap();
            let p = s.write("c.mp4", &bytes).unwrap();
            assert!(
                (super::super::media::duration_of(&p).await - 3.0).abs() < 0.2,
                "{}",
                card["kind"]
            );
            assert_eq!(super::super::media::probe_dims(&p).await, (360, 640));
            // at the end of the animation there is content (text, bars) on top of the background; at 0 the frame is calmer
            let (_, late) = frame_stats(&p, 2.4).await;
            assert!(
                late > 12.0,
                "{}: the card looks empty (std {late})",
                card["kind"]
            );
            if std::env::var_os("HIVE_KEEP_CARDS").is_some() {
                let _ = std::fs::write(
                    format!("/tmp/card-{}.mp4", card["kind"].as_str().unwrap()),
                    &bytes,
                );
            }
        }
    }

    #[tokio::test]
    async fn a_card_keeps_moving_after_its_entrance_so_it_never_looks_stuck() {
        if !super::super::media::have_ffmpeg() {
            return;
        }
        let card = json!({"kind":"compare","columns":[{"label":"Antes","text":"A mano"},{"label":"Hoy","text":"Con IA"}]});
        let bytes = render_card(&card, &identity(), "9:16", 6.0, "360p")
            .await
            .unwrap();
        let s = Scratch::new("cardmove").unwrap();
        let p = s.write("c.mp4", &bytes).unwrap();
        let frame = |at: &str| {
            std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-ss", at, "-i"])
                .arg(&p)
                .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
                .output()
                .unwrap()
                .stdout
        };
        let (a, b) = (frame("3.0"), frame("5.0"));
        assert!(!a.is_empty() && a.len() == b.len());
        let diff: u64 = a
            .iter()
            .zip(&b)
            .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
            .sum();
        assert!(
            diff > 0,
            "the frames at 3 s and 5 s are identical: the card stands still"
        );
    }

    #[tokio::test]
    async fn real_ffmpeg_animates_a_still_to_the_requested_size_and_length() {
        if !super::super::media::have_ffmpeg() {
            return;
        }
        let s = Scratch::new("stilltest").unwrap();
        let img = s.path("i.png");
        let out = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=s=640x640:d=1",
                "-frames:v",
                "1",
            ])
            .arg(&img)
            .output()
            .unwrap();
        assert!(out.status.success());
        let bytes = animate_still(
            &std::fs::read(&img).unwrap(),
            "9:16",
            2.0,
            "360p",
            "pan_right",
        )
        .await
        .unwrap();
        let p = s.write("o.mp4", &bytes).unwrap();
        assert!((super::super::media::duration_of(&p).await - 2.0).abs() < 0.2);
        assert_eq!(super::super::media::probe_dims(&p).await, (360, 640));
    }
}
