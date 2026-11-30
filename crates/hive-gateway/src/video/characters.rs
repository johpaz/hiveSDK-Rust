//! Characters with a face, the generated avatar sheet and the «Mis avatares» library.
//!
//! A face the person uploads is the identity of a character (never altered); without one, Nano Banana draws a
//! reference sheet from the description. Every face with consent is also kept in the library `studioAvatars`, so it can
//! start any reel without uploading the photo again. The library only points to the file already in the person's
//! folder: removing an avatar never deletes the photo.

use super::gemini::{self, Reference};
use super::model::*;
use super::{
    StudioError, assert_editable, clear_final, cut, err, invalid, load, mutate, reset_scene,
    short_id, view,
};
use crate::config::App;
use hivedb_core::{PutOptions, ScanOptions};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const AVATARS: &str = "studioAvatars";
const IMAGES_FOLDER: &str = "estudio-videos/imagenes";
pub const MAX_FACE_BYTES: usize = 10 * 1024 * 1024;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

/// The type of a photo by its content (not its extension): JPEG, PNG or WebP.
pub(crate) fn sniff_image(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(&[0x89, 0x50, 0x4e, 0x47]) {
        Some("image/png")
    } else if b.len() > 11 && &b[0..4] == b"RIFF" && &b[8..10] == b"WE" {
        Some("image/webp")
    } else {
        None
    }
}

fn read_reference(path: &str) -> Option<Reference> {
    if path.is_empty() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mime = if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    };
    Some((bytes, mime.to_owned()))
}

pub(crate) fn character_prompt(c: &Value, has_face: bool) -> String {
    let (name, description) = (text(&c["name"]), text(&c["description"]));
    if has_face {
        format!(
            "Character reference sheet for a short vertical video, based on the person in the attached reference photo. Keep their face, skin tone, hair and facial features EXACTLY identical to the photo; do not beautify or alter the face. Full body, centered, clean simple background, neutral standing pose. Character: {name}. Base outfit and style: {description}"
        )
    } else {
        format!(
            "Character reference sheet image for a short vertical video. Single character, full body, centered, clean simple background, consistent design that can be reused across many scenes. Character: {name}. {description}"
        )
    }
    .trim()
    .to_owned()
}

/// Redoes what depended on a character's identity: its scenes' clips, the final reel and the approval.
fn invalidate_character(d: &mut Value, id: &str) {
    for s in d["scenes"].as_array_mut().into_iter().flatten() {
        let mine = s["character_ids"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == id));
        if mine {
            reset_scene(s);
        }
    }
    clear_final(d);
    d["approved_cost_usd"] = Value::Null;
    d["approved_at"] = Value::Null;
}

fn character_index(p: &Value, id: &str) -> Result<usize, StudioError> {
    p["characters"]
        .as_array()
        .and_then(|a| a.iter().position(|c| c["id"] == id))
        .map_or_else(
            || {
                err(
                    format!("El proyecto no tiene el personaje {id}."),
                    "not_found",
                )
            },
            Ok,
        )
}

fn workspace(p: &Value) -> Option<PathBuf> {
    p["workspace"]
        .as_str()
        .filter(|w| !w.is_empty())
        .map(PathBuf::from)
}

fn save_image(
    app: &App,
    user: &str,
    p: &Value,
    bytes: &[u8],
    mime: &str,
    kind: &str,
    label: &str,
) -> Result<(String, String), StudioError> {
    let ws = workspace(p);
    let doc = crate::artifacts::create(
        app,
        bytes,
        mime,
        kind,
        user,
        None,
        crate::artifacts::Visible {
            workspace: ws.as_deref(),
            folder: IMAGES_FOLDER,
            label,
        },
    )
    .map_err(|e| StudioError {
        message: e.to_string(),
        code: "internal",
    })?;
    Ok((text(&doc["id"]).to_owned(), text(&doc["path"]).to_owned()))
}

