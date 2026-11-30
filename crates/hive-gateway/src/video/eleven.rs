//! ElevenLabs: the voices of the person's account, cloning, text to speech (with the time of every word), voice
//! changing and forced alignment. Same requests and messages as the TypeScript gateway.
use super::gemini::{ApiError, ApiResult, hosts, unb64};
use super::model::{expressive, normalize_voice_settings};
use serde_json::{Value, json};
use std::time::Duration;

pub const FALLBACK_MODEL: &str = "eleven_multilingual_v2";
pub const VOICE_CHANGER_MODEL: &str = "eleven_multilingual_sts_v2";
pub const MAX_SAMPLE_BYTES: usize = 25 * 1024 * 1024;

/// When a word is said, in seconds from the start of the clip.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

impl Word {
    pub fn to_json(&self) -> Value {
        json!({"text": self.text, "start": self.start, "end": self.end})
    }
    pub fn from_json(v: &Value) -> Option<Word> {
        Some(Word {
            text: v["text"].as_str()?.to_owned(),
            start: v["start"].as_f64()?,
            end: v["end"].as_f64()?,
        })
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// What ElevenLabs answered, in words the person can act on.
async fn failure(res: reqwest::Response, what: &str) -> ApiError {
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    let (mut detail, mut state) = (String::new(), String::new());
    match serde_json::from_str::<Value>(&text) {
        Ok(j) => match &j["detail"] {
            Value::String(s) => detail = s.clone(),
            Value::Object(_) => {
                detail = j["detail"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                state = j["detail"]["status"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
            }
            _ => {}
        },
        Err(_) => detail = text.chars().take(160).collect(),
    }
    let blob = format!("{state} {detail}").to_lowercase();
    if status == 401 && blob.contains("missing_permissions") {
        return ApiError::coded(
            format!(
                "La clave de ElevenLabs no tiene permiso para {what}. En elevenlabs.io → Developers → API Keys edítala y activa «Text to Speech» y «Voices» (lectura; para clonar, también «Voice creation»)."
            ),
            "auth",
        );
    }
    if status == 401 {
        return ApiError::coded(
            "ElevenLabs no acepta la clave guardada (invalid_api_key). Aunque tenga el formato correcto (sk_…), puede estar revocada, ser de otra cuenta o haberse pegado incompleta. Crea una nueva en elevenlabs.io → Developers → API Keys y pégala en Providers → ElevenLabs.",
            "auth",
        );
    }
    if status == 402
        || [
            "payment",
            "subscription",
            "upgrade",
            "can_not_use_instant_voice_cloning",
            "plan",
        ]
        .iter()
        .any(|w| blob.contains(w))
    {
        return ApiError::coded(
            format!("Tu plan de ElevenLabs no permite {what}. {detail}")
                .trim()
                .to_owned(),
            "plan",
        );
    }
    if status == 422 || status == 400 {
        return ApiError::coded(
            format!("ElevenLabs rechazó la solicitud ({what}): {detail}")
                .trim()
                .to_owned(),
            "invalid",
        );
    }
    ApiError::fatal(
        format!("ElevenLabs falló ({what}, HTTP {status}): {detail}")
            .trim()
            .to_owned(),
    )
}

/// A `multipart/form-data` body: returns the content type and the bytes. Written by hand to need no extra crate.
pub(crate) fn multipart(
    fields: &[(&str, String)],
    file: Option<(&str, &str, &str, &[u8])>,
) -> (String, Vec<u8>) {
    let boundary = format!("----hive{}", uuid::Uuid::new_v4().simple());
    let mut body: Vec<u8> = vec![];
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((name, filename, mime, bytes)) = file {
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// The request body of a text to speech call: v4 only receives what it admits (stability and similarity).
pub(crate) fn tts_body(text: &str, settings: &Value) -> Value {
    let mut vs =
        json!({"stability": settings["stability"], "similarity_boost": settings["similarity"]});
    if !expressive(settings["model_id"].as_str().unwrap_or_default()) {
        vs["style"] = settings["style"].clone();
        vs["speed"] = settings["speed"].clone();
        vs["use_speaker_boost"] = settings["speaker_boost"].clone();
    }
    json!({"text": text, "model_id": settings["model_id"], "voice_settings": vs})
}

/// The voices of the account, the person's own and cloned ones first.
pub(crate) async fn list_voices(key: &str) -> ApiResult<Vec<Value>> {
    let res = client()
        .get(format!("{}/v2/voices?page_size=100", hosts().eleven))
        .header("xi-api-key", key)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
    if !res.status().is_success() {
        return Err(failure(res, "listar las voces").await);
    }
    let j: Value = res
        .json()
        .await
        .map_err(|e| ApiError::fatal(e.to_string()))?;
    let mut voices: Vec<Value> = j["voices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| json!({"voice_id": v["voice_id"], "name": v["name"], "category": v["category"].as_str().unwrap_or("premade"), "preview_url": v["preview_url"]}))
        .collect();
    voices.sort_by(|a, b| {
        let premade = |v: &Value| u8::from(v["category"] == "premade");
        premade(a).cmp(&premade(b)).then_with(|| {
            a["name"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .cmp(&b["name"].as_str().unwrap_or_default().to_lowercase())
        })
    });
    Ok(voices)
}

/// Instant voice cloning from a sample. Without the person's confirmation ElevenLabs is not called at all.
pub(crate) async fn clone_voice(
    key: &str,
    name: &str,
    bytes: &[u8],
    mime: &str,
    consent: bool,
) -> ApiResult<Value> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::coded("Ponle un nombre a la voz.", "invalid"));
    }
    if !consent {
        return Err(ApiError::coded(
            "Confirma que la voz es tuya o que tienes permiso de su dueño antes de clonarla.",
            "invalid",
        ));
    }
    if bytes.len() < 1000 {
        return Err(ApiError::coded(
            "La muestra de audio está vacía o es demasiado corta.",
            "invalid",
        ));
    }
    if bytes.len() > MAX_SAMPLE_BYTES {
        return Err(ApiError::coded("La muestra pesa más de 25 MB.", "invalid"));
    }
    let ext = if mime.contains("wav") {
        "wav"
    } else if mime.contains("mp4") || mime.contains("m4a") {
        "m4a"
    } else if mime.contains("webm") {
        "webm"
    } else if mime.contains("ogg") {
        "ogg"
    } else {
        "mp3"
    };
    let mime = if mime.is_empty() { "audio/mpeg" } else { mime };
    let (content_type, body) = multipart(
        &[
            ("name", name.chars().take(80).collect()),
            ("remove_background_noise", "true".into()),
            (
                "description",
                "Clonada desde Hive (Estudio de video) con el consentimiento del usuario.".into(),
            ),
        ],
        Some(("files", &format!("muestra.{ext}"), mime, bytes)),
    );
    let res = client()
        .post(format!("{}/v1/voices/add", hosts().eleven))
        .header("xi-api-key", key)
        .header("Content-Type", content_type)
        .body(body)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
    if !res.status().is_success() {
        return Err(failure(res, "clonar voces").await);
    }
    let j: Value = res
        .json()
        .await
        .map_err(|e| ApiError::fatal(e.to_string()))?;
    let id = j["voice_id"].as_str().ok_or_else(|| {
        ApiError::fatal("ElevenLabs no devolvió el identificador de la voz clonada.")
    })?;
    Ok(json!({"voice_id": id, "name": name, "category": "cloned", "preview_url": null}))
}

/// The settings for each model to try: the wanted one first, then the fallback with equivalent settings.
fn chain(wanted: &Value) -> Vec<(String, Value)> {
    let model = wanted["model_id"]
        .as_str()
        .unwrap_or("eleven_v4")
        .to_owned();
    let mut out = vec![(model.clone(), wanted.clone())];
    if model != FALLBACK_MODEL {
        let mut alt = wanted.clone();
        alt["model_id"] = json!(FALLBACK_MODEL);
        out.push((FALLBACK_MODEL.into(), normalize_voice_settings(&alt)));
    }
    out
}

/// The audio of a line with the given voice (MP3).
pub(crate) async fn synthesize(
    key: &str,
    voice_id: &str,
    text: &str,
    settings: &Value,
) -> ApiResult<Vec<u8>> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ApiError::coded("No hay texto que narrar.", "invalid"));
    }
    let wanted = normalize_voice_settings(settings);
    let mut last: Option<ApiError> = None;
    for (_, st) in chain(&wanted) {
        let res = client()
            .post(format!(
                "{}/v1/text-to-speech/{}?output_format=mp3_44100_128",
                hosts().eleven,
                voice_id
            ))
            .header("xi-api-key", key)
            .header("Accept", "audio/mpeg")
            .json(&tts_body(text, &st))
            .timeout(Duration::from_secs(90))
            .send()
            .await
            .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
        if res.status().is_success() {
            let bytes = res
                .bytes()
                .await
                .map_err(|e| ApiError::fatal(e.to_string()))?
                .to_vec();
            if bytes.len() < 200 {
                return Err(ApiError::fatal("ElevenLabs devolvió un audio vacío."));
            }
            return Ok(bytes);
        }
        let err = failure(res, "generar la voz").await;
        // A model not available for this account (400/422) is tried with the next one; anything else does not change with the model.
        if err.code != "invalid" {
            return Err(err);
        }
        last = Some(err);
    }
    Err(last.unwrap_or_else(|| ApiError::fatal("No se pudo generar la voz.")))
}

/// Words with times from ElevenLabs' character alignment; whatever is inside brackets (audio tags) is ignored.
pub(crate) fn words_from_characters(a: &Value) -> Vec<Word> {
    let chars: Vec<&str> = a["characters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let starts: Vec<f64> = a["character_start_times_seconds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect();
    let ends: Vec<f64> = a["character_end_times_seconds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect();
    let (mut words, mut cur, mut in_tag): (Vec<Word>, Option<Word>, bool) = (vec![], None, false);
    for (i, c) in chars.iter().enumerate() {
        match *c {
            "[" => in_tag = true,
            "]" => in_tag = false,
            _ if in_tag => {}
            c if c.trim().is_empty() => {
                if let Some(w) = cur.take() {
                    words.push(w);
                }
            }
            c => match &mut cur {
                None => {
                    cur = Some(Word {
                        text: c.to_owned(),
                        start: starts.get(i).copied().unwrap_or(0.0),
                        end: ends.get(i).or(starts.get(i)).copied().unwrap_or(0.0),
                    })
                }
                Some(w) => {
                    w.text.push_str(c);
                    w.end = ends.get(i).copied().unwrap_or(w.end);
                }
            },
        }
    }
    words.extend(cur);
    words
}

/// Like [`synthesize`], plus when each word is said (the endpoint with timestamps).
pub(crate) async fn synthesize_timed(
    key: &str,
    voice_id: &str,
    text: &str,
    settings: &Value,
) -> ApiResult<(Vec<u8>, Vec<Word>)> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ApiError::coded("No hay texto que narrar.", "invalid"));
    }
    let wanted = normalize_voice_settings(settings);
    let mut last: Option<ApiError> = None;
    for (_, st) in chain(&wanted) {
        let res = client()
            .post(format!(
                "{}/v1/text-to-speech/{}/with-timestamps?output_format=mp3_44100_128",
                hosts().eleven,
                voice_id
            ))
            .header("xi-api-key", key)
            .json(&tts_body(text, &st))
            .timeout(Duration::from_secs(90))
            .send()
            .await
            .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
        if res.status().is_success() {
            let j: Value = res
                .json()
                .await
                .map_err(|e| ApiError::fatal(e.to_string()))?;
            let audio = j["audio_base64"]
                .as_str()
                .ok_or_else(|| ApiError::fatal("ElevenLabs no devolvió el audio."))?;
            let bytes = unb64(audio);
            if bytes.len() < 200 {
                return Err(ApiError::fatal("ElevenLabs devolvió un audio vacío."));
            }
            let alignment = if j["alignment"].is_null() {
                &j["normalized_alignment"]
            } else {
                &j["alignment"]
            };
            return Ok((bytes, words_from_characters(alignment)));
        }
        let err = failure(res, "generar la voz con tiempos").await;
        if err.code != "invalid" {
            return Err(err);
        }
        last = Some(err);
    }
    Err(last.unwrap_or_else(|| ApiError::fatal("No se pudo generar la voz.")))
}

/// Changes the voice of an audio for another, keeping time, rhythm and intonation (so the lips still match).
pub(crate) async fn convert(
    key: &str,
    voice_id: &str,
    audio: &[u8],
    settings: &Value,
) -> ApiResult<Vec<u8>> {
    let s = normalize_voice_settings(settings);
    let send = |path: &'static str| {
        let (ct, body) = multipart(
            &[
                ("model_id", VOICE_CHANGER_MODEL.into()),
                (
                    "voice_settings",
                    json!({"stability": s["stability"], "similarity_boost": s["similarity"]})
                        .to_string(),
                ),
                ("remove_background_noise", "true".into()),
            ],
            Some(("audio", "habla.wav", "audio/wav", audio)),
        );
        let url = format!(
            "{}/v1/{path}/{voice_id}?output_format=mp3_44100_128",
            hosts().eleven
        );
        let key = key.to_owned();
        async move {
            client()
                .post(url)
                .header("xi-api-key", key)
                .header("Content-Type", ct)
                .body(body)
                .timeout(Duration::from_secs(120))
                .send()
                .await
        }
    };
    let mut res = send("speech-to-speech")
        .await
        .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
    // The documentation shows two routes depending on the page: the historic one first, the new one if it does not exist.
    if res.status().as_u16() == 404 {
        res = send("voice-changer")
            .await
            .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
    }
    if !res.status().is_success() {
        return Err(failure(res, "cambiar la voz").await);
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|e| ApiError::fatal(e.to_string()))?
        .to_vec();
    if bytes.len() < 200 {
        return Err(ApiError::fatal(
            "ElevenLabs devolvió un audio vacío al cambiar la voz.",
        ));
    }
    Ok(bytes)
}

