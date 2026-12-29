//! The coordinator's way into the studio: plan and prepare reels from the chat (create, edit, read, follow). Producing
//! spends money, so it only starts when the PERSON already approved the cost in the Video page; no tool can approve.
use super::{
    StudioError, characters, create_project, fx, identity, list, load, model::*, produce, prompts,
    update_project,
};
use crate::config::App;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const TOOL: &str = "video_studio";

pub(crate) struct Offer {
    pub tool: Value,
    pub guidance: String,
}

fn preset_help() -> String {
    identity::PRESETS
        .iter()
        .map(|p| format!("{} ({}: {})", p.preset, p.label, p.mood))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The tool, offered to the coordinator while the studio is on (there is a Gemini key).
pub(crate) fn offer(app: &App) -> Option<Offer> {
    super::enabled(app).then(|| Offer {
        tool: json!({
            "name": TOOL,
            "description": "Estudio de video: prepara reels (videos verticales para redes) con clips de Gemini, tarjetas de gráficos y voz. Acciones: «create» (proyecto nuevo, gratis), «update» (guion, escenas, voz en off, identidad visual y acabado; gratis, no genera nada), «status» (cómo va: escenas, costo estimado, gasto, progreso), «list» (los reels de la persona), «avatars» (los avatares guardados en «Mis avatares»: rostro + voz), «use_avatar» (pone un avatar guardado en un reel), «character_image» (dibuja con Nano Banana la imagen de un personaje, ≈0.04 USD) y «produce» (empieza a producir en segundo plano; GASTA DINERO, así que solo funciona si la PERSONA ya aprobó el costo en la página Estudio de video: tú no puedes aprobarlo; si responde not_approved dile el costo estimado y que lo apruebe allí).",
            "parameters": {"type": "object", "required": ["action"], "properties": {
                "action": {"type": "string", "enum": ["create", "update", "status", "list", "avatars", "use_avatar", "character_image", "produce"]},
                "avatar_id": {"type": "string", "description": "Un avatar guardado (acción avatars): al crear, el reel empieza con su rostro y su voz; con use_avatar se agrega a un reel existente."},
                "character_id": {"type": "string", "description": "El personaje del reel (character_image; en use_avatar reemplaza a ese personaje en vez de agregar uno)."},
                "characters": {"type": "array", "description": "Al editar: los personajes completos (reemplaza la lista; pasa el id de uno existente para conservar su rostro y su voz). Hasta 4. El rostro (foto) solo lo sube la persona en la página Estudio de video, tú no puedes subirlo.", "items": {"type": "object", "required": ["name"], "properties": {"id": {"type": "string"}, "name": {"type": "string"}, "description": {"type": "string", "description": "Cómo se ve: ropa, estilo, edad aparente."}, "voice_id": {"type": "string"}, "voice_name": {"type": "string"}, "voice_settings": {"type": "object"}}}},
                "project_id": {"type": "string", "description": "El reel (todas las acciones menos create y list)."},
                "title": {"type": "string"}, "brief": {"type": "string", "description": "Idea, público, tono y mensaje."},
                "script": {"type": "string", "description": "Guion completo en prosa breve."},
                "aspect_ratio": {"type": "string", "enum": ["9:16", "16:9"]},
                "resolution": {"type": "string", "enum": ["360p", "720p", "1080p", "4k"]},
                "target_seconds": {"type": "number", "description": "Duración total deseada, 3 a 90 s."},
                "identity_preset": {"type": "string", "description": format!("Al crear: identidad visual según el ánimo del contenido: {}. Por omisión swiss.", preset_help())},
                "identity": {"type": "object", "description": "Al editar: {preset?, bg?, fg?, accent?, heading_font?, body_font?} (colores #RRGGBB; fuentes montserrat|sans|serif)."},
                "narrator_voice_id": {"type": "string", "description": "Al crear: voice_id de ElevenLabs para la voz en off de las escenas sin personaje. Sin él, narra Gemini."},
                "narrator": {"type": "object", "description": "Al editar: {voice_id, voice_name?, voice_settings?: {fx, volume, stability…}}; null la quita.", "properties": {"voice_id": {"type": "string"}, "voice_name": {"type": "string"}, "voice_settings": {"type": "object"}}},
                "style": {"type": "object", "description": "Acabado (gratis): subtitles {preset classic|karaoke|box|pop|minimal, position, size, uppercase, color, highlight}, transition {type, duration}, graphics {enabled, accent, progress_bar}, trim {enabled, lead, tail}, music {enabled, volume, mood}."},
                "scenes": {"type": "array", "description": "Las escenas completas, en orden (reemplaza la lista; pasa el id de una existente para conservar su clip ya generado).", "items": {"type": "object", "required": ["seconds"], "properties": {
                    "id": {"type": "string"},
                    "character_ids": {"type": "array", "items": {"type": "string"}, "description": "Quién sale en la escena (ids de characters, hasta 2; solo clips). Con personaje, él dice el diálogo con sincronía de labios."},
                    "wardrobe": {"type": "string"}, "setting": {"type": "string"},
                    "seconds": {"type": "number", "description": "3 a 15 s."},
                    "source": {"type": "string", "enum": ["clip", "card", "image"], "description": "clip = video de Gemini (cuesta por segundo; movimiento real). card = tarjeta de gráficos dibujada localmente: GRATIS y con el texto exacto (título, cifra, lista, cita, comparación, llamada a la acción). image = imagen de Nano Banana con movimiento de cámara (≈0.04 USD). Alterna: un clip de gancho, tarjetas para datos, imágenes de apoyo."},
                    "prompt": {"type": "string", "description": "Qué se ve (clips e imágenes; el texto que deba salir en una imagen va entre comillas)."},
                    "dialogue": {"type": "string", "description": "La voz en off de la escena, máximo 14 caracteres por segundo; vacío si no habla. Leídas seguidas, las locuciones explican el tema entero (sigue script_guide, que llega al crear el reel). Frases cortas, gancho provocador, una palabra clave en MAYÚSCULAS por frase."},
                    "fx": {"type": "string", "enum": fx::IDS, "description": "Efecto de voz de la escena (gratis)."},
                    "card": {"type": "object", "description": format!("Solo source=card. kind: {}. title = texto principal; sub = apoyo; value = la cifra de «stat» («73 %»); fill 0-100; items hasta 5 (lista); columns dos {{label,text}} (comparación).", CARD_KINDS.join(" | ")), "properties": {
                        "kind": {"type": "string", "enum": CARD_KINDS}, "title": {"type": "string"}, "sub": {"type": "string"}, "value": {"type": "string"}, "fill": {"type": "number"},
                        "items": {"type": "array", "items": {"type": "string"}}, "columns": {"type": "array", "items": {"type": "object", "properties": {"label": {"type": "string"}, "text": {"type": "string"}}}}}},
                    "graphic": {"type": "object", "properties": {"kind": {"type": "string", "enum": GRAPHIC_KINDS}, "text": {"type": "string"}, "sub": {"type": "string"}}},
                }}},
            }},
            "allow_repeated_results": false,
        }),
        guidance: "\nTienes el Estudio de video: con la herramienta video_studio preparas reels (create → update con guion y escenas → status). Planear es gratis; producir gasta dinero y solo empieza cuando la PERSONA aprobó el costo en la página Estudio de video (no puedes aprobarlo). Si la persona ya tiene un avatar guardado para quien sale en el video, míralo con action=avatars y crea el reel con avatar_id: no le pidas la foto otra vez. El rostro solo lo sube la persona. Sin personajes, narra Gemini o la voz de ElevenLabs que elija. Alterna los tipos de escena: clip de Gemini para el gancho, tarjetas de gráficos (gratis, texto exacto) para cifras y listas, imágenes con movimiento de apoyo. Escribe locuciones vivas: frases cortas, un gancho provocador y una palabra clave en MAYÚSCULAS por frase.".into(),
    })
}

/// What the model reads about a project: enough to plan and to tell the person how it is going, nothing invented.
pub(crate) fn summarize(p: &Value) -> Value {
    let cost = project_cost(p);
    let scenes: Vec<Value> = p["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, s)| {
            let text = |k: &str| s[k].as_str().filter(|t| !t.is_empty()).map_or(Value::Null, |t| json!(t));
            json!({
                "n": i + 1, "id": s["id"], "seconds": s["seconds"], "status": s["status"], "source": s["source"], "prompt": s["prompt"],
                "characters": s["character_ids"], "dialogue": text("dialogue"), "setting": text("setting"), "voice_fx": s["fx"],
                "suggested_voice_fx": fx::suggest(s["dialogue"].as_str().unwrap_or_default(), s["prompt"].as_str().unwrap_or_default(), s["setting"].as_str().unwrap_or_default()).map(|x| x.0),
                "card": s["card"], "path": s["path"], "error": s["error"],
            })
        })
        .collect();
    let activity: Vec<Value> = p["activity"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|a| json!({"scene": a["scene"], "kind": a["kind"], "text": a["text"]}))
        .collect();
    json!({
        "project_id": p["id"], "title": p["title"], "status": p["status"], "aspect_ratio": p["aspect_ratio"], "resolution": p["resolution"],
        "target_seconds": p["target_seconds"], "script": if p["script"] == "" { Value::Null } else { p["script"].clone() },
        "narrator": if p["narrator"].is_null() { Value::Null } else { json!({"voice": p["narrator"]["voice_name"].as_str().or(p["narrator"]["voice_id"].as_str()), "voice_fx": p["narrator"]["voice_settings"]["fx"]}) },
        "characters": p["characters"].as_array().into_iter().flatten().map(|c| json!({"id": c["id"], "name": c["name"], "description": c["description"], "face": c["face_path"].as_str().is_some_and(|x| !x.is_empty()), "image": c["image_path"].as_str().is_some_and(|x| !x.is_empty()), "voice": c["voice_name"].as_str().or(c["voice_id"].as_str())})).collect::<Vec<_>>(),
        "scenes": scenes, "identity": p["identity"], "style": p["style"],
        "total_seconds": cost["total_seconds"], "estimated_cost_usd": cost["total_usd"],
        "cost_breakdown": {"clips_usd": cost["estimated_usd"], "scene_images_usd": cost["images_usd"], "music_usd": cost["music_usd"]},
        "spent_usd": p["spent_usd"], "cost_approved": !p["approved_cost_usd"].is_null(), "final_path": p["final_path"], "subtitles": p["subtitles"],
        // The last thing that happened in the production: use it to tell the person how it is going.
        "now": p["phase"]["label"], "recent_activity": activity, "error": p["error"],
    })
}

