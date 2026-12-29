//! «Mejorar con IA» and «Escribir guion y escenas con IA»: one call to the model the person already configured (the
//! coordinator's). It spends no Gemini balance for media, only text tokens. What the person wrote goes in as DATA of the
//! user message, never as a system instruction, and the proposal never overwrites their text: the interface shows it
//! next to it. Same prompts, limits and clean-up as the TypeScript gateway.
use super::{
    model::{
        MAX_CLIP_SECONDS, MAX_FRAME_CLIP_SECONDS, MAX_PROJECT_SECONDS, MIN_CLIP_SECONDS, card_text,
        normalize_card, normalize_graphic, same_person,
    },
    prompts,
};
use crate::config::App;
use hive_agent_core::{
    ModelRequest,
    provider::{ModelEvent, ModelStream},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// A whole script is one long answer, and a local model that thinks first needs minutes: what is limited is the time
/// without a word, not the time it takes.
const SILENCE: Duration = Duration::from_secs(180);
const LONGEST: Duration = Duration::from_secs(20 * 60);
const MAX_INPUT_CHARS: usize = 5000;
const MAX_RESEARCH_CHARS: usize = 8000;
const MAX_TITLE: usize = 80;
const MAX_BRIEF: usize = 1500;
const MAX_SCENES_WRITTEN: usize = 12;
const DIALOGUE_CHARS_PER_SECOND: i64 = 14;
/// Below this share of what fits in the time, the topic is left half told (and the reel comes out shorter than asked).
const MIN_SPOKEN_PERCENT: i64 = 80;

/// A refused request: `invalid` (400), `no_llm` (412) or `failed` (502).
#[derive(Debug, PartialEq)]
pub(crate) struct WriterError {
    pub message: String,
    pub code: &'static str,
}

fn err<T>(message: impl Into<String>, code: &'static str) -> Result<T, WriterError> {
    Err(WriterError {
        message: message.into(),
        code,
    })
}

pub(crate) fn status_of(code: &str) -> u16 {
    match code {
        "invalid" => 400,
        "no_llm" => 412,
        _ => 502,
    }
}

// ─── the call ────────────────────────────────────────────────────────────────

/// One request to the coordinator's model: a system message and a user message; the text it answers.
pub(crate) async fn ask_text(
    app: &Arc<App>,
    user: &str,
    system: &str,
    prompt: &str,
) -> Result<String, WriterError> {
    let (model, provider) = app
        .writer_for_user(user, LONGEST.as_millis() as u64)
        .map_err(|_| WriterError {
            message: "No hay un modelo de lenguaje activo: configura uno en Providers.".into(),
            code: "no_llm",
        })?;
    let request: ModelRequest = serde_json::from_value(json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}],
        "tools": [],
    }))
    .map_err(|e| WriterError {
        message: e.to_string(),
        code: "failed",
    })?;
    read_answer(provider.start(request, true), SILENCE).await
}

/// The text of the answer. A slow model that goes on writing (or thinking) is waited for; one that says nothing for
/// `silence` is given up.
async fn read_answer(events: ModelStream, silence: Duration) -> Result<String, WriterError> {
    let mut content = None;
    loop {
        let Ok(event) = tokio::time::timeout(silence, events.next()).await else {
            events.cancel();
            return err(
                format!(
                    "El modelo de lenguaje dejó de responder ({} s sin escribir nada). Inténtalo de nuevo o elige otro modelo.",
                    silence.as_secs()
                ),
                "failed",
            );
        };
        match event {
            Ok(Some(ModelEvent::Reply { reply })) => {
                content = reply.content;
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(hive_agent_core::Error::Timeout) => {
                return err(
                    format!(
                        "El modelo de lenguaje no terminó de escribir en {} minutos. Prueba con otro modelo más rápido.",
                        LONGEST.as_secs() / 60
                    ),
                    "failed",
                );
            }
            Err(e) => {
                return err(
                    format!(
                        "El modelo de lenguaje falló: {}",
                        e.to_string().chars().take(160).collect::<String>()
                    ),
                    "failed",
                );
            }
        }
    }
    content.filter(|t| !t.trim().is_empty()).ok_or(WriterError {
        message: "El modelo de lenguaje no devolvió texto.".into(),
        code: "failed",
    })
}

// ─── helpers ─────────────────────────────────────────────────────────────────

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().trim().to_owned()
}

/// The JSON object out of the answer, even if the model wraps it in ```json or adds text around it.
fn extract_object(raw: &str) -> Option<Value> {
    let t = raw.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```JSON"))
        .or_else(|| t.strip_prefix("```"))
        .unwrap_or(t);
    let t = t.trim().strip_suffix("```").unwrap_or(t).trim();
    let (start, end) = (t.find('{')?, t.rfind('}')?);
    (end > start)
        .then(|| serde_json::from_str(&t[start..=end]).ok())
        .flatten()
}

fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

