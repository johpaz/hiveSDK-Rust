//! Calls to the Gemini API made by the studio: the video clip (Omni), the picture (Nano Banana), the background
//! music (Lyria) and the voice-over (Gemini text to speech). Same requests, prices and retry rules as the
//! TypeScript gateway. The key is read from HiveDB (`provider:gemini:api_key`), never from the environment.
use crate::config::{self, App};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{sync::Mutex, time::Duration};

const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const ELEVEN_API: &str = "https://api.elevenlabs.io";
const API_REVISION: &str = "2026-05-20";
const CLIP_TIMEOUT: Duration = Duration::from_secs(300);
const IMAGE_TIMEOUT: Duration = Duration::from_secs(120);
const MUSIC_TIMEOUT: Duration = Duration::from_secs(240);
const SPEECH_TIMEOUT: Duration = Duration::from_secs(90);
const OUTPUT_USD_PER_MILLION_TOKENS: f64 = 12.0;
const INPUT_USD_PER_MILLION_TOKENS: f64 = 1.5;
pub const MUSIC_MODEL: &str = "lyria-3.5";
pub const MUSIC_FALLBACK_MODEL: &str = "lyria-3-clip-preview";
pub const TTS_MODEL: &str = "gemini-3.8-flash-tts";
pub const TTS_FALLBACK: &str = "gemini-2.5-flash-preview-tts";
pub const TTS_VOICE: &str = "Kore";
const TTS_STYLE: &str =
    "energetic, expressive Spanish reel narrator with natural rhythm, emphasizing the key words";

/// Base URLs of the services; tests point them at a local server.
#[derive(Clone)]
pub(crate) struct Hosts {
    pub gemini: String,
    pub eleven: String,
}

static HOSTS: Mutex<Option<Hosts>> = Mutex::new(None);

pub(crate) fn hosts() -> Hosts {
    HOSTS.lock().ok().and_then(|h| h.clone()).unwrap_or(Hosts {
        gemini: GEMINI_API.into(),
        eleven: ELEVEN_API.into(),
    })
}

#[cfg(test)]
pub(crate) fn set_hosts(h: Option<Hosts>) {
    *HOSTS.lock().unwrap() = h;
}

/// A failed call: what to tell the person and whether trying again may work.
#[derive(Debug, Clone)]
pub(crate) struct ApiError {
    pub message: String,
    pub retryable: bool,
    /// For ElevenLabs: `no_key`, `auth`, `plan` or `invalid` (the interface maps them to a status); empty otherwise.
    pub code: &'static str,
}

