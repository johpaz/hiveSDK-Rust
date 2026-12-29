//! The voices of the HiveAgents provider: the list (`GET /v1/audio/voices`) and text to speech
//! (`POST /v1/audio/speech`), on the same domain and with the same key as its models. Its voice ids travel
//! with the `hiveagents:` prefix so a reel can tell them from ElevenLabs ones.
use super::gemini::{ApiError, ApiResult, unb64};
use crate::config::{self, App};
use serde_json::{Value, json};
use std::time::Duration;

pub const PREFIX: &str = "hiveagents:";
/// Speech models of the service, in the order they are tried.
const MODELS: [&str; 2] = ["kokoro", "qwen3-tts"];
const DEFAULT_BASE: &str = "https://llm.hiveagents.io";

#[cfg(test)]
pub(crate) static TEST_BASE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) fn is_voice(id: &str) -> bool {
    id.starts_with(PREFIX)
}

pub(crate) fn key(app: &App) -> Option<String> {
    config::secret(&app.db, &app.home, "provider:hiveagents:api_key")
        .ok()
        .flatten()
        .filter(|k| !k.is_empty())
}

/// The provider's domain: the `base_url` of its row in HiveDB (without `/v1`), or the public one.
pub(crate) fn base(app: &App) -> String {
    #[cfg(test)]
    if let Some(b) = TEST_BASE.lock().ok().and_then(|b| b.clone()) {
        return b;
    }
    let configured = app
        .db
        .col_get("providers", "hiveagents")
        .ok()
        .flatten()
        .and_then(|r| r.doc["base_url"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let b = configured.trim().trim_end_matches('/');
    let b = b.strip_suffix("/v1").unwrap_or(b);
    if b.is_empty() { DEFAULT_BASE } else { b }.to_owned()
}

fn failure(status: u16, body: &str, what: &str) -> ApiError {
    let detail: String = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|j| {
            j["error"]["message"]
                .as_str()
                .or_else(|| j["error"].as_str())
                .or_else(|| j["message"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    let code = match status {
        401 | 403 => "auth",
        402 => "plan",
        400 | 404 | 422 => "invalid",
        _ => "",
    };
    ApiError {
        message: format!("HiveAgents falló ({what}, HTTP {status}): {detail}")
            .trim()
            .to_owned(),
        retryable: status >= 500 || status == 429,
        code: if code.is_empty() { "" } else { code },
    }
}

/// The voices of the provider, as the studio lists them (the id with the prefix).
pub(crate) async fn list_voices(app: &App, key: &str) -> ApiResult<Vec<Value>> {
    let res = reqwest::Client::new()
        .get(format!("{}/v1/audio/voices", base(app)))
        .bearer_auth(key)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| ApiError::fatal(format!("No se pudo contactar a HiveAgents: {e}")))?;
    let status = res.status().as_u16();
    let body = res.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(failure(status, &body, "listar las voces"));
    }
    let j: Value = serde_json::from_str(&body).map_err(|e| ApiError::fatal(e.to_string()))?;
    Ok(parse_voices(&j))
}

pub(crate) fn parse_voices(j: &Value) -> Vec<Value> {
    // The service answers `{model, voices: […], engines: {"qwen3-tts": {voices: […]}}}`: the default engine's voices at the
    // top and the others' under `engines`. Older shapes (a bare list, `data`) still work.
    let mut lists: Vec<(String, &Vec<Value>)> = vec![];
    if let Some(list) = j
        .as_array()
        .or_else(|| j["voices"].as_array())
        .or_else(|| j["data"].as_array())
    {
        lists.push((j["model"].as_str().unwrap_or("kokoro").to_owned(), list));
    }
    for (engine, e) in j["engines"].as_object().into_iter().flatten() {
        if let Some(list) = e["voices"].as_array() {
            lists.push((engine.clone(), list));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut voices: Vec<Value> = lists
        .into_iter()
        .flat_map(|(engine, list)| list.iter().map(move |v| (engine.clone(), v)))
        .filter_map(|(engine, v)| {
            let id = v["voice_id"]
                .as_str()
                .or_else(|| v["id"].as_str())
                .or_else(|| v.as_str())?;
            seen.insert(format!("{engine}/{id}")).then_some(())?;
            let name = v["name"].as_str().unwrap_or(id);
            Some(json!({"voice_id": format!("{PREFIX}{id}"), "name": name,
                "category": "hiveagents", "preview_url": v["preview_url"],
                "engine": engine, "gender": v["gender"], "accent": v["accent"], "languages": v["languages"]}))
        })
        .collect();
    voices.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_lowercase());
    voices
}

/// The audio (WAV) of a line with a voice of the provider.
pub(crate) async fn synthesize(
    app: &App,
    key: &str,
    voice_id: &str,
    text: &str,
) -> ApiResult<Vec<u8>> {
    synthesize_with(app, key, voice_id, text, &MODELS).await
}

/// Like `synthesize`, but with the models to try. A voice that belongs to one engine must be spoken by that engine only:
/// another one may accept the name and answer with its own default voice.
pub(crate) async fn synthesize_with(
    app: &App,
    key: &str,
    voice_id: &str,
    text: &str,
    models: &[&str],
) -> ApiResult<Vec<u8>> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ApiError::coded("No hay texto que narrar.", "invalid"));
    }
    let voice = voice_id.strip_prefix(PREFIX).unwrap_or(voice_id);
    // The service answers WAV, and names the models it speaks with: Kokoro (the `af_`/`em_`… voices) first.
    let mut last = None;
    let mut bytes = vec![];
    for model in models {
        let res = reqwest::Client::new()
            .post(format!("{}/v1/audio/speech", base(app)))
            .bearer_auth(key)
            .json(&json!({"model": model, "input": text, "voice": voice, "response_format": "wav"}))
            .timeout(Duration::from_secs(90))
            .send()
            .await
            .map_err(|e| ApiError::fatal(format!("No se pudo contactar a HiveAgents: {e}")))?;
        let status = res.status().as_u16();
        if !(200..300).contains(&status) {
            let body = res.text().await.unwrap_or_default();
            let err = failure(status, &body, "generar la voz");
            // A voice the model does not have is tried with the next one; anything else does not change with the model.
            if err.code != "invalid" {
                return Err(err);
            }
            last = Some(err);
            continue;
        }
        let is_json = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.contains("json"));
        let body = res
            .bytes()
            .await
            .map_err(|e| ApiError::fatal(e.to_string()))?
            .to_vec();
        // Some gateways answer `{audio: base64}`.
        bytes = if is_json {
            let j: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            unb64(
                j["audio"]
                    .as_str()
                    .or_else(|| j["data"].as_str())
                    .unwrap_or_default(),
            )
        } else {
            body
        };
        last = None;
        break;
    }
    if let Some(e) = last {
        return Err(e);
    }
    if bytes.len() < 200 {
        return Err(ApiError::fatal("HiveAgents devolvió un audio vacío."));
    }
    Ok(bytes)
}

