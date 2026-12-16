//! Speech for the channels: turning a voice note into text (STT) and an answer into audio (TTS), with the
//! models the person enabled, whichever provider they belong to.
//!
//! Which model a channel uses is, in this order: the channel's own configuration (`stt_model_id`,
//! `tts_model_id`, `tts_voice_id`; `"none"` turns the purpose off for that channel), then the system default
//! chosen on the models page (`model_defaults`). A model is only used while it is enabled, its provider is
//! enabled and active, and the provider has a key (the local Kitten voice needs none, but must be running).
//!
//! Every provider speaks its own dialect, so each has an adapter: OpenAI-compatible
//! (`/audio/transcriptions`, `/audio/speech`: OpenAI, Groq, HiveAgents and custom providers), Gemini
//! (`generateContent` with audio in, or audio out), ElevenLabs and Kitten. A provider without an adapter is
//! reported as such, never guessed at. Nothing here puts a key, a URL or the provider's body in an error.
use crate::channels;
use crate::config::{self, App};
use serde_json::{Value, json};
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest voice note sent for transcription (the providers' own limit is 25 MB).
pub(crate) const MAX_AUDIO_BYTES: usize = 20 * 1024 * 1024;
/// Longest answer that is also spoken: a longer one is only written, a half-spoken answer helps nobody.
pub(crate) const MAX_SPOKEN_CHARS: usize = 1500;
const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const ELEVEN_API: &str = "https://api.elevenlabs.io";
const DEFAULT_ELEVEN_VOICE: &str = "21m00Tcm4TlvDq8ikWAM";
const DEFAULT_GEMINI_VOICE: &str = "Kore";
/// Providers whose catalog models have no speech adapter here (their API is not any of the supported ones).
const NO_ADAPTER: [&str; 5] = ["qwen", "minimax", "mistral", "anthropic", "nvidia"];

/// The keys of a channel's configuration that choose models and voice behaviour (none is a secret).
pub(crate) const CHANNEL_CHOICES: [&str; 6] = [
    "stt_model_id",
    "tts_model_id",
    "tts_voice_id",
    "voice_reply",
    "vision_model_id",
    "image_model_id",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    OpenAi,
    Gemini,
    Eleven,
    Kitten,
}

/// A model ready to be called: provider, model, endpoint root, key and (for speech) the voice.
#[derive(Clone, Debug)]
pub(crate) struct Engine {
    pub provider: String,
    pub wire: String,
    pub base: String,
    pub key: String,
    pub voice: Option<String>,
    pub kind: Kind,
}

/// Synthesized speech and what it is.
pub(crate) struct Audio {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub ext: &'static str,
}

/// How a channel answers: with text only, with a voice note to a voice note, or always with both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyMode {
    Off,
    WhenVoice,
    Always,
}

/// What a channel can do with sound, resolved once per message.
pub(crate) struct ChannelVoice {
    /// `None`: no transcription model chosen. `Some(Err)`: chosen but not usable (the reason, for the person).
    pub stt: Option<Result<Engine, String>>,
    pub tts: Option<Result<Engine, String>>,
    pub mode: ReplyMode,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// The channel's configuration as JSON (an empty object when it has none or it is unreadable).
pub(crate) fn channel_json(raw: Option<&str>) -> Value {
    raw.and_then(|r| serde_json::from_str::<Value>(r).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// What the channel of `kind` that belongs to `user` can hear and say.
pub(crate) fn for_channel(app: &App, user: &str, kind: &str) -> ChannelVoice {
    let raw = channels::channel_config(app, user, kind).ok().flatten();
    from_config(app, &channel_json(raw.as_deref()))
}

pub(crate) fn from_config(app: &App, channel: &Value) -> ChannelVoice {
    let mode = match text(channel, "voice_reply") {
        Some("off" | "never") => ReplyMode::Off,
        Some("always") => ReplyMode::Always,
        _ => ReplyMode::WhenVoice,
    };
    ChannelVoice {
        stt: resolve(app, channel, "stt"),
        tts: resolve(app, channel, "tts"),
        mode,
    }
}

/// The engine for `purpose` (`stt` or `tts`). The channel's choice, then the system's; when neither is set, the first
/// model that works (enabled, active provider with a key and an adapter), so a voice note is not lost only because
/// nobody marked a default. `None` when the channel turned it off or nothing usable exists.
pub(crate) fn resolve(app: &App, channel: &Value, purpose: &str) -> Option<Result<Engine, String>> {
    let defaults = crate::model_defaults::get(app).unwrap_or_default();
    let key = format!("{purpose}_model_id");
    let Some(id) = text(channel, &key).or_else(|| text(&defaults, &key)) else {
        return fallback(app, channel, purpose);
    };
    if matches!(id, "none" | "off") {
        return None;
    }
    Some(build(app, channel, purpose, id))
}

fn fallback(app: &App, channel: &Value, purpose: &str) -> Option<Result<Engine, String>> {
    let mut ids: Vec<String> = config::docs(&app.db, "models")
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m["enabled"] == true && crate::model_catalog::supports(m, purpose))
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    ids.sort();
    ids.into_iter()
        .find_map(|id| build(app, channel, purpose, &id).ok())
        .map(Ok)
}

fn kind_of(provider: &str, has_base: bool, purpose: &str) -> Option<Kind> {
    match provider {
        "kitten" => (purpose == "tts").then_some(Kind::Kitten),
        "gemini" => Some(Kind::Gemini),
        "elevenlabs" => Some(Kind::Eleven),
        "openai" | "groq" | "hiveagents" => Some(Kind::OpenAi),
        p if NO_ADAPTER.contains(&p) => None,
        _ => has_base.then_some(Kind::OpenAi),
    }
}

fn build(app: &App, channel: &Value, purpose: &str, id: &str) -> Result<Engine, String> {
    let name = if purpose == "stt" {
        "transcripción"
    } else {
        "síntesis de voz"
    };
    let row = app
        .db
        .col_get("models", id)
        .ok()
        .flatten()
        .ok_or_else(|| {
            format!("El modelo de {name} «{id}» ya no existe. Elígelo de nuevo en Providers.")
        })?
        .doc;
    if !crate::model_catalog::supports(&row, purpose) || row["enabled"] != true {
        return Err(format!(
            "El modelo de {name} «{id}» no está habilitado. Habilítalo en Providers."
        ));
    }
    let provider = row["provider_id"].as_str().unwrap_or_default().to_owned();
    let provider_row = app
        .db
        .col_get("providers", &provider)
        .ok()
        .flatten()
        .map(|r| r.doc)
        .filter(|p| p["enabled"] == true && p["active"] == true)
        .ok_or_else(|| {
            format!("El proveedor {provider} de la {name} no está activo. Actívalo en Providers.")
        })?;
    let configured = provider_row["base_url"]
        .as_str()
        .map(|b| b.trim().trim_end_matches('/'))
        .filter(|b| !b.is_empty());
    let kind = kind_of(&provider, configured.is_some(), purpose).ok_or_else(|| {
        format!("Hive todavía no tiene adaptador de {name} para el proveedor {provider}.")
    })?;
    let key = if kind == Kind::Kitten {
        String::new()
    } else {
        config::secret(&app.db, &app.home, &format!("provider:{provider}:api_key"))
            .ok()
            .flatten()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| format!("Falta la API key del proveedor {provider}."))?
    };
    let base = match (kind, provider.as_str()) {
        (Kind::OpenAi, "openai") => configured.unwrap_or("https://api.openai.com/v1").to_owned(),
        (Kind::OpenAi, "groq") => configured
            .unwrap_or("https://api.groq.com/openai/v1")
            .to_owned(),
        (Kind::OpenAi, "hiveagents") => format!("{}/v1", crate::video::hiveagents::base(app)),
        (Kind::OpenAi, _) => configured.unwrap_or_default().to_owned(),
        (Kind::Gemini, _) => configured.unwrap_or(GEMINI_API).to_owned(),
        (Kind::Eleven, _) => configured.unwrap_or(ELEVEN_API).to_owned(),
        (Kind::Kitten, _) => String::new(),
    };
    let voice = (purpose == "tts")
        .then(|| text(channel, "tts_voice_id").map(str::to_owned))
        .flatten();
    Ok(Engine {
        wire: config::wire_model(&provider, id).to_owned(),
        provider,
        base,
        key,
        voice,
        kind,
    })
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| "no se pudo crear el cliente HTTP".to_owned())
}

