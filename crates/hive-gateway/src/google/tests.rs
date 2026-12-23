//! Google against a fake Google: a local server answers the token, Gmail, Calendar and Drive calls. Nothing here
//! reaches the real one, and the tests share process-wide settings (environment, the host swap), so they run
//! one at a time.
use super::*;
use crate::config::App;
use base64::engine::general_purpose::STANDARD;
use hivedb_core::PutOptions;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    head: String,
    body: String,
}

type Handler = dyn Fn(&Seen) -> (u16, Value) + Send + Sync;

/// A local server answering every request with `handler`; returns its address and what it was asked.
async fn fake(
    handler: impl Fn(&Seen) -> (u16, Value) + Send + Sync + 'static,
) -> (String, Arc<StdMutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(StdMutex::new(vec![]));
    let (log, handler): (_, Arc<Handler>) = (seen.clone(), Arc::new(handler));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (log, handler) = (log.clone(), handler.clone());
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 1 << 16];
                let mut read = 0;
                let (head_end, length) = loop {
                    let n = socket.read(&mut buffer[read..]).await.unwrap_or(0);
                    read += n;
                    let text = String::from_utf8_lossy(&buffer[..read]).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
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
                let text = String::from_utf8_lossy(&buffer[..read]).to_string();
                let mut first = text.lines().next().unwrap_or_default().split(' ');
                let seen = Seen {
                    method: first.next().unwrap_or_default().to_owned(),
                    path: first.next().unwrap_or_default().to_owned(),
                    head: text[..head_end].to_ascii_lowercase(),
                    body: text[head_end + 4..head_end + 4 + length].to_owned(),
                };
                let (status, body) = handler(&seen);
                log.lock().unwrap().push(seen);
                let payload = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (base, seen)
}

fn jwt(email: &str, sub: &str, verified: bool) -> String {
    let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
    format!(
        "{}.{}.sig",
        part(json!({"alg":"none"})),
        part(json!({"email":email,"sub":sub,"email_verified":verified}))
    )
}

