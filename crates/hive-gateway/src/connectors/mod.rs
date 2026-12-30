//! Conectores: servidores MCP remotos con OAuth 2.1 (descubrimiento, registro dinámico de cliente
//! y PKCE) más los tres servicios nativos de Google, que se muestran en el mismo catálogo.
//!
//! * **Secretos.** El registro del cliente y los tokens van al almacén de secretos cifrado de HiveDB
//!   (`mcp-oauth:<servidor>:client|tokens`), nunca en `headers` ni en claro. El verificador PKCE
//!   vive solo en memoria durante el flujo.
//! * **Habilitado al terminar.** La fila de `mcpServers` se crea con `enabled:false`; solo al
//!   completar la autorización se habilita, para que el supervisor MCP no compita con el flujo.
//! * **Puerto cambiante.** El `redirect_uri` sale del `Host` de la solicitud. Si el cliente DCR
//!   registrado antes usó otro (el puerto cambia entre arranques, p. ej. 18795 en Rune), se descarta
//!   y se registra uno nuevo.
//! * **Coordinador.** Las tools de los conectores no van en su lista inicial (son decenas por
//!   servicio): las descubre con `connector_search` y las ejecuta con `connector_call`.
//! * **Confirmación.** Ver [`gate`]: «writes» (por defecto), «always» o «never».
pub mod catalog;
#[cfg(test)]
mod tests;

use crate::{
    Result,
    config::{self, App},
    google::{self, Ticket},
    integrations,
};
use catalog::{Connector, Kind};
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

pub(crate) const CALLBACK_PATH: &str = "/api/connectors/oauth/callback";
const FLOW_TTL_MS: u64 = 10 * 60_000;
/// Se renueva el token cuando le queda menos que esto.
const SKEW_MS: u64 = 60_000;
pub(crate) const SEARCH_TOOL: &str = "connector_search";
pub(crate) const CALL_TOOL: &str = "connector_call";

fn secret_name(server: &str, part: &str) -> String {
    format!("mcp-oauth:{server}:{part}")
}
fn load(app: &App, server: &str, part: &str) -> Option<Value> {
    let raw = config::secret(&app.db, &app.home, &secret_name(server, part)).ok()??;
    serde_json::from_str(&raw).ok()
}
fn save(app: &App, server: &str, part: &str, value: &Value) -> Result<()> {
    config::store_secret(app, &secret_name(server, part), &value.to_string())
}
fn forget(app: &App, server: &str) {
    for part in ["client", "tokens"] {
        let _ = app.db.col_delete("secrets", &secret_name(server, part));
    }
}
pub(crate) fn has_tokens(app: &App, server: &str) -> bool {
    load(app, server, "tokens").is_some_and(|t| t["accessToken"].as_str().is_some())
}
/// Cabecera `Authorization` del servidor, si hay tokens guardados.
pub(crate) fn bearer(app: &App, server: &str) -> Option<String> {
    load(app, server, "tokens")?["accessToken"]
        .as_str()
        .map(|t| format!("Bearer {t}"))
}

// ─── Estado efímero del flujo ────────────────────────────────────────────────

#[derive(Clone)]
struct Flow {
    server: String,
    origin: String,
    redirect_uri: String,
    verifier: String,
    token_endpoint: String,
    client_id: String,
    resource: String,
    ticket: Option<String>,
    expires_at: u64,
}
fn flows() -> &'static Mutex<HashMap<String, Flow>> {
    static FLOWS: OnceLock<Mutex<HashMap<String, Flow>>> = OnceLock::new();
    FLOWS.get_or_init(Default::default)
}
fn take_flow(state: Option<&str>) -> Option<Flow> {
    let mut all = flows().lock().ok()?;
    let now = google::now_ms();
    all.retain(|_, f| f.expires_at > now);
    all.remove(state?)
}

// ─── Redirect ────────────────────────────────────────────────────────────────

