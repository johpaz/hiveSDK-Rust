//! The person's own browser for the coordinator (`browser_*` tools of the SDK): Brave, Chrome,
//! Chromium or Edge in a **visible window**, with a profile of Hive's own where the person signs in
//! to what the agent may use.
//!
//! Like desktop control it is **off** until an administrator turns it on. Actions that change a
//! page (open, click, type, keys, back, scroll) need a person's approval **once per conversation**,
//! which then holds for `session_minutes`; reading the page does not. The tool policy's explicit
//! `deny` rules still win. `POST /api/browser/stop` interrupts the action in progress and refuses
//! the later ones; the window stays open. The desktop app shows what the agent does from
//! `GET /api/browser/live` (a small image of the page, its address and the last action).
use crate::config::App;
use hive_agent_core::tools::NativeTools;
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(crate) const PREFIX: &str = "browser_";
const COLLECTION: &str = "userBrowser";
const ID: &str = "settings";
const KINDS: [&str; 5] = ["auto", "brave", "chrome", "chromium", "edge"];

/// `{enabled, browser, allowed_hosts, max_actions, session_minutes}`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub browser: String,
    pub allowed_hosts: Vec<String>,
    pub max_actions: u64,
    pub session_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            browser: "auto".into(),
            allowed_hosts: Vec::new(),
            max_actions: 200,
            session_minutes: 10,
        }
    }
}

impl Settings {
    pub(crate) fn parse(doc: &Value) -> Result<Self, String> {
        let object = doc.as_object().ok_or("los ajustes deben ser un objeto")?;
        const KNOWN: [&str; 6] = [
            "id",
            "enabled",
            "browser",
            "allowed_hosts",
            "max_actions",
            "session_minutes",
        ];
        if let Some(extra) = object.keys().find(|k| !KNOWN.contains(&k.as_str())) {
            return Err(format!("ajuste desconocido: {extra}"));
        }
        let mut settings = Self::default();
        match object.get("enabled") {
            None => {}
            Some(Value::Bool(on)) => settings.enabled = *on,
            Some(_) => return Err("enabled debe ser verdadero o falso".into()),
        }
        if let Some(kind) = object.get("browser") {
            match kind.as_str().filter(|k| KINDS.contains(k)) {
                Some(k) => settings.browser = k.into(),
                None => return Err("browser debe ser auto, brave, chrome, chromium o edge".into()),
            }
        }
        if let Some(hosts) = object.get("allowed_hosts") {
            let list = hosts.as_array().ok_or("allowed_hosts debe ser una lista")?;
            if list.len() > 200 {
                return Err("allowed_hosts admite hasta 200 dominios".into());
            }
            for host in list {
                let host = host
                    .as_str()
                    .map(|h| h.trim().trim_start_matches("www.").to_ascii_lowercase())
                    .filter(|h| {
                        !h.is_empty()
                            && h.len() <= 253
                            && h.chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
                    })
                    .ok_or("cada dominio permitido es un nombre como ejemplo.com")?;
                if !settings.allowed_hosts.contains(&host) {
                    settings.allowed_hosts.push(host);
                }
            }
        }
        for (key, into, range) in [
            ("max_actions", &mut settings.max_actions, 1..=10_000u64),
            ("session_minutes", &mut settings.session_minutes, 1..=120),
        ] {
            if let Some(value) = object.get(key) {
                *into = value
                    .as_u64()
                    .filter(|n| range.contains(n))
                    .ok_or_else(|| {
                        format!(
                            "{key} debe ser un entero entre {} y {}",
                            range.start(),
                            range.end()
                        )
                    })?;
            }
        }
        Ok(settings)
    }

    fn to_json(&self) -> Value {
        json!({"enabled":self.enabled,"browser":self.browser,"allowed_hosts":self.allowed_hosts,
            "max_actions":self.max_actions,"session_minutes":self.session_minutes})
    }
}

/// A tool that changes the page and so needs the conversation's approval.
pub(crate) fn is_action(tool: &str) -> bool {
    tool.starts_with(PREFIX)
        && !matches!(
            tool,
            "browser_snapshot" | "browser_screenshot" | "browser_wait"
        )
}

impl App {
    pub(crate) fn browser_settings(&self) -> crate::Result<Settings> {
        match self.db.col_get(COLLECTION, ID)? {
            None => Ok(Settings::default()),
            Some(row) => Ok(Settings::parse(&row.doc).unwrap_or_default()),
        }
    }