fn all_scopes() -> String {
    ["openid", "email", "profile"]
        .map(str::to_owned)
        .into_iter()
        .chain(SERVICES.iter().flat_map(|s| service_scopes(s)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Token endpoint + the API calls a test wants; anything else is a 404.
fn google(
    api: impl Fn(&Seen) -> Option<(u16, Value)> + Send + Sync + 'static,
) -> impl Fn(&Seen) -> (u16, Value) + Send + Sync + 'static {
    move |req| {
        if req.path.starts_with("/token") {
            return (
                200,
                json!({"access_token":"at-new","refresh_token":"rt-1","expires_in":3600,"scope":all_scopes(),
                    "id_token":jwt("ana@example.com","sub-ana",true)}),
            );
        }
        if req.path.starts_with("/revoke") {
            return (200, json!({}));
        }
        api(req).unwrap_or((404, json!({"error":{"message":"no existe"}})))
    }
}

struct Env {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    app: Arc<App>,
    _home: tempfile::TempDir,
}

impl Drop for Env {
    fn drop(&mut self) {
        // SAFETY: the tests hold `SERIAL`, so nothing else reads or writes the environment meanwhile.
        unsafe {
            for name in [
                "GOOGLE_CLIENT_ID",
                "GOOGLE_CLIENT_SECRET",
                "GOOGLE_SCOPES",
                "GOOGLE_REDIRECT_URI",
            ] {
                std::env::remove_var(name);
            }
        }
        *TEST_BASE.lock().unwrap() = None;
    }
}

async fn env(base: Option<&str>, configured: bool) -> Env {
    let guard = SERIAL.lock().await;
    let home = tempfile::tempdir().unwrap();
    crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
    let app = Arc::new(App::open(home.path().to_owned()).unwrap());
    // SAFETY: see `Env::drop`.
    unsafe {
        for name in ["GOOGLE_SCOPES", "GOOGLE_REDIRECT_URI"] {
            std::env::remove_var(name);
        }
        if configured {
            std::env::set_var("GOOGLE_CLIENT_ID", "client-id.apps.googleusercontent.com");
            std::env::set_var("GOOGLE_CLIENT_SECRET", "client-secret");
        } else {
            std::env::remove_var("GOOGLE_CLIENT_ID");
            std::env::remove_var("GOOGLE_CLIENT_SECRET");
        }
    }
    *TEST_BASE.lock().unwrap() = base.map(str::to_owned);
    crate::seed::ensure(&app).unwrap();
    Env {
        _guard: guard,
        app,
        _home: home,
    }
}

fn connect_directly(app: &App, expires_in_ms: i64) {
    let tokens = Tokens {
        access_token: "at-old".into(),
        refresh_token: Some("rt-1".into()),
        expires_at: (now_ms() as i64 + expires_in_ms) as u64,
        scopes: all_scopes().split(' ').map(str::to_owned).collect(),
        email: Some("ana@example.com".into()),
        sub: Some("sub-ana".into()),
        email_verified: true,
    };
    save_tokens(app, &app.owner_id().unwrap(), &tokens).unwrap();
}

fn query_of(url: &str) -> HashMap<String, String> {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

const HOST: &str = "127.0.0.1:18790";

fn call(app: &App, method: &str, path: &str, body: Value) -> (u16, Value) {
    route(app, HOST, method, path, body.to_string().as_bytes())
        .unwrap()
        .expect("a Google route")
}

fn connect_via(app: &App, host: &str, body: Value) -> (u16, Value) {
    route(
        app,
        host,
        "POST",
        "/api/google/connect",
        body.to_string().as_bytes(),
    )
    .unwrap()
    .unwrap()
}

fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn without_credentials_or_a_connection_a_tool_says_what_to_do() {
    let e = env(None, false).await;
    let none = execute(&e.app, "u1", None, "gmail_search", json!({})).await;
    assert_eq!(none["ok"], false);
    assert!(none["hint"].as_str().unwrap().contains("administrador"));
    assert_eq!(
        call(&e.app, "GET", "/api/google/status", json!({})).1,
        json!({"configured":false})
    );
    assert_eq!(
        call(&e.app, "POST", "/api/google/connect", json!({})).0,
        503
    );

    drop(e);
    let e = env(None, true).await;
    let result = execute(&e.app, "u1", None, "gmail_search", json!({})).await;
    assert_eq!(result["needs_connection"], true);
    assert!(
        result["hint"]
            .as_str()
            .unwrap()
            .contains("Ajustes → Perfil")
    );
    // Nothing is offered to the model until a service is connected.
    assert!(specs(&connected_services(&e.app, "u1")).is_empty());
}

#[tokio::test]
async fn only_the_connected_services_tools_are_offered() {
    assert_eq!(specs(&["gmail"]).len(), 13);
    assert_eq!(specs(&["calendar"]).len(), 5);
    assert_eq!(specs(&["drive"]).len(), 3);
    assert_eq!(specs(&SERVICES).len(), 21);
    let all = specs(&SERVICES);
    let names: Vec<String> = all
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    for (name, _) in tools::NAMES {
        assert!(names.contains(&name.to_owned()), "{name}");
        assert!(!tools::describe(name).is_empty(), "{name}");
    }
    // `confirmed` exists exactly where something irreversible can happen.
    let confirms: Vec<String> = all
        .iter()
        .filter(|t| t["parameters"]["properties"].get("confirmed").is_some())
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    for expected in [
        "gmail_send",
        "gmail_reply",
        "gmail_forward",
        "gmail_draft_send",
        "gmail_draft_delete",
        "gmail_labels",
        "gcal_create_event",
        "gcal_update_event",
        "gcal_delete_event",
    ] {
        assert!(confirms.contains(&expected.to_owned()), "{expected}");
    }
    assert!(
        !confirms.contains(&"gmail_modify".to_owned()),
        "organizing is reversible"
    );
}

// Multi-thread: `disconnect` blocks its thread (in production it runs in `spawn_blocking`) while the fake Google answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connecting_links_the_account_stores_the_tokens_encrypted_and_turns_the_tools_on() {
    let (base, seen) = fake(google(|_| None)).await;
    let e = env(Some(&base), true).await;
    let (code, connect) = call(
        &e.app,
        "POST",
        "/api/google/connect",
        json!({"external":true}),
    );
    assert_eq!(code, 200);
    let url = connect["url"].as_str().unwrap();
    let q = query_of(url);
    assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    assert_eq!(q["client_id"], "client-id.apps.googleusercontent.com");
    assert_eq!(
        q["redirect_uri"],
        format!("http://{HOST}/api/google/oauth/callback")
    );
    assert_eq!(
        (
            q["code_challenge_method"].as_str(),
            q["access_type"].as_str(),
            q["prompt"].as_str()
        ),
        ("S256", "offline", "consent")
    );
    assert!(
        q["scope"].contains("gmail.modify")
            && q["scope"].contains("calendar.events")
            && q["scope"].contains("drive.file")
    );
    let ticket = connect["ticket"].as_str().unwrap().to_owned();
    // A web client (not the desktop app) cannot start the external flow.
    assert_eq!(
        connect_via(&e.app, "evil.example.com", json!({"external":true})).0,
        403
    );

    let page = public(
        &e.app,
        HOST,
        "GET",
        CALLBACK_PATH,
        &params(&[("state", &q["state"]), ("code", "auth-code")]),
        b"",
    )
    .await;
    assert_eq!(page.0, 200);
    assert!(
        decode_html(&page.1)
            .unwrap()
            .contains("Listo, ya puedes volver a Hive")
    );
    // Google was asked for the tokens with the PKCE verifier and the same redirect.
    let token_call = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.starts_with("/token"))
        .cloned()
        .unwrap();
    assert!(
        token_call.body.contains("grant_type=authorization_code")
            && token_call.body.contains("code_verifier=")
            && token_call.body.contains("code=auth-code")
    );
    assert!(
        token_call.body.contains(
            "redirect_uri=http%3A%2F%2F127.0.0.1%3A18790%2Fapi%2Fgoogle%2Foauth%2Fcallback"
        )
    );

    // The instance was open and stays open: linking Google does not turn on sign-in, and the app only learns the account is connected.
    let polled = public(
        &e.app,
        HOST,
        "GET",
        "/api/google/ticket",
        &params(&[("id", &ticket)]),
        b"",
    )
    .await
    .1;
    assert_eq!(
        (
            polled["status"].as_str(),
            polled["purpose"].as_str(),
            polled["authToken"].as_str()
        ),
        (Some("done"), Some("connect"), None)
    );
    assert_eq!(
        public(
            &e.app,
            HOST,
            "GET",
            "/api/google/ticket",
            &params(&[("id", &ticket)]),
            b""
        )
        .await
        .1["status"],
        "error",
        "a result is handed over once"
    );
    assert!(
        !e.app.has_credentials().unwrap(),
        "Google alone must not require a login"
    );

    let user = e.app.db.col_get("users", "u1").unwrap().unwrap().doc;
    assert_eq!(
        (
            user["google_sub"].as_str(),
            user["google_email"].as_str(),
            user["email"].as_str()
        ),
        (
            Some("sub-ana"),
            Some("ana@example.com"),
            Some("ana@example.com")
        )
    );
    // Encrypted at rest: the plain token is nowhere in the database's secret row.
    let row = e
        .app
        .db
        .col_get("secrets", "google:tokens:u1")
        .unwrap()
        .unwrap()
        .doc
        .to_string();
    assert!(!row.contains("at-new") && !row.contains("rt-1"));
    assert_eq!(
        load_tokens(&e.app, "u1").unwrap().refresh_token.as_deref(),
        Some("rt-1")
    );
    assert_eq!(
        connected_services(&e.app, "u1"),
        vec!["gmail", "calendar", "drive"]
    );
    for (name, _) in tools::NAMES {
        let row = e.app.db.col_get("tools", name).unwrap().unwrap().doc;
        assert_eq!(
            (row["active"].clone(), row["category"].clone()),
            (json!(true), json!("google")),
            "{name}"
        );
    }
    let status = call(&e.app, "GET", "/api/google/status", json!({})).1;
    assert_eq!(
        (
            status["connected"].clone(),
            status["linked"].clone(),
            status["email"].clone()
        ),
        (json!(true), json!(true), json!("ana@example.com"))
    );
    assert_eq!(status["services"], json!(["gmail", "calendar", "drive"]));
    assert!(
        auth_fields(&e.app).get("googleLogin").is_none(),
        "Google ya no es un inicio de sesión"
    );

    // Disconnecting revokes at Google, forgets the tokens and turns the tools off; the login link stays.
    assert_eq!(
        call(&e.app, "POST", "/api/google/disconnect", json!({})).0,
        200
    );
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|r| r.path.starts_with("/revoke") && r.body.contains("token=rt-1"))
    );
    assert!(load_tokens(&e.app, "u1").is_none());
    assert!(connected_services(&e.app, "u1").is_empty());
    assert_eq!(
        e.app
            .db
            .col_get("tools", "gmail_send")
            .unwrap()
            .unwrap()
            .doc["active"],
        false
    );
    assert_eq!(
        e.app.db.col_get("users", "u1").unwrap().unwrap().doc["google_sub"],
        "sub-ana"
    );
}

