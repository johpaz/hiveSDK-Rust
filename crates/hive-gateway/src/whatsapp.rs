//! WhatsApp Cloud API channel, by webhook.
//!
//! Meta calls `GET/POST /webhook/whatsapp/{channel id}` on a public HTTPS address that the
//! operator exposes (the gateway itself listens on localhost only; put a reverse proxy or
//! tunnel in front of that one path). This is the one route served **before** the bearer
//! token, so it carries its own protection:
//!
//! - **Every POST must be signed.** `X-Hub-Signature-256` is checked as an HMAC-SHA256 of
//!   the exact body with the app secret, in constant time; anything unsigned or wrongly
//!   signed is a 401 and is never parsed or acted upon. The app secret is mandatory.
//! - **Verification** (`hub.verify_token`) is compared in constant time too.
//! - **An unknown, disabled or misconfigured channel is a plain 404**, revealing nothing.
//! - Only **text, pictures and documents from numbers in `allowed_numbers`** (mandatory) is answered, and only
//!   messages for this channel's `phone_number_id`.
//! - **At most once.** WhatsApp redelivers a webhook it thinks failed, so message ids are
//!   recorded (persistently, the last 200) before anything runs and a seen id is dropped.
//!   The webhook answers 200 at once; the turn runs afterwards.
//! - Secrets never appear in statuses, errors or responses; the chat only gets the generic
//!   apology when something fails.
use crate::{
    channels,
    config::{self, App},
};
use http::Request;
use ring::hmac;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;

const MAX_TEXT_CHARS: usize = 4096;
const REMEMBERED: usize = 200;
const DEFAULT_API: &str = "https://graph.facebook.com/v21.0";

pub(crate) struct Settings {
    access_token: String,
    phone_number_id: String,
    app_secret: String,
    verify_token: String,
    allowed: HashSet<String>,
    api_base: String,
}

fn digits(number: &str) -> String {
    number.chars().filter(char::is_ascii_digit).collect()
}

pub(crate) fn parse(raw: &str) -> std::result::Result<Settings, String> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|_| "la configuración del canal no es JSON".to_owned())?;
    let text = |key: &str| {
        value[key]
            .as_str()
            .filter(|t| !t.is_empty() && t.len() <= 600 && !t.chars().any(char::is_whitespace))
            .map(str::to_owned)
    };
    let (Some(access_token), Some(phone_number_id), Some(app_secret), Some(verify_token)) = (
        text("access_token"),
        text("phone_number_id"),
        text("app_secret"),
        text("verify_token"),
    ) else {
        return Err(
            "faltan access_token, phone_number_id, app_secret (para firmar) y verify_token".into(),
        );
    };
    if !phone_number_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("phone_number_id debe ser numérico".into());
    }
    let allowed: HashSet<String> = value["allowed_numbers"]
        .as_array()
        .map(|numbers| {
            numbers
                .iter()
                .filter_map(Value::as_str)
                .map(digits)
                .filter(|n| (6..=15).contains(&n.len()))
                .collect()
        })
        .unwrap_or_default();
    if value["allowed_numbers"].as_array().is_some_and(|numbers| {
        numbers.iter().any(|n| {
            !n.as_str()
                .is_some_and(|s| (6..=15).contains(&digits(s).len()))
        })
    }) {
        return Err("allowed_numbers: números con prefijo de país (6 a 15 dígitos)".into());
    }
    // Sin lista el canal responde a cualquier número que le escriba (como en Hive).
    if value["allowed_numbers"]
        .as_array()
        .is_some_and(|n| n.len() > 1000)
    {
        return Err("allowed_numbers: hasta 1000 números".into());
    }
    let api_base = value["api_base"]
        .as_str()
        .unwrap_or(DEFAULT_API)
        .trim_end_matches('/')
        .to_owned();
    channels::safe_url(&api_base, "https", "http", false)
        .map_err(|reason| format!("api_base: {reason}"))?;
    Ok(Settings {
        access_token,
        phone_number_id,
        app_secret,
        verify_token,
        allowed,
        api_base,
    })
}

/// The channel's live status: it is a webhook, so it is `listening` when its configuration is usable.
pub(crate) fn status(app: &App, id: &str) -> Value {
    match config::secret(&app.db, &app.home, &format!("channel:{id}:config")) {
        Ok(Some(raw)) => match parse(&raw) {
            Ok(_) => {
                json!({"status":"listening","error":null,"webhook":format!("/webhook/whatsapp/{id}")})
            }
            Err(reason) => json!({"status":"error","error":reason}),
        },
        _ => json!({"status":"error","error":"el canal no tiene configuración"}),
    }
}

