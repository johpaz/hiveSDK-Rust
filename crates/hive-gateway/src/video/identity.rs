//! Visual identity of a reel: palette and fonts shared by the cards, the graphics and the supporting images.
//! Same presets and rules as the TypeScript gateway.
use serde_json::{Value, json};

pub const FONTS: [&str; 3] = ["montserrat", "sans", "serif"];

pub struct Preset {
    pub preset: &'static str,
    pub label: &'static str,
    pub mood: &'static str,
    pub bg: &'static str,
    pub fg: &'static str,
    pub accent: &'static str,
    pub heading_font: &'static str,
    pub body_font: &'static str,
}

pub const PRESETS: [Preset; 6] = [
    Preset {
        preset: "swiss",
        label: "Pulso suizo",
        mood: "Preciso y limpio: datos, tecnología, productos digitales",
        bg: "#0F1218",
        fg: "#F2F4F8",
        accent: "#2F6BFF",
        heading_font: "montserrat",
        body_font: "montserrat",
    },
    Preset {
        preset: "velvet",
        label: "Terciopelo",
        mood: "Premium y atemporal: lujo, empresa, marca personal",
        bg: "#0E1220",
        fg: "#F3EEE2",
        accent: "#C9A84C",
        heading_font: "serif",
        body_font: "sans",
    },
    Preset {
        preset: "soft",
        label: "Señal suave",
        mood: "Cálido e íntimo: bienestar, historias personales, comunidad",
        bg: "#F6EFE7",
        fg: "#2B2420",
        accent: "#D9714A",
        heading_font: "serif",
        body_font: "sans",
    },
    Preset {
        preset: "maximal",
        label: "Tipografía fuerte",
        mood: "Ruidoso y enérgico: anuncios, lanzamientos, ofertas",
        bg: "#FFD60A",
        fg: "#111111",
        accent: "#E5173F",
        heading_font: "montserrat",
        body_font: "montserrat",
    },
    Preset {
        preset: "drift",
        label: "Deriva de datos",
        mood: "Futurista: inteligencia artificial, ciencia, innovación",
        bg: "#09100F",
        fg: "#E6F2EF",
        accent: "#19C3A6",
        heading_font: "montserrat",
        body_font: "sans",
    },
    Preset {
        preset: "shadow",
        label: "Corte oscuro",
        mood: "Dramático y cinematográfico: revelaciones, misterio, denuncia",
        bg: "#0C0C0D",
        fg: "#EEEBE6",
        accent: "#E03A3E",
        heading_font: "serif",
        body_font: "sans",
    },
];

fn is_hex(v: &str) -> bool {
    v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn color(v: &Value, default: &str) -> String {
    match v.as_str().map(str::trim) {
        Some(s) if is_hex(s) => s.to_uppercase(),
        _ => default.to_owned(),
    }
}

fn font(v: &Value, default: &str) -> String {
    match v.as_str() {
        Some(f) if FONTS.contains(&f) => f.to_owned(),
        _ => default.to_owned(),
    }
}

/// Completes what is missing: a known `preset` starts from its colors; each valid field overrides the preset's.
pub fn normalize(input: &Value) -> Value {
    let requested = input["preset"].as_str().unwrap_or_default();
    let known = PRESETS.iter().find(|p| p.preset == requested);
    let base = known.unwrap_or(&PRESETS[0]);
    let custom = input["bg"].as_str().is_some_and(|s| !s.is_empty())
        || input["fg"].as_str().is_some_and(|s| !s.is_empty())
        || input["accent"].as_str().is_some_and(|s| !s.is_empty());
    let preset = match known {
        Some(p) => p.preset,
        None if custom => "custom",
        None => base.preset,
    };
    json!({
        "preset": preset,
        "bg": color(&input["bg"], base.bg),
        "fg": color(&input["fg"], base.fg),
        "accent": color(&input["accent"], base.accent),
        "heading_font": font(&input["heading_font"], base.heading_font),
        "body_font": font(&input["body_font"], base.body_font),
    })
}

/// WCAG relative luminance of a `#RRGGBB` color.
pub fn luminance(hex: &str) -> f64 {
    let channel = |i: usize| {
        let v =
            u8::from_str_radix(hex.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0) as f64 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
}

#[cfg(test)]
pub fn contrast_ratio(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Whether the text can be read on the background (WCAG: 4.5:1 for body text, 3:1 for the accent).
#[cfg(test)]
pub fn issues(id: &Value) -> Vec<&'static str> {
    let get = |k: &str| id[k].as_str().unwrap_or("#000000").to_owned();
    let mut out = vec![];
    if contrast_ratio(&get("fg"), &get("bg")) < 4.5 {
        out.push("El color del texto casi no contrasta con el fondo.");
    }
    if contrast_ratio(&get("accent"), &get("bg")) < 3.0 {
        out.push("El color de acento casi no se distingue del fondo.");
    }
    out
}