#[tokio::test]
async fn google_is_not_a_login_and_linking_never_turns_on_protected_access() {
    let (base, _) = fake(google(|_| None)).await;
    let e = env(Some(&base), true).await;
    // The login route is gone: it is not public and nothing answers it.
    assert!(!is_public("POST", "/api/auth/google/start-external"));
    assert_eq!(
        public(
            &e.app,
            HOST,
            "POST",
            "/api/auth/google/start-external",
            &HashMap::new(),
            b"{}"
        )
        .await
        .0,
        404
    );
    assert!(!e.app.has_credentials().unwrap());
    let (_, connect) = call(
        &e.app,
        "POST",
        "/api/google/connect",
        json!({"external":true}),
    );
    let state = query_of(connect["url"].as_str().unwrap())["state"].clone();
    public(
        &e.app,
        HOST,
        "GET",
        CALLBACK_PATH,
        &params(&[("state", &state), ("code", "c")]),
        b"",
    )
    .await;
    assert_eq!(
        e.app.db.col_get("users", "u1").unwrap().unwrap().doc["google_sub"],
        "sub-ana"
    );
    // Linked, and still no protected access: only a password turns it on.
    assert!(!e.app.has_credentials().unwrap());
    let fields = auth_fields(&e.app);
    assert!(fields.get("googleLogin").is_none() && fields["googleConfigured"] == true);
    // A made-up state does nothing.
    let page = public(
        &e.app,
        HOST,
        "GET",
        CALLBACK_PATH,
        &params(&[("state", "made-up"), ("code", "c")]),
        b"",
    )
    .await;
    assert!(decode_html(&page.1).unwrap().contains("caducó"));
}

#[tokio::test]
async fn an_unverified_email_or_a_declined_authorization_links_nothing() {
    let (base, _) = fake(|req| {
        if req.path.starts_with("/token") {
            (200, json!({"access_token":"a","expires_in":3600,"scope":"openid","id_token":jwt("x@example.com","s",false)}))
        } else {
            (404, json!({}))
        }
    })
    .await;
    let e = env(Some(&base), true).await;
    let state = || {
        query_of(
            call(
                &e.app,
                "POST",
                "/api/google/connect",
                json!({"external":true}),
            )
            .1["url"]
                .as_str()
                .unwrap(),
        )["state"]
            .clone()
    };
    let page = public(
        &e.app,
        HOST,
        "GET",
        CALLBACK_PATH,
        &params(&[("state", &state()), ("code", "c")]),
        b"",
    )
    .await;
    assert!(decode_html(&page.1).unwrap().contains("verificado"));
    let page = public(
        &e.app,
        HOST,
        "GET",
        CALLBACK_PATH,
        &params(&[("state", &state()), ("error", "access_denied")]),
        b"",
    )
    .await;
    assert!(decode_html(&page.1).unwrap().contains("Cancelaste"));
    assert!(load_tokens(&e.app, "u1").is_none());
    assert!(e.app.db.col_get("users", "u1").unwrap().unwrap().doc["google_sub"].is_null());
}

#[tokio::test]
async fn an_expired_token_is_renewed_once_and_a_revoked_one_disconnects() {
    let (base, seen) = fake(google(|req| {
        req.path.starts_with("/gmail/v1/users/me/profile").then(|| {
            (200, json!({"emailAddress":"ana@example.com","bearer_seen":req.head.contains("bearer at-new")}))
        })
    }))
    .await;
    let e = env(Some(&base), true).await;
    connect_directly(&e.app, -1000);
    // Two calls at once find it expired: only one renewal happens, and both use the new token.
    let url = "https://gmail.googleapis.com/gmail/v1/users/me/profile";
    let (a, b) = tokio::join!(
        json(&e.app, "u1", "gmail", "GET", url, &[], Body::None),
        json(&e.app, "u1", "gmail", "GET", url, &[], Body::None)
    );
    assert_eq!(
        (
            a.unwrap()["bearer_seen"].clone(),
            b.unwrap()["bearer_seen"].clone()
        ),
        (json!(true), json!(true))
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.starts_with("/token"))
            .count(),
        1
    );
    assert_eq!(load_tokens(&e.app, "u1").unwrap().access_token, "at-new");
    assert_eq!(
        load_tokens(&e.app, "u1").unwrap().refresh_token.as_deref(),
        Some("rt-1"),
        "the refresh token is kept"
    );
    drop(e);

    let (base, _) = fake(|req| {
        if req.path.starts_with("/token") {
            (
                400,
                json!({"error":"invalid_grant","error_description":"Token has been revoked"}),
            )
        } else {
            (200, json!({}))
        }
    })
    .await;
    let e = env(Some(&base), true).await;
    connect_directly(&e.app, -1000);
    let result = execute(&e.app, "u1", None, "gmail_labels", json!({})).await;
    assert_eq!(result["needs_connection"], true);
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("caducó o fue revocada")
    );
    assert!(
        load_tokens(&e.app, "u1").is_none(),
        "a revoked connection is forgotten"
    );
}

