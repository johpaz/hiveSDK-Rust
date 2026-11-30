//! Voice effects of a reel: ffmpeg filter chains applied to each scene's voice when the final audio is built, so
//! changing one is free (nothing is regenerated). Same ids, labels and chains as the TypeScript gateway.
use serde_json::Value;

pub const IDS: [&str; 9] = [
    "none",
    "studio",
    "podcast",
    "intimate",
    "radio",
    "telephone",
    "megaphone",
    "cinematic",
    "hall",
];

pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub filter: &'static str,
}

pub const PRESETS: [Preset; 9] = [
    Preset {
        id: "none",
        label: "Sin efecto",
        hint: "La voz tal cual sale.",
        filter: "",
    },
    Preset {
        id: "studio",
        label: "Micrófono de estudio",
        hint: "Voz cercana, limpia y con presencia, como grabada con un buen micrófono.",
        filter: "highpass=f=100,equalizer=f=220:t=q:w=0.9:g=-2.5,equalizer=f=380:t=q:w=1:g=-5,equalizer=f=650:t=q:w=1:g=-3,equalizer=f=1100:t=q:w=1:g=-0.5,equalizer=f=2800:t=q:w=1:g=5,equalizer=f=4500:t=q:w=1:g=3.5,treble=g=5:f=7000,aexciter=amount=3:drive=8:blend=0:freq=5000,deesser=i=0.3,acompressor=threshold=0.18:ratio=2:attack=20:release=220:makeup=1",
    },
    Preset {
        id: "podcast",
        label: "Podcast",
        hint: "Voz cálida y compacta, de conversación.",
        filter: "highpass=f=70,equalizer=f=120:t=q:w=1:g=2.5,equalizer=f=300:t=q:w=1:g=-2,equalizer=f=3000:t=q:w=1.2:g=3,treble=g=3.5:f=6500,deesser=i=0.3,acompressor=threshold=0.14:ratio=2.5:attack=15:release=180:makeup=2,alimiter=limit=0.92",
    },
    Preset {
        id: "intimate",
        label: "Íntima (micrófono pegado)",
        hint: "Cercana y suave, como un susurro a la oreja.",
        filter: "highpass=f=60,bass=g=4:f=150,equalizer=f=320:t=q:w=1:g=-2,equalizer=f=3500:t=q:w=1.2:g=3,treble=g=4:f=7000,acompressor=threshold=0.1:ratio=2.5:attack=12:release=170:makeup=2.5",
    },
    Preset {
        id: "radio",
        label: "Radio / noticiero",
        hint: "Voz de locución: recortada y con cuerpo en los medios.",
        filter: "highpass=f=320,lowpass=f=4200,equalizer=f=1800:t=q:w=1:g=3,acompressor=threshold=0.07:ratio=6:attack=4:release=80:makeup=4,alimiter=limit=0.9",
    },
    Preset {
        id: "telephone",
        label: "Llamada telefónica",
        hint: "Suena a través de un teléfono.",
        filter: "highpass=f=400,lowpass=f=3000,acrusher=bits=11:mode=log:aa=1:mix=0.25,acompressor=threshold=0.08:ratio=5:makeup=4,alimiter=limit=0.9",
    },
    Preset {
        id: "megaphone",
        label: "Megáfono",
        hint: "Voz estridente y comprimida, de altavoz.",
        filter: "highpass=f=600,lowpass=f=3800,acompressor=threshold=0.05:ratio=10:attack=2:release=60:makeup=6,asoftclip=type=tanh",
    },
    Preset {
        id: "cinematic",
        label: "Cinematográfica (tráiler)",
        hint: "Voz grave y épica, con un poco de eco.",
        filter: "bass=g=5:f=110,equalizer=f=4500:t=q:w=1:g=1.5,aecho=0.8:0.85:55|110:0.25|0.15,acompressor=threshold=0.08:ratio=3:makeup=2",
    },
    Preset {
        id: "hall",
        label: "Sala amplia (eco)",
        hint: "Como hablar en un salón o una catedral.",
        filter: "highpass=f=90,aecho=0.8:0.88:40|85|130:0.35|0.25|0.18",
    },
];

/// The id if it is a known effect, else `fallback`.
pub fn normalize(value: &Value, fallback: &str) -> String {
    match value.as_str() {
        Some(id) if IDS.contains(&id) => id.to_owned(),
        _ => fallback.to_owned(),
    }
}