impl ApiError {
    pub fn new(message: impl Into<String>, retryable: bool) -> Self {
        Self {
            message: message.into(),
            retryable,
            code: "",
        }
    }
    pub fn coded(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            retryable: false,
            code,
        }
    }
    pub fn fatal(message: impl Into<String>) -> Self {
        Self::new(message, false)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

pub(crate) fn gemini_key(app: &App) -> Option<String> {
    config::secret(&app.db, &app.home, "provider:gemini:api_key")
        .ok()
        .flatten()
        .filter(|k| !k.is_empty())
}

pub(crate) fn eleven_key(app: &App) -> Option<String> {
    config::secret(&app.db, &app.home, "provider:elevenlabs:api_key")
        .ok()
        .flatten()
        .filter(|k| !k.is_empty())
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// Turns the HTTP error of the Gemini API into a message the person can act on.
pub(crate) fn http_error(status: u16, body: &str, what: &str) -> ApiError {
    let api_message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|j| {
            let e = if j.is_array() {
                &j[0]["error"]["message"]
            } else {
                &j["error"]["message"]
            };
            e.as_str().map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    match status {
        402 => ApiError::fatal(
            "Se agotó el saldo prepagado de la API de Gemini. Recarga en AI Studio → Billing para seguir generando.",
        ),
        401 => ApiError::fatal("Gemini rechazó la API key (revisa la clave del provider Gemini)."),
        403 => ApiError::new(
            format!(
                "Gemini negó el acceso (403): {}.",
                if api_message.is_empty() {
                    "revisa la clave y los permisos del proyecto".to_owned()
                } else {
                    api_message.chars().take(160).collect()
                }
            ),
            true,
        ),
        429 => {
            let lower = api_message.to_lowercase();
            let free = lower.contains("free_tier") || lower.contains("free tier");
            if free {
                ApiError::fatal(format!(
                    "La clave de Gemini está en capa gratuita y {what} requiere facturación. Activa el prepago en AI Studio → Billing."
                ))
            } else {
                ApiError::new(
                    "Gemini alcanzó el límite de solicitudes. Espera un momento e inténtalo de nuevo.",
                    true,
                )
            }
        }
        s if s >= 500 => ApiError::new(format!("Gemini falló al generar (HTTP {s})."), true),
        s => ApiError::fatal(format!(
            "Gemini rechazó la solicitud (HTTP {s}): {}",
            api_message.chars().take(200).collect::<String>()
        )),
    }
}

async fn pause(ms: u64) {
    #[cfg(test)]
    let ms = ms.min(5);
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub(crate) fn unb64(data: &str) -> Vec<u8> {
    STANDARD.decode(data).unwrap_or_default()
}

/// A picture sent as reference: `(bytes, mime)`.
pub(crate) type Reference = (Vec<u8>, String);

// ─── video clip (Omni) ───────────────────────────────────────────────────────

pub(crate) struct ClipRequest<'a> {
    pub prompt: &'a str,
    pub aspect: &'a str,
    pub resolution: &'a str,
    pub seconds: i64,
    pub references: &'a [Reference],
}

pub(crate) struct Clip {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub interaction_id: Option<String>,
    pub cost_usd: f64,
}

pub(crate) async fn generate_clip(key: &str, req: &ClipRequest<'_>) -> ApiResult<Clip> {
    let prompt = req.prompt.trim();
    if prompt.is_empty() {
        return Err(ApiError::fatal("Falta la descripción del clip."));
    }
    if prompt.chars().count() > 10_000 {
        return Err(ApiError::fatal(format!(
            "La descripción es demasiado larga ({} caracteres; máximo 10000).",
            prompt.chars().count()
        )));
    }
    let refs = &req.references[..req.references.len().min(6)];
    let max = if refs.len() == 2 {
        super::model::MAX_FRAME_CLIP_SECONDS
    } else {
        super::model::MAX_CLIP_SECONDS
    };
    let seconds = super::model::clamp_clip_seconds(req.seconds as f64).min(max);
    let input = if refs.is_empty() {
        json!(prompt)
    } else {
        let mut parts: Vec<Value> = refs
            .iter()
            .map(|(bytes, mime)| json!({"type":"image","data":b64(bytes),"mime_type":mime}))
            .collect();
        parts.push(json!({"type":"text","text":prompt}));
        Value::Array(parts)
    };
    let body = json!({
        "model": super::model::VIDEO_MODEL_ID, "input": input,
        "response_format": {"type":"video","aspect_ratio":req.aspect,"resolution":req.resolution,"duration":format!("{seconds}s")},
    });
    let base = hosts().gemini;
    let mut last: Option<ApiError> = None;
    for attempt in 0..2 {
        if attempt > 0 {
            pause(3000).await;
        }
        let res = match client()
            .post(format!("{base}/interactions"))
            .header("x-goog-api-key", key)
            .json(&body)
            .timeout(CLIP_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last = Some(ApiError::new(
                    if e.is_timeout() {
                        "Gemini tardó demasiado en generar el clip.".to_owned()
                    } else {
                        format!("No se pudo contactar a Gemini: {e}")
                    },
                    true,
                ));
                continue;
            }
        };
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            let e = http_error(status, &text, "generar video");
            if !e.retryable {
                return Err(e);
            }
            last = Some(e);
            continue;
        }
        let json: Value = serde_json::from_str(&text)
            .map_err(|_| ApiError::fatal("Gemini devolvió una respuesta que no es JSON."))?;
        if let Some(st) = json["status"].as_str()
            && st != "completed"
        {
            return Err(ApiError::fatal(format!(
                "Gemini no completó el clip (estado: {st})."
            )));
        }
        let part = json["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|s| s["content"].as_array().into_iter().flatten())
            .find(|p| p["type"] == "video");
        let mime = part
            .and_then(|p| p["mime_type"].as_str())
            .unwrap_or("video/mp4")
            .to_owned();
        let mut bytes = part.and_then(|p| p["data"].as_str()).map(unb64);
        if bytes.is_none()
            && let Some(uri) = part.and_then(|p| p["uri"].as_str())
        {
            let dl = client()
                .get(uri)
                .header("x-goog-api-key", key)
                .timeout(CLIP_TIMEOUT)
                .send()
                .await
                .map_err(|e| {
                    ApiError::fatal(format!("No se pudo descargar el clip generado: {e}"))
                })?;
            if !dl.status().is_success() {
                return Err(ApiError::fatal(format!(
                    "No se pudo descargar el clip generado (HTTP {}).",
                    dl.status().as_u16()
                )));
            }
            bytes = Some(
                dl.bytes()
                    .await
                    .map_err(|e| ApiError::fatal(e.to_string()))?
                    .to_vec(),
            );
        }
        let bytes = bytes.filter(|b| b.len() >= 1000).ok_or_else(|| ApiError::fatal("Gemini no devolvió ningún video. Puede que el filtro de contenido bloqueara la descripción; prueba con otra."))?;
        let out_tokens = json["usage"]["total_output_tokens"].as_f64().unwrap_or(0.0);
        let in_tokens = json["usage"]["total_input_tokens"].as_f64().unwrap_or(0.0);
        let cost = if out_tokens > 0.0 || in_tokens > 0.0 {
            super::model::round4(
                (out_tokens * OUTPUT_USD_PER_MILLION_TOKENS
                    + in_tokens * INPUT_USD_PER_MILLION_TOKENS)
                    / 1_000_000.0,
            )
        } else {
            super::model::estimate_clip_cost(req.resolution, seconds as f64)
        };
        return Ok(Clip {
            bytes,
            mime,
            interaction_id: json["id"].as_str().map(str::to_owned),
            cost_usd: cost,
        });
    }
    Err(last.unwrap_or_else(|| ApiError::fatal("No se pudo generar el clip.")))
}

// ─── picture (Nano Banana) ───────────────────────────────────────────────────

pub(crate) fn sniff_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(&[0x52, 0x49, 0x46, 0x46]) {
        "image/webp"
    } else {
        "image/png"
    }
}

/// A picture made with Nano Banana. `aspect` is `9:16` or `16:9`; references keep a character's face.
pub(crate) async fn generate_image(
    key: &str,
    prompt: &str,
    aspect: &str,
    references: &[Reference],
) -> ApiResult<(Vec<u8>, String)> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(ApiError::fatal("Falta la descripción de la imagen."));
    }
    let mut parts: Vec<Value> = references
        .iter()
        .take(6)
        .map(|(bytes, mime)| json!({"inlineData":{"mimeType":mime,"data":b64(bytes)}}))
        .collect();
    parts.push(json!({"text":prompt}));
    let body = json!({"contents":[{"parts":parts}],"generationConfig":{"responseModalities":["IMAGE"],"imageConfig":{"aspectRatio":aspect}}});
    let url = format!(
        "{}/models/{}:generateContent",
        hosts().gemini,
        super::model::STUDIO_IMAGE_MODEL
    );
    let mut last: Option<ApiError> = None;
    for attempt in 0..2 {
        if attempt > 0 {
            pause(2000).await;
        }
        let res = match client()
            .post(&url)
            .header("x-goog-api-key", key)
            .json(&body)
            .timeout(IMAGE_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last = Some(ApiError::new(
                    if e.is_timeout() {
                        "Gemini tardó demasiado en generar la imagen.".to_owned()
                    } else {
                        format!("No se pudo contactar a Gemini: {e}")
                    },
                    true,
                ));
                continue;
            }
        };
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            let e = http_error(status, &text, "generar imágenes");
            if !e.retryable {
                return Err(e);
            }
            last = Some(e);
            continue;
        }
        let json: Value = serde_json::from_str(&text)
            .map_err(|_| ApiError::fatal("Gemini devolvió una respuesta que no es JSON."))?;
        if json["promptFeedback"]["blockReason"].is_string() {
            return Err(ApiError::fatal(
                "El filtro de contenido de Gemini bloqueó esta imagen. Prueba con otra descripción.",
            ));
        }
        let candidate = &json["candidates"][0];
        let data = candidate["content"]["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|p| p["inlineData"]["data"].as_str());
        let Some(data) = data else {
            let reason = candidate["finishReason"].as_str().unwrap_or_default();
            let upper = reason.to_uppercase();
            return Err(ApiError::fatal(
                if upper.contains("SAFETY")
                    || upper.contains("PROHIBITED")
                    || upper.contains("BLOCK")
                {
                    "El filtro de contenido de Gemini bloqueó esta imagen. Prueba con otra descripción.".to_owned()
                } else {
                    format!(
                        "Gemini no devolvió ninguna imagen{}.",
                        if reason.is_empty() {
                            String::new()
                        } else {
                            format!(" ({reason})")
                        }
                    )
                },
            ));
        };
        let bytes = unb64(data);
        if bytes.len() < 100 {
            return Err(ApiError::fatal("Gemini devolvió una imagen vacía."));
        }
        let mime = sniff_mime(&bytes).to_owned();
        return Ok((bytes, mime));
    }
    Err(last.unwrap_or_else(|| ApiError::fatal("No se pudo generar la imagen.")))
}

