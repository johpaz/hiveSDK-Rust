//! Bounded local HTTP/1.1 adapter. One request per connection; no browser origins.
use crate::{
    Result,
    activity::{self, Progress},
    config::{self, App},
};
use futures_util::{SinkExt, StreamExt};
use hive_agent_core::relay::Help;
use hive_agent_core::{
    Action, ModelRequest,
    durable_handle::DurableEngineHandle,
    provider::{CancellationToken, ModelEvent, ModelStream, NativeProvider},
};
use hivedb_core::{ColOp, PutOptions};
use http::{Request, StatusCode};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        protocol::{Role, WebSocketConfig},
    },
};

pub const CAPABILITIES: &[&str] = &[
    "chat",
    "streaming",
    "cancel",
    "sessions",
    "narration",
    "office",
    "delegation",
    "dashboard",
    "conversations",
    "hivelive",
    "settings",
    "agents",
    "channels",
    "providers",
    "model-catalog",
    "multimodal-settings",
    "kitten",
    "panel",
    "meetings",
    "http-client",
    "notes",
    "cron",
];
const MAX_BODY: usize = 1024 * 1024;
/// A chat message carries its attachment in base64 (four bytes for every three): the largest one the app may attach
/// has to fit, or the connection is cut with no reason given.
const MAX_CHAT_MESSAGE: usize = crate::documents::MAX_INLINE_BYTES / 3 * 4 + MAX_BODY;
/// Photos (up to 10 MB, sent as base64) and voice samples travel in the body of the studio's routes: only they get more room.
const MAX_MEDIA_BODY: usize = 20 * 1024 * 1024;

pub async fn connection<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    app: Arc<App>,
    mut socket: S,
) -> Result<()> {
    let request =
        match tokio::time::timeout(Duration::from_secs(10), read_request(&mut socket)).await {
            Ok(Ok(request)) => request,
            _ => {
                return respond(
                    &mut socket,
                    400,
                    json!({"error":"Petición HTTP inválida o demasiado grande"}),
                )
                .await;
            }
        };
    // Native Rune sends no Origin. Refuse browser-origin requests, including WebSocket upgrades.
    if request.headers().contains_key("origin") {
        return respond(
            &mut socket,
            403,
            json!({"error":"Solo cliente nativo local"}),
        )
        .await;
    }
    // While nobody has set a password everyone who reaches the gateway is the owner, so only this computer
    // may: a web page whose name was pointed here (DNS rebinding) sends no Origin on a GET, but its Host
    // gives it away. With a password the token protects, and a proxy may use its own name.
    if !local_host(&request) && !public_route(&request) {
        let check = app.clone();
        if !tokio::task::spawn_blocking(move || check.has_credentials()).await?? {
            return respond(
                &mut socket,
                403,
                json!({"error":"Solo acceso local mientras no haya una contraseña configurada"}),
            )
            .await;
        }
    }
    if matches!(
        request.uri().path(),
        "/ws" | "/realtime" | "/meeting-stream"
    ) {
        let realtime = request.uri().path() == "/realtime";
        let meeting = request.uri().path() == "/meeting-stream";
        let query = query(request.uri().query().unwrap_or_default())?;
        let token = query.get("token").map(String::as_str);
        let requested_user = query.get("session").cloned().unwrap_or_default();
        let check = app.clone();
        let token = token.map(str::to_owned);
        let user = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
            let Some(principal) = check.authenticate(token.as_deref())? else {
                return Ok(None);
            };
            // A per-user token is that user and no one else, whatever `session` asks for.
            if !principal.admin {
                let own = requested_user.is_empty() || requested_user == principal.user;
                return Ok((own && !meeting && !realtime).then_some(principal.user));
            }
            let users = config::docs(&check.db, "users")?;
            Ok(users
                .iter()
                .find(|u| u["id"] == requested_user || (meeting && requested_user.is_empty()))
                .and_then(|u| u["id"].as_str())
                .map(str::to_owned))
        })
        .await??;
        let Some(user) = user else {
            return respond(&mut socket, 401, json!({"error":"Acceso requerido"})).await;
        };
        if meeting
            && !crate::meetings::allowed(
                &app,
                query
                    .get("meetingSessionId")
                    .map(String::as_str)
                    .unwrap_or_default(),
                &user,
            )?
        {
            return respond(&mut socket, 404, json!({"error":"Reunión desconocida"})).await;
        }
        let (parts, _) = request.into_parts();
        let response = match tokio_tungstenite::tungstenite::handshake::server::create_response(
            &Request::from_parts(parts, ()),
        ) {
            Ok(response) => response,
            Err(_) => {
                return respond(&mut socket, 400, json!({"error":"WebSocket inválido"})).await;
            }
        };
        let mut headers = "HTTP/1.1 101 Switching Protocols\r\n".to_string();
        for (name, value) in response.headers() {
            headers.push_str(&format!("{}: {}\r\n", name, value.to_str()?));
        }
        headers.push_str("\r\n");
        socket.write_all(headers.as_bytes()).await?;
        let limit = if meeting || realtime {
            MAX_BODY
        } else {
            MAX_CHAT_MESSAGE
        };
        let config = WebSocketConfig {
            max_message_size: Some(limit),
            max_frame_size: Some(limit),
            ..Default::default()
        };
        let upgraded = WebSocketStream::from_raw_socket(socket, Role::Server, Some(config)).await;
        if meeting {
            return crate::meetings::serve(
                app,
                user,
                query.get("meetingSessionId").cloned().unwrap_or_default(),
                upgraded,
            )
            .await;
        }
        if realtime {
            return crate::realtime::serve(app, user, query, upgraded).await;
        }
        return websocket(app, user, upgraded).await;
    }
    // The public routes: the WhatsApp and Slack webhooks, each protected by its own signature check.
    if request.uri().path().starts_with("/webhook/whatsapp/") {
        let (code, value) = crate::whatsapp::handle(app, request).await;
        return respond(&mut socket, code, value).await;
    }
    if request.uri().path().starts_with("/webhook/slack/") {
        let (code, value) = crate::slack::handle(app, request).await;
        return respond(&mut socket, code, value).await;
    }
    // Google: the browser comes back to the callback and the app polls its ticket, neither with a token.
    if crate::connectors::is_public(request.method().as_str(), request.uri().path()) {
        let host = request
            .headers()
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_owned();
        let forwarded = request.headers().contains_key("x-forwarded-for")
            || request.headers().contains_key("x-forwarded-host");
        let query = query(request.uri().query().unwrap_or_default())?;
        let host = if forwarded {
            "proxied.invalid".to_owned()
        } else {
            host
        };
        let (code, value) =
            crate::connectors::public(&app, &host, request.uri().path(), &query).await;
        return respond(&mut socket, code, value).await;
    }
    if crate::google::is_public(request.method().as_str(), request.uri().path()) {
        let host = request
            .headers()
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_owned();
        let forwarded = request.headers().contains_key("x-forwarded-for")
            || request.headers().contains_key("x-forwarded-host");
        let query = query(request.uri().query().unwrap_or_default())?;
        // Through a proxy the Host is not a loopback address even if it says so: never treated as the desktop's.
        let host = if forwarded {
            "proxied.invalid".to_owned()
        } else {
            host
        };
        let (code, value) = crate::google::public(
            &app,
            &host,
            request.method().as_str(),
            request.uri().path(),
            &query,
            request.body(),
        )
        .await;
        return respond(&mut socket, code, value).await;
    }
    let result = tokio::task::spawn_blocking(move || {
        crate::video::set_current(&app);
        let result = route(&app, request);
        crate::video::clear_current();
        result
    })
    .await?;
    let (code, value) = result.unwrap_or_else(|e| (500, json!({"error":e.to_string()})));
    respond(&mut socket, code, value).await
}

/// Whether the request names this computer itself and did not come through a proxy. Browsers always send
/// `Host`; without it the client is a native one.
fn local_host(request: &Request<Vec<u8>>) -> bool {
    let headers = request.headers();
    !headers.contains_key("x-forwarded-for")
        && !headers.contains_key("x-forwarded-host")
        && headers.get_all("host").iter().all(|host| {
            host.to_str()
                .is_ok_and(|host| crate::google::is_loopback_host(&host.to_ascii_lowercase()))
        })
}

/// Routes meant to be reached from outside, each with its own protection (a signature or a one-use ticket).
fn public_route(request: &Request<Vec<u8>>) -> bool {
    let (method, path) = (request.method().as_str(), request.uri().path());
    path.starts_with("/webhook/whatsapp/")
        || path.starts_with("/webhook/slack/")
        || crate::connectors::is_public(method, path)
        || crate::google::is_public(method, path)
}

async fn read_request<S: AsyncRead + Unpin>(socket: &mut S) -> Result<Request<Vec<u8>>> {
    read_request_within(socket, MAX_BODY).await
}

async fn read_request_within<S: AsyncRead + Unpin>(
    socket: &mut S,
    max_body: usize,
) -> Result<Request<Vec<u8>>> {
    // Read exactly through the header so WebSocket frames cannot be consumed by HTTP.
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        if bytes.len() >= 32768 {
            return Err("HTTP headers demasiado grandes".into());
        }
        bytes.push(socket.read_u8().await?);
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Request::new(&mut headers);
    if !parsed.parse(&bytes)?.is_complete() {
        return Err("HTTP incompleto".into());
    }
    let mut builder = Request::builder()
        .method(parsed.method.ok_or("Falta método")?)
        .uri(parsed.path.ok_or("Falta ruta")?);
    let mut content_length = None;
    for header in parsed.headers {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err("Transfer-Encoding no soportado".into());
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err("Content-Length duplicado".into());
            }
            content_length = Some(std::str::from_utf8(header.value)?.parse::<usize>()?);
        }
        builder = builder.header(header.name, header.value);
    }
    let size = content_length.unwrap_or(0);
    let limit = if parsed.path.is_some_and(|p| p.starts_with("/api/video/")) {
        MAX_MEDIA_BODY
    } else {
        max_body
    };
    if size > limit {
        return Err("Petición demasiado grande".into());
    }
    let mut body = vec![0; size];
    socket.read_exact(&mut body).await?;
    Ok(builder.body(body)?)
}

async fn respond<S: AsyncWrite + Unpin>(socket: &mut S, code: u16, value: Value) -> Result<()> {
    let reason = StatusCode::from_u16(code)?
        .canonical_reason()
        .unwrap_or("Error");
    // A file (an artifact) is sent as its bytes. It never changes, so the browser may keep it for the session.
    if let Some((mime, bytes, etag)) = crate::artifacts::decode_binary(&value) {
        let headers = format!(
            "HTTP/1.1 {code} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: private, max-age=3600\r\nETag: {etag}\r\nX-Content-Type-Options: nosniff\r\n\r\n",
            bytes.len()
        );
        let mut reply = Vec::with_capacity(headers.len() + bytes.len());
        reply.extend_from_slice(headers.as_bytes());
        reply.extend_from_slice(&bytes);
        tokio::time::timeout(Duration::from_secs(30), async {
            socket.write_all(&reply).await?;
            socket.shutdown().await
        })
        .await??;
        return Ok(());
    }
    // A string body is sent as plain text (WhatsApp's verification must echo its challenge as is); a page (the
    // Google callback's closing one) as HTML.
    if let Some(target) = value["$redirect"].as_str() {
        let head = format!(
            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
            target.replace(['\r', '\n'], "")
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            socket.write_all(head.as_bytes()).await?;
            socket.shutdown().await
        })
        .await??;
        return Ok(());
    }
    let (body, kind) = match (&value, crate::google::decode_html(&value)) {
        (_, Some(page)) => (page.to_owned(), "text/html; charset=utf-8"),
        (Value::String(text), _) => (text.clone(), "text/plain; charset=utf-8"),
        (other, _) => (other.to_string(), "application/json"),
    };
    let headers = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    // One write for head and body: two small writes invite a stall on the second one.
    let mut reply = Vec::with_capacity(headers.len() + body.len());
    reply.extend_from_slice(headers.as_bytes());
    reply.extend_from_slice(body.as_bytes());
    tokio::time::timeout(Duration::from_secs(10), async {
        socket.write_all(&reply).await?;
        socket.shutdown().await
    })
    .await??;
    Ok(())
}

