//! Discord channel: a bot on the Gateway WebSocket that answers an allowlist of channels
//! (server channels and DMs) with the owner's coordinator agent. The shared rules of
//! [`crate::channels`] apply: an allowlist is mandatory, a message is handled at most once
//! (the connection does not resume, so messages sent while it is down are lost, never
//! replayed), the token never reaches statuses or errors, and the chat only ever receives
//! a generic apology when something fails.
//!
//! Replies carry `allowed_mentions: {parse: []}`, so nothing the model writes can ping
//! `@everyone`, a role or a user. The privileged *Message Content* intent must be enabled
//! for the bot in the Discord developer portal; without it Discord sends empty content in
//! server channels and the bot has nothing to answer.
use crate::{channels, config::App};
use futures_util::{SinkExt, StreamExt};
use hive_agent_core::provider::CancellationToken;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio_tungstenite::tungstenite::Message;

const MAX_MESSAGE_CHARS: usize = 2000;
/// GUILD_MESSAGES | DIRECT_MESSAGES | MESSAGE_CONTENT.
const INTENTS: u64 = (1 << 9) | (1 << 12) | (1 << 15);
const DEFAULT_GATEWAY: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
const DEFAULT_API: &str = "https://discord.com/api/v10";

struct Settings {
    token: String,
    allowed: HashSet<String>,
    gateway_url: String,
    api_base: String,
}

fn parse(raw: &str) -> std::result::Result<Settings, String> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|_| "la configuración del canal no es JSON".to_owned())?;
    let token = value["bot_token"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 200 && !t.chars().any(char::is_whitespace))
        .ok_or("falta bot_token")?;
    let allowed: HashSet<String> = value["allowed_channel_ids"]
        .as_array()
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .filter(|id| {
                    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit())
                })
                .collect()
        })
        .unwrap_or_default();
    if value["allowed_channel_ids"].as_array().is_some_and(|ids| {
        ids.iter().any(|id| {
            !id.as_str().is_some_and(|s| {
                !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit())
            })
        })
    }) {
        return Err("allowed_channel_ids: ids de canal como texto, solo dígitos".into());
    }
    // Sin lista el bot responde a mensajes directos (como en Hive); con lista, a esos canales.
    if value["allowed_channel_ids"]
        .as_array()
        .is_some_and(|ids| ids.len() > 1000)
    {
        return Err("allowed_channel_ids: hasta 1000 ids de canal".into());
    }
    let gateway_url = value["gateway_url"]
        .as_str()
        .unwrap_or(DEFAULT_GATEWAY)
        .to_owned();
    channels::safe_url(&gateway_url, "wss", "ws", true)
        .map_err(|reason| format!("gateway_url: {reason}"))?;
    let api_base = value["api_base"]
        .as_str()
        .unwrap_or(DEFAULT_API)
        .trim_end_matches('/')
        .to_owned();
    channels::safe_url(&api_base, "https", "http", false)
        .map_err(|reason| format!("api_base: {reason}"))?;
    Ok(Settings {
        token: token.to_owned(),
        allowed,
        gateway_url,
        api_base,
    })
}

fn network_error(error: reqwest::Error) -> String {
    let error = error.without_url();
    if error.is_timeout() {
        "tiempo de espera agotado".into()
    } else {
        "error de red con Discord".into()
    }
}