fn origin_for(host: &str) -> String {
    if let Ok(public) = std::env::var("HIVE_PUBLIC_URL")
        && !public.trim().is_empty()
    {
        return public.trim().trim_end_matches('/').to_owned();
    }
    let scheme = if google::is_loopback_host(host) {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{host}")
}
pub(crate) fn redirect_uri(host: &str) -> String {
    format!("{}{CALLBACK_PATH}", origin_for(host))
}

// ─── Fila del servidor ───────────────────────────────────────────────────────

fn row(app: &App, id: &str) -> Option<Value> {
    app.db
        .col_get("mcpServers", id)
        .ok()
        .flatten()
        .map(|e| e.doc)
}
fn put_row(app: &App, doc: &Value) -> Result<()> {
    let id = config::string(doc, "id")?;
    app.db
        .col_put("mcpServers", id, doc, PutOptions::default())?;
    Ok(())
}
fn patch_row(app: &App, id: &str, fields: Value) -> Result<()> {
    let mut doc = row(app, id).ok_or("Conector no conectado")?;
    for (k, v) in fields.as_object().into_iter().flatten() {
        doc[k] = v.clone();
    }
    put_row(app, &doc)
}
fn default_confirm(def: &Connector) -> &'static str {
    def.default_confirm.unwrap_or("writes")
}
/// Crea la fila apagada (`enabled:false`) hasta terminar la autorización.
fn ensure_row(app: &App, def: &Connector) -> Result<Value> {
    if let Some(existing) = row(app, def.id) {
        return Ok(existing);
    }
    let doc = json!({"id":def.id,"name":def.id,"transport":"http","command":null,"args":null,
        "url":def.url,"enabled":false,"active":false,"builtin":false,"status":"needs_auth",
        "tools_count":0,"auth":"oauth","connector_id":def.id,"confirm_mode":default_confirm(def)});
    put_row(app, &doc)?;
    Ok(doc)
}

// ─── Listado ─────────────────────────────────────────────────────────────────

fn read_only(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"] == true
}
fn live_tools(app: &App, server: &str) -> Vec<Value> {
    app.mcp
        .catalog()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["server"] == server)
        .cloned()
        .collect()
}
fn live_state(app: &App, server: &str) -> Option<(String, Option<String>)> {
    app.mcp.status().as_array()?.iter().find_map(|r| {
        (r["name"] == server).then(|| {
            (
                r["state"].as_str().unwrap_or_default().to_owned(),
                r["error"].as_str().map(str::to_owned),
            )
        })
    })
}

fn view(app: &App, user: &str, def: &Connector) -> Value {
    let mut v = json!({"id":def.id,"name":def.name,"description":def.description,
        "category":def.category,"kind":def.kind.wire(),"homepage":def.homepage});
    if def.kind == Kind::Nativo {
        let available = google::configured();
        let connected = def
            .google_service
            .is_some_and(|s| google::connected_services(app, user).contains(&s));
        v["status"] = json!(if connected {
            "connected"
        } else {
            "disconnected"
        });
        v["toolsCount"] = json!(0);
        v["tools"] = json!([]);
        v["confirmMode"] = json!("writes");
        v["googleService"] = json!(def.google_service);
        v["available"] = json!(available);
        return v;
    }
    let Some(doc) = row(app, def.id) else {
        // Sin conectar, la tarjeta ya muestra el modo con el que se conectaría.
        v["status"] = json!("disconnected");
        v["toolsCount"] = json!(0);
        v["tools"] = json!([]);
        v["confirmMode"] = json!(default_confirm(def));
        return v;
    };
    let tokens = has_tokens(app, def.id);
    let live = live_state(app, def.id);
    let mut error = None;
    let status = match live.as_ref().map(|(s, _)| s.as_str()) {
        _ if !tokens => "needs_auth",
        Some("connected") => "connected",
        Some("failed" | "closed") => {
            error = live
                .as_ref()
                .and_then(|(_, e)| e.clone())
                .or(Some("desconectado".into()));
            "error"
        }
        _ if doc["enabled"] == true => "connected",
        _ => "disconnected",
    };
    let tools: Vec<Value> = live_tools(app, def.id)
        .iter()
        .map(|t| json!({"name":t["tool"],"description":t["description"].as_str().unwrap_or_default(),"readOnly":read_only(t)}))
        .collect();
    v["status"] = json!(status);
    if let Some(e) = error {
        v["error"] = json!(e);
    }
    v["toolsCount"] = json!(if tools.is_empty() {
        doc["tools_count"].as_u64().unwrap_or(0)
    } else {
        tools.len() as u64
    });
    v["tools"] = json!(tools);
    v["confirmMode"] = json!(doc["confirm_mode"].as_str().unwrap_or("writes"));
    v
}

