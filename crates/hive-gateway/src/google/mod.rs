//! Google, natively: connecting the person's Gmail, Calendar and Drive (never a way to sign in).
//!
//! * **Setup.** `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` (optional: `GOOGLE_SCOPES=gmail,calendar`,
//!   `GOOGLE_REDIRECT_URI`). Without them nothing happens: the tools are not offered and the routes say so.
//!   Use an OAuth client of type **Desktop app**: it accepts any loopback port, a Web client needs every URI
//!   registered.
//! * **Connecting only.** Authorization code with PKCE; one redirect (`/api/google/oauth/callback`). Google is
//!   not a way to sign in: linking the account never turns on protected access, and there is no login route.
//! * **Tokens** are encrypted in HiveDB's secret store, never in the clear. They renew by themselves.
//! * **Who gets the tools.** The coordinator is offered the
//!   Google tools directly while the account is connected (and only those of the services it authorized).
//!   Anything with an irreversible effect — sending, replying, forwarding, deleting, inviting people — comes
//!   back as `needs_confirmation` until the call is repeated with `confirmed=true`.
//! * **The app opens the browser.** Google refuses OAuth inside embedded web views, so `connect` returns the
//!   authorization URL (and a `ticket`) and the desktop app opens its system browser and polls the ticket.
mod tools;

/// Whether an agent's allowlist (`tool_allowlist_json` globs such as `gmail_*`, or the expanded `tools_json`) lets it
/// use `tool`. A coordinator is not limited by one.
pub(crate) fn agent_allows(agent: &Value, tool: &str) -> bool {
    if agent["role"] == "coordinator" {
        return true;
    }
    let list = |field: &str| -> Option<Vec<String>> {
        serde_json::from_str::<Vec<String>>(agent[field].as_str()?).ok()
    };
    let Some(patterns) = list("tool_allowlist_json").or_else(|| list("tools_json")) else {
        return false;
    };
    patterns.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => tool.starts_with(prefix),
        None => p == tool,
    })
}

/// The Google tools a specialist (depth > 0) is offered: those its allowlist names, for the services connected now.
pub(crate) fn worker_specs(app: &App, user: &str, agent: &Value) -> Vec<Value> {
    specs(&connected_services(app, user))
        .into_iter()
        .filter(|t| t["name"].as_str().is_some_and(|n| agent_allows(agent, n)))
        .filter(|t| {
            t["name"].as_str().is_some_and(|n| {
                app.db
                    .col_get("tools", n)
                    .ok()
                    .flatten()
                    .is_none_or(|r| r.doc["enabled"] != false)
            })
        })
        .collect()
}

/// The names of the Google tools.
pub(crate) fn tool_names() -> Vec<&'static str> {
    tools::NAMES.iter().map(|(n, _)| *n).collect()
}

use crate::config::{self, App};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) use tools::{execute, is_tool, specs};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const CALLBACK_PATH: &str = "/api/google/oauth/callback";
const SKEW_MS: u64 = 60_000;
const STATE_TTL_MS: u64 = 10 * 60_000;
const BASE: &str = "https://www.googleapis.com/auth/";

pub(crate) const SERVICES: [&str; 3] = ["gmail", "calendar", "drive"];

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The scopes each service needs, asked service by service (incremental authorization).
fn service_scopes(service: &str) -> Vec<String> {
    let names: &[&str] = match service {
        // `modify` covers reading, marking, labels, archive, drafts and the bin (never permanent deletion).
        "gmail" => &["gmail.modify", "gmail.send"],
        "calendar" => &["calendar.events", "calendar.readonly"],
        "drive" => &["drive.readonly", "drive.file"],
        _ => &[],
    };
    names.iter().map(|n| format!("{BASE}{n}")).collect()
}

fn scopes_for(services: &[String]) -> Vec<String> {
    let mut out: Vec<String> = ["openid", "email", "profile"].map(str::to_owned).to_vec();
    for service in services {
        for scope in service_scopes(service) {
            if !out.contains(&scope) {
                out.push(scope);
            }
        }
    }
    out
}

/// The services a set of granted scopes covers.
pub(crate) fn services_covered(granted: &[String]) -> Vec<&'static str> {
    SERVICES
        .into_iter()
        .filter(|s| {
            service_scopes(s)
                .iter()
                .all(|scope| granted.contains(scope))
        })
        .collect()
}

pub(crate) struct Credentials {
    client_id: String,
    client_secret: String,
    /// Services this installation offers (`GOOGLE_SCOPES`, all by default).
    pub services: Vec<&'static str>,
}