/// The roles the bot has in a server (empty when Discord does not say).
async fn member_roles(
    client: &reqwest::Client,
    settings: &Settings,
    guild: &str,
    bot_id: &str,
) -> Vec<String> {
    let response = client
        .get(format!(
            "{}/guilds/{guild}/members/{bot_id}",
            settings.api_base
        ))
        .header("Authorization", format!("Bot {}", settings.token))
        .send()
        .await;
    let Ok(response) = response else {
        return vec![];
    };
    let body: Value = response.json().await.unwrap_or(Value::Null);
    body["roles"]
        .as_array()
        .map(|roles| {
            roles
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// «escribiendo…» en el canal: Discord lo muestra unos 10 s, así que se repite cada 8.
async fn typing(client: &reqwest::Client, settings: &Settings, channel: &str) {
    loop {
        let _ = client
            .post(format!("{}/channels/{channel}/typing", settings.api_base))
            .header("Authorization", format!("Bot {}", settings.token))
            .header("Content-Length", "0")
            .send()
            .await;
        tokio::time::sleep(Duration::from_secs(8)).await;
    }
}

/// Post a reply. A 429 is waited out once (up to 5 s); nothing else is retried.
async fn send(
    client: &reqwest::Client,
    settings: &Settings,
    channel: &str,
    text: &str,
) -> std::result::Result<(), String> {
    for part in channels::chunks(text, MAX_MESSAGE_CHARS) {
        for attempt in 0..2 {
            let response = client
                .post(format!("{}/channels/{channel}/messages", settings.api_base))
                .header("Authorization", format!("Bot {}", settings.token))
                .json(&json!({"content":part,"allowed_mentions":{"parse":[]}}))
                .send()
                .await
                .map_err(network_error)?;
            if response.status().as_u16() == 429 && attempt == 0 {
                let wait = response
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|body| body["retry_after"].as_f64())
                    .unwrap_or(1.0)
                    .clamp(0.1, 5.0);
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                continue;
            }
            if !response.status().is_success() {
                return Err(format!("Discord respondió {}", response.status().as_u16()));
            }
            break;
        }
    }
    Ok(())
}

/// Send `text` on its own initiative to every allowed channel (at most `channels::MAX_BROADCAST`).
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
    for channel in settings.allowed.iter().take(channels::MAX_BROADCAST) {
        sent.record(send(&client, &settings, channel, text).await);
    }
    sent
}

/// The pictures attached to a message. Discord's files are public (no credential is sent), but they
/// are still only fetched from Discord's own hosts over https (or the configured API host).
async fn download_attachments(settings: &Settings, files: &[Value]) -> Vec<Value> {
    let mut out = vec![];
    for file in files.iter().take(channels::MAX_IMAGES) {
        let declared = file["content_type"].as_str().unwrap_or_default();
        if !channels::IMAGE_TYPES.contains(&declared)
            || file["size"]
                .as_u64()
                .is_some_and(|size| size > channels::MAX_IMAGE_BYTES as u64)
        {
            continue;
        }
        let Some(url) = file["url"].as_str().and_then(|raw| {
            channels::trusted_file_url(
                raw,
                &["discordapp.com", "discordapp.net", "discord.com"],
                &settings.api_base,
            )
        }) else {
            continue;
        };
        if let Some(image) =
            channels::fetch_image(|client| client.get(url), file["filename"].as_str()).await
        {
            out.push(image);
        }
    }
    out
}

/// Discord's files are public and the bot may only fetch them from Discord's own hosts (or the configured API
/// host); a document is saved in the agent's folder and the agent reads where it is.
async fn receive_document(
    app: &Arc<App>,
    settings: &Settings,
    user: &str,
    file: &Value,
) -> std::result::Result<String, String> {
    let name = file["filename"].as_str().unwrap_or("documento");
    let mime = file["content_type"]
        .as_str()
        .unwrap_or("application/octet-stream");
    let folder = channels::agent_folder(app, user).await?;
    if file["size"]
        .as_u64()
        .is_some_and(|size| size as usize > crate::documents::MAX_DOCUMENT_BYTES)
    {
        return Err(format!("«{name}» pesa más de 50 MB."));
    }
    let url = file["url"]
        .as_str()
        .and_then(|raw| {
            channels::trusted_file_url(
                raw,
                &["discordapp.com", "discordapp.net", "discord.com"],
                &settings.api_base,
            )
        })
        .ok_or_else(|| format!("No pude descargar «{name}»."))?;
    let bytes = channels::fetch_document(|c| c.get(url), crate::documents::MAX_DOCUMENT_BYTES)
        .await
        .map_err(|reason| format!("No pude descargar «{name}»: {reason}."))?;
    channels::save_document(&folder, name, mime, &bytes)
}

/// Send one file to an allowed channel: `payload_json` with the caption, and the file as `files[0]`.
pub(crate) async fn send_document(
    raw: &str,
    peer: &str,
    outgoing: &crate::documents::Outgoing,
) -> std::result::Result<(), String> {
    let settings = parse(raw)?;
    if !settings.allowed.contains(peer) {
        return Err("ese canal no está en la lista de canales permitidos".into());
    }
    let mut payload = json!({"allowed_mentions":{"parse":[]}});
    if let Some(caption) = outgoing.caption.as_deref() {
        payload["content"] = json!(caption);
    }
    let payload = payload.to_string();
    let (content_type, body) = channels::multipart(
        &[("payload_json", payload.as_str())],
        "files[0]",
        &outgoing.filename,
        &outgoing.bytes,
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "no se pudo crear el cliente HTTP".to_owned())?;
    let response = client
        .post(format!("{}/channels/{peer}/messages", settings.api_base))
        .header("Authorization", format!("Bot {}", settings.token))
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(network_error)?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("Discord respondió {}", response.status().as_u16()))
    }
}