pub(crate) fn list(app: &App, user: &str) -> Value {
    json!({"connectors":catalog::CONNECTORS.iter().map(|c| view(app, user, c)).collect::<Vec<_>>()})
}

/// Nombres de los conectores MCP conectados: lo que el coordinador necesita saber que existe.
pub(crate) fn connected_names(app: &App) -> Vec<&'static str> {
    catalog::CONNECTORS
        .iter()
        .filter(|c| c.kind == Kind::McpOauth)
        .filter(|c| row(app, c.id).is_some_and(|r| r["enabled"] == true) && has_tokens(app, c.id))
        .filter(
            |c| !matches!(live_state(app, c.id), Some((s, _)) if s == "failed" || s == "closed"),
        )
        .map(|c| c.name)
        .collect()
}

// ─── Descubrimiento, registro y tokens ───────────────────────────────────────

struct Meta {
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
}

async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client.get(url).send().await.ok()?;
    response.status().is_success().then_some(())?;
    let bytes = integrations::limited(response, 256 * 1024).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// El recurso (RFC 8707) que se pide al autorizar: el que declara el servidor si es del mismo origen y su
/// ruta contiene a la del MCP (Otter, tl;dv y GoCardless declaran la raíz); si no, la URL del MCP.
fn resource_for(mcp_url: &str, declared: Option<&str>) -> String {
    let contains = |declared: &str| {
        let (Ok(a), Ok(b)) = (reqwest::Url::parse(declared), reqwest::Url::parse(mcp_url)) else {
            return false;
        };
        let parent = a.path().trim_end_matches('/');
        a.origin() == b.origin()
            && b.path()
                .strip_prefix(parent)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    declared
        .filter(|d| contains(d))
        .unwrap_or(mcp_url)
        .to_owned()
}

/// RFC 9728 → RFC 8414 (con respaldo a OpenID): de la URL del servidor MCP a los endpoints OAuth.
async fn discover(mcp_url: &str) -> Result<(Meta, String)> {
    let client = integrations::client()?;
    let url = reqwest::Url::parse(mcp_url)?;
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let mut candidates = vec![];
    // El 401 con `WWW-Authenticate: resource_metadata="…"` es la fuente canónica.
    if let Ok(response) = client.get(mcp_url).send().await
        && let Some(header) = response
            .headers()
            .get("www-authenticate")
            .and_then(|h| h.to_str().ok())
        && let Some(rest) = header.split("resource_metadata=\"").nth(1)
        && let Some(found) = rest.split('"').next()
    {
        candidates.push(found.to_owned());
    }
    candidates.push(format!(
        "{origin}/.well-known/oauth-protected-resource{path}"
    ));
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    let mut issuer = origin.clone();
    let mut resource = mcp_url.to_owned();
    for candidate in candidates {
        if let Some(meta) = get_json(&client, &candidate).await {
            resource = resource_for(mcp_url, meta["resource"].as_str());
            if let Some(first) = meta["authorization_servers"][0].as_str() {
                issuer = first.trim_end_matches('/').to_owned();
            }
            break;
        }
    }
    let issuer_url = reqwest::Url::parse(&issuer)?;
    let issuer_path = issuer_url.path().trim_end_matches('/').to_owned();
    let issuer_origin = issuer_url.origin().ascii_serialization();
    for well_known in [
        format!("{issuer_origin}/.well-known/oauth-authorization-server{issuer_path}"),
        format!("{issuer_origin}/.well-known/openid-configuration{issuer_path}"),
        format!("{issuer}/.well-known/openid-configuration"),
    ] {
        if let Some(m) = get_json(&client, &well_known).await
            && let (Some(a), Some(t)) = (
                m["authorization_endpoint"].as_str(),
                m["token_endpoint"].as_str(),
            )
        {
            return Ok((
                Meta {
                    authorization_endpoint: a.to_owned(),
                    token_endpoint: t.to_owned(),
                    registration_endpoint: m["registration_endpoint"].as_str().map(str::to_owned),
                },
                resource,
            ));
        }
    }
    Err("El servidor no publica sus metadatos de autorización OAuth".into())
}

/// Registro dinámico de cliente (RFC 7591): cliente público, la seguridad la da PKCE.
async fn register(endpoint: &str, redirect_uri: &str) -> Result<Value> {
    let response = integrations::client()?
        .post(endpoint)
        .json(&json!({"client_name":"Hive","redirect_uris":[redirect_uri],
            "grant_types":["authorization_code","refresh_token"],"response_types":["code"],
            "token_endpoint_auth_method":"none"}))
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(format!(
            "El servidor rechazó el registro del cliente ({})",
            response.status()
        )
        .into());
    }
    let bytes = integrations::limited(response, 64 * 1024).await?;
    let info: Value = serde_json::from_slice(&bytes)?;
    info["client_id"]
        .as_str()
        .ok_or("El registro no devolvió client_id")?;
    Ok(info)
}