fn failure(e: StudioError) -> Value {
    let hint = (e.code == "not_approved").then_some("Pídele a la persona que abra la página «Estudio de video», revise el costo y pulse Aprobar. No puedes aprobarlo tú.");
    json!({"ok": false, "error": e.message, "code": e.code, "hint": hint})
}

fn done(p: &Value, next: Option<&str>) -> Value {
    let mut out = summarize(p);
    out["ok"] = json!(true);
    if let Some(n) = next {
        out["next"] = json!(n);
    }
    out
}

/// Runs one call. Never fails the turn: a problem is a result the model reads.
pub(crate) fn execute(app: &Arc<App>, user: &str, args: &Value) -> Value {
    let id = args["project_id"].as_str().unwrap_or_default();
    match args["action"].as_str().unwrap_or_default() {
        "create" => {
            let mut input = args.clone();
            if let Some(preset) = args["identity_preset"].as_str().filter(|p| !p.is_empty()) {
                input["identity"] = json!({"preset": preset});
            }
            if let Some(voice) = args["narrator_voice_id"].as_str().filter(|v| !v.is_empty()) {
                input["narrator"] = json!({"voice_id": voice});
            }
            match create_project(app, user, &input) {
                Ok(p) => {
                    let mut out = done(
                        &p,
                        Some(
                            "Planea la historia con script_guide y después define guion y escenas con action=update.",
                        ),
                    );
                    out["script_guide"] = json!(prompts::SCRIPT_GUIDE);
                    out
                }
                Err(e) => failure(e),
            }
        }
        "update" => {
            let mut patch = args.clone();
            if let Some(o) = patch.as_object_mut() {
                o.remove("action");
                o.remove("project_id");
            }
            match update_project(app, user, id, &patch) {
                Ok(p) => done(&p, None),
                Err(e) => failure(e),
            }
        }
        "status" => match load(app, user, id) {
            Ok((p, _)) => done(&p, None),
            Err(e) => failure(e),
        },
        "list" => {
            json!({"ok": true, "projects": list(app, user).iter().map(|p| json!({"project_id": p["id"], "title": p["title"], "status": p["status"], "scenes": p["scenes"].as_array().map_or(0, Vec::len), "estimated_cost_usd": project_cost(p)["total_usd"], "final_path": p["final_path"]})).collect::<Vec<_>>()})
        }
        "avatars" => {
            let list = characters::list_avatars(app, user);
            json!({"ok": true, "avatars": list.iter().map(|a| json!({"avatar_id": a["id"], "name": a["name"], "description": a["description"], "voice": a["voice_name"], "photo_available": a["available"]})).collect::<Vec<_>>(),
                "hint": if list.is_empty() { "No hay avatares guardados: la persona sube su foto en la página Estudio de video." } else { "Usa avatar_id al crear el reel, o action=use_avatar para ponerlo en uno existente." }})
        }
        "use_avatar" => match characters::apply_avatar(
            app,
            user,
            id,
            args["avatar_id"].as_str().unwrap_or_default(),
            args["character_id"].as_str().filter(|c| !c.is_empty()),
        ) {
            Ok(p) => done(
                &p,
                Some(
                    "El avatar ya es un personaje del reel: ponlo en las escenas con character_ids.",
                ),
            ),
            Err(e) => failure(e),
        },
        "character_image" => match characters::generate_character_image(
            app,
            user,
            id,
            args["character_id"].as_str().unwrap_or_default(),
        ) {
            Ok(p) => done(&p, None),
            Err(e) => failure(e),
        },
        "produce" => match produce::start_production(app, user, id) {
            Ok(p) => done(
                &p,
                Some("Producción en marcha. Revisa cómo va con action=status."),
            ),
            Err(e) => failure(e),
        },
        other => {
            json!({"ok": false, "error": format!("Acción desconocida: «{other}». Usa create, update, status, list, avatars, use_avatar, character_image o produce.")})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (tempfile::TempDir, Arc<App>) {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:1");
        let app = Arc::new(App::open(home.path().to_owned()).unwrap());
        (home, app)
    }

    #[test]
    fn the_tool_is_offered_only_while_the_studio_is_on() {
        let (_h, app) = app();
        assert!(offer(&app).is_none());
        crate::config::store_secret(&app, "provider:gemini:api_key", "k").unwrap();
        let o = offer(&app).unwrap();
        assert_eq!(o.tool["name"], TOOL);
        assert!(
            o.tool["description"]
                .as_str()
                .unwrap()
                .contains("GASTA DINERO")
                && o.guidance.contains("PERSONA aprobó")
        );
        assert_eq!(
            o.tool["parameters"]["properties"]["action"]["enum"],
            json!([
                "create",
                "update",
                "status",
                "list",
                "avatars",
                "use_avatar",
                "character_image",
                "produce"
            ])
        );
    }

    #[test]
    fn the_coordinator_plans_a_reel_and_cannot_approve_or_produce_it() {
        let (_h, app) = app();
        crate::config::store_secret(&app, "provider:gemini:api_key", "k").unwrap();
        let made = execute(
            &app,
            "u1",
            &json!({"action": "create", "title": "Mi reel", "resolution": "360p", "identity_preset": "drift", "narrator_voice_id": "voz1"}),
        );
        assert_eq!(made["ok"], true, "{made}");
        assert_eq!(
            (
                made["identity"]["preset"].as_str(),
                made["narrator"]["voice"].as_str()
            ),
            (Some("drift"), Some("voz1"))
        );
        let id = made["project_id"].as_str().unwrap().to_owned();
        let updated = execute(
            &app,
            "u1",
            &json!({"action": "update", "project_id": id, "script": "Un guion.", "scenes": [
                {"seconds": 5, "prompt": "un paisaje", "dialogue": "Hola"},
                {"seconds": 4, "source": "card", "card": {"kind": "stat", "value": "73 %", "title": "usan IA"}},
            ]}),
        );
        assert_eq!(updated["ok"], true, "{updated}");
        assert_eq!(updated["scenes"].as_array().unwrap().len(), 2);
        assert_eq!(updated["scenes"][0]["suggested_voice_fx"], "studio");
        // 5 s clip at 360p (0.023/s) + music; the card is free
        assert_eq!(updated["estimated_cost_usd"], 0.195);
        assert_eq!(updated["cost_approved"], false);
        // an invalid card is refused with a message the model can act on
        let bad = execute(
            &app,
            "u1",
            &json!({"action": "update", "project_id": id, "scenes": [{"seconds": 4, "source": "card", "card": {"kind": "stat"}}]}),
        );
        assert_eq!(
            (bad["ok"].clone(), bad["code"].as_str()),
            (json!(false), Some("invalid"))
        );
        // producing without the person's approval is refused, with the hint
        let produce = execute(&app, "u1", &json!({"action": "produce", "project_id": id}));
        assert_eq!(
            (produce["ok"].clone(), produce["code"].as_str()),
            (json!(false), Some("not_approved"))
        );
        assert!(
            produce["hint"]
                .as_str()
                .unwrap()
                .contains("No puedes aprobarlo")
        );
        let status = execute(&app, "u1", &json!({"action": "status", "project_id": id}));
        assert_eq!(status["status"], "ready");
        assert_eq!(
            execute(&app, "u1", &json!({"action": "list"}))["projects"][0]["title"],
            "Mi reel"
        );
        // another person's reel is not reachable, and an unknown action explains itself
        assert_eq!(
            execute(&app, "u2", &json!({"action": "status", "project_id": id}))["code"],
            "not_found"
        );
        assert!(
            execute(&app, "u1", &json!({"action": "dance"}))["error"]
                .as_str()
                .unwrap()
                .contains("Acción desconocida")
        );
    }

    #[test]
    fn the_coordinator_works_with_characters_and_saved_avatars() {
        let (_h, app) = app();
        crate::config::store_secret(&app, "provider:gemini:api_key", "k").unwrap();
        let made = execute(
            &app,
            "u1",
            &json!({"action": "create", "title": "Con gente"}),
        );
        let id = made["project_id"].as_str().unwrap().to_owned();
        let upd = execute(
            &app,
            "u1",
            &json!({"action": "update", "project_id": id, "characters": [{"name": "Ana", "description": "chaqueta roja"}]}),
        );
        assert_eq!(upd["ok"], true, "{upd}");
        assert_eq!(upd["characters"][0]["name"], "Ana");
        assert_eq!(upd["characters"][0]["face"], false);
        let cid = upd["characters"][0]["id"].as_str().unwrap().to_owned();
        let with = execute(
            &app,
            "u1",
            &json!({"action": "update", "project_id": id, "characters": [{"id": cid, "name": "Ana"}], "scenes": [{"seconds": 5, "prompt": "Ana saluda", "dialogue": "Hola", "character_ids": [cid]}]}),
        );
        assert_eq!(with["ok"], true, "{with}");
        assert_eq!(with["scenes"][0]["characters"], json!([cid]));
        // there are no saved avatars yet, and an unknown avatar is refused with a message
        let none = execute(&app, "u1", &json!({"action": "avatars"}));
        assert_eq!(none["avatars"].as_array().unwrap().len(), 0);
        let bad = execute(
            &app,
            "u1",
            &json!({"action": "use_avatar", "project_id": id, "avatar_id": "nope"}),
        );
        assert_eq!(bad["code"], "not_found");
    }
}
