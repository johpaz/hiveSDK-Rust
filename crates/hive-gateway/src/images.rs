//! Creating images for the person: the `image_generate` tool and the model chosen to make them.
//!
//! The model is one setting for the whole system (`system_settings/image_model`, the same document the
//! TypeScript gateway uses): a catalog model of type `image` whose provider has an adapter here (today NVIDIA)
//! and a stored API key. The coordinator is offered the tool only while that is true, so it never promises
//! what it cannot do. The picture is saved in the person's visible folder (`imagenes/`, see `artifacts`) and
//! the turn delivers it to the chat and the channel; the bytes never pass through the model's context.
//!
//! It makes new pictures only: the hosted NVIDIA endpoints cannot edit a photo the person sends.
use crate::config::{self, App};
use hive_agent_core::provider::CancellationToken;
use hivedb_core::PutOptions;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

pub(crate) const TOOL: &str = "image_generate";
const SETTINGS: &str = "system_settings";
const SETTING_ID: &str = "image_model";
const MAX_PROMPT_CHARS: usize = 10_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const NVIDIA_GENAI: &str = "https://ai.api.nvidia.com/v1/genai";
/// Largest picture accepted back from a provider.
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

const ASPECTS: [(&str, u32, u32); 5] = [
    ("square", 1024, 1024),
    ("landscape", 1344, 768),
    ("portrait", 768, 1344),
    ("4:3", 1152, 896),
    ("3:4", 896, 1152),
];

pub(crate) struct Offer {
    pub tool: Value,
    pub guidance: String,
}

/// Providers that have an adapter: only they can be the image generator.
fn has_adapter(provider: &str) -> bool {
    matches!(provider, "nvidia" | "openai" | "gemini" | "hiveagents")
}

fn has_key(app: &App, provider: &str) -> bool {
    app.db
        .col_get("secrets", &format!("provider:{provider}:api_key"))
        .ok()
        .flatten()
        .is_some()
}

/// The chosen model id (`nvidia/black-forest-labs/flux.2-klein-4b`), if one is set.
pub(crate) fn model_id(app: &App) -> Option<String> {
    app.db
        .col_get(SETTINGS, SETTING_ID)
        .ok()
        .flatten()
        .and_then(|row| row.doc["model_id"].as_str().map(str::to_owned))
        .filter(|id| !id.is_empty())
}

/// The model `id`'s row and provider, only while it still works: it exists, is enabled, has an adapter, and its
/// provider is active and has a key.
///
/// `strict` (a channel's own choice) also requires the model to be enabled and its provider active; the system's
/// choice was checked when it was made, and keeps working as long as the model and its key do.
fn usable(app: &App, id: &str, strict: bool) -> Option<(String, Value)> {
    let row = app.db.col_get("models", id).ok().flatten()?;
    let provider = row.doc["provider_id"].as_str()?.to_owned();
    let active = app
        .db
        .col_get("providers", &provider)
        .ok()
        .flatten()
        .is_some_and(|p| p.doc["active"] == true && p.doc["enabled"] == true);
    (row.doc["model_type"] == "image"
        && (!strict || (row.doc["enabled"] == true && active))
        && has_adapter(&provider)
        && has_key(app, &provider))
    .then_some((provider, row.doc))
}

/// The system's chosen model, only while the setting still works.
fn chosen(app: &App) -> Option<(String, Value)> {
    usable(app, &model_id(app)?, false)
}

/// What a channel's own configuration says about images: `Some(id)` its model, `Some("")` turned off, `None` the
/// system's choice applies.
pub(crate) fn channel_choice(app: &App, user: &str, thread: &str) -> Option<String> {
    let kind = thread.splitn(3, '/').nth(1)?;
    let raw = crate::channels::channel_config(app, user, kind)
        .ok()
        .flatten()?;
    let id = crate::speech::channel_json(Some(&raw))["image_model_id"]
        .as_str()?
        .trim()
        .to_owned();
    Some(if matches!(id.as_str(), "none" | "off") {
        String::new()
    } else {
        id
    })
}