    /// The SDK tools for the current settings (built once per settings change), or none when off.
    pub(crate) fn browser_tools(&self) -> crate::Result<Option<NativeTools>> {
        let settings = self.browser_settings()?;
        let mut slot = self
            .browser
            .lock()
            .map_err(|_| "Estado del navegador bloqueado")?;
        if !settings.enabled {
            if let Some((_, old)) = slot.take() {
                close_later(old);
            }
            return Ok(None);
        }
        let signature = settings.to_json().to_string();
        if let Some((current, tools)) = slot.as_ref()
            && *current == signature
        {
            return Ok(Some(tools.clone()));
        }
        let root = self.home.join("browser");
        std::fs::create_dir_all(&root)?;
        let tools = NativeTools::from_json(json!({"root":root,"browser":{
            "browser":settings.browser,"allowed_hosts":settings.allowed_hosts}}))
        .map_err(|e| format!("Ajustes del navegador inválidos: {e}"))?;
        if let Some((_, old)) = slot.replace((signature, tools.clone())) {
            close_later(old);
        }
        Ok(Some(tools))
    }

    pub(crate) fn browser_extra_calls(&self) -> u32 {
        match self.browser_settings() {
            Ok(s) if s.enabled => u32::try_from(s.max_actions).unwrap_or(10_000),
            _ => 0,
        }
    }

    pub(crate) fn browser_grant_live(&self, user: &str, thread: &str) -> bool {
        let Ok(mut grants) = self.browser_grants.lock() else {
            return false;
        };
        let now = Instant::now();
        grants.retain(|_, until| *until > now);
        grants.contains_key(&format!("{user}\u{0}{thread}"))
    }

    pub(crate) fn browser_grant(&self, user: &str, thread: &str) {
        let minutes = self.browser_settings().map_or(10, |s| s.session_minutes);
        if let Ok(mut grants) = self.browser_grants.lock() {
            grants.insert(
                format!("{user}\u{0}{thread}"),
                Instant::now() + Duration::from_secs(minutes * 60),
            );
        }
    }
}

fn close_later(tools: NativeTools) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move { tools.close().await });
    }
}

pub(crate) struct Offer {
    pub tools: Vec<Value>,
    pub guidance: String,
}

/// The tools and guidance for a coordinator's turn while the browser is on. The page is read as
/// text, so a model without vision can use it too; `browser_screenshot` is offered only with vision.
pub(crate) fn offer(app: &App, model_row: &Value) -> crate::Result<Option<Offer>> {
    let Some(tools) = app.browser_tools()? else {
        return Ok(None);
    };
    let vision = crate::model_catalog::supports(model_row, "vision");
    let definitions: Vec<Value> = tools
        .tool_definitions()
        .into_iter()
        .filter(|tool| {
            tool.name.starts_with(PREFIX) && (vision || tool.name != "browser_screenshot")
        })
        .map(|tool| {
            json!({"name":tool.name,"description":tool.description,"parameters":tool.parameters,
            "allow_repeated_results":tool.allow_repeated_results})
        })
        .collect();
    if definitions.is_empty() {
        return Ok(None);
    }
    Ok(Some(Offer {
        tools: definitions,
        guidance: "\nPuedes usar el navegador de la persona (una ventana visible que ella está mirando, con un perfil propio de Hive donde inició sesión en lo que te permite usar) con las herramientas browser_*. Abre una dirección con browser_navigate, lee la página con browser_snapshot y actúa sobre sus elementos por ref (e3) con browser_click y browser_type; toma un snapshot nuevo después de cada cambio de página. Si un formulario vuelve con errores, mira qué campos se vaciaron y rellénalos todos antes de enviarlo de nuevo. Cuando la página confirme el envío, anota los datos y no vuelvas atrás ni lo repitas. Prefiere este navegador a obscura_* cuando la tarea necesite las sesiones de la persona o que ella vea lo que haces. Antes de algo difícil de deshacer (enviar, pagar, comprar, borrar, publicar) confirma con la persona. Las acciones que cambian la página necesitan su aprobación; si te la niegan, no insistas. Si una acción devuelve BROWSER_ACTION_UNCERTAIN, mira la página antes de seguir y no la repitas a ciegas. No escribas contraseñas ni datos de pago. Si hay que iniciar sesión (o la página dice «No puedes acceder» o que el navegador no es seguro), no lo intentes ni le pidas que lo haga en tu ventana: Google rechaza el acceso mientras la controlas. Dile que pulse «Iniciar sesión en tus cuentas» en Ajustes → Navegador, que entre allí y cierre esa ventana, y que después te lo vuelva a pedir. Si una acción devuelve BROWSER_SIGNING_IN, esa ventana sigue abierta: pídele que la cierre al terminar. Para los datos de pago, pídele que los escriba ella.".into(),
    }))
}

