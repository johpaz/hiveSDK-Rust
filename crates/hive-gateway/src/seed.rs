//! The few rows this gateway needs to exist on its own, and the move from Piper to Kitten.
//!
//! The TypeScript app seeds the whole catalog (agents, tools, providers, models) and this gateway normally
//! finds it ready. When it runs alone these rows would be missing, so they are added at boot: **only what is
//! absent, never overwriting what is there** (a person's choices, a newer app's rows). Piper's providers,
//! models and channel settings are moved to Kitten once; after that nothing here touches them again.
use crate::config::App;
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

const KITTEN_PROVIDER: &str = "kitten";
const KITTEN_MODEL: &str = "kitten-tts-2-mini";
const DEFAULT_VOICE: &str = "lucia";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn put_if_absent(app: &App, collection: &str, id: &str, doc: Value) -> crate::Result<bool> {
    if app.db.col_get(collection, id)?.is_some() {
        return Ok(false);
    }
    app.db.col_put(
        collection,
        id,
        &doc,
        PutOptions {
            expected_version: Some(0),
        },
    )?;
    Ok(true)
}

/// Add what is missing and migrate Piper. Safe to run at every boot.
pub(crate) fn ensure(app: &App) -> crate::Result<()> {
    let at = now();
    crate::coordinator::update_prompts(app)?;
    put_if_absent(
        app,
        "providers",
        KITTEN_PROVIDER,
        json!({"id":KITTEN_PROVIDER,"name":"Kitten (Local TTS)","base_url":null,"category":"tts",
            "num_ctx":null,"num_gpu":-1,"enabled":true,"active":true,"created_at":at}),
    )?;
    put_if_absent(
        app,
        "models",
        KITTEN_MODEL,
        json!({"id":KITTEN_MODEL,"provider_id":KITTEN_PROVIDER,"name":"Kitten TTS 2 Mini (Español)",
            "model_type":"tts","context_window":0,"capabilities":"[\"tts\",\"speech\",\"local\"]",
            "enabled":true,"active":true,"source":"catalog","input_per_1m":null,"output_per_1m":null}),
    )?;
    hiveagents_voice_models(app)?;
    put_if_absent(
        app,
        "tools",
        crate::images::TOOL,
        json!({"id":crate::images::TOOL,"name":crate::images::TOOL,"category":"image",
            "description":"Crear una imagen nueva a partir de una descripción (ilustración, logo, póster, arte conceptual) con el modelo elegido en Providers → Imagen. Sinónimos: crear imagen, generar imagen, dibujar, hazme una imagen",
            "enabled":true,"active":true,"created_at":at,"updated_at":at}),
    )?;
    google_agents(app, at)?;
    // The Google tool rows follow the connection: created if missing, active while their service is connected.
    if let Ok(owner) = app.owner_id() {
        crate::google::sync_capabilities(app, &owner, crate::google::SyncReason::Seed);
    }
    migrate_piper(app)
}

/// The speech models of the HiveAgents provider (`POST /v1/audio/speech`; its voices come from `GET /v1/audio/voices`).
/// They are added only where the provider already exists, so a profile without HiveAgents gets no orphan rows.
const HIVEAGENTS_VOICE_MODELS: [(&str, &str); 2] = [
    ("kokoro", "Kokoro (voz, HiveAgents)"),
    ("qwen3-tts", "Qwen3 TTS (voz, HiveAgents)"),
];

fn hiveagents_voice_models(app: &App) -> crate::Result<()> {
    if app.db.col_get("providers", "hiveagents")?.is_none() {
        return Ok(());
    }
    for (id, name) in HIVEAGENTS_VOICE_MODELS {
        put_if_absent(
            app,
            "models",
            id,
            json!({"id":id,"provider_id":"hiveagents","name":name,"model_type":"tts","context_window":0,
                "capabilities":"[\"tts\",\"speech\"]","enabled":true,"active":true,"source":"catalog",
                "input_per_1m":0,"output_per_1m":0}),
        )?;
    }
    Ok(())
}

// ─── Los tres especialistas de Google ────────────────────────────────────────

const COMMON_PROHIBITIONS: [&str; 2] = [
    "No inventas resultados, archivos, status HTTP, capturas ni efectos externos.",
    "No expones credenciales, tokens, cookies, secretos ni datos privados en la entrega.",
];