/// The ffmpeg chain of an effect ("" when there is none).
pub fn filter(id: &str) -> &'static str {
    PRESETS.iter().find(|p| p.id == id).map_or("", |p| p.filter)
}

pub struct Tone {
    pub low: f64,
    pub pres: f64,
    pub air: f64,
}

/// The studio-microphone chain fitted to ONE voice: a dark cloned voice needs clarity and air, a bright one turns
/// metallic with the same boost. The body is cut and the clarity raised until both are even, and the air stays about
/// 7 dB under the clarity.
pub fn studio_filter_for(t: &Tone) -> String {
    let gap = t.low - t.pres;
    let g_l = -(gap * 0.45).clamp(1.5, 7.0);
    let g_p = (g_l + gap - 1.0).clamp(1.5, 8.0);
    let g_a = (g_p - 7.0 - (t.air - t.pres)).clamp(-2.0, 9.0);
    [
        "highpass=f=100".to_owned(),
        format!("equalizer=f=220:t=q:w=0.9:g={:.1}", g_l * 0.5),
        format!("equalizer=f=380:t=q:w=1:g={:.1}", g_l),
        format!("equalizer=f=650:t=q:w=1:g={:.1}", g_l * 0.6),
        format!("equalizer=f=2800:t=q:w=1:g={:.1}", g_p),
        format!("equalizer=f=4500:t=q:w=1:g={:.1}", g_p * 0.6),
        format!("treble=g={:.1}:f=7000", g_a),
        "deesser=i=0.3".to_owned(),
        "acompressor=threshold=0.18:ratio=2:attack=20:release=220:makeup=1".to_owned(),
    ]
    .join(",")
}

/// A suggested effect for a scene: `(id, reason)`.
pub type Suggestion = (&'static str, &'static str);

const RULES: [(&str, &[&str], &str); 7] = [
    (
        "telephone",
        &[
            "llamada",
            "teléfono",
            "telefono",
            "contestó",
            "contesto",
            "al otro lado",
            "phone call",
            "on the phone",
        ],
        "se habla de una llamada",
    ),
    (
        "radio",
        &[
            "noticia",
            "última hora",
            "ultima hora",
            "titular",
            "boletín",
            "boletin",
            "reporte",
            "urgente",
            "breaking",
            "news",
            "locutor",
        ],
        "tono de noticiero",
    ),
    (
        "megaphone",
        &[
            "megáfono",
            "megafono",
            "altavoz",
            "protesta",
            "manifestación",
            "manifestacion",
            "megaphone",
            "rally",
        ],
        "se pide atención a una multitud",
    ),
    (
        "intimate",
        &[
            "susurr",
            "secreto",
            "confesión",
            "confesion",
            "entre nosotros",
            "te cuento un",
            "íntim",
            "intim",
            "whisper",
            "secret",
        ],
        "es un secreto o una confesión",
    ),
    (
        "hall",
        &[
            "catedral",
            "templo",
            "cueva",
            "eco",
            "ecó",
            "salón enorme",
            "salon enorme",
            "vacío",
            "vacio",
            "cathedral",
            "cave",
            "echo",
        ],
        "el lugar tiene eco",
    ),
    (
        "cinematic",
        &[
            "imagina",
            "el futuro",
            "épic",
            "epic",
            "destino",
            "todo cambiará",
            "todo cambiara",
            "película",
            "pelicula",
            "tráiler",
            "trailer",
            "nunca más",
            "nunca mas",
            "cinematic",
            "legado",
        ],
        "tono épico o de tráiler",
    ),
    (
        "podcast",
        &[
            "podcast",
            "entrevista",
            "conversación",
            "conversacion",
            "charla",
            "interview",
            "episodio",
        ],
        "formato de conversación",
    ),
];

/// Suggests an effect from what is said and shown (no AI: simple, predictable rules). None if the scene has no voice.
pub fn suggest(dialogue: &str, prompt: &str, setting: &str) -> Option<Suggestion> {
    let spoken = dialogue.trim();
    if spoken.is_empty() {
        return None;
    }
    let lower = spoken.to_lowercase();
    if lower.contains("[whispering]") || lower.contains("[susurrando]") {
        return Some(("intimate", "la línea va susurrada"));
    }
    let text = format!("{spoken} {prompt} {setting}").to_lowercase();
    for (id, words, reason) in RULES {
        if words.iter().any(|w| text.contains(w)) {
            return Some((id, reason));
        }
    }
    Some(("studio", "voz limpia y cercana, como con un buen micrófono"))
}
