//! The 21 Google tools: Gmail (13), Calendar (5) and Drive (3). Offered to the coordinator while the account is
//! connected, one service at a time. Anything irreversible comes back as `needs_confirmation` until it is
//! repeated with `confirmed=true`; there is no permanent deletion of mail.
use super::{Body, GoogleError, json};
use crate::config::App;
use base64::{Engine, engine::general_purpose::STANDARD, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json as j};
use std::path::Path;

type Q = Vec<(&'static str, String)>;

const GMAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const CALENDAR: &str = "https://www.googleapis.com/calendar/v3";
const DRIVE: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const MAX_DOWNLOAD: usize = 50 * 1024 * 1024;
const MAX_ATTACH_TOTAL: usize = 18 * 1024 * 1024;
const INLINE_TEXT: usize = 20_000;

/// Every tool with the service that must be connected for it.
pub(crate) const NAMES: [(&str, &str); 21] = [
    ("gmail_search", "gmail"),
    ("gmail_read", "gmail"),
    ("gmail_thread", "gmail"),
    ("gmail_send", "gmail"),
    ("gmail_reply", "gmail"),
    ("gmail_forward", "gmail"),
    ("gmail_draft_save", "gmail"),
    ("gmail_draft_list", "gmail"),
    ("gmail_draft_send", "gmail"),
    ("gmail_draft_delete", "gmail"),
    ("gmail_modify", "gmail"),
    ("gmail_labels", "gmail"),
    ("gmail_attachment_download", "gmail"),
    ("gcal_list_events", "calendar"),
    ("gcal_create_event", "calendar"),
    ("gcal_update_event", "calendar"),
    ("gcal_delete_event", "calendar"),
    ("gcal_freebusy", "calendar"),
    ("gdrive_search", "drive"),
    ("gdrive_download", "drive"),
    ("gdrive_upload", "drive"),
];

pub(crate) fn is_tool(name: &str) -> bool {
    NAMES.iter().any(|(n, _)| *n == name)
}

/// The row's description in the tools settings (Spanish).
pub(crate) fn describe(name: &str) -> &'static str {
    match name {
        "gmail_search" => {
            "Buscar correos en Gmail con la sintaxis de Gmail (from:, subject:, is:unread). (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_read" => {
            "Leer un correo completo de Gmail por id. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_thread" => {
            "Leer una conversación completa de Gmail. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_send" => {
            "Enviar un correo nuevo desde Gmail, con adjuntos; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_reply" => {
            "Responder un correo manteniendo el hilo, o responder a todos; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_forward" => {
            "Reenviar un correo con su texto y adjuntos; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_draft_save" => {
            "Crear o editar un borrador de Gmail sin enviarlo. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_draft_list" => {
            "Listar los borradores de Gmail. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_draft_send" => {
            "Enviar un borrador existente de Gmail; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_draft_delete" => {
            "Borrar un borrador de Gmail; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_modify" => {
            "Marcar leído o no leído, destacar, archivar, mandar a la papelera o etiquetar correos. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_labels" => {
            "Listar, crear, renombrar o borrar etiquetas de Gmail. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gmail_attachment_download" => {
            "Descargar un adjunto de un correo recibido a tu carpeta de descargas. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gcal_list_events" => {
            "Listar eventos de Google Calendar en un rango. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gcal_create_event" => {
            "Crear un evento en Google Calendar, con invitados y Meet; con invitados pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gcal_update_event" => {
            "Modificar un evento de Google Calendar; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gcal_delete_event" => {
            "Cancelar un evento de Google Calendar; pide confirmación. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gcal_freebusy" => {
            "Consultar disponibilidad (ocupado/libre) de uno o varios calendarios. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gdrive_search" => {
            "Buscar archivos en Google Drive por nombre o contenido. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gdrive_download" => {
            "Descargar o exportar un archivo de Google Drive a tu carpeta de descargas. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        "gdrive_upload" => {
            "Subir un archivo nuevo a Google Drive. (Requiere conectar tu cuenta de Google en tu perfil.)"
        }
        _ => "",
    }
}

// ─── Specs ───────────────────────────────────────────────────────────────────

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    j!({"name":name,"description":description,
        "parameters":{"type":"object","additionalProperties":false,"properties":properties,"required":required},
        "allow_repeated_results":false})
}

fn confirmed() -> Value {
    j!({"type":"boolean","description":"Debe ser true solo después de que la persona aprobó explícitamente la acción."})
}

fn attachments_param() -> Value {
    j!({"type":"array","description":"Files to attach: each with the exact artifact_id of a file already made or downloaded, or a workspace path.",
        "items":{"type":"object","additionalProperties":false,"properties":{
            "artifact_id":{"type":"string","description":"Exact id of an artifact."},
            "path":{"type":"string","description":"Relative path of a file in the agent's workspace (when there is no artifact_id)."},
            "filename":{"type":"string","description":"Name shown to the recipient, with extension (optional)."}}}})
}

const ISO: &str = "ISO 8601. Prefer an explicit offset (2026-12-01T10:00:00-05:00); a bare date creates an all-day event.";

const MODIFY_ACTIONS: [&str; 10] = [
    "mark_read",
    "mark_unread",
    "star",
    "unstar",
    "archive",
    "move_to_inbox",
    "mark_important",
    "mark_not_important",
    "trash",
    "untrash",
];

/// The specs of the tools whose service is connected.
pub(crate) fn specs(connected: &[&str]) -> Vec<Value> {
    let all = [
        ("gmail", gmail_specs()),
        ("calendar", calendar_specs()),
        ("drive", drive_specs()),
    ];
    all.into_iter()
        .filter(|(service, _)| connected.contains(service))
        .flat_map(|(_, specs)| specs)
        .collect()
}

fn gmail_specs() -> Vec<Value> {
    let s = |d: &str| j!({"type":"string","description":d});
    vec![
        tool(
            "gmail_search",
            "Search the user's Gmail. Accepts Gmail query syntax (from:, to:, subject:, is:unread, after:2026/01/31, has:attachment, label:). Returns id, sender, subject, date and snippet. Spanish: buscar correos, correos sin leer, correos de, bandeja de entrada",
            j!({"query":s("Gmail search query. Empty = most recent messages."),"max_results":{"type":"number","minimum":1,"maximum":20,"description":"1-20. Default 10."}}),
            &[],
        ),
        tool(
            "gmail_read",
            "Read one Gmail message in full (headers, text body, attachment names) by id from gmail_search. Spanish: leer correo, abrir correo, contenido del correo",
            j!({"message_id":s("Message id returned by gmail_search.")}),
            &["message_id"],
        ),
        tool(
            "gmail_thread",
            "Read a whole conversation thread (all messages in order, text bodies trimmed). Spanish: leer conversación, hilo de correos, historial del correo",
            j!({"thread_id":{"type":"string"}}),
            &["thread_id"],
        ),
        tool(
            "gmail_send",
            "Send a NEW email from the user's Gmail (to reply use gmail_reply). IRREVERSIBLE: first call returns a preview and needs_confirmation; repeat with confirmed=true only after the user approves. Spanish: enviar correo, mandar email, escribir un correo, enviar con adjunto",
            j!({"to":s("Recipients, comma separated."),"subject":{"type":"string"},"body":s("Email body as clean HTML (<p>, <strong>, <ul><li>, <a href>, <table>); plain text is converted to paragraphs."),"cc":{"type":"string"},"bcc":{"type":"string"},"attachments":attachments_param(),"confirmed":confirmed()}),
            &["to", "subject", "body"],
        ),
        tool(
            "gmail_reply",
            "Reply to an email in its thread (keeps subject, In-Reply-To and recipients). reply_all=true also includes the other recipients. IRREVERSIBLE unless save_as_draft=true: first call returns a preview and needs_confirmation; repeat with confirmed=true after the user approves. Spanish: responder correo, contestar email, responder a todos",
            j!({"message_id":s("Id of the message being answered (from gmail_search/gmail_read)."),"body":s("Reply body as clean HTML; plain text is converted to paragraphs."),
                "reply_all":s_bool("Include the original To/Cc recipients. Default false."),"save_as_draft":s_bool("Save the reply as a draft instead of sending."),
                "attachments":attachments_param(),"confirmed":confirmed()}),
            &["message_id", "body"],
        ),
        tool(
            "gmail_forward",
            "Forward an email to new recipients with an optional note, including the original text and (by default) its attachments. IRREVERSIBLE: needs_confirmation first, then confirmed=true after user approval. Spanish: reenviar correo, forward, pasar este correo a",
            j!({"message_id":{"type":"string"},"to":s("Recipients, comma separated."),"note":s("Optional text placed above the forwarded message."),"cc":{"type":"string"},
                "include_attachments":s_bool("Default true."),"confirmed":confirmed()}),
            &["message_id", "to"],
        ),
        tool(
            "gmail_draft_save",
            "Create a Gmail draft, or EDIT an existing one by passing draft_id (the whole draft is replaced: read it first with gmail_read and resend every field). Never sends anything. Spanish: crear borrador, editar borrador, guardar borrador",
            j!({"draft_id":s("Existing draft to replace. Omit to create a new one."),"to":{"type":"string"},"subject":{"type":"string"},"body":{"type":"string"},
                "cc":{"type":"string"},"bcc":{"type":"string"},"attachments":attachments_param()}),
            &["to", "subject", "body"],
        ),
        tool(
            "gmail_draft_list",
            "List the user's Gmail drafts (draft_id, message_id, recipients, subject). Use gmail_read with message_id for the body. Spanish: ver borradores, mis borradores",
            j!({"max_results":{"type":"number","minimum":1,"maximum":20,"description":"Default 10."}}),
            &[],
        ),
        tool(
            "gmail_draft_send",
            "Send an existing draft. IRREVERSIBLE: needs_confirmation first, then confirmed=true after user approval. Spanish: enviar borrador",
            j!({"draft_id":{"type":"string"},"confirmed":confirmed()}),
            &["draft_id"],
        ),
        tool(
            "gmail_draft_delete",
            "Permanently delete a draft. Needs confirmation (needs_confirmation, then confirmed=true). Spanish: borrar borrador, eliminar borrador",
            j!({"draft_id":{"type":"string"},"confirmed":confirmed()}),
            &["draft_id"],
        ),
        tool(
            "gmail_modify",
            "Organize one or many messages (up to 50): mark read/unread, star/unstar, archive, move back to inbox, mark important, send to trash or restore, and add/remove labels. Reversible, no confirmation needed. Spanish: marcar como leído, marcar no leído, archivar correo, destacar, mover a la papelera, poner etiqueta",
            j!({"message_ids":{"type":"array","items":{"type":"string"},"description":"Message ids (from gmail_search). Max 50."},
                "action":{"type":"string","enum":MODIFY_ACTIONS,"description":"Optional preset action."},
                "add_labels":{"type":"array","items":{"type":"string"},"description":"Label names or ids to add."},
                "remove_labels":{"type":"array","items":{"type":"string"},"description":"Label names or ids to remove."}}),
            &["message_ids"],
        ),
        tool(
            "gmail_labels",
            "Manage Gmail labels: list them (no params), create (create=<name>), rename (label + new_name) or delete (delete=<label>, needs confirmation; mails keep existing but lose the label). System labels cannot be changed. Spanish: ver etiquetas, crear etiqueta, renombrar etiqueta, borrar etiqueta, carpetas de gmail",
            j!({"create":s("Name of a label to create."),"label":s("Label name or id to rename (use with new_name)."),"new_name":{"type":"string"},
                "delete":s("Label name or id to delete."),"confirmed":confirmed()}),
            &[],
        ),
        tool(
            "gmail_attachment_download",
            "Download an attachment of a received email into the person's downloads folder (ids come from gmail_read: message id + attachment_id). Spanish: descargar adjunto, guardar adjunto del correo",
            j!({"message_id":{"type":"string"},"attachment_id":{"type":"string"},"filename":s("Original file name (for the extension).")}),
            &["message_id", "attachment_id"],
        ),
    ]
}

fn s_bool(description: &str) -> Value {
    j!({"type":"boolean","description":description})
}

fn calendar_specs() -> Vec<Value> {
    vec![
        tool(
            "gcal_list_events",
            "List Google Calendar events in a time range (default: the next 7 days). Spanish: ver agenda, qué tengo hoy, próximos eventos, reuniones de la semana",
            j!({"time_min":{"type":"string","description":format!("Range start. {ISO} Default: now.")},"time_max":{"type":"string","description":format!("Range end. {ISO} Default: +7 days.")},
                "query":{"type":"string","description":"Free-text filter."},"calendar_id":{"type":"string","description":"Default: primary."},
                "max_results":{"type":"number","minimum":1,"maximum":50,"description":"Default 20."}}),
            &[],
        ),
        tool(
            "gcal_create_event",
            "Create a Google Calendar event. If it has attendees, Google emails them invitations, so the first call returns needs_confirmation; repeat with confirmed=true after the user approves. Spanish: agendar reunión, crear evento, programar cita, invitar asistentes",
            j!({"summary":{"type":"string","description":"Event title."},"start":{"type":"string","description":ISO},"end":{"type":"string","description":ISO},
                "time_zone":{"type":"string","description":"IANA zone, e.g. America/Bogota. Needed only when start/end have no offset."},
                "description":{"type":"string"},"location":{"type":"string"},
                "attendees":{"type":"array","items":{"type":"string"},"description":"Attendee emails."},
                "add_meet":s_bool("Attach a Google Meet link."),"calendar_id":{"type":"string"},"confirmed":confirmed()}),
            &["summary", "start", "end"],
        ),
        tool(
            "gcal_update_event",
            "Modify fields of an existing Google Calendar event (only the ones provided). Needs user confirmation (needs_confirmation, then confirmed=true). Spanish: mover reunión, cambiar evento, reprogramar cita",
            j!({"event_id":{"type":"string"},"summary":{"type":"string"},"start":{"type":"string","description":ISO},"end":{"type":"string","description":ISO},
                "time_zone":{"type":"string"},"description":{"type":"string"},"location":{"type":"string"},"calendar_id":{"type":"string"},"confirmed":confirmed()}),
            &["event_id"],
        ),
        tool(
            "gcal_delete_event",
            "Delete a Google Calendar event (attendees are notified). IRREVERSIBLE: needs_confirmation first, then confirmed=true. Spanish: cancelar reunión, borrar evento",
            j!({"event_id":{"type":"string"},"calendar_id":{"type":"string"},"confirmed":confirmed()}),
            &["event_id"],
        ),
        tool(
            "gcal_freebusy",
            "Check busy intervals for one or more calendars in a time range to find free slots. Spanish: disponibilidad, horarios libres, cuándo estoy libre",
            j!({"time_min":{"type":"string","description":ISO},"time_max":{"type":"string","description":ISO},
                "calendar_ids":{"type":"array","items":{"type":"string"},"description":"Default: [primary]. Other people's emails work if they share their calendar."}}),
            &["time_min", "time_max"],
        ),
    ]
}

fn drive_specs() -> Vec<Value> {
    vec![
        tool(
            "gdrive_search",
            "Search the user's Google Drive by text (name and content) or with a raw Drive query. Returns id, name, type, modified time and link. Spanish: buscar en drive, encontrar archivo, documentos de google",
            j!({"query":{"type":"string","description":"Words to find in the file name or content."},
                "raw_query":{"type":"string","description":"Advanced Drive `q` expression, e.g. \"mimeType='application/pdf' and modifiedTime > '2026-01-01T00:00:00'\". Overrides query."},
                "folder_id":{"type":"string","description":"Only search inside this folder."},"max_results":{"type":"number","minimum":1,"maximum":50,"description":"Default 15."}}),
            &[],
        ),
        tool(
            "gdrive_download",
            "Download a Drive file (or export a Google Doc as text, a Sheet as CSV, Slides as PDF) into the person's downloads folder. Text content up to 20k chars is also returned inline. Spanish: descargar de drive, leer documento de google, abrir archivo de drive",
            j!({"file_id":{"type":"string","description":"Id returned by gdrive_search."}}),
            &["file_id"],
        ),
        tool(
            "gdrive_upload",
            "Upload a file to the user's Google Drive from text `content` or from a Hive artifact (artifact_id). Creates a new file; never overwrites. Spanish: subir a drive, guardar en drive, enviar archivo a drive",
            j!({"name":{"type":"string","description":"File name including extension."},"content":{"type":"string","description":"Text content (alternative to artifact_id)."},
                "artifact_id":{"type":"string","description":"Hive artifact to upload (alternative to content)."},
                "mime_type":{"type":"string","description":"Default: taken from the artifact, or text/plain."},
                "folder_id":{"type":"string","description":"Destination folder id. Default: Drive root."}}),
            &["name"],
        ),
    ]
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

fn s(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

fn num(v: &Value, default: u64, min: u64, max: u64) -> u64 {
    v.as_f64()
        .filter(|n| n.is_finite())
        .map_or(default, |n| n.max(0.0) as u64)
        .clamp(min, max)
}

/// A path segment, percent-encoded.
fn enc(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn list(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|x| !x.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Irreversible actions do not run until the coordinator confirms with the person and repeats `confirmed:true`.
fn needs_confirmation(args: &Value, preview: Value) -> Option<Value> {
    (args["confirmed"] != true).then(|| {
        j!({"ok":false,"needs_confirmation":true,"error":"Acción pendiente de confirmación de la persona.","preview":preview,
            "hint":"Pregúntale a la persona con este preview. Cuando confirme, repite la llamada con confirmed=true."})
    })
}

/// A value that goes into a mail header must not carry line breaks (header injection).
fn header_safe(value: &str, field: &str) -> Result<String, GoogleError> {
    if value.contains(['\r', '\n']) {
        return Err(format!("{field} no puede contener saltos de línea.").into());
    }
    Ok(value.to_owned())
}

type R = Result<Value, GoogleError>;

async fn get(app: &App, user: &str, service: &str, url: &str, query: Q) -> R {
    json(app, user, service, "GET", url, &query, Body::None).await
}
async fn send(
    app: &App,
    user: &str,
    service: &str,
    method: &str,
    url: &str,
    query: Q,
    body: Value,
) -> R {
    json(app, user, service, method, url, &query, Body::Json(body)).await
}

// ─── Run ─────────────────────────────────────────────────────────────────────

/// Run one tool. Never fails the turn: a problem is a result the model can read.
pub(crate) async fn execute(
    app: &App,
    user: &str,
    workspace: Option<&Path>,
    name: &str,
    args: Value,
) -> Value {
    match run(app, user, workspace, name, &args).await {
        Ok(value) => value,
        Err(GoogleError::NotConfigured) => {
            j!({"ok":false,"error":GoogleError::NotConfigured.to_string(),"hint":"El administrador debe configurar las credenciales de Google."})
        }
        Err(error @ (GoogleError::NotConnected(_) | GoogleError::Scope(_))) => {
            j!({"ok":false,"error":error.to_string(),"needs_connection":true,
            "hint":"Pídele a la persona que conecte su cuenta de Google en Ajustes → Perfil."})
        }
        Err(GoogleError::Api(status, message)) => {
            j!({"ok":false,"error":GoogleError::Api(status, message).to_string(),"status":status})
        }
        Err(error) => j!({"ok":false,"error":error.to_string()}),
    }
}

async fn run(app: &App, user: &str, workspace: Option<&Path>, name: &str, p: &Value) -> R {
    match name {
        "gmail_search" => gmail_search(app, user, p).await,
        "gmail_read" => gmail_read(app, user, p).await,
        "gmail_thread" => gmail_thread(app, user, p).await,
        "gmail_send" => gmail_send(app, user, workspace, p).await,
        "gmail_reply" => gmail_reply(app, user, workspace, p).await,
        "gmail_forward" => gmail_forward(app, user, p).await,
        "gmail_draft_save" => gmail_draft_save(app, user, workspace, p).await,
        "gmail_draft_list" => gmail_draft_list(app, user, p).await,
        "gmail_draft_send" => gmail_draft_send(app, user, p).await,
        "gmail_draft_delete" => gmail_draft_delete(app, user, p).await,
        "gmail_modify" => gmail_modify(app, user, p).await,
        "gmail_labels" => gmail_labels(app, user, p).await,
        "gmail_attachment_download" => gmail_attachment(app, user, workspace, p).await,
        "gcal_list_events" => gcal_list(app, user, p).await,
        "gcal_create_event" => gcal_create(app, user, p).await,
        "gcal_update_event" => gcal_update(app, user, p).await,
        "gcal_delete_event" => gcal_delete(app, user, p).await,
        "gcal_freebusy" => gcal_freebusy(app, user, p).await,
        "gdrive_search" => gdrive_search(app, user, p).await,
        "gdrive_download" => gdrive_download(app, user, workspace, p).await,
        "gdrive_upload" => gdrive_upload(app, user, p).await,
        _ => Err(format!("herramienta de Google desconocida: {name}").into()),
    }
}

// ─── Gmail: reading helpers ──────────────────────────────────────────────────

fn header(message: &Value, name: &str) -> String {
    message["payload"]["headers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|h| {
            h["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .and_then(|h| h["value"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn b64url_decode(data: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD
        .decode(data.trim_end_matches('='))
        .unwrap_or_default()
}

fn find_part(payload: &Value, mime: &str) -> Option<String> {
    if payload["mimeType"] == mime
        && let Some(data) = payload["body"]["data"].as_str()
    {
        return Some(String::from_utf8_lossy(&b64url_decode(data)).into_owned());
    }
    payload["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|part| find_part(part, mime))
}

/// A page's text: styles and scripts dropped, the rest of the tags turned into spaces.
fn strip_html(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut kept = String::new();
    let mut at = 0;
    while at < html.len() {
        let next = ["<style", "<script"]
            .iter()
            .filter_map(|tag| lower[at..].find(tag).map(|i| (i + at, *tag)))
            .min_by_key(|(i, _)| *i);
        let Some((start, tag)) = next else {
            kept.push_str(&html[at..]);
            break;
        };
        kept.push_str(&html[at..start]);
        let close = format!("</{}>", &tag[1..]);
        at = lower[start..]
            .find(&close)
            .map_or(html.len(), |i| start + i + close.len());
    }
    let mut text = String::new();
    let mut in_tag = false;
    for ch in kept.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first `text/plain`; if there is none, the `text/html` without tags.
fn extract_body(payload: &Value) -> String {
    find_part(payload, "text/plain").unwrap_or_else(|| {
        find_part(payload, "text/html")
            .map(|h| strip_html(&h))
            .unwrap_or_default()
    })
}

fn attachments_of(payload: &Value) -> Vec<Value> {
    fn walk(part: &Value, out: &mut Vec<Value>) {
        if let (Some(filename), Some(id)) = (
            part["filename"].as_str().filter(|f| !f.is_empty()),
            part["body"]["attachmentId"].as_str(),
        ) {
            out.push(j!({"filename":filename,"mime_type":part["mimeType"],"size":part["body"]["size"].as_u64().unwrap_or(0),"attachment_id":id}));
        }
        for child in part["parts"].as_array().into_iter().flatten() {
            walk(child, out);
        }
    }
    let mut out = vec![];
    walk(payload, &mut out);
    out
}

fn chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn metadata_query(headers: &[&str]) -> Q {
    let mut q: Q = vec![("format", "metadata".into())];
    q.extend(headers.iter().map(|h| ("metadataHeaders", (*h).to_owned())));
    q
}

async fn gmail_search(app: &App, user: &str, p: &Value) -> R {
    let max = num(&p["max_results"], 10, 1, 20);
    let mut q: Q = vec![("maxResults", max.to_string())];
    if let Some(text) = s(&p["query"]) {
        q.push(("q", text));
    }
    let found = get(app, user, "gmail", &format!("{GMAIL}/messages"), q).await?;
    let ids: Vec<String> = found["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    let fetched = futures_util::future::join_all(ids.iter().map(|id| async move {
        get(
            app,
            user,
            "gmail",
            &format!("{GMAIL}/messages/{}", enc(id)),
            metadata_query(&["From", "Subject", "Date"]),
        )
        .await
    }))
    .await;
    let messages: Vec<Value> = fetched
        .into_iter()
        .flatten()
        .map(|m| {
            j!({"id":m["id"],"thread_id":m["threadId"],"from":header(&m,"From"),"subject":header(&m,"Subject"),"date":header(&m,"Date"),
                "snippet":m["snippet"],"unread":m["labelIds"].as_array().is_some_and(|l| l.iter().any(|x| x == "UNREAD"))})
        })
        .collect();
    Ok(j!({"ok":true,"count":messages.len(),"messages":messages}))
}

async fn gmail_read(app: &App, user: &str, p: &Value) -> R {
    let Some(id) = s(&p["message_id"]) else {
        return Ok(j!({"ok":false,"error":"message_id es obligatorio."}));
    };
    let m = get(
        app,
        user,
        "gmail",
        &format!("{GMAIL}/messages/{}", enc(&id)),
        vec![("format", "full".into())],
    )
    .await?;
    let body = extract_body(&m["payload"]);
    Ok(
        j!({"ok":true,"id":m["id"],"thread_id":m["threadId"],"from":header(&m,"From"),"to":header(&m,"To"),"cc":header(&m,"Cc"),
        "subject":header(&m,"Subject"),"date":header(&m,"Date"),"message_id_header":header(&m,"Message-ID"),
        "body":chars(&body, 20_000),"truncated":body.chars().count() > 20_000,"attachments":attachments_of(&m["payload"])}),
    )
}

async fn gmail_thread(app: &App, user: &str, p: &Value) -> R {
    let Some(id) = s(&p["thread_id"]) else {
        return Ok(j!({"ok":false,"error":"thread_id es obligatorio."}));
    };
    let t = get(
        app,
        user,
        "gmail",
        &format!("{GMAIL}/threads/{}", enc(&id)),
        vec![("format", "full".into())],
    )
    .await?;
    let mut used = 0usize;
    let messages: Vec<Value> = t["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let body = chars(&extract_body(&m["payload"]), 4000);
            used += body.chars().count();
            j!({"id":m["id"],"from":header(m,"From"),"to":header(m,"To"),"date":header(m,"Date"),"subject":header(m,"Subject"),
                "body":if used > 24_000 {"[omitido por tamaño: usa gmail_read]".to_owned()} else {body},"attachments":attachments_of(&m["payload"])})
        })
        .collect();
    Ok(j!({"ok":true,"thread_id":t["id"],"count":messages.len(),"messages":messages}))
}

// ─── Gmail: building messages ────────────────────────────────────────────────

struct Attachment {
    filename: String,
    mime: String,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Raw {
    to: String,
    cc: Option<String>,
    bcc: Option<String>,
    subject: String,
    body: String,
    in_reply_to: Option<String>,
    references: Option<String>,
    attachments: Vec<Attachment>,
}

fn encode_word(text: &str) -> String {
    if text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        text.to_owned()
    } else {
        format!("=?UTF-8?B?{}?=", STANDARD.encode(text.as_bytes()))
    }
}

fn wrap76(b64: &str) -> String {
    b64.as_bytes()
        .chunks(76)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn build_raw(m: &Raw) -> Result<String, GoogleError> {
    let mut lines = vec![format!("To: {}", header_safe(&m.to, "to")?)];
    if let Some(cc) = &m.cc {
        lines.push(format!("Cc: {}", header_safe(cc, "cc")?));
    }
    if let Some(bcc) = &m.bcc {
        lines.push(format!("Bcc: {}", header_safe(bcc, "bcc")?));
    }
    lines.push(format!(
        "Subject: {}",
        encode_word(&header_safe(&m.subject, "subject")?)
    ));
    if let Some(v) = &m.in_reply_to {
        lines.push(format!("In-Reply-To: {}", header_safe(v, "Message-ID")?));
    }
    if let Some(v) = &m.references {
        lines.push(format!("References: {}", header_safe(v, "References")?));
    }
    lines.push("MIME-Version: 1.0".into());
    // El cuerpo siempre sale como HTML, con alternativa de texto: si llegó texto plano, se convierte en párrafos.
    let html = to_html_body(&m.body);
    let text = if looks_like_html(&m.body) {
        html_to_text(&m.body)
    } else {
        m.body.clone()
    };
    let alt = format!("hive_alt_{}", uuid::Uuid::new_v4());
    let alternative = vec![
        format!("Content-Type: multipart/alternative; boundary=\"{alt}\""),
        String::new(),
        format!("--{alt}"),
        "Content-Type: text/plain; charset=UTF-8".into(),
        "Content-Transfer-Encoding: base64".into(),
        String::new(),
        wrap76(&STANDARD.encode(text.as_bytes())),
        format!("--{alt}"),
        "Content-Type: text/html; charset=UTF-8".into(),
        "Content-Transfer-Encoding: base64".into(),
        String::new(),
        wrap76(&STANDARD.encode(html.as_bytes())),
        format!("--{alt}--"),
    ];
    if m.attachments.is_empty() {
        lines.extend(alternative);
    } else {
        let boundary = format!("hive_{}", uuid::Uuid::new_v4());
        lines.extend([
            format!("Content-Type: multipart/mixed; boundary=\"{boundary}\""),
            String::new(),
            format!("--{boundary}"),
        ]);
        lines.extend(alternative);
        for file in &m.attachments {
            let name = encode_word(&header_safe(&file.filename, "filename")?).replace('"', "");
            lines.extend([
                format!("--{boundary}"),
                format!("Content-Type: {}; name=\"{name}\"", file.mime),
                format!("Content-Disposition: attachment; filename=\"{name}\""),
                "Content-Transfer-Encoding: base64".into(),
                String::new(),
                wrap76(&STANDARD.encode(&file.bytes)),
            ]);
        }
        lines.push(format!("--{boundary}--"));
    }
    Ok(URL_SAFE_NO_PAD.encode(lines.join("\r\n").as_bytes()))
}

fn escape_html(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Whether the text has HTML markup of the usual mail kind (`<p>`, `<br>`, `<a …>`, `<table>`…).
fn looks_like_html(t: &str) -> bool {
    const TAGS: [&str; 20] = [
        "p", "div", "br", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "table", "a",
        "strong", "b", "em", "span", "html", "body",
    ];
    let lower = t.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut at = 0;
    while let Some(found) = lower[at..].find('<') {
        let mut k = at + found + 1;
        if bytes.get(k) == Some(&b'/') {
            k += 1;
        }
        let name: String = lower[k..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let after = bytes.get(k + name.len()).copied();
        if TAGS.contains(&name.as_str()) && after.is_none_or(|c| !c.is_ascii_alphanumeric()) {
            return true;
        }
        at += found + 1;
    }
    false
}

/// The body always leaves as HTML: plain text becomes paragraphs.
fn to_html_body(body: &str) -> String {
    let inner = if looks_like_html(body) {
        body.to_owned()
    } else {
        body.split("\n\n")
            .flat_map(|chunk| chunk.split("\n\n"))
            .map(|para| format!("<p>{}</p>", escape_html(para.trim()).replace('\n', "<br>")))
            .collect::<Vec<_>>()
            .join("\n")
    };
    if inner.to_ascii_lowercase().contains("<html") {
        inner
    } else {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body style=\"font-family:Arial,Helvetica,sans-serif;font-size:14px;line-height:1.5;color:#222\">{inner}</body></html>"
        )
    }
}

/// Removes the blocks of `tag` (`<style>…</style>`), whatever the case.
fn strip_block(html: &str, tag: &str) -> String {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut out = String::new();
    let mut rest = html.to_owned();
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find(&open) else {
            out.push_str(&rest);
            return out;
        };
        out.push_str(&rest[..start]);
        match lower[start..].find(&close) {
            Some(end) => rest = rest[start + end + close.len()..].to_owned(),
            None => return out,
        }
    }
}

fn html_to_text(html: &str) -> String {
    let mut text = html.to_owned();
    for tag in ["style", "script", "head"] {
        text = strip_block(&text, tag);
    }
    let mut out = String::new();
    let mut link: Option<String> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '<' {
            out.push(c);
            continue;
        }
        let mut tag = String::new();
        for t in chars.by_ref() {
            if t == '>' {
                break;
            }
            tag.push(t);
        }
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if name == "a" && !tag.starts_with('/') {
            link = tag
                .split("href=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .map(str::to_owned);
        } else if name == "a"
            && let Some(href) = link.take()
        {
            out.push_str(&format!(" ({href})"));
        }
        if name == "br"
            || (tag.starts_with('/') && matches!(name.as_str(), "p" | "div" | "li" | "tr")
                || tag.starts_with("/h") && name.len() == 2)
        {
            out.push('\n');
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&");
    let mut collapsed = String::new();
    let mut breaks = 0;
    for c in out.chars() {
        if c == '\n' {
            breaks += 1;
            if breaks <= 2 {
                collapsed.push(c);
            }
        } else {
            breaks = 0;
            collapsed.push(c);
        }
    }
    collapsed.trim().to_owned()
}

fn attach_names(p: &Value) -> Vec<String> {
    p["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["filename"].as_str().map(str::to_owned))
        .collect()
}

fn load_attachments(
    app: &App,
    user: &str,
    workspace: Option<&Path>,
    p: &Value,
) -> Result<Vec<Attachment>, GoogleError> {
    let mut out = vec![];
    let mut total = 0usize;
    for a in p["attachments"].as_array().into_iter().flatten().take(10) {
        let (bytes, mime, filename) = if let Some(id) = s(&a["artifact_id"]) {
            let Some((bytes, mime)) = crate::artifacts::read(app, user, &id) else {
                return Err(format!("No existe el artifact {id} o ya no está disponible.").into());
            };
            let filename = s(&a["filename"])
                .unwrap_or_else(|| format!("adjunto-{}", id.chars().take(8).collect::<String>()));
            (bytes, mime, filename)
        } else if let Some(rel) = s(&a["path"]) {
            let file = in_workspace(workspace, &rel)?;
            let bytes = std::fs::read(&file)
                .map_err(|_| GoogleError::Other(format!("No existe el archivo {rel}.")))?;
            let name = s(&a["filename"]).unwrap_or_else(|| {
                file.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "adjunto".into())
            });
            let mime = crate::documents::mime_of(&name).to_owned();
            (bytes, mime, name)
        } else {
            return Err("Cada adjunto necesita artifact_id o path.".into());
        };
        total += bytes.len();
        if total > MAX_ATTACH_TOTAL {
            return Err("Los adjuntos superan los 18 MB permitidos por correo.".into());
        }
        out.push(Attachment {
            filename,
            mime,
            bytes,
        });
    }
    Ok(out)
}

/// A file inside the agent's workspace: relative paths only, and nothing that leaves it.
fn in_workspace(workspace: Option<&Path>, rel: &str) -> Result<std::path::PathBuf, GoogleError> {
    let Some(root) = workspace else {
        return Err(
            "No hay una carpeta de trabajo configurada para adjuntar por path; usa artifact_id."
                .into(),
        );
    };
    let root = root
        .canonicalize()
        .map_err(|_| GoogleError::Other("La carpeta de trabajo no existe.".into()))?;
    let joined = root.join(rel);
    let file = joined
        .canonicalize()
        .map_err(|_| GoogleError::Other(format!("No existe el archivo {rel}.")))?;
    if !file.starts_with(&root) || !file.is_file() {
        return Err(format!("El archivo {rel} no está dentro de la carpeta de trabajo.").into());
    }
    Ok(file)
}

/// The headers needed to answer a message and keep the thread.
struct ReplyContext {
    thread_id: String,
    to: String,
    cc: Option<String>,
    subject: String,
    in_reply_to: Option<String>,
    references: Option<String>,
}

async fn reply_context(
    app: &App,
    user: &str,
    message_id: &str,
    reply_all: bool,
) -> Result<ReplyContext, GoogleError> {
    let original = get(
        app,
        user,
        "gmail",
        &format!("{GMAIL}/messages/{}", enc(message_id)),
        metadata_query(&[
            "From",
            "To",
            "Cc",
            "Reply-To",
            "Subject",
            "Message-ID",
            "References",
        ]),
    )
    .await?;
    let mid = header(&original, "Message-ID");
    let reply_to = header(&original, "Reply-To");
    let to = if reply_to.is_empty() {
        header(&original, "From")
    } else {
        reply_to
    };
    let mut cc = String::new();
    if reply_all {
        let me =
            get(app, user, "gmail", &format!("{GMAIL}/profile"), vec![]).await?["emailAddress"]
                .as_str()
                .map(str::to_lowercase);
        let others: Vec<String> =
            format!("{},{}", header(&original, "To"), header(&original, "Cc"))
                .split(',')
                .map(|x| x.trim().to_owned())
                .filter(|x| !x.is_empty())
                .filter(|x| {
                    !me.as_ref()
                        .is_some_and(|me| x.to_lowercase().contains(me.as_str()))
                        && !to.contains(x.as_str())
                })
                .collect();
        cc = others.join(", ");
    }
    let subject = header(&original, "Subject");
    let refs = [header(&original, "References"), mid.clone()]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(ReplyContext {
        thread_id: original["threadId"].as_str().unwrap_or_default().to_owned(),
        to,
        cc: (!cc.is_empty()).then_some(cc),
        subject: if subject.to_ascii_lowercase().starts_with("re:") {
            subject
        } else {
            format!("Re: {subject}")
        },
        in_reply_to: (!mid.is_empty()).then_some(mid),
        references: (!refs.is_empty()).then_some(refs),
    })
}

// ─── Gmail: send, reply, drafts ──────────────────────────────────────────────

fn text_field(p: &Value, key: &str) -> String {
    p[key].as_str().unwrap_or_default().to_owned()
}

async fn gmail_send(app: &App, user: &str, workspace: Option<&Path>, p: &Value) -> R {
    let (Some(to), Some(subject)) = (s(&p["to"]), s(&p["subject"])) else {
        return Ok(j!({"ok":false,"error":"to, subject y body son obligatorios."}));
    };
    let body = text_field(p, "body");
    if body.is_empty() {
        return Ok(j!({"ok":false,"error":"to, subject y body son obligatorios."}));
    }
    let (cc, bcc) = (s(&p["cc"]), s(&p["bcc"]));
    if let Some(pending) = needs_confirmation(
        p,
        j!({"to":to,"cc":cc,"bcc":bcc,"subject":subject,"body":chars(&body,500),"attachments":attach_names(p)}),
    ) {
        return Ok(pending);
    }
    let raw = build_raw(&Raw {
        to,
        cc,
        bcc,
        subject,
        body,
        attachments: load_attachments(app, user, workspace, p)?,
        ..Default::default()
    })?;
    let sent = send(
        app,
        user,
        "gmail",
        "POST",
        &format!("{GMAIL}/messages/send"),
        vec![],
        j!({"raw":raw}),
    )
    .await?;
    Ok(j!({"ok":true,"id":sent["id"],"thread_id":sent["threadId"]}))
}

async fn gmail_reply(app: &App, user: &str, workspace: Option<&Path>, p: &Value) -> R {
    let Some(id) = s(&p["message_id"]) else {
        return Ok(j!({"ok":false,"error":"message_id y body son obligatorios."}));
    };
    let body = text_field(p, "body");
    if body.is_empty() {
        return Ok(j!({"ok":false,"error":"message_id y body son obligatorios."}));
    }
    let ctx = reply_context(app, user, &id, p["reply_all"] == true).await?;
    let draft = p["save_as_draft"] == true;
    if !draft
        && let Some(pending) = needs_confirmation(
            p,
            j!({"to":ctx.to,"cc":ctx.cc,"subject":ctx.subject,"body":chars(&body,500),"attachments":attach_names(p)}),
        )
    {
        return Ok(pending);
    }
    let raw = build_raw(&Raw {
        to: ctx.to.clone(),
        cc: ctx.cc.clone(),
        subject: ctx.subject.clone(),
        body,
        in_reply_to: ctx.in_reply_to.clone(),
        references: ctx.references.clone(),
        attachments: load_attachments(app, user, workspace, p)?,
        ..Default::default()
    })?;
    if draft {
        let d = send(
            app,
            user,
            "gmail",
            "POST",
            &format!("{GMAIL}/drafts"),
            vec![],
            j!({"message":{"raw":raw,"threadId":ctx.thread_id}}),
        )
        .await?;
        return Ok(
            j!({"ok":true,"draft_id":d["id"],"message_id":d["message"]["id"],"thread_id":ctx.thread_id}),
        );
    }
    let sent = send(
        app,
        user,
        "gmail",
        "POST",
        &format!("{GMAIL}/messages/send"),
        vec![],
        j!({"raw":raw,"threadId":ctx.thread_id}),
    )
    .await?;
    Ok(j!({"ok":true,"id":sent["id"],"thread_id":sent["threadId"],"to":ctx.to,"cc":ctx.cc}))
}

async fn gmail_draft_save(app: &App, user: &str, workspace: Option<&Path>, p: &Value) -> R {
    let (Some(to), Some(subject)) = (s(&p["to"]), s(&p["subject"])) else {
        return Ok(j!({"ok":false,"error":"to, subject y body son obligatorios."}));
    };
    let body = text_field(p, "body");
    if body.is_empty() {
        return Ok(j!({"ok":false,"error":"to, subject y body son obligatorios."}));
    }
    let raw = build_raw(&Raw {
        to,
        cc: s(&p["cc"]),
        bcc: s(&p["bcc"]),
        subject,
        body,
        attachments: load_attachments(app, user, workspace, p)?,
        ..Default::default()
    })?;
    let id = s(&p["draft_id"]);
    let (method, url) = match &id {
        Some(id) => ("PUT", format!("{GMAIL}/drafts/{}", enc(id))),
        None => ("POST", format!("{GMAIL}/drafts")),
    };
    let d = send(
        app,
        user,
        "gmail",
        method,
        &url,
        vec![],
        j!({"message":{"raw":raw}}),
    )
    .await?;
    Ok(j!({"ok":true,"draft_id":d["id"],"message_id":d["message"]["id"],"updated":id.is_some()}))
}

async fn gmail_draft_list(app: &App, user: &str, p: &Value) -> R {
    let found = get(
        app,
        user,
        "gmail",
        &format!("{GMAIL}/drafts"),
        vec![("maxResults", num(&p["max_results"], 10, 1, 20).to_string())],
    )
    .await?;
    let ids: Vec<String> = found["drafts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["id"].as_str().map(str::to_owned))
        .collect();
    let fetched = futures_util::future::join_all(ids.iter().map(|id| async move {
        let full = get(app, user, "gmail", &format!("{GMAIL}/drafts/{}", enc(id)), metadata_query(&["To", "Subject", "Date"])).await.ok()?;
        Some(j!({"draft_id":id,"message_id":full["message"]["id"],"to":header(&full["message"],"To"),"subject":header(&full["message"],"Subject"),"snippet":full["message"]["snippet"]}))
    }))
    .await;
    Ok(j!({"ok":true,"drafts":fetched.into_iter().flatten().collect::<Vec<_>>()}))
}

async fn gmail_draft_send(app: &App, user: &str, p: &Value) -> R {
    let Some(id) = s(&p["draft_id"]) else {
        return Ok(j!({"ok":false,"error":"draft_id es obligatorio."}));
    };
    let d = get(
        app,
        user,
        "gmail",
        &format!("{GMAIL}/drafts/{}", enc(&id)),
        metadata_query(&["To", "Subject"]),
    )
    .await?;
    if let Some(pending) = needs_confirmation(
        p,
        j!({"draft_id":id,"to":header(&d["message"],"To"),"subject":header(&d["message"],"Subject"),"snippet":d["message"]["snippet"]}),
    ) {
        return Ok(pending);
    }
    let sent = send(
        app,
        user,
        "gmail",
        "POST",
        &format!("{GMAIL}/drafts/send"),
        vec![],
        j!({"id":id}),
    )
    .await?;
    Ok(j!({"ok":true,"id":sent["id"],"thread_id":sent["threadId"]}))
}

async fn gmail_draft_delete(app: &App, user: &str, p: &Value) -> R {
    let Some(id) = s(&p["draft_id"]) else {
        return Ok(j!({"ok":false,"error":"draft_id es obligatorio."}));
    };
    if let Some(pending) = needs_confirmation(p, j!({"draft_id":id,"action":"delete_draft"})) {
        return Ok(pending);
    }
    json(
        app,
        user,
        "gmail",
        "DELETE",
        &format!("{GMAIL}/drafts/{}", enc(&id)),
        &[],
        Body::None,
    )
    .await?;
    Ok(j!({"ok":true,"deleted":id}))
}

// ─── Gmail: organize ─────────────────────────────────────────────────────────

fn label_effect(action: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    match action {
        "mark_read" => (vec![], vec!["UNREAD"]),
        "mark_unread" => (vec!["UNREAD"], vec![]),
        "star" => (vec!["STARRED"], vec![]),
        "unstar" => (vec![], vec!["STARRED"]),
        "archive" => (vec![], vec!["INBOX"]),
        "move_to_inbox" => (vec!["INBOX"], vec![]),
        "mark_important" => (vec!["IMPORTANT"], vec![]),
        "mark_not_important" => (vec![], vec!["IMPORTANT"]),
        _ => (vec![], vec![]),
    }
}

async fn resolve_labels(
    app: &App,
    user: &str,
    names: &[String],
) -> Result<Vec<String>, GoogleError> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let all = get(app, user, "gmail", &format!("{GMAIL}/labels"), vec![]).await?;
    let labels = all["labels"].as_array().cloned().unwrap_or_default();
    names
        .iter()
        .map(|name| {
            labels
                .iter()
                .find(|l| l["id"] == name.as_str() || l["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)))
                .and_then(|l| l["id"].as_str().map(str::to_owned))
                .ok_or_else(|| GoogleError::Other(format!("No existe la etiqueta \"{name}\". Usa gmail_labels para listarlas o crearla.")))
        })
        .collect()
}

async fn gmail_modify(app: &App, user: &str, p: &Value) -> R {
    let ids: Vec<String> = list(&p["message_ids"]).into_iter().take(50).collect();
    if ids.is_empty() {
        return Ok(j!({"ok":false,"error":"message_ids es obligatorio."}));
    }
    let action = s(&p["action"]);
    if let Some(a) = &action
        && !MODIFY_ACTIONS.contains(&a.as_str())
    {
        return Ok(j!({"ok":false,"error":format!("action inválida: {a}.")}));
    }
    let (extra_add, extra_remove) = (list(&p["add_labels"]), list(&p["remove_labels"]));
    if action.is_none() && extra_add.is_empty() && extra_remove.is_empty() {
        return Ok(j!({"ok":false,"error":"Indica action, add_labels o remove_labels."}));
    }
    if let Some(a) = action
        .as_deref()
        .filter(|a| matches!(*a, "trash" | "untrash"))
    {
        for id in &ids {
            json(
                app,
                user,
                "gmail",
                "POST",
                &format!("{GMAIL}/messages/{}/{a}", enc(id)),
                &[],
                Body::None,
            )
            .await?;
        }
        if extra_add.is_empty() && extra_remove.is_empty() {
            return Ok(j!({"ok":true,"action":a,"count":ids.len()}));
        }
    }
    let (add, remove) = action.as_deref().map(label_effect).unwrap_or_default();
    let mut add_ids: Vec<String> = add.into_iter().map(str::to_owned).collect();
    let mut remove_ids: Vec<String> = remove.into_iter().map(str::to_owned).collect();
    add_ids.extend(resolve_labels(app, user, &extra_add).await?);
    remove_ids.extend(resolve_labels(app, user, &extra_remove).await?);
    if !add_ids.is_empty() || !remove_ids.is_empty() {
        send(
            app,
            user,
            "gmail",
            "POST",
            &format!("{GMAIL}/messages/batchModify"),
            vec![],
            j!({"ids":ids,"addLabelIds":add_ids,"removeLabelIds":remove_ids}),
        )
        .await?;
    }
    Ok(
        j!({"ok":true,"action":action.unwrap_or_else(|| "labels".into()),"count":ids.len(),"added":add_ids,"removed":remove_ids}),
    )
}

async fn gmail_labels(app: &App, user: &str, p: &Value) -> R {
    let all = || async move { get(app, user, "gmail", &format!("{GMAIL}/labels"), vec![]).await };
    let find = |name: String| async move {
        let labels = all().await?["labels"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let hit = labels
            .iter()
            .find(|l| {
                l["id"] == name.as_str()
                    || l["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&name))
            })
            .cloned()
            .ok_or_else(|| GoogleError::Other(format!("No existe la etiqueta \"{name}\".")))?;
        if hit["type"] == "system" {
            return Err(GoogleError::Other(format!(
                "\"{}\" es una etiqueta del sistema y no se puede modificar.",
                hit["name"].as_str().unwrap_or(&name)
            )));
        }
        Ok::<Value, GoogleError>(hit)
    };
    if let Some(create) = s(&p["create"]) {
        let l = send(
            app,
            user,
            "gmail",
            "POST",
            &format!("{GMAIL}/labels"),
            vec![],
            j!({"name":create,"labelListVisibility":"labelShow","messageListVisibility":"show"}),
        )
        .await?;
        return Ok(j!({"ok":true,"created":{"id":l["id"],"name":l["name"]}}));
    }
    if let Some(label) = s(&p["label"]) {
        let Some(new_name) = s(&p["new_name"]) else {
            return Ok(j!({"ok":false,"error":"new_name es obligatorio para renombrar."}));
        };
        let l = find(label).await?;
        let r = send(
            app,
            user,
            "gmail",
            "PATCH",
            &format!(
                "{GMAIL}/labels/{}",
                enc(l["id"].as_str().unwrap_or_default())
            ),
            vec![],
            j!({"name":new_name}),
        )
        .await?;
        return Ok(j!({"ok":true,"renamed":{"id":r["id"],"from":l["name"],"to":r["name"]}}));
    }
    if let Some(delete) = s(&p["delete"]) {
        let l = find(delete).await?;
        if let Some(pending) =
            needs_confirmation(p, j!({"action":"delete_label","label":l["name"]}))
        {
            return Ok(pending);
        }
        json(
            app,
            user,
            "gmail",
            "DELETE",
            &format!(
                "{GMAIL}/labels/{}",
                enc(l["id"].as_str().unwrap_or_default())
            ),
            &[],
            Body::None,
        )
        .await?;
        return Ok(j!({"ok":true,"deleted":l["name"]}));
    }
    let labels: Vec<Value> = all().await?["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| j!({"id":l["id"],"name":l["name"],"type":l["type"]}))
        .collect();
    Ok(j!({"ok":true,"labels":labels}))
}

// ─── Gmail: forward, attachments ─────────────────────────────────────────────

async fn gmail_forward(app: &App, user: &str, p: &Value) -> R {
    let (Some(id), Some(to)) = (s(&p["message_id"]), s(&p["to"])) else {
        return Ok(j!({"ok":false,"error":"message_id y to son obligatorios."}));
    };
    let m = get(
        app,
        user,
        "gmail",
        &format!("{GMAIL}/messages/{}", enc(&id)),
        vec![("format", "full".into())],
    )
    .await?;
    let files = attachments_of(&m["payload"]);
    let with_files = p["include_attachments"] != false;
    let subject = header(&m, "Subject");
    let forwarded = if subject.to_ascii_lowercase().starts_with("fwd:")
        || subject.to_ascii_lowercase().starts_with("fw:")
    {
        subject.clone()
    } else {
        format!("Fwd: {subject}")
    };
    if let Some(pending) = needs_confirmation(
        p,
        j!({"to":to,"cc":s(&p["cc"]),"subject":forwarded,"note":s(&p["note"]),"original_from":header(&m,"From"),
        "attachments":if with_files { files.iter().map(|f| f["filename"].clone()).collect::<Vec<_>>() } else { vec![] }}),
    ) {
        return Ok(pending);
    }
    let body = [
        s(&p["note"]).unwrap_or_default(),
        String::new(),
        "---------- Mensaje reenviado ----------".into(),
        format!("De: {}", header(&m, "From")),
        format!("Fecha: {}", header(&m, "Date")),
        format!("Asunto: {subject}"),
        format!("Para: {}", header(&m, "To")),
        String::new(),
        extract_body(&m["payload"]),
    ]
    .join("\n");
    let mut loaded = vec![];
    let mut total = 0usize;
    if with_files {
        for f in files.iter().take(10) {
            total += f["size"].as_u64().unwrap_or(0) as usize;
            if total > MAX_ATTACH_TOTAL {
                return Ok(
                    j!({"ok":false,"error":"Los adjuntos del original superan los 18 MB; reenvía con include_attachments=false."}),
                );
            }
            let a = get(
                app,
                user,
                "gmail",
                &format!(
                    "{GMAIL}/messages/{}/attachments/{}",
                    enc(&id),
                    enc(f["attachment_id"].as_str().unwrap_or_default())
                ),
                vec![],
            )
            .await?;
            loaded.push(Attachment {
                filename: f["filename"].as_str().unwrap_or("adjunto").to_owned(),
                mime: f["mime_type"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .unwrap_or("application/octet-stream")
                    .to_owned(),
                bytes: b64url_decode(a["data"].as_str().unwrap_or_default()),
            });
        }
    }
    let count = loaded.len();
    let raw = build_raw(&Raw {
        to,
        cc: s(&p["cc"]),
        subject: forwarded,
        body,
        attachments: loaded,
        ..Default::default()
    })?;
    let sent = send(
        app,
        user,
        "gmail",
        "POST",
        &format!("{GMAIL}/messages/send"),
        vec![],
        j!({"raw":raw}),
    )
    .await?;
    Ok(j!({"ok":true,"id":sent["id"],"thread_id":sent["threadId"],"forwarded_attachments":count}))
}

fn extension_of(name: &str) -> Option<String> {
    let (_, ext) = name.rsplit_once('.')?;
    (!ext.is_empty() && ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

fn file_stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

async fn gmail_attachment(app: &App, user: &str, workspace: Option<&Path>, p: &Value) -> R {
    let (Some(message), Some(attachment)) = (s(&p["message_id"]), s(&p["attachment_id"])) else {
        return Ok(j!({"ok":false,"error":"message_id y attachment_id son obligatorios."}));
    };
    let a = get(
        app,
        user,
        "gmail",
        &format!(
            "{GMAIL}/messages/{}/attachments/{}",
            enc(&message),
            enc(&attachment)
        ),
        vec![],
    )
    .await?;
    let bytes = b64url_decode(a["data"].as_str().unwrap_or_default());
    if bytes.is_empty() {
        return Ok(j!({"ok":false,"error":"El adjunto está vacío."}));
    }
    let filename = s(&p["filename"]);
    let ext = filename.as_deref().and_then(extension_of);
    let mime = if ext.as_deref() == Some("pdf") {
        "application/pdf"
    } else {
        "application/octet-stream"
    };
    let label = filename.as_deref().map_or("adjunto", file_stem).to_owned();
    let artifact = crate::artifacts::create(
        app,
        &bytes,
        mime,
        "gmail_attachment",
        user,
        ext.as_deref(),
        crate::artifacts::Visible {
            workspace,
            folder: "descargas",
            label: &label,
        },
    )
    .map_err(|e| GoogleError::Other(format!("No se pudo guardar el adjunto: {e}")))?;
    Ok(
        j!({"ok":true,"artifact_id":artifact["id"],"path":artifact["path"],"size":bytes.len(),"filename":filename}),
    )
}

// ─── Calendar ────────────────────────────────────────────────────────────────

fn calendar(p: &Value) -> String {
    enc(&s(&p["calendar_id"]).unwrap_or_else(|| "primary".into()))
}

fn slim_event(e: &Value) -> Value {
    j!({"id":e["id"],"summary":e["summary"],"start":if e["start"]["dateTime"].is_null() { e["start"]["date"].clone() } else { e["start"]["dateTime"].clone() },
        "end":if e["end"]["dateTime"].is_null() { e["end"]["date"].clone() } else { e["end"]["dateTime"].clone() },
        "location":e["location"],"description":e["description"].as_str().map(|d| chars(d, 500)),
        "attendees":e["attendees"].as_array().into_iter().flatten().map(|a| j!({"email":a["email"],"status":a["responseStatus"]})).collect::<Vec<_>>(),
        "meet_link":e["hangoutLink"],"link":e["htmlLink"],"status":e["status"]})
}

/// `2026-12-01T10:00:00-05:00` (with zone) or a bare date (an all-day event).
fn when(value: &str, time_zone: Option<&str>) -> Value {
    let bytes = value.as_bytes();
    let bare_date = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if bare_date {
        j!({"date":value})
    } else {
        let mut v = j!({"dateTime":value});
        if let Some(tz) = time_zone {
            v["timeZone"] = j!(tz);
        }
        v
    }
}

fn iso_from_ms(ms: u64) -> String {
    // UTC, second precision: `YYYY-MM-DDTHH:MM:SSZ` (days-from-civil inverse; no calendar dependency).
    let days = (ms / 86_400_000) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let secs = (ms / 1000) % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

async fn gcal_list(app: &App, user: &str, p: &Value) -> R {
    let now = super::now_ms();
    let mut q: Q = vec![
        (
            "timeMin",
            s(&p["time_min"]).unwrap_or_else(|| iso_from_ms(now)),
        ),
        (
            "timeMax",
            s(&p["time_max"]).unwrap_or_else(|| iso_from_ms(now + 7 * 86_400_000)),
        ),
        ("maxResults", num(&p["max_results"], 20, 1, 50).to_string()),
        ("singleEvents", "true".into()),
        ("orderBy", "startTime".into()),
    ];
    if let Some(text) = s(&p["query"]) {
        q.push(("q", text));
    }
    let data = get(
        app,
        user,
        "calendar",
        &format!("{CALENDAR}/calendars/{}/events", calendar(p)),
        q,
    )
    .await?;
    let events: Vec<Value> = data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(slim_event)
        .collect();
    Ok(j!({"ok":true,"count":events.len(),"time_zone":data["timeZone"],"events":events}))
}

async fn gcal_create(app: &App, user: &str, p: &Value) -> R {
    let (Some(summary), Some(start), Some(end)) = (s(&p["summary"]), s(&p["start"]), s(&p["end"]))
    else {
        return Ok(j!({"ok":false,"error":"summary, start y end son obligatorios."}));
    };
    let attendees: Vec<String> = list(&p["attendees"])
        .into_iter()
        .filter(|a| a.contains('@'))
        .collect();
    if !attendees.is_empty()
        && let Some(pending) = needs_confirmation(
            p,
            j!({"summary":summary,"start":start,"end":end,"attendees":attendees,"location":s(&p["location"])}),
        )
    {
        return Ok(pending);
    }
    let tz = s(&p["time_zone"]);
    let mut body = Map::new();
    body.insert("summary".into(), j!(summary));
    body.insert("start".into(), when(&start, tz.as_deref()));
    body.insert("end".into(), when(&end, tz.as_deref()));
    for key in ["description", "location"] {
        if let Some(v) = s(&p[key]) {
            body.insert(key.into(), j!(v));
        }
    }
    body.insert(
        "attendees".into(),
        j!(attendees
            .iter()
            .map(|email| j!({"email":email}))
            .collect::<Vec<_>>()),
    );
    let meet = p["add_meet"] == true;
    if meet {
        body.insert("conferenceData".into(), j!({"createRequest":{"requestId":uuid::Uuid::new_v4().to_string(),"conferenceSolutionKey":{"type":"hangoutsMeet"}}}));
    }
    let mut q: Q = vec![(
        "sendUpdates",
        if attendees.is_empty() { "none" } else { "all" }.into(),
    )];
    if meet {
        q.push(("conferenceDataVersion", "1".into()));
    }
    let ev = send(
        app,
        user,
        "calendar",
        "POST",
        &format!("{CALENDAR}/calendars/{}/events", calendar(p)),
        q,
        Value::Object(body),
    )
    .await?;
    Ok(j!({"ok":true,"event":slim_event(&ev)}))
}

async fn gcal_update(app: &App, user: &str, p: &Value) -> R {
    let Some(id) = s(&p["event_id"]) else {
        return Ok(j!({"ok":false,"error":"event_id es obligatorio."}));
    };
    let tz = s(&p["time_zone"]);
    let mut patch = Map::new();
    for key in ["summary", "description", "location"] {
        if let Some(v) = s(&p[key]) {
            patch.insert(key.into(), j!(v));
        }
    }
    for key in ["start", "end"] {
        if let Some(v) = s(&p[key]) {
            patch.insert(key.into(), when(&v, tz.as_deref()));
        }
    }
    if patch.is_empty() {
        return Ok(j!({"ok":false,"error":"No hay ningún campo para modificar."}));
    }
    if let Some(pending) = needs_confirmation(p, j!({"event_id":id,"changes":patch})) {
        return Ok(pending);
    }
    let ev = send(
        app,
        user,
        "calendar",
        "PATCH",
        &format!("{CALENDAR}/calendars/{}/events/{}", calendar(p), enc(&id)),
        vec![("sendUpdates", "all".into())],
        Value::Object(patch),
    )
    .await?;
    Ok(j!({"ok":true,"event":slim_event(&ev)}))
}

async fn gcal_delete(app: &App, user: &str, p: &Value) -> R {
    let Some(id) = s(&p["event_id"]) else {
        return Ok(j!({"ok":false,"error":"event_id es obligatorio."}));
    };
    if let Some(pending) = needs_confirmation(p, j!({"event_id":id,"action":"delete"})) {
        return Ok(pending);
    }
    json(
        app,
        user,
        "calendar",
        "DELETE",
        &format!("{CALENDAR}/calendars/{}/events/{}", calendar(p), enc(&id)),
        &[("sendUpdates", "all".into())],
        Body::None,
    )
    .await?;
    Ok(j!({"ok":true,"deleted":id}))
}

async fn gcal_freebusy(app: &App, user: &str, p: &Value) -> R {
    let (Some(min), Some(max)) = (s(&p["time_min"]), s(&p["time_max"])) else {
        return Ok(j!({"ok":false,"error":"time_min y time_max son obligatorios."}));
    };
    let mut ids: Vec<String> = list(&p["calendar_ids"]).into_iter().take(10).collect();
    if ids.is_empty() {
        ids.push("primary".into());
    }
    let data = send(app, user, "calendar", "POST", &format!("{CALENDAR}/freeBusy"), vec![], j!({"timeMin":min,"timeMax":max,"items":ids.iter().map(|id| j!({"id":id})).collect::<Vec<_>>()})).await?;
    let calendars: Map<String, Value> = data["calendars"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, c)| (id.clone(), j!({"busy":if c["busy"].is_null() { j!([]) } else { c["busy"].clone() },"errors":c["errors"]})))
        .collect();
    Ok(j!({"ok":true,"calendars":calendars}))
}

// ─── Drive ───────────────────────────────────────────────────────────────────

/// Google Docs/Sheets/Slides are not downloaded: they are exported.
fn export_of(mime: &str) -> Option<(&'static str, &'static str, bool)> {
    Some(match mime {
        "application/vnd.google-apps.document" => ("text/plain", "txt", true),
        "application/vnd.google-apps.spreadsheet" => ("text/csv", "csv", true),
        "application/vnd.google-apps.presentation" | "application/vnd.google-apps.drawing" => {
            ("application/pdf", "pdf", false)
        }
        _ => return None,
    })
}

fn esc(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "\\'")
}

async fn gdrive_search(app: &App, user: &str, p: &Value) -> R {
    let mut clauses = vec!["trashed = false".to_owned()];
    if let Some(raw) = s(&p["raw_query"]) {
        clauses.push(format!("({raw})"));
    } else if let Some(text) = s(&p["query"]) {
        clauses.push(format!(
            "(name contains '{}' or fullText contains '{}')",
            esc(&text),
            esc(&text)
        ));
    }
    if let Some(folder) = s(&p["folder_id"]) {
        clauses.push(format!("'{}' in parents", esc(&folder)));
    }
    let data = get(
        app,
        user,
        "drive",
        &format!("{DRIVE}/files"),
        vec![
            ("q", clauses.join(" and ")),
            ("pageSize", num(&p["max_results"], 15, 1, 50).to_string()),
            ("orderBy", "modifiedTime desc".into()),
            (
                "fields",
                "files(id,name,mimeType,modifiedTime,size,webViewLink,owners(emailAddress))".into(),
            ),
        ],
    )
    .await?;
    let files: Vec<Value> = data["files"].as_array().into_iter().flatten().map(|f| {
        j!({"id":f["id"],"name":f["name"],"type":f["mimeType"],"modified":f["modifiedTime"],
            "size":f["size"].as_str().and_then(|n| n.parse::<u64>().ok()),"link":f["webViewLink"],"owner":f["owners"][0]["emailAddress"]})
    }).collect();
    Ok(j!({"ok":true,"count":files.len(),"files":files}))
}

async fn gdrive_download(app: &App, user: &str, workspace: Option<&Path>, p: &Value) -> R {
    let Some(id) = s(&p["file_id"]) else {
        return Ok(j!({"ok":false,"error":"file_id es obligatorio."}));
    };
    let meta = get(
        app,
        user,
        "drive",
        &format!("{DRIVE}/files/{}", enc(&id)),
        vec![("fields", "id,name,mimeType,size".into())],
    )
    .await?;
    let mime = meta["mimeType"]
        .as_str()
        .unwrap_or("application/octet-stream");
    let export = export_of(mime);
    if export.is_none() && mime.starts_with("application/vnd.google-apps.") {
        return Ok(
            j!({"ok":false,"error":format!("Los archivos de tipo {mime} no se pueden descargar.")}),
        );
    }
    if let Some(size) = meta["size"].as_str().and_then(|n| n.parse::<usize>().ok())
        && size > MAX_DOWNLOAD
    {
        return Ok(
            j!({"ok":false,"error":format!("El archivo pesa {} MB; el límite es {} MB.", size / 1_048_576, MAX_DOWNLOAD / 1_048_576)}),
        );
    }
    let (url, query): (String, Q) = match export {
        Some((export_mime, _, _)) => (
            format!("{DRIVE}/files/{}/export", enc(&id)),
            vec![("mimeType", export_mime.into())],
        ),
        None => (
            format!("{DRIVE}/files/{}", enc(&id)),
            vec![("alt", "media".into())],
        ),
    };
    let response = super::fetch(app, user, "drive", "GET", &url, &query, Body::None).await?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        return Err(GoogleError::Api(
            status,
            chars(&response.text().await.unwrap_or_default(), 300),
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| GoogleError::Other("No se pudo leer el archivo de Drive.".into()))?
        .to_vec();
    if bytes.len() > MAX_DOWNLOAD {
        return Ok(
            j!({"ok":false,"error":format!("El archivo supera el límite de {} MB.", MAX_DOWNLOAD / 1_048_576)}),
        );
    }
    let name = meta["name"].as_str().unwrap_or("archivo");
    let out_mime = export.map_or(mime, |e| e.0);
    let ext = export
        .map(|e| e.1.to_owned())
        .or_else(|| extension_of(name));
    let artifact = crate::artifacts::create(
        app,
        &bytes,
        out_mime,
        "gdrive_download",
        user,
        ext.as_deref(),
        crate::artifacts::Visible {
            workspace,
            folder: "descargas",
            label: file_stem(name),
        },
    )
    .map_err(|e| GoogleError::Other(format!("No se pudo guardar el archivo: {e}")))?;
    let is_text = export.map_or_else(|| out_mime.starts_with("text/"), |e| e.2);
    let mut out = j!({"ok":true,"name":name,"mime_type":out_mime,"size":bytes.len(),"artifact_id":artifact["id"],"path":artifact["path"]});
    if is_text {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        out["text"] = j!(chars(&text, INLINE_TEXT));
        out["truncated"] = j!(text.chars().count() > INLINE_TEXT);
    }
    Ok(out)
}

async fn gdrive_upload(app: &App, user: &str, p: &Value) -> R {
    let Some(name) = s(&p["name"]) else {
        return Ok(j!({"ok":false,"error":"name es obligatorio."}));
    };
    let mut mime = s(&p["mime_type"]);
    let bytes = if let Some(id) = s(&p["artifact_id"]) {
        let Some((bytes, artifact_mime)) = crate::artifacts::read(app, user, &id) else {
            return Ok(
                j!({"ok":false,"error":format!("No existe el artifact {id} o ya no está disponible.")}),
            );
        };
        mime.get_or_insert(artifact_mime);
        bytes
    } else if let Some(content) = p["content"].as_str() {
        mime.get_or_insert_with(|| "text/plain".into());
        content.as_bytes().to_vec()
    } else {
        return Ok(j!({"ok":false,"error":"Indica content o artifact_id."}));
    };
    if bytes.len() > MAX_DOWNLOAD {
        return Ok(j!({"ok":false,"error":"El archivo supera el límite de 50 MB."}));
    }
    let boundary = format!("hive_{}", uuid::Uuid::new_v4());
    let mut metadata = j!({"name":name});
    if let Some(folder) = s(&p["folder_id"]) {
        metadata["parents"] = j!([folder]);
    }
    let mut body = format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{boundary}\r\nContent-Type: {}\r\n\r\n", mime.unwrap_or_default()).into_bytes();
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());
    let file = json(
        app,
        user,
        "drive",
        "POST",
        DRIVE_UPLOAD,
        &[
            ("uploadType", "multipart".into()),
            ("fields", "id,name,webViewLink".into()),
        ],
        Body::Raw {
            content_type: format!("multipart/related; boundary={boundary}"),
            bytes: body,
        },
    )
    .await?;
    Ok(j!({"ok":true,"id":file["id"],"name":file["name"],"link":file["webViewLink"]}))
}

#[cfg(test)]
pub(super) fn to_html_body_for_test(text: &str) -> bool {
    let html = to_html_body(text);
    html.contains("<p>Uno</p>")
        && html.contains("<p>Dos &amp; tres</p>")
        && html.starts_with("<!doctype html>")
}
#[cfg(test)]
pub(super) fn html_to_text_for_test(html: &str) -> String {
    html_to_text(html)
}
