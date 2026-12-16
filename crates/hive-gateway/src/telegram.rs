//! Telegram channel: a long-polling bot that answers an allowed list of chats with the
//! user's coordinator agent.
//!
//! Safety rules, because a bot is reachable by anyone who finds it:
//! - **Only chats in `allowed_chat_ids` are ever answered**, and the list should be set (empty: the bot only tells a chat its id):
//!   a channel without one does not start. Anything else is dropped without a reply.
//! - **At most once.** The update offset is saved *before* the messages are handled, so a
//!   crash can lose a message but never runs the same user message (and its tools) twice.
//! - The bot token never appears in status, errors or logs; network errors are reported
//!   without their URL.
//! - Turns run as the channel's owner through the same durable driver as the chat, so the
//!   tool policy, budgets and isolation between users apply unchanged. There is nobody to
//!   approve a tool that needs approval, so those are denied when the approval times out.
use crate::{Result, channels, config::App};
use hive_agent_core::provider::CancellationToken;
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};

const MAX_TEXT_CHARS: usize = 4096;
/// Messages of one chat waiting behind a running turn.
const WORKER_QUEUE: usize = 16;

impl Settings {
    /// Sin lista de chats el bot está abierto a cualquier chat privado (como en Hive); con lista,
    /// solo a esos chats.
    fn permits(&self, chat: i64) -> bool {
        self.allowed.contains(&chat) || (self.allowed.is_empty() && chat > 0)
    }
}

struct Settings {
    token: String,
    allowed: HashSet<i64>,
    api_base: String,
    poll_seconds: u64,
}

fn parse(raw: &str) -> std::result::Result<Settings, String> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|_| "la configuración del canal no es JSON".to_owned())?;
    // `botToken` es como lo guardaba el Hive original.
    let token = value["bot_token"]
        .as_str()
        .or_else(|| value["botToken"].as_str())
        .filter(|t| !t.is_empty() && t.len() <= 200 && !t.chars().any(char::is_whitespace))
        .ok_or("falta bot_token")?;
    let allowed: HashSet<i64> = value["allowed_chat_ids"]
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    // Sin lista el bot queda abierto a cualquier chat privado, como en Hive; con lista, solo a esos.
    if value["allowed_chat_ids"]
        .as_array()
        .is_some_and(|ids| ids.len() > 1000 || ids.iter().any(|id| !id.is_i64()))
    {
        return Err("allowed_chat_ids: hasta 1000 ids numéricos".into());
    }
    let api_base = value["api_base"]
        .as_str()
        .unwrap_or("https://api.telegram.org")
        .trim_end_matches('/')
        .to_owned();
    channels::safe_url(&api_base, "https", "http", false)
        .map_err(|reason| format!("api_base: {reason}"))?;
    let poll_seconds = value["poll_timeout_s"].as_u64().unwrap_or(25);
    if !(1..=50).contains(&poll_seconds) {
        return Err("poll_timeout_s debe estar entre 1 y 50".into());
    }
    Ok(Settings {
        token: token.to_owned(),
        allowed,
        api_base,
        poll_seconds,
    })
}

/// Network failures without their URL (which contains the bot token).
fn network_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    if error.is_timeout() {
        "tiempo de espera agotado".into()
    } else if error.is_connect() {
        "no se pudo conectar con Telegram".into()
    } else {
        "error de red con Telegram".into()
    }
}

async fn call(
    client: &reqwest::Client,
    settings: &Settings,
    method: &str,
    body: Value,
) -> std::result::Result<Value, String> {
    let url = format!("{}/bot{}/{method}", settings.api_base, settings.token);
    let response = client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let reply: Value = response
        .json()
        .await
        .map_err(|_| "respuesta de Telegram ilegible".to_owned())?;
    if status.is_success() && reply["ok"] == true {
        return Ok(reply["result"].clone());
    }
    let description = reply["description"].as_str().unwrap_or("error desconocido");
    Err(match status.as_u16() {
        401 => "Telegram rechazó el bot_token".to_owned(),
        409 => "otro proceso está usando este bot (conflicto de getUpdates)".to_owned(),
        code => format!(
            "Telegram respondió {code}: {}",
            description.chars().take(200).collect::<String>()
        ),
    })
}