/// Like [`speak`], plus when each word is said if the service tells it (ElevenLabs does; HiveAgents leaves it empty).
pub(crate) async fn speak_timed(
    app: &App,
    eleven_key: Option<&str>,
    voice_id: &str,
    text: &str,
    settings: &Value,
) -> ApiResult<(Vec<u8>, Vec<super::eleven::Word>)> {
    match eleven_key {
        Some(k) if !is_voice(voice_id) => {
            super::eleven::synthesize_timed(k, voice_id, text, settings).await
        }
        _ => Ok((
            speak(app, eleven_key, voice_id, text, settings).await?,
            vec![],
        )),
    }
}

/// Text to speech with whichever service owns the voice.
pub(crate) async fn speak(
    app: &App,
    eleven_key: Option<&str>,
    voice_id: &str,
    text: &str,
    settings: &Value,
) -> ApiResult<Vec<u8>> {
    if is_voice(voice_id) {
        let Some(k) = key(app) else {
            return Err(ApiError::coded(
                "Conecta la API key de HiveAgents en Proveedores para usar sus voces.",
                "no_key",
            ));
        };
        return synthesize(app, &k, voice_id, text).await;
    }
    let Some(k) = eleven_key else {
        return Err(ApiError::coded(
            "Conecta una API key de ElevenLabs en Providers para usar voces.",
            "no_key",
        ));
    };
    super::eleven::synthesize(k, voice_id, text, settings).await
}

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(f)
}

