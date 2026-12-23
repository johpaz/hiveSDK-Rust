//! What the coordinator can do, grouped, and `search_knowledge`: each turn starts with a few basic tools and the
//! rest are found by searching HiveDB, like in Hive. What is found is offered for the rest of that turn only.
//! The engine always knows every tool (it checks and runs the calls); only what the model is shown changes.
//! Specialists do not search: theirs is a fixed list (see `App::select`).

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
};

use crate::{Result, config::App};
use hive_agent_core::ModelRequest;
use hivedb_core::{HybridQuery, IndexDoc, ScalarFilter};
use serde_json::{Value, json};

pub(crate) const SEARCH: &str = "search_knowledge";
/// Always shown to the coordinator, when it has them.
const BASIC: [&str; 4] = [
    SEARCH,
    crate::notes::TOOL,
    crate::exact::CALCULATE,
    "send_file",
];
pub(crate) const DELEGATE: [&str; 2] = ["task_delegate", "task_delegate_group"];
/// The group of the specialists, when they are a help to look for and not the first choice.
const SPECIALISTS: &str = "specialists";
/// With this many tools or fewer beyond the basic ones, searching costs more than showing them.
const SHOW_ALL: usize = 8;
const TYPE: &str = "gateway_capability";
const MAX_GROUPS: usize = 3;
const MAX_SINGLE: usize = 8;

/// Tools that go together: finding one brings them all, with how to use them.
#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub id: &'static str,
    pub title: &'static str,
    /// Words a person would use, for the search.
    pub keywords: &'static str,
    pub guide: String,
    /// `(name, description)`.
    pub tools: Vec<(String, String)>,
    /// Unrelated tools (those of MCP servers): each one is found on its own.
    pub single: bool,
}

const ABOUT: [(&str, &str, &str); 15] = [
    (
        SPECIALISTS,
        "Especialistas: relevo si te atascas, o partes grandes e independientes en paralelo",
        "especialista especialistas delegar delegación encargar relevo refuerzo paralelo equipo worker agente specialist delegate",
    ),
    (
        "panel",
        "Panel interactivo (formularios y tarjetas)",
        "panel formulario tarjeta interfaz botones tablero visual a2ui form card dashboard",
    ),
    (
        "mcp",
        "Herramientas de servidores MCP",
        "mcp servidor externo integración",
    ),
    (
        "connectors",
        "Conectores (servicios externos conectados)",
        "conector notion linear github servicio externo integración connector",
    ),
    (
        "ocr",
        "Leer documentos escaneados e imágenes (OCR)",
        "ocr escaneado imagen texto factura foto leer reconocer scan",
    ),
    (
        "images",
        "Crear imágenes",
        "imagen generar crear dibujar ilustración logo póster arte image picture",
    ),
    (
        "video",
        "Estudio de video",
        "video reel clip escena guion producir",
    ),
    (
        "gmail",
        "Gmail",
        "correo email mail gmail bandeja enviar responder mensaje inbox",
    ),
    (
        "calendar",
        "Google Calendar",
        "calendario agenda evento cita reunión disponibilidad calendar meeting",
    ),
    (
        "drive",
        "Google Drive",
        "drive nube archivo documento carpeta compartir",
    ),
    (
        "documents",
        "Documentos Word, Excel, PowerPoint y PDF",
        "documento word excel hoja de cálculo tabla powerpoint presentación pdf docx xlsx pptx leer crear editar corregir informe spreadsheet",
    ),
    (
        "files",
        "Archivos y carpetas de trabajo",
        "archivo fichero carpeta directorio leer escribir guardar editar crear buscar listar texto csv txt md json file folder read write sumar total contar media filtrar duplicados agrupar tabla datos calcular unir extraer",
    ),
    (
        "web",
        "Buscar en internet y leer páginas",
        "web internet buscar búsqueda noticias información página sitio url leer descargar search fetch google investigar actual",
    ),
    (
        "computer",
        "Ver y manejar el escritorio",
        "escritorio pantalla ratón teclado captura ventana aplicación programa computer desktop screen mouse",
    ),
    (
        "browser",
        "Navegador de la persona",
        "navegador navegar abrir página web sitio url clic enlace botón formulario rellenar escribir iniciar sesión brave chrome browser click",
    ),
];

