use super::*;

#[test]
fn catalogo_ids_unicos_y_validos() {
    let mut ids = std::collections::HashSet::new();
    for c in catalog::CONNECTORS {
        assert!(ids.insert(c.id), "id repetido {}", c.id);
        assert!(
            c.id.chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        );
        if c.kind == Kind::McpOauth {
            assert!(c.url.unwrap().starts_with("https://"));
        } else {
            assert!(c.google_service.is_some());
        }
    }
    assert_eq!(
        catalog::CONNECTORS
            .iter()
            .filter(|c| c.kind == Kind::McpOauth)
            .count(),
        78
    );
    assert_eq!(
        catalog::CONNECTORS
            .iter()
            .filter(|c| c.kind == Kind::Nativo)
            .count(),
        3
    );
    let urls: std::collections::HashSet<_> =
        catalog::CONNECTORS.iter().filter_map(|c| c.url).collect();
    assert_eq!(urls.len(), 78);
}

#[test]
fn dinero_e_infra_piden_confirmacion_siempre() {
    for id in [
        "vercel",
        "netlify",
        "supabase",
        "neon",
        "cloudflare",
        "mercado-pago",
        "stripe",
        "paypal",
        "prisma",
        "planetscale",
        "launchdarkly",
        "statsig",
        "buildkite",
        "square",
        "plaid",
        "ramp",
        "gocardless",
    ] {
        assert_eq!(
            catalog::get(id).unwrap().default_confirm,
            Some("always"),
            "{id}"
        );
    }
    assert_eq!(
        catalog::CONNECTORS
            .iter()
            .filter(|c| c.default_confirm.is_some())
            .count(),
        17
    );
}

#[test]
fn el_recurso_declarado_solo_vale_si_contiene_al_servidor() {
    let url = "https://mcp.ejemplo.com/v1/mcp";
    for ok in [
        "https://mcp.ejemplo.com/",
        "https://mcp.ejemplo.com",
        "https://mcp.ejemplo.com/v1",
        url,
    ] {
        assert_eq!(resource_for(url, Some(ok)), ok);
    }
    for other in [
        "https://otro.com/v1/mcp",
        "http://mcp.ejemplo.com/v1/mcp",
        "https://mcp.ejemplo.com/v1/m",
        "no es una url",
    ] {
        assert_eq!(resource_for(url, Some(other)), url);
    }
    assert_eq!(resource_for(url, None), url);
}

#[test]
fn confirmacion_writes_always_never() {
    assert!(!requires_confirmation("writes", true));
    assert!(requires_confirmation("writes", false));
    assert!(requires_confirmation("always", true));
    assert!(!requires_confirmation("never", false));
    let args = json!({"a":1});
    let pending = gate("Notion", "crear", &args, "writes", false).unwrap_err();
    assert_eq!(pending["needs_confirmation"], true);
    assert_eq!(pending["preview"]["parametros"], args);
    let clean = gate(
        "Notion",
        "crear",
        &json!({"a":1,"confirmed":true}),
        "writes",
        false,
    )
    .unwrap();
    assert_eq!(clean, args);
    assert_eq!(gate("N", "t", &args, "writes", true).unwrap(), args);
    let schema = with_confirmed_param(&json!({"properties":{"x":{"type":"string"}}}));
    assert!(schema["properties"]["x"].is_object() && schema["properties"]["confirmed"].is_object());
    assert_eq!(schema["type"], "object");
}

// ─── Flujo OAuth completo contra un servidor MCP/OAuth simulado ──────────────

use std::sync::{Arc, Mutex as StdMutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    body: String,
}
type Log = Arc<StdMutex<Vec<Seen>>>;

