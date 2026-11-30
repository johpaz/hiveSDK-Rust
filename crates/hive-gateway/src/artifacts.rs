//! Files the agent creates for the person (a generated image, a downloaded attachment, a capture).
//!
//! The rule: what Hive creates for someone is **visible on their computer**, in the agent's own folder (its
//! `workspace`) or, if it has none, in `~/Hive` (`HIVE_OUTPUT_DIR` overrides it); never hidden next to the
//! database. Each kind has a fixed subfolder (`imagenes`, `descargas`, `capturas`, `reuniones`) and a readable
//! name (`2026-11-24_2158_abeja-robot.jpg`) that never overwrites another file.
//!
//! The record goes in the same `artifacts` collection the TypeScript gateway uses, with the same shape, so an
//! artifact made by either gateway can be read by the other when they share one HiveDB. The database keeps the
//! path; if the person moves or deletes the file, the reference is left without content (and says so).
use crate::config::App;
use base64::{Engine, engine::general_purpose::STANDARD};
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const COLLECTION: &str = "artifacts";
/// Key of a body that is bytes, not JSON (see [`binary`] and `server::respond`).
const BINARY: &str = "$binary";
/// Largest file the gateway will serve or store as an artifact.
pub(crate) const MAX_BYTES: usize = 200 * 1024 * 1024;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A route reply that is bytes with a content type: the body of `GET /api/artifacts/<id>/download`.
pub(crate) fn binary(mime: &str, bytes: &[u8], etag: &str) -> Value {
    json!({BINARY: {"mime":mime,"base64":STANDARD.encode(bytes),"etag":etag}})
}

/// The bytes inside a [`binary`] reply, if `value` is one: `(mime, bytes, etag)`.
pub(crate) fn decode_binary(value: &Value) -> Option<(String, Vec<u8>, String)> {
    let inner = value.get(BINARY)?;
    let bytes = STANDARD.decode(inner["base64"].as_str()?).ok()?;
    Some((
        inner["mime"].as_str()?.to_owned(),
        bytes,
        inner["etag"].as_str().unwrap_or_default().to_owned(),
    ))
}

/// Where the person finds what Hive creates: the agent's workspace, else `HIVE_OUTPUT_DIR`, else `~/Hive`.
pub(crate) fn output_dir(workspace: Option<&Path>) -> PathBuf {
    if let Some(workspace) = workspace {
        return workspace.to_path_buf();
    }
    let expand = |raw: &str| match raw.strip_prefix('~') {
        Some(rest) => std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(rest.trim_start_matches('/')))
            .unwrap_or_else(|| PathBuf::from(raw)),
        None => PathBuf::from(raw),
    };
    match std::env::var("HIVE_OUTPUT_DIR") {
        Ok(raw) if !raw.trim().is_empty() => expand(raw.trim()),
        _ => expand("~/Hive"),
    }
}

/// `2026-11-24_2158_abeja-robot-con-casco`: the local date, the time and a readable slug of the label.
pub(crate) fn visible_base(label: &str, now: chrono::DateTime<chrono::Local>) -> String {
    let stamp = now.format("%Y-%m-%d_%H%M").to_string();
    let mut slug = String::new();
    for ch in label.chars().flat_map(fold) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        stamp
    } else {
        format!("{stamp}_{slug}")
    }
}

/// Spanish accents folded to their plain letter, so a slug stays readable.
fn fold(ch: char) -> impl Iterator<Item = char> {
    let plain = match ch {
        'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' | 'Ä' | 'Â' => 'a',
        'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'Ó' | 'Ò' | 'Ö' | 'Ô' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
        'ñ' | 'Ñ' => 'n',
        other => other,
    };
    std::iter::once(plain)
}

fn extension(mime: &str, hint: Option<&str>) -> String {
    if let Some(hint) = hint {
        let clean = hint.trim_start_matches('.').to_ascii_lowercase();
        if !clean.is_empty() && clean.len() <= 8 && clean.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return clean;
        }
    }
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "audio/wav" => "wav",
        _ => "bin",
    }
    .to_owned()
}

/// The real type of an image by its first bytes, whatever the provider said.
pub(crate) fn sniff_image(bytes: &[u8], fallback: &str) -> String {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        return fallback.to_owned();
    }
    .to_owned()
}

/// Where a visible artifact is written and how it is named.
pub(crate) struct Visible<'a> {
    pub workspace: Option<&'a Path>,
    /// Fixed subfolder: `imagenes`, `descargas`, `capturas`, `reuniones`.
    pub folder: &'a str,
    /// Text the file name is made from (the prompt, the attachment name…).
    pub label: &'a str,
}