// ─── music (Lyria) ───────────────────────────────────────────────────────────

pub(crate) struct Music {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub cost_usd: f64,
}

async fn call_lyria(key: &str, model: &str, prompt: &str) -> ApiResult<(Vec<u8>, String)> {
    let res = client()
        .post(format!("{}/interactions", hosts().gemini))
        .header("x-goog-api-key", key)
        .header("Api-Revision", API_REVISION)
        .json(&json!({"model":model,"input":prompt}))
        .timeout(MUSIC_TIMEOUT)
        .send()
        .await
        .map_err(|e| ApiError::new(format!("No se pudo contactar a Gemini: {e}"), true))?;
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(http_error(status, &text, "generar música"));
    }
    let json: Value = serde_json::from_str(&text)
        .map_err(|_| ApiError::fatal("Gemini devolvió una respuesta que no es JSON."))?;
    let part = json["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|s| s["content"].as_array().into_iter().flatten())
        .find(|p| p["type"] == "audio" && p["data"].is_string());
    let Some(part) = part else {
        return Err(ApiError::fatal(
            "Gemini no devolvió música (puede que el filtro bloqueara el pedido).",
        ));
    };
    let bytes = unb64(part["data"].as_str().unwrap_or_default());
    if bytes.len() < 2000 {
        return Err(ApiError::fatal("La música generada llegó vacía."));
    }
    Ok((
        bytes,
        part["mime_type"]
            .as_str()
            .unwrap_or("audio/mpeg")
            .to_owned(),
    ))
}