/// Draws the character's reference sheet with Nano Banana (using the face as a reference when there is one).
pub(crate) fn generate_character_image(
    app: &App,
    user: &str,
    project_id: &str,
    character_id: &str,
) -> Result<Value, StudioError> {
    let (p, _) = load(app, user, project_id)?;
    assert_editable(&p)?;
    let at = character_index(&p, character_id)?;
    let character = p["characters"][at].clone();
    let Some(key) = gemini::gemini_key(app) else {
        return err("Conecta una API key de Gemini en Providers.", "no_key");
    };
    let face = read_reference(text(&character["face_path"]));
    let refs: Vec<Reference> = face.iter().cloned().collect();
    let aspect = if p["aspect_ratio"] == "9:16" {
        "9:16"
    } else {
        "16:9"
    };
    let prompt = character_prompt(&character, face.is_some());
    let (bytes, mime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| StudioError {
            message: e.to_string(),
            code: "internal",
        })?
        .block_on(gemini::generate_image(&key, &prompt, aspect, &refs))
        .map_err(|e| StudioError {
            message: e.message,
            code: "upstream",
        })?;
    let label = format!("{} {}", text(&p["title"]), text(&character["name"]));
    let (art, path) = save_image(app, user, &p, &bytes, &mime, "generated_image", &label)?;
    let id = character_id.to_owned();
    mutate(app, user, project_id, &move |d| {
        let Ok(i) = character_index(d, &id) else {
            return Ok(());
        };
        d["characters"][i]["image_artifact_id"] = json!(art);
        d["characters"][i]["image_path"] = json!(path);
        d["spent_usd"] = json!(round4(
            d["spent_usd"].as_f64().unwrap_or(0.0) + IMAGE_COST_ESTIMATE_USD
        ));
        // With a face the identity stays the photo; without it the sheet is the identity, so scenes made with another are redone.
        if d["characters"][i]["face_path"].is_null() {
            invalidate_character(d, &id);
        }
        Ok(())
    })
}

/// Saves the photo the person uploads as the identity of a character. It needs the confirmation that the face is
/// theirs or that they have the permission of that person: that is what prevents impersonation.
pub(crate) fn set_character_face(
    app: &App,
    user: &str,
    project_id: &str,
    character_id: &str,
    bytes: &[u8],
    consent: bool,
) -> Result<Value, StudioError> {
    let (p, _) = load(app, user, project_id)?;
    assert_editable(&p)?;
    let at = character_index(&p, character_id)?;
    if !consent {
        return invalid(
            "Confirma que el rostro es tuyo o que tienes permiso de la persona para usarlo antes de subir la foto.",
        );
    }
    if bytes.is_empty() {
        return invalid("La imagen está vacía.");
    }
    if bytes.len() > MAX_FACE_BYTES {
        return invalid("La imagen pesa más de 10 MB.");
    }
    let Some(mime) = sniff_image(bytes) else {
        return invalid("Sube una imagen JPEG, PNG o WebP.");
    };
    let label = format!(
        "{} {} rostro",
        text(&p["title"]),
        text(&p["characters"][at]["name"])
    );
    let (art, path) = save_image(app, user, &p, bytes, mime, "uploaded_image", &label)?;
    let id = character_id.to_owned();
    let updated = mutate(app, user, project_id, &move |d| {
        let Ok(i) = character_index(d, &id) else {
            return Ok(());
        };
        d["characters"][i]["face_artifact_id"] = json!(art);
        d["characters"][i]["face_path"] = json!(path);
        d["characters"][i]["face_consent"] = json!(true);
        invalidate_character(d, &id);
        Ok(())
    })?;
    sync_avatars(app, user, &updated, Some(character_id));
    Ok(updated)
}