fn check_input(title: &str, brief: &str, target: &Value, what: &str) -> Result<(), WriterError> {
    if title.is_empty() && brief.is_empty() {
        return err(what.to_owned(), "invalid");
    }
    if title.chars().count() + brief.chars().count() > MAX_INPUT_CHARS {
        return err(
            format!("El texto es demasiado largo (máximo {MAX_INPUT_CHARS} caracteres)."),
            "invalid",
        );
    }
    if !target.is_null() {
        let secs = target
            .as_f64()
            .or_else(|| target.as_str().and_then(|s| s.parse().ok()));
        if !secs.is_some_and(|s| s >= MIN_CLIP_SECONDS as f64 && s <= MAX_PROJECT_SECONDS as f64) {
            return err(
                format!(
                    "La duración debe estar entre {MIN_CLIP_SECONDS} y {MAX_PROJECT_SECONDS} s."
                ),
                "invalid",
            );
        }
    }
    Ok(())
}

fn target_seconds(input: &Value) -> i64 {
    input["target_seconds"]
        .as_f64()
        .filter(|n| *n > 0.0)
        .map_or(15, |n| n.round() as i64)
}

fn format_label(input: &Value) -> &'static str {
    if input["aspect_ratio"] == "16:9" {
        "16:9 horizontal"
    } else {
        "9:16 vertical"
    }
}

/// The people of the reel arrive as `characters` (objects); the script writer reads them from `characters_detail`.
pub(crate) fn with_people(input: &mut Value) {
    if input["characters_detail"].is_null()
        && input["characters"]
            .as_array()
            .is_some_and(|a| a.iter().any(Value::is_object))
    {
        input["characters_detail"] = input["characters"].clone();
    }
}

// ─── improve ─────────────────────────────────────────────────────────────────

fn improve_user(input: &Value) -> String {
    let who: Vec<String> = input["characters"]
        .as_array()
        .into_iter()
        .flatten()
        // Names as plain text, or the people as objects (as the script call sends them): their name.
        .filter_map(|c| c.as_str().or_else(|| c["name"].as_str()))
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .take(4)
        .collect();
    let (title, brief) = (text(input, "title"), text(input, "brief"));
    let research = text(input, "research");
    let mut lines = vec![
        format!(
            "Duración: {} segundos. Formato: {}.",
            target_seconds(input),
            format_label(input)
        ),
        if who.is_empty() {
            String::new()
        } else {
            format!("Personajes: {}.", who.join("; "))
        },
        String::new(),
        "<borrador_titulo>".into(),
        if title.is_empty() {
            "(vacío)".into()
        } else {
            title
        },
        "</borrador_titulo>".into(),
        "<borrador_idea>".into(),
        if brief.is_empty() {
            "(vacío)".into()
        } else {
            brief
        },
        "</borrador_idea>".into(),
    ];
    if !research.is_empty() {
        lines.extend([
            "<investigacion>".into(),
            research.chars().take(MAX_RESEARCH_CHARS).collect(),
            "</investigacion>".into(),
        ]);
    }
    lines.join("\n")
}

pub(crate) fn parse_improve(raw: &str) -> Result<Value, WriterError> {
    let Some(data) = extract_object(raw) else {
        return err(
            "La IA no devolvió una propuesta válida. Inténtalo de nuevo.",
            "failed",
        );
    };
    let title = text(&data, "title")
        .trim_matches(['"', '“', '”', '«', '»'])
        .trim()
        .to_owned();
    let brief = text(&data, "brief");
    if title.is_empty() || brief.is_empty() {
        return err(
            "La propuesta de la IA llegó incompleta. Inténtalo de nuevo.",
            "failed",
        );
    }
    Ok(json!({"title": clip(&title, MAX_TITLE), "brief": clip(&brief, MAX_BRIEF)}))
}

pub(crate) async fn improve(
    app: &Arc<App>,
    user: &str,
    input: &Value,
) -> Result<Value, WriterError> {
    check_input(
        &text(input, "title"),
        &text(input, "brief"),
        &input["target_seconds"],
        "Escribe al menos unas palabras del título o de la idea para que la IA las mejore.",
    )?;
    parse_improve(&ask_text(app, user, prompts::SYSTEM, &improve_user(input)).await?)
}

// ─── script ──────────────────────────────────────────────────────────────────