/// Some channel names its own image model that works: the tool is worth offering even with no system choice.
fn any_channel_model(app: &App) -> bool {
    config::docs(&app.db, "channels")
        .unwrap_or_default()
        .iter()
        .filter(|c| c["enabled"] == true)
        .filter_map(|c| c["id"].as_str())
        .filter_map(|id| {
            config::secret(&app.db, &app.home, &format!("channel:{id}:config"))
                .ok()
                .flatten()
        })
        .filter_map(|raw| {
            crate::speech::channel_json(Some(&raw))["image_model_id"]
                .as_str()
                .map(str::to_owned)
        })
        .any(|id| usable(app, &id, true).is_some())
}

/// The tool, offered to the coordinator while an image model is ready.
pub(crate) fn offer(app: &App) -> Option<Offer> {
    if chosen(app).is_none() && !any_channel_model(app) {
        return None;
    }
    Some(Offer {
        tool: json!({"name":TOOL,
            "description":"Crea una imagen NUEVA a partir de una descripción (ilustración, logo, póster, arte conceptual, imagen de estilo fotográfico). La imagen terminada se entrega sola a la persona en el chat o el canal y queda guardada en su equipo: NO pegues enlaces ni base64. Escribe la descripción con sujeto, estilo, luz y composición. No puede editar ni modificar una imagen existente.",
            "parameters":{"type":"object","additionalProperties":false,"required":["prompt"],"properties":{
                "prompt":{"type":"string","minLength":1,"maxLength":MAX_PROMPT_CHARS,"description":"Descripción detallada de la imagen."},
                "aspect_ratio":{"type":"string","enum":ASPECTS.map(|a| a.0),"description":"square (por defecto), landscape (16:9), portrait (9:16), 4:3 o 3:4."}}},
            "allow_repeated_results":false}),
        guidance: "\nSí puedes crear imágenes nuevas (ilustraciones, logos, pósters, arte) con la herramienta image_generate: se muestran solas a la persona y quedan guardadas en su equipo. No puedes editar imágenes existentes. Nunca respondas que no puedes generar imágenes. Si te piden enviar una imagen que ya creaste, usa su artifact_id; no la generes de nuevo.".into(),
    })
}

/// `GET /api/multimodal/image-model` → `{modelId}`; `PUT` with `{modelId}` (or null) → `{success, modelId}`.
pub(crate) fn route(
    app: &App,
    method: &str,
    path: &str,
    body: &[u8],
) -> crate::Result<Option<(u16, Value)>> {
    if path != "/api/multimodal/image-model" {
        return Ok(None);
    }
    Ok(Some(match method {
        "GET" => (200, json!({"modelId":model_id(app)})),
        "PUT" => {
            let doc: Value = serde_json::from_slice(body)?;
            let requested = match &doc["modelId"] {
                Value::Null => None,
                Value::String(id) if !id.is_empty() => Some(id.as_str()),
                Value::String(_) => None,
                _ => {
                    return Ok(Some((
                        400,
                        json!({"success":false,"error":"modelId debe ser un id o null"}),
                    )));
                }
            };
            if let Some(id) = requested
                && let Err(error) = validate(app, id)
            {
                return Ok(Some((400, json!({"success":false,"error":error}))));
            }
            let version = app
                .db
                .col_get(SETTINGS, SETTING_ID)?
                .map_or(0, |row| row.version);
            app.db.col_put(
                SETTINGS,
                SETTING_ID,
                &json!({"model_id":requested}),
                PutOptions {
                    expected_version: Some(version),
                },
            )?;
            (200, json!({"success":true,"modelId":model_id(app)}))
        }
        _ => (405, json!({"error":"Método no permitido"})),
    }))
}

/// Choose the image generator from the models page (`POST /api/models/<id>/default` with purpose `image`).
pub(crate) fn set_model(app: &App, id: &str) -> crate::Result<()> {
    validate(app, id)?;
    let row = app.db.col_get("models", id)?.ok_or("Modelo desconocido")?;
    if row.doc["enabled"] != true {
        return Err("Habilita el modelo primero".into());
    }
    let provider = row.doc["provider_id"].as_str().unwrap_or_default();
    let active = app
        .db
        .col_get("providers", provider)?
        .is_some_and(|p| p.doc["active"] == true && p.doc["enabled"] == true);
    if !active {
        return Err("Activa el proveedor primero".into());
    }
    let version = app
        .db
        .col_get(SETTINGS, SETTING_ID)?
        .map_or(0, |row| row.version);
    app.db.col_put(
        SETTINGS,
        SETTING_ID,
        &json!({"model_id":id}),
        PutOptions {
            expected_version: Some(version),
        },
    )?;
    Ok(())
}