pub(crate) fn credentials() -> Option<Credentials> {
    let get = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let (client_id, client_secret) = (get("GOOGLE_CLIENT_ID")?, get("GOOGLE_CLIENT_SECRET")?);
    let wanted = get("GOOGLE_SCOPES");
    let services = SERVICES
        .into_iter()
        .filter(|s| {
            wanted
                .as_ref()
                .is_none_or(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case(s)))
        })
        .collect();
    Some(Credentials {
        client_id,
        client_secret,
        services,
    })
}

pub(crate) fn configured() -> bool {
    credentials().is_some()
}

// ─── Errors ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub(crate) enum GoogleError {
    NotConfigured,
    NotConnected(String),
    Scope(String),
    Api(u16, String),
    OAuth {
        code: String,
        description: Option<String>,
    },
    Other(String),
}

impl std::fmt::Display for GoogleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => write!(
                f,
                "La integración con Google no está configurada (faltan GOOGLE_CLIENT_ID / GOOGLE_CLIENT_SECRET)."
            ),
            Self::NotConnected(message) => write!(f, "{message}"),
            Self::Scope(service) => write!(
                f,
                "La cuenta de Google conectada no autorizó el servicio \"{service}\". Hay que volver a conectarla incluyéndolo."
            ),
            Self::Api(status, message) => write!(f, "Google API {status}: {message}"),
            Self::OAuth { code, description } => {
                write!(
                    f,
                    "Google OAuth: {}",
                    description.as_deref().unwrap_or(code)
                )
            }
            Self::Other(message) => write!(f, "{message}"),
        }
    }
}
impl std::error::Error for GoogleError {}
impl From<String> for GoogleError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl From<&str> for GoogleError {
    fn from(message: &str) -> Self {
        Self::Other(message.to_owned())
    }
}

fn not_connected() -> GoogleError {
    GoogleError::NotConnected("El usuario no ha conectado su cuenta de Google.".into())
}

// ─── Tokens (encrypted in HiveDB's secret store) ─────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Epoch ms.
    pub expires_at: u64,
    pub scopes: Vec<String>,
    pub email: Option<String>,
    pub sub: Option<String>,
    #[serde(default)]
    pub email_verified: bool,
}

fn secret_key(user: &str) -> String {
    format!("google:tokens:{user}")
}

pub(crate) fn load_tokens(app: &App, user: &str) -> Option<Tokens> {
    let raw = config::secret(&app.db, &app.home, &secret_key(user)).ok()??;
    serde_json::from_str(&raw).ok()
}

fn save_tokens(app: &App, user: &str, tokens: &Tokens) -> crate::Result<()> {
    config::store_secret(app, &secret_key(user), &serde_json::to_string(tokens)?)
}

fn delete_tokens(app: &App, user: &str) -> crate::Result<()> {
    app.db.col_delete("secrets", &secret_key(user))?;
    Ok(())
}

/// Services this person has connected right now (empty without Google or without a connection).
pub(crate) fn connected_services(app: &App, user: &str) -> Vec<&'static str> {
    let Some(creds) = credentials() else {
        return vec![];
    };
    load_tokens(app, user)
        .map(|t| services_covered(&t.scopes))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| creds.services.contains(s))
        .collect()
}

// ─── OAuth: code + PKCE ──────────────────────────────────────────────────────

pub(crate) fn random_url_safe(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    SystemRandom::new()
        .fill(&mut buffer)
        .expect("el sistema debe dar bytes aleatorios");
    URL_SAFE_NO_PAD.encode(buffer)
}

/// `(verifier, challenge)`: the challenge is the verifier's SHA-256 (method S256).
pub(crate) fn pkce() -> (String, String) {
    let verifier = random_url_safe(32);
    let challenge = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
    (verifier, challenge)
}

fn build_auth_url(
    creds: &Credentials,
    state: &str,
    challenge: &str,
    services: &[String],
    redirect_uri: &str,
    login_hint: Option<&str>,
) -> String {
    let mut url = reqwest::Url::parse(AUTH_URL).expect("URL fija");
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("client_id", &creds.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", &scopes_for(services).join(" "))
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
            .append_pair("include_granted_scopes", "true")
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        if let Some(hint) = login_hint {
            query.append_pair("login_hint", hint);
        }
    }
    url.to_string()
}

/// Test hook: where the Google hosts are, so no test reaches the real ones.
#[cfg(test)]
pub(crate) static TEST_BASE: Mutex<Option<String>> = Mutex::new(None);

/// The URL to ask, with Google's hosts replaced by a local server while testing.
pub(crate) fn rewrite(url: &str) -> String {
    #[cfg(test)]
    if let Some(base) = TEST_BASE.lock().ok().and_then(|b| b.clone()) {
        for host in [
            "https://gmail.googleapis.com",
            "https://www.googleapis.com",
            "https://oauth2.googleapis.com",
            "https://accounts.google.com",
        ] {
            if let Some(rest) = url.strip_prefix(host) {
                return format!("{base}{rest}");
            }
        }
    }
    url.to_owned()
}