/// Instrumental music for the reel: the main model, then the cheaper clip model as plan B.
pub(crate) async fn generate_music(key: &str, prompt: &str) -> ApiResult<Music> {
    let mut first: Option<ApiError> = None;
    for (model, cost) in [
        (MUSIC_MODEL, super::model::MUSIC_COST_USD),
        (MUSIC_FALLBACK_MODEL, super::model::MUSIC_COST_USD / 2.0),
    ] {
        match call_lyria(key, model, prompt).await {
            Ok((bytes, mime)) => {
                return Ok(Music {
                    bytes,
                    mime,
                    cost_usd: cost,
                });
            }
            Err(e) => {
                let lower = e.message.to_lowercase();
                // An account error (key, balance, permissions) does not improve with another model.
                if !e.retryable
                    && !(lower.contains("model")
                        || lower.contains("modelo")
                        || lower.contains("not found")
                        || lower.contains("no existe"))
                {
                    return Err(e);
                }
                first.get_or_insert(e);
            }
        }
    }
    Err(first.unwrap_or_else(|| ApiError::fatal("No se pudo generar la música.")))
}

/// The music request: soft, instrumental, fitted to the topic of the reel.
pub(crate) fn music_prompt(title: &str, brief: &str, mood: &str, seconds: f64) -> String {
    let squash = |s: &str, max: usize| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(max)
            .collect::<String>()
    };
    let topic = [squash(title, 500), squash(brief, 500)]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(". ");
    let topic: String = topic.chars().take(500).collect();
    let mood = squash(mood, 200);
    let secs = seconds.round().clamp(15.0, 120.0) as i64;
    [
        format!("Soft, gentle background music for a short vertical social video of about {secs} seconds. Topic: {}.", if topic.is_empty() { "general" } else { &topic }),
        if mood.is_empty() { "Choose a mood that fits the topic: warm, modern and unobtrusive.".to_owned() } else { format!("Mood and style requested: {mood}.") },
        "Low energy, steady and smooth, light percussion at most, no sudden changes, no drops, leaving room for a spoken voice on top.".to_owned(),
        "Instrumental only, no vocals.".to_owned(),
    ]
    .join(" ")
}

