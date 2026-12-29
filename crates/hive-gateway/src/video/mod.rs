//! The video studio: reels made of Gemini clips, graphics cards and moving images, with a cloned or narrated voice,
//! background music and subtitles. The routes are the same `/api/video/*` the TypeScript gateway serves, and the
//! projects live in the same `videoProjects` collection with the same shape.
//!
//! This part holds the project itself: creating, editing (with the rules that keep a paid clip when nothing about
//! it changed), the approval of a cost, and the status. Producing the reel (the Gemini clips, the voice, the music
//! and the final assembly) is built on top of this and answers "not available yet" until it lands.
// Parts of these are only used by the production steps (the ffmpeg chains, the effect of each scene) that come next.
pub(crate) mod cards;
#[allow(dead_code)]
pub(crate) mod characters;
#[allow(dead_code)]
pub(crate) mod eleven;
pub(crate) mod follow;
#[allow(dead_code)]
pub(crate) mod fx;
#[allow(dead_code)]
pub(crate) mod gemini;
#[allow(dead_code)]
pub(crate) mod hiveagents;
pub(crate) mod identity;
pub(crate) mod lips;
#[allow(dead_code)]
pub(crate) mod media;
#[allow(dead_code)]
pub(crate) mod model;
#[allow(dead_code)]
pub(crate) mod produce;
pub(crate) mod prompts;
pub(crate) mod research;
pub(crate) mod tool;
pub(crate) mod voices;
pub(crate) mod writer;

use crate::config::App;
use hivedb_core::{PutOptions, ScanOptions};
use model::*;
use serde_json::{Value, json};

/// A refused request: a message for the person and a code the interface maps to a status.
#[derive(Debug, PartialEq)]
pub(crate) struct StudioError {
    pub message: String,
    pub code: &'static str,
}

fn err<T>(message: impl Into<String>, code: &'static str) -> Result<T, StudioError> {
    Err(StudioError {
        message: message.into(),
        code,
    })
}

fn invalid<T>(message: impl Into<String>) -> Result<T, StudioError> {
    err(message, "invalid")
}

fn status_of(code: &str) -> u16 {
    match code {
        "not_found" => 404,
        "invalid" => 400,
        "not_approved" | "busy" => 409,
        "no_key" => 412,
        "unavailable" => 501,
        _ => 500,
    }
}

fn has_key(app: &App, provider: &str) -> bool {
    app.db
        .col_get("secrets", &format!("provider:{provider}:api_key"))
        .ok()
        .flatten()
        .is_some()
}

/// The studio is on while there is a Gemini key: it is what turns it on and offers the Director agent.
pub(crate) fn enabled(app: &App) -> bool {
    has_key(app, "gemini")
}

// ─── storage ─────────────────────────────────────────────────────────────────

fn short_id() -> String {
    uuid::Uuid::new_v4().to_string().chars().take(8).collect()
}

fn load(app: &App, user: &str, id: &str) -> Result<(Value, u64), StudioError> {
    let missing = || StudioError {
        message: format!("No existe el proyecto de video {id}."),
        code: "not_found",
    };
    let entry = app
        .db
        .col_get(COLLECTION, id)
        .ok()
        .flatten()
        .ok_or_else(missing)?;
    if entry.doc["user_id"] != user {
        return Err(missing());
    }
    let mut doc = entry.doc;
    normalize_project(&mut doc);
    Ok((doc, entry.version))
}

fn list(app: &App, user: &str) -> Vec<Value> {
    let mut all: Vec<Value> = app
        .db
        .col_scan(COLLECTION, &ScanOptions::default())
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.doc)
        .filter(|d| d["user_id"] == user)
        .collect();
    for p in &mut all {
        normalize_project(p);
    }
    all.sort_by_key(|p| std::cmp::Reverse(p["updated_at"].as_u64().unwrap_or(0)));
    all
}