fn validate(app: &App, id: &str) -> Result<(), String> {
    let row = app
        .db
        .col_get("models", id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("El modelo {id} no existe"))?;
    let name = row.doc["name"].as_str().unwrap_or(id);
    if row.doc["model_type"] != "image" {
        return Err(format!("{name} no es un modelo de generación de imágenes"));
    }
    let provider = row.doc["provider_id"].as_str().unwrap_or_default();
    if !has_adapter(provider) {
        return Err(format!(
            "Hive todavía no sabe generar imágenes con el provider {provider}"
        ));
    }
    if !has_key(app, provider) {
        return Err(format!(
            "Primero configura la API key del provider {provider}"
        ));
    }
    Ok(())
}

/// A finished picture: its bytes and real type.
pub(crate) struct Generated {
    pub bytes: Vec<u8>,
    pub mime: String,
}

fn failure(message: impl Into<String>, retryable: bool) -> (String, bool) {
    (message.into(), retryable)
}

/// Ask NVIDIA for one picture. `base` is the genai endpoint root; tests point it at a local server.
/// The bodies are validated with `additionalProperties:false`: a field too many (a `seed`) is a 422,
/// so only `prompt`, `width`, `height` and `steps` go (both catalog models are few-step distilled ones).
pub(crate) async fn nvidia(
    base: &str,
    api_key: &str,
    wire_id: &str,
    prompt: &str,
    width: u32,
    height: u32,
    retry_delay: Duration,
) -> Result<Generated, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| "no se pudo crear el cliente HTTP".to_owned())?;
    let url = format!("{}/{}", base.trim_end_matches('/'), wire_id);
    let body = json!({"prompt":prompt,"width":width,"height":height,"steps":4});
    let mut last = failure("No se pudo generar la imagen.", true);
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(retry_delay).await;
        }
        let response = match client
            .post(&url)
            .bearer_auth(api_key)
            .header("Accept", "application/json")
            .json(&body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                last = failure(
                    if error.is_timeout() {
                        "NVIDIA tardó demasiado en generar la imagen.".to_owned()
                    } else {
                        "No se pudo contactar a NVIDIA.".to_owned()
                    },
                    true,
                );
                continue;
            }
        };
        let status = response.status().as_u16();
        match status {
            401 | 403 => {
                return Err(
                    "NVIDIA rechazó la API key (revisa la clave del provider NVIDIA).".into(),
                );
            }
            404 => {
                return Err(format!(
                    "NVIDIA ya no ofrece el modelo {wire_id}. Elige otro en Providers → Imagen."
                ));
            }
            429 => {
                last = failure(
                    "NVIDIA alcanzó el límite de solicitudes de la cuenta de prueba. Espera un momento.",
                    true,
                );
                continue;
            }
            500.. => {
                last = failure(
                    format!("NVIDIA falló al generar la imagen (HTTP {status})."),
                    true,
                );
                continue;
            }
            _ => {}
        }
        let text = response
            .text()
            .await
            .map_err(|_| "No se pudo leer la respuesta de NVIDIA.".to_owned())?;
        if !(200..300).contains(&status) {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .map(|j| match &j["detail"] {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| text.clone());
            let detail: String = detail.chars().take(200).collect();
            return Err(format!(
                "NVIDIA rechazó la solicitud (HTTP {status}): {detail}"
            ));
        }
        let json: Value = serde_json::from_str(&text)
            .map_err(|_| "NVIDIA devolvió una respuesta que no es JSON.".to_owned())?;
        let artifact = &json["artifacts"][0];
        if let Some(reason) = artifact["finishReason"].as_str()
            && reason != "SUCCESS"
        {
            return Err(if reason == "CONTENT_FILTERED" {
                "El filtro de contenido de NVIDIA bloqueó esta imagen. Prueba con otra descripción."
                    .into()
            } else {
                format!("NVIDIA no completó la imagen ({reason}).")
            });
        }
        let encoded = artifact["base64"]
            .as_str()
            .ok_or("NVIDIA no devolvió ninguna imagen.")?;
        let encoded = encoded.rsplit_once(',').map_or(encoded, |(_, data)| data);
        use base64::{Engine, engine::general_purpose::STANDARD};
        let bytes = STANDARD
            .decode(encoded.trim())
            .map_err(|_| "NVIDIA devolvió una imagen ilegible.".to_owned())?;
        if bytes.len() < 100 {
            return Err("NVIDIA devolvió una imagen vacía.".into());
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err("NVIDIA devolvió una imagen demasiado grande.".into());
        }
        let mime = crate::artifacts::sniff_image(&bytes, "image/png");
        return Ok(Generated { bytes, mime });
    }
    Err(last.0)
}