fn route(app: &App, req: Request<Vec<u8>>) -> Result<(u16, Value)> {
    let path = req.uri().path();
    let method = req.method().as_str();
    if method == "GET" && path == "/health" {
        return Ok((
            200,
            json!({"status":"ok", "backend":"hive-gateway-rust", "protocol":2,
            "home":app.home, "dbPath":app.db_path, "desktopContract":4, "capabilities":CAPABILITIES}),
        ));
    }
    if method == "GET" && path == "/api/setup/status" {
        return Ok((
            200,
            match app.configured() {
                Ok(()) => json!({"configured":true}),
                Err(e) => json!({"configured":false,"error":e.to_string()}),
            },
        ));
    }
    if method == "GET" && path == "/api/auth/status" {
        let mut status = json!({"hasCredentials":app.has_credentials()?});
        if let (Some(object), Some(google)) = (
            status.as_object_mut(),
            crate::google::auth_fields(app).as_object(),
        ) {
            object.extend(google.clone());
        }
        return Ok((200, status));
    }
    if method == "POST" && path == "/api/auth/login" {
        let body: Value = serde_json::from_slice(req.body())?;
        let email = body["email"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let password = body["password"].as_str().unwrap_or_default();
        // Failed logins are limited per account. Asking first means a guesser is refused before
        // any password is checked, and a correct password still works once the bucket refills.
        // Only the account's own bucket is asked: the shared one is filled by token guessers and
        // must never lock a real person out.
        let account = format!("login:{email}");
        if let Err(wait) = app.limit_open(crate::ratelimit::Kind::AuthFailure, &account) {
            return Ok(too_many(wait));
        }
        for user in config::docs(&app.db, "users")? {
            if user["email"] == email
                && !email.is_empty()
                && let Some(hash) = user["password_hash"].as_str()
                && config::verify_password(password, hash)?
            {
                let id = config::string(&user, "id")?;
                // The owner is the administrator and keeps the shared token (the desktop uses it);
                // anyone else gets a token of their own, which reaches only what is theirs.
                if id == app.owner_id()? {
                    return Ok((200, json!({"authToken":app.token,"userId":id})));
                }
                return Ok((
                    200,
                    json!({"authToken":mint_session_token(app, id)?,"userId":id}),
                ));
            }
        }
        // A failure is what is counted; success never is.
        for key in [account.as_str(), "all"] {
            let _ = app.limit(crate::ratelimit::Kind::AuthFailure, key);
        }
        return Ok((401, json!({"error":"Correo o contraseña incorrectos"})));
    }
    let token = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    let Some(principal) = app.authenticate(token)? else {
        // Failing to authenticate is what a guesser does; slow it down (never a valid token).
        if let Err(wait) = app.limit(crate::ratelimit::Kind::AuthFailure, "all") {
            return Ok(too_many(wait));
        }
        return Ok((401, json!({"error":"Acceso requerido"})));
    };
    if let Err(wait) = app.limit(crate::ratelimit::Kind::Api, &principal.user) {
        return Ok(too_many(wait));
    }
    let user = principal.user.as_str();
    if !principal.admin {
        return user_route(app, user, method, path, &req);
    }
    if let Some(response) = user_token_route(app, method, path)? {
        return Ok(response);
    }
    if let Some(response) = rate_limit_route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = tool_policy_route(
        app,
        method,
        path,
        req.uri().query().unwrap_or_default(),
        req.body(),
    )? {
        return Ok(response);
    }
    if let Some(response) = crate::computer::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::browser::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::oracle::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::analyzer::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::artifacts::route(app, user, true, method, path)? {
        return Ok(response);
    }
    if let Some(response) = crate::images::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::speech::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::video::route(app, user, method, path, req.body())? {
        return Ok(response);
    }
    let host = req
        .headers()
        .get("host")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1");
    if let Some(response) = crate::connectors::route(app, host, method, path, req.body(), user)? {
        return Ok(response);
    }
    if let Some(response) = crate::google::route(app, host, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::ocr::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::documents::route(
        app,
        &principal.user,
        method,
        path,
        req.uri().query().unwrap_or_default(),
    )? {
        return Ok(response);
    }
    if let Some(response) = approval_route(app, &principal, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = audit_route(
        app,
        &principal,
        method,
        path,
        req.uri().query().unwrap_or_default(),
    )? {
        return Ok(response);
    }
    if let Some(response) = crate::integrations::route(
        app,
        method,
        path,
        req.uri().query().unwrap_or_default(),
        req.body(),
        user,
    )? {
        return Ok(response);
    }
    if let Some(response) = crate::meetings::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::video::hiveagents::route(app, method, path, req.body()) {
        return Ok(response);
    }
    if let Some(response) = crate::kitten::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = crate::management::route(
        app,
        method,
        path,
        req.uri().query().unwrap_or_default(),
        req.body(),
        user,
    )? {
        return Ok(response);
    }
    if let Some(response) = crate::realtime::route(app, method, path, req.body())? {
        return Ok(response);
    }
    if method == "GET"
        && let Some(response) =
            crate::conversations::route(app, path, &query(req.uri().query().unwrap_or(""))?, user)?
    {
        return Ok(response);
    }
    if method == "GET"
        && let Some(response) =
            crate::runs::route(app, path, req.uri().query().unwrap_or(""), user, now())?
    {
        return Ok(response);
    }
    if method == "GET"
        && let Some(response) =
            crate::dashboard::route(app, path, req.uri().query().unwrap_or(""), now())?
    {
        return Ok(response);
    }
    if method == "GET" && matches!(path, "/api/agents" | "/api/office") {
        return Ok((
            200,
            if path == "/api/agents" {
                json!({"agents":activity::agents(&app.db,user)?})
            } else {
                let _guard = app
                    .activity_lock
                    .write()
                    .map_err(|_| "Actividad bloqueada")?;
                activity::snapshot(&app.db, user)?
            },
        ));
    }
    if method == "GET" && path == "/api/users" {
        let users: Vec<Value> = config::docs(&app.db, "users")?
            .into_iter()
            .map(|u| json!({"id":u["id"],"name":u["name"]}))
            .collect();
        return Ok((200, json!(users)));
    }
    if method == "POST" && path == "/api/conversations" {
        return create_conversation(app, user, req.body());
    }
    Ok((
        501,
        json!({"error":"Función no disponible en esta primera integración Rust","capabilities":CAPABILITIES}),
    ))
}

fn create_conversation(app: &App, user: &str, raw: &[u8]) -> Result<(u16, Value)> {
    let selected = app.selection_for_user(user)?;
    let peer = uuid::Uuid::new_v4().to_string();
    let id = format!("{}/webchat/{peer}", selected.user);
    let body: Value = serde_json::from_slice(raw)?;
    let title = body["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    if title.is_some_and(|title| title.chars().count() > 160) {
        return Ok((
            400,
            json!({"error":"El título admite hasta 160 caracteres"}),
        ));
    }
    let row = json!({"id":id,"user_id":selected.user,"channel":"webchat","peer_id":peer,
        "peer_kind":"direct","title":title,"archived":false,"created_at":now(),"last_message_at":now(),"message_count":0});
    app.db.col_put(
        "conversationThreads",
        &id,
        &row,
        PutOptions {
            expected_version: Some(0),
        },
    )?;
    Ok((
        201,
        json!({"conversation":crate::conversations::wire(&row)}),
    ))
}

fn too_many(wait_ms: u64) -> (u16, Value) {
    (
        429,
        json!({"error":"Demasiadas peticiones; espera un momento","retryAfterMs":wait_ms}),
    )
}

/// Administrator-only: read, set or clear the rate limits. `PUT` takes
/// `{"api_per_minute":120,"chat_per_minute":20,"channel_per_minute":6,"webhook_per_minute":120,"auth_failures_per_minute":30}`
/// (each 1..=100000 or null for unlimited) and replaces the whole set; `DELETE` removes every limit.
fn rate_limit_route(
    app: &App,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Option<(u16, Value)>> {
    if path != "/api/rate-limits" {
        return Ok(None);
    }
    let existing = app.db.col_get("rateLimits", "default")?;
    Ok(Some(match method {
        "GET" => (
            200,
            existing.map_or_else(
                || crate::ratelimit::Config::default().to_json(),
                |row| row.doc["limits"].clone(),
            ),
        ),
        "PUT" => {
            let limits: Value = serde_json::from_slice(body)?;
            if let Err(reason) = crate::ratelimit::Config::from_json(&limits) {
                return Ok(Some((400, json!({"error":reason}))));
            }
            app.db.col_put(
                "rateLimits",
                "default",
                &json!({"id":"default","limits":limits}),
                PutOptions {
                    expected_version: Some(existing.map_or(0, |row| row.version)),
                },
            )?;
            app.reload_rate_limits();
            (200, json!({"ok":true}))
        }
        "DELETE" => {
            if existing.is_some() {
                app.db.col_batch(&[hivedb_core::ColOp::Delete {
                    collection: "rateLimits".into(),
                    id: "default".into(),
                }])?;
            }
            app.reload_rate_limits();
            (200, json!({"ok":true}))
        }
        _ => (405, json!({"error":"Método no permitido"})),
    }))
}

/// Administrator-only: read, set or clear the tool policy applied to every turn.
/// Body of PUT: `{"policy": {...}, "approval_timeout_ms": 120000}`; the policy is
/// validated before it is stored, so an invalid one can never block or open anything.
fn tool_policy_route(
    app: &App,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
) -> Result<Option<(u16, Value)>> {
    if path != "/api/tool-policy" {
        return Ok(None);
    }
    // `?userId=` targets one user's own policy, which replaces the global one for them.
    let target = query_user(query)?;
    let key = match &target {
        Some(user) => {
            if !config::docs(&app.db, "users")?
                .iter()
                .any(|row| row["id"] == user.as_str())
            {
                return Ok(Some((404, json!({"error":"Usuario desconocido"}))));
            }
            format!("user:{user}")
        }
        None => "default".to_owned(),
    };
    let existing = app.db.col_get("toolPolicy", &key)?;
    Ok(Some(match method {
        "GET" => (
            200,
            json!({"policy":existing.as_ref().map(|row| row.doc["policy"].clone()),
            "approval_timeout_ms":existing.as_ref().and_then(|row| row.doc["approval_timeout_ms"].as_u64()).unwrap_or(config::DEFAULT_APPROVAL_TIMEOUT_MS)}),
        ),
        "PUT" => {
            let body: Value = serde_json::from_slice(body)?;
            if let Err(error) =
                hive_agent_core::policy::ToolPolicy::from_value(body["policy"].clone())
            {
                return Ok(Some((400, json!({"error":error.to_string()}))));
            }
            let timeout = body["approval_timeout_ms"]
                .as_u64()
                .unwrap_or(config::DEFAULT_APPROVAL_TIMEOUT_MS);
            if !(1_000..=3_600_000).contains(&timeout) {
                return Ok(Some((
                    400,
                    json!({"error":"approval_timeout_ms debe estar entre 1000 y 3600000"}),
                )));
            }
            app.db.col_put(
                "toolPolicy",
                &key,
                &json!({"id":key,"policy":body["policy"],"approval_timeout_ms":timeout}),
                PutOptions {
                    expected_version: Some(existing.map_or(0, |row| row.version)),
                },
            )?;
            (200, json!({"ok":true}))
        }
        "DELETE" => {
            if existing.is_some() {
                app.db.col_batch(&[hivedb_core::ColOp::Delete {
                    collection: "toolPolicy".into(),
                    id: key,
                }])?;
            }
            (200, json!({"ok":true}))
        }
        _ => (405, json!({"error":"Método no permitido"})),
    }))
}

fn query_user(query: &str) -> Result<Option<String>> {
    Ok(self::query(query)?
        .get("userId")
        .filter(|id| !id.is_empty())
        .cloned())
}

/// `GET /api/tool-audit?limit=&before=&userId=`: the audit log of tool decisions, newest first.
/// The administrator sees everyone's (and may filter by `userId`); a user sees only their own,
/// whatever `userId` says. Arguments are never in it, only their hash.
fn audit_route(
    app: &App,
    principal: &config::Principal,
    method: &str,
    path: &str,
    query: &str,
) -> Result<Option<(u16, Value)>> {
    if path != "/api/tool-audit" {
        return Ok(None);
    }
    if method != "GET" {
        return Ok(Some((405, json!({"error":"Método no permitido"}))));
    }
    let params = self::query(query)?;
    let limit = match params.get("limit").map(|v| v.parse::<usize>()) {
        None => 50,
        Some(Ok(value)) if (1..=500).contains(&value) => value,
        _ => {
            return Ok(Some((
                400,
                json!({"error":"limit debe estar entre 1 y 500"}),
            )));
        }
    };
    let user = if principal.admin {
        query_user(query)?
    } else {
        Some(principal.user.clone())
    };
    let entries = app.list_audit(
        user.as_deref(),
        limit,
        params.get("before").map(String::as_str),
    )?;
    let next = (entries.len() == limit)
        .then(|| {
            entries
                .last()
                .and_then(|e| e["id"].as_str().map(str::to_owned))
        })
        .flatten();
    Ok(Some((200, json!({"entries":entries,"next":next}))))
}

/// `POST /api/approvals/{id}` with `{"approved": true|false}`: the REST twin of the
/// WebSocket `approval` message.
fn approval_route(
    app: &App,
    principal: &config::Principal,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Option<(u16, Value)>> {
    let Some(id) = path.strip_prefix("/api/approvals/") else {
        return Ok(None);
    };
    if method != "POST" {
        return Ok(Some((405, json!({"error":"Método no permitido"}))));
    }
    let body: Value = serde_json::from_slice(body)?;
    Ok(Some(
        if app.resolve_approval(&decode(id)?, principal, body["approved"] == true)? {
            (200, json!({"ok":true}))
        } else {
            (404, json!({"error":"Aprobación desconocida o ya resuelta"}))
        },
    ))
}

/// Administrator-only: issue or revoke a user's own token. A token is shown once and only
/// its SHA-256 is stored (`users.api_token_hash`); issuing again replaces the old one.
/// How many session tokens a user may hold at once; the oldest is dropped past that.
const MAX_SESSION_TOKENS: usize = 5;

/// A new token for `user`, added to the ones they already hold (a login on another device must
/// not end this one). Only its hash is stored.
fn mint_session_token(app: &App, user: &str) -> Result<String> {
    let token = format!(
        "hvu_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let row = app
        .db
        .col_get("users", user)?
        .ok_or("Usuario desconocido")?;
    let mut doc = row.doc;
    let mut hashes: Vec<Value> = doc["session_token_hashes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    hashes.push(json!(App::hash_token(&token)));
    let extra = hashes.len().saturating_sub(MAX_SESSION_TOKENS);
    hashes.drain(..extra);
    doc["session_token_hashes"] = json!(hashes);
    app.db.col_put(
        "users",
        user,
        &doc,
        PutOptions {
            expected_version: Some(row.version),
        },
    )?;
    Ok(token)
}

fn user_token_route(app: &App, method: &str, path: &str) -> Result<Option<(u16, Value)>> {
    let Some(id) = path
        .strip_prefix("/api/users/")
        .and_then(|rest| rest.strip_suffix("/token"))
    else {
        return Ok(None);
    };
    if !matches!(method, "POST" | "DELETE") {
        return Ok(Some((405, json!({"error":"Método no permitido"}))));
    }
    let id = decode(id)?;
    let Some(row) = app.db.col_get("users", &id)? else {
        return Ok(Some((404, json!({"error":"Usuario desconocido"}))));
    };
    let mut doc = row.doc;
    let issued = (method == "POST").then(|| {
        format!(
            "hvu_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    });
    doc["api_token_hash"] = match &issued {
        Some(token) => json!(App::hash_token(token)),
        None => json!(null),
    };
    // Replacing or revoking the token also ends every session a password login started.
    doc["session_token_hashes"] = json!([]);
    app.db.col_put(
        "users",
        &id,
        &doc,
        PutOptions {
            expected_version: Some(row.version),
        },
    )?;
    Ok(Some(match issued {
        Some(token) => (200, json!({"userId":id,"token":token})),
        None => (200, json!({"userId":id,"revoked":true})),
    }))
}

/// What a per-user token may reach: that user's own conversations, scheduled tasks, notes,
/// canvas surfaces, agents and activity. Anything else (providers, channels, tools, skills,
/// MCP, ethics, settings, other users, HTTP egress, voice, dashboards, meetings) needs the
/// administrator token and is refused, not silently scoped.
fn user_route(
    app: &App,
    user: &str,
    method: &str,
    path: &str,
    req: &Request<Vec<u8>>,
) -> Result<(u16, Value)> {
    let own = path == "/api/conversations"
        || path == "/api/chat/history"
        || path == "/api/notes"
        || path.starts_with("/api/cron")
        || path.starts_with("/api/approvals/")
        || path == "/api/tool-audit"
        || path.starts_with("/api/a2ui/surfaces")
        || (method == "GET" && path.starts_with("/api/artifacts/"))
        || (method == "GET" && matches!(path, "/api/agents" | "/api/office" | "/api/users"));
    if !own {
        return Ok((403, json!({"error":"Requiere el token de administrador"})));
    }
    let query_text = req.uri().query().unwrap_or_default();
    if let Some(response) =
        crate::integrations::route(app, method, path, query_text, req.body(), user)?
    {
        return Ok(response);
    }
    if method == "GET"
        && let Some(response) = crate::conversations::route(app, path, &query(query_text)?, user)?
    {
        return Ok(response);
    }
    if let Some(response) = crate::artifacts::route(app, user, false, method, path)? {
        return Ok(response);
    }
    let principal = config::Principal {
        user: user.to_owned(),
        admin: false,
    };
    if let Some(response) = approval_route(app, &principal, method, path, req.body())? {
        return Ok(response);
    }
    if let Some(response) = audit_route(app, &principal, method, path, query_text)? {
        return Ok(response);
    }
    // The same handlers the administrator uses, acting as this user: the user's own
    // profile and agents come from `management`, which filters by the acting user.
    if method == "GET"
        && matches!(path, "/api/users" | "/api/agents")
        && let Some(response) =
            crate::management::route(app, method, path, query_text, req.body(), user)?
    {
        return Ok(response);
    }
    match (method, path) {
        ("GET", "/api/office") => {
            let _guard = app
                .activity_lock
                .write()
                .map_err(|_| "Actividad bloqueada")?;
            Ok((200, activity::snapshot(&app.db, user)?))
        }
        ("POST", "/api/conversations") => create_conversation(app, user, req.body()),
        _ => Ok((404, json!({"error":"Ruta desconocida"}))),
    }
}

pub(crate) fn query(raw: &str) -> Result<std::collections::HashMap<String, String>> {
    raw.split('&')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            Ok((decode(key)?, decode(value)?))
        })
        .collect()
}
pub(crate) fn decode(s: &str) -> Result<String> {
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < s.len() {
        match s.as_bytes()[i] {
            b'%' if i + 2 < s.len() => {
                bytes.push(hex::decode(&s.as_bytes()[i + 1..i + 3])?[0]);
                i += 3;
            }
            b'%' => return Err("Escape de URL inválido".into()),
            b'+' => {
                bytes.push(b' ');
                i += 1;
            }
            b => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    Ok(String::from_utf8(bytes)?)
}
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn websocket<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    app: Arc<App>,
    user: String,
    socket: WebSocketStream<S>,
) -> Result<()> {
    let _connection = app.dashboard.connect();
    let (mut sink, mut input) = socket.split();
    let (output, mut receiver) = mpsc::channel::<Value>(32);
    let mut office = app.office_events.subscribe();
    let mut subscribed = false;
    let cancel = app.shutdown.child_token();
    let _cancel_on_drop = CancelOnDrop(cancel.clone());
    let writer_cancel = cancel.clone();
    let mut writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = writer_cancel.cancelled() => break,
                value = receiver.recv() => {
                    let Some(value) = value else { break };
                    if !matches!(tokio::time::timeout(Duration::from_secs(10), sink.send(Message::Text(value.to_string()))).await, Ok(Ok(()))) { break; }
                }
            }
        }
    });
    let coordinator = config::docs(&app.db, "agents")?
        .into_iter()
        .find(|agent| agent["user_id"] == user && agent["role"] == "coordinator");
    output
        .send(json!({"type":"welcome","agent":coordinator.map(|agent|json!({"id":agent["id"],"name":agent["name"]})).unwrap_or_else(||json!({"name":"Hive · Rust"}))}))
        .await?;
    loop {
        tokio::select! {
            _ = &mut writer => break,
            _ = cancel.cancelled() => break,
            event = office.recv(), if subscribed => {
                match event {
                    Ok(event) if event["userId"]==user => { output.send(event).await?; },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        output.send(activity::current(app.clone(),user.clone()).await?).await?;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {},
                }
            }
            frame = input.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_))) => { let _ = output.send(json!({"type":"pong"})).await; continue; },
                    Some(Ok(Message::Pong(_))) => continue,
                    _ => break,
                };
                let mut value: Value = match serde_json::from_str(&text) { Ok(v) => v, Err(_) => continue };
                if value["type"]=="a2ui:action" {
                    // An answer to an approval is the gateway's to resolve; it never becomes a prompt.
                    match crate::panel::approval_action(&value["data"]) {
                        crate::panel::ApprovalAction::Answer(id, approved) => {
                            let principal = config::Principal { user: user.clone(), admin: false };
                            if !app.resolve_approval(&id, &principal, approved)? {
                                send_error(&output, "Aprobación desconocida o ya resuelta").await;
                            }
                            continue;
                        }
                        crate::panel::ApprovalAction::Invalid => {
                            send_error(&output, "Respuesta de aprobación no válida").await;
                            continue;
                        }
                        crate::panel::ApprovalAction::NotApproval => {}
                    }
                    match crate::panel::action(&app,&user,&value["data"]) {Ok((thread,prompt))=>value=json!({"type":"message","threadId":thread,"content":prompt}),Err(e)=>{send_error(&output,&e.to_string()).await;continue;}}
                }
                match value["type"].as_str() {
                    Some("message") => {
                        if app.limit(crate::ratelimit::Kind::Chat, &user).is_err() {
                            send_error(&output, "Estás enviando mensajes muy rápido; espera un momento").await;
                            continue;
                        }
                        let thread = value["threadId"].as_str().unwrap_or_default().to_owned();
                        let mut prompt = value["content"].as_str().unwrap_or_default().to_owned();
                        // A document attached in the app: saved in the agent's folder, and the agent is told where.
                        // A picture also goes with the turn, and does not need the folder.
                        let picture = crate::documents::inline_picture(&value["document"]);
                        if value["document"].is_object() {
                            match crate::documents::receive_inline(&app, &user, &value["document"]).await {
                                Ok(manifest) => prompt = crate::channels::with_manifest(&manifest, &prompt),
                                Err(_) if picture.is_some() => if prompt.trim().is_empty() { prompt = "Revisa la imagen adjunta.".into(); },
                                Err(reason) => { send_thread_error(&output, &reason, Some(&thread)).await; continue; }
                            }
                        }
                        if prompt.trim().is_empty() { send_thread_error(&output,"Mensaje vacío",Some(&thread)).await; continue; }
                        let turn_cancel = cancel.child_token();
                        let occupied = {
                            let mut active = app.active.lock().map_err(|_| "Turnos bloqueados")?;
                            if active.contains_key(&thread) { true } else { active.insert(thread.clone(),turn_cancel.clone()); false }
                        };
                        if occupied { send_thread_error(&output,"Ya hay un turno activo en esta conversación",Some(&thread)).await; continue; }
                        let app = app.clone(); let output = output.clone(); let user = user.clone();
                        tokio::spawn(async move {
                            let _guard = ActiveTurn { app: app.clone(), thread:thread.clone() };
                            if let Some(picture) = picture && let Ok(mut waiting) = app.turn_attachments.lock() { waiting.insert(thread.clone(), vec![picture]); }
                            let result = turn(app.clone(), &user, &thread, prompt, output.clone(), turn_cancel).await;
                            // A turn that did not start leaves no picture for the next one.
                            if let Ok(mut waiting) = app.turn_attachments.lock() { waiting.remove(&thread); }
                            if let Err(e) = result { send_thread_error(&output,&e.to_string(),Some(&thread)).await; }
                        });
                    }
                    Some("stop") => {
                        let thread = value["threadId"].as_str().unwrap_or_default();
                        if crate::conversations::owned(&app,thread,&user)?
                            && let Some(token) = app.active.lock().map_err(|_| "Turnos bloqueados")?.get(thread) { token.cancel(); }
                    }
                    Some("approval") => {
                        let principal = config::Principal { user: user.clone(), admin: false };
                        let id = value["approvalId"].as_str().unwrap_or_default();
                        if !app.resolve_approval(id, &principal, value["approved"] == true)? {
                            send_error(&output, "Aprobación desconocida o ya resuelta").await;
                        }
                    }
                    Some("canvas_subscribe") => {
                        while office.try_recv().is_ok() {}
                        subscribed = true;
                        for row in crate::integrations::surfaces(&app,&user)? {for frame in crate::panel::frames(&row){output.send(frame).await?;}}
                        output.send(activity::current(app.clone(),user.clone()).await?).await?;
                    }
                    Some("notification_sync" | "notification_ack" | "pong") => {},
                    _ => send_error(&output,"Mensaje no soportado por el gateway Rust").await,
                }
            }
        }
    }
    cancel.cancel();
    writer.abort();
    Ok(())
}
struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
struct ActiveTurn {
    app: Arc<App>,
    thread: String,
}

