//! Canonical HiveDB settings. Reads redact secrets; edits use versioned writes.
use crate::{
    Result,
    config::{self, App},
    server,
};
use hivedb_core::{ColOp, PutOptions};
use serde_json::{Value, json};
use std::collections::HashMap;
type Reply = Option<(u16, Value)>;
fn ok(value: Value) -> Result<Reply> {
    Ok(Some((200, value)))
}
fn fail(status: u16, message: &str) -> Result<Reply> {
    Ok(Some((status, json!({"ok":false,"error":message}))))
}
pub(crate) fn owner(app: &App) -> Result<String> {
    Ok(config::string(
        config::docs(&app.db, "users")?
            .first()
            .ok_or("Sin usuario")?,
        "id",
    )?
    .into())
}
pub(crate) fn owned(row: &Value, user: &str) -> bool {
    config::row_owner(row).is_none_or(|id| id == user)
}
pub(crate) fn patch(
    app: &App,
    col: &str,
    id: &str,
    body: &Value,
    mapping: &[(&str, &str)],
) -> Result<bool> {
    Ok(hive_agent_core::services::patch_fields(
        &app.db, col, id, body, mapping,
    )?)
}
/// Why an agent's provider and model cannot be saved, if they cannot: they go together, and the
/// model must be an enabled language model of that provider. Neither is fine (the agent keeps its own).
fn engine_refused(app: &App, body: &Value) -> Result<Option<&'static str>> {
    Ok(
        match (body["providerId"].as_str(), body["modelId"].as_str()) {
            (Some(provider), Some(model)) => {
                (!app.db.col_get("models", model)?.is_some_and(|row| {
                    row.doc["provider_id"] == provider
                        && row.doc["enabled"] == true
                        && row.doc["model_type"]
                            .as_str()
                            .is_none_or(|kind| kind == "llm")
                }))
                .then_some("Selecciona un modelo de lenguaje habilitado para el agente")
            }
            (None, None) => None,
            _ => Some("Selecciona proveedor y modelo de lenguaje"),
        },
    )
}
fn parse(body: &[u8]) -> Result<Value> {
    if body.is_empty() {
        Ok(json!({}))
    } else {
        Ok(serde_json::from_slice(body)?)
    }
}
/// The channel types this gateway has a connection adapter for.
const ADAPTERS: [&str; 5] = ["telegram", "discord", "slack", "whatsapp", "whatsapp_qr"];
/// The types that need no adapter: the gateway itself serves them.
const BUILT_IN: [&str; 1] = ["webchat"];
/// What a channel is doing right now: what its adapter reports, or — for a webhook channel, which
/// has no connection to watch — whether its stored configuration is usable. A channel that is
/// switched off is not doing anything, whatever its adapter said before it stopped.
fn live_state(app: &App, channel: &Value, id: &str, live: &HashMap<String, Value>) -> Value {
    if channel["enabled"] != true || channel["active"] != true {
        return json!({"status":"disconnected","error":null});
    }
    if let Some(state) = live.get(id) {
        return state.clone();
    }
    let kind = channel["type"].as_str().unwrap_or_default();
    if kind == "whatsapp" {
        return crate::whatsapp::status(app, id);
    }
    if !ADAPTERS.contains(&kind) && !BUILT_IN.contains(&kind) {
        return json!({"status":"disconnected","error":"Adaptador de canal pendiente en Rust"});
    }
    json!({"status":"disconnected","error":null})
}
pub(crate) fn route(
    app: &App,
    method: &str,
    path: &str,
    raw_query: &str,
    body: &[u8],
    acting_as: &str,
) -> Result<Reply> {
    let supported = matches!(
        path,
        "/api/providers"
            | "/api/channels"
            | "/api/tools"
            | "/api/skills"
            | "/api/mcp/servers"
            | "/api/ethics"
            | "/api/ethics/activate"
            | "/api/users"
            | "/api/user/settings"
            | "/api/agents"
    ) || [
        "/api/providers/",
        "/api/models/",
        "/api/agents/",
        "/api/channels/",
        "/api/tools/",
        "/api/skills/",
    ]
    .iter()
    .any(|p| path.starts_with(p));
    if !supported || path == "/api/agents/proposals" {
        return Ok(None);
    }
    if method == "POST" && path.starts_with("/api/providers/") && path.ends_with("/sync-models") {
        let id = server::decode(
            path.trim_start_matches("/api/providers/")
                .trim_end_matches("/sync-models"),
        )?;
        return Ok(Some(match crate::model_catalog::sync(app, &id) {
            Ok(value) => (200, value),
            Err(e) => (400, json!({"ok":false,"error":e.to_string()})),
        }));
    }
    // Gets an agent's model ready (Hive Agents loads it; that takes a while): the app shows a loader until
    // this answers. Outside the configuration lock, so a slow load never holds up the rest of the gateway.
    if method == "POST" && path.starts_with("/api/agents/") && path.ends_with("/prepare") {
        let id = server::decode(
            path.trim_start_matches("/api/agents/")
                .trim_end_matches("/prepare"),
        )?;
        // The coordinator is the user's own selection; a specialist, the one asked for by id.
        let coordinator = app
            .selection_for_user(acting_as)
            .ok()
            .filter(|s| s.agent["id"] == id.as_str());
        let selection =
            match coordinator.map_or_else(|| app.selection_for_user_agent(acting_as, &id), Ok) {
                Ok(selection) => selection,
                Err(e) => return Ok(Some((400, json!({"ok":false,"error":e.to_string()})))),
            };
        let config: Value = serde_json::from_str(&selection.engine_config)?;
        let model = config["model"].as_str().unwrap_or_default().to_owned();
        let provider = selection.provider;
        let started = std::time::Instant::now();
        let prepared =
            crate::integrations::blocking(async move { Ok(provider.prepare_model(&model).await?) });
        return Ok(Some(match prepared {
            Ok(mounted) => (
                200,
                json!({"ok":true,"mounted":mounted,"providerId":selection.provider_id,
                "modelId":selection.model_id,"elapsedMs":started.elapsed().as_millis() as u64}),
            ),
            Err(e) => (
                502,
                json!({"ok":false,"providerId":selection.provider_id,
                "modelId":selection.model_id,"error":e.to_string()}),
            ),
        }));
    }
    // Reads (GET) run side by side; anything that changes configuration is exclusive.
    let (_shared, _exclusive) = if method == "GET" {
        (
            Some(
                app.activity_lock
                    .read()
                    .map_err(|_| "Configuración bloqueada")?,
            ),
            None,
        )
    } else {
        (
            None,
            Some(
                app.activity_lock
                    .write()
                    .map_err(|_| "Configuración bloqueada")?,
            ),
        )
    };
    let user = acting_as.to_owned();
    let query = server::query(raw_query)?;
    let body = parse(body)?;
    if method == "GET" {
        match path {
            "/api/providers" => {
                let mut models = config::docs(&app.db, "models")?;
                crate::model_defaults::annotate(app, &mut models)?;
                let mut providers = vec![];
                for p in config::docs(&app.db, "providers")? {
                    let id = config::string(&p, "id")?;
                    let has_key = app
                        .db
                        .col_get("secrets", &format!("provider:{id}:api_key"))?
                        .is_some();
                    providers.push(json!({"id":id,"name":p["name"].as_str().unwrap_or(id),"base_url":p["base_url"].as_str().map(crate::integrations::safe_url),"category":p["category"].as_str().unwrap_or("llm"),"enabled":p["enabled"]==true,"active":p["active"]==true,"has_api_key":has_key,"masked_api_key":if has_key {Some("••••••••")}else{None},"models":models.iter().filter(|m|m["provider_id"]==id).cloned().collect::<Vec<_>>()}));
                }
                return ok(json!({"providers":providers}));
            }
            "/api/agents" => return ok(json!({"agents":crate::activity::agents(&app.db,&user)?})),
            "/api/channels" => {
                let live: HashMap<String, Value> = app
                    .channel_status
                    .lock()
                    .map(|all| all.clone())
                    .unwrap_or_default();
                let mut rows = vec![];
                for channel in config::docs(&app.db, "channels")?
                    .into_iter()
                    .filter(|channel| owned(channel, &user))
                {
                    let id = config::string(&channel, "id")?;
                    let raw = channel["config"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .unwrap_or_else(|| channel["config"].clone());
                    let configured = raw.as_object().is_some_and(|obj| !obj.is_empty())
                        || app
                            .db
                            .col_get("secrets", &format!("channel:{id}:config"))?
                            .is_some();
                    let state = live_state(app, &channel, id, &live);
                    rows.push(json!({"id":id,"type":channel["type"],"enabled":channel["enabled"]==true,"active":channel["active"]==true,"status":state["status"],"error":state["error"],"isConfigured":configured,"voice":channel_choices(app,id)}));
                }
                return ok(json!({"channels":rows}));
            }
            "/api/tools" => {
                // The runtime's tool names are built once for the whole list, not once per row.
                let runtime: std::collections::HashSet<String> = crate::panel::specs()
                    .iter()
                    .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                    .collect();
                return ok(
                    json!({"tools":config::docs(&app.db,"tools")?.iter().map(|row|json!({"id":row["id"],"name":row["name"],"description":row["description"],"category":row["category"],"enabled":row["enabled"],"active":row["active"],"runtime_available":row["id"]=="task_delegate" || row["id"].as_str().is_some_and(|id|runtime.contains(id))})).collect::<Vec<_>>()}),
                );
            }
            "/api/skills" => {
                let mut rows = config::docs(&app.db, "skills")?;
                for row in &mut rows {
                    for key in ["tools", "triggers"] {
                        if let Some(list) = row[key].as_array() {
                            row[key] = json!(
                                list.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(",")
                            );
                        }
                    }
                }
                return ok(json!({"skills":rows}));
            }
            "/api/ethics" => return ok(json!({"ethics":config::docs(&app.db,"ethics")?})),
            "/api/mcp/servers" => {
                return ok(json!(crate::mcp_servers::status_rows(app)));
            }
            "/api/users" => {
                let rows=config::docs(&app.db,"users")?.into_iter().filter(|r|r["id"]==user).map(|r|json!({"id":r["id"],"name":r["name"],"email":r["email"],"language":r["language"],"timezone":r["timezone"],"occupation":r["occupation"],"notes":r["notes"],"preferred_cron_channel":r["preferred_cron_channel"]})).collect::<Vec<_>>();
                return ok(json!({"users":rows}));
            }
            _ => {}
        }
    }
    if path == "/api/user/settings" && method == "PATCH" {
        if query.get("userId").is_some_and(|id| id != &user) {
            return fail(404, "Usuario desconocido");
        }
        patch(
            app,
            "users",
            &user,
            &body,
            &[
                ("name", "name"),
                ("email", "email"),
                ("language", "language"),
                ("timezone", "timezone"),
                ("occupation", "occupation"),
                ("notes", "notes"),
                ("preferred_cron_channel", "preferred_cron_channel"),
            ],
        )?;
        return ok(json!({"ok":true}));
    }
    if path == "/api/ethics/activate" && method == "POST" {
        let Some(id) = body["ethicsId"].as_str() else {
            return fail(400, "Falta ethicsId");
        };
        if !patch(
            app,
            "ethics",
            id,
            &json!({"active":body["active"],"enabled":body["active"]}),
            &[("active", "active"), ("enabled", "enabled")],
        )? {
            return fail(404, "Protocolo desconocido");
        }
        return ok(json!({"success":true}));
    }
    if path == "/api/agents" && method == "POST" {
        let Some(name) = body["name"].as_str().filter(|s| !s.trim().is_empty()) else {
            return fail(400, "El agente necesita un nombre");
        };
        if let Some(refused) = engine_refused(app, &body)? {
            return fail(400, refused);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let coordinator = config::docs(&app.db, "agents")?
            .iter()
            .any(|a| owned(a, &user) && a["role"] == "coordinator");
        let prompt = match body["systemPrompt"].as_str().unwrap_or("") {
            written if coordinator || !written.trim().is_empty() => written,
            _ => crate::coordinator::PROMPT.trim(),
        };
        let doc = json!({"id":id,"user_id":user,"name":name.trim(),"description":body["description"].as_str().unwrap_or(""),"system_prompt":prompt,"tone":"friendly","role":if coordinator{"worker"}else{"coordinator"},"enabled":true,"provider_id":body["providerId"],"model_id":body["modelId"],"workspace":body["workspace"],"max_iterations":10,"created_at":server::now()});
        app.db.col_put(
            "agents",
            &id,
            &doc,
            PutOptions {
                expected_version: Some(0),
            },
        )?;
        return ok(json!({"ok":true,"agentId":id,"agent":doc}));
    }
    if path == "/api/channels" && method == "POST" {
        let Some(kind) = body["type"].as_str().filter(|s| {
            matches!(
                *s,
                "telegram" | "discord" | "whatsapp" | "whatsapp_qr" | "slack" | "webchat"
            )
        }) else {
            return fail(400, "Tipo de canal inválido");
        };
        let id = uuid::Uuid::new_v4().to_string();
        let secret = format!("channel:{id}:config");
        config::store_secret(app, &secret, &body["config"].to_string())?;
        app.db.col_put("channels",&id,&json!({"id":id,"type":kind,"user_id":user,"active":true,"enabled":true,"config":"{}","created_at":server::now()}),PutOptions{expected_version:Some(0)})?;
        return ok(json!({"ok":true,"id":id,"status":"disconnected"}));
    }
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    if parts.len() >= 3 && parts[0] == "api" {
        let id = server::decode(parts[2])?;
        let action = parts.get(3).copied().unwrap_or("");
        let col = parts[1];
        if col == "agents" && method == "PUT" {
            let Some(row) = app.db.col_get("agents", &id)? else {
                return fail(404, "Agente desconocido");
            };
            if !owned(&row.doc, &user) {
                return fail(404, "Agente desconocido");
            }
            // The Google specialists only make sense while their service is connected.
            if body.get("enabled").is_some_and(|e| *e == true)
                && let Some(service) = crate::google::service_of_agent(&id)
                && !crate::google::connected_services(app, &user).contains(&service)
            {
                return Ok(Some((
                    409,
                    json!({"ok":false,"error":"Conecta tu cuenta de Google en Ajustes → Perfil para activar este agente.","needs_google":true}),
                )));
            }
            if body
                .get("maxIterations")
                .is_some_and(|n| n.as_u64().is_none_or(|n| !(1..=200).contains(&n)))
            {
                return fail(400, "Iteraciones entre 1 y 200");
            }
            if body
                .get("role")
                .is_some_and(|role| !matches!(role.as_str(), Some("coordinator" | "worker")))
            {
                return fail(400, "Rol inválido");
            }
            if let Some(refused) = engine_refused(app, &body)? {
                return fail(400, refused);
            }
            patch(
                app,
                "agents",
                &id,
                &body,
                &[
                    ("name", "name"),
                    ("description", "description"),
                    ("systemPrompt", "system_prompt"),
                    ("tone", "tone"),
                    ("enabled", "enabled"),
                    ("role", "role"),
                    ("maxIterations", "max_iterations"),
                    ("providerId", "provider_id"),
                    ("modelId", "model_id"),
                ],
            )?;
            return ok(json!({"ok":true}));
        }
        if col == "providers" && matches!(method, "PUT" | "POST") {
            if app.db.col_get("providers", &id)?.is_none() {
                return fail(404, "Proveedor desconocido");
            }
            if method == "PUT" {
                if let Some(key) = body["apiKey"].as_str().filter(|s| !s.trim().is_empty()) {
                    config::store_secret(app, &format!("provider:{id}:api_key"), key.trim())?;
                }
                if body["clearApiKey"] == true {
                    app.db.col_batch(&[ColOp::Delete {
                        collection: "secrets".into(),
                        id: format!("provider:{id}:api_key"),
                    }])?;
                }
                patch(
                    app,
                    "providers",
                    &id,
                    &body,
                    &[
                        ("name", "name"),
                        ("base_url", "base_url"),
                        ("baseUrl", "base_url"),
                        ("enabled", "enabled"),
                        ("active", "active"),
                    ],
                )?;
                return ok(json!({"ok":true}));
            }
            if action == "toggle" {
                let Some(active) = body["active"].as_bool() else {
                    return fail(400, "Falta active");
                };
                patch(
                    app,
                    "providers",
                    &id,
                    &json!({"active":active,"enabled":active}),
                    &[("active", "active"), ("enabled", "enabled")],
                )?;
                return ok(json!({"ok":true,"active":active}));
            }
        }
        if col == "models" && action == "default" && method == "POST" {
            let purpose = body["purpose"].as_str().unwrap_or_default();
            return Ok(Some(match crate::model_defaults::set(app, &id, purpose) {
                Ok(()) => (200, json!({"ok":true})),
                Err(e) => (400, json!({"ok":false,"error":e.to_string()})),
            }));
        }
        if action == "toggle"
            && method == "POST"
            && matches!(col, "models" | "tools" | "skills" | "channels")
        {
            let Some(active) = body["active"].as_bool() else {
                return fail(400, "Falta active");
            };
            let Some(row) = app.db.col_get(col, &id)? else {
                return fail(404, "Registro desconocido");
            };
            if !owned(&row.doc, &user) {
                return fail(404, "Registro desconocido");
            }
            if col == "models"
                && active
                && row.doc["model_type"] == "realtime"
                && row.doc["provider_id"] == "gemini"
            {
                let mut ops = vec![];
                for stored in app.db.col_scan("models", &Default::default())? {
                    if stored.doc["provider_id"] == "gemini"
                        && stored.doc["model_type"] == "realtime"
                    {
                        let mut doc = stored.doc;
                        doc["active"] = json!(doc["id"] == id);
                        if doc["id"] == id {
                            doc["enabled"] = json!(true);
                        }
                        ops.push(ColOp::Put {
                            collection: "models".into(),
                            id: config::string(&doc, "id")?.into(),
                            doc,
                            expected_version: Some(stored.version),
                        });
                    }
                }
                app.db.col_batch(&ops)?;
            } else {
                patch(
                    app,
                    col,
                    &id,
                    &json!({"active":active,"enabled":active}),
                    &[("active", "active"), ("enabled", "enabled")],
                )?;
                // How the coordinator uses its specialists: as a help («backup», what is usual) or always.
                if id == "task_delegate"
                    && matches!(body["mode"].as_str(), Some("backup" | "always"))
                {
                    patch(
                        app,
                        col,
                        &id,
                        &json!({"mode":body["mode"]}),
                        &[("mode", "mode")],
                    )?;
                }
            }
            return ok(json!({"ok":true,"active":active}));
        }
        // WhatsApp por QR: los interruptores de Hive (solo mi chat, grupos) y desvincular.
        if col == "channels" && action == "wa-config" && matches!(method, "GET" | "PUT") {
            let Some(row) = app
                .db
                .col_get("channels", &id)?
                .filter(|r| owned(&r.doc, &user))
            else {
                return fail(404, "Canal desconocido");
            };
            if row.doc["type"] != "whatsapp_qr" {
                return fail(400, "Solo para WhatsApp por QR");
            }
            let key = format!("channel:{id}:config");
            let mut cfg: Value = config::secret(&app.db, &app.home, &key)?
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({"allowed_numbers":[]}));
            if method == "PUT" {
                for flag in ["self_messages_only", "accept_groups"] {
                    if let Some(v) = body[flag].as_bool() {
                        cfg[flag] = json!(v);
                    }
                }
                if let Some(list) = body["allowed_numbers"].as_array() {
                    cfg["allowed_numbers"] = json!(list);
                }
                if crate::whatsapp_qr::parse(&cfg.to_string()).is_err() {
                    return fail(400, "allowed_numbers no es válido");
                }
                config::store_secret(app, &key, &cfg.to_string())?;
                app.channel_wakeup.notify_one();
            }
            return ok(json!({
                "ok": true,
                "self_messages_only": cfg["self_messages_only"].as_bool().unwrap_or(true),
                "accept_groups": cfg["accept_groups"].as_bool().unwrap_or(false),
                "allowed_numbers": cfg["allowed_numbers"].clone(),
            }));
        }
        if col == "channels" && action == "disconnect" && method == "POST" {
            let Some(row) = app
                .db
                .col_get("channels", &id)?
                .filter(|r| owned(&r.doc, &user))
            else {
                return fail(404, "Canal desconocido");
            };
            patch(
                app,
                "channels",
                &id,
                &json!({"active":false,"enabled":false}),
                &[("active", "active"), ("enabled", "enabled")],
            )?;
            app.channel_wakeup.notify_one();
            // Desvincular: se borran las claves del dispositivo para que el siguiente QR sea nuevo.
            if row.doc["type"] == "whatsapp_qr"
                && body["clearSession"].as_bool().unwrap_or(false)
                && let Ok(file) = crate::whatsapp_qr::store_name(&id)
            {
                let _ = std::fs::remove_file(app.home.join("whatsapp-qr").join(file));
            }
            return ok(json!({"ok":true}));
        }
        if col == "channels" && action == "reconnect" && method == "POST" {
            if app.db.col_get("channels", &id)?.is_none() {
                return fail(404, "Canal desconocido");
            };
            if body["config"]
                .as_object()
                .is_some_and(|config| !config.is_empty())
            {
                let key = format!("channel:{id}:config");
                let mut cfg = body["config"].clone();
                // Only voice and image choices: they change on their own, the rest of the configuration stays.
                let only_choices = cfg.as_object().is_some_and(|c| {
                    c.keys()
                        .all(|k| crate::speech::CHANNEL_CHOICES.contains(&k.as_str()))
                });
                if only_choices {
                    let Some(mut merged) = config::secret(&app.db, &app.home, &key)?
                        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                        .filter(Value::is_object)
                    else {
                        return fail(400, "Configura primero el canal");
                    };
                    for (name, value) in cfg.as_object().into_iter().flatten() {
                        match value.as_str().map(str::trim) {
                            Some("") | None => {
                                merged.as_object_mut().map(|m| m.remove(name));
                            }
                            Some(text) => merged[name] = json!(text),
                        }
                    }
                    cfg = merged;
                }
                // Guardar la configuración completa tampoco borra lo elegido de voz e imágenes.
                if let Some(old) = config::secret(&app.db, &app.home, &key)?
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                {
                    for name in crate::speech::CHANNEL_CHOICES {
                        if cfg.get(name).is_none() && old.get(name).is_some() {
                            cfg[name] = old[name].clone();
                        }
                    }
                }
                // Guardar los números no debe borrar los interruptores de WhatsApp por QR.
                if let Some(old) = config::secret(&app.db, &app.home, &key)?
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                {
                    for flag in ["self_messages_only", "accept_groups"] {
                        if cfg.get(flag).is_none()
                            && old.get(flag).is_some()
                            && cfg["allowed_numbers"].is_array()
                        {
                            cfg[flag] = old[flag].clone();
                        }
                    }
                }
                config::store_secret(app, &key, &cfg.to_string())?;
                // Guardar la configuración de un canal apagado lo enciende, como en Hive.
                patch(
                    app,
                    "channels",
                    &id,
                    &json!({"active":true,"enabled":true}),
                    &[("active", "active"), ("enabled", "enabled")],
                )?;
            }
            // Telegram, Discord, Slack and WhatsApp have adapters: apply the new configuration now.
            if let Some(row) = app.db.col_get("channels", &id)?
                && matches!(
                    row.doc["type"].as_str(),
                    Some("telegram" | "discord" | "slack" | "whatsapp" | "whatsapp_qr")
                )
            {
                app.channel_wakeup.notify_one();
                if row.doc["type"] == "whatsapp" {
                    return ok(
                        json!({"ok":true,"status":crate::whatsapp::status(app,&id)["status"]}),
                    );
                }
                return ok(json!({"ok":true,"status":"connecting"}));
            }
            return fail(
                409,
                "Configuración guardada. El adaptador de conexión de este canal aún no está disponible en Rust",
            );
        }
        if col == "channels" && parts.last() == Some(&"status") && method == "GET" {
            let concrete = server::decode(parts.get(3).copied().unwrap_or_default())?;
            let Some(row) = app
                .db
                .col_get("channels", &concrete)?
                .filter(|row| owned(&row.doc, &user))
            else {
                return fail(404, "Canal desconocido");
            };
            let live: HashMap<String, Value> = app
                .channel_status
                .lock()
                .map(|all| all.clone())
                .unwrap_or_default();
            return ok(live_state(app, &row.doc, &concrete, &live));
        }
    }
    Ok(None)
}

/// What a channel was told to use for voice and images (never a secret): `{stt_model_id, tts_model_id, …}`.
fn channel_choices(app: &App, id: &str) -> Value {
    let cfg = config::secret(&app.db, &app.home, &format!("channel:{id}:config"))
        .ok()
        .flatten();
    let cfg = crate::speech::channel_json(cfg.as_deref());
    let mut out = serde_json::Map::new();
    for key in crate::speech::CHANNEL_CHOICES {
        if let Some(text) = cfg[key].as_str().filter(|t| !t.is_empty()) {
            out.insert(key.to_owned(), json!(text));
        }
    }
    Value::Object(out)
}