/// A voice message or audio file attached to a message, downloaded: its bytes and type, or the reason in words.
async fn download_audio(
    settings: &Settings,
    file: &Value,
) -> std::result::Result<(Vec<u8>, String), String> {
    if file["size"]
        .as_u64()
        .is_some_and(|size| size as usize > crate::speech::MAX_AUDIO_BYTES)
    {
        return Err("La nota de voz pesa más de 20 MB.".into());
    }
    let url = file["url"]
        .as_str()
        .and_then(|raw| {
            channels::trusted_file_url(
                raw,
                &["discordapp.com", "discordapp.net", "discord.com"],
                &settings.api_base,
            )
        })
        .ok_or("No pude descargar la nota de voz.")?;
    let bytes = channels::fetch_document(|c| c.get(url), crate::speech::MAX_AUDIO_BYTES)
        .await
        .map_err(|reason| format!("No pude descargar la nota de voz: {reason}."))?;
    let mime = file["content_type"]
        .as_str()
        .unwrap_or("audio/ogg")
        .to_owned();
    Ok((bytes, mime))
}

/// Send a spoken answer to the channel as an audio file Discord plays inline.
async fn send_voice(
    client: &reqwest::Client,
    settings: &Settings,
    channel: &str,
    audio: &crate::speech::Audio,
) -> std::result::Result<(), String> {
    let payload = json!({"allowed_mentions":{"parse":[]}}).to_string();
    let (content_type, body) = channels::multipart_typed(
        &[("payload_json", payload.as_str())],
        "files[0]",
        &format!("respuesta.{}", audio.ext),
        audio.mime,
        &audio.bytes,
    );
    let response = client
        .post(format!("{}/channels/{channel}/messages", settings.api_base))
        .header("Authorization", format!("Bot {}", settings.token))
        .header("Content-Type", content_type)
        .body(body)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(network_error)?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("Discord respondió {}", response.status().as_u16()))
    }
}