/// Save `bytes` in the person's visible folder and record it. Returns the artifact document.
pub(crate) fn create(
    app: &App,
    bytes: &[u8],
    mime: &str,
    kind: &str,
    user: &str,
    extension_hint: Option<&str>,
    visible: Visible<'_>,
) -> crate::Result<Value> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err("el archivo está vacío o supera los 200 MB".into());
    }
    // A folder may be nested (`estudio-videos/videos`); each part is cleaned on its own.
    let folder: PathBuf = visible
        .folder
        .split('/')
        .map(|part| {
            part.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect::<String>()
        })
        .filter(|part| !part.is_empty())
        .collect();
    let directory = output_dir(visible.workspace).join(folder);
    std::fs::create_dir_all(&directory)?;
    let base = visible_base(visible.label, chrono::Local::now());
    let extension = extension(mime, extension_hint);
    let mut path = None;
    for attempt in 0..1000 {
        let name = if attempt == 0 {
            format!("{base}.{extension}")
        } else {
            format!("{base}-{}.{extension}", attempt + 1)
        };
        let candidate = directory.join(name);
        // `create_new`: never overwrites a file the person already has.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(bytes)?;
                path = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let path = path.ok_or("hay demasiados archivos con ese nombre")?;
    let id = uuid::Uuid::new_v4().to_string();
    let at = now_ms();
    let doc = json!({
        "id":id,"run_id":null,"task_id":null,"user_id":user,"kind":kind,
        "path":path.to_string_lossy(),"mime_type":mime,"size":bytes.len(),
        "sha256":hex::encode(Sha256::digest(bytes)),"width":null,"height":null,
        "status":"active","created_at":at,"expires_at":null,"expired_at":null,
    });
    if let Err(error) = app.db.col_put(
        COLLECTION,
        &id,
        &doc,
        PutOptions {
            expected_version: Some(0),
        },
    ) {
        let _ = std::fs::remove_file(&path);
        return Err(error.into());
    }
    Ok(doc)
}

/// The bytes and type of an artifact for a tool that attaches or uploads it. The owner of the artifact or the
/// administrator may use it; a file the person moved or deleted is simply not there.
pub(crate) fn read(app: &App, user: &str, id: &str) -> Option<(Vec<u8>, String)> {
    uuid::Uuid::parse_str(id).ok()?;
    let doc = app.db.col_get(COLLECTION, id).ok()??.doc;
    if doc["status"] != "active"
        || (doc["user_id"] != user && app.owner_id().ok().as_deref() != Some(user))
    {
        return None;
    }
    let bytes = std::fs::read(doc["path"].as_str()?).ok()?;
    (bytes.len() <= MAX_BYTES).then(|| {
        (
            bytes,
            doc["mime_type"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .to_owned(),
        )
    })
}

/// `GET /api/artifacts/<id>/download`: the file's bytes. Anyone but the administrator reaches only their own.
pub(crate) fn route(
    app: &App,
    user: &str,
    admin: bool,
    method: &str,
    path: &str,
) -> crate::Result<Option<(u16, Value)>> {
    let Some(id) = path
        .strip_prefix("/api/artifacts/")
        .and_then(|rest| rest.strip_suffix("/download"))
    else {
        return Ok(None);
    };
    if method != "GET" {
        return Ok(Some((405, json!({"error":"Método no permitido"}))));
    }
    // An id is a UUID: refusing anything else keeps odd text out of the lookup.
    if uuid::Uuid::parse_str(id).is_err() {
        return Ok(Some((404, json!({"error":"Artefacto no encontrado"}))));
    }
    let Some(row) = app.db.col_get(COLLECTION, id)? else {
        return Ok(Some((404, json!({"error":"Artefacto no encontrado"}))));
    };
    let doc = row.doc;
    if (!admin && doc["user_id"] != user) || doc["status"] != "active" {
        return Ok(Some((404, json!({"error":"Artefacto no encontrado"}))));
    }
    let Some(file) = doc["path"].as_str() else {
        return Ok(Some((404, json!({"error":"Artefacto no encontrado"}))));
    };
    let bytes = match std::fs::read(file) {
        Ok(bytes) if bytes.len() <= MAX_BYTES => bytes,
        Ok(_) => {
            return Ok(Some((
                413,
                json!({"error":"El archivo es demasiado grande"}),
            )));
        }
        Err(_) => {
            return Ok(Some((
                404,
                json!({"error":"El archivo ya no está en su carpeta (se movió o se borró)"}),
            )));
        }
    };
    let mime = doc["mime_type"]
        .as_str()
        .unwrap_or("application/octet-stream");
    // The hash recorded at creation is the ETag: the file is not edited by Hive, so it identifies it.
    let etag = format!("\"{}\"", doc["sha256"].as_str().unwrap_or_default());
    Ok(Some((200, binary(mime, &bytes, &etag))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn names_are_readable_and_safe() {
        let now = chrono::Local
            .with_ymd_and_hms(2026, 11, 24, 21, 58, 0)
            .unwrap();
        assert_eq!(
            visible_base("¡Una abeja ROBOT con casco!", now),
            "2026-11-24_2158_una-abeja-robot-con-casco"
        );
        assert_eq!(
            visible_base("  ../../etc/passwd  ", now),
            "2026-11-24_2158_etc-passwd"
        );
        assert_eq!(visible_base("!!!", now), "2026-11-24_2158");
        assert_eq!(
            visible_base("Niño canción", now),
            "2026-11-24_2158_nino-cancion"
        );
    }

    #[test]
    fn the_type_is_read_from_the_bytes() {
        assert_eq!(
            sniff_image(&[0xff, 0xd8, 0xff, 0xe0], "image/png"),
            "image/jpeg"
        );
        assert_eq!(
            sniff_image(&[0x89, 0x50, 0x4e, 0x47, 0], "image/jpeg"),
            "image/png"
        );
        assert_eq!(sniff_image(b"nope", "image/png"), "image/png");
    }

    #[test]
    fn a_binary_reply_round_trips() {
        let value = binary("image/png", &[1, 2, 3], "\"abc\"");
        assert_eq!(
            decode_binary(&value),
            Some(("image/png".into(), vec![1, 2, 3], "\"abc\"".into()))
        );
        assert_eq!(decode_binary(&json!({"ok":true})), None);
    }

    #[test]
    fn the_workspace_wins_over_the_default_folder() {
        assert_eq!(
            output_dir(Some(Path::new("/tmp/ws"))),
            PathBuf::from("/tmp/ws")
        );
    }
}