/// What the provider answered, in words the person can act on. Never the provider's own body or any URL.
fn http_failure(provider: &str, status: u16, what: &str) -> String {
    match status {
        401 | 403 => format!("{provider} rechazó la API key (revisa la clave del proveedor)."),
        404 => format!("{provider} no ofrece ese modelo o ruta para {what}."),
        413 => format!("El audio es demasiado grande para {provider}."),
        429 => format!("{provider} alcanzó su límite de solicitudes. Espera un momento."),
        500.. => format!("{provider} falló al {what} (HTTP {status})."),
        _ => format!("{provider} rechazó la solicitud de {what} (HTTP {status})."),
    }
}

fn network(provider: &str, error: &reqwest::Error) -> String {
    if error.is_timeout() {
        format!("{provider} tardó demasiado en responder.")
    } else {
        format!("No se pudo contactar a {provider}.")
    }
}

/// The audio type without its parameters (`audio/ogg; codecs=opus` → `audio/ogg`).
fn base_mime(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "audio/ogg" | "audio/opus" | "application/ogg" => "ogg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "audio/aac" => "m4a",
        "audio/webm" => "webm",
        "audio/flac" | "audio/x-flac" => "flac",
        _ => "ogg",
    }
}

/// The text of a voice note.
pub(crate) async fn transcribe(
    engine: &Engine,
    audio: &[u8],
    mime: &str,
) -> Result<String, String> {
    if audio.is_empty() {
        return Err("La nota de voz llegó vacía.".into());
    }
    if audio.len() > MAX_AUDIO_BYTES {
        return Err(format!(
            "La nota de voz pesa más de {} MB.",
            MAX_AUDIO_BYTES / 1_048_576
        ));
    }
    let mime = base_mime(mime);
    let heard = match engine.kind {
        Kind::OpenAi => transcribe_openai(engine, audio, &mime).await?,
        Kind::Gemini => transcribe_gemini(engine, audio, &mime).await?,
        Kind::Eleven => transcribe_eleven(engine, audio, &mime).await?,
        Kind::Kitten => return Err("Kitten solo sintetiza voz, no transcribe.".into()),
    };
    let heard = heard.trim().to_owned();
    if heard.is_empty() {
        return Err("No se entendió nada en la nota de voz.".into());
    }
    Ok(heard)
}

async fn transcribe_openai(engine: &Engine, audio: &[u8], mime: &str) -> Result<String, String> {
    let name = format!("voz.{}", extension(mime));
    let (content_type, body) = channels::multipart_typed(
        &[("model", engine.wire.as_str()), ("response_format", "json")],
        "file",
        &name,
        mime,
        audio,
    );
    let response = client()?
        .post(format!("{}/audio/transcriptions", engine.base))
        .bearer_auth(&engine.key)
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|e| network(&engine.provider, &e))?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(http_failure(&engine.provider, status, "transcribir"));
    }
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    parsed["text"]
        .as_str()
        .map(str::to_owned)
        // Some compatible servers answer the bare text.
        .or_else(|| (!body.trim_start().starts_with('{')).then(|| body.clone()))
        .ok_or_else(|| format!("{} no devolvió ninguna transcripción.", engine.provider))
}