/// `a=1&b=2`, percent-encoded (reqwest is built here without its `form` and `query` helpers).
pub(crate) fn encode_pairs<K: AsRef<str>, V: AsRef<str>>(pairs: &[(K, V)]) -> String {
    let mut url = reqwest::Url::parse("http://localhost/").expect("URL fija");
    url.query_pairs_mut()
        .extend_pairs(pairs.iter().map(|(k, v)| (k.as_ref(), v.as_ref())));
    url.query().unwrap_or_default().to_owned()
}

/// `url` with `pairs` added to its query string.
fn with_query(url: &str, pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        return url.to_owned();
    }
    match reqwest::Url::parse(url) {
        Ok(mut parsed) => {
            parsed
                .query_pairs_mut()
                .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
            parsed.to_string()
        }
        Err(_) => url.to_owned(),
    }
}

fn http() -> Result<reqwest::Client, GoogleError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| GoogleError::Other("no se pudo crear el cliente HTTP".into()))
}

async fn token_request(
    creds: &Credentials,
    mut params: Vec<(&str, String)>,
) -> Result<Value, GoogleError> {
    params.push(("client_id", creds.client_id.clone()));
    params.push(("client_secret", creds.client_secret.clone()));
    let response = http()?
        .post(rewrite(TOKEN_URL))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(encode_pairs(&params))
        .send()
        .await
        .map_err(|_| GoogleError::Other("No se pudo contactar con Google.".into()))?;
    let ok = response.status().is_success();
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !ok {
        return Err(GoogleError::OAuth {
            code: body["error"]
                .as_str()
                .map_or_else(|| status.to_string(), str::to_owned),
            description: body["error_description"].as_str().map(str::to_owned),
        });
    }
    Ok(body)
}

/// The account in the `id_token`. It comes straight from Google over TLS in the code exchange, so its
/// signature is not checked again.
fn parse_id_token(id_token: Option<&str>) -> (Option<String>, Option<String>, bool) {
    let Some(claims) = id_token
        .and_then(|t| t.split('.').nth(1))
        .and_then(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        return (None, None, false);
    };
    (
        claims["email"].as_str().map(str::to_lowercase),
        claims["sub"].as_str().map(str::to_owned),
        claims["email_verified"] == true || claims["email_verified"] == "true",
    )
}