pub(crate) fn clear_character_face(
    app: &App,
    user: &str,
    project_id: &str,
    character_id: &str,
) -> Result<Value, StudioError> {
    let (p, _) = load(app, user, project_id)?;
    assert_editable(&p)?;
    let id = character_id.to_owned();
    mutate(app, user, project_id, &move |d| {
        let i = character_index(d, &id)?;
        d["characters"][i]["face_artifact_id"] = Value::Null;
        d["characters"][i]["face_path"] = Value::Null;
        d["characters"][i]["face_consent"] = json!(false);
        invalidate_character(d, &id);
        Ok(())
    })
}

// ─── Library ────────────────────────────────────────────────────────────────

fn scan_avatars(app: &App) -> Vec<(Value, u64)> {
    app.db
        .col_scan(AVATARS, &ScanOptions::default())
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.doc, e.version))
        .collect()
}

fn avatar_view(a: &Value) -> Value {
    let mut v = a.clone();
    v["voice_settings"] = normalize_voice_settings(&a["voice_settings"]);
    v["available"] = json!(Path::new(text(&a["face_path"])).exists());
    v
}

pub(crate) fn list_avatars(app: &App, user: &str) -> Vec<Value> {
    backfill(app, user);
    let mut mine: Vec<Value> = scan_avatars(app)
        .into_iter()
        .map(|(d, _)| d)
        .filter(|d| d["user_id"] == user)
        .collect();
    mine.sort_by_key(|a| std::cmp::Reverse(a["updated_at"].as_u64().unwrap_or(0)));
    mine.iter().map(avatar_view).collect()
}

fn sha_of(app: &App, artifact_id: &str) -> Option<String> {
    let row = app.db.col_get("artifacts", artifact_id).ok().flatten()?;
    row.doc["sha256"].as_str().map(str::to_owned)
}

/// Saves (or updates) the avatar of a face. It is identified by the CONTENT of the photo: uploading the same face in
/// several reels never duplicates the entry, and the last name and voice become the library's. Needs the consent.
pub(crate) fn upsert_avatar(app: &App, user: &str, c: &Value) -> Option<Value> {
    let (art, path) = (text(&c["face_artifact_id"]), text(&c["face_path"]));
    if art.is_empty() || path.is_empty() || c["face_consent"] != true {
        return None;
    }
    let mine: Vec<(Value, u64)> = scan_avatars(app)
        .into_iter()
        .filter(|(d, _)| d["user_id"] == user)
        .collect();
    let hash = sha_of(app, art);
    let existing = mine
        .iter()
        .find(|(d, _)| d["face_artifact_id"] == art)
        .or_else(|| {
            let h = hash.as_ref()?;
            mine.iter()
                .find(|(d, _)| sha_of(app, text(&d["face_artifact_id"])).as_ref() == Some(h))
        });
    let now = now_ms();
    let keep_file = existing.is_some_and(|(d, _)| Path::new(text(&d["face_path"])).exists());
    let old = existing.map(|(d, _)| d);
    let name = {
        let n = text(&c["name"]).trim();
        if n.is_empty() {
            old.map_or("Mi avatar", |d| text(&d["name"]))
        } else {
            n
        }
    };
    let (face_art, face_path) = match (keep_file, old) {
        (true, Some(d)) => (d["face_artifact_id"].clone(), d["face_path"].clone()),
        _ => (json!(art), json!(path)),
    };
    let voice_id = c["voice_id"].as_str().filter(|v| !v.is_empty());
    let id = old.map_or_else(
        || uuid::Uuid::new_v4().to_string(),
        |d| text(&d["id"]).to_owned(),
    );
    let doc = json!({
        "id": id, "user_id": user, "name": cut(name, 60),
        "description": cut(text(&c["description"]), 2000),
        "face_artifact_id": face_art, "face_path": face_path,
        "voice_id": voice_id, "voice_name": if voice_id.is_some() { c["voice_name"].clone() } else { Value::Null },
        "voice_settings": normalize_voice_settings(&c["voice_settings"]),
        "created_at": old.map_or(json!(now), |d| d["created_at"].clone()), "updated_at": now,
    });
    let opts = PutOptions {
        expected_version: existing.map(|(_, v)| *v),
    };
    app.db.col_put(AVATARS, &id, &doc, opts).ok()?;
    Some(doc)
}

