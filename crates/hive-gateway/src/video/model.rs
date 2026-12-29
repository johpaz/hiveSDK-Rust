//! The reel project document and everything that is computed from it: normalization (documents saved by older
//! versions are completed with defaults), costs, and the fingerprints that tell when a look or a voice is stale.
//!
//! Projects live in the `videoProjects` collection with the same shape the TypeScript gateway writes, so a reel can
//! be opened by either gateway when they share one HiveDB. They are handled as JSON values on purpose: every field
//! the other side adds survives a save, and nothing here has to know about it.
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) const COLLECTION: &str = "videoProjects";
pub const MAX_SCENES: usize = 20;
pub const MAX_CHARACTERS: usize = 4;
pub const MAX_PROJECT_SECONDS: i64 = 90;
pub const MIN_CLIP_SECONDS: i64 = 3;
pub const MAX_CLIP_SECONDS: i64 = 15;
/// With a first/last frame image the model only accepts up to 10 s.
pub const MAX_FRAME_CLIP_SECONDS: i64 = 10;
pub const IMAGE_COST_ESTIMATE_USD: f64 = 0.04;
pub const MUSIC_COST_USD: f64 = 0.08;
/// What HeyGen charges to redo the mouth of a clip, in credits of the person's plan (checked on 2026-12-28).
pub const LIPS_CREDITS_PER_SECOND: u64 = 7;
pub const VIDEO_MODEL_ID: &str = "gemini-omni-1.2-flash";
pub const STUDIO_IMAGE_MODEL: &str = "gemini-nano-banana-2.1";
pub const STUDIO_FOLDER: &str = "estudio-videos";
pub const ASPECT_RATIOS: [&str; 2] = ["9:16", "16:9"];
pub const RESOLUTIONS: [&str; 4] = ["360p", "720p", "1080p", "4k"];
pub const SCENE_SOURCES: [&str; 3] = ["clip", "card", "image"];
pub const CARD_KINDS: [&str; 6] = ["title", "stat", "list", "quote", "compare", "cta"];
pub const GRAPHIC_KINDS: [&str; 5] = ["none", "title", "lower_third", "stat", "cta"];
pub const SUBTITLE_PRESETS: [&str; 5] = ["classic", "karaoke", "box", "pop", "minimal"];
pub const SUBTITLE_POSITIONS: [&str; 3] = ["bottom", "middle", "top"];
pub const SUBTITLE_SIZES: [&str; 3] = ["s", "m", "l"];
pub const TRANSITIONS: [&str; 15] = [
    "none",
    "fade",
    "fadeblack",
    "fadewhite",
    "dissolve",
    "wipeleft",
    "wiperight",
    "slideleft",
    "slideright",
    "circleopen",
    "circleclose",
    "zoomin",
    "pixelize",
    "radial",
    "smoothleft",
];
/// `(id, label, expressive)`.
pub const VOICE_MODELS: [(&str, &str, bool); 4] = [
    ("eleven_v4", "Eleven v4 · el más expresivo", true),
    ("eleven_v4_turbo", "Eleven v4 Turbo · rápido", true),
    (
        "eleven_multilingual_v2",
        "Multilingual v2 · estable, con estilo y velocidad",
        false,
    ),
    ("eleven_flash_v2_5", "Flash v2.5 · el más económico", false),
];

/// USD per second of video (documented Omni 1.2 Flash prices; the real bill decides).
pub fn price_per_second(resolution: &str) -> f64 {
    match resolution {
        "360p" => 0.023,
        "1080p" => 0.104,
        "4k" => 0.209,
        _ => 0.07,
    }
}

pub fn round4(n: f64) -> f64 {
    (n * 10_000.0).round() / 10_000.0
}

pub fn clamp_clip_seconds(seconds: f64) -> i64 {
    if !seconds.is_finite() {
        return MIN_CLIP_SECONDS;
    }
    (seconds.round() as i64).clamp(MIN_CLIP_SECONDS, MAX_CLIP_SECONDS)
}