async fn exchange_code(
    creds: &Credentials,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<Tokens, GoogleError> {
    let t = token_request(
        creds,
        vec![
            ("grant_type", "authorization_code".into()),
            ("code", code.into()),
            ("code_verifier", verifier.into()),
            ("redirect_uri", redirect_uri.into()),
        ],
    )
    .await?;
    let (email, sub, email_verified) = parse_id_token(t["id_token"].as_str());
    Ok(Tokens {
        access_token: t["access_token"].as_str().unwrap_or_default().to_owned(),
        refresh_token: t["refresh_token"].as_str().map(str::to_owned),
        expires_at: now_ms() + t["expires_in"].as_u64().unwrap_or(3600) * 1000,
        scopes: t["scope"]
            .as_str()
            .unwrap_or_default()
            .split(' ')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        email,
        sub,
        email_verified,
    })
}

/// Renew, keeping the refresh token (Google does not send it again) and the scopes granted before.
async fn refresh_tokens(creds: &Credentials, previous: &Tokens) -> Result<Tokens, GoogleError> {
    let Some(refresh) = &previous.refresh_token else {
        return Err(GoogleError::OAuth {
            code: "invalid_grant".into(),
            description: Some("No hay refresh token guardado.".into()),
        });
    };
    let t = token_request(
        creds,
        vec![
            ("grant_type", "refresh_token".into()),
            ("refresh_token", refresh.clone()),
        ],
    )
    .await?;
    let scopes = t["scope"]
        .as_str()
        .map(|s| {
            s.split(' ')
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| previous.scopes.clone());
    Ok(Tokens {
        access_token: t["access_token"].as_str().unwrap_or_default().to_owned(),
        refresh_token: t["refresh_token"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| previous.refresh_token.clone()),
        expires_at: now_ms() + t["expires_in"].as_u64().unwrap_or(3600) * 1000,
        scopes,
        ..previous.clone()
    })
}

async fn revoke(token: &str) {
    if let Ok(client) = http() {
        let _ = client
            .post(rewrite(REVOKE_URL))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_pairs(&[("token", token)]))
            .send()
            .await;
    }
}

// ─── Authenticated calls ─────────────────────────────────────────────────────

/// One renewal at a time: two calls that find the token expired must not both refresh it.
fn renewal_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn renew(app: &App, user: &str, seen: &Tokens) -> Result<Tokens, GoogleError> {
    let creds = credentials().ok_or(GoogleError::NotConfigured)?;
    let _guard = renewal_lock().lock().await;
    // Someone else may have renewed while this call waited.
    if let Some(stored) = load_tokens(app, user)
        && stored.access_token != seen.access_token
        && stored.expires_at > now_ms() + SKEW_MS
    {
        return Ok(stored);
    }
    match refresh_tokens(&creds, seen).await {
        Ok(next) => {
            save_tokens(app, user, &next).map_err(|e| GoogleError::Other(e.to_string()))?;
            Ok(next)
        }
        // `invalid_grant`: the refresh token was revoked or expired; the connection is gone.
        Err(GoogleError::OAuth { code, .. }) if code == "invalid_grant" => {
            let _ = delete_tokens(app, user);
            Err(GoogleError::NotConnected(
                "La conexión con Google caducó o fue revocada. Hay que volver a conectar la cuenta.".into(),
            ))
        }
        Err(error) => Err(error),
    }
}

async fn get_tokens(app: &App, user: &str, service: &str) -> Result<Tokens, GoogleError> {
    credentials().ok_or(GoogleError::NotConfigured)?;
    let stored = load_tokens(app, user).ok_or_else(not_connected)?;
    if !services_covered(&stored.scopes).contains(&service) {
        return Err(GoogleError::Scope(service.to_owned()));
    }
    if stored.expires_at.saturating_sub(now_ms()) < SKEW_MS {
        return renew(app, user, &stored).await;
    }
    Ok(stored)
}

/// The body of a call: nothing, JSON, or bytes with their own content type (Drive uploads).
pub(crate) enum Body {
    None,
    Json(Value),
    Raw {
        content_type: String,
        bytes: Vec<u8>,
    },
}

/// A call to a Google API as this person. Renews the token before it expires, once on a 401, and backs off a
/// little on 429 and 5xx.
pub(crate) async fn fetch(
    app: &App,
    user: &str,
    service: &str,
    method: &str,
    url: &str,
    query: &[(&str, String)],
    body: Body,
) -> Result<reqwest::Response, GoogleError> {
    let client = http()?;
    let method = reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|_| GoogleError::Other("método inválido".into()))?;
    let mut tokens = get_tokens(app, user, service).await?;
    let mut refreshed_on_401 = false;
    let mut attempt = 0u32;
    loop {
        let mut request = client
            .request(method.clone(), with_query(&rewrite(url), query))
            .bearer_auth(&tokens.access_token);
        request = match &body {
            Body::None => request,
            Body::Json(value) => request.json(value),
            Body::Raw {
                content_type,
                bytes,
            } => request
                .header("Content-Type", content_type)
                .body(bytes.clone()),
        };
        let response = request
            .send()
            .await
            .map_err(|_| GoogleError::Other("No se pudo contactar con Google.".into()))?;
        let status = response.status().as_u16();
        if status == 401 && !refreshed_on_401 {
            refreshed_on_401 = true;
            tokens = renew(app, user, &tokens).await?;
            continue;
        }
        if (status == 429 || status >= 500) && attempt < 2 {
            tokio::time::sleep(Duration::from_millis(retry_delay_ms() * 2u64.pow(attempt))).await;
            attempt += 1;
            continue;
        }
        return Ok(response);
    }
}

fn retry_delay_ms() -> u64 {
    if cfg!(test) { 1 } else { 400 }
}

/// `fetch` plus the JSON answer, with a readable error. A 204 is `null`.
pub(crate) async fn json(
    app: &App,
    user: &str,
    service: &str,
    method: &str,
    url: &str,
    query: &[(&str, String)],
    body: Body,
) -> Result<Value, GoogleError> {
    let response = fetch(app, user, service, method, url, query, body).await?;
    let status = response.status();
    if status.as_u16() == 204 {
        return Ok(Value::Null);
    }
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| text.chars().take(300).collect());
        return Err(GoogleError::Api(status.as_u16(), message));
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text)
        .map_err(|_| GoogleError::Other("Google devolvió una respuesta que no es JSON.".into()))
}

// ─── Flow state: states and tickets (in memory, short-lived) ───────