/// Adjusts the durations of the scenes to [3, 15] and to add up to `target`: scenes are dropped from the end if they do
/// not fit even at 3 s each, and the difference is spread one second at a time, starting with the shortest or longest.
pub(crate) fn fit_durations(seconds: &[f64], target: f64) -> Vec<i64> {
    let goal = (target.round() as i64).max(MIN_CLIP_SECONDS);
    let mut d: Vec<i64> = seconds
        .iter()
        .map(|s| {
            (if s.is_finite() && *s != 0.0 {
                s.round() as i64
            } else {
                MIN_CLIP_SECONDS
            })
            .clamp(MIN_CLIP_SECONDS, MAX_CLIP_SECONDS)
        })
        .collect();
    while d.len() > 1 && d.len() as i64 * MIN_CLIP_SECONDS > goal {
        d.pop();
    }
    let mut diff = goal - d.iter().sum::<i64>();
    for _ in 0..1000 {
        if diff == 0 {
            break;
        }
        if diff > 0 {
            // raise the shortest one that can still grow
            let Some(i) = d
                .iter()
                .enumerate()
                .filter(|(_, v)| **v < MAX_CLIP_SECONDS)
                .min_by_key(|(_, v)| **v)
                .map(|(i, _)| i)
            else {
                break;
            };
            d[i] += 1;
            diff -= 1;
        } else {
            let Some(i) = d
                .iter()
                .enumerate()
                .filter(|(_, v)| **v > MIN_CLIP_SECONDS)
                .max_by_key(|(_, v)| **v)
                .map(|(i, _)| i)
            else {
                break;
            };
            d[i] -= 1;
            diff += 1;
        }
    }
    d
}

/// Moves seconds from the scenes that have time to spare to those whose words do not fit: cutting a sentence leaves the
/// topic unexplained. The total does not change. `needs` are the seconds each dialogue takes; `most`, the longest each
/// scene may be.
fn share_time(seconds: &mut [i64], needs: &[i64], most: &[i64]) {
    loop {
        let short = (0..seconds.len())
            .filter(|&i| seconds[i] < needs[i].min(most[i]))
            .max_by_key(|&i| needs[i] - seconds[i]);
        let spare = (0..seconds.len())
            .filter(|&i| seconds[i] > needs[i].max(MIN_CLIP_SECONDS))
            .max_by_key(|&i| seconds[i] - needs[i]);
        let (Some(to), Some(from)) = (short, spare) else {
            return;
        };
        seconds[to] += 1;
        seconds[from] -= 1;
    }
}

fn spoken_chars(t: &str) -> i64 {
    strip_tags(t).trim().chars().count() as i64
}

fn strip_tags(t: &str) -> String {
    super::gemini::strip_audio_tags(t)
}

/// Cuts a dialogue to `max` spoken characters (not counting tags) at the last word boundary, and removes a dangling
/// connector («… todos y») that would sound cut.
pub(crate) fn trim_dialogue(t: &str, max: i64) -> String {
    let spoken = |s: &str| strip_tags(s).chars().count() as i64;
    let t = t.trim();
    if spoken(t) <= max {
        return t.to_owned();
    }
    let mut cut = t.to_owned();
    while !cut.is_empty() && spoken(&cut) > max {
        match cut.rfind(' ') {
            Some(i) if i > 0 => cut.truncate(i),
            _ => {
                cut.pop();
            }
        }
    }
    const DANGLING: [&str; 27] = [
        "y", "e", "o", "u", "a", "de", "del", "la", "el", "los", "las", "un", "una", "que", "en",
        "con", "por", "para", "al", "se", "mi", "tu", "su", "and", "or", "the", "of",
    ];
    let trim_end = |s: &str| {
        s.trim_end_matches([',', ';', ':', ' ', '\t', '\n'])
            .trim()
            .to_owned()
    };
    let mut out = trim_end(&cut);
    loop {
        let last = out.rsplit(' ').next().unwrap_or_default().to_lowercase();
        if out.contains(' ') && (DANGLING.contains(&last.as_str()) || last == "to") {
            out.truncate(out.rfind(' ').unwrap_or(0));
            out = trim_end(&out);
        } else {
            return out;
        }
    }
}