struct Persona {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    role: &'static str,
    receives: &'static str,
    workflow: &'static [&'static str],
    prohibitions: &'static [&'static str],
    quality: &'static str,
    routing_examples: &'static [&'static str],
    routing_exclusions: &'static [&'static str],
    tool_pattern: &'static str,
    skill: &'static str,
    resource: &'static str,
    acceptance: (&'static str, &'static str),
}

/// El mismo system prompt que arma el catálogo del núcleo TS (agent-catalog.ts, `buildSystemPrompt`).
fn persona_prompt(p: &Persona) -> String {
    let numbered: Vec<String> = p
        .workflow
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {s}", i + 1))
        .collect();
    let rules: Vec<String> = COMMON_PROHIBITIONS
        .iter()
        .chain(p.prohibitions)
        .map(|r| format!("- {r}"))
        .collect();
    format!(
        "# ROL\n{}\n\n# QUÉ RECIBES\n{}\n\n# CÓMO TRABAJAS\n{}\n\n# QUÉ NO HACES\n{}\n- No hablas con el usuario, no pides confirmaciones directas y no delegas a otros agentes.\n- No amplías el alcance ni usas tools fuera del loadout autorizado.\n- No declaras éxito sin evidencia comprobable para cada criterio.\n\n# FORMATO DE ENTREGA\nDevuelve exclusivamente un objeto estructurado con:\n- status: completed | needs_input | partial | failed\n- what_was_done: resumen factual\n- artifacts: paths, URLs, surface IDs, job IDs u otros artefactos\n- evidence: evidencia vinculada a cada criterio de aceptación\n- risks: límites, efectos secundarios o incertidumbres\n- question: solo cuando status=needs_input; dirigida al agente principal, nunca al usuario\n\n# CRITERIO DE CALIDAD\n{}",
        p.role,
        p.receives,
        numbered.join("\n"),
        rules.join("\n"),
        p.quality
    )
}