/// Voice acknowledges immediately; the SDK job keeps draining even after hangup.
pub(crate) fn start_live_work(
    app: Arc<App>,
    user: String,
    thread: String,
    prompt: String,
    delivery: mpsc::Sender<Value>,
    forward_approvals: bool,
) -> Result<String> {
    if !crate::conversations::runnable(&app, &thread, &user)? {
        return Err("Conversación desconocida".into());
    }
    let cancel = app.shutdown.child_token();
    {
        let mut active = app.active.lock().map_err(|_| "Turnos bloqueados")?;
        if active.contains_key(&thread) {
            return Err("Ya hay un turno activo en esta conversación; consulta su estado".into());
        }
        active.insert(thread.clone(), cancel.clone());
    }
    let job = uuid::Uuid::new_v4().to_string();
    let task = job.clone();
    tokio::spawn(async move {
        let _guard = ActiveTurn {
            app: app.clone(),
            thread: thread.clone(),
        };
        let (output, mut receiver) = mpsc::channel(64);
        let execution = turn(app, &user, &thread, prompt, output, cancel);
        tokio::pin!(execution);
        let mut answer = String::new();
        let mut open = true;
        let result = loop {
            tokio::select! {
                frame=receiver.recv(),if open=>match frame {
                    Some(frame)=>if frame["type"]=="message" && frame["isChunk"]!=true {
                        answer=frame["content"].as_str().unwrap_or_default().to_owned();
                    } else if forward_approvals && frame["type"]=="approval_request" {
                        // A channel has no WebSocket: whoever asked for the turn relays the question
                        // to the person (see `channels::ask_agent`).
                        let _ = tokio::time::timeout(Duration::from_secs(2), delivery.send(frame)).await;
                    },
                    None=>open=false,
                },
                result=&mut execution=>break result,
            }
        };
        while let Ok(frame) = receiver.try_recv() {
            if frame["type"] == "message" && frame["isChunk"] != true {
                answer = frame["content"].as_str().unwrap_or_default().to_owned();
            }
        }
        let event = match result {
            Ok(()) => json!({"type":"live_result","jobId":task,"ok":true,"content":answer}),
            Err(error) => {
                json!({"type":"live_result","jobId":task,"ok":false,"error":error.to_string()})
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), delivery.send(event)).await;
    });
    Ok(job)
}
impl Drop for ActiveTurn {
    fn drop(&mut self) {
        if let Ok(mut active) = self.app.active.lock() {
            active.remove(&self.thread);
        }
    }
}