fn script_user(input: &Value) -> String {
    let voiceover = input["mode"] == "voiceover";
    // The same person added twice is offered once: with two, the script would invent a second one.
    let mut who: Vec<&Value> = vec![];
    for c in input["characters_detail"].as_array().into_iter().flatten() {
        if who.len() < 4 && !who.iter().any(|seen| same_person(seen, c)) {
            who.push(c);
        }
    }
    let (title, brief, research) = (
        text(input, "title"),
        text(input, "brief"),
        text(input, "research"),
    );
    let characters = if voiceover {
        "Personajes: ninguno (reel con voz en off).".to_owned()
    } else if who.is_empty() {
        "Personajes: ninguno definido (puedes escribir escenas sin personajes o con un narrador fuera de cuadro).".to_owned()
    } else {
        let list: Vec<String> = who
            .iter()
            .map(|c| {
                let desc = text(c, "description");
                format!(
                    "- id \"{}\": {}{}{}",
                    text(c, "id"),
                    text(c, "name"),
                    if desc.is_empty() {
                        String::new()
                    } else {
                        format!(" — {desc}")
                    },
                    if c["voice_expressive"] == true {
                        " (voz expresiva: admite etiquetas de audio)"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        format!("Personajes disponibles:\n{}", list.join("\n"))
    };
    // Counted in words: a model does not count characters well.
    let words = target_seconds(input) * DIALOGUE_CHARS_PER_SECOND / 6;
    let mut lines = vec![
        format!(
            "Duración total: {} segundos. Formato: {}.",
            target_seconds(input),
            format_label(input)
        ),
        format!(
            "Todas las locuciones juntas: entre {} y {words} palabras.",
            words * 85 / 100
        ),
        if voiceover {
            prompts::VOICEOVER_RULES.to_owned()
        } else {
            String::new()
        },
        characters,
        String::new(),
        "<titulo>".into(),
        if title.is_empty() {
            "(vacío)".into()
        } else {
            title
        },
        "</titulo>".into(),
        "<idea>".into(),
        if brief.is_empty() {
            "(vacío)".into()
        } else {
            brief
        },
        "</idea>".into(),
    ];
    if !research.is_empty() {
        lines.extend([
            "<investigacion>".into(),
            research.chars().take(MAX_RESEARCH_CHARS).collect(),
            "</investigacion>".into(),
        ]);
    }
    lines.join("\n")
}

/// The scenes of the answer, cleaned: durations that add up, valid characters, dialogue that fits its seconds, no tags
/// unless the voice is expressive, and never a broken scene (a card without content becomes a clip).
pub(crate) fn parse_script(raw: &str, input: &Value) -> Result<Value, WriterError> {
    let Some(data) = extract_object(raw) else {
        return err(
            "La IA no devolvió un guion válido. Inténtalo de nuevo.",
            "failed",
        );
    };
    let script = text(&data, "script");
    let mut raw_scenes: Vec<&Value> = data["scenes"].as_array().into_iter().flatten().collect();
    // Too many for the time: the middle gives way, never the last one, which is the conclusion.
    let most = MAX_SCENES_WRITTEN
        .min((target_seconds(input) / MIN_CLIP_SECONDS) as usize)
        .max(1);
    if raw_scenes.len() > most {
        let end = raw_scenes.pop();
        raw_scenes.truncate(most - 1);
        raw_scenes.extend(end);
    }
    if script.is_empty() || raw_scenes.is_empty() {
        return err(
            "El guion de la IA llegó incompleto. Inténtalo de nuevo.",
            "failed",
        );
    }
    let voiceover = input["mode"] == "voiceover";
    let characters: Vec<&Value> = input["characters_detail"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let valid: Vec<&str> = characters.iter().filter_map(|c| c["id"].as_str()).collect();
    let mut seconds = fit_durations(
        &raw_scenes
            .iter()
            .map(|s| s["seconds"].as_f64().unwrap_or(f64::NAN))
            .collect::<Vec<_>>(),
        target_seconds(input) as f64,
    );
    let needs: Vec<i64> = raw_scenes
        .iter()
        .map(|s| {
            let chars = spoken_chars(s["dialogue"].as_str().unwrap_or_default());
            (chars + DIALOGUE_CHARS_PER_SECOND - 1) / DIALOGUE_CHARS_PER_SECOND
        })
        .collect();
    let most: Vec<i64> = raw_scenes
        .iter()
        .map(
            |s| match s["character_ids"].as_array().map_or(0, Vec::len) {
                0 | 1 => MAX_CLIP_SECONDS,
                _ => MAX_FRAME_CLIP_SECONDS,
            },
        )
        .collect();
    share_time(&mut seconds, &needs, &most);
    let scenes: Vec<Value> = seconds
        .iter()
        .enumerate()
        .map(|(i, sec)| {
            let s = raw_scenes[i];
            let source = match s["source"].as_str() {
                Some("card") => "card",
                Some("image") => "image",
                _ => "clip",
            };
            let card = if source == "card" { normalize_card(&s["card"]) } else { None };
            // A card without valid content goes back to being a clip: a broken scene is never delivered.
            let kind = if source == "card" && card.is_none() { "clip" } else { source };
            let ids: Vec<String> = if voiceover || kind != "clip" {
                vec![]
            } else {
                s["character_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|x| valid.contains(x)).take(2).map(str::to_owned).collect()
            };
            // With two characters the clip admits up to 10 s.
            let secs = if ids.len() == 2 { (*sec).min(MAX_FRAME_CLIP_SECONDS) } else { *sec };
            let speaker = characters.iter().find(|c| c["id"].as_str().is_some_and(|id| ids.iter().any(|x| x == id)));
            let mut dialogue = trim_dialogue(&clip(s["dialogue"].as_str().unwrap_or_default(), 600), secs * DIALOGUE_CHARS_PER_SECOND);
            // Audio tags only work with an expressive voice: otherwise they are removed.
            if !speaker.is_some_and(|c| c["voice_expressive"] == true) {
                dialogue = strip_tags(&dialogue);
            }
            let prompt = match clip(s["prompt"].as_str().unwrap_or_default(), 1500) {
                p if !p.is_empty() => p,
                _ if kind == "card" && card.is_some() => card.as_ref().map(card_text).unwrap_or_default(),
                _ if voiceover => "Plano de apoyo de la escena.".to_owned(),
                _ => "Plano del personaje en la escena.".to_owned(),
            };
            json!({
                "seconds": secs, "prompt": prompt,
                "wardrobe": if !ids.is_empty() && kind == "clip" { clip(s["wardrobe"].as_str().unwrap_or_default(), 300) } else { String::new() },
                "setting": clip(s["setting"].as_str().unwrap_or_default(), 300),
                "dialogue": dialogue, "character_ids": ids, "graphic": normalize_graphic(&s["graphic"]),
                "source": kind, "card": if kind == "card" { card.unwrap_or(Value::Null) } else { Value::Null },
            })
        })
        .collect();
    Ok(json!({"script": clip(&script, 4000), "scenes": scenes}))
}

/// What leaves the topic half told and can be measured: sentences that had to be cut, scenes left out and too few words
/// for the time. Empty when the script is fine.
fn gaps(raw: &str, done: &Value, input: &Value) -> Vec<String> {
    let mut out = vec![];
    let kept: Vec<&Value> = done["scenes"].as_array().into_iter().flatten().collect();
    let said: i64 = kept
        .iter()
        .map(|s| spoken_chars(s["dialogue"].as_str().unwrap_or_default()))
        .sum();
    let data = extract_object(raw).unwrap_or_default();
    let written: Vec<&Value> = data["scenes"].as_array().into_iter().flatten().collect();
    if written.len() > kept.len() {
        out.push(format!(
            "Hay {} escenas y solo caben {}: junta las que digan lo mismo.",
            written.len(),
            kept.len()
        ));
    } else {
        for (i, (w, k)) in written.iter().zip(&kept).enumerate() {
            let (w, k) = (text(w, "dialogue"), text(k, "dialogue"));
            if spoken_chars(&k) < spoken_chars(&w) {
                out.push(format!("La locución de la escena {} no cabe en su tiempo y quedaría cortada en «{k}»: dila completa con menos palabras.", i + 1));
            }
        }
    }
    let room = target_seconds(input) * DIALOGUE_CHARS_PER_SECOND;
    if said * 100 < room * MIN_SPOKEN_PERCENT {
        out.push(format!(
            "Las locuciones suman {} palabras y hacen falta entre {} y {}: usa ese espacio para explicar mejor los puntos (cómo se hace, un ejemplo y la conclusión), no para añadir temas.",
            said / 6,
            room / 6 * 85 / 100,
            room / 6
        ));
    }
    out
}

pub(crate) async fn write_script(
    app: &Arc<App>,
    user: &str,
    input: &Value,
) -> Result<Value, WriterError> {
    check_input(
        &text(input, "title"),
        &text(input, "brief"),
        &input["target_seconds"],
        "Escribe al menos el título o la idea para que la IA pueda escribir el guion.",
    )?;
    let system = script_system();
    compose(input, async |prompt| {
        ask_text(app, user, &system, &prompt).await
    })
    .await
}

/// The script, and one correction when something measurable leaves the topic half told. The correction is kept only if
/// it is better; if the model fails at it, the first script stands.
async fn compose(
    input: &Value,
    ask: impl AsyncFn(String) -> Result<String, WriterError>,
) -> Result<Value, WriterError> {
    let request = script_user(input);
    let raw = ask(request.clone()).await?;
    let first = parse_script(&raw, input)?;
    let missing = gaps(&raw, &first, input);
    if missing.is_empty() {
        return Ok(first);
    }
    let fix = correction(&request, &raw, &missing);
    if let Ok(raw) = ask(fix).await
        && let Ok(second) = parse_script(&raw, input)
        && gaps(&raw, &second, input).len() < missing.len()
    {
        return Ok(second);
    }
    Ok(first)
}

fn script_system() -> String {
    format!("{}\n\n{}", prompts::SCRIPT_SYSTEM, prompts::SCRIPT_GUIDE)
}

fn correction(request: &str, raw: &str, missing: &[String]) -> String {
    format!(
        "{request}\n\n<guion_anterior>\n{}\n</guion_anterior>\n\nCorrige ese guion y devuélvelo COMPLETO, con el mismo formato JSON:\n- {}",
        raw.trim(),
        missing.join("\n- ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model that sends a piece every `every` ms, `pieces` times, and then finishes (or goes quiet).
    async fn slow_model(every: u64, pieces: usize, finishes: bool) -> ModelStream {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let _ = s.read(&mut [0u8; 8192]).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
                .await;
            for _ in 0..pieces {
                tokio::time::sleep(Duration::from_millis(every)).await;
                let _ = s
                    .write_all(
                        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n",
                    )
                    .await;
            }
            if finishes {
                let _ = s
                    .write_all(b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
                    .await;
            } else {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
        let provider = hive_agent_core::provider::NativeProvider::from_json(
            &json!({"kind":"openai_compatible","base_url":url,"timeout_ms":60000}).to_string(),
        )
        .unwrap();
        let request = serde_json::from_value(
            json!({"model":"m","messages":[{"role":"user","content":"x"}],"tools":[]}),
        )
        .unwrap();
        provider.start(request, true)
    }

    #[test]
    fn the_same_person_added_twice_is_offered_once() {
        let p = script_user(&json!({"title": "t", "characters_detail": [
            {"id": "c1", "name": "Protagonista", "description": ""}, {"id": "c2", "name": "Protagonista", "description": ""}, {"id": "c3", "name": "Luis"}]}));
        assert!(
            p.contains("\"c1\"") && p.contains("\"c3\"") && !p.contains("\"c2\""),
            "{p}"
        );
    }

    #[tokio::test]
    async fn a_slow_model_is_waited_for_while_it_writes_and_given_up_when_it_goes_quiet() {
        // 6 pieces in 1.8 s: far more than the second allowed without a word.
        let events = slow_model(300, 6, true).await;
        let text = read_answer(events, Duration::from_secs(1)).await.unwrap();
        assert_eq!(text, "aaaaaa");
        let events = slow_model(10, 2, false).await;
        let e = read_answer(events, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(e.code, "failed");
        assert!(e.message.contains("dejó de responder"), "{}", e.message);
    }

    #[test]
    fn the_proposal_is_read_even_wrapped_in_a_code_block() {
        let raw =
            "Claro:\n```json\n{\"title\": \"“Aprende IA hoy”\", \"brief\": \"Una idea.\"}\n```";
        let p = parse_improve(raw).unwrap();
        assert_eq!(p["title"], "Aprende IA hoy");
        assert_eq!(p["brief"], "Una idea.");
        assert_eq!(parse_improve("sin json").unwrap_err().code, "failed");
        assert!(
            parse_improve("{\"title\":\"x\"}")
                .unwrap_err()
                .message
                .contains("incompleta")
        );
        let long = format!(
            "{{\"title\":\"{}\",\"brief\":\"{}\"}}",
            "t".repeat(200),
            "b".repeat(3000)
        );
        let p = parse_improve(&long).unwrap();
        assert_eq!(
            (
                p["title"].as_str().unwrap().len(),
                p["brief"].as_str().unwrap().len()
            ),
            (80, 1500)
        );
    }

    #[test]
    fn durations_add_up_to_the_target_within_the_limits() {
        assert_eq!(fit_durations(&[5.0, 5.0, 5.0], 15.0), vec![5, 5, 5]);
        assert_eq!(fit_durations(&[5.0, 5.0], 15.0).iter().sum::<i64>(), 15);
        assert_eq!(fit_durations(&[20.0, 1.0], 12.0).iter().sum::<i64>(), 12);
        // too many scenes for the time: the last ones are dropped, each keeps at least 3 s
        let d = fit_durations(&[3.0; 8], 10.0);
        assert_eq!((d.len(), d.iter().sum::<i64>()), (3, 10), "{d:?}");
        assert!(d.iter().all(|s| (3..=15).contains(s)));
        assert_eq!(fit_durations(&[f64::NAN, 4.0], 8.0), vec![4, 4]);
    }

    #[test]
    fn a_long_sentence_takes_time_from_the_scenes_that_have_it_to_spare() {
        let mut d = [3, 9, 3];
        share_time(&mut d, &[6, 2, 0], &[15; 3]);
        assert_eq!(d, [6, 6, 3]);
        // nothing to spare: it stays as it is, and never past the longest a scene may be
        let mut d = [3, 3];
        share_time(&mut d, &[6, 5], &[15; 2]);
        assert_eq!(d, [3, 3]);
        let mut d = [9, 15];
        share_time(&mut d, &[14, 3], &[10, 15]);
        assert_eq!(d, [10, 14]);
    }

    #[test]
    fn with_too_many_scenes_the_conclusion_stays() {
        let input = json!({"target_seconds": 12});
        let scenes: Vec<Value> = (1..=8)
            .map(|n| json!({"seconds": 3, "prompt": format!("p{n}"), "dialogue": format!("Frase {n}")}))
            .collect();
        let raw = json!({"script": "x", "scenes": scenes}).to_string();
        let r = parse_script(&raw, &input).unwrap();
        let s: Vec<&str> = r["scenes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["prompt"].as_str().unwrap())
            .collect();
        assert_eq!(s, ["p1", "p2", "p3", "p8"]);
        assert!(gaps(&raw, &r, &input)[0].contains("solo caben 4"));
    }

    #[test]
    fn a_script_that_leaves_the_topic_half_told_is_noticed() {
        let input = json!({"target_seconds": 10});
        let write = |a: &str, b: &str| {
            json!({"script": "x", "scenes": [{"seconds": 5, "prompt": "p", "dialogue": a}, {"seconds": 5, "prompt": "p", "dialogue": b}]}).to_string()
        };
        let check = |raw: &str| gaps(raw, &parse_script(raw, &input).unwrap(), &input);
        let full = "palabra ".repeat(8);
        assert!(check(&write(&full, &full)).is_empty());
        let few = check(&write("Hola a todos.", "Adiós."));
        assert!(few.len() == 1 && few[0].contains("hacen falta"), "{few:?}");
        let long = check(&write(&"palabra ".repeat(20), &full));
        assert!(long[0].contains("escena 1 no cabe"), "{long:?}");
        let fix = correction("PETICIÓN", "{}", &few);
        assert!(fix.starts_with("PETICIÓN") && fix.contains("hacen falta"));
    }

    #[tokio::test]
    async fn a_half_told_script_is_corrected_once_and_the_first_one_stands_if_that_fails() {
        let input = json!({"target_seconds": 5});
        let write = |t: &str| {
            json!({"script": "x", "scenes": [{"seconds": 5, "prompt": "p", "dialogue": t}]})
                .to_string()
        };
        let (short, full) = (
            write("Hola."),
            write("Una explicación que sí llena los cinco segundos del reel."),
        );
        for (second, expected) in [
            (Some(full.clone()), "Una"),
            (None, "Hola"),
            (Some(short.clone()), "Hola"),
        ] {
            let calls = std::cell::Cell::new(0);
            let r = compose(&input, async |p| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    return Ok(short.clone());
                }
                assert!(p.contains("<guion_anterior>"));
                match &second {
                    Some(t) => Ok(t.clone()),
                    None => err("se cayó", "failed"),
                }
            })
            .await
            .unwrap();
            assert_eq!(calls.get(), 2);
            assert!(
                r["scenes"][0]["dialogue"]
                    .as_str()
                    .unwrap()
                    .starts_with(expected)
            );
        }
        let calls = std::cell::Cell::new(0);
        compose(&input, async |_| {
            calls.set(calls.get() + 1);
            Ok(full.clone())
        })
        .await
        .unwrap();
        assert_eq!(calls.get(), 1, "un guion completo no se vuelve a pedir");
    }

    /// Reads a real script written with a local Ollama model: `HIVE_SCRIPT_MODEL=name`, and the request (title, brief,
    /// target_seconds…) in the file `HIVE_SCRIPT_INPUT`.
    #[tokio::test]
    #[ignore = "needs a local model"]
    async fn a_local_model_writes_a_script() {
        let model = std::env::var("HIVE_SCRIPT_MODEL").unwrap();
        let input: Value = serde_json::from_str(
            &std::fs::read_to_string(std::env::var("HIVE_SCRIPT_INPUT").unwrap()).unwrap(),
        )
        .unwrap();
        let provider = hive_agent_core::provider::NativeProvider::from_json(
            &json!({"kind": "ollama", "base_url": "http://127.0.0.1:11434/api", "timeout_ms": 1_200_000, "num_ctx": 16384, "think": false}).to_string(),
        )
        .unwrap();
        let system = script_system();
        let r = compose(&input, async |prompt| {
            let request = serde_json::from_value(json!({"model": model, "tools": [],
                "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}]}))
            .unwrap();
            let raw = read_answer(provider.start(request, true), SILENCE).await?;
            println!("--- respuesta\n{raw}");
            Ok(raw)
        })
        .await
        .unwrap();
        for s in r["scenes"].as_array().unwrap() {
            println!("{} s {} | {}", s["seconds"], s["source"], s["dialogue"]);
        }
    }

    #[test]
    fn the_writer_follows_the_script_guide() {
        let s = script_system();
        assert!(s.contains("GUÍA DE GUION") && s.contains("CIERRE") && s.contains("\"plan\""));
        assert!(
            script_user(&json!({"title": "t", "target_seconds": 45}))
                .contains("entre 89 y 105 palabras")
        );
    }

    #[test]
    fn a_dialogue_is_cut_at_a_word_and_never_ends_on_a_connector() {
        assert_eq!(trim_dialogue("Hola a todos", 40), "Hola a todos");
        assert_eq!(
            trim_dialogue("Hoy les cuento cómo usar la IA de forma simple y", 40),
            "Hoy les cuento cómo usar la IA de forma"
        );
        assert_eq!(
            trim_dialogue("[excited] Hoy aprenderás algo nuevo y útil para ti", 22),
            "[excited] Hoy aprenderás algo"
        );
        // tags do not count as spoken characters
        assert_eq!(trim_dialogue("[excited] Hola", 4), "[excited] Hola");
    }

    #[test]
    fn the_script_is_cleaned_scene_by_scene() {
        let input = json!({"target_seconds": 12, "characters_detail": [{"id": "c1", "name": "Ana", "voice_expressive": true}, {"id": "c2", "name": "Luis"}]});
        let raw = json!({"script": "Un guion.", "scenes": [
            {"seconds": 4, "prompt": "Ana habla", "wardrobe": "chaqueta", "setting": "oficina", "dialogue": "[excited] ¡Hola a todos!", "character_ids": ["c1", "c2", "zz"], "source": "clip"},
            {"seconds": 4, "prompt": "", "dialogue": "[curious] ¿Y tú?", "character_ids": ["c2"], "source": "card", "card": {"kind": "stat", "value": "73 %", "title": "usan IA"}},
            {"seconds": 4, "prompt": "", "source": "card", "card": {"kind": "stat"}, "character_ids": ["c1"], "graphic": {"kind": "title", "text": "Hola"}},
        ]}).to_string();
        let r = parse_script(&format!("```json\n{raw}\n```"), &input).unwrap();
        let s = r["scenes"].as_array().unwrap();
        assert_eq!(
            s.iter()
                .map(|x| x["seconds"].as_i64().unwrap())
                .sum::<i64>(),
            12
        );
        // two characters: at most 10 s; valid ids only; tags kept for the expressive voice
        assert_eq!(s[0]["character_ids"], json!(["c1", "c2"]));
        assert_eq!(s[0]["dialogue"], "[excited] ¡Hola a todos!");
        assert_eq!(s[0]["wardrobe"], "chaqueta");
        // a card has no characters, its text describes it, and tags are removed without an expressive voice
        assert_eq!(
            (s[1]["source"].as_str(), s[1]["character_ids"].clone()),
            (Some("card"), json!([]))
        );
        assert_eq!(s[1]["prompt"], "usan IA · 73 %");
        assert_eq!(s[1]["dialogue"], "¿Y tú?");
        // a card without content becomes a clip, with a default description, and keeps its graphic
        assert_eq!(s[2]["source"], "clip");
        assert_eq!(s[2]["prompt"], "Plano del personaje en la escena.");
        assert_eq!(s[2]["graphic"]["kind"], "title");
    }

    #[test]
    fn the_script_prompt_carries_the_protagonist_the_client_sent_as_characters() {
        let mut input = json!({"title": "t", "brief": "b", "target_seconds": 20, "mode": "avatar",
            "characters": [{"id": "c1", "name": "Protagonista", "description": "profesora", "voice_expressive": true}]});
        with_people(&mut input);
        let p = script_user(&input);
        assert!(
            p.contains("id \"c1\"") && p.contains("Protagonista") && p.contains("profesora"),
            "{p}"
        );
        // and the scenes keep that character
        let raw = json!({"script": "x", "scenes": [{"seconds": 5, "prompt": "ella habla", "dialogue": "Hola", "character_ids": ["c1"]}]}).to_string();
        let r = parse_script(&raw, &input).unwrap();
        assert_eq!(r["scenes"][0]["character_ids"], json!(["c1"]));
    }

    #[test]
    fn improve_names_the_people_whether_they_come_as_text_or_as_objects() {
        let p = improve_user(
            &json!({"title": "t", "characters": ["Ana", {"id": "c2", "name": "Luis"}]}),
        );
        assert!(p.contains("Ana") && p.contains("Luis"), "{p}");
    }

    #[test]
    fn a_voice_over_script_never_has_characters() {
        let input = json!({"mode": "voiceover", "target_seconds": 6, "characters_detail": [{"id": "c1", "name": "Ana"}]});
        let raw = json!({"script": "x", "scenes": [{"seconds": 6, "prompt": "", "wardrobe": "traje", "dialogue": "Una voz.", "character_ids": ["c1"]}]}).to_string();
        let r = parse_script(&raw, &input).unwrap();
        assert_eq!(r["scenes"][0]["character_ids"], json!([]));
        assert_eq!(r["scenes"][0]["wardrobe"], "");
        assert_eq!(r["scenes"][0]["prompt"], "Plano de apoyo de la escena.");
        assert!(parse_script("{\"script\":\"\",\"scenes\":[]}", &input).is_err());
    }

    #[test]
    fn the_requests_carry_the_text_as_data_and_the_voice_over_rules() {
        let u = script_user(
            &json!({"title": "Mi reel", "brief": "idea", "target_seconds": 20, "aspect_ratio": "16:9", "mode": "voiceover"}),
        );
        assert!(
            u.contains("Duración total: 20 segundos. Formato: 16:9 horizontal.")
                && u.contains("MODO VOZ EN OFF")
                && u.contains("<titulo>\nMi reel\n</titulo>")
        );
        let with = script_user(
            &json!({"characters_detail": [{"id": "c1", "name": "Ana", "description": "joven", "voice_expressive": true}]}),
        );
        assert!(
            with.contains("- id \"c1\": Ana — joven (voz expresiva: admite etiquetas de audio)")
                && with.contains("(vacío)")
        );
        let i =
            improve_user(&json!({"title": "t", "research": "notas", "characters": ["Ana", " "]}));
        assert!(i.contains("Personajes: Ana.") && i.contains("<investigacion>\nnotas"));
    }

    #[test]
    fn the_input_is_checked_before_calling_the_model() {
        assert_eq!(
            check_input("", "", &Value::Null, "falta").unwrap_err().code,
            "invalid"
        );
        assert!(check_input("t", &"x".repeat(5001), &Value::Null, "").is_err());
        assert!(check_input("t", "", &json!(2), "").is_err());
        assert!(check_input("t", "", &json!(95), "").is_err());
        assert!(check_input("t", "", &json!("15"), "").is_ok());
        assert!(
            prompts::SCRIPT_SYSTEM.contains("DIRECCIÓN DE VOZ")
                && prompts::SYSTEM.contains("{\"title\"")
        );
    }
}
