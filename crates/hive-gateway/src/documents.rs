//! Documents a person sends through a channel, which the agent reads, edits and sends back.
//!
//! Everything happens inside **the agent's own folder** (the `workspace` the user set for it), and only if
//! that folder is set and exists: without it the coordinator gets none of these tools, like `ocr_read` without
//! its folder. What it does:
//!
//! * A document that arrives is saved in `adjuntos/<date>/` inside that folder, and the message the agent
//!   reads says where it is and which tool opens it. The file is never put into the conversation.
//! * The agent gets the Word, Excel, PowerPoint and PDF readers and writers, the three in-place editors (they
//!   save a copy and never touch the original) and `send_file`, all rooted at that folder.
//! * `send_file` sends a file of that folder back to the chat the turn belongs to.
//!
//! Each call goes through the same tool policy and audit as any other tool.
use hive_agent_core::{provider::CancellationToken, tools::NativeTools};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) const SEND: &str = "send_file";
/// Folder, inside the agent's, where incoming documents are saved.
pub(crate) const INBOX: &str = "adjuntos";
/// Largest document taken from a channel.
pub(crate) const MAX_DOCUMENT_BYTES: usize = 50 * 1024 * 1024;
const OFFICE: [&str; 11] = [
    "office_read_pdf",
    "office_read_docx",
    "office_read_xlsx",
    "office_read_pptx",
    "office_edit_docx",
    "office_edit_xlsx",
    "office_edit_pptx",
    "office_write_docx",
    "office_write_xlsx",
    "office_write_pptx",
    "office_write_pdf",
];

pub(crate) fn is_tool(name: &str) -> bool {
    name == SEND || OFFICE.contains(&name)
}

/// The agent's own folder: the `workspace` the user chose, if it is set and exists.
pub(crate) fn folder_of(agent: &Value) -> Option<PathBuf> {
    let raw = agent["workspace"].as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let expanded = match raw.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(raw),
    };
    expanded.canonicalize().ok().filter(|path| path.is_dir())
}

pub(crate) struct Offer {
    pub tools: Vec<Value>,
    pub guidance: String,
}

fn office_tools(folder: &Path) -> Option<NativeTools> {
    NativeTools::from_json(json!({"root":folder,"office":{}})).ok()
}

/// The tools the coordinator is offered, or `None` when the agent has no folder.
pub(crate) fn offer(folder: &Path) -> Option<Offer> {
    let mut tools: Vec<Value> = office_tools(folder)?
        .tool_definitions()
        .into_iter()
        .filter(|tool| OFFICE.contains(&tool.name.as_str()))
        .map(|tool| json!({"name":tool.name,"description":tool.description,"parameters":tool.parameters,"allow_repeated_results":false}))
        .collect();
    tools.push(json!({"name":SEND,"description":
        "Envía un archivo de tu carpeta (por ejemplo la copia corregida de un documento) al chat desde el que te escribe la persona. `path` es relativo a la carpeta; `caption` es un texto breve opcional.",
        "parameters":{"type":"object","additionalProperties":false,"required":["path"],"properties":{
            "path":{"type":"string","minLength":1,"maxLength":1024},"caption":{"type":"string","maxLength":1000}}},
        "allow_repeated_results":false}));
    Some(Offer {
        tools,
        guidance: format!(
            "\nTienes una carpeta de trabajo. Los documentos que la persona te envía por un canal (Word, Excel, PowerPoint, PDF, texto) quedan guardados en «{INBOX}/» y el mensaje te dice la ruta: ábrelos con las herramientas office_read_* y nunca supongas su contenido. Para corregir o mejorar un documento usa office_edit_* (guarda una copia «_corregido» y no toca el original) y devuélvesela con send_file. Para crear uno nuevo usa office_write_*. Un PDF escaneado no tiene texto que leer: dilo."
        ),
    })
}

/// A file saved from a channel.
#[derive(Debug, PartialEq)]
pub(crate) struct Saved {
    /// Path relative to the agent's folder, with `/` separators.
    pub relative: String,
    pub size: usize,
}

