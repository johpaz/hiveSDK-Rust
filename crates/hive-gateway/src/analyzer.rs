//! The picture analyzer: one global vision model, chosen apart from the chat model, that describes the
//! pictures a person sends when the model of the conversation cannot see them. A channel may name its own
//! (`vision_model_id`): that one always reads the pictures of the channel, whether or not the chat model can see.
//!
//! It is **off** until someone picks a model (`PUT /api/multimodal/analyzer`, empty ids to turn it off). Picking
//! one is the consent to send pictures to that provider, so it is not asked again per conversation (OCR of
//! documents, which is a different tool, keeps its own approval). Only enabled models that can see, of active
//! providers with a key, are accepted. Documents never go through here: they are read with native tools.
//! When a picture cannot be described the person is told why, never a silent blank.
use crate::config::App;
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use std::sync::Arc;

const COLLECTION: &str = "multimodal";
const ID: &str = "analyzer";
/// Pictures described for one message; the rest are mentioned, not described.
const MAX_PICTURES: usize = 4;

const DESCRIBE: &str = "Describe la imagen para alguien que no puede verla. Primero di qué es (captura, foto, diagrama, gráfico, documento fotografiado…). Luego transcribe literalmente todo el texto visible, en orden de lectura, y conserva las tablas como tablas de Markdown. Después describe lo relevante: elementos, colores, cifras, errores o mensajes en pantalla. Si algo es ilegible, escribe [ilegible]: no lo adivines. Responde solo con la descripción.";

/// The chosen `(provider, model)`, if it is still one that can do the job.
pub(crate) fn chosen(app: &App) -> Option<(String, String)> {
    let row = app.db.col_get(COLLECTION, ID).ok().flatten()?.doc;
    let (provider, model) = (row["provider_id"].as_str()?, row["model_id"].as_str()?);
    crate::ocr::candidates(app)
        .into_iter()
        .any(|c| {
            c.kind == "vision" && c.supported && c.provider_id == provider && c.model_id == model
        })
        .then(|| (provider.to_owned(), model.to_owned()))
}

/// A channel's own analyzer (`vision_model_id` in its configuration), if it names a model that can see and whose
/// provider is active with a key; `None` when the channel names none or it does not work (the system's applies).
pub(crate) fn channel_choice(app: &App, user: &str, thread: &str) -> Option<(String, String)> {
    let kind = thread.split('/').nth(1)?;
    let raw = crate::channels::channel_config(app, user, kind)
        .ok()
        .flatten()?;
    let model = crate::speech::channel_json(Some(&raw))["vision_model_id"]
        .as_str()?
        .trim()
        .to_owned();
    crate::ocr::candidates(app)
        .into_iter()
        .find(|c| c.kind == "vision" && c.supported && c.model_id == model)
        .map(|c| (c.provider_id, c.model_id))
}

/// What the agent reads in place of the pictures: one description each, or the reason one could not be made. The
/// analyzer is the one a channel chose, or the system's when it chose none. Also whether all were described.
pub(crate) async fn describe_with(
    app: &Arc<App>,
    pictures: &[Value],
    preferred: Option<(String, String)>,
) -> Option<(String, bool)> {
    let (provider, model) = preferred.or_else(|| chosen(app))?;
    let mut out = String::new();
    let mut complete = pictures.len() <= MAX_PICTURES;
    for (position, picture) in pictures.iter().take(MAX_PICTURES).enumerate() {
        let label = picture["name"].as_str().map_or_else(
            || format!("imagen {}", position + 1),
            |name| format!("imagen «{name}»"),
        );
        let mut attachment = picture.clone();
        attachment["kind"] = json!("image");
        match crate::ocr::ask_vision(app, &provider, &model, attachment, DESCRIBE).await {
            Ok(text) => out.push_str(&format!(
                "\n\n[Descripción de la {label}, hecha por el analizador de imágenes ({model})]\n{}",
                text.trim()
            )),
            Err(reason) => {
                complete = false;
                out.push_str(&format!(
                    "\n\n[No se pudo analizar la {label}: {reason}. Dilo a la persona.]"
                ));
            }
        }
    }
    if pictures.len() > MAX_PICTURES {
        out.push_str(&format!(
            "\n\n(Se adjuntaron {} imágenes; solo se describieron las primeras {MAX_PICTURES}.)",
            pictures.len()
        ));
    }
    Some((out, complete))
}

pub(crate) fn route(
    app: &App,
    method: &str,
    path: &str,
    body: &[u8],
) -> crate::Result<Option<(u16, Value)>> {
    if path != "/api/multimodal/analyzer" {
        return Ok(None);
    }
    let status = |app: &App| {
        let (provider, model) = chosen(app).unwrap_or_default();
        json!({"provider_id":provider,"model_id":model,"ready":!model.is_empty(),
            "candidates":crate::ocr::candidates(app).iter().filter(|c| c.kind == "vision" && c.supported)
                .map(|c| json!({"provider_id":c.provider_id,"model_id":c.model_id,"name":c.name})).collect::<Vec<_>>()})
    };
    Ok(Some(match method {
        "GET" => (200, status(app)),
        "PUT" => {
            let doc: Value = serde_json::from_slice(body)?;
            let text = |key: &str| doc[key].as_str().unwrap_or_default().trim().to_owned();
            let (provider, model) = (text("provider_id"), text("model_id"));
            if provider.is_empty() != model.is_empty() {
                return Ok(Some((
                    400,
                    json!({"error":"indica el proveedor y el modelo, o ninguno para desactivarlo"}),
                )));
            }
            if !provider.is_empty()
                && !crate::ocr::candidates(app).iter().any(|c| {
                    c.kind == "vision"
                        && c.supported
                        && c.provider_id == provider
                        && c.model_id == model
                })
            {
                return Ok(Some((
                    400,
                    json!({"error":"ese modelo no sirve como analizador (necesita clave, estar activo y poder ver imágenes)"}),
                )));
            }
            let version = app.db.col_get(COLLECTION, ID)?.map_or(0, |row| row.version);
            app.db.col_put(
                COLLECTION,
                ID,
                &json!({"id":ID,"provider_id":provider,"model_id":model}),
                PutOptions {
                    expected_version: Some(version),
                },
            )?;
            (200, status(app))
        }
        _ => (405, json!({"error":"Método no permitido"})),
    }))
}