fn answer(e: ApiError) -> (u16, Value) {
    let status = match e.code {
        "no_key" => 412,
        "auth" => 502,
        "plan" => 402,
        "invalid" => 400,
        _ => 502,
    };
    (
        status,
        json!({"ok": false, "error": e.message, "code": e.code}),
    )
}

/// `GET /api/providers/hiveagents/voices` and `POST /api/providers/hiveagents/speak`: what the Providers screen
/// uses to list the provider's voices and to hear one.
pub(crate) fn route(app: &App, method: &str, path: &str, body: &[u8]) -> Option<(u16, Value)> {
    let operation = path.strip_prefix("/api/providers/hiveagents/")?;
    if !matches!(operation, "voices" | "speak") {
        return None;
    }
    let Some(key) = key(app) else {
        return Some(answer(ApiError::coded(
            "Conecta la API key de HiveAgents en Proveedores para usar sus voces.",
            "no_key",
        )));
    };
    Some(match (method, operation) {
        ("GET", "voices") => match block_on(list_voices(app, &key)) {
            Ok(voices) => (200, json!({"ok": true, "voices": voices})),
            Err(e) => answer(e),
        },
        ("POST", "speak") => {
            let doc: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let (voice, text) = (
                doc["voice"].as_str().unwrap_or_default().trim(),
                doc["text"].as_str().unwrap_or_default().trim(),
            );
            if voice.is_empty() || text.is_empty() || text.chars().count() > 600 {
                return Some(answer(ApiError::coded(
                    "Elige una voz y escribe de 1 a 600 caracteres.",
                    "invalid",
                )));
            }
            match block_on(synthesize(app, &key, voice, text)) {
                Ok(audio) => (
                    200,
                    json!({"ok": true, "mime": "audio/wav", "audio": super::voices::base64_encode(&audio)}),
                ),
                Err(e) => answer(e),
            }
        }
        _ => (405, json!({"ok": false, "error": "Método no permitido"})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voices_come_in_any_common_shape_and_get_the_prefix() {
        let a = parse_voices(
            &json!({"voices":[{"voice_id":"b","name":"Zoe"},{"id":"a","name":"Ana"}]}),
        );
        assert_eq!(a[0]["voice_id"], "hiveagents:a");
        assert_eq!(a[1]["name"], "Zoe");
        assert_eq!(a[0]["category"], "hiveagents");
        let b = parse_voices(&json!({"data":[{"id":"nova"}]}));
        assert_eq!(b[0]["name"], "nova");
        let c = parse_voices(&json!(["alloy"]));
        assert_eq!(c[0]["voice_id"], "hiveagents:alloy");
        assert!(parse_voices(&json!({})).is_empty());
        // The real shape: the default engine at the top, the others under `engines`, with language and gender.
        let d = parse_voices(
            &json!({"model":"kokoro","voices":[{"id":"em_alex","name":"Alex"}],
            "engines":{"qwen3-tts":{"voices":[{"id":"lucia","name":"Lucía","gender":"female","accent":"es-ES"}]}}}),
        );
        assert_eq!(d.len(), 2);
        let lucia = d
            .iter()
            .find(|v| v["voice_id"] == "hiveagents:lucia")
            .unwrap();
        assert_eq!(
            (
                lucia["engine"].as_str(),
                lucia["gender"].as_str(),
                lucia["accent"].as_str()
            ),
            (Some("qwen3-tts"), Some("female"), Some("es-ES"))
        );
        assert_eq!(
            d.iter().find(|v| v["name"] == "Alex").unwrap()["engine"],
            "kokoro"
        );
        assert!(is_voice("hiveagents:a") && !is_voice("21m00Tcm4TlvDq8ikWAM"));
    }

    /// A server that answers the next requests with what each path needs and keeps what it received.
    fn fake(port_seen: std::sync::mpsc::Sender<String>) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = vec![0u8; 16384];
                let mut n = 0;
                loop {
                    let r = s.read(&mut buf[n..]).unwrap();
                    n += r;
                    let t = String::from_utf8_lossy(&buf[..n]).to_string();
                    if let Some(end) = t.find("\r\n\r\n") {
                        let len = t[..end]
                            .to_ascii_lowercase()
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if n >= end + 4 + len {
                            break;
                        }
                    }
                    if r == 0 {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                port_seen.send(req.clone()).unwrap();
                let (ctype, body): (&str, Vec<u8>) = if req.starts_with("GET /v1/audio/voices") {
                    (
                        "application/json",
                        r#"{"voices":[{"id":"lucia","name":"Lucía"}]}"#.as_bytes().to_vec(),
                    )
                } else {
                    ("audio/mpeg", vec![7u8; 400])
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                s.write_all(head.as_bytes()).unwrap();
                s.write_all(&body).unwrap();
            }
        });
        port
    }

    #[test]
    fn the_providers_screen_lists_voices_and_hears_one_through_the_hiveagents_domain() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        *TEST_BASE.lock().unwrap() = Some(format!("http://127.0.0.1:{}", fake(tx)));
        // Without a key nothing is called.
        let none = route(&app, "GET", "/api/providers/hiveagents/voices", b"").unwrap();
        assert_eq!(none.0, 412);
        crate::config::store_secret(&app, "provider:hiveagents:api_key", "hk-1").unwrap();
        let list = route(&app, "GET", "/api/providers/hiveagents/voices", b"").unwrap();
        assert_eq!(list.0, 200, "{list:?}");
        assert_eq!(list.1["voices"][0]["voice_id"], "hiveagents:lucia");
        let got = rx.recv().unwrap();
        assert!(
            got.to_lowercase().contains("authorization: bearer hk-1"),
            "{got}"
        );
        let said = route(
            &app,
            "POST",
            "/api/providers/hiveagents/speak",
            br#"{"voice":"hiveagents:lucia","text":"Hola"}"#,
        )
        .unwrap();
        assert_eq!(said.0, 200, "{said:?}");
        assert_eq!(said.1["mime"], "audio/wav");
        let got = rx.recv().unwrap();
        assert!(got.starts_with("POST /v1/audio/speech"), "{got}");
        assert!(got.contains(r#""model":"kokoro""#) && got.contains(r#""response_format":"wav""#));
        assert!(
            got.contains(r#""voice":"lucia""#) && got.contains(r#""input":"Hola""#),
            "{got}"
        );
        assert!(
            route(&app, "POST", "/api/providers/hiveagents/speak", b"{}")
                .unwrap()
                .0
                == 400
        );
        assert!(route(&app, "GET", "/api/providers/other/voices", b"").is_none());
        *TEST_BASE.lock().unwrap() = None;
    }

    /// Calls the real service with the key of the person's own profile. Run by hand: `-- --ignored live_hiveagents`.
    #[test]
    #[ignore]
    fn live_hiveagents_voices_and_speech() {
        let app = App::open(crate::config::home().unwrap()).unwrap();
        let key = key(&app).expect("no hay API key de hiveagents");
        println!("base: {}", base(&app));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let voices = rt.block_on(list_voices(&app, &key));
        match &voices {
            Ok(v) => println!(
                "voces: {} -> {}",
                v.len(),
                v.iter()
                    .take(8)
                    .map(|x| format!("{} ({})", x["name"], x["voice_id"]))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Err(e) => println!("voces ERROR: {e}"),
        }
        let voice = voices
            .ok()
            .and_then(|v| {
                v.first()
                    .and_then(|x| x["voice_id"].as_str().map(str::to_owned))
            })
            .unwrap_or_default();
        match rt.block_on(synthesize(
            &app,
            &key,
            &voice,
            "Hola, esta es una prueba de voz.",
        )) {
            Ok(a) => {
                std::fs::write(std::env::temp_dir().join("hive-voice.mp3"), &a).unwrap();
                println!("audio: {} bytes", a.len());
            }
            Err(e) => println!("speech ERROR: {e}"),
        }
    }
}