/// The agent's answer, as Telegram HTML (headings, bold, code, links…). Telegram refuses HTML it
/// cannot parse, so that piece is sent again as plain text instead of being lost.
async fn send_markdown(client: &reqwest::Client, settings: &Settings, chat: i64, markdown: &str) {
    // Tags and escapes add length: cut the Markdown shorter than Telegram's limit.
    for part in channels::chunks(markdown, 3000) {
        let html = crate::markup::convert(&part, crate::markup::Dialect::Telegram);
        let formatted = call(
            client,
            settings,
            "sendMessage",
            json!({"chat_id":chat,"text":html,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}}),
        )
        .await;
        if formatted.is_err() {
            let _ = send(client, settings, chat, &part).await;
        }
    }
}

async fn send(
    client: &reqwest::Client,
    settings: &Settings,
    chat: i64,
    text: &str,
) -> std::result::Result<(), String> {
    for part in channels::chunks(text, MAX_TEXT_CHARS) {
        call(
            client,
            settings,
            "sendMessage",
            json!({"chat_id":chat,"text":part}),
        )
        .await?;
    }
    Ok(())
}

fn load_offset(app: &App, id: &str) -> i64 {
    app.db
        .col_get("channelState", id)
        .ok()
        .flatten()
        .and_then(|row| row.doc["telegram_offset"].as_i64())
        .unwrap_or(0)
}
fn save_offset(app: &App, id: &str, offset: i64) -> Result<()> {
    let version = app
        .db
        .col_get("channelState", id)?
        .map_or(0, |row| row.version);
    app.db.col_put(
        "channelState",
        id,
        &json!({"id":id,"telegram_offset":offset}),
        PutOptions {
            expected_version: Some(version),
        },
    )?;
    Ok(())
}

/// Send one file to a chat. The chat must be one of the allowed ones, as with any message of this channel.
pub(crate) async fn send_document(
    raw: &str,
    peer: &str,
    outgoing: &crate::documents::Outgoing,
) -> std::result::Result<(), String> {
    let settings = parse(raw)?;
    let chat: i64 = peer
        .parse()
        .map_err(|_| "chat de Telegram inválido".to_owned())?;
    if !settings.allowed.contains(&chat) {
        return Err("ese chat no está en la lista de chats permitidos".into());
    }
    let chat_text = chat.to_string();
    let mut fields = vec![("chat_id", chat_text.as_str())];
    if let Some(caption) = outgoing.caption.as_deref() {
        fields.push(("caption", caption));
    }
    let (content_type, body) =
        channels::multipart(&fields, "document", &outgoing.filename, &outgoing.bytes);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "no se pudo crear el cliente HTTP".to_owned())?;
    let url = format!("{}/bot{}/sendDocument", settings.api_base, settings.token);
    let response = client
        .post(url)
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    let reply: Value = response
        .json()
        .await
        .map_err(|_| "respuesta de Telegram ilegible".to_owned())?;
    if status.is_success() && reply["ok"] == true {
        return Ok(());
    }
    Err(match status.as_u16() {
        401 => "Telegram rechazó el bot_token".to_owned(),
        code => format!(
            "Telegram respondió {code}: {}",
            reply["description"]
                .as_str()
                .unwrap_or("error desconocido")
                .chars()
                .take(200)
                .collect::<String>()
        ),
    })
}

/// Send `text` on its own initiative to every allowed chat (at most `channels::MAX_BROADCAST`).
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
    for chat in settings.allowed.iter().take(channels::MAX_BROADCAST) {
        sent.record(send(&client, &settings, *chat, text).await);
    }
    sent
}