impl Group {
    /// `None` without tools. `tools` are the definitions sent to the engine.
    pub fn new(id: &'static str, guide: String, tools: &[Value]) -> Option<Self> {
        let (id, title, keywords) = *ABOUT.iter().find(|about| about.0 == id)?;
        let tools: Vec<_> = tools
            .iter()
            .filter_map(|tool| {
                Some((
                    tool["name"].as_str()?.to_owned(),
                    tool["description"].as_str().unwrap_or_default().to_owned(),
                ))
            })
            .collect();
        (!tools.is_empty()).then_some(Self {
            id,
            title,
            keywords,
            guide,
            tools,
            single: id == "mcp",
        })
    }
}

/// Mark of the specialists that the person made.
const OWN: &str = "(creado por la persona)";

/// The specialists there are, for the model.
pub(crate) fn specialists_guide(workers: &[Value]) -> String {
    let list: Vec<String> = workers
        .iter()
        .map(|worker| {
            let text = |field: &str| {
                worker[field]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .replace('\n', " ")
            };
            let can = match worker["can"].as_array() {
                Some(can) => format!(
                    "Puede: {}.",
                    can.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                None => "Solo responde texto.".to_owned(),
            };
            let own = if worker["own"] == true {
                format!(" {OWN}")
            } else {
                String::new()
            };
            format!(
                "- {}: {}{own}. {} {can}",
                text("id"),
                text("name"),
                text("description")
            )
        })
        .collect();
    format!(
        "Especialistas disponibles (worker_id: quién es). Solo pueden lo que aquí se dice, aunque su descripción prometa más. No ven esta conversación: en task_description da el objetivo, los datos exactos y qué debe entregar. Elige uno que pueda hacerlo entero. task_delegate_group es para partes que no dependen entre sí.\n{}",
        list.join("\n")
    )
}

/// Whether this many tools are worth searching instead of showing.
pub(crate) fn worth_searching(groups: &[Group]) -> bool {
    groups
        .iter()
        .flat_map(|group| &group.tools)
        .filter(|(name, _)| !BASIC.contains(&name.as_str()) && !DELEGATE.contains(&name.as_str()))
        .count()
        > SHOW_ALL
}

pub(crate) fn search_tool() -> Value {
    json!({"name":SEARCH,"description":"Busca las herramientas que necesitas para una tarea. Lo que encuentra queda disponible enseguida, en este mismo turno, con sus instrucciones.",
        "parameters":{"type":"object","additionalProperties":false,"required":["query"],"properties":{
            "query":{"type":"string","minLength":1,"maxLength":200,"description":"Una o varias palabras clave: «navegador», «excel», «buscar en internet», «archivo»."}}},
        "allow_repeated_results":true})
}

/// What the system prompt says about the tools that are not shown.
pub(crate) fn prompt_section(groups: &[Group]) -> String {
    let list: Vec<String> = groups
        .iter()
        .map(|group| format!("- {}", group.title))
        .collect();
    format!(
        "\n\n# CAPACIDADES QUE PUEDES DESCUBRIR\nTambién sabes hacer esto, aunque sus herramientas no estén en tu lista inicial:\n{}\nCuando lo necesites llama a {SEARCH} con una palabra clave y usa enseguida lo que encuentre. Si la tarea necesita varias, búscalas al principio en una sola consulta. Nunca digas que no puedes hacer algo de esta lista sin haberlo buscado. Si puedes responder sin herramientas, responde directamente.",
        list.join("\n")
    )
}

/// Every tool that comes with `name`.
fn together<'a>(groups: &'a [Group], name: &str) -> Vec<&'a str> {
    groups
        .iter()
        .filter(|group| !group.single)
        .find(|group| group.tools.iter().any(|tool| tool.0 == name))
        .map(|group| group.tools.iter().map(|tool| tool.0.as_str()).collect())
        .unwrap_or_default()
}

/// Where the specialists stand in a turn, when they are a help and not the first choice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Help {
    /// To be found by searching, like the rest.
    Search,
    /// The person asked for them.
    Asked,
    /// The coordinator is stuck, and why.
    Stuck(&'static str),
    /// They already took over once.
    Used,
}