fn channel(app: &App, id: &str) -> Option<(String, Settings)> {
    let row = app.db.col_get("channels", id).ok().flatten()?.doc;
    if row["type"] != "whatsapp" || row["enabled"] != true || row["active"] != true {
        return None;
    }
    let owner = app.owner_id().ok()?;
    let user = config::row_owner(&row).map_or(owner, str::to_owned);
    let raw = config::secret(&app.db, &app.home, &format!("channel:{id}:config"))
        .ok()
        .flatten()?;
    Some((user, parse(&raw).ok()?))
}

fn signed(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(sent) = header
        .and_then(|h| h.strip_prefix("sha256="))
        .and_then(|hex| hex::decode(hex).ok())
    else {
        return false;
    };
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()),
        body,
        &sent,
    )
    .is_ok()
}

/// The ids of messages not seen before, recorded (persisted) before anything runs.
fn first_time(app: &App, id: &str, ids: Vec<String>) -> Vec<String> {
    channels::first_time(app, &format!("whatsapp:{id}"), ids, REMEMBERED)
}

async fn send(
    client: &reqwest::Client,
    settings: &Settings,
    to: &str,
    text: &str,
) -> std::result::Result<(), String> {
    for part in channels::chunks(text, MAX_TEXT_CHARS) {
        let body = json!({"messaging_product":"whatsapp","to":to,"type":"text","text":{"preview_url":false,"body":part}});
        let sent = client
            .post(format!(
                "{}/{}/messages",
                settings.api_base, settings.phone_number_id
            ))
            .bearer_auth(&settings.access_token)
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                if error.without_url().is_timeout() {
                    "tiempo de espera agotado".to_owned()
                } else {
                    "error de red con WhatsApp".to_owned()
                }
            })?;
        if !sent.status().is_success() {
            // Outside the 24-hour customer-service window WhatsApp only accepts approved templates.
            return Err(format!(
                "WhatsApp respondió {} (fuera de la ventana de 24 h solo admite plantillas)",
                sent.status().as_u16()
            ));
        }
    }
    Ok(())
}