#[tokio::test]
async fn a_service_the_account_did_not_authorize_is_refused() {
    let (base, _) = fake(google(|_| None)).await;
    let e = env(Some(&base), true).await;
    let mut tokens = Tokens {
        access_token: "a".into(),
        expires_at: now_ms() + 3_600_000,
        scopes: service_scopes("gmail"),
        ..Default::default()
    };
    tokens.scopes.push("openid".into());
    save_tokens(&e.app, "u1", &tokens).unwrap();
    assert_eq!(connected_services(&e.app, "u1"), vec!["gmail"]);
    let result = execute(&e.app, "u1", None, "gdrive_search", json!({})).await;
    assert_eq!(result["needs_connection"], true);
    assert!(result["error"].as_str().unwrap().contains("\"drive\""));
}

fn decode_raw(request_body: &str) -> String {
    let raw = serde_json::from_str::<Value>(request_body).unwrap()["raw"]
        .as_str()
        .unwrap()
        .to_owned();
    String::from_utf8(URL_SAFE_NO_PAD.decode(raw).unwrap()).unwrap()
}

#[tokio::test]
async fn sending_mail_waits_for_confirmation_builds_safe_mime_and_attaches_artifacts() {
    let (base, seen) = fake(google(|req| {
        (req.method == "POST" && req.path == "/gmail/v1/users/me/messages/send")
            .then(|| (200, json!({"id":"m1","threadId":"t1"})))
    }))
    .await;
    let e = env(Some(&base), true).await;
    connect_directly(&e.app, 3_600_000);
    let workspace = tempfile::tempdir().unwrap();
    let artifact = crate::artifacts::create(
        &e.app,
        b"%PDF-1.4 fake pdf",
        "application/pdf",
        "report",
        "u1",
        None,
        crate::artifacts::Visible {
            workspace: Some(workspace.path()),
            folder: "descargas",
            label: "informe",
        },
    )
    .unwrap();
    let args = |confirmed: bool| {
        json!({"to":"bob@example.com","subject":"Informe ñandú","body":"Hola Bob, adjunto el informe.","confirmed":confirmed,
            "attachments":[{"artifact_id":artifact["id"],"filename":"informe.pdf"}]})
    };

    let pending = execute(&e.app, "u1", None, "gmail_send", args(false)).await;
    assert_eq!(
        (
            pending["needs_confirmation"].clone(),
            pending["preview"]["to"].clone()
        ),
        (json!(true), json!("bob@example.com"))
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing leaves before the person approves"
    );

    let sent = execute(&e.app, "u1", None, "gmail_send", args(true)).await;
    assert_eq!(
        (sent["ok"].clone(), sent["id"].clone()),
        (json!(true), json!("m1"))
    );
    let request = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path == "/gmail/v1/users/me/messages/send")
        .cloned()
        .unwrap();
    assert!(request.head.contains("authorization: bearer at-old"));
    let mime = decode_raw(&request.body);
    assert!(mime.contains("To: bob@example.com\r\n"));
    assert!(
        mime.contains(&format!(
            "Subject: =?UTF-8?B?{}?=",
            STANDARD.encode("Informe ñandú")
        )),
        "{mime}"
    );
    assert!(
        mime.contains("multipart/mixed")
            && mime.contains("filename=\"informe.pdf\"")
            && mime.contains(&STANDARD.encode(b"%PDF-1.4 fake pdf"))
    );

    // A line break in a header would inject another one: refused before anything is sent.
    let before = seen.lock().unwrap().len();
    let injected = execute(
        &e.app,
        "u1",
        None,
        "gmail_send",
        json!({"to":"a@b.c\r\nBcc: spy@evil.example","subject":"x","body":"y","confirmed":true}),
    )
    .await;
    assert_eq!(injected["ok"], false);
    assert!(
        injected["error"]
            .as_str()
            .unwrap()
            .contains("saltos de línea")
    );
    assert_eq!(seen.lock().unwrap().len(), before);
    // An artifact that is not there is an error the model can read, not a crash.
    let missing = execute(
        &e.app,
        "u1",
        None,
        "gmail_send",
        json!({"to":"a@b.c","subject":"x","body":"y","confirmed":true,
            "attachments":[{"artifact_id":"11111111-2222-3333-4444-555555555555","filename":"a.pdf"}]}),
    )
    .await;
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("No existe el artifact")
    );
}