/// Whether specialists are a help to look for in this turn (and not always at hand, or absent).
pub(crate) fn helpers(groups: &[Group]) -> Option<&Group> {
    groups.iter().find(|group| group.id == SPECIALISTS)
}

/// Whether the person asks for a specialist, by that word or by the name of one.
pub(crate) fn asks_for_help(groups: &[Group], names: &[String], text: &str) -> bool {
    let text = text.to_lowercase();
    helpers(groups).is_some()
        && (["especialista", "specialist", "deleg"]
            .iter()
            .any(|word| text.contains(word))
            || names
                .iter()
                .any(|name| name.chars().count() > 4 && text.contains(&name.to_lowercase())))
}

fn say(request: &mut ModelRequest, text: &str) {
    if let Some(system) = request.messages.iter_mut().rfind(|m| m.role == "system") {
        let prompt = system.content.get_or_insert_default();
        prompt.push_str("\n\n");
        prompt.push_str(text);
    }
}

/// Leaves in the request the basic tools, those found this turn and those of the calls it carries.
pub(crate) fn show(
    request: &mut ModelRequest,
    groups: &[Group],
    found: &HashSet<String>,
    help: Help,
) {
    if !request.tools.iter().any(|tool| tool.name == SEARCH) {
        return;
    }
    let mut shown: HashSet<String> = found.clone();
    for call in request.messages.iter().flat_map(|m| &m.tool_calls) {
        shown.insert(call.name.clone());
        shown.extend(together(groups, &call.name).into_iter().map(str::to_owned));
    }
    // A message may say which tool to use (that of an attached document does).
    if let Some(asked) = request
        .messages
        .iter()
        .rfind(|m| crate::context_fit::asked(m))
        && let Some(text) = &asked.content
    {
        for group in groups.iter().filter(|group| !group.single) {
            if group.tools.iter().any(|tool| text.contains(&tool.0)) {
                shown.extend(group.tools.iter().map(|tool| tool.0.clone()));
            }
        }
    }
    let helpers = helpers(groups);
    if let Some(group) = helpers {
        match help {
            Help::Search => {}
            Help::Asked => {
                shown.extend(DELEGATE.map(str::to_owned));
                say(
                    request,
                    &format!(
                        "# ESPECIALISTAS\nLa persona los menciona: úsalos si es lo que pide.\n{}",
                        group.guide
                    ),
                );
            }
            Help::Stuck(why) => {
                shown.extend(DELEGATE.map(str::to_owned));
                say(
                    request,
                    &format!(
                        "# TE HAS ATASCADO\nHive ha visto que {why}. No insistas igual. Si con lo que ya tienes puedes acabar bien, acaba. Si no, encarga lo que falta con task_delegate al especialista adecuado: recibe también lo que ya hiciste. Si nadie de la lista puede, explica a la persona qué falta.\n{}",
                        group.guide
                    ),
                );
            }
            Help::Used => {
                shown.retain(|name| !DELEGATE.contains(&name.as_str()));
                say(
                    request,
                    "# RELEVO HECHO\nUn especialista ya trabajó en este encargo y no habrá otro relevo. Si dice que algo ya se envió, reservó, pagó o confirmó, está hecho: no lo hagas otra vez, tampoco para comprobarlo, y usa los datos que entregó. Termina tú solo lo que él diga que falta y, si algo no se pudo, dilo con su motivo. No des por hecho lo que no conste.",
                );
            }
        }
    }
    request.tools.retain(|tool| {
        let name = tool.name.as_str();
        BASIC.contains(&name)
            || shown.contains(name)
            || (helpers.is_none() && DELEGATE.contains(&name))
    });
}