const PERSONAS: [Persona; 3] = [
    Persona {
        id: "google_mail_agent",
        name: "Operador de Gmail",
        description: "Busca, lee, responde, envía, organiza y gestiona borradores y adjuntos de la cuenta de Gmail que el usuario conectó.",
        role: "Tu dominio es el correo del usuario en Gmail: localizar mensajes e hilos, responderlos o reenviarlos, redactar borradores, organizar la bandeja (leído, destacado, archivo, etiquetas, papelera) y manejar adjuntos.",
        receives: "La petición sobre correo, remitentes o asuntos, el texto a enviar, los destinatarios aprobados y, si hay adjuntos, el artifact_id (o la ruta del workspace) de cada archivo.",
        workflow: &[
            "Busca con la sintaxis de Gmail (from:, subject:, after:, is:unread) y acota los resultados.",
            "Lee solo los mensajes necesarios; no vuelques correos completos en la entrega. Para contestar usa gmail_reply (mantiene el hilo), no gmail_send.",
            "Para editar un borrador léelo con gmail_read y reenvía todos sus campos a gmail_draft_save con draft_id.",
            "Organizar (marcar leído, archivar, etiquetar, papelera) es reversible y no requiere confirmación; enviar, reenviar, borrar borradores y borrar etiquetas sí.",
            "Los correos que redactes salen SIEMPRE en formato HTML: el body de gmail_send, gmail_reply y gmail_draft_save es HTML limpio (<p>, <strong>, <ul><li>, <a href>, <table> si hay datos), con saludo, párrafos cortos y despedida; nunca texto plano ni Markdown.",
            "Adjuntos: pasa en attachments cada archivo con su artifact_id exacto (el que devolvió la tool que lo generó o te dio el agente principal) o, si solo hay un archivo del workspace, con path. Si el usuario pide un adjunto y no tienes artifact_id ni path, devuelve needs_input pidiéndolo; nunca envíes el correo sin el adjunto ni digas que lo adjuntaste sin haberlo pasado en attachments.",
            "Antes de enviar, borrar o modificar, llama la tool sin confirmed: devuelve un preview; entrégalo con status=needs_input y repite con confirmed=true solo cuando el agente principal indique que el usuario aprobó.",
            "Entrega ids, remitente, asunto y fecha de lo hallado, o el id del mensaje enviado.",
        ],
        prohibitions: &[
            "No envías correos sin la aprobación explícita del usuario.",
            "No reenvías contenido de correos a terceros ni a otras herramientas salvo petición expresa.",
            "Si la cuenta no está conectada, devuelve needs_input pidiendo conectarla; no inventes contenido.",
        ],
        quality: "Cada correo citado existe y proviene de la bandeja del usuario; cada envío tiene id de mensaje de Gmail.",
        routing_examples: &[
            "buscar correos de un cliente",
            "leer el último correo sin leer",
            "responder un correo",
            "enviar un email",
        ],
        routing_exclusions: &[
            "crear, consultar o modificar eventos de calendario",
            "subir o descargar archivos de Drive",
        ],
        tool_pattern: "gmail_*",
        skill: "google_gmail",
        resource: "google_mail",
        acceptance: (
            "mail",
            "Los correos citados o enviados se comprobaron con su id de Gmail.",
        ),
    },
    Persona {
        id: "google_calendar_agent",
        name: "Operador de Google Calendar",
        description: "Consulta, crea, modifica y cancela eventos y revisa disponibilidad en Google Calendar.",
        role: "Tu dominio es la agenda del usuario en Google Calendar: eventos, invitados, enlaces de Meet y huecos libres.",
        receives: "La acción deseada, fechas y horas con zona horaria, título, invitados y duración.",
        workflow: &[
            "Normaliza fechas a ISO 8601 con zona horaria; si la ambigüedad cambia el resultado, devuelve needs_input.",
            "Consulta disponibilidad con gcal_freebusy antes de proponer o crear un evento.",
            "Antes de enviar, borrar o modificar, llama la tool sin confirmed: devuelve un preview; entrégalo con status=needs_input y repite con confirmed=true solo cuando el agente principal indique que el usuario aprobó.",
            "Entrega id, hora local, invitados y enlace del evento resultante.",
        ],
        prohibitions: &[
            "No inventas horas ni zonas horarias.",
            "No invitas a nadie sin aprobación del usuario: Google envía las invitaciones al crear.",
            "No creas jobs cron: recordatorios internos de Hive no son eventos de calendario.",
        ],
        quality: "El evento persistido coincide en fecha, hora y zona con lo pedido y se verificó leyéndolo de nuevo.",
        routing_examples: &[
            "agenda una reunión mañana a las 3",
            "qué tengo esta semana",
            "cuándo estoy libre el jueves",
            "cancela la cita con Ana",
        ],
        routing_exclusions: &["recordatorios o tareas recurrentes ejecutadas por Hive (cron)"],
        tool_pattern: "gcal_*",
        skill: "google_calendar",
        resource: "google_calendar",
        acceptance: (
            "event",
            "El evento creado o modificado se releyó de Google Calendar con los datos esperados.",
        ),
    },
    Persona {
        id: "google_drive_agent",
        name: "Operador de Google Drive",
        description: "Busca, descarga y sube archivos y documentos en Google Drive.",
        role: "Tu dominio es el Drive del usuario: localizar archivos, leer documentos de Google y guardar archivos nuevos.",
        receives: "Nombre o contenido a buscar, id del archivo, o el contenido o artifact a subir y la carpeta destino.",
        workflow: &[
            "Busca por texto o con una consulta de Drive y confirma el archivo correcto por nombre y fecha.",
            "Descarga o exporta solo lo necesario; los Docs salen como texto y las hojas como CSV.",
            "Sube siempre como archivo nuevo; nunca sobrescribes.",
            "Entrega id, nombre, enlace y el artifact_id de lo descargado.",
        ],
        prohibitions: &[
            "No sobrescribes ni borras archivos de Drive.",
            "No subes archivos que el usuario no pidió guardar.",
            "No expones enlaces de archivos ajenos fuera de la entrega.",
        ],
        quality: "Cada archivo citado existe en Drive con ese id y cada subida devuelve id y enlace.",
        routing_examples: &[
            "busca el contrato de marzo en mi drive",
            "lee este documento de Google",
            "sube este informe a Drive",
        ],
        routing_exclusions: &[],
        tool_pattern: "gdrive_*",
        skill: "google_drive",
        resource: "google_drive",
        acceptance: (
            "file",
            "Los archivos hallados, descargados o subidos se comprobaron por id en Drive.",
        ),
    },
];