async fn dispatch(handle: &Arc<DurableEngineHandle>, command: Value) -> Result<Value> {
    let handle = handle.clone();
    let result =
        tokio::task::spawn_blocking(move || handle.dispatch(&command.to_string())).await??;
    Ok(serde_json::from_str(&result)?)
}

async fn turn(
    app: Arc<App>,
    user: &str,
    thread: &str,
    prompt: String,
    output: mpsc::Sender<Value>,
    cancel: CancellationToken,
) -> Result<()> {
    let host = app.clone();
    let thread_id = thread.to_owned();
    let user_id = user.to_owned();
    let (selected, handle) = tokio::task::spawn_blocking(move || -> Result<_> {
        let selected = host.selection_for_user(&user_id)?;
        if selected.user != user_id {
            return Err("Usuario no accesible".into());
        }
        let handle = host.session(&thread_id, &selected)?;
        Ok((selected, handle))
    })
    .await??;
    drive_turn(
        app,
        handle,
        selected.provider,
        thread,
        prompt,
        output,
        cancel,
    )
    .await
}

trait TurnStream {
    fn next(&self) -> impl std::future::Future<Output = Result<Option<ModelEvent>>> + Send;
    fn cancel(&self);
}
impl TurnStream for ModelStream {
    async fn next(&self) -> Result<Option<ModelEvent>> {
        Ok(ModelStream::next(self).await?)
    }
    fn cancel(&self) {
        ModelStream::cancel(self);
    }
}
trait TurnProvider: Send + Sync + 'static {
    type Stream: TurnStream + Send;
    type Child: TurnProvider;
    fn start(&self, request: ModelRequest) -> Self::Stream;
    fn child(&self, provider: NativeProvider) -> Self::Child;
}
impl TurnProvider for NativeProvider {
    type Stream = ModelStream;
    type Child = NativeProvider;
    fn start(&self, request: ModelRequest) -> ModelStream {
        NativeProvider::start(self, request, true)
    }
    fn child(&self, provider: NativeProvider) -> NativeProvider {
        provider
    }
}

#[derive(Clone)]
struct RunContext {
    provider_id: String,
    model_id: String,
    user: String,
    actor: Value,
    thread: String,
    root: Option<String>,
    parent: Option<String>,
    depth: u32,
    objective_id: String,
    /// Pictures that came with the message (from a channel), as attachment objects.
    attachments: Vec<Value>,
    /// What the agent can use, for `search_knowledge`.
    groups: Arc<Vec<crate::capabilities::Group>>,
}

/// What the person reads when the model's provider fails. A provider that is down or asks to slow down is said in
/// plain words; the output limit is named only when the request itself was refused, where it may be the reason.
fn provider_failure(app: &App, provider_id: &str, error: &str, max_output_tokens: u64) -> String {
    let status = error
        .split_once("HTTP ")
        .and_then(|(_, rest)| rest.get(..3)?.parse::<u16>().ok());
    if matches!(status, Some(400 | 413 | 422)) {
        return format!("{error} (max_output_tokens={max_output_tokens})");
    }
    // Only the bare status: HiveAgents already says which model and what to check.
    if !error.starts_with("PROVIDER_ERROR: HTTP ") {
        return error.to_owned();
    }
    let name = app
        .db
        .col_get("providers", provider_id)
        .ok()
        .flatten()
        .and_then(|row| row.doc["name"].as_str().map(str::to_owned))
        .unwrap_or_else(|| provider_id.to_owned());
    match status {
        Some(429) => format!(
            "{name} no admite más peticiones por ahora (HTTP 429). Espera un poco y vuelve a enviar el mensaje, o elige otro modelo."
        ),
        Some(status @ 500..=599) => format!(
            "{name} no está disponible en este momento (HTTP {status}). Vuelve a enviar el mensaje en un rato o elige otro modelo."
        ),
        _ => error.to_owned(),
    }
}

/// What a specialist's list allows, and the exact sums that come with its data without being named there: the same
/// rule by which they are offered (`config.rs`).
fn specialist_may_run(agent: &Value, tool: &str) -> bool {
    let allows = |name: &str| crate::google::agent_allows(agent, name);
    allows(tool)
        || tool == crate::exact::CALCULATE
        || (crate::exact::is_tool(tool) && allows("fs_read"))
}

/// What the activity line says while a document tool runs, when it worked and when it did not.
fn document_labels(tool: &str) -> (&'static str, &'static str, &'static str) {
    match tool {
        crate::documents::SEND => (
            "Enviando un archivo",
            "Archivo enviado",
            "No se pudo enviar el archivo",
        ),
        name if name.starts_with("office_write_") => (
            "Creando un documento",
            "Documento creado",
            "No se pudo crear el documento",
        ),
        name if name.starts_with("office_edit_") => (
            "Editando un documento",
            "Documento editado",
            "No se pudo editar el documento",
        ),
        _ => (
            "Leyendo un documento",
            "Documento leído",
            "No se pudo leer el documento",
        ),
    }
}

/// Run `image_generate`: make the picture, show it (the app's chat gets an `image` message, the other channels
/// get the file) and remember it for the answer. Never fails the turn: a problem is a result the model reads.
async fn run_image_tool(
    app: &Arc<App>,
    context: &RunContext,
    arguments: Value,
    output: &mpsc::Sender<Value>,
    message: &str,
    cancel: &CancellationToken,
    turn_images: &mut Vec<Value>,
) -> Value {
    let folder = crate::documents::folder_of(&context.actor);
    let result = crate::images::execute(
        app,
        &context.user,
        folder.as_deref(),
        arguments,
        &context.thread,
        cancel,
    )
    .await;
    if result["ok"] != true {
        return result;
    }
    let (Some(id), Some(mime), Some(path)) = (
        result["artifact_id"].as_str(),
        result["mime_type"].as_str(),
        result["path"].as_str(),
    ) else {
        return result;
    };
    turn_images.push(json!({"artifactId":id,"mimeType":mime}));
    let own_chat = app
        .db
        .col_get("conversationThreads", &context.thread)
        .ok()
        .flatten()
        .is_some_and(|row| row.doc["channel"] == "webchat");
    if own_chat {
        let frame = json!({"type":"message","threadId":context.thread,"id":message,"content":"",
            "image":format!("/api/artifacts/{id}/download"),"imageMimeType":mime});
        if output.send(frame).await.is_err() {
            return json!({"ok":false,"error":"la conversación ya no está abierta"});
        }
        return result;
    }
    // Another channel: the file goes as a document (the channels have no picture sender yet).
    let Ok(bytes) = std::fs::read(path) else {
        return result;
    };
    let filename = std::path::Path::new(path)
        .file_name()
        .map_or_else(|| "imagen".to_owned(), |n| n.to_string_lossy().into_owned());
    let sent = crate::channels::send_document(
        app,
        &context.user,
        &context.thread,
        crate::documents::Outgoing {
            relative: filename.clone(),
            mime: crate::documents::mime_of(&filename),
            bytes,
            filename,
            caption: None,
        },
    )
    .await;
    if sent["ok"] != true {
        // The picture exists and is saved; say that the channel could not take it.
        let mut failed = result.clone();
        failed["delivery_error"] = sent["error"].clone();
        return failed;
    }
    result
}