/// Keep letters, digits and `-_.` (spaces become `_`); the extension is lower-cased and at most 100 characters
/// are kept. An empty result becomes `adjunto`.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (stem, extension) = match base.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && extension.len() <= 8 => {
            (stem, Some(extension))
        }
        _ => (base, None),
    };
    let clean = |text: &str| -> String {
        text.chars()
            .map(|c| if c == ' ' { '_' } else { c })
            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(100)
            .collect::<String>()
            .trim_matches('.')
            .to_owned()
    };
    let stem = clean(stem);
    let stem = if stem.is_empty() {
        "adjunto".to_owned()
    } else {
        stem
    };
    match extension
        .map(|e| clean(&e.to_lowercase()))
        .filter(|e| !e.is_empty())
    {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem,
    }
}

/// Save an incoming document under `adjuntos/<date>/` in the agent's folder, never overwriting another file.
pub(crate) fn save_incoming(folder: &Path, name: &str, bytes: &[u8]) -> Result<Saved, String> {
    if bytes.is_empty() {
        return Err("el archivo está vacío".into());
    }
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "el archivo pesa {:.1} MB y el máximo es {} MB",
            bytes.len() as f64 / 1_048_576.0,
            MAX_DOCUMENT_BYTES / 1_048_576
        ));
    }
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    let directory = folder.join(INBOX).join(&day);
    std::fs::create_dir_all(&directory).map_err(|_| "no se pudo crear la carpeta de adjuntos")?;
    let name = safe_name(name);
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem.to_owned(), format!(".{extension}")),
        None => (name.clone(), String::new()),
    };
    for attempt in 1..=1000 {
        let candidate = if attempt == 1 {
            name.clone()
        } else {
            format!("{stem}-{attempt}{extension}")
        };
        let path = directory.join(&candidate);
        // `create_new`: two documents with the same name never overwrite each other, even at the same time.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(bytes)
                    .map_err(|_| "no se pudo guardar el archivo")?;
                return Ok(Saved {
                    relative: format!("{INBOX}/{day}/{candidate}"),
                    size: bytes.len(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("no se pudo guardar el archivo".into()),
        }
    }
    Err("hay demasiados archivos con ese nombre".into())
}

/// The reader tool for a file, by extension.
fn reader_for(name: &str) -> Option<&'static str> {
    match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "pdf" => Some("office_read_pdf"),
        "docx" => Some("office_read_docx"),
        "xlsx" | "xlsm" => Some("office_read_xlsx"),
        "pptx" => Some("office_read_pptx"),
        _ => None,
    }
}

/// What the agent reads in place of the file: where it is and how to open it.
pub(crate) fn manifest(name: &str, mime: &str, saved: &Saved) -> String {
    let how = match reader_for(&saved.relative) {
        Some(tool) => format!("Para leerlo usa {tool} con esa ruta."),
        None if mime.starts_with("text/") => {
            "Es texto: puedes leerlo con la herramienta de archivos si la tienes.".to_owned()
        }
        None => "Formato sin lector nativo.".to_owned(),
    };
    manifest_with(name, mime, saved, &how)
}

fn manifest_with(name: &str, mime: &str, saved: &Saved, how: &str) -> String {
    let size = if saved.size < 1_048_576 {
        format!("{} KB", saved.size.div_ceil(1024).max(1))
    } else {
        format!("{:.1} MB", saved.size as f64 / 1_048_576.0)
    };
    format!(
        "[Archivo adjunto: {name} · {mime} · {size}]\nRuta: {}\n{how}",
        saved.relative
    )
}

/// A file of the agent's folder, ready to be sent: its bytes, name and the caption.
pub(crate) struct Outgoing {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub caption: Option<String>,
    /// Path relative to the agent's folder, with `/` separators (what the download route takes).
    pub relative: String,
    pub mime: &'static str,
}