#[tokio::test]
async fn reading_and_organizing_mail_follow_the_gmail_shapes() {
    let message = |id: &str, subject: &str| {
        json!({"id":id,"threadId":"t1","snippet":"hola","labelIds":["INBOX","UNREAD"],
            "payload":{"mimeType":"multipart/mixed","headers":[{"name":"From","value":"Bob <bob@example.com>"},{"name":"Subject","value":subject},{"name":"Date","value":"Mon"}],
                "parts":[{"mimeType":"text/html","body":{"data":URL_SAFE_NO_PAD.encode("<style>p{color:red}</style><p>Hola <b>Ana</b></p><script>x()</script>")}},
                         {"mimeType":"application/pdf","filename":"a.pdf","body":{"attachmentId":"att1","size":10}}]}})
    };
    let (base, seen) = fake(google(move |req| {
        let path = req.path.split('?').next().unwrap();
        match (req.method.as_str(), path) {
            ("GET", "/gmail/v1/users/me/messages") => Some((200, json!({"messages":[{"id":"m1"},{"id":"m2"}]}))),
            ("GET", "/gmail/v1/users/me/messages/m1") => Some((200, message("m1", "Primero"))),
            ("GET", "/gmail/v1/users/me/messages/m2") => Some((200, message("m2", "Segundo"))),
            ("GET", "/gmail/v1/users/me/labels") => Some((
                200,
                json!({"labels":[{"id":"INBOX","name":"INBOX","type":"system"},{"id":"Label_1","name":"Clientes","type":"user"}]}),
            )),
            ("POST", "/gmail/v1/users/me/messages/batchModify") => Some((204, json!(null))),
            _ => None,
        }
    }))
    .await;
    let e = env(Some(&base), true).await;
    connect_directly(&e.app, 3_600_000);
    let found = execute(
        &e.app,
        "u1",
        None,
        "gmail_search",
        json!({"query":"from:bob is:unread","max_results":5}),
    )
    .await;
    assert_eq!(found["count"], 2);
    assert_eq!(
        (
            found["messages"][0]["subject"].as_str(),
            found["messages"][0]["unread"].clone()
        ),
        (Some("Primero"), json!(true))
    );
    let list = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.starts_with("/gmail/v1/users/me/messages?"))
        .cloned()
        .unwrap();
    assert!(
        list.path.contains("maxResults=5") && list.path.contains("q=from%3Abob+is%3Aunread"),
        "{}",
        list.path
    );

    let read = execute(&e.app, "u1", None, "gmail_read", json!({"message_id":"m1"})).await;
    assert_eq!(
        read["body"], "Hola Ana",
        "html without styles, scripts or tags"
    );
    assert_eq!(read["attachments"][0]["attachment_id"], "att1");

    // Organizing is reversible: no confirmation, and label names resolve to ids.
    let done = execute(
        &e.app,
        "u1",
        None,
        "gmail_modify",
        json!({"message_ids":["m1","m2"],"action":"mark_read","add_labels":["clientes"]}),
    )
    .await;
    assert_eq!(
        (done["ok"].clone(), done["count"].clone()),
        (json!(true), json!(2))
    );
    let batch = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.ends_with("/batchModify"))
        .cloned()
        .unwrap();
    let body: Value = serde_json::from_str(&batch.body).unwrap();
    assert_eq!(
        (body["addLabelIds"].clone(), body["removeLabelIds"].clone()),
        (json!(["Label_1"]), json!(["UNREAD"]))
    );
    let unknown = execute(
        &e.app,
        "u1",
        None,
        "gmail_modify",
        json!({"message_ids":["m1"],"add_labels":["nope"]}),
    )
    .await;
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("No existe la etiqueta")
    );
    // System labels cannot be deleted; a made-up action is refused.
    assert!(
        execute(
            &e.app,
            "u1",
            None,
            "gmail_labels",
            json!({"delete":"INBOX"})
        )
        .await["error"]
            .as_str()
            .unwrap()
            .contains("del sistema")
    );
    assert_eq!(
        execute(
            &e.app,
            "u1",
            None,
            "gmail_modify",
            json!({"message_ids":["m1"],"action":"explode"})
        )
        .await["ok"],
        false
    );
}