/// Servidor local: metadatos (RFC 9728 y 8414), registro dinámico, token con PKCE y un `/mcp` que exige OAuth.
async fn fake_oauth(reject_refresh: bool) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Default::default();
    let (b, l) = (base.clone(), log.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (b, l) = (b.clone(), l.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 1 << 16];
                let mut read = 0;
                let (end, length) = loop {
                    let n = socket.read(&mut buf[read..]).await.unwrap_or(0);
                    read += n;
                    let text = String::from_utf8_lossy(&buf[..read]).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|x| {
                                x.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if read >= end + 4 + length {
                            break (end, length);
                        }
                    }
                    if n == 0 {
                        return;
                    }
                };
                let text = String::from_utf8_lossy(&buf[..read]).to_string();
                let mut first = text.lines().next().unwrap_or_default().split(' ');
                let seen = Seen {
                    method: first.next().unwrap_or_default().into(),
                    path: first.next().unwrap_or_default().into(),
                    body: text[end + 4..end + 4 + length].into(),
                };
                let (status, body, extra) = match (
                    seen.method.as_str(),
                    seen.path.split('?').next().unwrap(),
                ) {
                    (_, p) if p.starts_with("/.well-known/oauth-protected-resource") => (
                        200,
                        json!({"resource":format!("{b}/mcp"),"authorization_servers":[b]}),
                        "",
                    ),
                    (_, p) if p.starts_with("/.well-known/oauth-authorization-server") => (
                        200,
                        json!({"issuer":b,"authorization_endpoint":format!("{b}/authorize"),
                        "token_endpoint":format!("{b}/token"),"registration_endpoint":format!("{b}/register"),"code_challenge_methods_supported":["S256"]}),
                        "",
                    ),
                    ("POST", "/register") => {
                        let mut v: Value = serde_json::from_str(&seen.body).unwrap();
                        v["client_id"] = json!("client-1");
                        (201, v, "")
                    }
                    ("POST", "/token") => {
                        let form =
                            reqwest::Url::parse(&format!("http://x/?{}", seen.body)).unwrap();
                        let get = |k: &str| {
                            form.query_pairs()
                                .find(|(a, _)| a == k)
                                .map(|(_, v)| v.to_string())
                        };
                        match get("grant_type").as_deref() {
                            Some("authorization_code")
                                if get("code").as_deref() == Some("CODE")
                                    && get("code_verifier").is_some()
                                    && get("client_id").as_deref() == Some("client-1") =>
                            {
                                (
                                    200,
                                    json!({"access_token":"AT1","refresh_token":"RT1","expires_in":3600}),
                                    "",
                                )
                            }
                            Some("refresh_token")
                                if !reject_refresh
                                    && get("refresh_token").as_deref() == Some("RT1") =>
                            {
                                (200, json!({"access_token":"AT2","expires_in":3600}), "")
                            }
                            _ => (400, json!({"error":"invalid_grant"}), ""),
                        }
                    }
                    _ => (
                        401,
                        json!({"error":"unauthorized"}),
                        "WWW-Authenticate: Bearer\r\n",
                    ),
                };
                let payload = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                l.lock().unwrap().push(seen);
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (base, log)
}

fn test_app() -> (tempfile::TempDir, Arc<App>) {
    let home = tempfile::tempdir().unwrap();
    crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
    let app = Arc::new(App::open(home.path().to_owned()).unwrap());
    (home, app)
}

/// Fila del conector apuntando al servidor simulado (en producción es https del catálogo).
fn point_at(app: &App, id: &str, base: &str) {
    let def = catalog::get(id).unwrap();
    let mut doc = ensure_row(app, def).unwrap();
    doc["url"] = json!(format!("{base}/mcp"));
    put_row(app, &doc).unwrap();
}

