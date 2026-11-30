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
    put_if_absent(
        app,
        "tools",
        crate::images::TOOL,
        json!({"id":crate::images::TOOL,"name":crate::images::TOOL,"category":"image",
            "description":"Crear una imagen nueva a partir de una descripción (ilustración, logo, póster, arte conceptual) con el modelo elegido en Providers → Imagen. Sinónimos: crear imagen, generar imagen, dibujar, hazme una imagen",
            "enabled":true,"active":true,"created_at":at,"updated_at":at}),
    )?;
    // The Google tool rows follow the connection: created if missing, active while their service is connected.
    if let Ok(owner) = app.owner_id() {
        crate::google::sync_capabilities(app, &owner);
    }
    migrate_piper(app)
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
}