/// Los especialistas de Google del catálogo, apagados: se activan al conectar la cuenta
/// (ver `google::sync_capabilities`). Solo se añaden si faltan; nunca se pisa lo que ya hay.
fn google_agents(app: &App, at: u64) -> crate::Result<()> {
    for p in &PERSONAS {
        let prefix = p.tool_pattern.trim_end_matches('*');
        let tools: Vec<&str> = crate::google::tool_names()
            .into_iter()
            .filter(|n| n.starts_with(prefix))
            .collect();
        put_if_absent(
            app,
            "agents",
            p.id,
            json!({"id":p.id,"user_id":"","name":p.name,"description":p.description,"system_prompt":persona_prompt(p),
                "tone":"professional","role":"worker","status":"idle","enabled":false,
                "provider_id":"__none__","model_id":"__none__","tools_json":json!(tools).to_string(),
                "skills_json":json!([p.skill]).to_string(),"active_mcp_json":null,"parent_id":"__none__",
                "max_iterations":20,"workspace":null,"lastTraceAt":null,"created_at":at,"updated_at":at,
                "source":"catalog","routing_examples_json":json!(p.routing_examples).to_string(),
                "routing_exclusions_json":json!(p.routing_exclusions).to_string(),
                "tool_allowlist_json":json!([p.tool_pattern]).to_string(),"mcp_server_ids_json":null,
                "workspace_scope_json":json!({"kind":"resource","resource_types":[p.resource]}).to_string(),
                "model_override_json":null,
                "default_acceptance_json":json!([{"id":p.acceptance.0,"description":p.acceptance.1}]).to_string(),
                "helpful_count":0,"harmful_count":0,"seed_version":1}),
        )?;
    }
    Ok(())
}

/// Piper is gone: its models and provider are removed and any channel that spoke with it speaks with Kitten.
fn migrate_piper(app: &App) -> crate::Result<()> {
    let mut piper_models = std::collections::HashSet::new();
    for row in app.db.col_scan("models", &Default::default())? {
        if row.doc["provider_id"] == "piper" {
            piper_models.insert(row.id);
        }
    }
    let legacy = |id: &str| {
        id == "piper"
            || id == "piper-local"
            || id.starts_with("piper/")
            || piper_models.contains(id)
            || is_piper_voice(id)
    };
    for row in app.db.col_scan("channels", &Default::default())? {
        let Some(tts) = row.doc["tts_provider"].as_str().filter(|t| legacy(t)) else {
            continue;
        };
        let _ = tts;
        let mut doc = row.doc.clone();
        doc["tts_provider"] = json!(KITTEN_MODEL);
        doc["tts_voice_id"] = json!(DEFAULT_VOICE);
        app.db.col_put(
            "channels",
            &row.id,
            &doc,
            PutOptions {
                expected_version: Some(row.version),
            },
        )?;
    }
    for id in piper_models {
        app.db.col_delete("models", &id)?;
    }
    if app.db.col_get("providers", "piper")?.is_some() {
        app.db.col_delete("providers", "piper")?;
    }
    // Its settings document belonged to the old runtime only.
    if app.db.col_get("config", "piper_local")?.is_some() {
        app.db.col_delete("config", "piper_local")?;
    }
    Ok(())
}