/// Saves with a version check and retries when the background production wrote in between.
fn mutate(
    app: &App,
    user: &str,
    id: &str,
    edit: &dyn Fn(&mut Value) -> Result<(), StudioError>,
) -> Result<Value, StudioError> {
    for attempt in 0..5 {
        let (mut doc, version) = load(app, user, id)?;
        edit(&mut doc)?;
        doc["updated_at"] = json!(now_ms());
        match app.db.col_put(
            COLLECTION,
            id,
            &doc,
            PutOptions {
                expected_version: Some(version),
            },
        ) {
            Ok(_) => return Ok(doc),
            Err(e) if attempt == 4 => {
                return err(format!("No se pudo guardar el proyecto: {e}"), "internal");
            }
            Err(_) => {}
        }
    }
    err("No se pudo guardar el proyecto.", "internal")
}

/// What the interface receives: the project plus its cost, whether it is being produced and the suggested effects.
pub(crate) fn view(p: &Value) -> Value {
    let mut out = p.clone();
    out["cost"] = project_cost(p);
    out["producing"] = json!(produce::is_producing(p["id"].as_str().unwrap_or_default()));
    out["fx_suggestions"] = Value::Array(
        p["scenes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| {
                let text = |k: &str| s[k].as_str().unwrap_or_default().to_owned();
                match fx::suggest(&text("dialogue"), &text("prompt"), &text("setting")) {
                    Some((id, reason)) => json!({"id": id, "reason": reason}),
                    None => Value::Null,
                }
            })
            .collect(),
    );
    out
}

// ─── patches ─────────────────────────────────────────────────────────────────

fn check_aspect(v: &Value) -> Result<String, StudioError> {
    match v.as_str() {
        Some(a) if ASPECT_RATIOS.contains(&a) => Ok(a.to_owned()),
        _ => invalid(format!(
            "Formato inválido: usa {}.",
            ASPECT_RATIOS.join(" o ")
        )),
    }
}

fn check_resolution(v: &Value) -> Result<String, StudioError> {
    match v.as_str() {
        Some(r) if RESOLUTIONS.contains(&r) => Ok(r.to_owned()),
        _ => invalid(format!(
            "Resolución inválida: usa {}.",
            RESOLUTIONS.join(", ")
        )),
    }
}

fn check_seconds(v: &Value, what: &str, max: i64) -> Result<i64, StudioError> {
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    match n {
        Some(n) if n.is_finite() && n >= MIN_CLIP_SECONDS as f64 && n <= max as f64 => {
            Ok(n.round() as i64)
        }
        _ => invalid(format!(
            "{what}: la duración debe estar entre {MIN_CLIP_SECONDS} y {max} s."
        )),
    }
}

fn check_target(v: &Value) -> Result<i64, StudioError> {
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    match n {
        Some(n)
            if n.is_finite() && n >= MIN_CLIP_SECONDS as f64 && n <= MAX_PROJECT_SECONDS as f64 =>
        {
            Ok(n.round() as i64)
        }
        _ => invalid(format!(
            "La duración del reel debe estar entre {MIN_CLIP_SECONDS} y {MAX_PROJECT_SECONDS} s."
        )),
    }
}