async fn transcribe_eleven(engine: &Engine, audio: &[u8], mime: &str) -> Result<String, String> {
    let name = format!("voz.{}", extension(mime));
    let (content_type, body) = channels::multipart_typed(
        &[("model_id", engine.wire.as_str())],
        "file",
        &name,
        mime,
        audio,
    );
    let response = client()?
        .post(format!("{}/v1/speech-to-text", engine.base))
        .header("xi-api-key", &engine.key)
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|e| network(&engine.provider, &e))?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(http_failure(&engine.provider, status, "transcribir"));
    }
    serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|j| j["text"].as_str().map(str::to_owned))
        .ok_or_else(|| format!("{} no devolvió ninguna transcripción.", engine.provider))
}

async fn transcribe_gemini(engine: &Engine, audio: &[u8], mime: &str) -> Result<String, String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let body = json!({"contents":[{"parts":[
        {"text":"Transcribe literalmente lo que se dice en este audio, en el idioma original, sin resumir ni comentar. Responde solo con la transcripción. Si no hay voz, responde exactamente: [sin voz]"},
        {"inlineData":{"mimeType":mime,"data":STANDARD.encode(audio)}}]}]});
    let response = client()?
        .post(format!(
            "{}/models/{}:generateContent",
            engine.base, engine.wire
        ))
        .header("x-goog-api-key", &engine.key)
        .json(&body)
        .send()
        .await
        .map_err(|e| network(&engine.provider, &e))?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(http_failure(&engine.provider, status, "transcribir"));
    }
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let said: String = parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    if said.trim() == "[sin voz]" {
        return Err("No se entendió nada en la nota de voz.".into());
    }
    Ok(said)
}