#[derive(Clone)]
struct OAuthState {
    #[allow(dead_code)]
    purpose: &'static str,
    user: Option<String>,
    verifier: String,
    redirect_uri: String,
    ticket: Option<String>,
    expires_at: u64,
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Ticket {
    Pending,
    Done { purpose: &'static str },
    Failed(String),
}

#[derive(Default)]
struct Host {
    states: HashMap<String, OAuthState>,
    tickets: HashMap<String, (Ticket, u64)>,
}

fn host() -> &'static Mutex<Host> {
    static HOST: OnceLock<Mutex<Host>> = OnceLock::new();
    HOST.get_or_init(|| Mutex::new(Host::default()))
}

fn sweep(host: &mut Host) {
    let now = now_ms();
    host.states.retain(|_, s| s.expires_at > now);
    host.tickets.retain(|_, (_, exp)| *exp > now);
}

fn save_state(state: &str, data: OAuthState) {
    if let Ok(mut h) = host().lock() {
        sweep(&mut h);
        h.states.insert(state.to_owned(), data);
    }
}

/// One use: the `state` is consumed when read.
fn take_state(state: Option<&str>) -> Option<OAuthState> {
    let mut h = host().lock().ok()?;
    let found = h.states.remove(state?)?;
    (found.expires_at > now_ms()).then_some(found)
}

pub(crate) fn create_ticket() -> String {
    let id = random_url_safe(32);
    if let Ok(mut h) = host().lock() {
        sweep(&mut h);
        h.tickets
            .insert(id.clone(), (Ticket::Pending, now_ms() + STATE_TTL_MS));
    }
    id
}

pub(crate) fn resolve_ticket(id: &str, result: Ticket) {
    if let Ok(mut h) = host().lock()
        && let Some(entry) = h.tickets.get_mut(id)
    {
        entry.0 = result;
    }
}

/// The state of a ticket; a final result is handed over once.
pub(crate) fn poll_ticket(id: Option<&str>) -> Ticket {
    let expired = || Ticket::Failed("expired".into());
    let (Some(id), Ok(mut h)) = (id, host().lock()) else {
        return expired();
    };
    let Some((result, expires)) = h.tickets.get(id).cloned() else {
        return expired();
    };
    if expires <= now_ms() {
        h.tickets.remove(id);
        return expired();
    }
    if result != Ticket::Pending {
        h.tickets.remove(id);
    }
    result
}

// ─── Redirect URI ────────────────────────────────────────────────────────────

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let name = host
        .rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map_or(host, |(n, _)| n);
    matches!(name, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// The redirect URI for this request. On loopback the port changes (18790 or a free one), so it comes from the
/// real `Host`; a Desktop-type OAuth client accepts that without registering it. `GOOGLE_REDIRECT_URI` forces one.
pub(crate) fn redirect_uri(host: &str) -> String {
    if let Ok(forced) = std::env::var("GOOGLE_REDIRECT_URI")
        && !forced.trim().is_empty()
    {
        return forced.trim().to_owned();
    }
    let scheme = if is_loopback_host(host) {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{host}{CALLBACK_PATH}")
}

// ─── Users ───────────────────────────────────────────────────────────────────

fn owner(app: &App) -> Result<(String, hivedb_core::DocEntry), GoogleError> {
    let id = app
        .owner_id()
        .map_err(|e| GoogleError::Other(e.to_string()))?;
    let row = app
        .db
        .col_get("users", &id)
        .map_err(|e| GoogleError::Other(e.to_string()))?
        .ok_or_else(|| GoogleError::Other("Primero completa tu perfil en Hive.".into()))?;
    Ok((id, row))
}

// ─── Capabilities: the tools follow the connection ───────────────────────────

/// Align the Google tool rows (the list in the tools settings) with what is connected: active while their
/// service is, inactive otherwise. Rows that are missing are created. Never touches anything else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SyncReason {
    Connect,
    Disconnect,
    Boot,
    Seed,
}

/// Agent of each service (the catalog specialists of `seed.rs`).
pub(crate) const AGENT_BY_SERVICE: [(&str, &str); 3] = [
    ("gmail", "google_mail_agent"),
    ("calendar", "google_calendar_agent"),
    ("drive", "google_drive_agent"),
];

/// The service whose specialist is `agent_id`, if it is one of the Google ones.
pub(crate) fn service_of_agent(agent_id: &str) -> Option<&'static str> {
    AGENT_BY_SERVICE
        .iter()
        .find(|(_, a)| *a == agent_id)
        .map(|(s, _)| *s)
}

/// Aligns the tool rows and the specialists' rows with the real connection (`syncGoogleCapabilities` in the TS core).
///  * `Connect`: turns on what is connected and off the rest.
///  * `Boot` / `Seed`: only turns off what is not connected, so a person's manual switch-off of something connected is
///    respected. Exception, once: the first time an existing connection is seen (before the specialists were born
///    off), its specialists and tools are turned on.
pub(crate) fn sync_capabilities(app: &App, user: &str, reason: SyncReason) {
    // The seed runs before the credentials are known: without them nothing can be said to be connected.
    if reason == SyncReason::Seed && !configured() {
        return;
    }
    let connected = connected_services(app, user);
    let initialized = app
        .db
        .col_get("system_settings", "google_capabilities")
        .ok()
        .flatten()
        .is_some_and(|r| r.doc["initialized"] == true);
    let adopt = !initialized
        && !connected.is_empty()
        && matches!(reason, SyncReason::Boot | SyncReason::Seed);
    let enable = reason == SyncReason::Connect || adopt;
    let put = |collection: &str, id: &str, doc: &Value, version: u64| {
        let _ = app.db.col_put(
            collection,
            id,
            doc,
            hivedb_core::PutOptions {
                expected_version: Some(version),
            },
        );
    };
    for (name, service) in tools::NAMES {
        let on = connected.contains(&service);
        let row = app.db.col_get("tools", name).ok().flatten();
        let doc = match &row {
            Some(row) => {
                let wanted = if on {
                    enable || row.doc["active"] == true
                } else {
                    false
                };
                let mut doc = row.doc.clone();
                if doc["active"] == wanted && doc["enabled"] == wanted {
                    continue;
                }
                doc["active"] = json!(wanted);
                doc["enabled"] = json!(wanted);
                doc["updated_at"] = json!(now_ms());
                doc
            }
            None => {
                json!({"id":name,"name":name,"category":"google","description":tools::describe(name),
                "enabled":on,"active":on,"created_at":now_ms(),"updated_at":now_ms()})
            }
        };
        put("tools", name, &doc, row.map_or(0, |r| r.version));
    }
    for (service, agent) in AGENT_BY_SERVICE {
        let Some(row) = app.db.col_get("agents", agent).ok().flatten() else {
            continue;
        };
        let on = connected.contains(&service);
        let wanted = if on {
            enable || row.doc["enabled"] == true
        } else {
            false
        };
        if row.doc["enabled"] == wanted {
            continue;
        }
        let mut doc = row.doc.clone();
        doc["enabled"] = json!(wanted);
        doc["updated_at"] = json!(now_ms());
        put("agents", agent, &doc, row.version);
    }
    if enable && !connected.is_empty() && !initialized {
        let version = app
            .db
            .col_get("system_settings", "google_capabilities")
            .ok()
            .flatten()
            .map_or(0, |r| r.version);
        put(
            "system_settings",
            "google_capabilities",
            &json!({"initialized":true}),
            version,
        );
    }
}

// ─── HTTP: routes ────────────────────────────────────────────────────────────

pub(crate) fn closing_page(ok: bool, error: Option<&str>) -> Value {
    let detail = match (ok, error) {
        (true, _) => "Puedes cerrar esta pestaña.",
        (_, Some("denied")) => "Cancelaste la autorización en Google.",
        (_, Some("invalid_state")) => "La solicitud caducó. Vuelve a intentarlo desde Hive.",
        (_, Some("exchange_failed")) => {
            "Google rechazó la autorización. Vuelve a intentarlo desde Hive."
        }
        (_, Some("unverified_email")) => "La cuenta de Google no tiene el correo verificado.",
        (_, Some("other_account")) => "Ya hay otra cuenta de Google vinculada a este Hive.",
        (_, Some("no_user")) => "Primero completa tu perfil en Hive.",
        (_, Some("not_configured")) => "Google no está configurado en este servidor.",
        _ => "Vuelve a intentarlo desde Hive.",
    };
    let (icon, title) = if ok {
        ("🐝", "Listo, ya puedes volver a Hive")
    } else {
        ("⚠️", "No se pudo completar")
    };
    html_reply(&format!(
        "<!doctype html><html lang=\"es\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Hive</title>\
<body style=\"font-family:system-ui,sans-serif;background:#0b0b0f;color:#eee;display:flex;min-height:100vh;align-items:center;justify-content:center;margin:0\">\
<main style=\"text-align:center;padding:2rem\"><div style=\"font-size:3rem\">{icon}</div><h1 style=\"font-size:1.25rem\">{title}</h1><p style=\"color:#aaa\">{detail}</p></main></body></html>"
    ))
}

const HTML: &str = "$html";

/// A route reply that is a web page (the callback's closing page). See `server::respond`.
pub(crate) fn html_reply(page: &str) -> Value {
    json!({HTML: page})
}

/// The page inside a [`html_reply`], if `value` is one.
pub(crate) fn decode_html(value: &Value) -> Option<&str> {
    value.get(HTML)?.as_str()
}

fn not_configured() -> (u16, Value) {
    (
        503,
        json!({"error":"Google no está configurado en este servidor (faltan GOOGLE_CLIENT_ID y GOOGLE_CLIENT_SECRET)."}),
    )
}

/// The fields `GET /api/auth/status` adds about Google.
pub(crate) fn auth_fields(app: &App) -> Value {
    let user = app
        .owner_id()
        .ok()
        .and_then(|id| app.db.col_get("users", &id).ok().flatten());
    let doc = user.as_ref().map(|u| &u.doc);
    let has_password =
        doc.is_some_and(|d| d["password_hash"].as_str().is_some_and(|s| !s.is_empty()));
    json!({"hasPassword":has_password,"googleConfigured":configured()})
}

/// Routes that need a session (administrator): `status`, `connect`, `disconnect`.
pub(crate) fn route(
    app: &App,
    host: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> crate::Result<Option<(u16, Value)>> {
    Ok(Some(match (method, path) {
        ("GET", "/api/google/status") => (200, status(app, host)),
        ("POST", "/api/google/connect") => connect(app, host, body)?,
        ("POST", "/api/google/disconnect") => disconnect(app)?,
        _ => return Ok(None),
    }))
}

fn status(app: &App, host: &str) -> Value {
    let Some(creds) = credentials() else {
        return json!({"configured":false});
    };
    let user = app.owner_id().ok();
    let row = user
        .as_ref()
        .and_then(|id| app.db.col_get("users", id).ok().flatten());
    let tokens = user.as_ref().and_then(|id| load_tokens(app, id));
    let agents: serde_json::Map<String, Value> = [
        ("gmail", "google_mail_agent"),
        ("calendar", "google_calendar_agent"),
        ("drive", "google_drive_agent"),
    ]
    .into_iter()
    .map(|(service, id)| {
        let agent = app.db.col_get("agents", id).ok().flatten();
        let name = agent
            .as_ref()
            .and_then(|a| a.doc["name"].as_str())
            .unwrap_or(id)
            .to_owned();
        (
            service.to_owned(),
            json!({"id":id,"name":name,"enabled":agent.is_some_and(|a| a.doc["enabled"] == true)}),
        )
    })
    .collect();
    json!({"configured":true,"redirectUri":redirect_uri(host),"agents":agents,
        "availableServices":creds.services,
        "linked":row.as_ref().is_some_and(|r| r.doc["google_sub"].as_str().is_some_and(|s| !s.is_empty())),
        "email":row.as_ref().and_then(|r| r.doc["google_email"].as_str()),
        "connected":tokens.is_some(),"hasRefreshToken":tokens.as_ref().is_some_and(|t| t.refresh_token.is_some()),
        "services":tokens.as_ref().map(|t| services_covered(&t.scopes)).unwrap_or_default(),
        // Here the connection gives the tools to the coordinator directly (specialists only answer text).
        "tools":"coordinator"})
}

/// `POST /api/google/connect` `{services?, external?}` → `{url, ticket?}`: the app opens `url` in the system
/// browser and, with `external`, polls `ticket`.
fn connect(app: &App, host: &str, body: &[u8]) -> crate::Result<(u16, Value)> {
    let Some(creds) = credentials() else {
        return Ok(not_configured());
    };
    let Ok((user, row)) = owner(app) else {
        return Ok((409, json!({"error":"No hay un usuario configurado."})));
    };
    let doc: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let services: Vec<String> = doc["services"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<String>>()
        })
        .unwrap_or_else(|| creds.services.iter().map(|s| (*s).to_owned()).collect())
        .into_iter()
        .filter(|s| creds.services.contains(&s.as_str()))
        .collect();
    let external = doc["external"] == true;
    if external && !is_loopback_host(host) {
        return Ok((
            403,
            json!({"error":"Solo disponible en la app de escritorio."}),
        ));
    }
    let (verifier, challenge) = pkce();
    let state = random_url_safe(24);
    let redirect = redirect_uri(host);
    let ticket = external.then(create_ticket);
    save_state(
        &state,
        OAuthState {
            purpose: "connect",
            user: Some(user),
            verifier,
            redirect_uri: redirect.clone(),
            ticket: ticket.clone(),
            expires_at: now_ms() + STATE_TTL_MS,
        },
    );
    let hint = row.doc["google_email"]
        .as_str()
        .or_else(|| row.doc["email"].as_str());
    let url = build_auth_url(&creds, &state, &challenge, &services, &redirect, hint);
    Ok((200, json!({"url":url,"ticket":ticket})))
}

fn disconnect(app: &App) -> crate::Result<(u16, Value)> {
    if !configured() {
        return Ok(not_configured());
    }
    let user = app.owner_id()?;
    if let Some(tokens) = load_tokens(app, &user) {
        let token = tokens.refresh_token.clone().unwrap_or(tokens.access_token);
        let _ = crate::integrations::blocking(async move {
            revoke(&token).await;
            Ok(())
        });
    }
    delete_tokens(app, &user)?;
    sync_capabilities(app, &user, SyncReason::Disconnect);
    Ok((200, json!({"ok":true})))
}

/// Routes anyone can reach (the browser comes back to them, or the app polls them) and so run before
/// authentication: the callback, the ticket and `start-external`.
pub(crate) fn is_public(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("GET", CALLBACK_PATH) | ("GET", "/api/google/ticket")
    )
}