/// Run one call. Never fails the turn: a problem is a result the model can read.
///
/// On success the result carries the artifact (`artifact_id`, `path`, `mime_type`) the turn delivers.
pub(crate) async fn execute(
    app: &Arc<App>,
    user: &str,
    workspace: Option<&Path>,
    arguments: Value,
    thread: &str,
    cancel: &CancellationToken,
) -> Value {
    // A channel's own model wins over the system's; an empty one means the channel makes no pictures.
    let preferred = channel_choice(app, user, thread);
    if preferred.as_deref() == Some("") {
        return json!({"ok":false,"error":"La creación de imágenes está desactivada en este canal."});
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => json!({"ok":false,"error":"cancelado"}),
        result = run_with(app, user, workspace, &arguments, NVIDIA_GENAI, Duration::from_millis(1500), preferred.as_deref()) => result,
    }
}

#[cfg(test)]
pub(crate) async fn run(
    app: &Arc<App>,
    user: &str,
    workspace: Option<&Path>,
    arguments: &Value,
    nvidia_base: &str,
    retry_delay: Duration,
) -> Value {
    run_with(
        app,
        user,
        workspace,
        arguments,
        nvidia_base,
        retry_delay,
        None,
    )
    .await
}

/// The aspect ratio as the providers that take a ratio (not pixels) name it.
fn ratio(aspect: &str) -> &'static str {
    match aspect {
        "landscape" => "16:9",
        "portrait" => "9:16",
        "4:3" => "4:3",
        "3:4" => "3:4",
        _ => "1:1",
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| "no se pudo crear el cliente HTTP".to_owned())
}

fn picture(bytes: Vec<u8>, who: &str) -> Result<Generated, String> {
    if bytes.len() < 100 {
        return Err(format!("{who} devolvió una imagen vacía."));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!("{who} devolvió una imagen demasiado grande."));
    }
    let mime = crate::artifacts::sniff_image(&bytes, "image/png");
    Ok(Generated { bytes, mime })
}

/// What a provider answered to a failed request, in words the person can act on.
fn rejected(who: &str, status: u16, body: &str, wire_id: &str) -> String {
    match status {
        401 | 403 => format!("{who} rechazó la API key (revisa la clave del proveedor)."),
        404 => format!("{who} ya no ofrece el modelo {wire_id}. Elige otro en Providers → Imagen."),
        429 => format!("{who} alcanzó su límite de solicitudes. Espera un momento."),
        500.. => format!("{who} falló al generar la imagen (HTTP {status})."),
        _ => {
            let detail = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|j| {
                    j["error"]["message"]
                        .as_str()
                        .or_else(|| j["error"].as_str())
                        .or_else(|| j["message"].as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            let detail: String = detail.chars().take(200).collect();
            format!("{who} rechazó la solicitud (HTTP {status}): {detail}")
        }
    }
}

/// OpenAI-compatible `POST {base}/images/generations` (OpenAI's `gpt-image`, HiveAgents): one picture, as base64 or
/// as a link to download.
pub(crate) async fn openai_compatible(
    who: &str,
    base: &str,
    api_key: &str,
    wire_id: &str,
    prompt: &str,
    aspect: &str,
) -> Result<Generated, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let size = match aspect {
        "landscape" | "4:3" => "1536x1024",
        "portrait" | "3:4" => "1024x1536",
        _ => "1024x1024",
    };
    let client = http_client()?;
    let response = client
        .post(format!("{}/images/generations", base.trim_end_matches('/')))
        .bearer_auth(api_key)
        .json(&json!({"model":wire_id,"prompt":prompt,"size":size,"n":1}))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("{who} tardó demasiado en generar la imagen.")
            } else {
                format!("No se pudo contactar a {who}.")
            }
        })?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(rejected(who, status, &body, wire_id));
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|_| format!("{who} devolvió una respuesta que no es JSON."))?;
    let item = &json["data"][0];
    if let Some(encoded) = item["b64_json"].as_str() {
        let bytes = STANDARD
            .decode(encoded.trim())
            .map_err(|_| format!("{who} devolvió una imagen ilegible."))?;
        return picture(bytes, who);
    }
    let link = item["url"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .ok_or_else(|| format!("{who} no devolvió ninguna imagen."))?;
    let mut response = client
        .get(link)
        .send()
        .await
        .map_err(|_| format!("No se pudo descargar la imagen de {who}."))?;
    if !response.status().is_success() {
        return Err(format!("No se pudo descargar la imagen de {who}."));
    }
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if bytes.len() + chunk.len() > MAX_IMAGE_BYTES {
            return Err(format!("{who} devolvió una imagen demasiado grande."));
        }
        bytes.extend_from_slice(&chunk);
    }
    picture(bytes, who)
}