// ─── voice-over (Gemini text to speech) ──────────────────────────────────────

/// PCM 16-bit mono to WAV.
pub(crate) fn pcm_to_wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(44 + pcm.len());
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * 2).to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    h.extend_from_slice(pcm);
    h
}

/// A WAV as is (Gemini 3.8 answers with a header); headerless PCM (older models) is wrapped.
fn as_wav(raw: Vec<u8>) -> Vec<u8> {
    if raw.len() > 12 && raw.starts_with(b"RIFF") {
        raw
    } else {
        pcm_to_wav(&raw, 24000)
    }
}

/// Removes ElevenLabs audio tags (`[whispering]`…): they are not text to say or to caption.
pub(crate) fn strip_audio_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '[' {
            let rest: String = chars.clone().take(41).collect();
            if let Some(end) = rest.find(']')
                && end >= 1
                && !rest[..end].contains('\n')
            {
                for _ in 0..=rest[..end].chars().count() {
                    chars.next();
                }
                continue;
            }
        }
        out.push(c);
    }
    let mut collapsed = String::new();
    let mut spaces = 0;
    for c in out.chars() {
        if c == ' ' || c == '\t' {
            spaces += 1;
            if spaces < 2 {
                collapsed.push(c);
            }
        } else {
            if spaces >= 2 {
                collapsed.pop();
                collapsed.push(' ');
            }
            spaces = 0;
            collapsed.push(c);
        }
    }
    collapsed.trim().to_owned()
}