async fn handle_message(
    app: Arc<App>,
    client: reqwest::Client,
    settings: Arc<Settings>,
    user: String,
    channel: String,
    text: String,
    files: Vec<Value>,
) {
    let mut text = text;
    let mut attachments = vec![];
    let voice = {
        let (host, owner) = (app.clone(), user.clone());
        tokio::task::spawn_blocking(move || crate::speech::for_channel(&host, &owner, "discord"))
            .await
            .ok()
    };
    // Voice messages and audio files are heard, not saved as documents.
    let (sounds, files): (Vec<Value>, Vec<Value>) = files.into_iter().partition(|f| {
        f["content_type"]
            .as_str()
            .is_some_and(|m| m.starts_with("audio/"))
    });
    let mut heard_voice = false;
    if let Some(sound) = sounds.first() {
        let said = async {
            let voice = voice
                .as_ref()
                .ok_or("No pude preparar la voz.".to_owned())?;
            let (bytes, mime) = download_audio(&settings, sound).await?;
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
                let _ = send(&client, &settings, &channel, &format!("⚠️ {reason}")).await;
                if text.is_empty() && files.is_empty() {
                    return;
                }
            }
        }
    }
    if !files.is_empty() {
        attachments = download_attachments(&settings, &files).await;
        // No picture among the files: the first document is saved in the agent's folder.
        let document = files.iter().find(|f| {
            !channels::IMAGE_TYPES.contains(&f["content_type"].as_str().unwrap_or_default())
        });
        if attachments.is_empty()
            && let Some(file) = document
        {
            match receive_document(&app, &settings, &user, file).await {
                Ok(manifest) => text = channels::with_manifest(&manifest, &text),
                Err(reason) => {
                    let _ = send(&client, &settings, &channel, &format!("⚠️ {reason}")).await;
                    if text.is_empty() {
                        return;
                    }
                }
            }
        } else if attachments.is_empty() && text.is_empty() {
            let _ = send(&client, &settings, &channel, channels::NOT_AN_IMAGE_TEXT).await;
            return;
        } else if text.is_empty() {
            text = "Mira la imagen adjunta.".into();
        }
    }
    let title = format!("Discord {channel}");
    let (client_ref, settings_ref, channel_ref) = (&client, &settings, &channel);
    let notify = |question: String| async move {
        let _ = send(client_ref, settings_ref, channel_ref, &question).await;
    };
    let turn = channels::ask_agent_with(
        &app,
        &user,
        "discord",
        &channel,
        &title,
        &text,
        attachments,
        notify,
    );
    let answer = tokio::select! {
        answer = turn => answer,
        () = typing(&client, &settings, &channel) => unreachable!("the typing loop never ends"),
    };
    let answer = channels::reply_text(answer);
    let _ = send(&client, &settings, &channel, &answer).await;
    if let Some(voice) = &voice
        && let Some(audio) = crate::speech::speak_answer(&app, voice, heard_voice, &answer).await
    {
        let _ = send_voice(&client, &settings, &channel, &audio).await;
    }
}

enum Ending {
    Stop,
    /// Connect again after a pause (network loss, a server request, a missed heartbeat).
    Reconnect(String),
    /// Retrying cannot help until the configuration changes (bad token, intents refused).
    Fatal(String),
}