async fn token_request(endpoint: &str, pairs: Vec<(&str, String)>) -> Result<Value> {
    let response = integrations::client()?
        .post(endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(google::encode_pairs(&pairs))
        .send()
        .await?;
    let ok = response.status().is_success();
    let bytes = integrations::limited(response, 256 * 1024).await?;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !ok || body["access_token"].as_str().is_none() {
        return Err(body["error"]
            .as_str()
            .unwrap_or("token_request_failed")
            .into());
    }
    Ok(body)
}

fn tokens_doc(
    t: &Value,
    previous: Option<&Value>,
    endpoint: &str,
    client_id: &str,
    resource: &str,
) -> Value {
    json!({"accessToken":t["access_token"],
        "refreshToken":t["refresh_token"].as_str().or_else(|| previous.and_then(|p| p["refreshToken"].as_str())),
        "expiresAt":google::now_ms() + t["expires_in"].as_u64().unwrap_or(3600) * 1000,
        "tokenEndpoint":endpoint,"clientId":client_id,"resource":resource})
}

/// Renueva los tokens próximos a vencer. Si el refresh token ya no sirve, el conector queda en
/// `needs_auth` (sin tokens) hasta que la persona lo reconecte. Se llama desde el supervisor MCP.
pub(crate) async fn refresh_due(app: &App) {
    for doc in config::docs(&app.db, "mcpServers").unwrap_or_default() {
        let (Some(id), true) = (doc["id"].as_str(), doc["auth"] == "oauth") else {
            continue;
        };
        let Some(tokens) = load(app, id, "tokens") else {
            continue;
        };
        if tokens["expiresAt"].as_u64().unwrap_or(0) > google::now_ms() + SKEW_MS {
            continue;
        }
        let (Some(refresh), Some(endpoint), Some(client)) = (
            tokens["refreshToken"].as_str(),
            tokens["tokenEndpoint"].as_str(),
            tokens["clientId"].as_str(),
        ) else {
            continue;
        };
        let resource = tokens["resource"].as_str().unwrap_or_default();
        let result = token_request(
            endpoint,
            vec![
                ("grant_type", "refresh_token".into()),
                ("refresh_token", refresh.into()),
                ("client_id", client.into()),
                ("resource", resource.into()),
            ],
        )
        .await;
        match result {
            Ok(t) => {
                let _ = save(
                    app,
                    id,
                    "tokens",
                    &tokens_doc(&t, Some(&tokens), endpoint, client, resource),
                );
            }
            Err(e) if e.to_string() == "invalid_grant" => {
                let _ = app.db.col_delete("secrets", &secret_name(id, "tokens"));
                let _ = patch_row(app, id, json!({"status":"needs_auth"}));
            }
            Err(_) => {}
        }
    }
}

// ─── Conectar / callback / desconectar ───────────────────────────────────────

fn fail(status: u16, message: &str) -> (u16, Value) {
    (status, json!({"error":message}))
}

fn connect(app: &App, host: &str, id: &str, body: &[u8]) -> Result<(u16, Value)> {
    let Some(def) = catalog::get(id).filter(|c| c.kind == Kind::McpOauth) else {
        return Ok(fail(404, "Conector no encontrado"));
    };
    let external = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null)["external"] == true;
    if external && !google::is_loopback_host(host) {
        return Ok(fail(403, "Solo disponible en la app de escritorio."));
    }
    let doc = ensure_row(app, def)?;
    let redirect = redirect_uri(host);
    // Si el cliente registrado usó otra dirección de retorno, el proveedor rechazaría la nueva.
    if let Some(client) = load(app, id, "client")
        && !client["redirect_uris"]
            .as_array()
            .is_some_and(|l| l.iter().any(|u| u == redirect.as_str()))
    {
        let _ = app.db.col_delete("secrets", &secret_name(id, "client"));
    }
    let url = doc["url"]
        .as_str()
        .or(def.url)
        .ok_or("El conector no tiene URL")?
        .to_owned();
    let redirect2 = redirect.clone();
    let stored = load(app, id, "client");
    let discovered = integrations::blocking(async move {
        let (meta, resource) = discover(&url).await?;
        let client = match stored {
            Some(c) => c,
            None => {
                let endpoint = meta
                    .registration_endpoint
                    .as_deref()
                    .ok_or("El servidor no admite registro dinámico de clientes")?;
                register(endpoint, &redirect2).await?
            }
        };
        Ok((meta, resource, client))
    });
    let (meta, resource, client) = match discovered {
        Ok(found) => found,
        Err(e) => {
            return Ok(fail(
                502,
                &format!("No se pudo iniciar la autorización de {}: {e}", def.name),
            ));
        }
    };
    save(app, id, "client", &client)?;
    let client_id = client["client_id"].as_str().unwrap_or_default().to_owned();
    let (verifier, challenge) = google::pkce();
    let state = google::random_url_safe(24);
    let mut auth = reqwest::Url::parse(&meta.authorization_endpoint)?;
    auth.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("resource", &resource);
    let ticket = external.then(google::create_ticket);
    let mut all = flows().lock().map_err(|_| "Flujos bloqueados")?;
    let now = google::now_ms();
    all.retain(|_, f| f.expires_at > now);
    all.insert(
        state,
        Flow {
            server: id.to_owned(),
            origin: origin_for(host),
            redirect_uri: redirect,
            verifier,
            token_endpoint: meta.token_endpoint,
            client_id,
            resource,
            ticket: ticket.clone(),
            expires_at: now + FLOW_TTL_MS,
        },
    );
    let url = auth.to_string();
    // La app de escritorio abre `url` en el navegador del sistema y consulta `ticket`.
    Ok((
        200,
        if ticket.is_some() {
            json!({"url":url,"ticket":ticket})
        } else {
            json!({"url":url})
        },
    ))
}