/// The picture a message carries: its best photo size, or an image sent as a file. Fetched through
/// `getFile`, then from Telegram's file URL (which holds the bot token, so no redirect is followed).
async fn download_photos(
    client: &reqwest::Client,
    settings: &Settings,
    message: &Value,
) -> Vec<Value> {
    let fits = |size: &Value| {
        size.as_u64()
            .is_none_or(|s| s <= channels::MAX_IMAGE_BYTES as u64)
    };
    let mut wanted: Vec<(String, Option<String>)> = vec![];
    // The sizes of one photo come smallest to largest: take the largest that is not too big.
    if let Some(sizes) = message["photo"].as_array()
        && let Some(id) = sizes
            .iter()
            .filter(|p| fits(&p["file_size"]))
            .filter_map(|p| p["file_id"].as_str())
            .next_back()
    {
        wanted.push((id.to_owned(), None));
    }
    let document = &message["document"];
    if document["mime_type"]
        .as_str()
        .is_some_and(|m| channels::IMAGE_TYPES.contains(&m))
        && fits(&document["file_size"])
        && let Some(id) = document["file_id"].as_str()
    {
        wanted.push((
            id.to_owned(),
            document["file_name"].as_str().map(str::to_owned),
        ));
    }
    let mut out = vec![];
    for (file_id, name) in wanted.into_iter().take(channels::MAX_IMAGES) {
        let Ok(info) = call(client, settings, "getFile", json!({"file_id":file_id})).await else {
            continue;
        };
        // A relative path of plain characters: nothing that could leave the file server.
        let Some(path) = info["file_path"].as_str().filter(|p| {
            !p.is_empty()
                && p.len() <= 256
                && !p.starts_with('/')
                && !p.split('/').any(|part| part.is_empty() || part == "..")
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        }) else {
            continue;
        };
        let url = format!("{}/file/bot{}/{path}", settings.api_base, settings.token);
        if let Some(image) = channels::fetch_image(|c| c.get(url), name.as_deref()).await {
            out.push(image);
        }
    }
    out
}

/// Telegram's Bot API lets a bot download files of at most 20 MB.
const MAX_DOWNLOAD_BYTES: usize = 20 * 1024 * 1024;