/// Gemini's image models: `generateContent` asking for an image back, with the aspect ratio.
pub(crate) async fn gemini(
    base: &str,
    api_key: &str,
    wire_id: &str,
    prompt: &str,
    aspect: &str,
) -> Result<Generated, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let response = http_client()?
        .post(format!("{}/models/{wire_id}:generateContent", base.trim_end_matches('/')))
        .header("x-goog-api-key", api_key)
        .json(&json!({"contents":[{"parts":[{"text":prompt}]}],
            "generationConfig":{"responseModalities":["TEXT","IMAGE"],"imageConfig":{"aspectRatio":ratio(aspect)}}}))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "Gemini tardó demasiado en generar la imagen.".to_owned()
            } else {
                "No se pudo contactar a Gemini.".to_owned()
            }
        })?;
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(rejected("Gemini", status, &body, wire_id));
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|_| "Gemini devolvió una respuesta que no es JSON.".to_owned())?;
    if let Some(reason) = json["promptFeedback"]["blockReason"].as_str() {
        return Err(format!(
            "Gemini bloqueó esta descripción ({reason}). Prueba con otra."
        ));
    }
    let data = json["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| {
            p["inlineData"]["data"]
                .as_str()
                .or_else(|| p["inline_data"]["data"].as_str())
        })
        .ok_or(
            "Gemini no devolvió ninguna imagen (puede que el filtro de contenido la bloqueara).",
        )?;
    let bytes = STANDARD
        .decode(data)
        .map_err(|_| "Gemini devolvió una imagen ilegible.".to_owned())?;
    picture(bytes, "Gemini")
}