fn q(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(a, b)| ((*a).into(), (*b).into()))
        .collect()
}
fn api(app: &App, host: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    route(app, host, method, path, body.to_string().as_bytes(), "u1")
        .unwrap()
        .unwrap()
}
fn state_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn conectar_por_oauth_de_punta_a_punta() {
    let (_home, app) = test_app();
    let (base, log) = fake_oauth(false).await;
    // Sin conectar: la tarjeta muestra el modo del catálogo; Google es nativo.
    let listed = api(&app, "127.0.0.1:18795", "GET", "/api/connectors", json!({})).1;
    let all = listed["connectors"].as_array().unwrap();
    assert_eq!(all.len(), 81);
    assert_eq!(
        all.iter().find(|c| c["id"] == "stripe").unwrap()["confirmMode"],
        "always"
    );
    assert_eq!(
        all.iter().find(|c| c["id"] == "notion").unwrap()["status"],
        "disconnected"
    );
    assert_eq!(
        all.iter().find(|c| c["id"] == "google-gmail").unwrap()["kind"],
        "nativo"
    );

    point_at(&app, "notion", &base);
    let (code, body) = api(
        &app,
        "127.0.0.1:18795",
        "POST",
        "/api/connectors/notion/connect",
        json!({}),
    );
    assert_eq!(code, 200, "{body}");
    let url = body["url"].as_str().unwrap().to_owned();
    assert!(url.starts_with(&format!("{base}/authorize?")));
    for needle in [
        "code_challenge_method=S256",
        "client_id=client-1",
        "18795",
        "response_type=code",
    ] {
        assert!(url.contains(needle), "{needle} en {url}");
    }
    // Hasta autorizar, el servidor no está habilitado y no hay tokens.
    assert_eq!(row(&app, "notion").unwrap()["enabled"], false);
    assert!(!has_tokens(&app, "notion"));
    let registered: Value = serde_json::from_str(
        &log.lock()
            .unwrap()
            .iter()
            .find(|s| s.path == "/register")
            .unwrap()
            .body,
    )
    .unwrap();
    assert_eq!(registered["token_endpoint_auth_method"], "none");
    assert_eq!(
        registered["redirect_uris"][0],
        "http://127.0.0.1:18795/api/connectors/oauth/callback"
    );

    // Callback: canjea con el verificador PKCE, guarda tokens cifrados y habilita.
    let state = state_of(&url);
    let (code, reply) = public(
        &app,
        "127.0.0.1:18795",
        CALLBACK_PATH,
        &q(&[("state", &state), ("code", "CODE")]),
    )
    .await;
    assert_eq!(code, 302);
    assert_eq!(
        reply["$redirect"],
        "http://127.0.0.1:18795/conectores?connector=ok&id=notion"
    );
    assert!(has_tokens(&app, "notion"));
    assert_eq!(bearer(&app, "notion").unwrap(), "Bearer AT1");
    assert_eq!(row(&app, "notion").unwrap()["enabled"], true);
    // El secreto está cifrado en HiveDB, no en claro.
    let stored = app
        .db
        .col_get("secrets", "mcp-oauth:notion:tokens")
        .unwrap()
        .unwrap()
        .doc;
    assert!(!stored.to_string().contains("AT1"));
    // El state es de un solo uso.
    let (_, again) = public(
        &app,
        "127.0.0.1:18795",
        CALLBACK_PATH,
        &q(&[("state", &state), ("code", "CODE")]),
    )
    .await;
    assert_eq!(
        again["$redirect"],
        "http://127.0.0.1:18795/conectores?connector_error=invalid_state"
    );
    // El coordinador sabe que existe (el servidor simulado no habla MCP, así que sin tools vivas).
    assert!(prompt_section(&app).contains("Notion") || connected_names(&app).is_empty());

    // Un puerto distinto descarta el cliente DCR viejo y registra el nuevo redirect.
    let (code, _) = api(
        &app,
        "127.0.0.1:18790",
        "POST",
        "/api/connectors/notion/connect",
        json!({}),
    );
    assert_eq!(code, 200);
    let registrations: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.path == "/register")
        .map(|s| serde_json::from_str(&s.body).unwrap())
        .collect();
    assert_eq!(registrations.len(), 2);
    assert_eq!(
        registrations[1]["redirect_uris"][0],
        "http://127.0.0.1:18790/api/connectors/oauth/callback"
    );
    // Con el mismo puerto, el registro se reutiliza.
    api(
        &app,
        "127.0.0.1:18790",
        "POST",
        "/api/connectors/notion/connect",
        json!({}),
    );
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == "/register")
            .count(),
        2
    );

    // Confirmación por conector.
    assert_eq!(
        api(
            &app,
            "h",
            "PUT",
            "/api/connectors/notion/confirm",
            json!({"mode":"never"})
        )
        .0,
        200
    );
    assert_eq!(row(&app, "notion").unwrap()["confirm_mode"], "never");
    assert_eq!(
        api(
            &app,
            "h",
            "PUT",
            "/api/connectors/notion/confirm",
            json!({"mode":"x"})
        )
        .0,
        400
    );
    assert_eq!(
        api(
            &app,
            "h",
            "PUT",
            "/api/connectors/linear/confirm",
            json!({"mode":"never"})
        )
        .0,
        404
    );

    // Desconectar borra fila y secretos.
    assert_eq!(
        api(
            &app,
            "h",
            "POST",
            "/api/connectors/notion/disconnect",
            json!({})
        )
        .0,
        200
    );
    assert!(row(&app, "notion").is_none());
    assert!(
        app.db
            .col_get("secrets", "mcp-oauth:notion:tokens")
            .unwrap()
            .is_none()
    );
    assert!(
        app.db
            .col_get("secrets", "mcp-oauth:notion:client")
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn callback_cancelado_codigo_invalido_y_estado_desconocido() {
    let (_home, app) = test_app();
    let (base, _) = fake_oauth(false).await;
    point_at(&app, "linear", &base);
    let start = |app: &Arc<App>| {
        state_of(
            api(
                app,
                "127.0.0.1:18795",
                "POST",
                "/api/connectors/linear/connect",
                json!({}),
            )
            .1["url"]
                .as_str()
                .unwrap(),
        )
    };
    let cancelled = public(
        &app,
        "127.0.0.1:18795",
        CALLBACK_PATH,
        &q(&[("state", &start(&app)), ("error", "access_denied")]),
    )
    .await
    .1;
    assert!(
        cancelled["$redirect"]
            .as_str()
            .unwrap()
            .ends_with("connector_error=denied")
    );
    let bad = public(
        &app,
        "127.0.0.1:18795",
        CALLBACK_PATH,
        &q(&[("state", &start(&app)), ("code", "MALO")]),
    )
    .await
    .1;
    assert!(
        bad["$redirect"]
            .as_str()
            .unwrap()
            .ends_with("connector_error=exchange_failed")
    );
    assert!(!has_tokens(&app, "linear"));
    assert_eq!(row(&app, "linear").unwrap()["enabled"], false);
    let unknown = public(
        &app,
        "127.0.0.1:18795",
        CALLBACK_PATH,
        &q(&[("state", "nope"), ("code", "CODE")]),
    )
    .await
    .1;
    assert!(
        unknown["$redirect"]
            .as_str()
            .unwrap()
            .ends_with("connector_error=invalid_state")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ticket_de_la_app_de_escritorio_y_rutas_de_error() {
    let (_home, app) = test_app();
    let (base, _) = fake_oauth(false).await;
    point_at(&app, "sentry", &base);
    // `external` solo desde loopback.
    assert_eq!(
        api(
            &app,
            "midominio.com",
            "POST",
            "/api/connectors/sentry/connect",
            json!({"external":true})
        )
        .0,
        403
    );
    assert_eq!(
        api(
            &app,
            "127.0.0.1:18795",
            "POST",
            "/api/connectors/inexistente/connect",
            json!({})
        )
        .0,
        404
    );
    assert_eq!(
        api(
            &app,
            "127.0.0.1:18795",
            "POST",
            "/api/connectors/google-gmail/connect",
            json!({})
        )
        .0,
        404
    );
    let (_, body) = api(
        &app,
        "127.0.0.1:18795",
        "POST",
        "/api/connectors/sentry/connect",
        json!({"external":true}),
    );
    let ticket = body["ticket"].as_str().unwrap().to_owned();
    assert_eq!(
        public(
            &app,
            "127.0.0.1:18795",
            "/api/connectors/ticket",
            &q(&[("id", &ticket)])
        )
        .await
        .1["status"],
        "pending"
    );
    let state = state_of(body["url"].as_str().unwrap());
    let (code, page) = public(
        &app,
        "127.0.0.1:18795",
        CALLBACK_PATH,
        &q(&[("state", &state), ("code", "CODE")]),
    )
    .await;
    assert_eq!(code, 200);
    assert!(google::decode_html(&page).is_some());
    let done = public(
        &app,
        "127.0.0.1:18795",
        "/api/connectors/ticket",
        &q(&[("id", &ticket)]),
    )
    .await
    .1;
    assert_eq!(
        (done["status"].as_str(), done["purpose"].as_str()),
        (Some("done"), Some("connect"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn el_token_vencido_se_refresca_y_un_refresh_revocado_deja_needs_auth() {
    for revoked in [false, true] {
        let (_home, app) = test_app();
        let (base, _) = fake_oauth(revoked).await;
        point_at(&app, "posthog", &base);
        let (_, body) = api(
            &app,
            "127.0.0.1:18795",
            "POST",
            "/api/connectors/posthog/connect",
            json!({}),
        );
        public(
            &app,
            "127.0.0.1:18795",
            CALLBACK_PATH,
            &q(&[
                ("state", &state_of(body["url"].as_str().unwrap())),
                ("code", "CODE"),
            ]),
        )
        .await;
        let mut t = load(&app, "posthog", "tokens").unwrap();
        t["expiresAt"] = json!(1);
        save(&app, "posthog", "tokens", &t).unwrap();
        refresh_due(&app).await;
        if revoked {
            assert!(!has_tokens(&app, "posthog"));
            let v = view(&app, "u1", catalog::get("posthog").unwrap());
            assert_eq!(v["status"], "needs_auth");
        } else {
            assert_eq!(bearer(&app, "posthog").unwrap(), "Bearer AT2");
            assert_eq!(
                load(&app, "posthog", "tokens").unwrap()["refreshToken"],
                "RT1"
            );
        }
    }
}