/// Send `text` on its own initiative to every allowed number (at most `channels::MAX_BROADCAST`).
pub(crate) async fn broadcast(raw: &str, text: &str) -> channels::Sent {
    let settings = match parse(raw) {
        Ok(settings) => settings,
        Err(reason) => return channels::Sent::failed(reason),
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
    else {
        return channels::Sent::failed("no se pudo crear el cliente HTTP".into());
    };
    let mut sent = channels::Sent::default();
    for number in settings.allowed.iter().take(channels::MAX_BROADCAST) {
        sent.record(send(&client, &settings, number, text).await);
    }
    sent
}

/// What a message carries besides words.
enum Media {
    Image(String),
    /// A voice note or audio file (its media id).
    Audio(String),
    Document {
        id: String,
        name: String,
        mime: String,
    },
}

/// The media id's description (size, type, short-lived URL), asked of the Graph API with the access token.
async fn media_info(settings: &Settings, media_id: &str) -> Option<Value> {
    if media_id.is_empty()
        || media_id.len() > 64
        || !media_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?
        .get(format!("{}/{media_id}", settings.api_base))
        .bearer_auth(&settings.access_token)
        .send()
        .await
        .ok()?
        .json::<Value>()
        .await
        .ok()
}

/// The download URL of a media description: only Meta's hosts over https, or the configured API host itself.
fn media_url(settings: &Settings, info: &Value) -> Option<reqwest::Url> {
    channels::trusted_file_url(
        info["url"].as_str()?,
        &["fbsbx.com", "facebook.com", "whatsapp.net", "fbcdn.net"],
        &settings.api_base,
    )
}

/// A picture sent to the number: its media id gives a short-lived URL (Graph API), and both calls
/// carry the access token. The bytes decide what it is.
async fn download_media(settings: &Settings, media_id: &str) -> Option<Value> {
    let info = media_info(settings, media_id).await?;
    if info["file_size"]
        .as_u64()
        .is_some_and(|s| s > channels::MAX_IMAGE_BYTES as u64)
        || !info["mime_type"]
            .as_str()
            .is_some_and(|m| channels::IMAGE_TYPES.contains(&m))
    {
        return None;
    }
    let url = media_url(settings, &info)?;
    let token = settings.access_token.clone();
    channels::fetch_image(|client| client.get(url).bearer_auth(token), None).await
}

/// A document sent to the number, saved in the agent's folder. Returns what the agent reads in its place, or the
/// reason in words for the person.
async fn receive_document(
    app: &Arc<App>,
    user: &str,
    settings: &Settings,
    id: &str,
    name: &str,
    mime: &str,
) -> std::result::Result<String, String> {
    let folder = channels::agent_folder(app, user).await?;
    let info = media_info(settings, id)
        .await
        .ok_or_else(|| format!("No pude descargar «{name}»."))?;
    if info["file_size"]
        .as_u64()
        .is_some_and(|size| size as usize > crate::documents::MAX_DOCUMENT_BYTES)
    {
        return Err(format!("«{name}» pesa más de 50 MB."));
    }
    let url = media_url(settings, &info).ok_or_else(|| format!("No pude descargar «{name}»."))?;
    let token = settings.access_token.clone();
    let bytes = channels::fetch_document(
        |c| c.get(url).bearer_auth(token),
        crate::documents::MAX_DOCUMENT_BYTES,
    )
    .await
    .map_err(|reason| format!("No pude descargar «{name}»: {reason}."))?;
    channels::save_document(&folder, name, mime, &bytes)
}

/// A voice note sent to the number, downloaded: its bytes and type, or the reason in words.
async fn download_audio(
    settings: &Settings,
    media_id: &str,
) -> std::result::Result<(Vec<u8>, String), String> {
    let info = media_info(settings, media_id)
        .await
        .ok_or("No pude descargar la nota de voz.")?;
    if info["file_size"]
        .as_u64()
        .is_some_and(|s| s as usize > crate::speech::MAX_AUDIO_BYTES)
    {
        return Err("La nota de voz pesa más de 20 MB.".into());
    }
    let mime = info["mime_type"].as_str().unwrap_or("audio/ogg").to_owned();
    let url = media_url(settings, &info).ok_or("No pude descargar la nota de voz.")?;
    let token = settings.access_token.clone();
    let bytes = channels::fetch_document(
        |c| c.get(url).bearer_auth(token),
        crate::speech::MAX_AUDIO_BYTES,
    )
    .await
    .map_err(|reason| format!("No pude descargar la nota de voz: {reason}."))?;
    Ok((bytes, mime))
}

/// Send a spoken answer: an audio message when WhatsApp plays the format (MP3, OGG), a file otherwise (WAV).
async fn send_voice(
    client: &reqwest::Client,
    settings: &Settings,
    to: &str,
    audio: &crate::speech::Audio,
) -> std::result::Result<(), String> {
    let (content_type, body) = channels::multipart_typed(
        &[("messaging_product", "whatsapp"), ("type", audio.mime)],
        "file",
        &format!("respuesta.{}", audio.ext),
        audio.mime,
        &audio.bytes,
    );
    let uploaded = client
        .post(format!(
            "{}/{}/media",
            settings.api_base, settings.phone_number_id
        ))
        .bearer_auth(&settings.access_token)
        .header("Content-Type", content_type)
        .body(body)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|_| "error de red con WhatsApp".to_owned())?;
    let status = uploaded.status();
    let uploaded: Value = uploaded.json().await.unwrap_or_default();
    let media_id = uploaded["id"]
        .as_str()
        .filter(|_| status.is_success())
        .ok_or_else(|| format!("WhatsApp no aceptó el audio ({})", status.as_u16()))?;
    let message = if audio.mime == "audio/wav" {
        json!({"type":"document","document":{"id":media_id,"filename":format!("respuesta.{}", audio.ext)}})
    } else {
        json!({"type":"audio","audio":{"id":media_id}})
    };
    let mut body = json!({"messaging_product":"whatsapp","to":to});
    for (key, value) in message.as_object().into_iter().flatten() {
        body[key] = value.clone();
    }
    let sent = client
        .post(format!(
            "{}/{}/messages",
            settings.api_base, settings.phone_number_id
        ))
        .bearer_auth(&settings.access_token)
        .json(&body)
        .send()
        .await
        .map_err(|_| "error de red con WhatsApp".to_owned())?;
    if sent.status().is_success() {
        Ok(())
    } else {
        Err(format!("WhatsApp respondió {}", sent.status().as_u16()))
    }
}