/// The Markdown of an answer as plain words for a voice: what the screen shows as formatting (headings, bold, tables,
/// links, images, code, emoji, arrows, rules) is not read aloud. `None` when nothing is left or it is too long to be
/// spoken whole.
pub(crate) fn speakable(markdown: &str) -> Option<String> {
    let mut sentences: Vec<String> = vec![];
    let mut in_code = false;
    for raw in markdown.lines() {
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code || line.is_empty() || is_rule(line) {
            continue;
        }
        // Tables: the separator row (`|---|:--:|`) says nothing; the other rows are read cell by cell.
        let line = if line.contains('|') {
            let cells: Vec<&str> = line
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            if cells
                .iter()
                .all(|c| is_rule(c) || c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')))
            {
                continue;
            }
            cells.join(", ")
        } else {
            line.to_owned()
        };
        // Heading marks, quotes and list bullets or numbers (`1.`, `2)`) at the start.
        let mut line = line.trim_start_matches(['#', '>']).trim_start().to_owned();
        line = strip_bullet(&line).to_owned();
        let clean = plain_words(&line);
        if clean.chars().any(char::is_alphanumeric) {
            sentences.push(clean);
        }
    }
    // Every line ends in a pause, so a list or a heading is not run into the next sentence.
    let plain = sentences
        .into_iter()
        .map(|s| {
            if s.ends_with(['.', '!', '?', ':', ';', '…']) {
                s
            } else {
                format!("{s}.")
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    (!plain.is_empty() && plain.chars().count() <= MAX_SPOKEN_CHARS).then_some(plain)
}

/// `---`, `***`, `___`, `===`: a horizontal rule.
fn is_rule(line: &str) -> bool {
    let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    t.chars().count() >= 3 && t.chars().all(|c| matches!(c, '-' | '*' | '_' | '='))
}

/// A list marker at the start of a line: `- `, `* `, `+ `, `1. `, `2) `.
fn strip_bullet(line: &str) -> &str {
    if let Some(rest) = line
        .strip_prefix(['-', '*', '+'])
        .filter(|r| r.starts_with(' '))
    {
        return rest.trim_start();
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits)
        && let Some(rest) = line[digits..]
            .strip_prefix(['.', ')'])
            .filter(|r| r.starts_with(' '))
    {
        return rest.trim_start();
    }
    line
}

/// One line as words: images and links reduced to their text, URLs, HTML and emphasis marks gone, and only letters,
/// digits and the punctuation a voice follows kept (no emoji, arrows, bullets or other symbols).
fn plain_words(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        // `![alt](url)` is a picture: nothing to say; `[text](url)` is its text.
        let is_image = rest[..open].ends_with('!');
        text.push_str(&rest[..open - usize::from(is_image)]);
        let after = &rest[open + 1..];
        match after
            .find("](")
            .and_then(|mid| after[mid + 2..].find(')').map(|end| (mid, mid + 2 + end)))
        {
            Some((mid, end)) => {
                if !is_image {
                    text.push_str(&after[..mid]);
                }
                rest = &after[end + 1..];
            }
            None => {
                text.push(' ');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    // HTML tags (`<br>`, `<b>`) and bare addresses.
    let mut no_tags = String::with_capacity(text.len());
    let mut inside = false;
    for c in text.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => inside = false,
            _ if !inside => no_tags.push(c),
            _ => {}
        }
    }
    let words: Vec<String> = no_tags
        .split_whitespace()
        .filter(|w| {
            let w = w.trim_start_matches(['(', '"', '\'']).to_lowercase();
            !(w.starts_with("http://") || w.starts_with("https://") || w.starts_with("www."))
        })
        .map(|w| {
            w.replace("->", ", ")
                .replace("=>", ", ")
                .replace('%', " por ciento")
                .replace('&', " y ")
        })
        .collect();
    let spoken: String = words
        .join(" ")
        .chars()
        // Emphasis and code marks hug the words (`**hola**,`): they go without leaving a gap.
        .filter(|c| !matches!(c, '*' | '_' | '`' | '~'))
        .map(|c| {
            if c.is_alphanumeric()
                || c.is_whitespace()
                || matches!(
                    c,
                    '.' | ','
                        | ';'
                        | ':'
                        | '!'
                        | '?'
                        | '¿'
                        | '¡'
                        | '('
                        | ')'
                        | '"'
                        | '\''
                        | '-'
                        | '–'
                        | '—'
                        | '…'
                        | '$'
                        | '€'
                        | '/'
                )
            {
                c
            } else if matches!(c, '→' | '←' | '↔' | '⇒' | '•' | '·' | '▶' | '►') {
                ',' // an arrow or a bullet between two things reads as a pause
            } else {
                ' ' // `*`, `_`, `#`, backticks, emoji, variation selectors and the rest
            }
        })
        .collect();
    let mut out = spoken.split_whitespace().collect::<Vec<_>>().join(" ");
    // A pause with nothing before it (`, hola`) or doubled (`,,`) left by the replacements.
    out = out.replace(" ,", ",").replace(" .", ".");
    while out.contains(",,") || out.contains(", ,") {
        out = out.replace(",,", ",").replace(", ,", ",");
    }
    out.trim_matches(|c: char| c == ',' || c.is_whitespace())
        .to_owned()
}

/// Speak `text` with the engine.
pub(crate) async fn synthesize(app: &App, engine: &Engine, text: &str) -> Result<Audio, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("No hay texto que decir.".into());
    }
    match engine.kind {
        Kind::OpenAi => synthesize_openai(app, engine, text).await,
        Kind::Gemini => synthesize_gemini(engine, text).await,
        Kind::Eleven => {
            let voice = engine.voice.as_deref().unwrap_or(DEFAULT_ELEVEN_VOICE);
            let bytes = crate::video::eleven::synthesize(
                &engine.key,
                voice,
                text,
                &json!({"model_id":engine.wire}),
            )
            .await
            .map_err(|e| e.message)?;
            Ok(Audio {
                bytes,
                mime: "audio/mpeg",
                ext: "mp3",
            })
        }
        Kind::Kitten => {
            let bytes = crate::kitten::speak(app, text, engine.voice.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            Ok(Audio {
                bytes,
                mime: "audio/wav",
                ext: "wav",
            })
        }
    }
}

/// HiveAgents names its models and voices its own way (Kokoro or Qwen3 voices, and each voice belongs to one of them):
/// the studio's client tries the models for a voice, and this tries the chosen voice first and then the others.
async fn synthesize_hiveagents(app: &App, engine: &Engine, text: &str) -> Result<Audio, String> {
    let listed = crate::video::hiveagents::list_voices(app, &engine.key)
        .await
        .unwrap_or_default();
    let engine_of = |voice: &str| -> Option<String> {
        listed
            .iter()
            .find(|v| v["voice_id"].as_str() == Some(voice))
            .and_then(|v| v["engine"].as_str().map(str::to_owned))
    };
    let known = ["kokoro", "qwen3-tts"];
    // The chosen voice first, spoken by its own engine (the list says which; failing that, the channel's model).
    if let Some(voice) = &engine.voice {
        let voice = if voice.starts_with(crate::video::hiveagents::PREFIX) {
            voice.clone()
        } else {
            format!("{}{voice}", crate::video::hiveagents::PREFIX)
        };
        let model = engine_of(&voice)
            .filter(|m| known.contains(&m.as_str()))
            .or_else(|| {
                known
                    .contains(&engine.wire.as_str())
                    .then(|| engine.wire.clone())
            });
        let models: Vec<&str> = model.as_deref().map_or_else(|| known.to_vec(), |m| vec![m]);
        return crate::video::hiveagents::synthesize_with(app, &engine.key, &voice, text, &models)
            .await
            .map(|bytes| Audio {
                bytes,
                mime: "audio/wav",
                ext: "wav",
            })
            .map_err(|e| format!("No se pudo generar la voz elegida ({voice}): {}", e.message));
    }
    // No voice chosen: the first voice of the channel's engine that works.
    let mut reason = "HiveAgents no tiene voces disponibles.".to_owned();
    let wanted = known
        .contains(&engine.wire.as_str())
        .then_some(engine.wire.as_str());
    for voice in listed
        .iter()
        .filter(|v| wanted.is_none_or(|m| v["engine"].as_str().is_none_or(|e| e == m)))
        .filter_map(|v| v["voice_id"].as_str())
        .take(6)
    {
        let models: Vec<&str> = wanted.map_or_else(|| known.to_vec(), |m| vec![m]);
        match crate::video::hiveagents::synthesize_with(app, &engine.key, voice, text, &models)
            .await
        {
            Ok(bytes) => {
                return Ok(Audio {
                    bytes,
                    mime: "audio/wav",
                    ext: "wav",
                });
            }
            Err(e) => {
                reason = e.message;
                if !e.code.is_empty() && e.code != "invalid" {
                    break;
                }
            }
        }
    }
    Err(reason)
}

async fn synthesize_openai(app: &App, engine: &Engine, text: &str) -> Result<Audio, String> {
    if engine.provider == "hiveagents" {
        return synthesize_hiveagents(app, engine, text).await;
    }
    // Groq and HiveAgents answer WAV; the others can give MP3, which every channel plays.
    let wav = matches!(engine.provider.as_str(), "groq" | "hiveagents");
    let voice = match (&engine.voice, engine.provider.as_str()) {
        (Some(voice), _) => voice
            .strip_prefix(crate::video::hiveagents::PREFIX)
            .unwrap_or(voice)
            .to_owned(),
        (None, "hiveagents") => crate::video::hiveagents::list_voices(app, &engine.key)
            .await
            .map_err(|e| e.message)?
            .first()
            .and_then(|v| v["voice_id"].as_str())
            .map(|v| {
                v.trim_start_matches(crate::video::hiveagents::PREFIX)
                    .to_owned()
            })
            .ok_or("HiveAgents no tiene voces disponibles.")?,
        (None, "groq") => "autumn".to_owned(),
        (None, _) => "alloy".to_owned(),
    };
    let format = if wav { "wav" } else { "mp3" };
    let response = client()?
        .post(format!("{}/audio/speech", engine.base))
        .bearer_auth(&engine.key)
        .json(&json!({"model":engine.wire,"input":text,"voice":voice,"response_format":format}))
        .send()
        .await
        .map_err(|e| network(&engine.provider, &e))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(http_failure(&engine.provider, status, "generar la voz"));
    }
    let bytes = crate::integrations::limited(response, MAX_AUDIO_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    if bytes.len() < 200 {
        return Err(format!("{} devolvió un audio vacío.", engine.provider));
    }
    Ok(if wav {
        Audio {
            bytes,
            mime: "audio/wav",
            ext: "wav",
        }
    } else {
        Audio {
            bytes,
            mime: "audio/mpeg",
            ext: "mp3",
        }
    })
}

async fn synthesize_gemini(engine: &Engine, text: &str) -> Result<Audio, String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let voice = engine.voice.as_deref().unwrap_or(DEFAULT_GEMINI_VOICE);
    let body = json!({"contents":[{"parts":[{"text":text}]}],
        "generationConfig":{"responseModalities":["AUDIO"],
            "speechConfig":{"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":voice}}}}});
    let response = client()?
        .post(format!(
            "{}/models/{}:generateContent",
            engine.base, engine.wire
        ))
        .header("x-goog-api-key", &engine.key)
        .json(&body)
        .send()
        .await
        .map_err(|e| network(&engine.provider, &e))?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(http_failure(&engine.provider, status, "generar la voz"));
    }
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let data = parsed["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| p["inlineData"]["data"].as_str())
        .ok_or("Gemini no devolvió audio.")?;
    let pcm = STANDARD
        .decode(data)
        .map_err(|_| "Gemini devolvió un audio ilegible.".to_owned())?;
    if pcm.len() < 200 {
        return Err("Gemini devolvió un audio vacío.".into());
    }
    // Raw 16-bit mono PCM at 24 kHz.
    Ok(Audio {
        bytes: wav(&pcm, 24_000),
        mime: "audio/wav",
        ext: "wav",
    })
}