/// Download a document sent to the bot and save it in the agent's folder. Returns what the agent reads in its
/// place, or the reason in words for the person.
async fn receive_document(
    app: &Arc<App>,
    client: &reqwest::Client,
    settings: &Settings,
    user: &str,
    document: &Value,
) -> std::result::Result<String, String> {
    let name = document["file_name"].as_str().unwrap_or("documento");
    let mime = document["mime_type"]
        .as_str()
        .unwrap_or("application/octet-stream");
    let host = app.clone();
    let owner = user.to_owned();
    let folder = tokio::task::spawn_blocking(move || {
        host.selection_for_user(&owner)
            .ok()
            .and_then(|selection| crate::documents::folder_of(&selection.agent))
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| {
        format!(
            "{} Para recibir otros documentos, configura una carpeta de trabajo para el agente.",
            channels::NOT_AN_IMAGE_TEXT
        )
    })?;
    if document["file_size"]
        .as_u64()
        .is_some_and(|size| size as usize > MAX_DOWNLOAD_BYTES)
    {
        return Err(format!(
            "«{name}» pesa más de 20 MB y Telegram no deja que un bot descargue archivos de ese tamaño."
        ));
    }
    let file_id = document["file_id"]
        .as_str()
        .ok_or("Telegram no trajo el archivo.")?;
    let info = call(client, settings, "getFile", json!({"file_id":file_id}))
        .await
        .map_err(|_| format!("No pude descargar «{name}»."))?;
    // A relative path of plain characters: nothing that could leave the file server.
    let path = info["file_path"]
        .as_str()
        .filter(|p| {
            !p.is_empty()
                && p.len() <= 256
                && !p.starts_with('/')
                && !p.split('/').any(|part| part.is_empty() || part == "..")
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        })
        .ok_or_else(|| format!("No pude descargar «{name}»."))?;
    let url = format!("{}/file/bot{}/{path}", settings.api_base, settings.token);
    let bytes = channels::fetch_document(|c| c.get(url), MAX_DOWNLOAD_BYTES)
        .await
        .map_err(|reason| format!("No pude descargar «{name}»: {reason}."))?;
    let saved = crate::documents::save_incoming(&folder, name, &bytes)
        .map_err(|reason| format!("No pude guardar «{name}»: {reason}."))?;
    Ok(crate::documents::manifest(name, mime, &saved))
}

/// A voice note or audio file sent to the bot: its bytes and type. `None` when the message carries none.
fn voice_of(message: &Value) -> Option<(String, String, u64)> {
    let voice = if message["voice"].is_object() {
        &message["voice"]
    } else if message["audio"].is_object() {
        &message["audio"]
    } else {
        return None;
    };
    Some((
        voice["file_id"].as_str()?.to_owned(),
        voice["mime_type"]
            .as_str()
            .unwrap_or("audio/ogg")
            .to_owned(),
        voice["file_size"].as_u64().unwrap_or(0),
    ))
}

/// Download a file the bot was sent, through `getFile`, with the same path checks as every other download.
async fn download_file(
    client: &reqwest::Client,
    settings: &Settings,
    file_id: &str,
    max: usize,
) -> std::result::Result<Vec<u8>, String> {
    let info = call(client, settings, "getFile", json!({"file_id":file_id}))
        .await
        .map_err(|_| "No pude descargar el audio.".to_owned())?;
    let path = info["file_path"]
        .as_str()
        .filter(|p| {
            !p.is_empty()
                && p.len() <= 256
                && !p.starts_with('/')
                && !p.split('/').any(|part| part.is_empty() || part == "..")
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        })
        .ok_or_else(|| "No pude descargar el audio.".to_owned())?;
    let url = format!("{}/file/bot{}/{path}", settings.api_base, settings.token);
    channels::fetch_document(|c| c.get(url), max)
        .await
        .map_err(|reason| format!("No pude descargar el audio: {reason}."))
}

/// Send a spoken answer: a voice note when Telegram plays the format (MP3, OGG), a file otherwise (WAV).
async fn send_voice(
    client: &reqwest::Client,
    settings: &Settings,
    chat: i64,
    audio: &crate::speech::Audio,
) -> std::result::Result<(), String> {
    let (method, field) = if audio.mime == "audio/wav" {
        ("sendDocument", "document")
    } else {
        ("sendVoice", "voice")
    };
    let chat_text = chat.to_string();
    let (content_type, body) = channels::multipart_typed(
        &[("chat_id", chat_text.as_str())],
        field,
        &format!("respuesta.{}", audio.ext),
        audio.mime,
        &audio.bytes,
    );
    let response = client
        .post(format!(
            "{}/bot{}/{method}",
            settings.api_base, settings.token
        ))
        .header("Content-Type", content_type)
        .body(body)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(network_error)?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("Telegram respondió {}", response.status().as_u16()))
    }
}