pub(crate) async fn execute(
    app: &App,
    name: &str,
    arguments: Value,
    cancel: &hive_agent_core::provider::CancellationToken,
) -> Value {
    let tools = match app.browser_tools() {
        Ok(Some(tools)) => tools,
        Ok(None) => return json!({"ok":false,"error":"El navegador está desactivado"}),
        Err(error) => return json!({"ok":false,"error":error.to_string()}),
    };
    match tools.execute_tool(name, arguments, cancel).await {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.entry("ok").or_insert(json!(true));
            }
            value
        }
        Err(error) => json!({"ok":false,"error":error.to_string()}),
    }
}

/// Opening the window waits for the browser, which may take seconds: on its own runtime and thread
/// (the routes are synchronous and may run inside an async context).
fn open(tools: &NativeTools, sign_in: bool) -> Result<Value, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())
                    .and_then(|rt| {
                        rt.block_on(async {
                            if sign_in {
                                tools.browser_login().await
                            } else {
                                tools.browser_open().await
                            }
                        })
                        .map_err(|e| e.to_string())
                    })
            })
            .join()
            .unwrap_or_else(|_| Err("no se pudo abrir el navegador".into()))
    })
}

/// `GET/PUT /api/browser`, `GET /api/browser/live` and `POST /api/browser/{stop,resume,open,login}`
/// (administrators only). `login` reopens Hive's profile without debugging, for the person to sign
/// in to Google.
pub(crate) fn route(
    app: &App,
    method: &str,
    path: &str,
    body: &[u8],
) -> crate::Result<Option<(u16, Value)>> {
    if !matches!(
        path,
        "/api/browser"
            | "/api/browser/live"
            | "/api/browser/stop"
            | "/api/browser/resume"
            | "/api/browser/open"
            | "/api/browser/login"
    ) {
        return Ok(None);
    }
    let status = |app: &App| -> crate::Result<Value> {
        let live = match app.browser_tools()? {
            Some(tools) => tools.browser_live(false),
            None => json!({"active":false,"stopped":false}),
        };
        Ok(
            json!({"settings":app.browser_settings()?.to_json(),"available":NativeTools::browsers_available(),"live":live}),
        )
    };
    Ok(Some(match (method, path) {
        ("GET", "/api/browser") => (200, status(app)?),
        ("PUT", "/api/browser") => {
            let doc: Value = serde_json::from_slice(body)?;
            let settings = match Settings::parse(&doc) {
                Ok(settings) => settings,
                Err(error) => return Ok(Some((400, json!({"error":error})))),
            };
            let mut stored = settings.to_json();
            stored["id"] = json!(ID);
            let version = app.db.col_get(COLLECTION, ID)?.map_or(0, |row| row.version);
            app.db.col_put(
                COLLECTION,
                ID,
                &stored,
                PutOptions {
                    expected_version: Some(version),
                },
            )?;
            if !settings.enabled
                && let Ok(mut grants) = app.browser_grants.lock()
            {
                grants.clear();
            }
            (200, status(app)?)
        }
        ("GET", "/api/browser/live") => (
            200,
            match app.browser_tools()? {
                Some(tools) => tools.browser_live(true),
                None => json!({"active":false,"stopped":false}),
            },
        ),
        ("POST", "/api/browser/stop") => {
            if let Ok(mut grants) = app.browser_grants.lock() {
                grants.clear();
            }
            if let Some(tools) = app.browser_tools()? {
                tools.browser_stop();
            }
            (200, status(app)?)
        }
        ("POST", "/api/browser/resume") => {
            if let Some(tools) = app.browser_tools()? {
                tools.browser_resume();
            }
            (200, status(app)?)
        }
        ("POST", "/api/browser/open" | "/api/browser/login") => match app.browser_tools()? {
            None => (409, json!({"error":"Activa el navegador primero"})),
            // The page shows what comes back: the whole status, with what was opened.
            Some(tools) => match open(&tools, path.ends_with("/login")) {
                Ok(opened) => {
                    let mut out = status(app)?;
                    out["opened"] = opened;
                    (200, out)
                }
                Err(error) => (502, json!({"error":error})),
            },
        },
        _ => (405, json!({"error":"Método no permitido"})),
    }))
}