/// A WAV file around 16-bit mono PCM.
pub(crate) fn wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(pcm.len() + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// What the agent reads for a voice note, or the reason in words for the person.
pub(crate) async fn hear(voice: &ChannelVoice, audio: &[u8], mime: &str) -> Result<String, String> {
    match &voice.stt {
        None => Err("Este canal no tiene un modelo de transcripción. Elige uno en Providers → Voz y envíame texto mientras tanto.".into()),
        Some(Err(reason)) => Err(reason.clone()),
        Some(Ok(engine)) => transcribe(engine, audio, mime).await,
    }
}

/// The spoken version of an answer, when this channel should have one. `heard_voice`: the message that
/// started the turn was a voice note.
pub(crate) async fn speak_answer(
    app: &App,
    voice: &ChannelVoice,
    heard_voice: bool,
    answer: &str,
) -> Option<Audio> {
    let wanted = match voice.mode {
        ReplyMode::Off => false,
        ReplyMode::WhenVoice => heard_voice,
        ReplyMode::Always => true,
    };
    if !wanted {
        return None;
    }
    let Some(Ok(engine)) = &voice.tts else {
        return None;
    };
    let words = speakable(answer)?;
    let audio = synthesize(app, engine, &words).await.ok()?;
    Some(playable(audio).await)
}

/// What the chat apps play: Telegram, WhatsApp, Discord and Slack do not play a WAV (it arrives as a file that will not
/// open), but all of them play an MP3. Without ffmpeg the WAV goes as it is.
pub(crate) async fn playable(audio: Audio) -> Audio {
    if audio.mime != "audio/wav" || !crate::video::media::have_ffmpeg() {
        return audio;
    }
    let Ok(scratch) = crate::video::media::Scratch::new("voz") else {
        return audio;
    };
    if scratch.write("in.wav", &audio.bytes).is_err() {
        return audio;
    }
    let mut args = crate::video::media::args(&[
        "-y",
        "-i",
        "in.wav",
        "-vn",
        "-ac",
        "1",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "96k",
    ]);
    args.push("out.mp3".to_owned());
    match crate::video::media::ffmpeg(&args, Some(scratch.dir())).await {
        Ok((true, _)) => match scratch.read("out.mp3") {
            Ok(bytes) if bytes.len() > 200 => Audio {
                bytes,
                mime: "audio/mpeg",
                ext: "mp3",
            },
            _ => audio,
        },
        _ => audio,
    }
}

/// Run a future to completion from the synchronous router, on its own thread and runtime, so it may borrow the app.
fn block_on<T: Send>(future: impl std::future::Future<Output = T> + Send) -> crate::Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| -> crate::Result<T> {
                Ok(tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(future))
            })
            .join()
            .map_err(|_| "Falló el cliente HTTP nativo")?
    })
}