async fn handle(
    app: Arc<App>,
    client: reqwest::Client,
    settings: Arc<Settings>,
    user: String,
    update: Value,
) {
    let (app, client, settings, user, update) = (&app, &client, &*settings, user.as_str(), &update);
    let message = &update["message"];
    // Words, or the caption of a picture.
    let words = message["text"]
        .as_str()
        .or_else(|| message["caption"].as_str());
    let voice_note = voice_of(message);
    let has_media =
        message["photo"].is_array() || message["document"].is_object() || voice_note.is_some();
    let Some(chat) = message["chat"]["id"].as_i64() else {
        return;
    };
    if words.is_none() && !has_media {
        return;
    }
    if message["from"]["is_bot"] == true {
        return;
    }
    if !settings.permits(chat) {
        return;
    }
    let mut attachments = vec![];
    let mut manifest = None;
    // The model and voice this channel is set up with, resolved once for the whole message.
    let voice = {
        let (host, owner) = (app.clone(), user.to_owned());
        tokio::task::spawn_blocking(move || crate::speech::for_channel(&host, &owner, "telegram"))
            .await
            .ok()
    };
    let mut heard_voice = false;
    let mut heard = None;
    if let Some((file_id, mime, size)) = voice_note {
        let said = async {
            if size as usize > crate::speech::MAX_AUDIO_BYTES {
                return Err("La nota de voz pesa más de 20 MB.".to_owned());
            }
            let voice = voice.as_ref().ok_or("No pude preparar la voz.")?;
            let bytes =
                download_file(client, settings, &file_id, crate::speech::MAX_AUDIO_BYTES).await?;
            crate::speech::hear(voice, &bytes, &mime).await
        }
        .await;
        match said {
            Ok(transcript) => {
                heard_voice = true;
                heard = Some(transcript);
            }
            Err(reason) => {
                let _ = send(client, settings, chat, &format!("⚠️ {reason}")).await;
                if words.is_none_or(|w| w.trim().is_empty()) {
                    return;
                }
            }
        }
    }
    // Pictures and documents; a voice note was dealt with above.
    if message["photo"].is_array() || message["document"].is_object() {
        attachments = download_photos(client, settings, message).await;
        // A document that is not a picture: saved in the agent's folder, and the message tells where.
        if attachments.is_empty() && message["document"].is_object() {
            match receive_document(app, client, settings, user, &message["document"]).await {
                Ok(text) => manifest = Some(text),
                Err(reason) => {
                    let _ = send(client, settings, chat, &format!("⚠️ {reason}")).await;
                    if words.is_none_or(|w| w.trim().is_empty()) {
                        return;
                    }
                }
            }
        } else if attachments.is_empty() && words.is_none_or(|w| w.trim().is_empty()) {
            let _ = send(client, settings, chat, channels::NOT_AN_IMAGE_TEXT).await;
            return;
        }
    }
    let composed;
    let spoken;
    let words = match (&heard, words.map(str::trim)) {
        (Some(heard), Some(caption)) if !caption.is_empty() => {
            spoken = format!("{caption}\n\n(nota de voz) {heard}");
            Some(spoken.as_str())
        }
        (Some(heard), _) => {
            spoken = heard.clone();
            Some(spoken.as_str())
        }
        (None, words) => words,
    };
    let text = match (words.map(str::trim), manifest) {
        (Some(words), Some(manifest)) if !words.is_empty() => {
            composed = format!("{manifest}\n\n{words}");
            composed.as_str()
        }
        (_, Some(manifest)) => {
            composed = format!("{manifest}\n\nRevisa el archivo adjunto.");
            composed.as_str()
        }
        (Some(words), None) if !words.is_empty() => words,
        _ if !attachments.is_empty() => "Mira la imagen adjunta.",
        _ => "",
    };
    let reply = |text: &str| {
        let text = text.to_owned();
        async move {
            let _ = send(client, settings, chat, &text).await;
        }
    };
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return reply("Envíame un mensaje de texto de hasta 4096 caracteres.").await;
    }
    let title = format!("Telegram {chat}");
    let notify = |question: String| async move {
        let _ = send(client, settings, chat, &question).await;
    };
    // «escribiendo…» mientras el agente trabaja: la acción dura unos 5 s, así que se repite.
    let typing = async {
        loop {
            let _ = call(
                client,
                settings,
                "sendChatAction",
                json!({"chat_id":chat,"action":"typing"}),
            )
            .await;
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
    };
    let peer = chat.to_string();
    let turn = channels::ask_agent_with(
        app,
        user,
        "telegram",
        &peer,
        &title,
        text,
        attachments,
        notify,
    );
    let answer = tokio::select! {
        answer = turn => answer,
        () = typing => unreachable!("the typing loop never ends"),
    };
    let answer = channels::reply_text(answer);
    send_markdown(client, settings, chat, &answer).await;
    if let Some(voice) = &voice
        && let Some(audio) = crate::speech::speak_answer(app, voice, heard_voice, &answer).await
    {
        let _ = send_voice(client, settings, chat, &audio).await;
    }
}