#[tokio::test]
async fn calendar_invitations_wait_for_confirmation_and_drive_files_land_in_the_persons_folder() {
    let (base, seen) = fake(google(|req| {
        let path = req.path.split('?').next().unwrap();
        match (req.method.as_str(), path) {
            ("POST", "/calendar/v3/calendars/primary/events") => Some((
                200,
                json!({"id":"ev1","summary":"Reunión","start":{"dateTime":"2026-12-01T10:00:00-05:00"},"end":{"dateTime":"2026-12-01T11:00:00-05:00"},"htmlLink":"https://cal/x"}),
            )),
            ("POST", "/calendar/v3/freeBusy") => {
                Some((200, json!({"calendars":{"primary":{"busy":[{"start":"a","end":"b"}]}}})))
            }
            ("GET", "/drive/v3/files") => Some((
                200,
                json!({"files":[{"id":"f1","name":"Contrato O'Brien.pdf","mimeType":"application/pdf","size":"123","webViewLink":"https://d/f1"}]}),
            )),
            ("GET", "/drive/v3/files/doc1") => {
                Some((200, json!({"id":"doc1","name":"Notas","mimeType":"application/vnd.google-apps.document"})))
            }
            ("GET", "/drive/v3/files/doc1/export") => Some((200, json!("texto del documento"))),
            ("POST", "/upload/drive/v3/files") => {
                Some((200, json!({"id":"up1","name":"nota.txt","webViewLink":"https://d/up1"})))
            }
            _ => None,
        }
    }))
    .await;
    let e = env(Some(&base), true).await;
    connect_directly(&e.app, 3_600_000);
    let event = |confirmed: bool| {
        json!({"summary":"Reunión","start":"2026-12-01T10:00:00-05:00","end":"2026-12-01T11:00:00-05:00",
            "attendees":["bob@example.com","no-es-correo"],"add_meet":true,"confirmed":confirmed})
    };
    let pending = execute(&e.app, "u1", None, "gcal_create_event", event(false)).await;
    assert_eq!(pending["needs_confirmation"], true);
    assert_eq!(
        pending["preview"]["attendees"],
        json!(["bob@example.com"]),
        "only real addresses"
    );
    assert!(seen.lock().unwrap().is_empty());
    // Without attendees nobody is emailed, so no confirmation is needed.
    let solo = execute(
        &e.app,
        "u1",
        None,
        "gcal_create_event",
        json!({"summary":"Estudiar","start":"2026-12-02","end":"2026-12-03"}),
    )
    .await;
    assert_eq!(solo["ok"], true);
    let last = seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.path.contains("sendUpdates=none"));
    let sent: Value = serde_json::from_str(&last.body).unwrap();
    assert_eq!(
        sent["start"],
        json!({"date":"2026-12-02"}),
        "a bare date is an all-day event"
    );
    let created = execute(&e.app, "u1", None, "gcal_create_event", event(true)).await;
    assert_eq!(created["event"]["id"], "ev1");
    let invited = seen.lock().unwrap().last().cloned().unwrap();
    assert!(
        invited.path.contains("sendUpdates=all")
            && invited.path.contains("conferenceDataVersion=1")
    );
    assert!(invited.body.contains("hangoutsMeet"));
    assert_eq!(
        execute(
            &e.app,
            "u1",
            None,
            "gcal_delete_event",
            json!({"event_id":"ev1"})
        )
        .await["needs_confirmation"],
        true
    );
    assert_eq!(
        execute(
            &e.app,
            "u1",
            None,
            "gcal_update_event",
            json!({"event_id":"ev1"})
        )
        .await["ok"],
        false,
        "nothing to change"
    );
    let busy = execute(
        &e.app,
        "u1",
        None,
        "gcal_freebusy",
        json!({"time_min":"2026-12-01T00:00:00Z","time_max":"2026-12-02T00:00:00Z"}),
    )
    .await;
    assert_eq!(busy["calendars"]["primary"]["busy"][0]["start"], "a");

    // Drive: the query is escaped, a Google Doc is exported as text and saved where the person can see it.
    let found = execute(
        &e.app,
        "u1",
        None,
        "gdrive_search",
        json!({"query":"O'Brien"}),
    )
    .await;
    assert_eq!(found["files"][0]["size"], 123);
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.starts_with("/drive/v3/files?"))
        .cloned()
        .unwrap();
    let q = query_of(&format!("http://x{}", asked.path))["q"].clone();
    assert_eq!(
        q,
        "trashed = false and (name contains 'O\\'Brien' or fullText contains 'O\\'Brien')"
    );
    let workspace = tempfile::tempdir().unwrap();
    let downloaded = execute(
        &e.app,
        "u1",
        Some(workspace.path()),
        "gdrive_download",
        json!({"file_id":"doc1"}),
    )
    .await;
    assert_eq!(downloaded["ok"], true, "{downloaded}");
    let path = std::path::PathBuf::from(downloaded["path"].as_str().unwrap());
    assert!(
        path.starts_with(workspace.path().join("descargas"))
            && path.to_string_lossy().ends_with("_notas.txt"),
        "{path:?}"
    );
    assert!(path.exists());
    assert!(
        downloaded["text"]
            .as_str()
            .unwrap()
            .contains("texto del documento")
    );
    let uploaded = execute(
        &e.app,
        "u1",
        None,
        "gdrive_upload",
        json!({"name":"nota.txt","content":"hola"}),
    )
    .await;
    assert_eq!(uploaded["id"], "up1");
    let upload = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.starts_with("/upload/drive/v3/files"))
        .cloned()
        .unwrap();
    assert!(
        upload.head.contains("multipart/related; boundary=hive_")
            && upload.body.contains("\"name\":\"nota.txt\"")
            && upload.body.contains("hola")
    );
    assert_eq!(
        execute(&e.app, "u1", None, "gdrive_upload", json!({"name":"x"})).await["ok"],
        false
    );
}

#[test]
fn small_helpers_do_what_the_tools_rely_on() {
    assert_eq!(tools::NAMES.len(), 21);
    assert!(
        is_loopback_host("127.0.0.1:18790")
            && is_loopback_host("localhost")
            && is_loopback_host("[::1]:80")
    );
    assert!(!is_loopback_host("hive.example.com") && !is_loopback_host("proxied.invalid"));
    assert_eq!(
        redirect_uri("127.0.0.1:1234"),
        "http://127.0.0.1:1234/api/google/oauth/callback"
    );
    assert_eq!(
        redirect_uri("hive.example.com"),
        "https://hive.example.com/api/google/oauth/callback"
    );
    // Both kinds of identity are read from the id_token; a broken one yields nothing.
    assert_eq!(
        parse_id_token(Some(&jwt("A@Example.com", "s1", true))),
        (Some("a@example.com".into()), Some("s1".into()), true)
    );
    assert_eq!(parse_id_token(Some("garbage")), (None, None, false));
    assert_eq!(services_covered(&service_scopes("gmail")), vec!["gmail"]);
    assert!(services_covered(&["openid".to_owned()]).is_empty());
    let (verifier, challenge) = pkce();
    assert_eq!(
        challenge,
        URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()))
    );
    assert_eq!(
        encode_pairs(&[("a", "x y"), ("b", "ñ&=")]),
        "a=x+y&b=%C3%B1%26%3D"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_coordinator_is_offered_the_connected_tools_and_google_agents_need_a_connection() {
    let (base, _) = fake(google(|_| None)).await;
    let e = env(Some(&base), true).await;
    let offered = |app: &App| {
        let config = app.selection().unwrap().engine_config;
        let tools: Value = serde_json::from_str(&config).unwrap();
        let names: Vec<String> = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        (names, tools["system"].as_str().unwrap().to_owned())
    };
    // Not connected: the model is not told about tools that would only fail.
    let (names, system) = offered(&e.app);
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("gmail_") || n.starts_with("gcal_") || n.starts_with("gdrive_"))
    );
    assert!(!system.contains("cuenta de Google"));

    connect_directly(&e.app, 3_600_000);
    sync_capabilities(&e.app, "u1", SyncReason::Connect);
    let (names, system) = offered(&e.app);
    assert_eq!(names.iter().filter(|n| tools::is_tool(n)).count(), 21);
    assert!(system.contains("- Gmail\n") && !system.contains("confirmed=true"));
    let groups = e.app.selection_for_user("u1").unwrap().groups;
    let (found, _) = crate::capabilities::search(&e.app, &groups, "correo").unwrap();
    assert!(
        found["instructions"]
            .as_str()
            .unwrap()
            .contains("confirmed=true"),
        "the model is told how confirmation works"
    );
    // One the person switched off in the tools list is not offered.
    let row = e.app.db.col_get("tools", "gmail_send").unwrap();
    let mut doc = row
        .as_ref()
        .map(|r| r.doc.clone())
        .unwrap_or_else(|| json!({"id":"gmail_send","name":"gmail_send"}));
    doc["enabled"] = json!(false);
    e.app
        .db
        .col_put(
            "tools",
            "gmail_send",
            &doc,
            PutOptions {
                expected_version: Some(row.map_or(0, |r| r.version)),
            },
        )
        .unwrap();
    assert!(!offered(&e.app).0.contains(&"gmail_send".to_owned()));

    // A Google specialist cannot be switched on while its service is not connected.
    e.app
        .db
        .col_put(
            "agents",
            "google_mail_agent",
            &json!({"id":"google_mail_agent","name":"Operador de Gmail","role":"worker","enabled":false,"user_id":""}),
            PutOptions::default(),
        )
        .unwrap();
    let enable = |app: &App| {
        crate::management::route(
            app,
            "PUT",
            "/api/agents/google_mail_agent",
            "",
            br#"{"enabled":true}"#,
            "u1",
        )
        .unwrap()
        .unwrap()
        .0
    };
    assert_eq!(enable(&e.app), 200, "connected: allowed");
    let _ = call(&e.app, "POST", "/api/google/disconnect", json!({}));
    e.app.db.col_get("agents", "google_mail_agent").unwrap();
    assert_eq!(enable(&e.app), 409, "not connected: refused");
}