/// Run a document tool inside the agent's own folder. Never fails the turn: a problem is a result the model reads.
/// `message` is the id of the chat message a sent file appears as in the app's own chat.
async fn run_document_tool(
    app: &Arc<App>,
    context: &RunContext,
    name: &str,
    arguments: Value,
    output: &mpsc::Sender<Value>,
    message: &str,
    cancel: &CancellationToken,
) -> Value {
    let Some(folder) = crate::work::folder_for(app, &context.actor) else {
        return json!({"ok":false,"error":"la carpeta de trabajo del agente no está configurada"});
    };
    if name == crate::documents::SEND {
        let outgoing = match crate::documents::outgoing(&folder, &arguments) {
            Ok(outgoing) => outgoing,
            Err(error) => return json!({"ok":false,"error":error}),
        };
        // The app's own chat shows the file as a card the person can save; the other channels deliver it.
        let own_chat = app
            .db
            .col_get("conversationThreads", &context.thread)
            .ok()
            .flatten()
            .is_some_and(|row| row.doc["channel"] == "webchat");
        if own_chat {
            let frame = crate::documents::frame(&context.thread, message, &outgoing);
            return match output.send(frame).await {
                Ok(()) => json!({"ok":true,"sent":outgoing.filename,"channel":"webchat"}),
                Err(_) => json!({"ok":false,"error":"la conversación ya no está abierta"}),
            };
        }
        return crate::channels::send_document(app, &context.user, &context.thread, outgoing).await;
    }
    crate::documents::execute_office(&folder, name, arguments, cancel).await
}

async fn drive_turn<P: TurnProvider>(
    app: Arc<App>,
    handle: Arc<DurableEngineHandle>,
    provider: P,
    thread: &str,
    mut prompt: String,
    output: mpsc::Sender<Value>,
    cancel: CancellationToken,
) -> Result<()> {
    let db = app.clone();
    let thread_id = thread.to_owned();
    let (actor, policy, provider_id, model_id, mut attachments, sees, groups) =
        tokio::task::spawn_blocking(move || -> Result<_> {
            // Pictures a channel left for this turn: taken first, so they never wait for a later one.
            let taken = db
                .turn_attachments
                .lock()
                .ok()
                .and_then(|mut all| all.remove(&thread_id))
                .unwrap_or_default();
            // The turn runs as the conversation's owner, never as "the first user".
            let owner = db
                .db
                .col_get("conversationThreads", &thread_id)?
                .and_then(|row| row.doc["user_id"].as_str().map(str::to_owned))
                .ok_or("Conversación inexistente")?;
            let selected = db.selection_for_user(&owner)?;
            let user = &selected.user;
            let agents = config::docs(&db.db, "agents")?;
            let actor = selected.agent;
            let workers = agents
                .iter()
                .filter(|agent| config::enabled_worker(agent, user))
                .count();
            let policy = crate::oracle::with_review_budget(
                config::with_computer_budget(
                    config::turn_policy(&actor, workers)?,
                    db.computer_extra_calls()
                        .saturating_add(db.browser_extra_calls())
                        .saturating_add(crate::work::EXTRA_CALLS),
                ),
                db.oracle_corrections(),
            );
            // Only a model that can see may be given pictures; the others are told there were some.
            let sees = config::docs(&db.db, "models")?
                .iter()
                .find(|m| m["id"] == selected.model_id.as_str())
                .is_some_and(|row| crate::model_catalog::supports(row, "vision"));
            Ok((
                actor,
                policy,
                selected.provider_id,
                selected.model_id,
                taken,
                sees,
                selected.groups,
            ))
        })
        .await??;
    if !attachments.is_empty() {
        // The model chosen in the channel to read pictures is the one that reads them, even if the chat model can
        // see too. With none chosen, the chat model sees them itself or the system's analyzer describes them.
        let owner = thread.split('/').next().unwrap_or_default();
        let chosen = crate::analyzer::channel_choice(&app, owner, thread);
        if chosen.is_some() || !sees {
            match crate::analyzer::describe_with(&app, &attachments, chosen).await {
                // It could not read them all, but the chat model can: it gets the pictures.
                Some((_, false)) if sees => {}
                Some((described, _)) => {
                    prompt.push_str(&described);
                    attachments.clear();
                }
                None => {
                    prompt.push_str(&format!(
                        "\n\n(La persona adjuntó {} imagen(es), pero el modelo actual no puede verlas: dilo y pide que las describa.)",
                        attachments.len()
                    ));
                    attachments.clear();
                }
            }
        }
    }
    let objective_id = format!("gateway.turn.{}", uuid::Uuid::new_v4());
    let host = app.clone();
    let root_id = objective_id.clone();
    let turn_user = config::string(&actor, "user_id")?.to_owned();
    let store_user = turn_user.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        host.store_handle(&store_user)?
            .open_objective(&root_id, policy)?;
        Ok(())
    })
    .await??;
    let context = RunContext {
        provider_id,
        model_id,
        user: turn_user.clone(),
        actor,
        thread: thread.to_owned(),
        root: None,
        parent: None,
        depth: 0,
        objective_id,
        attachments,
        groups,
    };
    let root_id = context.objective_id.clone();
    let run_thread = context.thread.clone();
    let run_max = config::string(&context.actor, "id")
        .ok()
        .and(context.actor["max_iterations"].as_u64())
        .unwrap_or(10);
    crate::runs::begin(&app, &run_thread, &context.actor, run_max);
    // A limit stopped the last turn (nothing was left half done) and the person writes again: go on from there.
    let last = dispatch(&handle, json!({"op":"frame"})).await?;
    if last["action"]["type"] == "stopped" && last["operation"].is_null() {
        dispatch(&handle, json!({"op":"reopen_stopped"})).await?;
    }
    let result = run_engine(
        app.clone(),
        handle.clone(),
        provider,
        context,
        prompt,
        output,
        cancel.clone(),
    )
    .await;
    match (&result, cancel.is_cancelled()) {
        (_, true) => crate::runs::finish(&app, &run_thread, "aborted", None),
        (Err(e), false) => crate::runs::finish(&app, &run_thread, "failed", Some(&e.to_string())),
        (Ok(_), false) => crate::runs::finish(&app, &run_thread, "completed", None),
    }
    // A failed turn whose run was dropped (the provider refused it) leaves no one to finish its objective.
    let dropped = result.is_err()
        && dispatch(&handle, json!({"op":"frame"}))
            .await
            .is_ok_and(|frame| {
                matches!(frame["action"]["type"].as_str(), Some("idle" | "complete"))
            });
    if cancel.is_cancelled() || dropped {
        tokio::task::spawn_blocking(move || -> Result<()> {
            app.store_handle(&turn_user)?
                .objective_command(&root_id, r#"{"op":"cancel"}"#)?;
            Ok(())
        })
        .await??;
    }
    result.map(|_| ())
}

/// Apply the administrator's tool policy to one call, before it is claimed. `None` means
/// go ahead. A denial, a refused or unanswered approval, or an unreadable policy all say
/// no, with a reason the model can read. An `ask` is shown to the person whose turn this
/// is (over their WebSocket) and waits for their answer, the turn's cancellation or the
/// timeout, whichever comes first.
/// Record a tool decision in the audit log. Failing to write it never changes the decision.
async fn audit(
    app: &Arc<App>,
    context: &RunContext,
    call: &hive_agent_core::ToolCall,
    decision: &'static str,
    rule: Option<usize>,
    reason: &str,
    source: &'static str,
) {
    let (host, user, thread, tool, arguments, reason) = (
        app.clone(),
        context.user.clone(),
        context.thread.clone(),
        call.name.clone(),
        call.arguments.clone(),
        reason.to_owned(),
    );
    let _ = tokio::task::spawn_blocking(move || {
        host.audit_tool(&config::AuditEntry {
            user: &user,
            thread: &thread,
            tool: &tool,
            arguments: &arguments,
            decision,
            rule,
            reason: &reason,
            source,
        })
    })
    .await;
}

/// Pointer and keyboard actions: the policy's `deny` rules still apply, and otherwise a person
/// approves once per conversation, which then holds for the configured minutes. An `ask` rule is
/// satisfied by that approval too, so nobody is asked for every click.
/// What one kind of tool that needs a once-per-conversation approval says about itself.
struct SessionApproval {
    /// Has this conversation already been approved, and is it still valid?
    live: bool,
    /// What the person is told they are approving.
    reason: String,
    /// Remember the approval for this conversation.
    grant: Box<dyn FnOnce() + Send>,
}

fn session_approval(
    app: &Arc<App>,
    context: &RunContext,
    call: &hive_agent_core::ToolCall,
) -> Option<SessionApproval> {
    let (user, thread) = (context.user.clone(), context.thread.clone());
    if crate::computer::is_input(&call.name) {
        let minutes = app.computer_settings().map_or(10, |s| s.session_minutes);
        let host = app.clone();
        return Some(SessionApproval {
            live: app.computer_grant_live(&user, &thread),
            reason: format!(
                "Control del escritorio: al aprobar, el asistente podrá usar el ratón y el teclado en esta conversación durante {minutes} minutos"
            ),
            grant: Box::new(move || host.computer_grant(&user, &thread)),
        });
    }
    if crate::browser::is_action(&call.name) {
        let minutes = app.browser_settings().map_or(10, |s| s.session_minutes);
        let host = app.clone();
        return Some(SessionApproval {
            live: app.browser_grant_live(&user, &thread),
            reason: format!(
                "Navegador: al aprobar, el asistente podrá abrir páginas, hacer clic y escribir en tu navegador (en la ventana de Hive, con las sesiones que iniciaste en ella) en esta conversación durante {minutes} minutos"
            ),
            grant: Box::new(move || host.browser_grant(&user, &thread)),
        });
    }
    if call.name == crate::ocr::TOOL {
        let settings = app.ocr_settings().ok()?;
        if !settings.ask {
            return None;
        }
        let host = app.clone();
        let file = call.arguments["path"]
            .as_str()
            .unwrap_or("un documento")
            .chars()
            .take(120)
            .collect::<String>();
        return Some(SessionApproval {
            live: app.ocr_grant_live(&user, &thread),
            reason: format!(
                "Lectura de documentos (OCR): al aprobar, «{file}» y los documentos que lea después en esta conversación se enviarán a {} durante {} minutos",
                crate::ocr::provider_label(app),
                settings.session_minutes
            ),
            grant: Box::new(move || host.ocr_grant(&user, &thread)),
        });
    }
    None
}