pub(crate) async fn public(
    app: &App,
    _host: &str,
    method: &str,
    path: &str,
    query: &HashMap<String, String>,
    _body: &[u8],
) -> (u16, Value) {
    match (method, path) {
        ("GET", CALLBACK_PATH) => callback(app, query).await,
        ("GET", "/api/google/ticket") => ticket_route(app, query),
        _ => (404, json!({"error":"No encontrado"})),
    }
}

/// `GET /api/google/ticket?id=…`: what the app polls. The ticket is a 256-bit secret.
fn ticket_route(_app: &App, query: &HashMap<String, String>) -> (u16, Value) {
    (
        200,
        match poll_ticket(query.get("id").map(String::as_str)) {
            Ticket::Pending => json!({"status":"pending"}),
            Ticket::Done { purpose } => json!({"status":"done","purpose":purpose}),
            Ticket::Failed(error) => json!({"status":"error","error":error}),
        },
    )
}

/// `GET /api/google/oauth/callback` (public; Google calls it through the browser).
async fn callback(app: &App, query: &HashMap<String, String>) -> (u16, Value) {
    let state = take_state(query.get("state").map(String::as_str));
    let ticket = state.as_ref().and_then(|s| s.ticket.clone());
    let finish = |result: Result<&'static str, &'static str>| -> (u16, Value) {
        match result {
            Ok(purpose) => {
                if let Some(ticket) = &ticket {
                    resolve_ticket(ticket, Ticket::Done { purpose });
                }
                (200, closing_page(true, None))
            }
            Err(error) => {
                if let Some(ticket) = &ticket {
                    resolve_ticket(ticket, Ticket::Failed(error.to_owned()));
                }
                (200, closing_page(false, Some(error)))
            }
        }
    };
    let Some(creds) = credentials() else {
        return finish(Err("not_configured"));
    };
    let Some(state) = state else {
        return finish(Err("invalid_state"));
    };
    if query.contains_key("error") {
        return finish(Err("denied"));
    }
    let Some(code) = query.get("code") else {
        return finish(Err("denied"));
    };
    let mut tokens = match exchange_code(&creds, code, &state.verifier, &state.redirect_uri).await {
        Ok(tokens) => tokens,
        Err(_) => return finish(Err("exchange_failed")),
    };
    let (Some(sub), Some(email), true) = (
        tokens.sub.clone(),
        tokens.email.clone(),
        tokens.email_verified,
    ) else {
        return finish(Err("unverified_email"));
    };
    let Ok((user_id, row)) = owner(app) else {
        return finish(Err("no_user"));
    };
    let linked = row.doc["google_sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    // connect: the session that asked must be the owner, and an account already linked is the only one that reconnects.
    if state.user.as_deref() != Some(user_id.as_str()) {
        return finish(Err("invalid_state"));
    }
    if linked.as_deref().is_some_and(|l| l != sub) {
        return finish(Err("other_account"));
    }
    if tokens.refresh_token.is_none() {
        tokens.refresh_token = load_tokens(app, &user_id).and_then(|t| t.refresh_token);
    }
    if save_tokens(app, &user_id, &tokens).is_err() {
        return finish(Err("exchange_failed"));
    }
    let mut doc = row.doc.clone();
    if doc["email"].as_str().is_none_or(str::is_empty) && email.contains('@') {
        doc["email"] = json!(email);
    }
    doc["google_sub"] = json!(sub);
    doc["google_email"] = json!(email);
    if app
        .db
        .col_put(
            "users",
            &user_id,
            &doc,
            hivedb_core::PutOptions {
                expected_version: Some(row.version),
            },
        )
        .is_err()
    {
        return finish(Err("exchange_failed"));
    }
    sync_capabilities(app, &user_id, SyncReason::Connect);
    // Linking Google never turns on sign-in (only a password does), so there is no login to hand over.
    finish(Ok("connect"))
}

#[cfg(test)]
mod tests;