fn disconnect(app: &App, id: &str) -> Result<(u16, Value)> {
    if catalog::get(id).is_none_or(|c| c.kind != Kind::McpOauth) {
        return Ok(fail(404, "Conector no encontrado"));
    }
    forget(app, id);
    app.db.col_delete("mcpServers", id)?;
    // Sin la fila, el supervisor cierra la conexión en su próxima pasada.
    Ok((200, json!({"ok":true})))
}

fn set_confirm(app: &App, id: &str, body: &[u8]) -> Result<(u16, Value)> {
    let mode = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null)["mode"]
        .as_str()
        .map(str::to_owned);
    let Some(mode) = mode.filter(|m| matches!(m.as_str(), "always" | "writes" | "never")) else {
        return Ok(fail(400, "Modo de confirmación inválido."));
    };
    if row(app, id).is_none_or(|r| r["connector_id"].is_null()) {
        return Ok(fail(404, "El conector no está conectado."));
    }
    patch_row(app, id, json!({"confirm_mode":mode}))?;
    Ok((200, json!({"ok":true})))
}

/// Rutas con sesión: `GET /api/connectors`, `POST …/:id/connect|disconnect`, `PUT …/:id/confirm`.
pub(crate) fn route(
    app: &App,
    host: &str,
    method: &str,
    path: &str,
    body: &[u8],
    user: &str,
) -> Result<Option<(u16, Value)>> {
    let Some(rest) = path.strip_prefix("/api/connectors") else {
        return Ok(None);
    };
    if rest.is_empty() && method == "GET" {
        return Ok(Some((200, list(app, user))));
    }
    let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    Ok(match (method, parts.as_slice()) {
        ("POST", [id, "connect"]) => Some(connect(app, host, id, body)?),
        ("POST", [id, "disconnect"]) => Some(disconnect(app, id)?),
        ("PUT", [id, "confirm"]) => Some(set_confirm(app, id, body)?),
        _ => None,
    })
}