async fn authorize_session(
    app: &Arc<App>,
    context: &RunContext,
    call: &hive_agent_core::ToolCall,
    output: &mpsc::Sender<Value>,
    cancel: &CancellationToken,
    session: SessionApproval,
) -> Result<Option<String>> {
    let host = app.clone();
    let owner = context.user.clone();
    let (timeout_ms, source, rule) =
        match tokio::task::spawn_blocking(move || host.tool_policy_for(&owner)).await? {
            Ok(None) => (config::DEFAULT_APPROVAL_TIMEOUT_MS, "default", None),
            Ok(Some((stored, source))) => {
                let verdict = stored.policy.evaluate(&call.name, &call.arguments);
                if matches!(verdict.decision, hive_agent_core::policy::Decision::Deny) {
                    audit(
                        app,
                        context,
                        call,
                        "deny",
                        verdict.rule,
                        &verdict.reason,
                        source,
                    )
                    .await;
                    return Ok(Some(format!("POLICY_DENIED: {}", verdict.reason)));
                }
                (stored.approval_timeout_ms, source, verdict.rule)
            }
            Err(_) => {
                let reason =
                    "POLICY_UNAVAILABLE: the tool policy could not be read, so tools are blocked";
                audit(
                    app,
                    context,
                    call,
                    "policy_unreadable",
                    None,
                    reason,
                    "unknown",
                )
                .await;
                return Ok(Some(reason.into()));
            }
        };
    if session.live {
        audit(
            app,
            context,
            call,
            "allow",
            rule,
            "aprobado para esta conversación",
            source,
        )
        .await;
        return Ok(None);
    }
    let outcome = request_approval(
        app,
        context,
        call,
        output,
        cancel,
        &session.reason,
        rule,
        source,
        timeout_ms,
    )
    .await?;
    if outcome.is_none() {
        (session.grant)();
    }
    Ok(outcome)
}

async fn authorize_tool(
    app: &Arc<App>,
    context: &RunContext,
    call: &hive_agent_core::ToolCall,
    output: &mpsc::Sender<Value>,
    cancel: &CancellationToken,
) -> Result<Option<String>> {
    if let Some(session) = session_approval(app, context, call) {
        return authorize_session(app, context, call, output, cancel, session).await;
    }
    let host = app.clone();
    let owner = context.user.clone();
    let (stored, source) =
        match tokio::task::spawn_blocking(move || host.tool_policy_for(&owner)).await? {
            Ok(None) => return Ok(None),
            Ok(Some(found)) => found,
            Err(_) => {
                let reason =
                    "POLICY_UNAVAILABLE: the tool policy could not be read, so tools are blocked";
                audit(
                    app,
                    context,
                    call,
                    "policy_unreadable",
                    None,
                    reason,
                    "unknown",
                )
                .await;
                return Ok(Some(reason.into()));
            }
        };
    let verdict = stored.policy.evaluate(&call.name, &call.arguments);
    match verdict.decision {
        hive_agent_core::policy::Decision::Allow => {
            audit(
                app,
                context,
                call,
                "allow",
                verdict.rule,
                &verdict.reason,
                source,
            )
            .await;
            return Ok(None);
        }
        hive_agent_core::policy::Decision::Deny => {
            audit(
                app,
                context,
                call,
                "deny",
                verdict.rule,
                &verdict.reason,
                source,
            )
            .await;
            return Ok(Some(format!("POLICY_DENIED: {}", verdict.reason)));
        }
        hive_agent_core::policy::Decision::Ask => {}
    }
    return request_approval(
        app,
        context,
        call,
        output,
        cancel,
        &verdict.reason,
        verdict.rule,
        source,
        stored.approval_timeout_ms,
    )
    .await;
}

/// Ask a person whether a tool call may run, in the same chat (WebSocket request plus an A2UI
/// surface), and wait. `Ok(None)` means approved; `Ok(Some(why))` is the refusal the model is told.
#[allow(clippy::too_many_arguments)]
async fn request_approval(
    app: &Arc<App>,
    context: &RunContext,
    call: &hive_agent_core::ToolCall,
    output: &mpsc::Sender<Value>,
    cancel: &CancellationToken,
    reason: &str,
    rule: Option<usize>,
    source: &'static str,
    timeout_ms: u64,
) -> Result<Option<String>> {
    let id = uuid::Uuid::new_v4().to_string();
    let (answer, response) = tokio::sync::oneshot::channel();
    app.approvals
        .lock()
        .map_err(|_| "Aprobaciones bloqueadas")?
        .insert(
            id.clone(),
            config::PendingApproval {
                user: context.user.clone(),
                answer,
            },
        );
    let forget = |app: &App| {
        if let Ok(mut pending) = app.approvals.lock() {
            pending.remove(&id);
        }
    };
    if output
        .send(json!({"type":"approval_request","threadId":context.thread,"approvalId":id,"tool":call.name,
            "arguments":call.arguments,"reason":reason,"expiresInMs":timeout_ms}))
        .await
        .is_err()
    {
        forget(app);
        audit(app, context, call, "ask_unavailable", rule, reason, source).await;
        return Ok(Some("APPROVAL_UNAVAILABLE: nobody is connected to approve this call".into()));
    }
    // The same question inside the chat, as an A2UI surface with two buttons, for clients that
    // draw A2UI (the answer comes back as an `a2ui:action` handled by the gateway). The
    // request above stays for clients that answer it directly.
    for frame in crate::panel::approval_frames(
        &id,
        &context.thread,
        &call.name,
        &call.arguments,
        reason,
        timeout_ms,
    ) {
        let _ = output.send(frame).await;
    }
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            forget(app);
            let _ = output.send(crate::panel::approval_removal(&id, &context.thread)).await;
            audit(app, context, call, "ask_cancelled", rule, reason, source).await;
            return Err("Turno cancelado esperando una aprobación".into());
        }
        answer = tokio::time::timeout(Duration::from_millis(timeout_ms), response) => answer,
    };
    forget(app);
    // Answered, refused or timed out: the question is over, so the surface goes away.
    let _ = output
        .send(crate::panel::approval_removal(&id, &context.thread))
        .await;
    let label = match &outcome {
        Ok(Ok(true)) => "ask_approved",
        Ok(Ok(false)) => "ask_refused",
        _ => "ask_timeout",
    };
    audit(app, context, call, label, rule, reason, source).await;
    Ok(match outcome {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some(format!("POLICY_DENIED: approval refused ({})", reason)),
        _ => Some(format!(
            "APPROVAL_TIMEOUT: nobody approved in time ({})",
            reason
        )),
    })
}