fn sync_avatars(app: &App, user: &str, p: &Value, only: Option<&str>) {
    for c in p["characters"].as_array().into_iter().flatten() {
        if only.is_some_and(|o| c["id"] != o) {
            continue;
        }
        let _ = upsert_avatar(app, user, c);
    }
}

/// Picks up the faces uploaded before the library existed. Idempotent: a face already saved is not duplicated.
fn backfill(app: &App, user: &str) {
    use std::sync::{Mutex, OnceLock};
    static DONE: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let done = DONE.get_or_init(Default::default);
    if !done
        .lock()
        .is_ok_and(|mut s| s.insert(format!("{}:{user}", app.home.display())))
    {
        return;
    }
    let mut mine = super::list(app, user);
    mine.sort_by_key(|p| p["updated_at"].as_u64().unwrap_or(0));
    for p in &mine {
        for c in p["characters"].as_array().into_iter().flatten() {
            if Path::new(text(&c["face_path"])).exists() {
                let _ = upsert_avatar(app, user, c);
            }
        }
    }
}

fn mine_avatar(app: &App, user: &str, id: &str) -> Result<(Value, u64), StudioError> {
    match app.db.col_get(AVATARS, id).ok().flatten() {
        Some(e) if e.doc["user_id"] == user => Ok((e.doc, e.version)),
        _ => err(format!("No existe el avatar {id}."), "not_found"),
    }
}

pub(crate) fn rename_avatar(
    app: &App,
    user: &str,
    id: &str,
    patch: &Value,
) -> Result<Value, StudioError> {
    let (mut doc, version) = mine_avatar(app, user, id)?;
    if let Some(n) = patch["name"].as_str() {
        if n.trim().is_empty() {
            return invalid("El avatar necesita un nombre.");
        }
        doc["name"] = json!(cut(n.trim(), 60));
    }
    if let Some(d) = patch["description"].as_str() {
        doc["description"] = json!(cut(d, 2000));
    }
    doc["updated_at"] = json!(now_ms());
    app.db
        .col_put(
            AVATARS,
            id,
            &doc,
            PutOptions {
                expected_version: Some(version),
            },
        )
        .map_err(|e| StudioError {
            message: e.to_string(),
            code: "internal",
        })?;
    Ok(avatar_view(&doc))
}

/// Removes the avatar from the library. The photo stays in the person's folder.
pub(crate) fn delete_avatar(app: &App, user: &str, id: &str) -> Result<(), StudioError> {
    mine_avatar(app, user, id)?;
    app.db.col_delete(AVATARS, id).map_err(|e| StudioError {
        message: e.to_string(),
        code: "internal",
    })?;
    Ok(())
}