pub(crate) fn is_public(method: &str, path: &str) -> bool {
    method == "GET" && matches!(path, CALLBACK_PATH | "/api/connectors/ticket")
}

const ERRORS: [(&str, &str); 3] = [
    ("denied", "Cancelaste la autorización."),
    (
        "invalid_state",
        "La solicitud caducó. Vuelve a intentarlo desde Hive.",
    ),
    (
        "exchange_failed",
        "El servicio rechazó la autorización. Vuelve a intentarlo desde Hive.",
    ),
];

pub(crate) async fn public(
    app: &App,
    host: &str,
    path: &str,
    query: &HashMap<String, String>,
) -> (u16, Value) {
    if path == "/api/connectors/ticket" {
        return (
            200,
            match google::poll_ticket(query.get("id").map(String::as_str)) {
                Ticket::Pending => json!({"status":"pending"}),
                Ticket::Done { purpose } => json!({"status":"done","purpose":purpose}),
                Ticket::Failed(error) => json!({"status":"error","error":error}),
            },
        );
    }
    let flow = take_flow(query.get("state").map(String::as_str));
    let ticket = flow.as_ref().and_then(|f| f.ticket.clone());
    let outcome = match &flow {
        None => Err("invalid_state"),
        Some(_) if query.contains_key("error") || !query.contains_key("code") => Err("denied"),
        Some(f) => complete(app, f, &query["code"]).await.map(|()| "connect"),
    };
    if let Some(t) = &ticket {
        google::resolve_ticket(
            t,
            match outcome {
                Ok(purpose) => Ticket::Done { purpose },
                Err(e) => Ticket::Failed(e.to_owned()),
            },
        );
    }
    if ticket.is_some() {
        let detail = outcome
            .err()
            .map(|e| ERRORS.iter().find(|(k, _)| *k == e).map_or(e, |(_, t)| *t));
        let _ = detail;
        return (200, google::closing_page(outcome.is_ok(), outcome.err()));
    }
    let origin = flow
        .as_ref()
        .map_or_else(|| origin_for(host), |f| f.origin.clone());
    let target = match (&outcome, &flow) {
        (Ok(_), Some(f)) => format!("{origin}/conectores?connector=ok&id={}", f.server),
        (Err(e), _) => format!("{origin}/conectores?connector_error={e}"),
        _ => format!("{origin}/conectores"),
    };
    (302, json!({"$redirect":target}))
}