async fn run_with(
    app: &Arc<App>,
    user: &str,
    workspace: Option<&Path>,
    arguments: &Value,
    nvidia_base: &str,
    retry_delay: Duration,
    preferred: Option<&str>,
) -> Value {
    let prompt = arguments["prompt"].as_str().unwrap_or_default().trim();
    if prompt.is_empty() {
        return json!({"ok":false,"error":"Falta la descripción de la imagen."});
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return json!({"ok":false,"error":format!("La descripción es demasiado larga (máximo {MAX_PROMPT_CHARS} caracteres).")});
    }
    let aspect = arguments["aspect_ratio"].as_str().unwrap_or("square");
    let (name, width, height) = ASPECTS
        .iter()
        .find(|a| a.0 == aspect)
        .copied()
        .unwrap_or(ASPECTS[0]);
    let Some(model) = preferred.map(str::to_owned).or_else(|| model_id(app)) else {
        return json!({"ok":false,"error":"No hay un modelo de generación de imágenes configurado.",
            "needs_configuration":true,
            "hint":"Dile a la persona que elija el modelo en Providers → Imagen → «Modelo generador de imágenes»."});
    };
    let Some((provider, row)) = usable(app, &model, preferred.is_some()) else {
        return json!({"ok":false,"error":format!("El modelo de imágenes {model} ya no está disponible. Elige otro en Providers → Imagen."),
            "needs_configuration":true});
    };
    let key = match config::secret(&app.db, &app.home, &format!("provider:{provider}:api_key")) {
        Ok(Some(key)) if !key.is_empty() => key,
        _ => {
            return json!({"ok":false,"error":format!("Falta la API key del provider {provider}."),"needs_configuration":true});
        }
    };
    let wire = config::wire_model(&provider, row["id"].as_str().unwrap_or(&model)).to_owned();
    let provider_base = app
        .db
        .col_get("providers", &provider)
        .ok()
        .flatten()
        .and_then(|p| {
            p.doc["base_url"]
                .as_str()
                .map(|b| b.trim().trim_end_matches('/').to_owned())
        })
        .filter(|b| !b.is_empty());
    let made = match provider.as_str() {
        "openai" => {
            let base = provider_base.unwrap_or_else(|| "https://api.openai.com/v1".into());
            openai_compatible("OpenAI", &base, &key, &wire, prompt, name).await
        }
        "hiveagents" => {
            let base = format!("{}/v1", crate::video::hiveagents::base(app));
            openai_compatible("HiveAgents", &base, &key, &wire, prompt, name).await
        }
        "gemini" => {
            let base = provider_base.unwrap_or_else(|| GEMINI_API.into());
            gemini(&base, &key, &wire, prompt, name).await
        }
        _ => nvidia(nvidia_base, &key, &wire, prompt, width, height, retry_delay).await,
    };
    let generated = match made {
        Ok(generated) => generated,
        Err(error) => return json!({"ok":false,"error":error}),
    };
    let artifact = match crate::artifacts::create(
        app,
        &generated.bytes,
        &generated.mime,
        "generated_image",
        user,
        None,
        crate::artifacts::Visible {
            workspace,
            folder: "imagenes",
            label: prompt,
        },
    ) {
        Ok(artifact) => artifact,
        Err(error) => {
            return json!({"ok":false,"error":format!("No se pudo guardar la imagen: {error}")});
        }
    };
    json!({"ok":true,
        "artifact_id":artifact["id"],"path":artifact["path"],"mime_type":artifact["mime_type"],
        "model":model,"aspect_ratio":name,
        "message":format!("Imagen creada con {model} ({name}). Ya se muestra a la persona junto a tu respuesta y quedó guardada en su equipo: {}. Si pregunta dónde está, dale esa ruta. No incluyas enlaces ni base64. Cierra con una frase breve sobre lo que creaste y ofrece ajustes (otro estilo, formato u otra idea).", artifact["path"].as_str().unwrap_or_default())})
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A one-shot HTTP server that answers each connection with the next canned `(status, body)`.
    async fn fake(responses: Vec<(u16, String)>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1/genai", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 16384];
                let mut read = 0;
                loop {
                    let n = socket.read(&mut buffer[read..]).await.unwrap();
                    read += n;
                    let text = String::from_utf8_lossy(&buffer[..read]).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length = text[..head_end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if read >= head_end + 4 + length {
                            requests.push(text);
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            requests
        });
        (base, handle)
    }

    fn jpeg_body() -> String {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0];
        bytes.extend(std::iter::repeat_n(7u8, 300));
        json!({"artifacts":[{"base64":STANDARD.encode(bytes),"finishReason":"SUCCESS"}]})
            .to_string()
    }

    fn png_b64() -> String {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend(std::iter::repeat_n(3u8, 300));
        STANDARD.encode(bytes)
    }

    #[tokio::test]
    async fn openai_compatible_providers_return_base64_and_say_what_failed() {
        let (base, server) = fake(vec![
            (200, json!({"data":[{"b64_json":png_b64()}]}).to_string()),
            (401, "{}".into()),
            (
                400,
                json!({"error":{"message":"prompt bloqueado"}}).to_string(),
            ),
        ])
        .await;
        let ok = openai_compatible(
            "OpenAI",
            &base,
            "sk-secret",
            "gpt-image",
            "un faro",
            "landscape",
        )
        .await
        .unwrap();
        assert_eq!(ok.mime, "image/png");
        let key = openai_compatible("OpenAI", &base, "sk-bad", "gpt-image", "x", "square").await;
        assert!(key.err().unwrap().contains("rechazó la API key"));
        let bad = openai_compatible("HiveAgents", &base, "k", "m", "x", "square").await;
        let bad = bad.err().unwrap();
        assert!(
            bad.contains("prompt bloqueado") && !bad.contains("k"),
            "{bad}"
        );
        let requests = server.await.unwrap();
        assert!(
            requests[0].starts_with("POST /v1/genai/images/generations"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0]
                .to_lowercase()
                .contains("authorization: bearer sk-secret")
        );
        assert!(
            requests[0].contains("\"size\":\"1536x1024\"")
                && requests[0].contains("\"model\":\"gpt-image\"")
        );
    }

    #[tokio::test]
    async fn gemini_asks_for_an_image_with_the_ratio_and_reads_inline_data() {
        let reply = json!({"candidates":[{"content":{"parts":[
            {"text":"Aquí tienes"},{"inlineData":{"mimeType":"image/png","data":png_b64()}}]}}]});
        let (base, server) = fake(vec![
            (200, reply.to_string()),
            (
                200,
                json!({"candidates":[{"content":{"parts":[{"text":"no puedo"}]}}]}).to_string(),
            ),
        ])
        .await;
        let ok = gemini(&base, "g-secret", "gemini-nano", "un faro", "portrait")
            .await
            .unwrap();
        assert_eq!(ok.mime, "image/png");
        let none = gemini(&base, "g-secret", "gemini-nano", "x", "square").await;
        assert!(none.err().unwrap().contains("no devolvió ninguna imagen"));
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("POST /v1/genai/models/gemini-nano:generateContent"));
        assert!(
            requests[0]
                .to_lowercase()
                .contains("x-goog-api-key: g-secret")
        );
        assert!(requests[0].contains("\"aspectRatio\":\"9:16\""));
    }

    #[tokio::test]
    async fn a_channel_can_name_its_own_image_model_or_turn_images_off() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = Arc::new(App::open(home.path().to_owned()).unwrap());
        let model = "gpt-image-2.6-sunburst";
        app.db
            .col_put(
                "providers",
                "openai",
                &json!({"id":"openai","enabled":true,"active":true,"base_url":null}),
                PutOptions::default(),
            )
            .unwrap();
        // Disabled model: not usable by a channel.
        app.db.col_put("models", model, &json!({"id":model,"provider_id":"openai","model_type":"image","enabled":false,"active":false}), PutOptions::default()).unwrap();
        config::store_secret(&app, "provider:openai:api_key", "sk-secret").unwrap();
        assert!(offer(&app).is_none());
        assert!(usable(&app, model, true).is_none());
        let row = app.db.col_get("models", model).unwrap().unwrap();
        app.db.col_put("models", model, &json!({"id":model,"provider_id":"openai","model_type":"image","enabled":true,"active":true}), PutOptions { expected_version: Some(row.version) }).unwrap();
        assert_eq!(usable(&app, model, true).unwrap().0, "openai");
        // An inactive provider stops its models from being used by a channel.
        let provider = app.db.col_get("providers", "openai").unwrap().unwrap();
        app.db
            .col_put(
                "providers",
                "openai",
                &json!({"id":"openai","enabled":true,"active":false}),
                PutOptions {
                    expected_version: Some(provider.version),
                },
            )
            .unwrap();
        assert!(usable(&app, model, true).is_none());
    }

    #[tokio::test]
    async fn it_sends_the_minimal_body_and_reads_the_picture() {
        let (base, server) = fake(vec![(200, jpeg_body())]).await;
        let out = nvidia(
            &base,
            "nvapi-test",
            "black-forest-labs/flux.2-klein-4b",
            "un faro",
            768,
            1344,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(out.mime, "image/jpeg");
        let requests = server.await.unwrap();
        let request = &requests[0];
        assert!(request.starts_with("POST /v1/genai/black-forest-labs/flux.2-klein-4b "));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer nvapi-test")
        );
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        // Nothing else: the endpoint rejects unknown fields (a `seed` is a 422).
        assert_eq!(
            body,
            json!({"prompt":"un faro","width":768,"height":1344,"steps":4})
        );
    }

    #[tokio::test]
    async fn it_retries_once_on_a_server_error_and_then_works() {
        let (base, server) = fake(vec![(503, "{}".into()), (200, jpeg_body())]).await;
        let out = nvidia(&base, "k", "m/x", "p", 1024, 1024, Duration::ZERO).await;
        assert!(out.is_ok());
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_errors_are_readable_and_a_rejected_key_is_not_retried() {
        let (base, server) = fake(vec![(401, "{}".into())]).await;
        let error = nvidia(&base, "k", "m/x", "p", 1024, 1024, Duration::ZERO)
            .await
            .err()
            .unwrap();
        assert!(error.contains("rechazó la API key"));
        assert_eq!(server.await.unwrap().len(), 1);

        let (base, _) = fake(vec![(404, "{}".into())]).await;
        assert!(
            nvidia(&base, "k", "m/x", "p", 1024, 1024, Duration::ZERO)
                .await
                .err()
                .unwrap()
                .contains("ya no ofrece el modelo")
        );

        let (base, _) = fake(vec![(
            422,
            json!({"detail":"seed no permitido"}).to_string(),
        )])
        .await;
        let error = nvidia(&base, "k", "m/x", "p", 1024, 1024, Duration::ZERO)
            .await
            .err()
            .unwrap();
        assert!(error.contains("HTTP 422") && error.contains("seed no permitido"));

        let blocked =
            json!({"artifacts":[{"base64":"","finishReason":"CONTENT_FILTERED"}]}).to_string();
        let (base, _) = fake(vec![(200, blocked)]).await;
        assert!(
            nvidia(&base, "k", "m/x", "p", 1024, 1024, Duration::ZERO)
                .await
                .err()
                .unwrap()
                .contains("filtro de contenido")
        );
    }

    #[tokio::test]
    async fn two_failures_in_a_row_give_up_with_the_last_reason() {
        let (base, _) = fake(vec![(429, "{}".into()), (429, "{}".into())]).await;
        let error = nvidia(&base, "k", "m/x", "p", 1024, 1024, Duration::ZERO)
            .await
            .err()
            .unwrap();
        assert!(error.contains("límite de solicitudes"));
    }

    #[tokio::test]
    async fn the_tool_saves_the_picture_in_the_workspace_with_the_stored_key() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = Arc::new(App::open(home.path().to_owned()).unwrap());
        let workspace = tempfile::tempdir().unwrap();
        let model = "nvidia/black-forest-labs/flux.2-klein-4b";
        // Not configured yet: a result the model can read, with where to fix it.
        let none = run(
            &app,
            "u1",
            None,
            &json!({"prompt":"un faro"}),
            "http://127.0.0.1:9",
            Duration::ZERO,
        )
        .await;
        assert_eq!(none["ok"], false);
        assert_eq!(none["needs_configuration"], true);

        app.db.col_put("models", model, &json!({"id":model,"provider_id":"nvidia","name":"Klein","model_type":"image","enabled":true,"active":true}), PutOptions::default()).unwrap();
        config::store_secret(&app, "provider:nvidia:api_key", "nvapi-secret").unwrap();
        app.db
            .col_put(
                SETTINGS,
                SETTING_ID,
                &json!({"model_id":model}),
                PutOptions::default(),
            )
            .unwrap();

        let (base, server) = fake(vec![(200, jpeg_body())]).await;
        let result = run(
            &app,
            "u1",
            Some(workspace.path()),
            &json!({"prompt":"Un faro al amanecer","aspect_ratio":"landscape"}),
            &base,
            Duration::ZERO,
        )
        .await;
        assert_eq!(result["ok"], true, "{result}");
        let path = std::path::PathBuf::from(result["path"].as_str().unwrap());
        assert!(
            path.starts_with(workspace.path().join("imagenes")),
            "{path:?}"
        );
        assert!(path.exists());
        assert_eq!(result["mime_type"], "image/jpeg");
        assert!(
            result["message"]
                .as_str()
                .unwrap()
                .contains("quedó guardada en su equipo")
        );
        let request = &server.await.unwrap()[0];
        // The real key (decrypted from HiveDB) is what goes out, the model's wire id is in the URL, and the size follows the ratio.
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer nvapi-secret")
        );
        assert!(request.starts_with("POST /v1/genai/black-forest-labs/flux.2-klein-4b "));
        assert!(request.contains("\"width\":1344") && request.contains("\"height\":768"));
        let stored = app
            .db
            .col_get("artifacts", result["artifact_id"].as_str().unwrap())
            .unwrap()
            .unwrap()
            .doc;
        assert_eq!(
            (stored["kind"].as_str(), stored["user_id"].as_str()),
            (Some("generated_image"), Some("u1"))
        );

        // A prompt that is empty never reaches the provider.
        let empty = run(
            &app,
            "u1",
            None,
            &json!({"prompt":"  "}),
            "http://127.0.0.1:9",
            Duration::ZERO,
        )
        .await;
        assert_eq!(empty["ok"], false);
    }
}