// ─── Specialists: seed, sync with the connection, tools for workers, HTML mail ───────

fn agent(app: &App, id: &str) -> Value {
    app.db.col_get("agents", id).unwrap().unwrap().doc
}
fn set_enabled(app: &App, id: &str, on: bool) {
    let row = app.db.col_get("agents", id).unwrap().unwrap();
    let mut doc = row.doc.clone();
    doc["enabled"] = json!(on);
    app.db
        .col_put(
            "agents",
            id,
            &doc,
            PutOptions {
                expected_version: Some(row.version),
            },
        )
        .unwrap();
}
const GOOGLE_AGENTS: [&str; 3] = [
    "google_mail_agent",
    "google_calendar_agent",
    "google_drive_agent",
];

#[tokio::test]
async fn the_three_google_specialists_are_seeded_off_like_the_ts_catalog_and_never_overwritten() {
    let e = env(None, true).await;
    for id in GOOGLE_AGENTS {
        let a = agent(&e.app, id);
        assert_eq!(
            (
                a["enabled"].clone(),
                a["role"].clone(),
                a["source"].clone(),
                a["user_id"].clone()
            ),
            (json!(false), json!("worker"), json!("catalog"), json!("")),
            "{id}"
        );
        let prompt = a["system_prompt"].as_str().unwrap();
        for part in [
            "# ROL",
            "# QUÉ RECIBES",
            "# CÓMO TRABAJAS",
            "# QUÉ NO HACES",
            "# FORMATO DE ENTREGA",
            "# CRITERIO DE CALIDAD",
        ] {
            assert!(prompt.contains(part), "{id}: {part}");
        }
        assert!(
            a["routing_examples_json"]
                .as_str()
                .unwrap()
                .starts_with('[')
        );
        assert!(
            a["default_acceptance_json"]
                .as_str()
                .unwrap()
                .contains("description")
        );
    }
    let mail = agent(&e.app, "google_mail_agent");
    assert_eq!(mail["tool_allowlist_json"], "[\"gmail_*\"]");
    assert_eq!(mail["skills_json"], "[\"google_gmail\"]");
    assert!(
        mail["tools_json"].as_str().unwrap().contains("gmail_send")
            && !mail["tools_json"].as_str().unwrap().contains("gcal_")
    );
    assert!(
        mail["system_prompt"]
            .as_str()
            .unwrap()
            .contains("SIEMPRE en formato HTML")
    );
    assert!(
        agent(&e.app, "google_calendar_agent")["routing_exclusions_json"]
            .as_str()
            .unwrap()
            .contains("cron")
    );
    // A second boot respects what is there.
    let row = e
        .app
        .db
        .col_get("agents", "google_drive_agent")
        .unwrap()
        .unwrap();
    let mut doc = row.doc.clone();
    doc["description"] = json!("editado a mano");
    e.app
        .db
        .col_put(
            "agents",
            "google_drive_agent",
            &doc,
            PutOptions {
                expected_version: Some(row.version),
            },
        )
        .unwrap();
    crate::seed::ensure(&e.app).unwrap();
    assert_eq!(
        agent(&e.app, "google_drive_agent")["description"],
        "editado a mano"
    );
}

#[tokio::test]
async fn the_specialists_follow_the_connection_and_a_manual_switch_off_survives_a_boot() {
    let (base, _) = fake(google(|_| None)).await;
    let e = env(Some(&base), true).await;
    let enabled = |app: &App| GOOGLE_AGENTS.map(|id| agent(app, id)["enabled"] == true);
    assert_eq!(enabled(&e.app), [false, false, false]);
    // Connecting turns on what is connected (Gmail, Calendar and Drive here) and the tools with it.
    connect_directly(&e.app, 3_600_000);
    sync_capabilities(&e.app, "u1", SyncReason::Connect);
    assert_eq!(enabled(&e.app), [true, true, true]);
    // A manual switch-off of something connected is respected at boot.
    set_enabled(&e.app, "google_calendar_agent", false);
    sync_capabilities(&e.app, "u1", SyncReason::Boot);
    assert_eq!(enabled(&e.app), [true, false, true]);
    // Disconnecting turns everything off.
    assert_eq!(
        call(&e.app, "POST", "/api/google/disconnect", json!({})).0,
        200
    );
    assert_eq!(enabled(&e.app), [false, false, false]);
    assert_eq!(
        e.app
            .db
            .col_get("tools", "gmail_send")
            .unwrap()
            .unwrap()
            .doc["active"],
        false
    );
}