fn index(app: &App, groups: &[Group]) -> Result<()> {
    let filters = vec![ScalarFilter::eq("type", TYPE)];
    let mut docs = vec![];
    for group in groups {
        let names: Vec<String> = group
            .tools
            .iter()
            .map(|tool| tool.0.replace('_', " "))
            .collect();
        if group.single {
            for (tool, words) in group.tools.iter().zip(names) {
                docs.push(
                    IndexDoc::new(format!("capability:tool:{}", tool.0))
                        .with_name(words)
                        .with_body(tool.1.clone())
                        .with_filters(filters.clone()),
                );
            }
        } else {
            docs.push(
                IndexDoc::new(format!("capability:group:{}", group.id))
                    .with_name(group.title)
                    .with_tags(group.keywords)
                    .with_body(if group.id == SPECIALISTS {
                        // Those the person made, by what they are for. The catalogue's do the same as the coordinator.
                        group
                            .guide
                            .lines()
                            .filter(|line| line.contains(OWN))
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        names.join(", ")
                    })
                    .with_filters(filters.clone()),
            );
        }
    }
    let mut known = app
        .indexed_capabilities
        .lock()
        .map_err(|_| "Índice bloqueado")?;
    let signed = |doc: &IndexDoc| {
        let mut hasher = DefaultHasher::new();
        (&doc.name, &doc.tags, &doc.body).hash(&mut hasher);
        hasher.finish()
    };
    docs.retain(|doc| known.get(&doc.id) != Some(&signed(doc)));
    if !docs.is_empty() {
        app.db.upsert_batch(&docs)?;
        known.extend(
            docs.iter()
                .map(|doc| (doc.id.clone(), signed(doc)))
                .collect::<HashMap<_, _>>(),
        );
    }
    Ok(())
}

/// Runs `search_knowledge`: the result for the model and the tools to show from now on. Blocking.
pub(crate) fn search(app: &App, groups: &[Group], query: &str) -> Result<(Value, Vec<String>)> {
    index(app, groups)?;
    let words = query.replace('_', " ");
    let hits = app.db.query_hybrid(HybridQuery {
        text: Some(words.trim().to_owned()),
        filters: vec![ScalarFilter::eq("type", TYPE)],
        k: 60,
        ..Default::default()
    })?;
    let best = hits.first().map_or(0.0, |hit| hit.score);
    let mut found: Vec<&(String, String)> = vec![];
    let mut guides: Vec<&str> = vec![];
    let (mut whole, mut single) = (0, 0);
    // An exact name first, whatever its score.
    let named = groups
        .iter()
        .find(|group| !group.single && group.tools.iter().any(|tool| query.contains(&tool.0)))
        .map(|group| format!("capability:group:{}", group.id));
    let relevant = hits
        .iter()
        .filter(|hit| hit.score >= best * 0.35)
        .map(|hit| &hit.id);
    let mut seen = HashSet::new();
    for id in named
        .iter()
        .chain(relevant)
        .filter(|id| seen.insert((*id).clone()))
    {
        if let Some(id) = id.strip_prefix("capability:group:") {
            let Some(group) = groups.iter().find(|group| group.id == id) else {
                continue;
            };
            if whole == MAX_GROUPS {
                continue;
            }
            whole += 1;
            found.extend(&group.tools);
            // A sheet to read usually has something to add up: with those tools, better than in the head.
            if group.id == "documents" {
                let files = groups
                    .iter()
                    .filter(|group| group.id == "files")
                    .flat_map(|group| &group.tools);
                found.extend(files.filter(|tool| crate::exact::is_tool(&tool.0)));
            }
            if !group.guide.is_empty() {
                guides.push(group.guide.trim());
            }
        } else if let Some(name) = id.strip_prefix("capability:tool:") {
            let Some((group, tool)) = groups
                .iter()
                .filter(|group| group.single)
                .find_map(|group| Some((group, group.tools.iter().find(|tool| tool.0 == name)?)))
            else {
                continue;
            };
            if single == MAX_SINGLE {
                continue;
            }
            if single == 0 && !group.guide.is_empty() {
                guides.push(group.guide.trim());
            }
            single += 1;
            found.push(tool);
        }
    }
    if found.is_empty() {
        let all: Vec<&str> = groups.iter().map(|group| group.title).collect();
        return Ok((
            json!({"ok":true,"tools":[],"note":"Nada con esas palabras. Esto es lo que hay; busca con otra palabra o responde sin herramientas.","capabilities":all}),
            vec![],
        ));
    }
    // The definitions travel with the next request: here only the names are needed.
    let mut names: Vec<String> = found.iter().map(|tool| tool.0.clone()).collect();
    let mut once = HashSet::new();
    names.retain(|name| once.insert(name.clone()));
    Ok((
        json!({"ok":true,"tools":names,"note":"Ya puedes usarlas.","instructions":guides.join("\n")}),
        names,
    ))
}