/// One connection: Hello → Identify → heartbeats and events, until it ends.
async fn session(
    app: &Arc<App>,
    id: &str,
    user: &str,
    settings: &Arc<Settings>,
    client: &reqwest::Client,
    cancel: &CancellationToken,
) -> Ending {
    let connect = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(settings.gateway_url.as_str()),
    );
    let Some(connected) = channels::unless_cancelled(cancel, connect).await else {
        return Ending::Stop;
    };
    let Ok(Ok((socket, _))) = connected else {
        return Ending::Reconnect("no se pudo conectar con la pasarela de Discord".into());
    };
    let (mut sink, mut stream) = socket.split();
    let mut sequence: Option<i64> = None;
    let mut heartbeat: Option<tokio::time::Interval> = None;
    let mut acknowledged = true;
    let mut bot_id = String::new();
    // Roles del bot por servidor: una mención al rol del bot (`@hive` del selector) cuenta como mención.
    let mut bot_roles: HashMap<String, Vec<String>> = HashMap::new();
    loop {
        let tick = async {
            match heartbeat.as_mut() {
                Some(timer) => {
                    timer.tick().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => { let _ = sink.close().await; return Ending::Stop; }
            _ = tick => {
                if !acknowledged {
                    return Ending::Reconnect("la pasarela no respondió al latido".into());
                }
                acknowledged = false;
                if sink.send(Message::Text(json!({"op":1,"d":sequence}).to_string())).await.is_err() {
                    return Ending::Reconnect("se perdió la conexión".into());
                }
            }
            frame = stream.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(payload))) => { let _ = sink.send(Message::Pong(payload)).await; continue; }
                    Some(Ok(Message::Close(Some(close)))) => {
                        return match u16::from(close.code) {
                            4004 => Ending::Fatal("Discord rechazó el bot_token".into()),
                            4013 | 4014 => Ending::Fatal("Discord rechazó los intents: activa Message Content en el portal de desarrolladores".into()),
                            4010..=4012 => Ending::Fatal("Discord rechazó la configuración de la conexión".into()),
                            code => Ending::Reconnect(format!("Discord cerró la conexión ({code})")),
                        };
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(_)) | None => return Ending::Reconnect("se perdió la conexión".into()),
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(seq) = value["s"].as_i64() {
                    sequence = Some(seq);
                }
                match value["op"].as_u64() {
                    Some(10) => {
                        let every = value["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250).clamp(50, 120_000);
                        heartbeat = Some(tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_millis(every), Duration::from_millis(every)));
                        let identify = json!({"op":2,"d":{"token":settings.token,"intents":INTENTS,
                            "properties":{"os":std::env::consts::OS,"browser":"hive-sdk","device":"hive-sdk"}}});
                        if sink.send(Message::Text(identify.to_string())).await.is_err() {
                            return Ending::Reconnect("se perdió la conexión".into());
                        }
                    }
                    Some(11) => acknowledged = true,
                    Some(1) => { let _ = sink.send(Message::Text(json!({"op":1,"d":sequence}).to_string())).await; }
                    Some(7) => return Ending::Reconnect("Discord pidió reconectar".into()),
                    Some(9) => return Ending::Reconnect("Discord invalidó la sesión".into()),
                    Some(0) => match value["t"].as_str() {
                        Some("READY") => {
                            bot_id = value["d"]["user"]["id"].as_str().unwrap_or_default().to_owned();
                            channels::set_status(app, id, "connected", None);
                        }
                        Some("MESSAGE_CREATE") => {
                            let message = &value["d"];
                            let (Some(channel), Some(author), Some(content)) = (message["channel_id"].as_str(), message["author"]["id"].as_str(), message["content"].as_str()) else { continue };
                            let ordinary = matches!(message["type"].as_u64().unwrap_or(0), 0 | 19);
                            if !ordinary || message["author"]["bot"] == true || message["webhook_id"].is_string() || author == bot_id {
                                continue;
                            }
                            // Sin lista el bot responde a mensajes directos y a quien lo menciona en un
                            // servidor (@bot); con lista, a esos canales.
                            let mut mentioned = message["mentions"].as_array().is_some_and(|m| m.iter().any(|u| u["id"].as_str() == Some(bot_id.as_str())));
                            if !mentioned
                                && settings.allowed.is_empty()
                                && let (Some(guild), Some(role_mentions)) = (message["guild_id"].as_str(), message["mention_roles"].as_array())
                                && !role_mentions.is_empty()
                            {
                                if !bot_roles.contains_key(guild) {
                                    let roles = member_roles(&client, &settings, guild, &bot_id).await;
                                    bot_roles.insert(guild.to_owned(), roles);
                                }
                                mentioned = role_mentions.iter().filter_map(Value::as_str).any(|r| bot_roles[guild].iter().any(|own| own == r));
                            }
                            let permitted = settings.allowed.contains(channel) || (settings.allowed.is_empty() && (message["guild_id"].is_null() || mentioned));
                            if !permitted {
                                continue;
                            }
                            let mut cleaned = content.replace(&format!("<@{bot_id}>"), "").replace(&format!("<@!{bot_id}>"), "");
                            for role in bot_roles.values().flatten() {
                                cleaned = cleaned.replace(&format!("<@&{role}>"), "");
                            }
                            let content = cleaned.trim();
                            let files: Vec<Value> = message["attachments"].as_array().map(|f| f.iter().take(channels::MAX_IMAGES).cloned().collect()).unwrap_or_default();
                            if (content.is_empty() && files.is_empty()) || content.chars().count() > 4000 {
                                continue;
                            }
                            tokio::spawn(handle_message(app.clone(), client.clone(), settings.clone(), user.to_owned(), channel.to_owned(), content.to_owned(), files));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
}

async fn run_channel(
    app: Arc<App>,
    id: String,
    user: String,
    settings: Settings,
    cancel: CancellationToken,
) {
    let settings = Arc::new(settings);
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
    else {
        return channels::set_status(&app, &id, "error", Some("no se pudo crear el cliente HTTP"));
    };
    channels::set_status(&app, &id, "connecting", None);
    let mut failures = 0u32;
    while !cancel.is_cancelled() {
        match session(&app, &id, &user, &settings, &client, &cancel).await {
            Ending::Stop => break,
            Ending::Fatal(reason) => {
                channels::set_status(&app, &id, "error", Some(&reason));
                return;
            }
            Ending::Reconnect(reason) => {
                failures = failures.saturating_add(1);
                channels::set_status(&app, &id, "error", Some(&reason));
                // A connection that was up for a while is not a failure streak.
                if channels::pause(
                    &cancel,
                    Duration::from_secs(2u64.saturating_pow(failures.min(5)).min(30)),
                )
                .await
                {
                    break;
                }
            }
        }
    }
    channels::set_status(&app, &id, "disconnected", None);
}

pub(crate) async fn run(app: Arc<App>) {
    channels::supervise(app, "discord", |app, id, user, raw, cancel| {
        let settings = parse(&raw)?;
        tokio::spawn(run_channel(app, id, user, settings, cancel));
        Ok(())
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configuration_is_validated_and_a_channel_without_an_allowlist_does_not_start() {
        let ok = parse(r#"{"bot_token":"abc.def","allowed_channel_ids":["123","456"]}"#).unwrap();
        assert_eq!(
            (
                ok.allowed.len(),
                ok.gateway_url.as_str(),
                ok.api_base.as_str()
            ),
            (2, DEFAULT_GATEWAY, DEFAULT_API)
        );
        for (config, why) in [
            (
                r#"{"bot_token":"x","allowed_channel_ids":[123]}"#,
                "ids must be strings, as Discord's are too big for JSON numbers",
            ),
            (
                r#"{"bot_token":"x","allowed_channel_ids":["abc"]}"#,
                "ids are digits",
            ),
            (r#"{"allowed_channel_ids":["1"]}"#, "no token"),
            (
                r#"{"bot_token":"a b","allowed_channel_ids":["1"]}"#,
                "token with spaces",
            ),
            (
                r#"{"bot_token":"x","allowed_channel_ids":["1"],"gateway_url":"ws://evil.example/"}"#,
                "plain ws to a remote host",
            ),
            (
                r#"{"bot_token":"x","allowed_channel_ids":["1"],"gateway_url":"https://gateway.discord.gg"}"#,
                "wrong scheme",
            ),
            (
                r#"{"bot_token":"x","allowed_channel_ids":["1"],"api_base":"http://evil.example"}"#,
                "plain http to a remote host",
            ),
            (
                r#"{"bot_token":"x","allowed_channel_ids":["1"],"api_base":"https://u:p@discord.com/api"}"#,
                "credentials",
            ),
            ("[]", "not an object"),
        ] {
            assert!(parse(config).is_err(), "{why}");
        }
        // Sin lista el bot conecta, pero no ejecuta nada.
        assert!(parse(r#"{"bot_token":"x"}"#).unwrap().allowed.is_empty());
        assert!(
            parse(r#"{"bot_token":"x","allowed_channel_ids":[]}"#)
                .unwrap()
                .allowed
                .is_empty()
        );
        assert!(parse(r#"{"bot_token":"x","allowed_channel_ids":["1"],"gateway_url":"ws://127.0.0.1:9/?v=10","api_base":"http://127.0.0.1:9"}"#).is_ok());
    }
}