/// The type a file is sent with, from its extension.
pub(crate) fn mime_of(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "csv" => "text/csv",
        "txt" | "md" => "text/plain",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Resolve the `path` of a `send_file` call inside the agent's folder (never outside it).
pub(crate) fn outgoing(folder: &Path, arguments: &Value) -> Result<Outgoing, String> {
    let relative = arguments["path"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or("indica `path`")?;
    let path = folder
        .join(relative)
        .canonicalize()
        .map_err(|_| "ese archivo no existe en tu carpeta".to_owned())?;
    if !path.starts_with(folder) {
        return Err("el archivo debe estar dentro de tu carpeta".into());
    }
    let metadata = std::fs::metadata(&path).map_err(|_| "no se pudo leer el archivo")?;
    if !metadata.is_file() {
        return Err("`path` debe ser un archivo".into());
    }
    if metadata.len() == 0 {
        return Err("el archivo está vacío".into());
    }
    if metadata.len() > MAX_DOCUMENT_BYTES as u64 {
        return Err(format!(
            "el archivo pesa más de {} MB",
            MAX_DOCUMENT_BYTES / 1_048_576
        ));
    }
    let bytes = std::fs::read(&path).map_err(|_| "no se pudo leer el archivo")?;
    let filename = path.file_name().map_or_else(
        || "archivo".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let caption = arguments["caption"]
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    let relative = path
        .strip_prefix(folder)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .map_err(|_| "el archivo debe estar dentro de tu carpeta".to_owned())?;
    let mime = mime_of(&filename);
    Ok(Outgoing {
        bytes,
        filename,
        caption,
        relative,
        mime,
    })
}

/// Largest document the app's own chat takes inline (base64 in the message frame, which must fit one websocket
/// frame).
pub(crate) const MAX_INLINE_BYTES: usize = 10 * 1024 * 1024;

/// The signed-in user's agent folder, if it has one.
pub(crate) async fn folder_for_user(
    app: &std::sync::Arc<crate::config::App>,
    user: &str,
) -> Option<PathBuf> {
    let host = app.clone();
    let owner = user.to_owned();
    tokio::task::spawn_blocking(move || {
        host.selection_for_user(&owner)
            .ok()
            .and_then(|selection| folder_of(&selection.agent))
    })
    .await
    .ok()
    .flatten()
}

/// The picture attached to a message of the app's own chat, as an attachment object for the turn: the model sees it,
/// or the channel's analyzer describes it, as with the pictures of any other channel. The bytes decide, not the name
/// or the declared type. `None` when it is not a picture or it is too big for a model.
pub(crate) fn inline_picture(document: &Value) -> Option<Value> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let data = document["base64"].as_str()?;
    if data.len() / 4 * 3 > crate::channels::MAX_IMAGE_BYTES + 3 {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    if bytes.len() > crate::channels::MAX_IMAGE_BYTES {
        return None;
    }
    let mut picture =
        json!({"kind":"image","media_type":picture_type(&bytes)?,"data":STANDARD.encode(&bytes)});
    if let Some(name) = document["fileName"]
        .as_str()
        .filter(|n| !n.is_empty() && n.len() <= 128 && !n.chars().any(char::is_control))
    {
        picture["name"] = json!(name);
    }
    Some(picture)
}

fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    hive_agent_core::image::detect_mime(bytes)
        .filter(|mime| crate::channels::IMAGE_TYPES.contains(mime))
}

/// A document attached to a message of the app's own chat (`{base64, fileName, mimeType}`): saved in the agent's
/// folder, and what the agent reads in its place is returned. Or the reason, in words for the person.
pub(crate) async fn receive_inline(
    app: &std::sync::Arc<crate::config::App>,
    user: &str,
    document: &Value,
) -> Result<String, String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let name = document["fileName"]
        .as_str()
        .filter(|n| !n.is_empty())
        .unwrap_or("documento");
    let mime = document["mimeType"]
        .as_str()
        .filter(|m| !m.is_empty())
        .unwrap_or("application/octet-stream");
    let folder = folder_for_user(app, user).await.ok_or(
        "Para adjuntar documentos, el agente necesita una carpeta de trabajo configurada.",
    )?;
    let data = document["base64"]
        .as_str()
        .ok_or("el adjunto no trae contenido")?;
    // 4 base64 characters carry 3 bytes: refuse before decoding something that cannot fit.
    if data.len() / 4 * 3 > MAX_INLINE_BYTES + 3 {
        return Err(format!(
            "«{name}» pesa más de {} MB.",
            MAX_INLINE_BYTES / 1_048_576
        ));
    }
    let bytes = STANDARD
        .decode(data)
        .map_err(|_| format!("«{name}» llegó dañado."))?;
    let saved = save_incoming(&folder, name, &bytes)
        .map_err(|reason| format!("No pude guardar «{name}»: {reason}."))?;
    Ok(match picture_type(&bytes) {
        None => manifest(name, mime, &saved),
        Some(mime) if bytes.len() > crate::channels::MAX_IMAGE_BYTES => manifest_with(
            name,
            mime,
            &saved,
            &format!(
                "Es una imagen de más de {} MB: no se puede mirar. Pide una más pequeña si hace falta verla.",
                crate::channels::MAX_IMAGE_BYTES / 1_048_576
            ),
        ),
        Some(mime) => manifest_with(
            name,
            mime,
            &saved,
            "Es una imagen y acompaña a este mensaje: no hay que abrirla con herramientas.",
        ),
    })
}

/// Largest file the download route serves: the answer is JSON with the bytes in base64.
const MAX_DOWNLOAD_BYTES: u64 = 25 * 1024 * 1024;

/// `GET /api/documents/download?path=<relative path>`: a file of the signed-in user's agent folder, never outside
/// it, as `{filename, mimeType, size, data}` (base64). The desktop app saves it where the person asks.
pub(crate) fn route(
    app: &crate::config::App,
    user: &str,
    method: &str,
    path: &str,
    query: &str,
) -> crate::Result<Option<(u16, Value)>> {
    if path != "/api/documents/download" {
        return Ok(None);
    }
    if method != "GET" {
        return Ok(Some((405, json!({"error":"método no permitido"}))));
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let relative = crate::server::query(query)?
        .get("path")
        .cloned()
        .unwrap_or_default();
    let Some(folder) = app
        .selection_for_user(user)
        .ok()
        .and_then(|selection| folder_of(&selection.agent))
    else {
        return Ok(Some((
            404,
            json!({"error":"el agente no tiene una carpeta de trabajo"}),
        )));
    };
    let outgoing = match outgoing(&folder, &json!({"path":relative})) {
        Ok(outgoing) => outgoing,
        Err(error) => return Ok(Some((404, json!({"error":error})))),
    };
    if outgoing.bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
        return Ok(Some((
            413,
            json!({"error":"el archivo es demasiado grande para descargarlo así (máximo 25 MB)"}),
        )));
    }
    Ok(Some((
        200,
        json!({"filename":outgoing.filename,"mimeType":outgoing.mime,"size":outgoing.bytes.len(),
            "data":STANDARD.encode(&outgoing.bytes)}),
    )))
}

/// The frame that shows a file in the app's own chat: the person gets a card they can save.
pub(crate) fn frame(thread: &str, message: &str, outgoing: &Outgoing) -> Value {
    json!({"type":"message","threadId":thread,"id":message,"content":"","document":{
        "path":outgoing.relative,"filename":outgoing.filename,"mimeType":outgoing.mime,
        "size":outgoing.bytes.len(),"caption":outgoing.caption}})
}

/// Run one of the office tools inside the agent's folder. Never fails the turn: a problem is a result the model
/// can read.
pub(crate) async fn execute_office(
    folder: &Path,
    name: &str,
    arguments: Value,
    cancel: &CancellationToken,
) -> Value {
    let Some(tools) = office_tools(folder) else {
        return json!({"ok":false,"error":"no se pudo abrir tu carpeta de trabajo"});
    };
    match tools.execute_tool(name, arguments, cancel).await {
        Ok(mut result) => {
            if let Some(object) = result.as_object_mut() {
                object.entry("ok").or_insert(json!(true));
            }
            result
        }
        Err(error) => json!({"ok":false,"error":match error {
            hive_agent_core::Error::Input(message) | hive_agent_core::Error::State(message) => message,
            other => other.to_string(),
        }}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe_and_keep_a_lowercase_extension() {
        assert_eq!(
            safe_name("Informe Q3 (final).XLSX"),
            "Informe_Q3_final.xlsx"
        );
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\Users\\a\\carta.docx"), "carta.docx");
        assert_eq!(safe_name("..."), "adjunto");
        assert_eq!(safe_name(""), "adjunto");
        assert_eq!(safe_name("sin_extension"), "sin_extension");
        assert_eq!(safe_name(&"a".repeat(300)).len(), 100);
    }

    #[test]
    fn an_incoming_file_lands_in_the_dated_inbox_and_never_overwrites_another() {
        let dir = tempfile::tempdir().unwrap();
        let first = save_incoming(dir.path(), "ventas.xlsx", b"uno").unwrap();
        let second = save_incoming(dir.path(), "ventas.xlsx", b"dos").unwrap();
        assert!(
            first.relative.starts_with("adjuntos/") && first.relative.ends_with("/ventas.xlsx"),
            "{first:?}"
        );
        assert!(second.relative.ends_with("/ventas-2.xlsx"), "{second:?}");
        assert_eq!(
            std::fs::read(dir.path().join(&first.relative)).unwrap(),
            b"uno"
        );
        assert_eq!(
            std::fs::read(dir.path().join(&second.relative)).unwrap(),
            b"dos"
        );
        assert!(
            save_incoming(dir.path(), "a.pdf", b"")
                .unwrap_err()
                .contains("vacío")
        );
    }

    #[test]
    fn the_manifest_says_where_the_file_is_and_which_tool_opens_it() {
        let saved = Saved {
            relative: "adjuntos/2026-11-20/ventas.xlsx".into(),
            size: 2048,
        };
        let text = manifest("Ventas.xlsx", "application/vnd.ms-excel", &saved);
        assert!(text.contains("Ruta: adjuntos/2026-11-20/ventas.xlsx"));
        assert!(text.contains("office_read_xlsx"));
        assert!(text.contains("2 KB"));
        let other = manifest(
            "x.bin",
            "application/octet-stream",
            &Saved {
                relative: "adjuntos/d/x.bin".into(),
                size: 5,
            },
        );
        assert!(other.contains("sin lector nativo"));
    }

    #[test]
    fn the_tools_exist_only_when_the_agent_has_an_existing_folder() {
        assert!(folder_of(&json!({})).is_none());
        assert!(folder_of(&json!({"workspace":""})).is_none());
        assert!(folder_of(&json!({"workspace":"/no/existe/de/verdad"})).is_none());
        let dir = tempfile::tempdir().unwrap();
        let offer = offer(&folder_of(&json!({"workspace":dir.path()})).unwrap()).unwrap();
        let names: Vec<&str> = offer
            .tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 12);
        for expected in OFFICE.iter().chain([&SEND]) {
            assert!(names.contains(expected), "falta {expected}");
        }
        assert!(offer.guidance.contains(INBOX));
    }

    #[test]
    fn send_file_stays_inside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        std::fs::write(folder.join("a.txt"), "hola").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secreto.txt"), "x").unwrap();
        let ok = outgoing(&folder, &json!({"path":"a.txt","caption":" listo "})).unwrap();
        assert_eq!(
            (
                ok.filename.as_str(),
                ok.caption.as_deref(),
                ok.bytes.as_slice()
            ),
            ("a.txt", Some("listo"), &b"hola"[..])
        );
        let escape = format!(
            "../{}/secreto.txt",
            outside.path().file_name().unwrap().to_string_lossy()
        );
        assert!(outgoing(&folder, &json!({"path":escape})).is_err());
        assert!(outgoing(&folder, &json!({"path":"/etc/hostname"})).is_err());
        assert!(outgoing(&folder, &json!({"path":"no.txt"})).is_err());
        assert!(outgoing(&folder, &json!({"path":"."})).is_err());
        assert!(outgoing(&folder, &json!({})).is_err());
    }

    #[tokio::test]
    async fn the_office_tools_run_rooted_at_the_agents_folder_and_edit_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let cancel = CancellationToken::new();
        let written = execute_office(
            &folder,
            "office_read_docx",
            json!({"path":"x.docx"}),
            &cancel,
        )
        .await;
        assert_eq!(written["ok"], false, "el archivo todavía no existe");
        // Write one with the core tool, then edit and read it back through the gateway path.
        let tools = office_tools(&folder).unwrap();
        tools
            .execute_tool(
                "office_write_docx",
                json!({"path":"carta.docx","paragraphs":[{"text":"Estimado cliente"}]}),
                &cancel,
            )
            .await
            .unwrap();
        let edited = execute_office(
            &folder,
            "office_edit_docx",
            json!({"path":"carta.docx","replacements":[{"find":"cliente","replace":"señor"}]}),
            &cancel,
        )
        .await;
        assert_eq!(edited["ok"], true, "{edited}");
        assert_eq!(edited["path"], "carta_corregido.docx");
        let read = execute_office(
            &folder,
            "office_read_docx",
            json!({"path":"carta_corregido.docx"}),
            &cancel,
        )
        .await;
        assert!(read.to_string().contains("Estimado señor"), "{read}");
        let outside = execute_office(
            &folder,
            "office_read_docx",
            json!({"path":"../fuera.docx"}),
            &cancel,
        )
        .await;
        assert_eq!(outside["ok"], false);
    }
}