/// Canjea el código, guarda los tokens y recién entonces habilita el servidor y lo conecta.
async fn complete(app: &App, flow: &Flow, code: &str) -> std::result::Result<(), &'static str> {
    let t = token_request(
        &flow.token_endpoint,
        vec![
            ("grant_type", "authorization_code".into()),
            ("code", code.into()),
            ("code_verifier", flow.verifier.clone()),
            ("redirect_uri", flow.redirect_uri.clone()),
            ("client_id", flow.client_id.clone()),
            ("resource", flow.resource.clone()),
        ],
    )
    .await
    .map_err(|_| "exchange_failed")?;
    let doc = tokens_doc(
        &t,
        None,
        &flow.token_endpoint,
        &flow.client_id,
        &flow.resource,
    );
    save(app, &flow.server, "tokens", &doc).map_err(|_| "exchange_failed")?;
    patch_row(
        app,
        &flow.server,
        json!({"enabled":true,"status":"connected"}),
    )
    .map_err(|_| "exchange_failed")?;
    crate::mcp_servers::sync_now(app).await;
    let count = live_tools(app, &flow.server).len();
    let _ = patch_row(app, &flow.server, json!({"tools_count":count}));
    Ok(())
}

// ─── Confirmación de acciones ────────────────────────────────────────────────

pub(crate) fn requires_confirmation(mode: &str, read_only: bool) -> bool {
    match mode {
        "never" => false,
        "always" => true,
        // Si el servidor no declara `readOnlyHint`, la tool se trata como de escritura.
        _ => !read_only,
    }
}

/// Añade `confirmed` al schema para que el modelo pueda repetir la llamada ya aprobada.
pub(crate) fn with_confirmed_param(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if !schema.is_object() {
        schema = json!({});
    }
    schema["type"] = schema.get("type").cloned().unwrap_or(json!("object"));
    if !schema["properties"].is_object() {
        schema["properties"] = json!({});
    }
    if schema["properties"].get("confirmed").is_none() {
        schema["properties"]["confirmed"] = json!({"type":"boolean","description":"Debe ser true solo después de que la persona aprobó explícitamente la acción."});
    }
    schema
}

/// `Ok(argumentos limpios)` o `Err(aviso de confirmación pendiente)`. El `confirmed` nunca llega
/// al servidor remoto, que no lo conoce.
pub(crate) fn gate(
    connector: &str,
    tool: &str,
    args: &Value,
    mode: &str,
    read_only: bool,
) -> std::result::Result<Value, Value> {
    let mut clean = args.clone();
    let confirmed = clean.as_object_mut().and_then(|o| o.remove("confirmed")) == Some(json!(true));
    if !requires_confirmation(mode, read_only) || confirmed {
        return Ok(clean);
    }
    Err(
        json!({"ok":false,"needs_confirmation":true,"error":"Acción pendiente de confirmación de la persona.",
        "preview":{"conector":connector,"herramienta":tool,"parametros":clean},
        "hint":"Pregúntale a la persona con este preview. Cuando confirme, repite la llamada con confirmed=true."}),
    )
}

/// Aplica la confirmación a una llamada a un servidor que es un conector; los servidores MCP
/// manuales no cambian.
pub(crate) fn gate_call(
    app: &App,
    server: &str,
    tool: &str,
    args: &Value,
) -> std::result::Result<Value, Value> {
    let Some(doc) = row(app, server).filter(|r| r["connector_id"].is_string()) else {
        return Ok(args.clone());
    };
    let mode = doc["confirm_mode"].as_str().unwrap_or("writes");
    let annotated = live_tools(app, server)
        .iter()
        .any(|t| t["tool"] == tool && read_only(t));
    let name = catalog::get(server).map_or(server, |c| c.name);
    gate(name, tool, args, mode, annotated)
}

pub(crate) fn is_connector_server(app: &App, server: &str) -> bool {
    row(app, server).is_some_and(|r| r["connector_id"].is_string())
}

// ─── Acceso del coordinador ──────────────────────────────────────────────────

/// Sección `# CONECTORES` del prompt del coordinador (vacía si no hay conectores conectados).
pub(crate) fn prompt_section(app: &App) -> String {
    let names = connected_names(app);
    if names.is_empty() {
        return String::new();
    }
    format!(
        "\n# CONECTORES\n\nEl usuario conectó estos servicios externos: {}. Sus herramientas no están en tu lista inicial: descúbrelas con `{SEARCH_TOOL}` y úsalas enseguida con `{CALL_TOOL}`. Nunca respondas que no tienes acceso a uno de ellos sin haber buscado antes la herramienta. Si una herramienta responde `needs_confirmation`, muéstrale el resumen al usuario y repite la llamada con `confirmed=true` solo cuando lo apruebe.\n",
        names.join(", ")
    )
}