pub fn estimate_clip_cost(resolution: &str, seconds: f64) -> f64 {
    round4(price_per_second(resolution) * clamp_clip_seconds(seconds) as f64)
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ─── small readers and cleaners ──────────────────────────────────────────────

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

fn clamp(v: &Value, lo: f64, hi: f64, default: f64) -> f64 {
    number(v).map_or(default, |n| n.clamp(lo, hi))
}

fn is_hex(v: &str) -> bool {
    v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn color(v: &Value, default: &str) -> String {
    match v.as_str() {
        Some(s) if is_hex(s) => s.to_uppercase(),
        _ => default.to_owned(),
    }
}

fn pick(v: &Value, all: &[&str], default: &str) -> String {
    match v.as_str() {
        Some(s) if all.contains(&s) => s.to_owned(),
        _ => default.to_owned(),
    }
}

/// Collapses whitespace and control characters, trims and cuts to `max` characters.
pub fn clean(v: &Value, max: usize) -> String {
    let Some(s) = v.as_str() else {
        return String::new();
    };
    let spaced: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// A number the way JavaScript prints it (`1`, not `1.0`), so fingerprints match the TypeScript gateway's.
pub fn js_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

// ─── normalizers ─────────────────────────────────────────────────────────────

pub fn expressive(model: &str) -> bool {
    VOICE_MODELS
        .iter()
        .find(|m| m.0 == model)
        .is_some_and(|m| m.2)
}

pub fn default_voice_settings() -> Value {
    normalize_voice_settings(&Value::Null)
}

/// Completes and bounds the ElevenLabs settings: known model, stability in {0, 0.5, 1} for v4, valid ranges.
pub fn normalize_voice_settings(input: &Value) -> Value {
    let model = match input["model_id"].as_str() {
        Some(m) if VOICE_MODELS.iter().any(|v| v.0 == m) => m.to_owned(),
        _ => "eleven_v4".to_owned(),
    };
    // 0.5 is «Natural» (0 is «Creative», the most changeable): the default is a steady, natural voice.
    let mut stability = clamp(&input["stability"], 0.0, 1.0, 0.5);
    if expressive(&model) {
        stability = [0.0, 0.5, 1.0]
            .into_iter()
            .reduce(|a, b| {
                if (b - stability).abs() < (a - stability).abs() {
                    b
                } else {
                    a
                }
            })
            .unwrap_or(0.0);
    }
    json!({
        "mode": match input["mode"].as_str() { Some("narration") => "narration", Some("convert") => "convert", Some("lips") => "lips", _ => "sync" },
        "model_id": model,
        "stability": stability,
        "similarity": clamp(&input["similarity"], 0.0, 1.0, 0.75),
        "style": clamp(&input["style"], 0.0, 1.0, 0.0),
        "speed": clamp(&input["speed"], 0.7, 1.2, 1.0),
        "speaker_boost": input["speaker_boost"].as_bool().unwrap_or(true),
        "volume": clamp(&input["volume"], 0.5, 2.0, 1.0),
        "ambient_volume": clamp(&input["ambient_volume"], 0.0, 1.0, 0.3),
        "fx": super::fx::normalize(&input["fx"], "studio"),
    })
}

fn normalize_subtitle_style(i: &Value) -> Value {
    json!({
        "preset": pick(&i["preset"], &SUBTITLE_PRESETS, "classic"),
        "position": pick(&i["position"], &SUBTITLE_POSITIONS, "bottom"),
        "size": pick(&i["size"], &SUBTITLE_SIZES, "m"),
        "uppercase": i["uppercase"].as_bool().unwrap_or(false),
        "color": color(&i["color"], "#FFFFFF"),
        "highlight": color(&i["highlight"], "#FACC15"),
        "font": pick(&i["font"], &super::identity::FONTS, "montserrat"),
    })
}

/// Finish of the reel: subtitles, transition, graphics, silence trimming and background music.
pub fn normalize_reel_style(i: &Value) -> Value {
    let mood = i["music"]["mood"]
        .as_str()
        .map_or(String::new(), |m| clean(&Value::String(m.to_owned()), 200));
    json!({
        "subtitles": normalize_subtitle_style(&i["subtitles"]),
        "transition": {
            "type": pick(&i["transition"]["type"], &TRANSITIONS, "fade"),
            "duration": clamp(&i["transition"]["duration"], 0.2, 1.0, 0.4),
        },
        "graphics": {
            "enabled": i["graphics"]["enabled"].as_bool().unwrap_or(true),
            "accent": color(&i["graphics"]["accent"], "#2563EB"),
            "progress_bar": i["graphics"]["progress_bar"].as_bool().unwrap_or(false),
        },
        "trim": {
            "enabled": i["trim"]["enabled"].as_bool().unwrap_or(true),
            "lead": clamp(&i["trim"]["lead"], 0.0, 1.0, 0.2),
            "tail": clamp(&i["trim"]["tail"], 0.0, 1.5, 0.35),
        },
        "music": {
            "enabled": i["music"]["enabled"].as_bool().unwrap_or(true),
            "volume": clamp(&i["music"]["volume"], 0.02, 0.6, 0.14),
            "mood": mood,
        },
    })
}

pub fn normalize_graphic(i: &Value) -> Value {
    let strip = |v: &Value, max: usize| {
        let s: String = v
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|c| !matches!(c, '{' | '}' | '\\'))
            .collect();
        clean(&Value::String(s), max)
    };
    let kind = pick(&i["kind"], &GRAPHIC_KINDS, "none");
    let body = strip(&i["text"], 60);
    if kind == "none" || body.is_empty() {
        return json!({"kind":"none","text":"","sub":""});
    }
    json!({"kind": kind, "text": body, "sub": strip(&i["sub"], 60)})
}

/// A graphics card: None if it is not valid (no kind, or without the minimum text its kind needs).
pub fn normalize_card(i: &Value) -> Option<Value> {
    let kind = i["kind"].as_str().filter(|k| CARD_KINDS.contains(k))?;
    let fill = match &i["fill"] {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        other => number(other).map(|n| n.round().clamp(0.0, 100.0) as i64),
    };
    let items: Vec<String> = i["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| clean(x, 70))
                .filter(|x| !x.is_empty())
                .take(5)
                .collect()
        })
        .unwrap_or_default();
    let columns: Vec<Value> = i["columns"]
        .as_array()
        .map(|a| {
            a.iter()
                .take(2)
                .map(|c| json!({"label": clean(&c["label"], 24), "text": clean(&c["text"], 90)}))
                .filter(|c| !text(c, "label").is_empty() || !text(c, "text").is_empty())
                .collect()
        })
        .unwrap_or_default();
    let card = json!({
        "kind": kind, "title": clean(&i["title"], 90), "sub": clean(&i["sub"], 120), "value": clean(&i["value"], 12),
        "fill": fill, "items": items, "columns": columns,
    });
    let ok = match kind {
        "stat" => !text(&card, "value").is_empty(),
        "list" => !card["items"].as_array().is_some_and(|a| a.is_empty()),
        "compare" => card["columns"].as_array().is_some_and(|a| a.len() == 2),
        _ => !text(&card, "title").is_empty(),
    };
    ok.then_some(card)
}

/// The text of a card, for fallback captions and descriptions.
pub fn card_text(c: &Value) -> String {
    let mut parts: Vec<String> = vec![
        text(c, "title").into(),
        text(c, "value").into(),
        text(c, "sub").into(),
    ];
    parts.extend(
        c["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned)),
    );
    for col in c["columns"].as_array().into_iter().flatten() {
        parts.push(text(col, "label").into());
        parts.push(text(col, "text").into());
    }
    parts.retain(|p| !p.is_empty());
    parts.join(" · ")
}

fn set_default(obj: &mut Map<String, Value>, key: &str, value: Value) {
    if obj.get(key).is_none_or(Value::is_null) {
        obj.insert(key.into(), value);
    }
}

/// Documents saved before rostro/vestuario/voz/music/identity existed are completed with defaults.
pub fn normalize_project(doc: &mut Value) {
    if let Some(chars) = doc["characters"].as_array_mut() {
        for c in chars {
            let Some(o) = c.as_object_mut() else { continue };
            for k in ["face_artifact_id", "face_path", "voice_id", "voice_name"] {
                set_default(o, k, Value::Null);
            }
            set_default(o, "face_consent", json!(false));
            let settings =
                normalize_voice_settings(o.get("voice_settings").unwrap_or(&Value::Null));
            o.insert("voice_settings".into(), settings);
        }
    }
    if let Some(scenes) = doc["scenes"].as_array_mut() {
        for s in scenes {
            let Some(o) = s.as_object_mut() else { continue };
            for k in ["wardrobe", "setting", "dialogue"] {
                set_default(o, k, json!(""));
            }
            for k in [
                "look_artifact_id",
                "look_path",
                "look_key",
                "raw_artifact_id",
                "raw_path",
                "poster_artifact_id",
                "dub_key",
                "fx",
                "card",
            ] {
                set_default(o, k, Value::Null);
            }
            set_default(o, "captions", json!([]));
            set_default(o, "source", json!("clip"));
            let graphic = normalize_graphic(o.get("graphic").unwrap_or(&Value::Null));
            o.insert("graphic".into(), graphic);
        }
    }
    if let Some(o) = doc.as_object_mut() {
        set_default(o, "subtitles", json!(true));
        let style = normalize_reel_style(o.get("style").unwrap_or(&Value::Null));
        o.insert("style".into(), style);
        set_default(o, "music", Value::Null);
        set_default(o, "narrator", Value::Null);
        let identity = super::identity::normalize(o.get("identity").unwrap_or(&Value::Null));
        o.insert("identity".into(), identity);
        set_default(o, "activity", json!([]));
        set_default(o, "phase", Value::Null);
    }
}

// ─── who speaks, and fingerprints ────────────────────────────────────────────

/// The narrator as if it were a character (voice only): who says the lines of scenes without a character.
pub fn narrator_speaker(p: &Value) -> Option<Value> {
    let n = &p["narrator"];
    let voice = n["voice_id"].as_str().filter(|v| !v.is_empty())?;
    let mut settings = normalize_voice_settings(&n["voice_settings"]);
    settings["mode"] = json!("narration");
    Some(json!({
        "id":"narrator","name":"Narrador","description":"","image_artifact_id":null,"image_path":null,
        "face_artifact_id":null,"face_path":null,"face_consent":false,
        "voice_id":voice,"voice_name":n["voice_name"],"voice_settings":settings,
    }))
}

/// Who says a scene's line: the character in it (the one with a voice, if any) or, if none, the narrator.
pub fn speaker_for(p: &Value, s: &Value) -> Option<Value> {
    let ids: Vec<&str> = s["character_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let chars: Vec<&Value> = ids
        .iter()
        .filter_map(|id| p["characters"].as_array()?.iter().find(|c| c["id"] == *id))
        .collect();
    let chosen = chars
        .iter()
        .find(|c| c["voice_id"].as_str().is_some_and(|v| !v.is_empty()))
        .or(chars.first());
    match chosen {
        Some(c) => Some((*c).clone()),
        None if ids.is_empty() => narrator_speaker(p),
        None => None,
    }
}

/// The voice effect of a scene: its own or its speaker's. Without dialogue there is no voice to treat.
pub fn fx_for(p: &Value, s: &Value) -> String {
    if text(s, "dialogue").trim().is_empty() {
        return "none".into();
    }
    let own = if s["fx"].is_null() {
        speaker_for(p, s)
            .map(|sp| sp["voice_settings"]["fx"].clone())
            .unwrap_or(Value::Null)
    } else {
        s["fx"].clone()
    };
    super::fx::normalize(&own, "none")
}

fn sha16(input: &str) -> String {
    Sha256::digest(input.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Fingerprint of a scene's voice: who speaks, with which settings and what it says. The effect is not part of it
/// (it is applied when the audio is assembled and does not force a new voice). Same recipe as the TypeScript side.
pub fn dub_key_for(p: &Value, s: &Value) -> String {
    let speaker = speaker_for(p, s);
    let (voice, st) = match &speaker {
        Some(sp) => {
            let v = normalize_voice_settings(&sp["voice_settings"]);
            let n = |k: &str| js_num(v[k].as_f64().unwrap_or(0.0));
            (
                sp["voice_id"].as_str().map_or("null".to_owned(), js_str),
                format!(
                    "{{\"mode\":{},\"model_id\":{},\"stability\":{},\"similarity\":{},\"style\":{},\"speed\":{},\"speaker_boost\":{},\"volume\":{},\"ambient_volume\":{}}}",
                    js_str(text(&v, "mode")),
                    js_str(text(&v, "model_id")),
                    n("stability"),
                    n("similarity"),
                    n("style"),
                    n("speed"),
                    v["speaker_boost"].as_bool().unwrap_or(true),
                    n("volume"),
                    n("ambient_volume"),
                ),
            )
        }
        None => ("null".into(), "null".into()),
    };
    sha16(&format!(
        "{{\"v\":{voice},\"st\":{st},\"t\":{}}}",
        js_str(text(s, "dialogue").trim())
    ))
}

/// The reference image of a character: the user's face photo or, without one, its generated avatar.
pub fn identity_path(c: &Value) -> Option<&str> {
    c["face_path"]
        .as_str()
        .filter(|p| !p.is_empty())
        .or(c["image_path"].as_str().filter(|p| !p.is_empty()))
}

/// Two characters nobody could tell apart (same name and description) are the same person added twice.
pub fn same_person(a: &Value, b: &Value) -> bool {
    let of = |c: &Value, k: &str| text(c, k).trim().to_lowercase();
    of(a, "name") == of(b, "name") && of(a, "description") == of(b, "description")
}

/// The people in a scene, each one once.
pub fn cast_of<'a>(p: &'a Value, s: &Value) -> Vec<&'a Value> {
    let mut cast: Vec<&Value> = vec![];
    for c in s["character_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|id| p["characters"].as_array()?.iter().find(|c| c["id"] == id))
    {
        match cast.iter_mut().find(|seen| same_person(seen, c)) {
            // Of the two, the one with a reference picture.
            Some(seen) if identity_path(seen).is_none() => *seen = c,
            Some(_) => {}
            None => cast.push(c),
        }
    }
    cast
}

/// The people of a scene with a reference picture.
pub fn identity_of<'a>(p: &'a Value, s: &Value) -> Vec<&'a Value> {
    cast_of(p, s)
        .into_iter()
        .filter(|c| identity_path(c).is_some())
        .collect()
}

/// Fingerprint of a scene's look: it changes with the wardrobe, the setting, the format or the identity used.
pub fn look_key_for(p: &Value, s: &Value) -> String {
    let who: Vec<String> = identity_of(p, s)
        .iter()
        .map(|c| {
            let art = c["face_artifact_id"]
                .as_str()
                .or(c["image_artifact_id"].as_str())
                .unwrap_or("null");
            format!("{}:{}:{}", text(c, "id"), art, text(c, "description"))
        })
        .collect();
    sha16(&format!(
        "{}\n{}\n{}\n{}",
        text(s, "wardrobe"),
        text(s, "setting"),
        text(p, "aspect_ratio"),
        who.join("|")
    ))
}

/// Does the scene need a scene image? Yes with a reference identity and a wardrobe or setting decided.
pub fn scene_needs_look(p: &Value, s: &Value) -> bool {
    (!text(s, "wardrobe").trim().is_empty() || !text(s, "setting").trim().is_empty())
        && !identity_of(p, s).is_empty()
}

fn look_is_current(p: &Value, s: &Value) -> bool {
    s["look_path"].as_str().is_some_and(|x| !x.is_empty())
        && s["look_key"].as_str() == Some(look_key_for(p, s).as_str())
}

/// Can the voice of this scene be redone without generating the video again? (done, with dialogue and its original clip on disk)
pub fn can_redub(s: &Value) -> bool {
    s["status"] == "done"
        && !text(s, "dialogue").trim().is_empty()
        && s["raw_path"]
            .as_str()
            .is_some_and(|p| !p.is_empty() && Path::new(p).exists())
}

// ─── costs ───────────────────────────────────────────────────────────────────

/// Estimated cost of producing a scene: a Gemini clip per second, a Nano Banana image, or nothing (card).
pub fn scene_cost_usd(p: &Value, s: &Value) -> f64 {
    match text(s, "source") {
        "card" => 0.0,
        "image" => IMAGE_COST_ESTIMATE_USD,
        _ => estimate_clip_cost(text(p, "resolution"), s["seconds"].as_f64().unwrap_or(0.0)),
    }
}

/// HeyGen credits of a scene whose voice goes first (the mouth is redone to follow it); 0 for any other.
pub fn lips_credits(p: &Value, s: &Value) -> u64 {
    let wanted = text(s, "source") == "clip"
        && !text(s, "dialogue").trim().is_empty()
        && s["character_ids"].as_array().is_some_and(|a| !a.is_empty())
        && speaker_for(p, s).is_some_and(|c| {
            c["voice_id"].as_str().is_some_and(|v| !v.is_empty())
                && c["voice_settings"]["mode"] == "lips"
        });
    if wanted {
        s["seconds"].as_f64().unwrap_or(0.0).max(0.0).ceil() as u64 * LIPS_CREDITS_PER_SECOND
    } else {
        0
    }
}

pub fn project_cost(p: &Value) -> Value {
    let scenes: Vec<&Value> = p["scenes"].as_array().into_iter().flatten().collect();
    let pending: Vec<&&Value> = scenes.iter().filter(|s| s["status"] != "done").collect();
    let estimated: f64 = pending.iter().map(|s| scene_cost_usd(p, s)).sum();
    let looks = pending
        .iter()
        .filter(|s| s["source"] == "clip" && scene_needs_look(p, s) && !look_is_current(p, s))
        .count();
    let images = round4(looks as f64 * IMAGE_COST_ESTIMATE_USD);
    let music =
        if !pending.is_empty() && p["style"]["music"]["enabled"] == true && p["music"].is_null() {
            MUSIC_COST_USD
        } else {
            0.0
        };
    let secs = |s: &Value| s["seconds"].as_f64().unwrap_or(0.0);
    let dialogue = |s: &Value| text(s, "dialogue").trim().chars().count();
    json!({
        "pending_scenes": pending.len(),
        "pending_seconds": pending.iter().map(|s| secs(s)).sum::<f64>(),
        "total_seconds": scenes.iter().map(|s| secs(s)).sum::<f64>(),
        "estimated_usd": round4(estimated),
        "looks_pending": looks,
        "images_usd": images,
        "music_usd": music,
        "total_usd": round4(estimated + images + music),
        // Credits of the person's HeyGen plan, apart from the dollars: what is left to produce, and redoing every voice.
        "lips_credits": pending.iter().map(|s| lips_credits(p, s)).sum::<u64>(),
        "lips_redub_credits": scenes.iter().filter(|s| can_redub(s)).map(|s| lips_credits(p, s)).sum::<u64>(),
        "dialogue_chars": pending.iter().map(|s| dialogue(s)).sum::<usize>(),
        // Scenes whose voice was never made or went stale (the voice, its settings or the text changed).
        "voice_pending": scenes.iter().filter(|s| can_redub(s) && s["dub_key"].as_str() != Some(dub_key_for(p, s).as_str())).count(),
        "redub_stale": scenes.iter().filter(|s| can_redub(s) && s["dub_key"].as_str() != Some(dub_key_for(p, s).as_str())).count(),
        "redub_available": scenes.iter().filter(|s| can_redub(s)).count(),
        "redub_unavailable": scenes.iter().filter(|s| s["status"] == "done" && !text(s, "dialogue").trim().is_empty() && !can_redub(s)).count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> Value {
        let mut p = json!({
            "aspect_ratio":"9:16","resolution":"720p",
            "characters":[{"id":"c1","name":"Ana","description":"d","voice_id":"voz1","voice_settings":{"stability":0.5}}],
            "scenes":[
                {"id":"s1","seconds":4,"prompt":"p","character_ids":["c1"],"status":"pending","dialogue":"Hola"},
                {"id":"s2","seconds":5,"prompt":"t","character_ids":[],"status":"pending","source":"card","card":{"kind":"title","title":"Hola"}},
                {"id":"s3","seconds":3,"prompt":"i","character_ids":[],"status":"pending","source":"image"},
            ],
        });
        normalize_project(&mut p);
        p
    }

    #[test]
    fn old_documents_are_completed_with_defaults() {
        let p = project();
        assert_eq!(p["style"]["music"]["volume"], 0.14);
        assert_eq!(p["identity"]["preset"], "swiss");
        assert_eq!(p["scenes"][0]["source"], "clip");
        assert!(p["scenes"][0]["fx"].is_null());
        assert_eq!(p["scenes"][0]["graphic"]["kind"], "none");
        assert_eq!(p["characters"][0]["voice_settings"]["fx"], "studio");
        assert_eq!(p["subtitles"], true);
    }

    #[test]
    fn voice_settings_are_bounded_and_v4_snaps_stability() {
        let v = normalize_voice_settings(
            &json!({"model_id":"eleven_v4","stability":0.4,"volume":9,"speed":0.1,"mode":"x"}),
        );
        assert_eq!(v["stability"], 0.5);
        assert_eq!(v["volume"], 2.0);
        assert_eq!(v["mode"], "sync");
        // a model without expressive tags keeps the exact stability and admits speed
        let m = normalize_voice_settings(
            &json!({"model_id":"eleven_multilingual_v2","stability":0.4,"speed":0.1}),
        );
        assert_eq!(m["stability"], 0.4);
        assert_eq!(m["speed"], 0.7);
        assert_eq!(normalize_voice_settings(&Value::Null)["stability"], 0.5);
        assert_eq!(
            normalize_voice_settings(&json!({"model_id":"nope"}))["model_id"],
            "eleven_v4"
        );
    }

    #[test]
    fn cost_counts_clips_images_and_music_and_cards_are_free() {
        let c = project_cost(&project());
        // clip 4 s * 0.07 = 0.28 + image 0.04 + music 0.08; the card costs nothing
        assert_eq!(c["pending_scenes"], 3);
        assert_eq!(c["estimated_usd"], 0.32);
        assert_eq!(c["music_usd"], 0.08);
        assert_eq!(c["total_usd"], 0.4);
        assert_eq!(c["total_seconds"], 12.0);
        assert_eq!(c["dialogue_chars"], 4);
        let mut done = project();
        done["style"]["music"]["enabled"] = json!(false);
        done["scenes"][0]["status"] = json!("done");
        assert_eq!(project_cost(&done)["total_usd"], 0.04);
    }

    #[test]
    fn a_voice_first_scene_counts_its_heygen_credits_apart_from_the_dollars() {
        let mut p = project();
        assert_eq!(project_cost(&p)["lips_credits"], 0);
        p["characters"][0]["voice_id"] = json!("v");
        p["characters"][0]["voice_settings"] = normalize_voice_settings(&json!({"mode":"lips"}));
        assert_eq!(p["characters"][0]["voice_settings"]["mode"], "lips");
        let c = project_cost(&p);
        assert_eq!(c["lips_credits"], 28, "4 s at 7 credits");
        assert_eq!(c["total_usd"], 0.4);
        assert_eq!(c["lips_redub_credits"], 0);
    }

    #[test]
    fn the_narrator_speaks_only_in_scenes_without_a_character() {
        let mut p = project();
        assert!(speaker_for(&p, &p["scenes"][1]).is_none());
        p["narrator"] = json!({"voice_id":"nar","voice_name":"N","voice_settings":{"mode":"sync"}});
        let narrator = speaker_for(&p, &p["scenes"][1]).unwrap();
        assert_eq!(narrator["voice_id"], "nar");
        assert_eq!(narrator["voice_settings"]["mode"], "narration");
        assert_eq!(speaker_for(&p, &p["scenes"][0]).unwrap()["id"], "c1");
    }

    #[test]
    fn the_dub_key_ignores_the_effect_but_follows_voice_and_text() {
        let mut p = project();
        let before = dub_key_for(&p, &p["scenes"][0]);
        assert_eq!(before.len(), 16);
        p["characters"][0]["voice_settings"]["fx"] = json!("radio");
        assert_eq!(dub_key_for(&p, &p["scenes"][0]), before);
        p["scenes"][0]["dialogue"] = json!("Adiós");
        assert_ne!(dub_key_for(&p, &p["scenes"][0]), before);
        let again = dub_key_for(&p, &p["scenes"][0]);
        p["characters"][0]["voice_id"] = json!("voz2");
        assert_ne!(dub_key_for(&p, &p["scenes"][0]), again);
    }

    /// The fingerprint must equal the TypeScript gateway's for the same reel, so a reel moved between them is not
    /// seen as stale. The value comes from running `dubKeyFor` of the TypeScript implementation on this project.
    #[test]
    fn the_dub_key_matches_the_typescript_implementation() {
        let p = project();
        assert_eq!(dub_key_for(&p, &p["scenes"][0]), "6271f003b72cf97d");
    }

    #[test]
    fn cards_need_their_minimum_content() {
        assert!(normalize_card(&json!({"kind":"title","title":"  Hola   mundo "})).is_some());
        assert!(normalize_card(&json!({"kind":"stat","title":"x"})).is_none());
        assert!(
            normalize_card(&json!({"kind":"stat","value":"73 %","fill":150}))
                .is_some_and(|c| c["fill"] == 100)
        );
        assert!(normalize_card(&json!({"kind":"list","items":[]})).is_none());
        assert!(
            normalize_card(&json!({"kind":"compare","columns":[{"label":"A","text":"x"}]}))
                .is_none()
        );
        assert!(normalize_card(&json!({"kind":"nope","title":"x"})).is_none());
        let c = normalize_card(&json!({"kind":"list","title":"T","items":["a","","b"]})).unwrap();
        assert_eq!(card_text(&c), "T · a · b");
    }

    #[test]
    fn graphics_without_text_vanish_and_braces_are_stripped() {
        assert_eq!(
            normalize_graphic(&json!({"kind":"title","text":""}))["kind"],
            "none"
        );
        assert_eq!(
            normalize_graphic(&json!({"kind":"title","text":"a{b}\\c"}))["text"],
            "abc"
        );
        assert_eq!(
            normalize_graphic(&json!({"kind":"huh","text":"x"}))["kind"],
            "none"
        );
    }

    #[test]
    fn the_look_follows_the_wardrobe_only_with_a_reference_image() {
        let mut p = project();
        p["scenes"][0]["wardrobe"] = json!("traje");
        assert!(!scene_needs_look(&p, &p["scenes"][0]));
        p["characters"][0]["image_path"] = json!("/x.png");
        assert!(scene_needs_look(&p, &p["scenes"][0]));
        let k = look_key_for(&p, &p["scenes"][0]);
        p["scenes"][0]["wardrobe"] = json!("otro");
        assert_ne!(look_key_for(&p, &p["scenes"][0]), k);
        assert_eq!(project_cost(&p)["looks_pending"], 1);
    }
}