/// Send one file to an allowed number: upload it as media, then send a message that points at the media id.
pub(crate) async fn send_document(
    raw: &str,
    peer: &str,
    outgoing: &crate::documents::Outgoing,
) -> std::result::Result<(), String> {
    let settings = parse(raw)?;
    let to = digits(peer);
    if !settings.allowed.contains(&to) {
        return Err("ese número no está en la lista de números permitidos".into());
    }
    let network = |error: reqwest::Error| {
        if error.without_url().is_timeout() {
            "tiempo de espera agotado".to_owned()
        } else {
            "error de red con WhatsApp".to_owned()
        }
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "no se pudo crear el cliente HTTP".to_owned())?;
    let (content_type, body) = channels::multipart_typed(
        &[("messaging_product", "whatsapp"), ("type", outgoing.mime)],
        "file",
        &outgoing.filename,
        outgoing.mime,
        &outgoing.bytes,
    );
    let uploaded = client
        .post(format!(
            "{}/{}/media",
            settings.api_base, settings.phone_number_id
        ))
        .bearer_auth(&settings.access_token)
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(network)?;
    let status = uploaded.status();
    let uploaded: Value = uploaded.json().await.unwrap_or_default();
    let media_id = uploaded["id"]
        .as_str()
        .filter(|_| status.is_success())
        .ok_or_else(|| format!("WhatsApp no aceptó el archivo ({})", status.as_u16()))?;
    let mut document = json!({"id":media_id,"filename":outgoing.filename});
    if let Some(caption) = outgoing.caption.as_deref() {
        document["caption"] = json!(caption.chars().take(1024).collect::<String>());
    }
    let sent = client
        .post(format!(
            "{}/{}/messages",
            settings.api_base, settings.phone_number_id
        ))
        .bearer_auth(&settings.access_token)
        .json(
            &json!({"messaging_product":"whatsapp","to":to,"type":"document","document":document}),
        )
        .send()
        .await
        .map_err(network)?;
    if sent.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "WhatsApp respondió {} (fuera de la ventana de 24 h solo admite plantillas)",
            sent.status().as_u16()
        ))
    }
}