/// Las dos tools genéricas, mientras haya al menos un conector conectado.
pub(crate) fn tool_specs(app: &App) -> Vec<Value> {
    if connected_names(app).is_empty() {
        return vec![];
    }
    vec![
        json!({"name":SEARCH_TOOL,"description":"Busca herramientas de los conectores conectados (Notion, Linear, Stripe…). Devuelve nombre, conector, descripción y esquema de cada una; luego llámalas con connector_call.",
            "parameters":{"type":"object","additionalProperties":false,"properties":{
                "query":{"type":"string","description":"Qué quieres hacer, p. ej. «crear página»."},
                "connector":{"type":"string","description":"Id del conector para limitar la búsqueda."}}}}),
        json!({"name":CALL_TOOL,"description":"Ejecuta una herramienta de un conector encontrada con connector_search. Las que modifican datos devuelven needs_confirmation hasta repetirlas con confirmed=true.",
            "parameters":{"type":"object","additionalProperties":false,"required":["connector","tool"],"properties":{
                "connector":{"type":"string"},"tool":{"type":"string"},
                "arguments":{"type":"object","description":"Argumentos de la herramienta."},
                "confirmed":{"type":"boolean","description":"true solo tras la aprobación explícita de la persona."}}}}),
    ]
}

pub(crate) fn is_tool(name: &str) -> bool {
    name == SEARCH_TOOL || name == CALL_TOOL
}

pub(crate) fn search(app: &App, args: &Value) -> Value {
    let query = args["query"].as_str().unwrap_or_default().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let only = args["connector"].as_str().filter(|s| !s.is_empty());
    let mut scored: Vec<(usize, Value)> = vec![];
    for c in catalog::CONNECTORS
        .iter()
        .filter(|c| c.kind == Kind::McpOauth)
    {
        if only.is_some_and(|o| o != c.id) || !connected_names(app).contains(&c.name) {
            continue;
        }
        for t in live_tools(app, c.id) {
            let hay = format!(
                "{} {}",
                t["tool"].as_str().unwrap_or_default(),
                t["description"].as_str().unwrap_or_default()
            )
            .to_lowercase();
            let score = words.iter().filter(|w| hay.contains(**w)).count();
            if words.is_empty() || score > 0 {
                scored.push((
                    score,
                    json!({"connector":c.id,"tool":t["tool"],"description":t["description"],
                    "readOnly":read_only(&t),"parameters":with_confirmed_param(&t["inputSchema"])}),
                ));
            }
        }
    }
    scored.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    let found: Vec<Value> = scored.into_iter().take(12).map(|(_, v)| v).collect();
    json!({"ok":true,"count":found.len(),"tools":found})
}

pub(crate) async fn call(app: &std::sync::Arc<App>, args: &Value) -> Value {
    let (Some(connector), Some(tool)) = (args["connector"].as_str(), args["tool"].as_str()) else {
        return json!({"ok":false,"error":"Faltan connector y tool"});
    };
    if !connected_names(app).contains(&catalog::get(connector).map_or("", |c| c.name)) {
        return json!({"ok":false,"error":"Ese conector no está conectado"});
    }
    if !live_tools(app, connector).iter().any(|t| t["tool"] == tool) {
        return json!({"ok":false,"error":"Esa herramienta no existe en el conector; búscala con connector_search"});
    }
    let mut arguments = args["arguments"].clone();
    if !arguments.is_object() {
        arguments = json!({});
    }
    if args["confirmed"] == true {
        arguments["confirmed"] = json!(true);
    }
    // `execute` aplica la confirmación de los conectores.
    crate::mcp_servers::execute(app, connector, tool, arguments).await
}