/// Puts a saved avatar in a project: its face (without uploading it again), its name and its voice. With
/// `character_id` it replaces that character; without it a new one is added.
pub(crate) fn apply_avatar(
    app: &App,
    user: &str,
    project_id: &str,
    avatar_id: &str,
    character_id: Option<&str>,
) -> Result<Value, StudioError> {
    let (p, _) = load(app, user, project_id)?;
    assert_editable(&p)?;
    let (avatar, _) = mine_avatar(app, user, avatar_id)?;
    if !Path::new(text(&avatar["face_path"])).exists() {
        return invalid(format!(
            "La foto de «{}» ya no está en tu carpeta ({}). Súbela de nuevo.",
            text(&avatar["name"]),
            text(&avatar["face_path"])
        ));
    }
    if let Some(id) = character_id {
        character_index(&p, id)?;
    } else if p["characters"].as_array().map_or(0, Vec::len) >= MAX_CHARACTERS {
        return invalid(format!("Máximo {MAX_CHARACTERS} personajes."));
    }
    let character_id = character_id.map(str::to_owned);
    mutate(app, user, project_id, &move |d| {
        let fill = |c: &mut Value| {
            c["face_artifact_id"] = avatar["face_artifact_id"].clone();
            c["face_path"] = avatar["face_path"].clone();
            c["face_consent"] = json!(true);
            c["voice_id"] = avatar["voice_id"].clone();
            c["voice_name"] = avatar["voice_name"].clone();
            c["voice_settings"] = normalize_voice_settings(&avatar["voice_settings"]);
        };
        if let Some(id) = &character_id {
            let i = character_index(d, id)?;
            let c = &mut d["characters"][i];
            fill(c);
            // The avatar's name replaces the provisional one; one the person already wrote is respected.
            let name = text(&c["name"]).trim();
            if name.is_empty() || name == "Protagonista" {
                c["name"] = avatar["name"].clone();
            }
            if text(&c["description"]).trim().is_empty() {
                c["description"] = avatar["description"].clone();
            }
            invalidate_character(d, id);
        } else {
            let mut c = json!({
                "id": short_id(), "name": avatar["name"], "description": avatar["description"],
                "image_artifact_id": null, "image_path": null, "face_artifact_id": null, "face_path": null,
                "face_consent": false, "voice_id": null, "voice_name": null,
                "voice_settings": normalize_voice_settings(&avatar["voice_settings"]),
            });
            fill(&mut c);
            if let Some(a) = d["characters"].as_array_mut() {
                a.push(c);
            }
        }
        Ok(())
    })
}

/// `/api/video/avatars…` and the character/avatar routes of a project. None when the path is not for this module.
pub(crate) fn route(
    app: &App,
    user: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    let json_body = || -> Value { serde_json::from_slice(body).unwrap_or(Value::Null) };
    let project = |r: Result<Value, StudioError>| match r {
        Ok(p) => (200, json!({"ok": true, "project": view(&p)})),
        Err(e) => (
            super::status_of(e.code),
            json!({"ok": false, "error": e.message, "code": e.code}),
        ),
    };
    if let Some(rest) = path.strip_prefix("/api/video/avatars") {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        let fail = |e: StudioError| {
            (
                super::status_of(e.code),
                json!({"ok": false, "error": e.message, "code": e.code}),
            )
        };
        return match (method, parts.as_slice()) {
            ("GET", []) => Some((200, json!({"avatars": list_avatars(app, user)}))),
            ("PATCH", [id]) => Some(match rename_avatar(app, user, id, &json_body()) {
                Ok(a) => (200, json!({"ok": true, "avatar": a})),
                Err(e) => fail(e),
            }),
            ("DELETE", [id]) => Some(match delete_avatar(app, user, id) {
                Ok(()) => (200, json!({"ok": true})),
                Err(e) => fail(e),
            }),
            _ => None,
        };
    }
    let rest = path.strip_prefix("/api/video/projects/")?;
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (method, parts.as_slice()) {
        // Apply a saved avatar: the optional body `{"character": "<id>"}` replaces that character.
        ("POST", [pid, "avatars", aid]) => {
            let b = json_body();
            Some(project(apply_avatar(
                app,
                user,
                pid,
                aid,
                b["character"].as_str(),
            )))
        }
        ("POST", [pid, "characters", cid, "image"]) => {
            Some(project(generate_character_image(app, user, pid, cid)))
        }
        // The photo travels as `{"image_b64": "...", "consent": true}`.
        ("POST", [pid, "characters", cid, "face"]) => {
            let b = json_body();
            let bytes = gemini::unb64(text(&b["image_b64"]));
            Some(project(set_character_face(
                app,
                user,
                pid,
                cid,
                &bytes,
                b["consent"] == true,
            )))
        }
        ("DELETE", [pid, "characters", cid, "face"]) => {
            Some(project(clear_character_face(app, user, pid, cid)))
        }
        _ => None,
    }
}