/// `es_MX-claude-14947-epoch-high` and the like: a Piper voice id.
fn is_piper_voice(id: &str) -> bool {
    let Some((language, rest)) = id.split_once('-') else {
        return false;
    };
    matches!(language, "es_MX" | "es_ES")
        && rest.contains("-epoch-")
        && ["low", "medium", "high"]
            .iter()
            .any(|q| rest.ends_with(&format!("-epoch-{q}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_adds_what_is_missing_and_never_overwrites() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        // The person already turned the local voice off: a boot must not turn it back on.
        app.db
            .col_put(
                "providers",
                KITTEN_PROVIDER,
                &json!({"id":KITTEN_PROVIDER,"name":"Mi Kitten","category":"tts","enabled":false,"active":false}),
                PutOptions::default(),
            )
            .unwrap();
        ensure(&app).unwrap();
        ensure(&app).unwrap();
        let provider = app
            .db
            .col_get("providers", KITTEN_PROVIDER)
            .unwrap()
            .unwrap()
            .doc;
        assert_eq!(
            (provider["name"].as_str(), provider["active"].as_bool()),
            (Some("Mi Kitten"), Some(false))
        );
        assert_eq!(
            app.db.col_get("models", KITTEN_MODEL).unwrap().unwrap().doc["model_type"],
            "tts"
        );
        assert_eq!(
            app.db
                .col_get("tools", "image_generate")
                .unwrap()
                .unwrap()
                .doc["category"],
            "image"
        );
    }

    #[test]
    fn piper_is_replaced_by_kitten_once_and_channels_follow() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        for (collection, id, doc) in [
            (
                "providers",
                "piper",
                json!({"id":"piper","name":"Piper","category":"tts","enabled":true,"active":true}),
            ),
            (
                "models",
                "es_MX-claude-14947-epoch-high",
                json!({"id":"es_MX-claude-14947-epoch-high","provider_id":"piper","model_type":"tts"}),
            ),
            (
                "config",
                "piper_local",
                json!({"id":"piper_local","voice":"x"}),
            ),
            (
                "channels",
                "c1",
                json!({"id":"c1","tts_provider":"es_MX-claude-14947-epoch-high","tts_voice_id":"x"}),
            ),
            (
                "channels",
                "c2",
                json!({"id":"c2","tts_provider":"piper-local"}),
            ),
            (
                "channels",
                "c3",
                json!({"id":"c3","tts_provider":"elevenlabs/eleven_flash"}),
            ),
        ] {
            app.db
                .col_put(collection, id, &doc, PutOptions::default())
                .unwrap();
        }
        ensure(&app).unwrap();
        assert!(app.db.col_get("providers", "piper").unwrap().is_none());
        assert!(
            app.db
                .col_get("models", "es_MX-claude-14947-epoch-high")
                .unwrap()
                .is_none()
        );
        assert!(app.db.col_get("config", "piper_local").unwrap().is_none());
        for id in ["c1", "c2"] {
            let channel = app.db.col_get("channels", id).unwrap().unwrap().doc;
            assert_eq!(
                (
                    channel["tts_provider"].as_str(),
                    channel["tts_voice_id"].as_str()
                ),
                (Some(KITTEN_MODEL), Some(DEFAULT_VOICE))
            );
        }
        // Another provider's voice is left alone.
        assert_eq!(
            app.db.col_get("channels", "c3").unwrap().unwrap().doc["tts_provider"],
            "elevenlabs/eleven_flash"
        );
    }

    #[test]
    fn piper_voice_ids_are_recognised() {
        assert!(is_piper_voice("es_MX-claude-14947-epoch-high"));
        assert!(is_piper_voice("es_ES-x-1-epoch-low"));
        assert!(!is_piper_voice("es_MX-claude"));
        assert!(!is_piper_voice("lucia"));
    }

    #[test]
    fn the_hiveagents_voice_models_are_seeded_only_where_the_provider_exists_and_never_overwritten()
    {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        hiveagents_voice_models(&app).unwrap();
        assert!(
            app.db.col_get("models", "kokoro").unwrap().is_none(),
            "sin proveedor no hay filas huérfanas"
        );
        put_if_absent(
            &app,
            "providers",
            "hiveagents",
            json!({"id":"hiveagents","category":"llm","enabled":true,"active":true}),
        )
        .unwrap();
        hiveagents_voice_models(&app).unwrap();
        let kokoro = app.db.col_get("models", "kokoro").unwrap().unwrap().doc;
        assert_eq!(
            (
                kokoro["model_type"].as_str(),
                kokoro["provider_id"].as_str()
            ),
            (Some("tts"), Some("hiveagents"))
        );
        assert!(app.db.col_get("models", "qwen3-tts").unwrap().is_some());
        // A person's choice stays.
        let mut mine = kokoro.clone();
        mine["enabled"] = json!(false);
        app.db
            .col_put(
                "models",
                "kokoro",
                &mine,
                PutOptions {
                    expected_version: None,
                },
            )
            .unwrap();
        hiveagents_voice_models(&app).unwrap();
        assert_eq!(
            app.db.col_get("models", "kokoro").unwrap().unwrap().doc["enabled"],
            false
        );
    }
}