fn text_of(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Narrator for scenes without a character; always in narration mode (the voice goes over the clip).
fn make_narrator(patch: &Value, prev: &Value) -> Value {
    let voice = match patch.get("voice_id") {
        None => prev["voice_id"].as_str().map(str::to_owned),
        Some(v) => v.as_str().filter(|s| !s.is_empty()).map(str::to_owned),
    };
    let Some(voice) = voice else {
        return Value::Null;
    };
    let name = match patch.get("voice_name") {
        None => prev["voice_name"].clone(),
        Some(v) => v
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or(Value::Null, |s| json!(s)),
    };
    let mut merged = prev["voice_settings"].clone();
    if let (Some(m), Some(p)) = (merged.as_object_mut(), patch["voice_settings"].as_object()) {
        m.extend(p.clone());
    } else if merged.is_null() {
        merged = patch["voice_settings"].clone();
    }
    let mut settings = normalize_voice_settings(&merged);
    settings["mode"] = json!("narration");
    json!({"voice_id": voice, "voice_name": name, "voice_settings": settings})
}

fn reset_scene(s: &mut Value) {
    for k in [
        "artifact_id",
        "path",
        "interaction_id",
        "error",
        "raw_artifact_id",
        "raw_path",
        "poster_artifact_id",
        "dub_key",
    ] {
        s[k] = Value::Null;
    }
    s["status"] = json!("pending");
    s["captions"] = json!([]);
}

fn merged(base: &Value, patch: &Value) -> Value {
    let mut out = base.clone();
    if let (Some(o), Some(p)) = (out.as_object_mut(), patch.as_object()) {
        for (k, v) in p {
            o.insert(k.clone(), v.clone());
        }
    }
    out
}

fn same(a: &Value, b: &Value) -> bool {
    a == b
}

fn clear_final(p: &mut Value) {
    p["final_artifact_id"] = Value::Null;
    p["final_path"] = Value::Null;
}

fn reset_all_scenes(p: &mut Value) {
    for s in p["scenes"].as_array_mut().into_iter().flatten() {
        reset_scene(s);
    }
}

pub(crate) fn assert_editable(p: &Value) -> Result<(), StudioError> {
    if p["status"] == "producing" {
        return err(
            "El proyecto se está produciendo; espera a que termine.",
            "busy",
        );
    }
    Ok(())
}

fn apply_style(p: &mut Value, style: &Value) {
    let mut cur = p["style"].clone();
    for part in ["subtitles", "transition", "graphics", "trim", "music"] {
        if style[part].is_object() {
            cur[part] = merged(&p["style"][part], &style[part]);
        }
    }
    let next = normalize_reel_style(&cur);
    if !same(&next, &p["style"]) {
        p["style"] = next;
        clear_final(p);
    }
}

fn apply_characters(
    p: &mut Value,
    patch: &[Value],
    final_stale: &mut bool,
) -> Result<(), StudioError> {
    if patch.len() > MAX_CHARACTERS {
        return invalid(format!("Máximo {MAX_CHARACTERS} personajes."));
    }
    let before: Vec<Value> = p["characters"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| json!([c["id"], c["voice_settings"]["fx"]]))
        .collect();
    let prev_chars: Vec<Value> = p["characters"].as_array().cloned().unwrap_or_default();
    let mut next = vec![];
    for c in patch {
        let name = text_of(&c["name"]).trim();
        if name.is_empty() {
            return invalid("Cada personaje necesita un nombre.");
        }
        let prev = c["id"]
            .as_str()
            .and_then(|id| prev_chars.iter().find(|x| x["id"] == id))
            .cloned()
            .unwrap_or(Value::Null);
        let description = cut(text_of(&c["description"]), 2000);
        // A new description means the old image no longer matches and is made again.
        let same_look = !prev.is_null() && prev["description"] == description;
        let voice = match c.get("voice_id") {
            None => prev["voice_id"].as_str().map(str::to_owned),
            Some(v) => v.as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        };
        let voice_name = match (&voice, c.get("voice_name")) {
            (None, _) => Value::Null,
            (Some(_), None) => prev["voice_name"].clone(),
            (Some(_), Some(v)) => v
                .as_str()
                .filter(|s| !s.is_empty())
                .map_or(Value::Null, |s| json!(s)),
        };
        let settings = match c.get("voice_settings") {
            None => prev["voice_settings"].clone(),
            // A new character has nothing to merge with: its own settings are the ones to keep.
            Some(patch) if prev["voice_settings"].is_null() => patch.clone(),
            Some(patch) => merged(&prev["voice_settings"], patch),
        };
        next.push(json!({
            "id": prev["id"].as_str().map_or_else(short_id, str::to_owned),
            "name": cut(name, 60), "description": description,
            "image_artifact_id": if same_look { prev["image_artifact_id"].clone() } else { Value::Null },
            "image_path": if same_look { prev["image_path"].clone() } else { Value::Null },
            // The user's face is the identity: it does not depend on the description and is not lost by editing it.
            "face_artifact_id": prev["face_artifact_id"], "face_path": prev["face_path"],
            "face_consent": prev["face_consent"].as_bool().unwrap_or(false),
            "voice_id": voice, "voice_name": voice_name, "voice_settings": normalize_voice_settings(&settings),
        }));
    }
    p["characters"] = Value::Array(next);
    let valid: Vec<String> = p["characters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect();
    for s in p["scenes"].as_array_mut().into_iter().flatten() {
        let kept: Vec<Value> = s["character_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|id| id.as_str().is_some_and(|i| valid.iter().any(|v| v == i)))
            .cloned()
            .collect();
        s["character_ids"] = Value::Array(kept);
    }
    let after: Vec<Value> = p["characters"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| json!([c["id"], c["voice_settings"]["fx"]]))
        .collect();
    // The voice effect is applied when the audio is assembled: changing it only redoes the join (free).
    if before != after {
        *final_stale = true;
    }
    Ok(())
}

fn apply_scenes(p: &mut Value, patch: &[Value], final_stale: &mut bool) -> Result<(), StudioError> {
    if patch.len() > MAX_SCENES {
        return invalid(format!("Máximo {MAX_SCENES} escenas."));
    }
    let prev_scenes: Vec<Value> = p["scenes"].as_array().cloned().unwrap_or_default();
    let valid: Vec<String> = p["characters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect();
    let mut next = vec![];
    for (i, s) in patch.iter().enumerate() {
        let n = i + 1;
        let prev = s["id"]
            .as_str()
            .and_then(|id| prev_scenes.iter().find(|x| x["id"] == id))
            .cloned()
            .unwrap_or(Value::Null);
        let source = match s.get("source") {
            None => prev["source"].as_str().unwrap_or("clip").to_owned(),
            Some(v) => v
                .as_str()
                .filter(|x| SCENE_SOURCES.contains(x))
                .unwrap_or("clip")
                .to_owned(),
        };
        let card = if source == "card" {
            let raw = if s.get("card").is_none() {
                &prev["card"]
            } else {
                &s["card"]
            };
            match normalize_card(raw) {
                Some(c) => Some(c),
                None => {
                    return invalid(format!(
                        "La escena {n} es una tarjeta de gráficos pero le falta su contenido (tipo y texto)."
                    ));
                }
            }
        } else {
            None
        };
        // A card needs no image description: it describes itself.
        let prompt = match text_of(&s["prompt"]).trim() {
            "" => card.as_ref().map(card_text).unwrap_or_default(),
            t => t.to_owned(),
        };
        if prompt.is_empty() {
            return invalid(format!("La escena {n} no tiene descripción."));
        }
        // Cards and supporting images are scenes WITHOUT a character.
        let ids: Vec<Value> = if source == "clip" {
            s["character_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|id| id.as_str().is_some_and(|i| valid.iter().any(|v| v == i)))
                .take(2)
                .cloned()
                .collect()
        } else {
            vec![]
        };
        let max = if ids.len() == 2 {
            MAX_FRAME_CLIP_SECONDS
        } else {
            MAX_CLIP_SECONDS
        };
        let seconds = check_seconds(&s["seconds"], &format!("Escena {n}"), max)?;
        let pick = |k: &str, max: usize| {
            cut(
                s.get(k)
                    .and_then(Value::as_str)
                    .or(prev[k].as_str())
                    .unwrap_or_default()
                    .trim(),
                max,
            )
        };
        let wardrobe = if source == "clip" {
            pick("wardrobe", 1000)
        } else {
            String::new()
        };
        let setting = pick("setting", 1000);
        let dialogue = pick("dialogue", 1500);
        let graphic = normalize_graphic(if s.get("graphic").is_some() {
            &s["graphic"]
        } else {
            &prev["graphic"]
        });
        let fx = match s.get("fx") {
            None => prev["fx"].clone(),
            Some(v) => match v.as_str().filter(|x| !x.is_empty()) {
                Some(x) => json!(fx::normalize(&json!(x), "none")),
                None => Value::Null,
            },
        };
        let card_value = card.clone().unwrap_or(Value::Null);
        let unchanged = !prev.is_null()
            && prev["prompt"] == prompt
            && prev["seconds"].as_i64() == Some(seconds)
            && prev["character_ids"] == Value::Array(ids.clone())
            && prev["status"] == "done"
            && prev["wardrobe"] == wardrobe
            && prev["setting"] == setting
            && prev["dialogue"] == dialogue
            && prev["source"] == source
            && prev["card"] == card_value;
        // A scene that did not change keeps its clip (nothing is paid twice). The graphic is drawn when joining.
        if unchanged {
            let mut keep = prev.clone();
            if prev["graphic"] != graphic || prev["fx"] != fx {
                *final_stale = true;
                keep["graphic"] = graphic;
                keep["fx"] = fx;
            }
            next.push(keep);
            continue;
        }
        next.push(json!({
            "id": prev["id"].as_str().map_or_else(short_id, str::to_owned), "seconds": seconds, "prompt": cut(&prompt, 4000),
            "character_ids": ids, "status": "pending", "artifact_id": null, "path": null, "interaction_id": null, "cost_usd": 0, "error": null,
            "wardrobe": wardrobe, "setting": setting, "dialogue": dialogue,
            "look_artifact_id": prev["look_artifact_id"], "look_path": prev["look_path"], "look_key": prev["look_key"],
            "captions": [], "graphic": graphic, "raw_artifact_id": null, "raw_path": null, "poster_artifact_id": null, "dub_key": null,
            "fx": fx, "source": source, "card": card_value,
        }));
    }
    p["scenes"] = Value::Array(next);
    Ok(())
}

/// Edits a project. Anything that changes what a paid clip shows cancels the approval and the final reel.
pub(crate) fn update_project(
    app: &App,
    user: &str,
    id: &str,
    patch: &Value,
) -> Result<Value, StudioError> {
    assert_editable(&load(app, user, id)?.0)?;
    mutate(app, user, id, &|p| {
        assert_editable(p)?;
        let (mut cost_changed, mut final_stale) = (false, false);
        if let Some(t) = patch["title"].as_str() {
            let t = cut(t.trim(), 120);
            if !t.is_empty() {
                p["title"] = json!(t);
            }
        }
        if let Some(b) = patch["brief"].as_str() {
            p["brief"] = json!(cut(b, 5000));
        }
        if let Some(s) = patch["script"].as_str() {
            p["script"] = json!(cut(s, 20_000));
        }
        if patch["style"].is_object() {
            apply_style(p, &patch["style"]);
        }
        if let Some(on) = patch["subtitles"].as_bool()
            && p["subtitles"] != on
        {
            // Subtitles are burned when joining the clips: changing them only redoes the join (free).
            p["subtitles"] = json!(on);
            clear_final(p);
        }
        if patch.get("target_seconds").is_some() {
            p["target_seconds"] = json!(check_target(&patch["target_seconds"])?);
        }
        if patch.get("aspect_ratio").is_some() {
            let a = check_aspect(&patch["aspect_ratio"])?;
            if p["aspect_ratio"] != a {
                // A clip generated in another format is of no use to the reel: it is made again.
                p["aspect_ratio"] = json!(a);
                reset_all_scenes(p);
                cost_changed = true;
            }
        }
        if patch.get("resolution").is_some() {
            let r = check_resolution(&patch["resolution"])?;
            if p["resolution"] != r {
                p["resolution"] = json!(r);
                reset_all_scenes(p);
                cost_changed = true;
            }
        }
        if patch["identity"].is_object() {
            // With a new preset it starts from ITS colors and fonts; without one the current identity is adjusted.
            let base = if patch["identity"]["preset"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            {
                patch["identity"].clone()
            } else {
                merged(&p["identity"], &patch["identity"])
            };
            let next = identity::normalize(&base);
            if next != p["identity"] {
                p["identity"] = next.clone();
                // The accent of the graphics follows the identity; cards are drawn with it, so they are made again (they are free).
                p["style"]["graphics"]["accent"] = next["accent"].clone();
                p["style"] = normalize_reel_style(&p["style"]);
                for s in p["scenes"].as_array_mut().into_iter().flatten() {
                    if s["source"] == "card" {
                        reset_scene(s);
                    }
                }
                final_stale = true;
                cost_changed = true;
            }
        }
        if let Some(chars) = patch["characters"].as_array() {
            apply_characters(p, chars, &mut final_stale)?;
        }
        if patch.get("narrator").is_some() {
            let before = p["narrator"]["voice_settings"]["fx"].clone();
            p["narrator"] = if patch["narrator"].is_null() {
                Value::Null
            } else {
                make_narrator(&patch["narrator"], &p["narrator"])
            };
            if before != p["narrator"]["voice_settings"]["fx"] {
                final_stale = true;
            }
        }
        if let Some(scenes) = patch["scenes"].as_array() {
            apply_scenes(p, scenes, &mut final_stale)?;
            cost_changed = true;
        }
        let total: i64 = p["scenes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["seconds"].as_i64())
            .sum();
        if total > MAX_PROJECT_SECONDS {
            return invalid(format!(
                "El reel suma {total} s; el máximo es {MAX_PROJECT_SECONDS} s."
            ));
        }
        if final_stale {
            clear_final(p);
        }
        if cost_changed {
            p["approved_cost_usd"] = Value::Null;
            p["approved_at"] = Value::Null;
            clear_final(p);
        }
        let scenes = p["scenes"].as_array().cloned().unwrap_or_default();
        p["status"] = json!(if scenes.is_empty() {
            "draft"
        } else if scenes.iter().all(|s| s["status"] == "done") && !p["final_path"].is_null() {
            "done"
        } else {
            "ready"
        });
        p["error"] = Value::Null;
        Ok(())
    })
}

pub(crate) fn create_project(app: &App, user: &str, input: &Value) -> Result<Value, StudioError> {
    let title = cut(text_of(&input["title"]).trim(), 120);
    if title.is_empty() {
        return invalid("Falta el título del reel.");
    }
    let target = if input.get("target_seconds").is_none_or(Value::is_null) {
        15
    } else {
        check_target(&input["target_seconds"])?
    };
    let now = now_ms();
    let narrator = if input["narrator"]["voice_id"]
        .as_str()
        .is_some_and(|v| !v.is_empty())
    {
        make_narrator(&input["narrator"], &Value::Null)
    } else {
        Value::Null
    };
    let doc = json!({
        "id": uuid::Uuid::new_v4().to_string(), "user_id": user, "title": title,
        "brief": cut(text_of(&input["brief"]), 5000), "script": "",
        "aspect_ratio": if input.get("aspect_ratio").is_none_or(Value::is_null) { "9:16".to_owned() } else { check_aspect(&input["aspect_ratio"])? },
        "resolution": if input.get("resolution").is_none_or(Value::is_null) { "720p".to_owned() } else { check_resolution(&input["resolution"])? },
        "target_seconds": target, "characters": [], "scenes": [], "status": "draft",
        "approved_cost_usd": null, "music": null, "narrator": narrator,
        "identity": identity::normalize(&input["identity"]),
        "approved_at": null, "spent_usd": 0, "final_artifact_id": null, "final_path": null, "error": null,
        "subtitles": true, "style": normalize_reel_style(&Value::Null), "activity": [], "phase": null,
        "workspace": null, "created_at": now, "updated_at": now,
    });
    let id = doc["id"].as_str().unwrap_or_default().to_owned();
    app.db
        .col_put(COLLECTION, &id, &doc, PutOptions::default())
        .map_err(|e| StudioError {
            message: e.to_string(),
            code: "internal",
        })?;
    // Starting from a saved avatar: its face and voice become the first character.
    if let Some(avatar) = input["avatar_id"].as_str().filter(|a| !a.is_empty()) {
        return characters::apply_avatar(app, user, &id, avatar, None).inspect_err(|_| {
            let _ = app.db.col_delete(COLLECTION, &id);
        });
    }
    Ok(doc)
}

pub(crate) fn delete_project(app: &App, user: &str, id: &str) -> Result<(), StudioError> {
    assert_editable(&load(app, user, id)?.0)?;
    app.db.col_delete(COLLECTION, id).map_err(|e| StudioError {
        message: e.to_string(),
        code: "internal",
    })?;
    Ok(())
}

/// Approving a cost happens only from the interface; the agent's tools cannot.
pub(crate) fn approve_project(app: &App, user: &str, id: &str) -> Result<Value, StudioError> {
    if !enabled(app) {
        return err("Conecta una API key de Gemini en Providers.", "no_key");
    }
    let (p, _) = load(app, user, id)?;
    if p["scenes"].as_array().is_none_or(Vec::is_empty) {
        return invalid("El proyecto no tiene escenas: pide el guion primero.");
    }
    if project_cost(&p)["pending_scenes"] == 0 {
        return invalid("No hay clips pendientes: todo está generado.");
    }
    mutate(app, user, id, &|d| {
        assert_editable(d)?;
        d["approved_cost_usd"] = project_cost(d)["total_usd"].clone();
        d["approved_at"] = json!(now_ms());
        Ok(())
    })
}

pub(crate) fn revoke_approval(app: &App, user: &str, id: &str) -> Result<Value, StudioError> {
    mutate(app, user, id, &|d| {
        d["approved_cost_usd"] = Value::Null;
        d["approved_at"] = Value::Null;
        Ok(())
    })
}

// ─── routes ──────────────────────────────────────────────────────────────────

thread_local! {
    static CURRENT: std::cell::RefCell<Option<std::sync::Arc<App>>> = const { std::cell::RefCell::new(None) };
}

/// The server sets the shared handle of the gateway on the thread that routes a request: the jobs that run in the
/// background keep it (`route` itself only receives a reference).
pub(crate) fn set_current(app: &std::sync::Arc<App>) {
    CURRENT.with(|c| *c.borrow_mut() = Some(app.clone()));
}

/// Forgets the shared handle once the request is routed, so a worker thread never keeps the gateway alive.
pub(crate) fn clear_current() {
    CURRENT.with(|c| *c.borrow_mut() = None);
}

fn current() -> Option<std::sync::Arc<App>> {
    CURRENT.with(|c| c.borrow().clone())
}

pub(crate) fn status(app: &App) -> Value {
    json!({
        "enabled": enabled(app),
        "voice_enabled": has_key(app, "elevenlabs") || has_key(app, "hiveagents"),
        "voice_models": VOICE_MODELS.iter().map(|m| json!({"id":m.0,"label":m.1,"expressive":m.2})).collect::<Vec<_>>(),
        "voice_defaults": default_voice_settings(),
        "voice_preview_max_chars": 300,
        // The «voice first» mode: why it cannot be used here (null when it can) and what it costs.
        "lips_missing": lips::missing(),
        "lips_credits_per_second": LIPS_CREDITS_PER_SECOND,
        "video_model": VIDEO_MODEL_ID,
        "image_model": STUDIO_IMAGE_MODEL,
        "folder": format!("{}/{}", crate::artifacts::output_dir(None).display(), STUDIO_FOLDER),
        "aspect_ratios": ASPECT_RATIOS,
        "resolutions": RESOLUTIONS,
        "price_per_second_usd": {"360p":price_per_second("360p"),"720p":price_per_second("720p"),"1080p":price_per_second("1080p"),"4k":price_per_second("4k")},
        "image_cost_usd": IMAGE_COST_ESTIMATE_USD,
        "limits": {"min_clip_seconds":MIN_CLIP_SECONDS,"max_clip_seconds":MAX_CLIP_SECONDS,"max_project_seconds":MAX_PROJECT_SECONDS,"max_scenes":MAX_SCENES,"max_characters":MAX_CHARACTERS},
        "voice_fx": fx::PRESETS.iter().map(|p| json!({"id":p.id,"label":p.label,"hint":p.hint})).collect::<Vec<_>>(),
        "identity_presets": identity::PRESETS.iter().map(|p| json!({"preset":p.preset,"label":p.label,"mood":p.mood,"bg":p.bg,"fg":p.fg,"accent":p.accent,"heading_font":p.heading_font,"body_font":p.body_font})).collect::<Vec<_>>(),
    })
}

fn reply(result: Result<Value, StudioError>, status: u16) -> (u16, Value) {
    match result {
        Ok(project) => (status, json!({"ok": true, "project": view(&project)})),
        Err(e) => (
            status_of(e.code),
            json!({"ok": false, "error": e.message, "code": e.code}),
        ),
    }
}

/// `/api/video/status` and `/api/video/projects…`. None when the path is not this module's.
pub(crate) fn route(
    app: &App,
    user: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> crate::Result<Option<(u16, Value)>> {
    if method == "GET" && path == "/api/video/status" {
        return Ok(Some((200, status(app))));
    }
    if let Some(reply) = voices::route(app, method, path, body) {
        return Ok(Some(reply));
    }
    if let Some(reply) = characters::route(app, user, method, path, body) {
        return Ok(Some(reply));
    }
    if path.starts_with("/api/video/research") {
        let Some(shared) = current() else {
            return Ok(Some((
                500,
                json!({"ok": false, "error": "El gateway no pudo iniciar la investigación."}),
            )));
        };
        if let Some(reply) = research::route(&shared, user, method, path, body) {
            return Ok(Some(reply));
        }
    }
    if method == "POST" && matches!(path, "/api/video/improve" | "/api/video/script") {
        let Some(shared) = current() else {
            return Ok(Some((
                500,
                json!({"ok": false, "error": "El gateway no pudo llamar al modelo."}),
            )));
        };
        let mut input: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        // The client sends the people of the reel as `characters` (objects with id, name, look and voice): the writer
        // reads them from `characters_detail`. Without this copy it wrote scenes for nobody.
        writer::with_people(&mut input);
        // The model call is async and can take a while: it runs on a small runtime of its own, off the server's.
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(async {
                if path.ends_with("improve") {
                    writer::improve(&shared, user, &input).await
                } else {
                    writer::write_script(&shared, user, &input).await
                }
            });
        return Ok(Some(match result {
            Ok(mut out) => {
                out["ok"] = json!(true);
                (200, out)
            }
            Err(e) => (
                writer::status_of(e.code),
                json!({"ok": false, "error": e.message, "code": e.code}),
            ),
        }));
    }
    let Some(rest) = path.strip_prefix("/api/video/projects") else {
        return Ok(None);
    };
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let json_body = || -> Value { serde_json::from_slice(body).unwrap_or(Value::Null) };
    Ok(Some(match (method, parts.as_slice()) {
        ("GET", []) => (
            200,
            json!({"projects": list(app, user).iter().map(view).collect::<Vec<_>>()}),
        ),
        ("POST", []) => reply(create_project(app, user, &json_body()), 201),
        ("GET", [id]) => match load(app, user, id) {
            Ok((p, _)) => (200, json!({"project": view(&p)})),
            Err(e) => (
                status_of(e.code),
                json!({"ok": false, "error": e.message, "code": e.code}),
            ),
        },
        ("PATCH", [id]) => reply(update_project(app, user, id, &json_body()), 200),
        ("DELETE", [id]) => match delete_project(app, user, id) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (
                status_of(e.code),
                json!({"ok": false, "error": e.message, "code": e.code}),
            ),
        },
        ("POST", [id, "approve"]) => reply(approve_project(app, user, id), 200),
        ("POST", [id, "revoke"]) => reply(revoke_approval(app, user, id), 200),
        ("POST", [id, job @ ("music" | "voice" | "redub" | "produce")]) => {
            // The production runs in the background and needs the shared handle of the gateway (set by the server).
            let Some(shared) = current() else {
                return Ok(Some((
                    500,
                    json!({"ok": false, "error": "El gateway no pudo iniciar la producción."}),
                )));
            };
            reply(
                match *job {
                    "music" => produce::start_music(&shared, user, id),
                    "voice" => produce::start_voice(&shared, user, id),
                    "redub" => produce::start_redub(&shared, user, id),
                    _ => produce::start_production(&shared, user, id),
                },
                202,
            )
        }
        _ => return Ok(None),
    }))
}

#[cfg(test)]
mod produce_tests;
#[cfg(test)]
mod tests;