async fn answer(
    app: Arc<App>,
    user: String,
    settings: Arc<Settings>,
    from: String,
    text: String,
    media: Option<Media>,
    message_id: String,
) {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
    else {
        return;
    };
    let mut text = text;
    let mut attachments = vec![];
    let voice = {
        let (host, owner) = (app.clone(), user.clone());
        tokio::task::spawn_blocking(move || crate::speech::for_channel(&host, &owner, "whatsapp"))
            .await
            .ok()
    };
    let mut heard_voice = false;
    match media {
        Some(Media::Audio(media_id)) => {
            let said = async {
                let voice = voice
                    .as_ref()
                    .ok_or("No pude preparar la voz.".to_owned())?;
                let (bytes, mime) = download_audio(&settings, &media_id).await?;
                crate::speech::hear(voice, &bytes, &mime).await
            }
            .await;
            match said {
                Ok(heard) => {
                    heard_voice = true;
                    text = if text.is_empty() {
                        format!("(nota de voz) {heard}")
                    } else {
                        format!("{text}\n\n(nota de voz) {heard}")
                    };
                }
                Err(reason) => {
                    let _ = send(&client, &settings, &from, &format!("⚠️ {reason}")).await;
                    return;
                }
            }
        }
        Some(Media::Image(media_id)) => {
            match download_media(&settings, &media_id).await {
                Some(image) => attachments.push(image),
                None if text.is_empty() => {
                    let _ = send(&client, &settings, &from, channels::NOT_AN_IMAGE_TEXT).await;
                    return;
                }
                None => {}
            }
            if text.is_empty() {
                text = "Mira la imagen adjunta.".into();
            }
        }
        Some(Media::Document { id, name, mime }) => {
            match receive_document(&app, &user, &settings, &id, &name, &mime).await {
                Ok(manifest) => text = channels::with_manifest(&manifest, &text),
                Err(reason) => {
                    let _ = send(&client, &settings, &from, &format!("⚠️ {reason}")).await;
                    if text.is_empty() {
                        return;
                    }
                }
            }
        }
        None => {}
    }
    let title = format!("WhatsApp {from}");
    let (client_ref, settings_ref, from_ref) = (&client, &settings, &from);
    let notify = |question: String| async move {
        let _ = send(client_ref, settings_ref, from_ref, &question).await;
    };
    // «escribiendo…»: WhatsApp lo muestra hasta 25 s o hasta que llega la respuesta.
    let typing = async {
        loop {
            let _ = client
                .post(format!(
                    "{}/{}/messages",
                    settings.api_base, settings.phone_number_id
                ))
                .bearer_auth(&settings.access_token)
                .json(&json!({"messaging_product":"whatsapp","status":"read","message_id":message_id,"typing_indicator":{"type":"text"}}))
                .send()
                .await;
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    };
    let turn = channels::ask_agent_with(
        &app,
        &user,
        "whatsapp",
        &from,
        &title,
        &text,
        attachments,
        notify,
    );
    let reply = tokio::select! {
        reply = turn => reply,
        () = typing => unreachable!("the typing loop never ends"),
    };
    let answer = channels::reply_text(reply);
    let formatted = crate::markup::convert(&answer, crate::markup::Dialect::WhatsApp);
    let _ = send(&client, &settings, &from, &formatted).await;
    if let Some(voice) = &voice
        && let Some(audio) = crate::speech::speak_answer(&app, voice, heard_voice, &answer).await
    {
        let _ = send_voice(&client, &settings, &from, &audio).await;
    }
}

/// `(status, body)` for a request to `/webhook/whatsapp/{id}`. A string body is sent as plain text.
pub(crate) async fn handle(app: Arc<App>, request: Request<Vec<u8>>) -> (u16, Value) {
    let not_found = (404, json!({"error":"Canal desconocido"}));
    let Some(id) = request
        .uri()
        .path()
        .strip_prefix("/webhook/whatsapp/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
        .map(str::to_owned)
    else {
        return not_found;
    };
    // Counted before anything is read or verified: the route is public.
    if let Err(wait) = app.limit(crate::ratelimit::Kind::Webhook, &id) {
        return (
            429,
            json!({"error":"Demasiadas peticiones","retryAfterMs":wait}),
        );
    }
    let host = app.clone();
    let lookup = id.clone();
    let Ok(Some((user, settings))) =
        tokio::task::spawn_blocking(move || channel(&host, &lookup)).await
    else {
        return not_found;
    };
    match request.method().as_str() {
        "GET" => {
            let query =
                crate::server::query(request.uri().query().unwrap_or_default()).unwrap_or_default();
            let token = query
                .get("hub.verify_token")
                .map(String::as_bytes)
                .unwrap_or_default();
            let valid = query
                .get("hub.mode")
                .is_some_and(|mode| mode == "subscribe")
                && bool::from(token.ct_eq(settings.verify_token.as_bytes()));
            match query
                .get("hub.challenge")
                .filter(|c| valid && c.len() <= 200)
            {
                Some(challenge) => (200, Value::String(challenge.clone())),
                None => (403, json!({"error":"Verificación rechazada"})),
            }
        }
        "POST" => {
            let signature = request
                .headers()
                .get("x-hub-signature-256")
                .and_then(|v| v.to_str().ok());
            if !signed(&settings.app_secret, request.body(), signature) {
                return (401, json!({"error":"Firma inválida"}));
            }
            let Ok(payload) = serde_json::from_slice::<Value>(request.body()) else {
                return (200, json!({"ok":true}));
            };
            // (message id, sender, words, a picture or document)
            let mut wanted: Vec<(String, String, String, Option<Media>)> = vec![];
            if payload["object"] == "whatsapp_business_account" {
                for entry in payload["entry"].as_array().into_iter().flatten() {
                    for change in entry["changes"].as_array().into_iter().flatten() {
                        let value = &change["value"];
                        if value["metadata"]["phone_number_id"] != settings.phone_number_id.as_str()
                        {
                            continue;
                        }
                        for message in value["messages"].as_array().into_iter().flatten() {
                            let (Some(mid), Some(from)) =
                                (message["id"].as_str(), message["from"].as_str())
                            else {
                                continue;
                            };
                            // Words, or a picture with its caption; nothing else is answered.
                            let (text, media) = match message["type"].as_str() {
                                Some("text") => (
                                    message["text"]["body"].as_str().unwrap_or_default().trim(),
                                    None,
                                ),
                                Some("image") => (
                                    message["image"]["caption"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .trim(),
                                    message["image"]["id"]
                                        .as_str()
                                        .map(|id| Media::Image(id.to_owned())),
                                ),
                                Some("audio") => (
                                    "",
                                    message["audio"]["id"]
                                        .as_str()
                                        .map(|id| Media::Audio(id.to_owned())),
                                ),
                                Some("document") => (
                                    message["document"]["caption"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .trim(),
                                    message["document"]["id"]
                                        .as_str()
                                        .map(|id| Media::Document {
                                            id: id.to_owned(),
                                            name: message["document"]["filename"]
                                                .as_str()
                                                .unwrap_or("documento")
                                                .to_owned(),
                                            mime: message["document"]["mime_type"]
                                                .as_str()
                                                .unwrap_or("application/octet-stream")
                                                .to_owned(),
                                        }),
                                ),
                                _ => continue,
                            };
                            let from = digits(from);
                            if (settings.allowed.contains(&from) || settings.allowed.is_empty())
                                && (!text.is_empty() || media.is_some())
                                && text.chars().count() <= MAX_TEXT_CHARS
                            {
                                wanted.push((mid.to_owned(), from, text.to_owned(), media));
                            }
                        }
                    }
                }
            }
            let host = app.clone();
            let ids: Vec<String> = wanted.iter().map(|(mid, _, _, _)| mid.clone()).collect();
            let fresh: HashSet<String> =
                tokio::task::spawn_blocking(move || first_time(&host, &id, ids))
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
            let settings = Arc::new(settings);
            for (mid, from, text, media) in wanted {
                if fresh.contains(&mid) {
                    tokio::spawn(answer(
                        app.clone(),
                        user.clone(),
                        settings.clone(),
                        from,
                        text,
                        media,
                        mid,
                    ));
                }
            }
            (200, json!({"ok":true}))
        }
        _ => (405, json!({"error":"Método no permitido"})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str =
        r#""access_token":"EAAB","phone_number_id":"1055","app_secret":"shh","verify_token":"vt""#;

    #[test]
    fn the_configuration_is_validated_and_a_channel_without_numbers_or_a_secret_is_unusable() {
        let ok = parse(&format!(
            "{{{BASE},\"allowed_numbers\":[\"+57 300 111-2222\",\"15551234567\"]}}"
        ))
        .unwrap();
        assert!(
            ok.allowed.contains("573001112222") && ok.allowed.contains("15551234567"),
            "numbers are normalised to digits"
        );
        for (config, why) in [
            (format!("{{{BASE},\"allowed_numbers\":[\"123\"]}}"), "too short to be a number"),
            (r#"{"access_token":"a","phone_number_id":"1","verify_token":"v","allowed_numbers":["15551234567"]}"#.into(), "no app_secret: unsigned webhooks would be accepted"),
            (r#"{"phone_number_id":"1","app_secret":"s","verify_token":"v","allowed_numbers":["15551234567"]}"#.into(), "no access token"),
            (r#"{"access_token":"a","phone_number_id":"abc","app_secret":"s","verify_token":"v","allowed_numbers":["15551234567"]}"#.into(), "non-numeric phone id"),
            (format!("{{{BASE},\"allowed_numbers\":[\"15551234567\"],\"api_base\":\"http://evil.example\"}}"), "plain http to a remote host"),
            ("[]".into(), "not an object"),
        ] {
            assert!(parse(&config).is_err(), "{why}");
        }
    }

    #[test]
    fn signatures_are_checked_over_the_exact_body_and_anything_else_fails() {
        let sign = |secret: &str, body: &[u8]| {
            format!(
                "sha256={}",
                hex::encode(
                    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()), body)
                        .as_ref()
                )
            )
        };
        let body = br#"{"object":"whatsapp_business_account"}"#;
        assert!(signed("shh", body, Some(&sign("shh", body))));
        assert!(
            !signed("shh", body, Some(&sign("other", body))),
            "wrong secret"
        );
        assert!(
            !signed("shh", b"{}", Some(&sign("shh", body))),
            "a different body"
        );
        for bad in [
            None,
            Some(""),
            Some("sha256="),
            Some("sha256=zz"),
            Some("sha1=abcd"),
            Some(&sign("shh", body)[7..]),
        ] {
            assert!(!signed("shh", body, bad), "{bad:?}");
        }
    }
}