/// The voice of the app's own chat (the `webchat` channel): its choice, then the system's.
fn chat_voice(app: &App) -> ChannelVoice {
    match app.owner_id() {
        Ok(owner) => for_channel(app, &owner, "webchat"),
        Err(_) => from_config(app, &json!({})),
    }
}

/// The app's chat dictates and speaks:
/// - `POST /api/voice/transcribe` with `{audio: <base64>, mime}` → `{ok, text}`.
/// - `POST /api/voice/speak` with `{text}` → `{ok, audio: <base64>, mime}`, the answer as speech (only when it is short
///   enough to be spoken whole; otherwise `{ok:false}` and the chat just shows it).
pub(crate) fn route(
    app: &App,
    method: &str,
    path: &str,
    body: &[u8],
) -> crate::Result<Option<(u16, Value)>> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    if !matches!(path, "/api/voice/transcribe" | "/api/voice/speak") {
        return Ok(None);
    }
    if method != "POST" {
        return Ok(Some((405, json!({"error":"Método no permitido"}))));
    }
    let doc: Value = serde_json::from_slice(body)?;
    let voice = chat_voice(app);
    if path == "/api/voice/speak" {
        let Some(words) = speakable(doc["text"].as_str().unwrap_or_default()) else {
            return Ok(Some((
                422,
                json!({"ok":false,"error":"La respuesta no se puede leer en voz alta (vacía o demasiado larga)."}),
            )));
        };
        let engine = match &voice.tts {
            Some(Ok(engine)) => engine.clone(),
            Some(Err(reason)) => return Ok(Some((422, json!({"ok":false,"error":reason})))),
            None => {
                return Ok(Some((
                    422,
                    json!({"ok":false,"error":"No hay un modelo de voz (TTS). Elige uno en Proveedores."}),
                )));
            }
        };
        let spoken = block_on(synthesize(app, &engine, &words))?;
        return Ok(Some(match spoken {
            Ok(audio) => (
                200,
                json!({"ok":true,"audio":STANDARD.encode(&audio.bytes),"mime":audio.mime}),
            ),
            Err(error) => (422, json!({"ok":false,"error":error})),
        }));
    }
    let Ok(audio) = STANDARD.decode(doc["audio"].as_str().unwrap_or_default().trim()) else {
        return Ok(Some((
            400,
            json!({"ok":false,"error":"El audio no es base64 válido."}),
        )));
    };
    let mime = doc["mime"].as_str().unwrap_or("audio/wav").to_owned();
    let reply = block_on(hear(&voice, &audio, &mime))?;
    Ok(Some(match reply {
        Ok(text) => (200, json!({"ok":true,"text":text})),
        Err(error) => (422, json!({"ok":false,"error":error})),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_wav_answer_goes_out_as_mp3() {
        if !crate::video::media::have_ffmpeg() {
            return;
        }
        let wav = Audio {
            bytes: wav(&vec![0u8; 16000], 8000),
            mime: "audio/wav",
            ext: "wav",
        };
        let out = playable(wav).await;
        assert_eq!((out.mime, out.ext), ("audio/mpeg", "mp3"));
        assert!(out.bytes.len() > 200);
        // An MP3 is left alone.
        let mp3 = Audio {
            bytes: vec![1; 10],
            mime: "audio/mpeg",
            ext: "mp3",
        };
        assert_eq!(playable(mp3).await.bytes, vec![1; 10]);
    }

    #[test]
    fn markdown_is_spoken_as_words() {
        let said = speakable(
            "# Título\n\nHola **mundo**, mira [esto](https://x.test/a).\n```\ncodigo()\n```\n- uno",
        )
        .unwrap();
        assert_eq!(said, "Título. Hola mundo, mira esto. uno.");
        assert!(speakable("```\nsolo código\n```").is_none());
        assert!(speakable(&"palabra ".repeat(400)).is_none());
    }

    #[test]
    fn symbols_and_formatting_are_not_read_aloud() {
        let said = speakable(
            "## 🎉 Resumen ✅\n\n| Nombre | Valor |\n|---|:--:|\n| **Luz** | 50% |\n\n---\n1. Abre `config.toml` → listo\n* Mira https://x.test/a y ![logo](https://x.test/l.png)\n> _Nota_: <b>ojo</b> & cuidado ❌",
        )
        .unwrap();
        for bad in [
            "#", "|", "*", "_", "`", "✅", "🎉", "❌", "→", "http", "<", ">", "&", "---", "%",
        ] {
            assert!(!said.contains(bad), "«{bad}» en «{said}»");
        }
        assert!(
            said.contains("Resumen") && said.contains("Luz, 50 por ciento"),
            "{said}"
        );
        assert!(said.contains("Abre config.toml, listo"), "{said}");
        assert!(said.contains("Nota: ojo y cuidado"), "{said}");
        assert!(speakable("🎉 ✅ ---").is_none());
    }

    #[test]
    fn a_wav_has_a_valid_header() {
        let file = wav(&[0u8; 100], 24_000);
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(&file[8..12], b"WAVE");
        assert_eq!(file.len(), 144);
    }

    #[test]
    fn providers_map_to_their_adapter() {
        assert_eq!(kind_of("openai", false, "stt"), Some(Kind::OpenAi));
        assert_eq!(kind_of("hiveagents", false, "tts"), Some(Kind::OpenAi));
        assert_eq!(kind_of("gemini", false, "tts"), Some(Kind::Gemini));
        assert_eq!(kind_of("kitten", false, "tts"), Some(Kind::Kitten));
        assert_eq!(kind_of("kitten", false, "stt"), None);
        assert_eq!(kind_of("qwen", true, "tts"), None);
        assert_eq!(kind_of("mi-servidor", true, "stt"), Some(Kind::OpenAi));
        assert_eq!(kind_of("mi-servidor", false, "stt"), None);
    }

    #[test]
    fn the_audio_type_loses_its_parameters() {
        assert_eq!(base_mime("Audio/OGG; codecs=opus"), "audio/ogg");
        assert_eq!(extension("audio/ogg"), "ogg");
        assert_eq!(extension("audio/mpeg"), "mp3");
    }

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A one-shot HTTP server answering each connection with the next `(status, content type, body)`.
    async fn fake(
        responses: Vec<(u16, &'static str, Vec<u8>)>,
    ) -> (String, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, kind, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut got = Vec::new();
                let mut chunk = vec![0; 16384];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    got.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some(head) = text.find("\r\n\r\n") {
                        let length = text[..head]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if got.len() >= head + 4 + length {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                requests.push(got);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            requests
        });
        (base, handle)
    }

    fn engine(kind: Kind, provider: &str, base: &str) -> Engine {
        Engine {
            provider: provider.into(),
            wire: "wire-model".into(),
            base: base.into(),
            key: "sk-secret".into(),
            voice: None,
            kind,
        }
    }

    #[tokio::test]
    async fn a_voice_note_is_transcribed_with_an_openai_compatible_endpoint() {
        let (base, server) = fake(vec![
            (
                200,
                "application/json",
                br#"{"text":" hola mundo "}"#.to_vec(),
            ),
            (401, "application/json", b"{}".to_vec()),
            (200, "application/json", br#"{"text":"  "}"#.to_vec()),
        ])
        .await;
        let e = engine(Kind::OpenAi, "groq", &base);
        assert_eq!(
            transcribe(&e, b"OggS-audio", "audio/ogg; codecs=opus")
                .await
                .unwrap(),
            "hola mundo"
        );
        let denied = transcribe(&e, b"OggS-audio", "audio/ogg")
            .await
            .unwrap_err();
        assert!(
            denied.contains("rechazó la API key") && !denied.contains("sk-secret"),
            "{denied}"
        );
        assert!(
            transcribe(&e, b"OggS-audio", "audio/ogg")
                .await
                .unwrap_err()
                .contains("No se entendió")
        );
        assert!(
            transcribe(&e, b"", "audio/ogg")
                .await
                .unwrap_err()
                .contains("vacía")
        );
        let requests = server.await.unwrap();
        let first = String::from_utf8_lossy(&requests[0]).to_string();
        assert!(
            first.starts_with("POST /v1/audio/transcriptions"),
            "{first}"
        );
        assert!(
            first
                .to_lowercase()
                .contains("authorization: bearer sk-secret")
        );
        assert!(
            first.contains("name=\"model\"\r\n\r\nwire-model")
                && first.contains("filename=\"voz.ogg\"")
        );
    }

    #[tokio::test]
    async fn gemini_hears_inline_audio_and_speaks_pcm_as_wav() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let heard =
            json!({"candidates":[{"content":{"parts":[{"text":"buenos días"}]}}]}).to_string();
        let spoken = json!({"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"audio/L16;rate=24000","data":STANDARD.encode(vec![1u8; 400])}}]}}]}).to_string();
        let (base, server) = fake(vec![
            (200, "application/json", heard.into_bytes()),
            (200, "application/json", spoken.into_bytes()),
        ])
        .await;
        let e = engine(Kind::Gemini, "gemini", &base);
        assert_eq!(
            transcribe(&e, b"audio", "audio/ogg").await.unwrap(),
            "buenos días"
        );
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        let audio = synthesize(&app, &e, "hola").await.unwrap();
        assert_eq!((audio.mime, audio.ext), ("audio/wav", "wav"));
        assert_eq!(&audio.bytes[..4], b"RIFF");
        assert_eq!(audio.bytes.len(), 444);
        let requests = server.await.unwrap();
        let first = String::from_utf8_lossy(&requests[0]).to_string();
        assert!(first.starts_with("POST /v1/models/wire-model:generateContent"));
        assert!(first.to_lowercase().contains("x-goog-api-key: sk-secret"));
        assert!(
            String::from_utf8_lossy(&requests[1]).contains("\"responseModalities\":[\"AUDIO\"]")
        );
    }

    #[tokio::test]
    async fn openai_speech_asks_for_mp3_and_groq_for_wav() {
        let mp3 = vec![0xffu8; 300];
        let (base, server) = fake(vec![
            (200, "audio/mpeg", mp3.clone()),
            (200, "audio/wav", wav(&[0u8; 400], 24_000)),
            (429, "application/json", b"{}".to_vec()),
        ])
        .await;
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        let a = synthesize(&app, &engine(Kind::OpenAi, "openai", &base), "hola")
            .await
            .unwrap();
        assert_eq!((a.mime, a.bytes), ("audio/mpeg", mp3));
        let b = synthesize(&app, &engine(Kind::OpenAi, "groq", &base), "hola")
            .await
            .unwrap();
        assert_eq!(b.mime, "audio/wav");
        let limited = synthesize(&app, &engine(Kind::OpenAi, "openai", &base), "hola").await;
        assert!(limited.err().unwrap().contains("límite de solicitudes"));
        let requests = server.await.unwrap();
        let first = String::from_utf8_lossy(&requests[0]).to_string();
        assert!(
            first.starts_with("POST /v1/audio/speech")
                && first.contains("\"response_format\":\"mp3\"")
                && first.contains("\"voice\":\"alloy\""),
            "{first}"
        );
        let second = String::from_utf8_lossy(&requests[1]).to_string();
        assert!(
            second.contains("\"response_format\":\"wav\"")
                && second.contains("\"voice\":\"autumn\"")
        );
    }

    fn store(app: &App, provider: &str, base: Option<&str>, active: bool, key: bool) {
        use hivedb_core::PutOptions;
        app.db
            .col_put(
                "providers",
                provider,
                &json!({"id":provider,"enabled":true,"active":active,"base_url":base}),
                PutOptions::default(),
            )
            .unwrap();
        if key {
            config::store_secret(app, &format!("provider:{provider}:api_key"), "sk-secret")
                .unwrap();
        }
    }

    fn model(app: &App, id: &str, provider: &str, kind: &str, enabled: bool) {
        app.db.col_put("models", id, &json!({"id":id,"provider_id":provider,"model_type":kind,"enabled":enabled,"capabilities":format!("[\"{kind}\"]")}), hivedb_core::PutOptions::default()).unwrap();
    }

    #[test]
    fn a_channel_picks_its_models_from_the_enabled_providers() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        store(&app, "groq", None, true, true);
        store(&app, "openai", None, false, true);
        store(&app, "elevenlabs", None, true, false);
        store(&app, "qwen", Some("https://x.test/v1"), true, true);
        model(&app, "whisper-large-v3", "groq", "stt", true);
        model(&app, "gpt-transcribe", "openai", "stt", true);
        model(&app, "scribe_v3", "elevenlabs", "stt", true);
        model(&app, "qwen-asr", "qwen", "stt", true);
        model(&app, "off-model", "groq", "tts", false);

        // Nothing chosen: the first model that works (Groq's; OpenAI is inactive, ElevenLabs has no key).
        let fallback = resolve(&app, &json!({}), "stt").unwrap().unwrap();
        assert_eq!(fallback.provider, "groq");
        // Nothing usable for a purpose: no voice, and no complaint.
        assert!(resolve(&app, &json!({}), "tts").is_none());
        // The channel's own choice, on an active provider with a key.
        let e = resolve(
            &app,
            &json!({"stt_model_id":"whisper-large-v3","tts_voice_id":"x"}),
            "stt",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (e.kind, e.base.as_str()),
            (Kind::OpenAi, "https://api.groq.com/openai/v1")
        );
        // Each problem is said in words.
        let problem = |id: &str, purpose: &str| {
            resolve(&app, &json!({format!("{purpose}_model_id"):id}), purpose)
                .unwrap()
                .unwrap_err()
        };
        assert!(problem("gpt-transcribe", "stt").contains("no está activo"));
        assert!(problem("scribe_v3", "stt").contains("Falta la API key"));
        assert!(problem("qwen-asr", "stt").contains("adaptador"));
        assert!(problem("off-model", "tts").contains("no está habilitado"));
        assert!(problem("missing", "stt").contains("ya no existe"));
        // «none» turns a purpose off for the channel even when the system has a default.
        assert!(resolve(&app, &json!({"stt_model_id":"none"}), "stt").is_none());
        // The system default fills in when the channel says nothing.
        crate::model_defaults::set(&app, "whisper-large-v3", "stt").unwrap();
        assert!(resolve(&app, &json!({}), "stt").unwrap().is_ok());
        let mode = |v: Value| from_config(&app, &v).mode;
        assert_eq!(mode(json!({})), ReplyMode::WhenVoice);
        assert_eq!(mode(json!({"voice_reply":"always"})), ReplyMode::Always);
        assert_eq!(mode(json!({"voice_reply":"off"})), ReplyMode::Off);
    }

    #[tokio::test]
    async fn an_answer_is_spoken_only_when_the_channel_wants_it() {
        let (base, server) = fake(vec![(200, "audio/mpeg", vec![9u8; 300])]).await;
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        let voice = |mode| ChannelVoice {
            stt: None,
            tts: Some(Ok(engine(Kind::OpenAi, "openai", &base))),
            mode,
        };
        assert!(
            speak_answer(&app, &voice(ReplyMode::WhenVoice), false, "hola")
                .await
                .is_none()
        );
        assert!(
            speak_answer(&app, &voice(ReplyMode::Off), true, "hola")
                .await
                .is_none()
        );
        assert!(
            speak_answer(
                &app,
                &voice(ReplyMode::WhenVoice),
                true,
                &"largo ".repeat(400)
            )
            .await
            .is_none()
        );
        assert!(
            speak_answer(&app, &voice(ReplyMode::WhenVoice), true, "**hola**")
                .await
                .is_some()
        );
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[test]
    fn the_dictation_route_validates_its_input() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        assert!(route(&app, "GET", "/api/other", b"").unwrap().is_none());
        assert_eq!(
            route(&app, "GET", "/api/voice/transcribe", b"")
                .unwrap()
                .unwrap()
                .0,
            405
        );
        let bad = route(&app, "POST", "/api/voice/transcribe", br#"{"audio":"***"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(bad.0, 400);
        // No transcription model chosen: said in words, not a crash.
        let none = route(
            &app,
            "POST",
            "/api/voice/transcribe",
            br#"{"audio":"AAAA"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(none.0, 422);
        assert!(
            none.1["error"]
                .as_str()
                .unwrap()
                .contains("modelo de transcripción")
        );
        // Speaking: nothing to say, or no voice model, is said in words.
        let empty = route(
            &app,
            "POST",
            "/api/voice/speak",
            br#"{"text":"```\ncodigo\n```"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(empty.0, 422);
        let novoice = route(&app, "POST", "/api/voice/speak", br#"{"text":"Hola"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(novoice.0, 422);
        assert!(
            novoice.1["error"]
                .as_str()
                .unwrap()
                .contains("modelo de voz")
        );
    }
}