/// A voice-over with Gemini's voice: `gemini-3.8-flash-tts` (Interactions API), and the 2.5 model if it fails.
pub(crate) async fn gemini_speech(
    key: &str,
    text: &str,
    voice: Option<&str>,
) -> ApiResult<Vec<u8>> {
    let text = strip_audio_tags(text);
    if text.is_empty() {
        return Err(ApiError::fatal("No hay texto para la voz."));
    }
    let voice = voice.unwrap_or(TTS_VOICE);
    let base = hosts().gemini;
    let first = async {
        let res = client()
            .post(format!("{base}/interactions"))
            .header("x-goog-api-key", key)
            .json(&json!({
                "model": TTS_MODEL,
                "input": [{"type":"user_input","content":[{"type":"text","text":text,"annotations":[{"type":"speech_metadata","style":TTS_STYLE}]}]}],
                "response_format": {"type":"audio"},
                "generation_config": {"speech_config":[{"voice":voice}]},
            }))
            .timeout(SPEECH_TIMEOUT)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}: {}", body.chars().take(200).collect::<String>()));
        }
        let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let data = json["steps"].as_array().into_iter().flatten().flat_map(|s| s["content"].as_array().into_iter().flatten()).find(|c| c["data"].is_string() && (c["type"].is_null() || c["type"] == "audio")).and_then(|c| c["data"].as_str().map(str::to_owned));
        let bytes = unb64(&data.ok_or("sin audio en la respuesta")?);
        if bytes.len() < 1000 {
            return Err("audio vacío".to_owned());
        }
        Ok(as_wav(bytes))
    }
    .await;
    let first_error = match first {
        Ok(wav) => return Ok(wav),
        Err(e) => e,
    };
    let res = client()
        .post(format!("{base}/models/{TTS_FALLBACK}:generateContent"))
        .header("x-goog-api-key", key)
        .json(&json!({
            "contents":[{"parts":[{"text":format!("Di esto en español, con energía y ritmo de narrador de reels, marcando las palabras clave: {text}")}]}],
            "generationConfig":{"responseModalities":["AUDIO"],"speechConfig":{"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":voice}}}},
        }))
        .timeout(SPEECH_TIMEOUT)
        .send()
        .await
        .map_err(|e| ApiError::fatal(format!("La voz de Gemini falló ({TTS_MODEL}: {}; {TTS_FALLBACK}: {e})", first_error.chars().take(100).collect::<String>())))?;
    if !res.status().is_success() {
        return Err(ApiError::fatal(format!(
            "La voz de Gemini falló ({TTS_MODEL}: {}; {TTS_FALLBACK}: HTTP {})",
            first_error.chars().take(100).collect::<String>(),
            res.status().as_u16()
        )));
    }
    let json: Value = res
        .json()
        .await
        .map_err(|e| ApiError::fatal(e.to_string()))?;
    let data = json["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| p["inlineData"]["data"].as_str().map(str::to_owned));
    let data = data.ok_or_else(|| ApiError::fatal("Gemini no devolvió audio para la voz."))?;
    Ok(as_wav(unb64(&data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_tags_are_removed_and_spaces_collapsed() {
        assert_eq!(
            strip_audio_tags("[excited] Hola   mundo [curious] ¿qué tal?"),
            "Hola mundo ¿qué tal?"
        );
        assert_eq!(strip_audio_tags("Sin etiquetas"), "Sin etiquetas");
        assert_eq!(
            strip_audio_tags(
                "[a very long tag that does not close properly and keeps going on and on"
            ),
            "[a very long tag that does not close properly and keeps going on and on"
        );
    }

    #[test]
    fn a_wav_is_kept_and_raw_pcm_is_wrapped() {
        let wav = pcm_to_wav(&[0, 1, 2, 3], 24000);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(wav.len(), 48);
        assert_eq!(as_wav(wav.clone()), wav);
        assert_eq!(&as_wav(vec![0u8; 2000])[..4], b"RIFF");
    }

    #[test]
    fn http_errors_explain_what_to_do() {
        assert!(http_error(402, "", "x").message.contains("saldo"));
        assert!(!http_error(401, "", "x").retryable);
        assert!(http_error(403, "{\"error\":{\"message\":\"denied\"}}", "x").retryable);
        assert!(
            http_error(
                429,
                "{\"error\":{\"message\":\"free_tier quota\"}}",
                "generar video"
            )
            .message
            .contains("capa gratuita")
        );
        assert!(http_error(429, "{\"error\":{\"message\":\"slow down\"}}", "x").retryable);
        assert!(http_error(503, "", "x").retryable);
        assert!(
            http_error(400, "{\"error\":{\"message\":\"bad\"}}", "x")
                .message
                .contains("bad")
        );
    }

    #[test]
    fn the_music_request_follows_the_topic_and_the_mood() {
        let p = music_prompt("Productividad con IA", "tips", "piano cálido", 20.0);
        assert!(p.contains("Instrumental only, no vocals."));
        assert!(p.contains("Productividad con IA. tips"));
        assert!(p.contains("about 20 seconds"));
        assert!(p.contains("Mood and style requested: piano cálido."));
        assert!(music_prompt("t", "", "", 500.0).contains("about 120 seconds"));
    }

    #[test]
    fn the_mime_is_read_from_the_bytes() {
        assert_eq!(sniff_mime(&[0xff, 0xd8, 0xff, 0]), "image/jpeg");
        assert_eq!(sniff_mime(b"RIFF...."), "image/webp");
        assert_eq!(sniff_mime(b"\x89PNG"), "image/png");
    }
}

/// The model that reads the web for «Investigar y escribir» (Gemini with its own Google Search tool).
pub(crate) const RESEARCH_MODEL: &str = "gemini-3.8-flash";
/// Only used if Gemini says the model above does not exist for this key.
pub(crate) const RESEARCH_FALLBACK: &str = "gemini-2.5-flash";
const RESEARCH_TIMEOUT: Duration = Duration::from_secs(180);

/// Answers a question searching the web. Returns the notes and the pages that backed them (title, url).
pub(crate) async fn search_web(key: &str, prompt: &str) -> ApiResult<(String, Vec<String>)> {
    match search_with(key, prompt, RESEARCH_MODEL).await {
        // A key that does not know the newest model still gets its research with the previous one.
        Err(e) if e.code == "model_missing" => search_with(key, prompt, RESEARCH_FALLBACK).await,
        other => other,
    }
}

async fn search_with(key: &str, prompt: &str, model: &str) -> ApiResult<(String, Vec<String>)> {
    let body = json!({"contents":[{"parts":[{"text":prompt}]}],"tools":[{"google_search":{}}]});
    let url = format!("{}/models/{}:generateContent", hosts().gemini, model);
    let res = client()
        .post(&url)
        .header("x-goog-api-key", key)
        .json(&body)
        .timeout(RESEARCH_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            ApiError::fatal(if e.is_timeout() {
                "La búsqueda en la web tardó demasiado.".to_owned()
            } else {
                format!("No se pudo contactar a Gemini: {e}")
            })
        })?;
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    if status == 404 {
        return Err(ApiError::coded(
            "El modelo de búsqueda no está disponible para esta clave.",
            "model_missing",
        ));
    }
    if !(200..300).contains(&status) {
        return Err(http_error(status, &text, "buscar en la web"));
    }
    let json: Value = serde_json::from_str(&text)
        .map_err(|_| ApiError::fatal("Gemini devolvió una respuesta que no es JSON."))?;
    Ok(parse_search(&json))
}

/// The notes and the pages (up to 6, without repeats) of a search answer.
pub(crate) fn parse_search(json: &Value) -> (String, Vec<String>) {
    let candidate = &json["candidates"][0];
    let notes: String = candidate["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    let mut sources: Vec<String> = candidate["groundingMetadata"]["groundingChunks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["web"]["uri"].as_str().map(str::to_owned))
        .collect();
    let mut seen = std::collections::HashSet::new();
    sources.retain(|s| seen.insert(s.clone()));
    sources.truncate(6);
    (notes.trim().to_owned(), sources)
}