#[tokio::test]
async fn an_existing_connection_is_adopted_once_at_boot() {
    let e = env(None, true).await;
    connect_directly(&e.app, 3_600_000); // connected before the specialists existed on
    sync_capabilities(&e.app, "u1", SyncReason::Boot);
    assert!(
        GOOGLE_AGENTS
            .iter()
            .all(|id| agent(&e.app, id)["enabled"] == true),
        "adopted"
    );
    assert_eq!(
        e.app
            .db
            .col_get("system_settings", "google_capabilities")
            .unwrap()
            .unwrap()
            .doc["initialized"],
        true
    );
    set_enabled(&e.app, "google_mail_agent", false);
    sync_capabilities(&e.app, "u1", SyncReason::Boot);
    assert_eq!(
        agent(&e.app, "google_mail_agent")["enabled"],
        false,
        "never reactivated afterwards"
    );
}

#[tokio::test]
async fn enabling_a_specialist_without_its_service_is_refused_with_needs_google() {
    let e = env(None, true).await;
    let put = |id: &str| {
        crate::management::route(
            &e.app,
            "PUT",
            &format!("/api/agents/{id}"),
            "",
            br#"{"enabled":true}"#,
            "u1",
        )
        .unwrap()
        .unwrap()
    };
    let (code, body) = put("google_mail_agent");
    assert_eq!(code, 409);
    assert_eq!(
        (body["needs_google"].clone(), body["ok"].clone()),
        (json!(true), json!(false))
    );
    connect_directly(&e.app, 3_600_000);
    assert_eq!(put("google_mail_agent").0, 200);
}

#[tokio::test]
async fn a_specialist_is_offered_only_its_allowlisted_google_tools_for_connected_services() {
    let (base, _) = fake(google(|_| None)).await;
    let e = env(Some(&base), true).await;
    let mail = agent(&e.app, "google_mail_agent");
    assert!(agent_allows(&mail, "gmail_send") && !agent_allows(&mail, "gcal_create_event"));
    assert!(agent_allows(
        &json!({"role":"coordinator"}),
        "gdrive_upload"
    ));
    assert!(
        !agent_allows(&json!({"role":"worker"}), "gmail_send"),
        "no allowlist, no Google"
    );
    assert!(
        worker_specs(&e.app, "u1", &mail).is_empty(),
        "not connected: nothing"
    );
    connect_directly(&e.app, 3_600_000);
    sync_capabilities(&e.app, "u1", SyncReason::Connect);
    let offered = |id: &str| -> Vec<String> {
        let config = e
            .app
            .selection_for_user_agent("u1", id)
            .unwrap()
            .engine_config;
        let v: Value = serde_json::from_str(&config).unwrap();
        v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let gmail = offered("google_mail_agent");
    assert!(
        gmail.len() > 5 && gmail.iter().all(|n| n.starts_with("gmail_")),
        "{gmail:?}"
    );
    assert!(
        offered("google_drive_agent")
            .iter()
            .all(|n| n.starts_with("gdrive_"))
    );
    let config: Value = serde_json::from_str(
        &e.app
            .selection_for_user_agent("u1", "google_calendar_agent")
            .unwrap()
            .engine_config,
    )
    .unwrap();
    assert!(
        config["system"]
            .as_str()
            .unwrap()
            .contains("needs_confirmation")
    );
}

#[tokio::test]
async fn mail_leaves_as_html_with_a_text_alternative_and_attaches_workspace_files_by_path() {
    let (base, seen) = fake(google(|req| {
        (req.path == "/gmail/v1/users/me/messages/send")
            .then(|| (200, json!({"id":"m1","threadId":"t1"})))
    }))
    .await;
    let e = env(Some(&base), true).await;
    connect_directly(&e.app, 3_600_000);
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("informe.pdf"), "%PDF-1.4 hola").unwrap();
    let send = |body: &str, attachments: Value| {
        let args = json!({"to":"x@y.z","subject":"Informe","body":body,"confirmed":true,"attachments":attachments});
        let app = e.app.clone();
        let ws = ws.path().to_owned();
        async move { execute(&app, "u1", Some(&ws), "gmail_send", args).await }
    };
    let r = send(
        "Hola\n\nAdjunto el informe <b>ya</b>",
        json!([{"path":"informe.pdf"}]),
    )
    .await;
    assert_eq!(r["ok"], true, "{r}");
    let mime = decode_raw(
        &seen
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.path.ends_with("/messages/send"))
            .unwrap()
            .body
            .clone(),
    );
    for part in [
        "multipart/mixed",
        "multipart/alternative",
        "Content-Type: text/html; charset=UTF-8",
        "Content-Type: text/plain; charset=UTF-8",
        "filename=\"informe.pdf\"",
        "Content-Type: application/pdf",
    ] {
        assert!(mime.contains(part), "{part} en {mime}");
    }
    assert!(mime.contains(&STANDARD.encode(b"%PDF-1.4 hola")));
    // Plain text becomes paragraphs; HTML keeps its markup and gets a text version.
    assert!(tools::to_html_body_for_test("Uno\n\nDos & tres"));
    assert_eq!(
        tools::html_to_text_for_test(
            "<p>Hola <a href=\"https://x.y\">ahí</a></p><style>p{}</style>"
        ),
        "Hola ahí (https://x.y)"
    );
    // Nothing leaves the workspace.
    let out = send("x", json!([{"path":"../fuera.txt"}])).await;
    assert_eq!(out["ok"], false);
    let none = send("x", json!([{"filename":"a.txt"}])).await;
    assert!(
        none["error"]
            .as_str()
            .unwrap()
            .contains("artifact_id o path")
    );
}

/// The Google tools a specialist is offered.
fn worker_specs(app: &App, user: &str, agent: &Value) -> Vec<Value> {
    specs(&connected_services(app, user))
        .into_iter()
        .filter(|tool| agent_allows(agent, tool["name"].as_str().unwrap()))
        .collect()
}
