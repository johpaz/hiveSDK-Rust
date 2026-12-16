//! `/api/video/voices`: the voices of the person's ElevenLabs account, a short test of a voice with its effect, and
//! cloning a voice from a sample.
use super::{eleven, fx, gemini, hiveagents, media, produce};
use crate::config::App;
use serde_json::{Value, json};

const MAX_PREVIEW_CHARS: usize = 300;

fn status_of(code: &str) -> u16 {
    match code {
        "no_key" => 412,
        "auth" => 502,
        "plan" => 402,
        "invalid" => 400,
        _ => 502,
    }
}

fn error(e: gemini::ApiError) -> (u16, Value) {
    (
        status_of(e.code),
        json!({"ok": false, "error": e.message, "code": e.code}),
    )
}

fn no_key() -> (u16, Value) {
    error(gemini::ApiError::coded(
        "Conecta una API key de ElevenLabs en Providers para usar voces.",
        "no_key",
    ))
}

/// Runs an async ElevenLabs call from the (synchronous) route on its own small runtime.
fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    // The route runs on a blocking thread of the server, where a runtime can be built and driven.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(f)
}

/// The test audio with the effect applied (the same one the reel will have), as MP3.
async fn with_effect(audio: Vec<u8>, effect: &str) -> Vec<u8> {
    if fx::filter(effect).is_empty() {
        return audio;
    }
    let Ok(scratch) = media::Scratch::new("fxp") else {
        return audio;
    };
    let Ok(input) = scratch.write("in.mp3", &audio) else {
        return audio;
    };
    let filter = produce::fx_filter_for_path(effect, &input).await;
    let mut a = media::args(&["-y", "-i", "in.mp3", "-af"]);
    a.push(format!("{filter},alimiter=limit=0.95"));
    a.extend(media::args(&[
        "-c:a",
        "libmp3lame",
        "-b:a",
        "192k",
        "out.mp3",
    ]));
    match media::ffmpeg(&a, Some(scratch.dir())).await {
        Ok((true, _)) => scratch.read("out.mp3").unwrap_or(audio),
        _ => audio,
    }
}

pub(crate) fn route(app: &App, method: &str, path: &str, body: &[u8]) -> Option<(u16, Value)> {
    let path = path.split('?').next().unwrap_or(path);
    Some(match (method, path) {
        ("GET", "/api/video/voices") => {
            let (eleven_key, hive_key) = (gemini::eleven_key(app), hiveagents::key(app));
            if eleven_key.is_none() && hive_key.is_none() {
                return Some((200, json!({"enabled": false, "voices": []})));
            }
            let mut voices = vec![];
            let mut failed = None;
            if let Some(key) = eleven_key {
                match block_on(eleven::list_voices(&key)) {
                    Ok(v) => voices = v,
                    Err(e) => failed = Some(e),
                }
            }
            if let Some(key) = hive_key {
                match block_on(hiveagents::list_voices(app, &key)) {
                    Ok(v) => voices.extend(v),
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            // One service failing does not hide the voices of the other.
            match failed {
                Some(e) if voices.is_empty() => error(e),
                _ => (200, json!({"enabled": true, "voices": voices})),
            }
        }
        ("POST", "/api/video/voices/preview") => {
            let doc: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let voice = doc["voice_id"].as_str().unwrap_or_default().trim();
            let text = doc["text"].as_str().unwrap_or_default().trim();
            let eleven_key = gemini::eleven_key(app);
            if eleven_key.is_none() && hiveagents::key(app).is_none() {
                return Some(no_key());
            }
            if voice.is_empty() {
                return Some(error(gemini::ApiError::coded(
                    "Elige una voz para probarla.",
                    "invalid",
                )));
            }
            if text.is_empty() {
                return Some(error(gemini::ApiError::coded(
                    "Escribe una frase corta para probar la voz.",
                    "invalid",
                )));
            }
            if text.chars().count() > MAX_PREVIEW_CHARS {
                return Some(error(gemini::ApiError::coded(
                    format!("La prueba admite hasta {MAX_PREVIEW_CHARS} caracteres."),
                    "invalid",
                )));
            }
            let settings = &doc["settings"];
            let effect = fx::normalize(&settings["fx"], "none");
            // The effect chosen is heard in the test (in the reel it is applied when the audio is assembled).
            match block_on(async {
                let audio =
                    hiveagents::speak(app, eleven_key.as_deref(), voice, text, settings).await?;
                Ok::<_, gemini::ApiError>(with_effect(audio, &effect).await)
            }) {
                Ok(audio) => (
                    200,
                    json!({"ok": true, "mime": if hiveagents::is_voice(voice) { "audio/wav" } else { "audio/mpeg" }, "audio": base64_encode(&audio)}),
                ),
                Err(e) => error(e),
            }
        }
        ("POST", "/api/video/voices/clone") => {
            // The sample travels as base64 in `audio`; the confirmation that the voice is the person's in `consent`.
            let doc: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let Some(key) = gemini::eleven_key(app) else {
                return Some(no_key());
            };
            let bytes = gemini::unb64(doc["audio"].as_str().unwrap_or_default());
            match block_on(eleven::clone_voice(
                &key,
                doc["name"].as_str().unwrap_or_default(),
                &bytes,
                doc["mime_type"].as_str().unwrap_or("audio/mpeg"),
                doc["consent"] == true,
            )) {
                Ok(voice) => (201, json!({"ok": true, "voice": voice})),
                Err(e) => error(e),
            }
        }
        _ => return None,
    })
}

pub(super) fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