fn run_engine<P: TurnProvider>(
    app: Arc<App>,
    handle: Arc<DurableEngineHandle>,
    provider: P,
    context: RunContext,
    prompt: String,
    output: mpsc::Sender<Value>,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String>> + Send>> {
    Box::pin(async move {
        if cancel.is_cancelled() {
            return Err("Turno cancelado antes de iniciar".into());
        }
        let frame = dispatch(
            &handle,
            json!({"op":"begin_run","prompt":if context.attachments.is_empty() { json!(prompt) } else { json!({"text":prompt,"attachments":context.attachments}) },
            "objective_id":context.objective_id,"objective_depth":context.depth}),
        )
        .await?;
        let id = config::string(&frame, "run_id")?.to_owned();
        let progress = Progress {
            app: app.clone(),
            run: id.clone(),
            root: context.root.clone().unwrap_or_else(|| id.clone()),
            thread: context.thread.clone(),
            user: context.user.clone(),
            agent: config::string(&context.actor, "id")?.to_owned(),
            name: context.actor["name"]
                .as_str()
                .unwrap_or("Agente")
                .to_owned(),
            task: prompt.chars().take(160).collect(),
            parent: context.parent.clone(),
        };
        let settling = handle.clone();
        let result = run_loop(
            app,
            handle,
            Arc::new(provider),
            &context,
            &progress,
            frame,
            prompt,
            &output,
            &cancel,
        )
        .await;
        if let Err(error) = &result {
            // Close the turn keeping what it did, so the person can go on writing here. The SDK refuses with a
            // tool in flight (it may have acted) and does nothing if the turn was already closed.
            let _ = dispatch(&settling, json!({"op":"settle_run"})).await;
            eprintln!(
                "[Hive Agent] {}",
                json!({"event":"run_failed","agent_id":progress.agent,
                "agent_name":progress.name,"run_id":progress.run,"error":error.to_string()})
            );
            let label = if cancel.is_cancelled() {
                "Ejecución cancelada; requiere revisión antes de reanudar"
            } else {
                "La ejecución necesita revisión"
            };
            if let Ok(event) = progress
                .emit(
                    "failed",
                    "failed",
                    if cancel.is_cancelled() {
                        "aborted"
                    } else {
                        "failed"
                    },
                    "error",
                    label,
                    Some(error.to_string()),
                )
                .await
            {
                let _ = output.send(event).await;
            }
        }
        result
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_loop<P: TurnProvider>(
    app: Arc<App>,
    handle: Arc<DurableEngineHandle>,
    provider: Arc<P>,
    context: &RunContext,
    progress: &Progress,
    mut frame: Value,
    prompt: String,
    output: &mpsc::Sender<Value>,
    cancel: &CancellationToken,
) -> Result<String> {
    output
        .send(
            progress
                .emit(
                    "start",
                    "worker_started",
                    "thinking",
                    "running",
                    &format!("{} está revisando la solicitud", progress.name),
                    None,
                )
                .await?,
        )
        .await?;
    let prompt_for_review: String = prompt.chars().take(2000).collect();
    if context.depth == 0 {
        record(
            app.clone(),
            context.thread.clone(),
            format!("{}:user", progress.run),
            "user",
            prompt,
        )
        .await?;
    }
    // What the tools returned this turn and how often the oracle has sent the answer back: both only
    // matter for the coordinator's final answer (see `crate::oracle`).
    let mut evidence: Vec<Value> = vec![];
    // Pictures the tools handed to the person this turn: saved with the answer so a reload still shows them.
    let mut turn_images: Vec<Value> = vec![];
    let host = app.clone();
    let (provider_id, model_id) = (context.provider_id.clone(), context.model_id.clone());
    let window =
        tokio::task::spawn_blocking(move || config::window_of(&host.db, &provider_id, &model_id))
            .await??;
    let mut tokens_per_byte = crate::context_fit::FIRST_GUESS;
    // Where this turn starts in the session, and what HiveDB brought back for it: both fixed at its first step.
    let mut turn: Option<(usize, Option<String>)> = None;
    // Tools found by `search_knowledge` so far in this turn.
    let mut found: std::collections::HashSet<String> = Default::default();
    // Specialists as a help: when they are offered, and what was done so far for the one that takes over.
    let helpers = context.depth == 0 && crate::capabilities::helpers(&context.groups).is_some();
    let mut help = Help::Search;
    let mut report = hive_agent_core::relay::Report::default();
    if helpers {
        let (host, user) = (app.clone(), context.user.clone());
        let names = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            Ok(config::docs(&host.db, "agents")?
                .iter()
                .filter(|agent| config::enabled_worker(agent, &user))
                .filter_map(|agent| agent["name"].as_str().map(str::to_owned))
                .collect())
        })
        .await??;
        if crate::capabilities::asks_for_help(&context.groups, &names, &prompt_for_review) {
            help = Help::Asked;
        }
    }
    let mut corrections = 0u32;
    let mut draft: Option<String> = None;
    let mut request_text = prompt_for_review;
    loop {
        let action: Action = serde_json::from_value(frame["action"].clone())?;
        match action {
            Action::Model { .. } => {
                if cancel.is_cancelled() {
                    return Err("Turno cancelado; inspecciona la sesión antes de reanudar".into());
                }
                frame = dispatch(&handle, json!({"op":"claim"})).await?;
                // SessionStore reserves the root permit atomically with this claim.
                let Action::Model { mut request } =
                    serde_json::from_value(frame["action"].clone())?
                else {
                    continue;
                };
                if turn.is_none()
                    && let Some(question) = crate::turn_context::question(&request.messages)
                {
                    let mut recalled = None;
                    if context.depth == 0 {
                        let kept = crate::turn_context::kept_texts(&request.messages, question);
                        let (host, thread) = (app.clone(), context.thread.clone());
                        let asked = request_text.clone();
                        let (notes_app, notes_thread) = (app.clone(), context.thread.clone());
                        let notes = tokio::task::spawn_blocking(move || {
                            crate::notes::section(&notes_app, &notes_thread).unwrap_or_default()
                        })
                        .await?;
                        // A help, never a condition: without the search the turn goes on with its latest texts.
                        recalled = tokio::task::spawn_blocking(move || {
                            crate::turn_context::recall(&host, &thread, &asked, &kept)
                                .unwrap_or_else(|error| {
                                    eprintln!(
                                        "[Hive Agent] búsqueda de mensajes anteriores: {error}"
                                    );
                                    None
                                })
                        })
                        .await?;
                        if let Some(notes) = notes {
                            recalled = Some(match recalled {
                                Some(recalled) => format!("{notes}\n\n{recalled}"),
                                None => notes,
                            });
                        }
                    }
                    turn = Some((question, recalled));
                }
                if let Some((question, _)) = &turn
                    && helpers
                {
                    report =
                        crate::stuck::read(request.messages.get(*question..).unwrap_or_default());
                    let next = help.next(&report);
                    if let (Help::Search, Help::Stuck(why)) = (help, next) {
                        output
                            .send(
                                progress
                                    .emit(
                                        "stuck",
                                        "tool_result",
                                        "thinking",
                                        "running",
                                        "Atasco detectado: puede pedir relevo a un especialista",
                                        Some(why.to_owned()),
                                    )
                                    .await?,
                            )
                            .await?;
                    }
                    help = next;
                }
                if let Some((question, recalled)) = &turn {
                    crate::turn_context::compile(&mut request, *question, recalled.as_deref());
                }
                crate::capabilities::show(&mut request, &context.groups, &found, help);
                if let Some(window) = window {
                    crate::context_fit::fit(&mut request, window, tokens_per_byte);
                }
                let sent = crate::context_fit::estimate(&request, 1.0);
                let max_output_tokens = request.max_output_tokens.unwrap_or_default();
                let execution_id = config::string(&frame["operation"], "execution_id")?.to_owned();
                let measured_model = if request.model
                    == config::wire_model(&context.provider_id, &context.model_id)
                {
                    context.model_id.clone()
                } else {
                    request.model.clone()
                };
                let stream = provider.start(request);
                let mut reply = None;
                let mut writing = false;
                loop {
                    let event = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {stream.cancel();return Err("Turno cancelado; la operación queda pendiente de reconciliación explícita".into());}
                        event = stream.next() => match event {
                            Ok(event) => event,
                            Err(error) => {
                                // A refusal ran nothing: forget the message, which may be the very thing refused.
                                // If tools already ran in this turn the engine says no, and `run_engine` closes it.
                                if matches!(error.downcast_ref(), Some(hive_agent_core::Error::ProviderRefused(_))) {
                                    let _ = dispatch(&handle, json!({"op":"abandon_refused","execution_id":execution_id})).await;
                                }
                                return Err(provider_failure(&app, &context.provider_id, &error.to_string(), max_output_tokens).into());
                            }
                        },
                    };
                    match event {
                        Some(ModelEvent::TextDelta { text }) => {
                            if !writing {
                                writing = true;
                                output
                                    .send(
                                        progress
                                            .emit(
                                                &format!("writing:{}", execution_id),
                                                "worker_started",
                                                "writing",
                                                "running",
                                                &format!(
                                                    "{} está preparando la respuesta",
                                                    progress.name
                                                ),
                                                None,
                                            )
                                            .await?,
                                    )
                                    .await?;
                            }
                            if context.depth == 0 {
                                output.send(json!({"type":"message","threadId":context.thread,"id":progress.run,"content":text,"isChunk":true})).await?;
                            }
                        }
                        // The model's thinking, live, for the chat's "Pensando" box. Only the coordinator's own
                        // turn (a specialist's reasoning is not the user's conversation), and it is never stored.
                        Some(ModelEvent::ReasoningDelta { text }) => {
                            if context.depth == 0 {
                                output.send(json!({"type":"reasoning","threadId":context.thread,"id":progress.run,"content":text,"isChunk":true})).await?;
                            }
                        }
                        Some(ModelEvent::Reply { reply: value }) => {
                            reply = Some(value);
                            break;
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
                let reply = reply.ok_or(
                    "El proveedor cerró sin confirmar la respuesta; requiere reconciliación",
                )?;
                let usage = reply.usage.clone();
                if let Some(measured) = usage
                    .as_ref()
                    .and_then(|usage| crate::context_fit::measured(sent, usage.input_tokens))
                {
                    tokens_per_byte = measured;
                }
                let host = app.clone();
                let identity = (context.provider_id.clone(), measured_model);
                let usage_id = execution_id.clone();
                let measured = usage.clone();
                tokio::task::spawn_blocking(move || {
                    crate::dashboard::record_usage(
                        &host,
                        &usage_id,
                        &identity.0,
                        &identity.1,
                        measured.as_ref(),
                        now(),
                    )
                })
                .await??;
                frame = dispatch(&handle,json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"model","reply":reply}})).await?;
            }
            Action::Tool { call } => {
                if cancel.is_cancelled() {
                    return Err("Turno cancelado antes de ejecutar la herramienta".into());
                }
                // A specialist runs only what its own list allows.
                let allowed = context.depth == 0 || specialist_may_run(&context.actor, &call.name);
                let delegating = crate::capabilities::DELEGATE.contains(&call.name.as_str());
                let refused = if delegating && help == Help::Used {
                    Some("RELAY_USED: un especialista ya tomó el relevo en este encargo. Termina con lo que hay o explica qué falta.".to_owned())
                } else {
                    authorize_tool(&app, context, &call, output, cancel).await?
                };
                if let Some(reason) = refused {
                    // Not run. The operation is claimed and closed in one step so the turn
                    // moves on, and the model is told why like any tool error.
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,
                            "outcome":{"type":"tool","result":{"ok":false,"error":reason,crate::stuck::REFUSED:true}}}),
                    )
                    .await?;
                    continue;
                }
                if call.name.starts_with("a2ui_") && allowed {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    "Actualizando el Panel interactivo",
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = crate::panel::execute(
                        &app,
                        &context.user,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &execution_id,
                    )
                    .unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true {
                                        "Panel interactivo actualizado"
                                    } else {
                                        "No se pudo actualizar el panel"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame=dispatch(&handle,json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}})).await?;
                    continue;
                }
                if call.name == crate::capabilities::SEARCH && context.depth == 0 {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    let query = call.arguments["query"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    "Buscando herramientas",
                                    Some(query.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let (host, groups) = (app.clone(), context.groups.clone());
                    let (result, names) = tokio::task::spawn_blocking(move || {
                        crate::capabilities::search(&host, &groups, &query)
                            .unwrap_or_else(|e| (json!({"ok":false,"error":e.to_string()}), vec![]))
                    })
                    .await?;
                    let label = if result["ok"] != true {
                        "No se pudo buscar"
                    } else if names.is_empty() {
                        "Sin herramientas para eso"
                    } else {
                        "Herramientas encontradas"
                    };
                    found.extend(names);
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    label,
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                if call.name == crate::notes::TOOL && context.depth == 0 {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    let (host, thread) = (app.clone(), context.thread.clone());
                    let arguments = call.arguments.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        crate::notes::save(&host, &thread, &arguments)
                            .unwrap_or_else(|e| json!({"ok":false,"error":e.to_string()}))
                    })
                    .await?;
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    let saved = result["ok"] == true;
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if saved { "done" } else { "error" },
                                    if saved {
                                        "Nota guardada"
                                    } else {
                                        "No se pudo guardar la nota"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                // Files of the agent's folder, the web and exact arithmetic.
                let sums = call.name == crate::exact::CALCULATE;
                if (sums || crate::work::is_tool(&call.name)) && allowed {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    let files = call.name.starts_with(crate::work::FILES);
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    if sums {
                                        "Calculando"
                                    } else if files {
                                        "Trabajando con archivos"
                                    } else {
                                        "Consultando internet"
                                    },
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = if sums {
                        crate::exact::calculate(&call.arguments)
                    } else {
                        crate::work::execute(
                            &app,
                            &context.actor,
                            &call.name,
                            call.arguments.clone(),
                            cancel,
                        )
                        .await
                    };
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    match (files, result["ok"] == true) {
                                        (_, true) if sums => "Cálculo hecho",
                                        (_, false) if sums => "No se pudo calcular",
                                        (true, true) => "Archivos listos",
                                        (true, false) => "No se pudo con el archivo",
                                        (false, true) => "Consulta en internet lista",
                                        (false, false) => "No se pudo consultar internet",
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                // Reading a document (OCR), for the coordinator only: approved above when the settings
                // ask for it, claimed first and run once.
                if call.name == crate::ocr::TOOL && context.depth == 0 {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    "Leyendo un documento",
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = crate::ocr::execute(&app, call.arguments.clone(), cancel).await;
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true {
                                        "Documento leído"
                                    } else {
                                        "No se pudo leer el documento"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                // Documents in the agent's own folder (read, edit a copy, send it back), for the coordinator
                // only. Approved above by the tool policy like any other tool; claimed first so an edit or a
                // send is never run twice.
                // Gmail, Calendar and Drive for the coordinator, as the person's own account. Claimed first so a
                // send or a delete is never run twice; the confirmation convention lives in the tools.
                if crate::google::is_tool(&call.name) && allowed {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    "Usando tu cuenta de Google",
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let folder = crate::documents::folder_of(&context.actor);
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => json!({"ok":false,"error":"cancelado"}),
                        result = crate::google::execute(&app, &context.user, folder.as_deref(), &call.name, call.arguments.clone()) => result,
                    };
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    let pending = result["needs_confirmation"] == true;
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true || pending {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true {
                                        "Listo en Google"
                                    } else if pending {
                                        "Esperando tu confirmación"
                                    } else {
                                        "No se pudo completar en Google"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                // Creating an image (coordinator only): the picture is saved in the person's folder, shown in
                // the chat or sent to the channel, and kept with the answer. Claimed first so a paid call is
                // never made twice.
                // The video studio (coordinator only): planning is free and instant; producing only starts if the
                // person approved the cost in the Video page. Claimed first so it never runs twice.
                if call.name == crate::video::tool::TOOL && allowed {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    "Preparando el reel",
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = crate::video::tool::execute(&app, &context.user, &call.arguments);
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true {
                                        "Reel preparado"
                                    } else {
                                        "No se pudo preparar el reel"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                if call.name == crate::images::TOOL && context.depth == 0 {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    "Creando una imagen",
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = run_image_tool(
                        &app,
                        context,
                        call.arguments.clone(),
                        output,
                        &format!("{}:image:{}", progress.run, call.id),
                        cancel,
                        &mut turn_images,
                    )
                    .await;
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true {
                                        "Imagen creada"
                                    } else {
                                        "No se pudo crear la imagen"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                if crate::documents::is_tool(&call.name) && allowed {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    let (doing, done, failed) = document_labels(&call.name);
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    doing,
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = run_document_tool(
                        &app,
                        context,
                        &call.name,
                        call.arguments.clone(),
                        output,
                        &format!("{}:file:{}", progress.run, call.id),
                        cancel,
                    )
                    .await;
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true { done } else { failed },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                // Desktop control, for the coordinator only. Approved above (once per conversation for
                // pointer and keyboard); claimed first and never retried, since a click cannot be undone.
                let browsing = call.name.starts_with(crate::browser::PREFIX);
                if (call.name.starts_with(crate::computer::PREFIX) && context.depth == 0)
                    || (browsing && allowed)
                {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    if browsing {
                                        "Usando el navegador"
                                    } else {
                                        "Usando el escritorio"
                                    },
                                    Some(call.name.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = if browsing {
                        crate::browser::execute(&app, &call.name, call.arguments.clone(), cancel)
                            .await
                    } else {
                        crate::computer::execute(&app, &call.name, call.arguments.clone(), cancel)
                            .await
                    };
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    match (browsing, result["ok"] == true) {
                                        (true, true) => "Acción en el navegador realizada",
                                        (true, false) => "La acción en el navegador no se completó",
                                        (false, true) => "Acción de escritorio realizada",
                                        (false, false) => "La acción de escritorio no se completó",
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                // A tool of an MCP server (the policy already had its say above). Claimed first, run once,
                // never retried: its outcome may be unknown, and it may have sent an email.
                if crate::connectors::is_tool(&call.name) && context.depth == 0 {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    let result = if call.name == crate::connectors::SEARCH_TOOL {
                        crate::connectors::search(&app, &call.arguments)
                    } else {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err("Turno cancelado durante un conector".into()),
                            result = crate::connectors::call(&app, &call.arguments) => result,
                        }
                    };
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                if call.name.starts_with(crate::mcp_servers::TOOL_PREFIX)
                    && context.depth == 0
                    && let Some((server, tool)) = crate::mcp_servers::resolve(&app, &call.name)
                {
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:call", call.id),
                                    "tool_start",
                                    "thinking",
                                    "running",
                                    &format!("Consultando el servidor MCP «{server}»"),
                                    Some(tool.clone()),
                                )
                                .await?,
                        )
                        .await?;
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err("Turno cancelado durante una herramienta MCP".into()),
                        result = crate::mcp_servers::execute(&app, &server, &tool, call.arguments.clone()) => result,
                    };
                    evidence.push(crate::runs::record_tool(
                        &app,
                        &context.thread,
                        &context.actor,
                        &call.name,
                        &call.arguments,
                        &result,
                    ));
                    output
                        .send(
                            progress
                                .emit(
                                    &format!("{}:result", call.id),
                                    "tool_result",
                                    "thinking",
                                    if result["ok"] == true {
                                        "done"
                                    } else {
                                        "error"
                                    },
                                    if result["ok"] == true {
                                        "El servidor MCP respondió"
                                    } else {
                                        "El servidor MCP no completó la acción"
                                    },
                                    result["error"].as_str().map(str::to_owned),
                                )
                                .await?,
                        )
                        .await?;
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,"outcome":{"type":"tool","result":result}}),
                    )
                    .await?;
                    continue;
                }
                if !matches!(call.name.as_str(), "task_delegate" | "task_delegate_group")
                    || context.depth != 0
                {
                    // Offered but with nobody here to run it: the model is told and goes on, nothing ran.
                    frame = dispatch(&handle, json!({"op":"claim"})).await?;
                    let execution_id =
                        config::string(&frame["operation"], "execution_id")?.to_owned();
                    frame = dispatch(
                        &handle,
                        json!({"op":"advance","execution_id":execution_id,
                            "outcome":{"type":"tool","result":{"ok":false,"error":"Esta herramienta no está disponible para ti; no se ejecutó nada. Sigue con las demás."}}}),
                    )
                    .await?;
                    continue;
                }
                if cancel.is_cancelled() {
                    return Err("Turno cancelado antes de delegar".into());
                }
                frame = dispatch(&handle, json!({"op":"claim"})).await?;
                let execution_id = config::string(&frame["operation"], "execution_id")?.to_owned();
                let tool_name = call.name.clone();
                let result = delegation::execute(
                    app.clone(),
                    provider.clone(),
                    context.clone(),
                    progress.clone(),
                    call,
                    helpers.then(|| report.handoff(&request_text)).flatten(),
                    execution_id.clone(),
                    output.clone(),
                    cancel.clone(),
                )
                .await?;
                evidence.push(crate::runs::record_tool(
                    &app,
                    &context.thread,
                    &context.actor,
                    &tool_name,
                    &Value::Null,
                    &result,
                ));
                frame = dispatch(
                    &handle,
                    json!({"op":"advance","execution_id":execution_id,
                    "outcome":{"type":"tool","result":result}}),
                )
                .await?;
            }
            Action::ToolRejected { call, .. } => {
                output
                    .send(
                        progress
                            .emit(
                                &format!("{}:rejected", call.id),
                                "tool_result",
                                "thinking",
                                "error",
                                "La solicitud a la herramienta necesita corrección",
                                None,
                            )
                            .await?,
                    )
                    .await?;
                frame = dispatch(&handle, json!({"op":"reject"})).await?;
            }
            Action::Complete { content, .. } => {
                dispatch(&handle, json!({"op":"commit"})).await?;
                // The coordinator's answer may be sent back to be corrected before the person sees it.
                if context.depth == 0 && !cancel.is_cancelled() {
                    // The oracle is judged by what the model does with its advice: an unchanged
                    // answer after a correction means the advice was not needed.
                    if let Some(previous) = draft.take()
                        && let Ok(Some((oracle, _))) = app.oracle_client()
                    {
                        if previous.trim() == content.trim() {
                            let _ = oracle
                                .record_overruled("the answer did not change after a correction");
                        } else {
                            let _ = oracle.record_agreement();
                        }
                    }
                    if corrections < app.oracle_corrections() {
                        let verdict = crate::oracle::review(
                            &app,
                            &context.user,
                            &context.objective_id,
                            hive_agent_core::oracle::review::ReviewInput {
                                request: request_text.clone(),
                                answer: content.clone(),
                                evidence: evidence.clone(),
                            },
                            cancel,
                        )
                        .await;
                        if let hive_agent_core::oracle::review::Verdict::Revise { reason } = verdict
                        {
                            corrections += 1;
                            draft = Some(content.clone());
                            let correction =
                                hive_agent_core::oracle::review::correction_prompt(&reason);
                            output
                                .send(
                                    progress
                                        .emit(
                                            &format!("review:{corrections}"),
                                            "tool_result",
                                            "thinking",
                                            "running",
                                            "Revisando la respuesta antes de entregarla",
                                            None,
                                        )
                                        .await?,
                                )
                                .await?;
                            frame = dispatch(
                                &handle,
                                json!({"op":"begin_run","prompt":correction,
                                    "objective_id":context.objective_id,"objective_depth":context.depth}),
                            )
                            .await?;
                            request_text = format!("{request_text}\n(Corrección pedida: {reason})");
                            continue;
                        }
                    }
                }
                if context.depth == 0 {
                    record_with_images(
                        app.clone(),
                        context.thread.clone(),
                        format!("{}:assistant", progress.run),
                        "assistant",
                        content.clone(),
                        "message",
                        (!turn_images.is_empty()).then(|| json!(turn_images)),
                    )
                    .await?;
                }
                output
                    .send(
                        progress
                            .emit(
                                "completed",
                                "group_ready",
                                "completed",
                                "done",
                                &format!(
                                    "{} {}",
                                    progress.name,
                                    if context.depth == 0 {
                                        "terminó su respuesta"
                                    } else {
                                        "respondió la consulta"
                                    }
                                ),
                                None,
                            )
                            .await?,
                    )
                    .await?;
                if context.depth == 0 {
                    output.send(json!({"type":"message","threadId":context.thread,"id":progress.run,"content":content})).await?;
                    output.send(json!({"type":"process","threadId":context.thread,"messageId":progress.run,"processStatus":"done","turnDone":true})).await?;
                }
                return Ok(content);
            }
            Action::Stopped { reason, .. } => {
                dispatch(&handle, json!({"op":"commit"})).await?;
                return Err(StoppedByLimit(stop_text(&reason)).into());
            }
            Action::Idle => return Err("El SDK no inició el turno".into()),
        }
    }
}

/// A turn ended by one of its limits: committed, with nothing left half done.
#[derive(Debug)]
struct StoppedByLimit(String);
impl std::fmt::Display for StoppedByLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StoppedByLimit {}

/// Why a limit ended the turn, for the person. What was done stays done, and they can write again.
fn stop_text(reason: &hive_agent_core::StopReason) -> String {
    use hive_agent_core::StopReason as R;
    let why = match reason {
        R::RepeatedToolResult => "el agente repetía la misma acción sin avanzar",
        R::ModelCallLimit => "llegó al máximo de pasos de un turno",
        R::ToolCallLimit => "llegó al máximo de acciones de un turno",
        R::TokenLimit | R::OutputLimit | R::InputLimit => "llegó al máximo de tokens de un turno",
        R::ContextLimit => "la conversación ya no cabe en el contexto del modelo",
        R::DeadlineExceeded => "se agotó el tiempo del turno",
        R::UsageUnavailable => "el proveedor no informó del consumo",
        R::InvalidStructuredOutput => "la respuesta no tenía el formato pedido",
    };
    format!("El turno se detuvo: {why} ({reason:?}). Lo ya hecho se conserva")
}

async fn record(
    app: Arc<App>,
    thread: String,
    id: String,
    role: &'static str,
    content: String,
) -> Result<()> {
    record_tagged(app, thread, id, role, content, "message").await
}
pub(crate) async fn record_tagged(
    app: Arc<App>,
    thread: String,
    id: String,
    role: &'static str,
    content: String,
    source: &'static str,
) -> Result<()> {
    record_with_images(app, thread, id, role, content, source, None).await
}
/// Like `record_tagged`, with the pictures delivered with this answer (`[{artifactId, mimeType}]`).
async fn record_with_images(
    app: Arc<App>,
    thread: String,
    id: String,
    role: &'static str,
    content: String,
    source: &'static str,
    images: Option<Value>,
) -> Result<()> {
    tokio::task::spawn_blocking(move || -> Result<()> {
        let _guard = app.activity_lock.write().map_err(|_|"Actividad bloqueada")?;
        if app.db.col_get("hive_sdk_rust_message_links_v1",&id)?.is_some() { return Ok(()); }
        let at = now();
        let counter_id = format!("conversations:{thread}");
        let counter = app.db.col_get("counters", &counter_id)?;
        let sequence = counter.as_ref().and_then(|c| c.doc["value"].as_u64()).unwrap_or(0).checked_add(1).ok_or("Contador de mensajes agotado")?;
        let storage_id = format!("{thread}:{sequence:015}");
        let mut row = app.db.col_get("conversationThreads",&thread)?.ok_or("Conversación inexistente")?;
        row.doc["message_count"] = json!(row.doc["message_count"].as_u64().unwrap_or(0)+1);
        row.doc["last_message_at"] = json!(at);
        if row.doc["title"].is_null() && role == "user" { row.doc["title"] = json!(content.chars().take(80).collect::<String>()); }
        app.db.col_batch(&[
            crate::dashboard::message_activity(&app,at)?,
            ColOp::Put { collection:"counters".into(),id:counter_id,doc:json!({"value":sequence}),expected_version:Some(counter.map_or(0,|c| c.version)) },
            ColOp::Put { collection:"hive_sdk_rust_message_links_v1".into(),id,doc:json!({"message_id":storage_id,"thread_id":thread,"activity_recorded":true}),expected_version:Some(0) },
            ColOp::Put { collection:"conversationThreads".into(),id:thread.clone(),doc:row.doc,expected_version:Some(row.version) },
            ColOp::Put { collection:"conversations".into(),id:storage_id.clone(),expected_version:Some(0),
                doc:json!({"id":storage_id,"thread_id":thread,"channel":"webchat","role":role,"content":content,
                    "content_multimodal":null,"tool_calls_json":null,"tool_call_id":null,"reasoning_content":null,
                    "images_json":images.map(|i| i.to_string()),
                    "source":source,"token_count":content.chars().count().div_ceil(4).max(1),"created_at":at,"updated_at":at}) },
        ])?;
        Ok(())
    }).await??;
    Ok(())
}

async fn send_error(output: &mpsc::Sender<Value>, message: &str) {
    send_thread_error(output, message, None).await;
}
async fn send_thread_error(output: &mpsc::Sender<Value>, message: &str, thread: Option<&str>) {
    let _ = output
        .send(json!({"type":"error","error":message,"threadId":thread}))
        .await;
    let _ = output
        .send(json!({"type":"process","processStatus":"error","turnDone":true,"threadId":thread}))
        .await;
}

#[cfg(test)]
pub(crate) mod tests;

mod delegation;