/// When each word is said, with ElevenLabs' forced alignment (the audio plus the text that is said).
pub(crate) async fn align(key: &str, audio: &[u8], mime: &str, text: &str) -> ApiResult<Vec<Word>> {
    let (ct, body) = multipart(
        &[("text", text.to_owned())],
        Some(("file", "voz.mp3", mime, audio)),
    );
    let res = client()
        .post(format!("{}/v1/forced-alignment", hosts().eleven))
        .header("xi-api-key", key)
        .header("Content-Type", ct)
        .body(body)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| ApiError::fatal(format!("No se pudo contactar a ElevenLabs: {e}")))?;
    if !res.status().is_success() {
        return Err(failure(res, "alinear las palabras").await);
    }
    let j: Value = res
        .json()
        .await
        .map_err(|e| ApiError::fatal(e.to_string()))?;
    let words: Vec<Word> = j["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let t = w["text"].as_str()?.trim();
            (!t.is_empty()).then(|| {
                Some(Word {
                    text: t.to_owned(),
                    start: w["start"].as_f64()?,
                    end: w["end"].as_f64()?,
                })
            })?
        })
        .collect();
    if words.is_empty() {
        return Err(ApiError::fatal(
            "ElevenLabs no devolvió los tiempos de las palabras.",
        ));
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_come_from_characters_and_tags_are_ignored() {
        let a = json!({
            "characters": ["[","e","]"," ","H","o","l","a"," ","m","u","n","d","o"],
            "character_start_times_seconds": [0.0,0.0,0.0,0.0,0.1,0.2,0.3,0.4,0.5,0.6,0.7,0.8,0.9,1.0],
            "character_end_times_seconds":   [0.0,0.0,0.0,0.1,0.2,0.3,0.4,0.5,0.6,0.7,0.8,0.9,1.0,1.1],
        });
        let w = words_from_characters(&a);
        assert_eq!(w.len(), 2);
        assert_eq!(
            (w[0].text.as_str(), w[0].start, w[0].end),
            ("Hola", 0.1, 0.5)
        );
        assert_eq!(
            (w[1].text.as_str(), w[1].start, w[1].end),
            ("mundo", 0.6, 1.1)
        );
    }

    #[test]
    fn v4_only_receives_stability_and_similarity() {
        let v4 = normalize_voice_settings(&json!({"model_id":"eleven_v4","stability":0.5}));
        let body = tts_body("hola", &v4);
        assert_eq!(body["voice_settings"]["stability"], 0.5);
        assert!(body["voice_settings"].get("speed").is_none());
        let multi =
            normalize_voice_settings(&json!({"model_id":"eleven_multilingual_v2","speed":1.1}));
        let body = tts_body("hola", &multi);
        assert_eq!(body["voice_settings"]["speed"], 1.1);
        assert_eq!(body["voice_settings"]["use_speaker_boost"], true);
    }

    #[test]
    fn the_fallback_model_is_tried_with_equivalent_settings() {
        let wanted = normalize_voice_settings(&json!({"model_id":"eleven_v4"}));
        let c = chain(&wanted);
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].0, FALLBACK_MODEL);
        assert_eq!(
            chain(&normalize_voice_settings(
                &json!({"model_id":FALLBACK_MODEL})
            ))
            .len(),
            1
        );
    }

    #[test]
    fn a_multipart_body_has_its_parts_and_closes() {
        let (ct, body) = multipart(
            &[("name", "x".into())],
            Some(("file", "a.wav", "audio/wav", b"DATA")),
        );
        let boundary = ct.split("boundary=").nth(1).unwrap();
        let text = String::from_utf8_lossy(&body).to_string();
        assert!(text.contains("name=\"name\"\r\n\r\nx\r\n"));
        assert!(text.contains("filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nDATA\r\n"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }

    #[tokio::test]
    async fn cloning_needs_a_name_consent_and_a_real_sample() {
        for (name, consent, len, expect) in [
            ("", true, 5000, "nombre"),
            ("Voz", false, 5000, "Confirma"),
            ("Voz", true, 10, "demasiado corta"),
        ] {
            let e = clone_voice("k", name, &vec![0u8; len], "audio/wav", consent)
                .await
                .unwrap_err();
            assert!(e.message.contains(expect), "{}", e.message);
            assert_eq!(e.code, "invalid");
        }
    }
}