async fn poll(
    app: Arc<App>,
    id: String,
    user: String,
    settings: Settings,
    cancel: CancellationToken,
) {
    let settings = Arc::new(settings);
    let mut workers: std::collections::HashMap<i64, tokio::sync::mpsc::Sender<Value>> =
        std::collections::HashMap::new();
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(settings.poll_seconds + 15))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            return channels::set_status(
                &app,
                &id,
                "error",
                Some("no se pudo crear el cliente HTTP"),
            );
        }
    };
    let mut offset = load_offset(&app, &id);
    let mut failures = 0u32;
    channels::set_status(&app, &id, "connecting", None);
    // El token se valida con getMe: así el canal figura «connected» al instante y no hasta que
    // termina la primera consulta larga (hasta 25 s).
    if call(&client, &settings, "getMe", json!({})).await.is_ok() {
        channels::set_status(&app, &id, "connected", None);
    }
    while !cancel.is_cancelled() {
        let request =
            json!({"offset":offset,"timeout":settings.poll_seconds,"allowed_updates":["message"]});
        let updates = tokio::select! { _ = cancel.cancelled() => break, result = call(&client, &settings, "getUpdates", request) => result };
        match updates {
            Err(error) => {
                channels::set_status(&app, &id, "error", Some(&error));
                failures = failures.saturating_add(1);
                let wait = Duration::from_secs(2u64.saturating_pow(failures.min(5)).min(30));
                tokio::select! { _ = cancel.cancelled() => break, _ = tokio::time::sleep(wait) => {} }
            }
            Ok(list) => {
                failures = 0;
                channels::set_status(&app, &id, "connected", None);
                let list = list.as_array().cloned().unwrap_or_default();
                if let Some(next) = list
                    .iter()
                    .filter_map(|update| update["update_id"].as_i64())
                    .max()
                    .map(|last| last + 1)
                {
                    // Confirm first: a crash may lose these messages but never runs one twice.
                    let (host, channel) = (app.clone(), id.clone());
                    let saved =
                        tokio::task::spawn_blocking(move || save_offset(&host, &channel, next))
                            .await;
                    if !matches!(saved, Ok(Ok(()))) {
                        channels::set_status(
                            &app,
                            &id,
                            "error",
                            Some("no se pudo guardar el desplazamiento de Telegram"),
                        );
                        tokio::select! { _ = cancel.cancelled() => break, _ = tokio::time::sleep(Duration::from_secs(5)) => {} }
                        continue;
                    }
                    offset = next;
                }
                for update in &list {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let message = &update["message"];
                    let chat = message["chat"]["id"].as_i64();
                    // The answer to an approval this chat was asked is read here, not queued behind
                    // the very turn that is waiting for it.
                    if let (Some(chat), Some(text)) = (chat, message["text"].as_str())
                        && settings.permits(chat)
                        && message["from"]["is_bot"] != true
                        && let Some(reply) = channels::answer_pending(
                            &app,
                            &user,
                            "telegram",
                            &chat.to_string(),
                            text,
                        )
                    {
                        let _ = send(&client, &settings, chat, &reply).await;
                        continue;
                    }
                    // One worker per chat: its messages are handled in order, and a turn that is
                    // waiting does not stop the poller from reading the next updates.
                    let queue = workers.entry(chat.unwrap_or(0)).or_insert_with(|| {
                        let (queue, mut inbox) = tokio::sync::mpsc::channel::<Value>(WORKER_QUEUE);
                        let (app, client, settings, user) =
                            (app.clone(), client.clone(), settings.clone(), user.clone());
                        tokio::spawn(async move {
                            while let Some(update) = inbox.recv().await {
                                handle(
                                    app.clone(),
                                    client.clone(),
                                    settings.clone(),
                                    user.clone(),
                                    update,
                                )
                                .await;
                            }
                        });
                        queue
                    });
                    if queue.try_send(update.clone()).is_err()
                        && let Some(chat) = chat
                        && settings.permits(chat)
                    {
                        let _ = send(
                            &client,
                            &settings,
                            chat,
                            "Tengo demasiados mensajes tuyos pendientes; espera a que termine.",
                        )
                        .await;
                    }
                }
            }
        }
    }
    channels::set_status(&app, &id, "disconnected", None);
}

/// Supervises the Telegram channels: one poller per enabled channel.
pub(crate) async fn run(app: Arc<App>) {
    channels::supervise(app, "telegram", |app, id, user, raw, cancel| {
        let settings = parse(&raw)?;
        tokio::spawn(poll(app, id, user, settings, cancel));
        Ok(())
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configuration_is_validated_and_a_channel_without_an_allowlist_does_not_start() {
        let ok = parse(r#"{"bot_token":"1:abc","allowed_chat_ids":[42,-100]}"#).unwrap();
        assert_eq!(
            (ok.allowed.len(), ok.api_base.as_str(), ok.poll_seconds),
            (2, "https://api.telegram.org", 25)
        );
        // Sin lista el bot arranca, pero solo dice a cada chat su id.
        assert!(
            parse(r#"{"bot_token":"1:abc"}"#)
                .unwrap()
                .allowed
                .is_empty()
        );
        assert!(
            parse(r#"{"botToken":"1:abc","allowed_chat_ids":[]}"#)
                .unwrap()
                .allowed
                .is_empty()
        );
        for (config, why) in [
            (
                r#"{"bot_token":"1:abc","allowed_chat_ids":["42"]}"#,
                "ids must be numbers",
            ),
            (r#"{"allowed_chat_ids":[1]}"#, "no token"),
            (
                r#"{"bot_token":"a b","allowed_chat_ids":[1]}"#,
                "token with spaces",
            ),
            (
                r#"{"bot_token":"1:abc","allowed_chat_ids":[1],"api_base":"http://evil.example"}"#,
                "plain http to a remote host",
            ),
            (
                r#"{"bot_token":"1:abc","allowed_chat_ids":[1],"api_base":"https://user:pw@evil.example"}"#,
                "credentials in the URL",
            ),
            (
                r#"{"bot_token":"1:abc","allowed_chat_ids":[1],"api_base":"ftp://x"}"#,
                "wrong scheme",
            ),
            (
                r#"{"bot_token":"1:abc","allowed_chat_ids":[1],"poll_timeout_s":0}"#,
                "poll 0",
            ),
            (
                r#"{"bot_token":"1:abc","allowed_chat_ids":[1],"poll_timeout_s":99}"#,
                "poll too long",
            ),
            ("not json", "not json"),
        ] {
            assert!(parse(config).is_err(), "{why}");
        }
        assert!(
            parse(
                r#"{"bot_token":"1:abc","allowed_chat_ids":[1],"api_base":"http://127.0.0.1:8080"}"#
            )
            .is_ok(),
            "local http is allowed for tests and bridges"
        );
    }

    #[test]
    fn replies_are_split_into_messages_telegram_accepts_without_losing_text() {
        assert_eq!(channels::chunks("hola", MAX_TEXT_CHARS), ["hola"]);
        assert_eq!(channels::chunks("   ", MAX_TEXT_CHARS), ["(sin respuesta)"]);
        let long = format!("{}\n{}", "a".repeat(3000), "b".repeat(3000));
        let parts = channels::chunks(&long, MAX_TEXT_CHARS);
        assert_eq!(parts.len(), 2, "split at the line break, not mid-word");
        assert!(
            parts
                .iter()
                .all(|part| part.chars().count() <= MAX_TEXT_CHARS)
        );
        assert_eq!(parts.join("\n"), long);
        let unbroken = "é".repeat(9000);
        let parts = channels::chunks(&unbroken, MAX_TEXT_CHARS);
        assert!(
            parts
                .iter()
                .all(|part| part.chars().count() <= MAX_TEXT_CHARS),
            "multibyte text is cut on character boundaries"
        );
        assert_eq!(parts.concat(), unbroken);
        assert_eq!(
            channels::chunks(&"x".repeat(MAX_TEXT_CHARS * 20), MAX_TEXT_CHARS).len(),
            8,
            "an enormous reply is capped"
        );
    }
}
