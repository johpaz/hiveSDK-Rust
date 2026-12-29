//! Producing the reel: scene by scene (a Gemini clip, a graphics card or a moving picture), the voice of each
//! scene, the music, and the final assembly. It runs in the background while the person watches the activity log,
//! never spends more than the approved cost (plus a small tolerance) and can redo only the voice from the original
//! clip that every scene keeps.
#![allow(clippy::too_many_arguments)]
use super::{
    StudioError, assert_editable, cards, eleven,
    eleven::Word,
    gemini::{self, ApiError, Reference},
    hiveagents, lips, load, media,
    model::*,
    mutate,
};
use crate::config::App;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// The tolerance between the approved estimate and the real cost (tokens vary a little per clip).
const APPROVAL_TOLERANCE: f64 = 1.25;
const MAX_ACTIVITY: usize = 80;
/// From this mean difference (seconds) between the voice and the lips on, the person is told.
const MAX_LIPS_OFF: f64 = 0.12;
const IMAGES_FOLDER: &str = "estudio-videos/imagenes";
const VIDEOS_FOLDER: &str = "estudio-videos/videos";
const MUSIC_FOLDER: &str = "estudio-videos/musica";

static RUNNING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub(crate) fn is_producing(id: &str) -> bool {
    RUNNING
        .lock()
        .ok()
        .and_then(|r| r.as_ref().map(|s| s.contains(id)))
        .unwrap_or(false)
}

fn claim(id: &str) -> bool {
    let mut guard = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(HashSet::new).insert(id.to_owned())
}

fn release(id: &str) {
    if let Some(set) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        set.remove(id);
    }
}

/// Who is producing what: the gateway, the person and the project.
#[derive(Clone)]
struct Job {
    app: Arc<App>,
    user: String,
    id: String,
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn msg(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Job {
    fn project(&self) -> Result<Value, StudioError> {
        load(&self.app, &self.user, &self.id).map(|(p, _)| p)
    }

    fn edit(
        &self,
        f: &dyn Fn(&mut Value) -> Result<(), StudioError>,
    ) -> Result<Value, StudioError> {
        mutate(&self.app, &self.user, &self.id, f)
    }

    /// A step in the project's log (what the person sees live). A project deleted meanwhile is ignored.
    fn note(&self, kind: &str, scene: Option<usize>, label: &str) {
        let now = now_ms();
        let (kind, label) = (kind.to_owned(), label.to_owned());
        let _ = self.edit(&move |d| {
            let log = d["activity"]
                .as_array_mut()
                .map(std::mem::take)
                .unwrap_or_default();
            let mut log = log;
            log.push(json!({"at": now, "scene": scene, "kind": kind, "text": label}));
            if log.len() > MAX_ACTIVITY {
                log.drain(0..log.len() - MAX_ACTIVITY);
            }
            d["activity"] = Value::Array(log);
            // "done" and "warn" do not change what is being done now; "step" does.
            if kind == "step" {
                d["phase"] = json!({"label": label, "scene": scene, "since": now});
            }
            Ok(())
        });
    }

    fn workspace(p: &Value) -> Option<PathBuf> {
        p["workspace"]
            .as_str()
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
    }

    /// Saves a visible file (in the person's folder) and returns `(artifact id, path)`.
    fn save(
        &self,
        p: &Value,
        bytes: &[u8],
        mime: &str,
        kind: &str,
        ext: &str,
        folder: &str,
        label: &str,
    ) -> Result<(String, String), String> {
        let workspace = Self::workspace(p);
        let doc = crate::artifacts::create(
            &self.app,
            bytes,
            mime,
            kind,
            &self.user,
            Some(ext),
            crate::artifacts::Visible {
                workspace: workspace.as_deref(),
                folder,
                label,
            },
        )
        .map_err(msg)?;
        Ok((text(&doc, "id").to_owned(), text(&doc, "path").to_owned()))
    }

    /// A still of the clip, saved hidden, to show it in the app without playing it. Best effort: without it the scene
    /// just has no thumbnail.
    async fn save_poster(&self, clip: &[u8]) -> Option<String> {
        let jpg = super::media::poster_frame(clip).await.ok()?;
        self.save_hidden(&jpg, "image/jpeg", "video_poster", "jpg")
            .ok()
            .map(|(id, _)| id)
    }

    /// Saves a file the person does not need to see (the original clip, kept to redo the voice).
    fn save_hidden(
        &self,
        bytes: &[u8],
        mime: &str,
        kind: &str,
        ext: &str,
    ) -> Result<(String, String), String> {
        let day = chrono::Local::now().format("%Y-%m-%d").to_string();
        let dir = self.app.home.join("artifacts").join(day);
        std::fs::create_dir_all(&dir).map_err(msg)?;
        let id = uuid::Uuid::new_v4().to_string();
        let path = dir.join(format!("{id}.{ext}"));
        std::fs::write(&path, bytes).map_err(msg)?;
        let doc = json!({
            "id": id, "run_id": null, "task_id": null, "user_id": self.user, "kind": kind, "path": path.to_string_lossy(), "mime_type": mime,
            "size": bytes.len(), "sha256": "", "width": null, "height": null, "status": "active", "created_at": now_ms(), "expires_at": null, "expired_at": null,
        });
        self.app
            .db
            .col_put(
                "artifacts",
                &id,
                &doc,
                hivedb_core::PutOptions {
                    expected_version: Some(0),
                },
            )
            .map_err(msg)?;
        Ok((id, path.to_string_lossy().into_owned()))
    }
}

fn read_reference(path: Option<&str>) -> Option<Reference> {
    let path = path.filter(|p| !p.is_empty())?;
    let bytes = std::fs::read(path).ok()?;
    let mime = if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    };
    Some((bytes, mime.to_owned()))
}

fn scene_index(p: &Value, scene_id: &str) -> usize {
    p["scenes"]
        .as_array()
        .and_then(|a| a.iter().position(|s| s["id"] == scene_id))
        .map_or(0, |i| i + 1)
}

fn label(n: usize, total: usize) -> String {
    format!("Escena {n} de {total}")
}

/// What Gemini is asked for a clip. `speak`: the character talks to the camera with synced lips; otherwise any
/// line is a voice-over added later and nobody speaks.
pub(crate) fn scene_prompt(p: &Value, s: &Value, speak: bool) -> String {
    let who: Vec<String> = cast_of(p, s)
        .iter()
        .map(|c| format!("{}: {}", text(c, "name"), text(c, "description")))
        .collect();
    let mut parts = vec![text(s, "prompt").to_owned()];
    if !text(s, "wardrobe").trim().is_empty() {
        parts.push(format!("Wardrobe: {}.", text(s, "wardrobe").trim()));
    }
    if !text(s, "setting").trim().is_empty() {
        parts.push(format!("Set: {}.", text(s, "setting").trim()));
    }
    if !who.is_empty() {
        parts.push(format!(
            "Keep the character(s) exactly as in the reference image(s), same face and look. {}",
            who.join(" ")
        ));
    }
    let line = gemini::strip_audio_tags(text(s, "dialogue"));
    if !line.is_empty() {
        parts.push(if speak {
            let name = speaker_name(p, s);
            format!("ONLY {name}, the person of the reference image, speaks in this shot, facing the camera, with the face and mouth clearly visible during the whole line. If the description above gives the line, or the gesture to the camera, to somebody under another role, age or gender, that somebody IS {name}, with the face of the reference image. Anybody else is a silent extra: mouth closed, in the background or from behind, never talking or turning to the camera. {name} speaks directly to the viewer, in the same language as this line, saying exactly: \"{line}\". Natural lip movements perfectly in sync with the speech, starting to speak within the first half second, with gestures and expression that match the words. No background music, no other voices.")
        } else if !who.is_empty() {
            "No spoken dialogue in this shot: ambient sound and effects only. The character does not speak.".to_owned()
        } else {
            "A voice-over will be added later. In this shot nobody speaks and nobody talks to the camera: ambient sound and natural effects only.".to_owned()
        });
    }
    parts.join("\n")
}

fn speaker_name(p: &Value, s: &Value) -> String {
    speaker_for(p, s)
        .map(|c| text(&c, "name").trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "the main character".to_owned())
}

pub(crate) fn look_prompt(p: &Value, s: &Value, who: &[&Value]) -> String {
    let names = who
        .iter()
        .map(|c| text(c, "name"))
        .collect::<Vec<_>>()
        .join(" and ");
    let aspect = text(p, "aspect_ratio");
    let speaks = if text(s, "dialogue").trim().is_empty() {
        String::new()
    } else {
        let name = speaker_name(p, s);
        format!(
            "\n{name} is the only one who speaks in this scene: place {name} in the foreground, facing the camera, with the whole face visible. If the moment gives the talking, or the look to the camera, to somebody under another role, age or gender, that somebody IS {name}. Anybody else is an extra, from behind or out of focus in the background, and never has the face of the reference."
        )
    };
    format!(
        "Keyframe for a {aspect} video scene. The attached reference image(s) define the exact identity of {names}: keep their face, skin tone, hair, body proportions and visual style EXACTLY as in the reference(s); never alter or beautify the face. Change only what is described here.\n{}{}Moment of the scene: {}{speaks}\nCompose it as the opening frame of the shot, framed for {aspect}.",
        if text(s, "wardrobe").trim().is_empty() {
            String::new()
        } else {
            format!("Wardrobe: {}.\n", text(s, "wardrobe").trim())
        },
        if text(s, "setting").trim().is_empty() {
            String::new()
        } else {
            format!("Set and environment: {}.\n", text(s, "setting").trim())
        },
        text(s, "prompt").trim(),
    )
}

fn api(e: ApiError) -> String {
    e.message
}

// ─── the voice of a scene ────────────────────────────────────────────────────

struct Dressed {
    bytes: Vec<u8>,
    words: Vec<Word>,
}

/// Puts the voice and the times on a clip that has dialogue.
///  · no character and no ElevenLabs narrator: Gemini's text to speech, mixed over the clip;
///  · «narration»: ElevenLabs narrates over a clip where nobody speaks;
///  · «sync»: Gemini spoke the line (lips) and the person's voice, synthesized, is fitted sound by sound to that speech;
///  · «lips»: the person's voice goes whole and HeyGen redoes the mouth of the clip to follow it;
///  · «convert»: ElevenLabs changes Gemini's voice for the person's.
/// If something fails the clip keeps Gemini's voice and the person is told.
async fn dress_clip(
    job: &Job,
    p: &Value,
    scene: &Value,
    clip: Vec<u8>,
    voice_ok: bool,
    n: usize,
    total: usize,
) -> Dressed {
    let tag = label(n, total);
    let dialogue = text(scene, "dialogue");
    let spoken = gemini::strip_audio_tags(dialogue);
    let speaker = speaker_for(p, scene);
    let settings = speaker
        .as_ref()
        .map(|s| normalize_voice_settings(&s["voice_settings"]));
    let no_character = scene["character_ids"].as_array().is_none_or(Vec::is_empty);
    let (mut bytes, mut voice_audio, mut voice_mime) = (clip, None::<Vec<u8>>, "audio/wav");
    let eleven_key = gemini::eleven_key(&job.app);
    let mut gemini_narrated = false;
    let mut words = vec![];

    if speaker.is_none() && !spoken.is_empty() && no_character {
        job.note(
            "step",
            Some(n),
            &format!("{tag} · Generando la voz en off con Gemini…"),
        );
        let result = match gemini::gemini_key(&job.app) {
            Some(key) => gemini::gemini_speech(&key, dialogue, None)
                .await
                .map_err(api),
            None => Err("falta la API key de Gemini".to_owned()),
        };
        match result {
            Ok(wav) => match media::mix_dialogue(&bytes, &wav, 1.0, 1.0).await {
                Ok(mixed) => {
                    bytes = mixed;
                    voice_audio = Some(wav);
                    gemini_narrated = true;
                }
                Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo poner la voz en off de Gemini ({}). La escena queda sin voz ni subtítulos.", cut(&e.0, 140))),
            },
            Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo generar la voz en off con Gemini ({}). La escena queda sin voz ni subtítulos.", cut(&e, 140))),
        }
    }

    let voice_id = speaker
        .as_ref()
        .and_then(|s| s["voice_id"].as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    if let (Some(vid), Some(st), true) = (&voice_id, &settings, voice_ok)
        && st["mode"] == "narration"
        && (hiveagents::is_voice(vid) || eleven_key.is_some())
    {
        job.note(
            "step",
            Some(n),
            &format!(
                "{tag} · Narrando con la voz «{}» ({} {})…",
                speaker
                    .as_ref()
                    .and_then(|s| s["voice_name"].as_str())
                    .unwrap_or("del personaje"),
                if hiveagents::is_voice(vid) {
                    "HiveAgents"
                } else {
                    "ElevenLabs"
                },
                if hiveagents::is_voice(vid) {
                    ""
                } else {
                    text(st, "model_id")
                }
            ),
        );
        match hiveagents::speak_timed(&job.app, eleven_key.as_deref(), vid, dialogue, st).await {
            Ok((line, timed)) => match media::mix_dialogue(&bytes, &line, st["volume"].as_f64().unwrap_or(1.0), st["ambient_volume"].as_f64().unwrap_or(0.3)).await {
                Ok(mixed) => {
                    words = media::words_on_clip(&bytes, &line, &timed).await;
                    bytes = mixed;
                    voice_audio = Some(line);
                    voice_mime = if hiveagents::is_voice(vid) { "audio/wav" } else { "audio/mpeg" };
                }
                Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo poner tu voz en el clip ({}). Se conserva el clip sin ella.", cut(&e.0, 140))),
            },
            Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo generar tu voz ({}). Se conserva el clip sin ella.", cut(&e.message, 140))),
        }
    } else if !gemini_narrated {
        // Gemini's speech is the starting point: it gives the lips and the timing.
        voice_audio = media::extract_audio(&bytes).await.ok();
        let who = speaker
            .as_ref()
            .and_then(|s| s["voice_name"].as_str())
            .unwrap_or("la del personaje")
            .to_owned();
        match (&voice_id, &settings, voice_ok, &eleven_key, &voice_audio) {
            (Some(vid), Some(st), true, Some(key), Some(gem_audio))
                if st["mode"] == "convert" && !hiveagents::is_voice(vid) =>
            {
                job.note("step", Some(n), &format!("{tag} · Cambiando la voz de Gemini por «{who}» (ElevenLabs, cambio de voz)…"));
                match eleven::convert(key, vid, gem_audio, st).await {
                    Ok(conv) => match media::replace_audio(&bytes, &conv, st["volume"].as_f64().unwrap_or(1.0)).await {
                        Ok(swapped) => {
                            bytes = swapped;
                            voice_audio = Some(conv);
                            voice_mime = "audio/mpeg";
                        }
                        Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo cambiar la voz ({}). Se conserva la voz de Gemini en esta escena.", cut(&e.0, 140))),
                    },
                    Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo cambiar la voz ({}). Se conserva la voz de Gemini en esta escena.", cut(&e.message, 140))),
                }
            }
            (Some(vid), Some(st), true, key, Some(gem_audio))
                if st["mode"] != "convert"
                    && if hiveagents::is_voice(vid) {
                        st["mode"] == "lips"
                    } else {
                        key.is_some()
                    } =>
            {
                match own_voice(job, &bytes, gem_audio, key.as_deref(), vid, &who, scene, st, n, &tag).await {
                    Ok(dressed) => return dressed,
                    Err(e) => job.note("warn", Some(n), &format!("{tag} · No se pudo poner tu voz ({}). Se conserva la voz de Gemini en esta escena.", cut(&e, 140))),
                }
            }
            (Some(_), _, false, _, _) | (Some(_), Some(_), _, None, _) => {
                job.note(
                    "warn",
                    Some(n),
                    &format!("{tag} · ElevenLabs no está conectado: se usa la voz de Gemini."),
                );
            }
            _ => {}
        }
    }

    // When each word is said, for the subtitles, if the voice did not come with it: forced alignment, else the detection
    // of the speech.
    if let Some(audio) = &voice_audio
        && words.is_empty()
        && !spoken.is_empty()
    {
        job.note(
            "step",
            Some(n),
            &format!("{tag} · Calculando cuándo se dice cada palabra para los subtítulos…"),
        );
        words = match &eleven_key {
            Some(key) => eleven::align(key, audio, voice_mime, &spoken).await.ok(),
            None => None,
        }
        .unwrap_or_default();
        if words.is_empty() {
            words = match media::speech_span(audio).await {
                Ok((a, b, _)) => media::spread_words(&spoken, a, b),
                Err(_) => vec![],
            };
        }
    }
    Dressed { bytes, words }
}

/// The person's voice, generated once, on a clip where Gemini speaks. «lips»: it stays whole and the mouth is redone; if
/// that is not possible, or in «sync», it is fitted sound by sound to the lips the clip already has (by phrases if the two
/// audios cannot be matched).
async fn own_voice(
    job: &Job,
    clip: &[u8],
    gem_audio: &[u8],
    key: Option<&str>,
    voice: &str,
    who: &str,
    scene: &Value,
    st: &Value,
    n: usize,
    tag: &str,
) -> Result<Dressed, String> {
    let dialogue = text(scene, "dialogue");
    let spoken = gemini::strip_audio_tags(dialogue);
    let gain = st["volume"].as_f64().unwrap_or(1.0);
    let whole = st["mode"] == "lips";
    let total = match media::seconds_of(clip).await {
        s if s > 0.0 => s,
        _ => scene["seconds"].as_f64().unwrap_or(5.0),
    };
    job.note(
        "step",
        Some(n),
        &format!("{tag} · Generando la voz «{who}»…"),
    );
    let (voice_audio, timed) = hiveagents::speak_timed(&job.app, key, voice, dialogue, st)
        .await
        .map_err(api)?;
    let mime = if hiveagents::is_voice(voice) {
        "audio/wav"
    } else {
        "audio/mpeg"
    };
    let own = if timed.is_empty() {
        words_of(job, (n, tag), key, &voice_audio, mime, &spoken).await?
    } else {
        timed
    };
    if whole {
        job.note("step", Some(n), &format!("{tag} · HeyGen está moviendo los labios para seguir tu voz completa… (puede tardar unos minutos)"));
        let attempt: Result<Dressed, media::MediaError> = async {
            let start = media::speech_span(gem_audio)
                .await
                .map_or(0.2, |(a, _, _)| a);
            let (line, words) = media::lay_whole(&voice_audio, &own, start, total).await?;
            // The price of the clip plus two seconds of margin for the rounding of its length.
            let max = (total.ceil() as u64 + 2) * LIPS_CREDITS_PER_SECOND;
            let mouth = lips::redo_mouth(clip, &line, max).await?;
            // The voice that is heard is the original one, not the copy that comes back in the clip.
            let bytes = media::replace_audio(&mouth, &line, gain).await?;
            Ok(Dressed { bytes, words })
        }
        .await;
        match attempt {
            Ok(dressed) => return Ok(dressed),
            Err(e) => job.note("warn", Some(n), &format!("{tag} · HeyGen no pudo rehacer los labios ({}). Tu voz se ajusta a los labios del clip.", cut(&e.0, 200))),
        }
    }
    job.note(
        "step",
        Some(n),
        &format!("{tag} · Ajustando tu voz a los labios, sonido por sonido…"),
    );
    let (line, words) = match media::follow_lips(&voice_audio, gem_audio, &own, total).await {
        Ok((line, words, off)) => {
            if off > MAX_LIPS_OFF {
                job.note("warn", Some(n), &format!("{tag} · Tu voz va a otro ritmo que los labios y queda a {off:.1} s de ellos de media. Rehaz la voz o acorta el diálogo de esta escena."));
            }
            (line, words)
        }
        Err(e) => {
            job.note("warn", Some(n), &format!("{tag} · No se pudo seguir los labios sonido por sonido ({}). Tu voz se ajusta por frases: revisa cómo queda.", cut(&e.0, 140)));
            let target = words_of(job, (n, tag), key, gem_audio, "audio/wav", &spoken).await?;
            media::warp_to_timing(&voice_audio, &own, &target, total)
                .await
                .map_err(|e| e.0)?
        }
    };
    let bytes = media::replace_audio(clip, &line, gain)
        .await
        .map_err(|e| e.0)?;
    Ok(Dressed { bytes, words })
}

/// When each word of an audio is said: forced alignment, else spread over the stretch with speech. An estimate is
/// said in the log: the voice then follows the lips less closely, and the cause (a key without permission) can be fixed.
async fn words_of(
    job: &Job,
    (n, tag): (usize, &str),
    key: Option<&str>,
    audio: &[u8],
    mime: &str,
    spoken: &str,
) -> Result<Vec<Word>, String> {
    if let Some(k) = key {
        match eleven::align(k, audio, mime, spoken).await {
            Ok(words) if !words.is_empty() => return Ok(words),
            Ok(_) => {}
            Err(e) => {
                let why = if e.code == "auth" {
                    "la clave guardada no tiene ese permiso: actívale «Forced Alignment» en elevenlabs.io → Developers → API Keys".to_owned()
                } else {
                    cut(&e.message, 160)
                };
                job.note("warn", Some(n), &format!("{tag} · ElevenLabs no pudo medir cuándo se dice cada palabra ({why}). Los tiempos son aproximados."));
            }
        }
    }
    let wav = media::extract_audio(audio).await.map_err(|e| e.0)?;
    let (a, b, _) = media::speech_span(&wav).await.map_err(|e| e.0)?;
    Ok(media::spread_words(spoken, a, b))
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn words_json(words: &[Word]) -> Value {
    Value::Array(words.iter().map(Word::to_json).collect())
}

fn words_from(v: &Value) -> Vec<Word> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Word::from_json)
        .collect()
}

// ─── look (the picture of a scene) ───────────────────────────────────────────

/// The reference image of a scene: the look made for it, made now if it is missing or stale. Returns `(look path, generated now)`.
async fn ensure_look(job: &Job, scene_id: &str) -> Result<(Option<String>, bool), String> {
    let p = job.project().map_err(|e| e.message)?;
    let scene = p["scenes"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"] == scene_id))
        .cloned()
        .ok_or("la escena ya no existe")?;
    if !scene_needs_look(&p, &scene) {
        return Ok((None, false));
    }
    let key_now = look_key_for(&p, &scene);
    if scene["look_path"].as_str().is_some_and(|x| !x.is_empty()) && scene["look_key"] == key_now {
        return Ok((scene["look_path"].as_str().map(str::to_owned), false));
    }
    let who = identity_of(&p, &scene);
    let refs: Vec<Reference> = who
        .iter()
        .take(4)
        .filter_map(|c| read_reference(identity_path(c)))
        .collect();
    if refs.is_empty() {
        return Ok((None, false));
    }
    let key = gemini::gemini_key(&job.app).ok_or("Falta la API key del provider Gemini.")?;
    let aspect = text(&p, "aspect_ratio").to_owned();
    let (bytes, mime) =
        gemini::generate_image(&key, &look_prompt(&p, &scene, &who), &aspect, &refs)
            .await
            .map_err(api)?;
    let n = scene_index(&p, scene_id);
    let ext = if mime == "image/jpeg" {
        "jpg"
    } else if mime == "image/webp" {
        "webp"
    } else {
        "png"
    };
    let (art_id, path) = job.save(
        &p,
        &bytes,
        &mime,
        "generated_image",
        ext,
        IMAGES_FOLDER,
        &format!("{} escena {n} look", text(&p, "title")),
    )?;
    let sid = scene_id.to_owned();
    job.edit(&move |d| {
        if let Some(s) = d["scenes"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|s| s["id"] == sid))
        {
            s["look_artifact_id"] = json!(art_id);
            s["look_path"] = json!(path);
            s["look_key"] = json!(key_now);
        }
        d["spent_usd"] = json!(round4(
            d["spent_usd"].as_f64().unwrap_or(0.0) + IMAGE_COST_ESTIMATE_USD
        ));
        Ok(())
    })
    .map_err(|e| e.message)?;
    let fresh = job.project().map_err(|e| e.message)?;
    let look = fresh["scenes"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"] == scene_id))
        .and_then(|s| s["look_path"].as_str().map(str::to_owned));
    Ok((look, true))
}

// ─── music ───────────────────────────────────────────────────────────────────

/// Composes the background music if the reel asks for it and has none yet (or `force`). If it fails the reel is
/// still delivered, without music.
async fn ensure_music(job: &Job, force: bool) {
    let Ok(p) = job.project() else { return };
    let existing = p["music"]["path"]
        .as_str()
        .is_some_and(|x| Path::new(x).exists());
    if p["style"]["music"]["enabled"] != true || (!p["music"].is_null() && !force && existing) {
        return;
    }
    let secs: f64 = p["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["seconds"].as_f64())
        .sum();
    let prompt = gemini::music_prompt(
        text(&p, "title"),
        text(&p, "brief"),
        text(&p["style"]["music"], "mood"),
        secs,
    );
    job.note(
        "step",
        None,
        "Componiendo la música de fondo (suave, instrumental, según el tema del reel)…",
    );
    let result: Result<(f64, String, String), String> = async {
        let key = gemini::gemini_key(&job.app).ok_or("falta la API key de Gemini")?;
        let m = gemini::generate_music(&key, &prompt).await.map_err(api)?;
        let (art_id, path) = job.save(
            &p,
            &m.bytes,
            &m.mime,
            "generated_audio",
            "mp3",
            MUSIC_FOLDER,
            &format!("{} música", text(&p, "title")),
        )?;
        let (cost, prompt2) = (m.cost_usd, prompt.clone());
        job.edit(&move |d| {
            d["music"] =
                json!({"artifact_id": art_id, "path": path, "prompt": prompt2, "cost_usd": cost});
            d["spent_usd"] = json!(round4(d["spent_usd"].as_f64().unwrap_or(0.0) + cost));
            Ok(())
        })
        .map_err(|e| e.message)?;
        Ok((m.cost_usd, String::new(), String::new()))
    }
    .await;
    match result {
        Ok((cost, _, _)) => job.note(
            "done",
            None,
            &format!("Música de fondo lista ({cost:.2} USD)."),
        ),
        Err(e) => job.note(
            "warn",
            None,
            &format!(
                "No se pudo componer la música de fondo ({}). El reel se entrega sin ella.",
                cut(&e, 140)
            ),
        ),
    }
}

// ─── assembly ────────────────────────────────────────────────────────────────

struct Assembled {
    bytes: Option<Vec<u8>>,
    parts: Vec<String>,
    warnings: Vec<String>,
}

fn join_list(parts: &[String]) -> String {
    match parts.len() {
        0 => String::new(),
        1 => parts[0].clone(),
        n => format!("{} y {}", parts[..n - 1].join(", "), parts[n - 1]),
    }
}

/// Joins the clips in the order of the scenes, trims the dead air, burns subtitles and graphics and builds the audio.
/// With real clips the video is joined WITHOUT audio and the sound is built once at the end from the original clips
/// (the master track). If that fails the older method is used (the audio travels with every clip) and the person is told.
async fn assemble_reel(p: &Value) -> Result<Assembled, String> {
    let scenes: Vec<&Value> = p["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["path"].as_str().is_some_and(|x| !x.is_empty()))
        .collect();
    let mut real = !scenes.is_empty();
    for s in &scenes {
        if media::probe_audio(Path::new(text(s, "path")))
            .await
            .is_none()
        {
            real = false;
        }
    }
    if !real {
        return assemble_in(p, false).await;
    }
    match assemble_in(p, true).await {
        Ok(a) => Ok(a),
        Err(e) if e.starts_with("MASTER:") => {
            let mut legacy = assemble_in(p, false).await?;
            legacy.warnings.insert(
                0,
                format!(
                    "No se pudo armar el audio final de una vez ({}). Se usó el método anterior.",
                    cut(e.trim_start_matches("MASTER:"), 120)
                ),
            );
            Ok(legacy)
        }
        Err(e) => Err(e),
    }
}

async fn assemble_in(p: &Value, master: bool) -> Result<Assembled, String> {
    let scenes: Vec<Value> = p["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["path"].as_str().is_some_and(|x| !x.is_empty()))
        .cloned()
        .collect();
    let src: Vec<PathBuf> = scenes
        .iter()
        .map(|s| PathBuf::from(text(s, "path")))
        .collect();
    let mut paths = src.clone();
    let mut win_from = vec![0.0_f64; scenes.len()];
    let mut durs = vec![];
    for (s, path) in scenes.iter().zip(&paths) {
        let d = media::duration_of(path).await;
        durs.push(if d > 0.0 {
            d
        } else {
            s["seconds"].as_f64().unwrap_or(5.0)
        });
    }
    let mut captions: Vec<Vec<Word>> = scenes.iter().map(|s| words_from(&s["captions"])).collect();
    let st = &p["style"];
    let (mut warnings, mut parts) = (vec![], vec![]);
    let scratch = media::Scratch::new("assemble").map_err(|e| e.0)?;
    // Trim the dead air: each spoken scene is cut to its stretch with voice. Copies are used: saved clips are not touched.
    let mut saved = 0.0;
    for i in 0..scenes.len() {
        let Some((start, end)) = media::trim_window(
            &captions[i],
            durs[i],
            st["trim"]["enabled"] == true,
            st["trim"]["lead"].as_f64().unwrap_or(0.2),
            st["trim"]["tail"].as_f64().unwrap_or(0.35),
        ) else {
            continue;
        };
        let out = scratch.path(&format!("trim-{i}.mp4"));
        match media::trim_clip_file(&paths[i], &out, start, end, !master).await {
            Ok(()) => {
                win_from[i] = start;
                for w in &mut captions[i] {
                    w.start = (w.start - start).max(0.0);
                    w.end = (w.end - start).max(w.start);
                }
                saved += durs[i] - (end - start);
                paths[i] = out;
                durs[i] = end - start;
            }
            Err(e) => warnings.push(format!(
                "No se pudo recortar el silencio de la escena {} ({}). Se deja completa.",
                scene_index(p, text(&scenes[i], "id")),
                cut(&e.0, 100)
            )),
        }
    }
    if saved >= 0.3 {
        parts.push(format!("{saved:.1} s de silencio recortados"));
    }
    let music_path = (st["music"]["enabled"] == true)
        .then(|| {
            p["music"]["path"]
                .as_str()
                .filter(|x| Path::new(x).exists())
                .map(PathBuf::from)
        })
        .flatten();
    let wants_subs = p["subtitles"] == true && captions.iter().any(|c| !c.is_empty());
    let wants_graphics = st["graphics"]["enabled"] == true
        && (scenes.iter().any(|s| s["graphic"]["kind"] != "none")
            || st["graphics"]["progress_bar"] == true);
    let overlay = wants_subs || wants_graphics;
    let (t_type, t_dur) = (
        text(&st["transition"], "type"),
        st["transition"]["duration"].as_f64().unwrap_or(0.4),
    );
    let mut overlap = media::effective_transition(t_type, t_dur, &durs);
    if paths.len() == 1 && !overlay && saved < 0.3 && music_path.is_none() {
        return Ok(Assembled {
            bytes: None,
            parts: vec![],
            warnings,
        });
    }

    let mut reel = if overlap > 0.0 {
        match media::join_with_transitions(&paths, &durs, t_type, t_dur, !master).await {
            Ok(r) => {
                parts.push("transiciones".into());
                r
            }
            Err(e) => {
                warnings.push(format!("No se pudieron aplicar las transiciones ({}). Las escenas se unen con corte directo.", cut(&e.0, 120)));
                overlap = 0.0;
                media::concat_clips(&paths, master).await.map_err(|e| e.0)?
            }
        }
    } else if paths.len() == 1 {
        std::fs::read(&paths[0]).map_err(msg)?
    } else {
        media::concat_clips(&paths, master).await.map_err(|e| e.0)?
    };
    let starts = media::scene_starts(&durs, overlap);
    let total = durs.iter().sum::<f64>() - (durs.len().saturating_sub(1)) as f64 * overlap;

    if overlay {
        let spec = media::OverlaySpec {
            total,
            subtitles: wants_subs.then(|| st["subtitles"].clone()),
            graphics: st["graphics"].clone(),
            scenes: scenes
                .iter()
                .enumerate()
                .map(|(i, s)| media::OverlayScene {
                    start: starts[i],
                    duration: durs[i],
                    words: if wants_subs {
                        captions[i].clone()
                    } else {
                        vec![]
                    },
                    graphic: s["graphic"].clone(),
                })
                .collect(),
        };
        match media::burn_overlays(&reel, &spec).await {
            Ok(r) => {
                reel = r;
                if wants_subs {
                    parts.insert(0, "subtítulos".into());
                }
                if wants_graphics {
                    parts.insert(usize::from(wants_subs), "gráficos".into());
                }
            }
            Err(e) => warnings.push(format!("No se pudieron grabar los subtítulos y gráficos ({}). El reel se entrega sin ellos.", cut(&e.0, 120))),
        }
    }

    if master {
        // The sound is built once, from the original clips, and joined to the video without re-encoding.
        let mut master_scenes = vec![];
        for (i, s) in scenes.iter().enumerate() {
            let (has_audio, channels) = media::probe_audio(&src[i]).await.unwrap_or((false, 2));
            let fx_id = fx_for(p, s);
            let fx = fx_filter_for(&fx_id, &src[i], win_from[i]).await;
            master_scenes.push(media::MasterScene {
                path: src[i].clone(),
                start: starts[i],
                duration: durs[i],
                from: win_from[i],
                has_audio,
                channels,
                fx,
            });
        }
        let spec = media::MasterSpec {
            total,
            overlap,
            scenes: master_scenes,
            music: music_path
                .clone()
                .map(|m| (m, st["music"]["volume"].as_f64().unwrap_or(0.14))),
        };
        let audio = media::build_master_audio(&spec)
            .await
            .map_err(|e| format!("MASTER:{}", e.0))?;
        let muxed = media::mux_audio(&reel, &audio)
            .await
            .map_err(|e| format!("MASTER:{}", e.0))?;
        if music_path.is_some() {
            parts.push("música de fondo".into());
        }
        return Ok(Assembled {
            bytes: Some(muxed),
            parts,
            warnings,
        });
    }
    let Some(music) = music_path else {
        return Ok(Assembled {
            bytes: Some(reel),
            parts,
            warnings,
        });
    };
    match media::mix_background_music(
        &reel,
        &music,
        st["music"]["volume"].as_f64().unwrap_or(0.14),
        total,
    )
    .await
    {
        Ok(mixed) => {
            parts.push("música de fondo".into());
            Ok(Assembled {
                bytes: Some(mixed),
                parts,
                warnings,
            })
        }
        Err(e) => {
            warnings.push(format!(
                "No se pudo mezclar la música de fondo ({}). El reel se entrega sin ella.",
                cut(&e.0, 120)
            ));
            Ok(Assembled {
                bytes: Some(reel),
                parts,
                warnings,
            })
        }
    }
}

/// The filter of an effect for one scene: the studio microphone adapts to the tone of THAT voice; the rest are fixed.
async fn fx_filter_for(id: &str, path: &Path, from: f64) -> String {
    if id == "studio"
        && let Some(tone) = measure_tone(path, from).await
    {
        return super::fx::studio_filter_for(&tone);
    }
    super::fx::filter(id).to_owned()
}

/// Mean level (dB) of the voice in three zones: body (200–500 Hz), clarity (2–4 kHz) and air (5–9 kHz).
async fn measure_tone(path: &Path, from: f64) -> Option<super::fx::Tone> {
    async fn level(path: &Path, from: f64, lo: u32, hi: u32) -> Option<f64> {
        let out = tokio::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-ss", &from.to_string(), "-i"])
            .arg(path)
            .args(["-vn", "-af", &format!("highpass=f={lo}:p=2,lowpass=f={hi}:p=2,silenceremove=stop_periods=-1:stop_threshold=-50dB:stop_duration=0.1,volumedetect"), "-f", "null", "-"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .ok()?;
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        err.split("mean_volume: ")
            .nth(1)?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }
    let (low, pres, air) = tokio::join!(
        level(path, from, 200, 500),
        level(path, from, 2000, 4000),
        level(path, from, 5000, 9000)
    );
    Some(super::fx::Tone {
        low: low?,
        pres: pres?,
        air: air?,
    })
}

/// Joins the clips (with transition, subtitles and graphics), saves the reel and leaves the project «done».
async fn finalize_reel(job: &Job) -> Result<(), String> {
    let p = job.project().map_err(|e| e.message)?;
    let total = p["scenes"].as_array().map_or(0, Vec::len);
    let has_subs = p["subtitles"] == true
        && p["scenes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s["captions"].as_array().is_some_and(|c| !c.is_empty()));
    let has_graphics = p["style"]["graphics"]["enabled"] == true
        && (p["style"]["graphics"]["progress_bar"] == true
            || p["scenes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|s| s["graphic"]["kind"] != "none"));
    let extras: Vec<String> = [
        (has_subs, "subtítulos"),
        (has_graphics, "gráficos"),
        (p["style"]["transition"]["type"] != "none", "transiciones"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| n.to_owned())
    .collect();
    job.note(
        "step",
        None,
        &if extras.is_empty() {
            format!("Uniendo {total} clips en el reel…")
        } else {
            format!("Uniendo {total} clips con {}…", join_list(&extras))
        },
    );
    let assembled = assemble_reel(&p).await?;
    for w in &assembled.warnings {
        job.note("warn", None, w);
    }
    let (final_id, final_path) = match &assembled.bytes {
        None => {
            let first = &p["scenes"][0];
            (
                text(first, "artifact_id").to_owned(),
                text(first, "path").to_owned(),
            )
        }
        Some(bytes) => job.save(
            &p,
            bytes,
            "video/mp4",
            "generated_video",
            "mp4",
            VIDEOS_FOLDER,
            &format!("{} reel", text(&p, "title")),
        )?,
    };
    let (fid, fpath) = (final_id, final_path);
    let done = job
        .edit(&move |d| {
            d["status"] = json!("done");
            d["final_artifact_id"] = json!(fid);
            d["final_path"] = json!(fpath);
            d["approved_cost_usd"] = Value::Null;
            d["approved_at"] = Value::Null;
            d["error"] = Value::Null;
            d["phase"] = Value::Null;
            Ok(())
        })
        .map_err(|e| e.message)?;
    let with = if assembled.parts.is_empty() {
        String::new()
    } else {
        format!(" con {}", join_list(&assembled.parts))
    };
    job.note(
        "done",
        None,
        &format!(
            "Reel terminado{with}. Gastado en total: {:.2} USD.",
            done["spent_usd"].as_f64().unwrap_or(0.0)
        ),
    );
    Ok(())
}

// ─── the production ──────────────────────────────────────────────────────────

fn fail_project(job: &Job, what: &str, message: &str, revoke: bool) {
    let m = message.to_owned();
    let _ = job.edit(&move |d| {
        d["status"] = json!("failed");
        d["error"] = json!(m);
        d["phase"] = Value::Null;
        // To try again the cost of what is left must be approved again.
        if revoke {
            d["approved_cost_usd"] = Value::Null;
            d["approved_at"] = Value::Null;
        }
        Ok(())
    });
    job.note("error", None, &format!("{what}: {}", cut(message, 200)));
}

async fn run_production(job: Job) {
    if let Err(message) = produce_scenes(&job).await {
        fail_project(&job, "La producción se detuvo", &message, true);
    }
    release(&job.id);
}

async fn produce_scenes(job: &Job) -> Result<(), String> {
    let mut p = job.project().map_err(|e| e.message)?;
    let approved = p["approved_cost_usd"].as_f64().unwrap_or(0.0);
    let budget = approved * APPROVAL_TOLERANCE;
    let mut spent = 0.0;
    let total = p["scenes"].as_array().map_or(0, Vec::len);
    let voice_ok = gemini::eleven_key(&job.app).is_some() || hiveagents::key(&job.app).is_some();
    let pending = p["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["status"] != "done")
        .count();
    if pending > 0 {
        job.note("step", None, &format!("Empiezo a producir {pending} de {total} escenas. Cada clip de Gemini tarda de 30 s a 2 min."));
    }
    let scene_ids: Vec<String> = p["scenes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["status"] != "done")
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect();
    for scene_id in scene_ids {
        let scene = p["scenes"]
            .as_array()
            .and_then(|a| a.iter().find(|s| s["id"] == scene_id))
            .cloned()
            .ok_or("una escena desapareció")?;
        let n = scene_index(&p, &scene_id);
        let tag = label(n, total);
        // Hard cap: what was approved plus a small tolerance for the variation of tokens.
        let estimate = scene_cost_usd(&p, &scene)
            + if scene["source"] == "clip"
                && scene_needs_look(&p, &scene)
                && scene["look_key"] != look_key_for(&p, &scene)
            {
                IMAGE_COST_ESTIMATE_USD
            } else {
                0.0
            };
        if spent + estimate > budget {
            return Err(format!(
                "Se alcanzó el costo aprobado ({approved:.2} USD). Revisa el proyecto y vuelve a aprobar."
            ));
        }
        let sid = scene_id.clone();
        job.edit(&move |d| {
            if let Some(s) = d["scenes"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|s| s["id"] == sid))
            {
                s["status"] = json!("generating");
                s["error"] = Value::Null;
            }
            Ok(())
        })
        .map_err(|e| e.message)?;
        match produce_scene(job, &p, &scene, n, total, voice_ok, &mut spent).await {
            Ok(()) => job.note("done", Some(n), &format!("{tag} · Lista.")),
            Err(message) => {
                let (sid, m) = (scene_id.clone(), message.clone());
                let _ = job.edit(&move |d| {
                    if let Some(s) = d["scenes"]
                        .as_array_mut()
                        .and_then(|a| a.iter_mut().find(|s| s["id"] == sid))
                    {
                        s["status"] = json!("failed");
                        s["error"] = json!(m);
                    }
                    Ok(())
                });
                job.note(
                    "error",
                    Some(n),
                    &format!("{tag} · Falló: {}", cut(&message, 200)),
                );
                return Err(message);
            }
        }
        p = job.project().map_err(|e| e.message)?;
    }
    ensure_music(job, false).await;
    finalize_reel(job).await
}

async fn produce_scene(
    job: &Job,
    p: &Value,
    scene: &Value,
    n: usize,
    total: usize,
    voice_ok: bool,
    spent: &mut f64,
) -> Result<(), String> {
    let tag = label(n, total);
    let scene_id = text(scene, "id").to_owned();
    let source = text(scene, "source");
    let seconds = scene["seconds"].as_f64().unwrap_or(5.0);
    let (aspect, resolution) = (text(p, "aspect_ratio"), text(p, "resolution"));
    let has_dialogue = !text(scene, "dialogue").trim().is_empty();
    let speaker = if has_dialogue {
        speaker_for(p, scene)
    } else {
        None
    };
    let gem_key = || {
        gemini::gemini_key(&job.app)
            .ok_or_else(|| "Falta la API key del provider Gemini.".to_owned())
    };

    let (mut clip, mime, interaction_id, cost): (Vec<u8>, String, Option<String>, f64) =
        match source {
            "card" => {
                // A graphics card is drawn here with the identity of the reel. It costs nothing and the text comes out exact.
                job.note(
                    "step",
                    Some(n),
                    &format!("{tag} · Dibujando la tarjeta de gráficos (sin costo)…"),
                );
                let bytes =
                    cards::render_card(&scene["card"], &p["identity"], aspect, seconds, resolution)
                        .await
                        .map_err(|e| e.0)?;
                job.note("done", Some(n), &format!("{tag} · Tarjeta lista."));
                (bytes, "video/mp4".into(), None, 0.0)
            }
            "image" => {
                job.note("step", Some(n), &format!("{tag} · Creando la imagen de la escena (Nano Banana) y dándole movimiento de cámara…"));
                let prompt =
                    cards::image_scene_prompt(text(scene, "prompt"), &p["identity"], aspect);
                let (img, _) = gemini::generate_image(&gem_key()?, &prompt, aspect, &[])
                    .await
                    .map_err(api)?;
                let bytes = cards::animate_still(
                    &img,
                    aspect,
                    seconds,
                    resolution,
                    cards::motion_for(n - 1),
                )
                .await
                .map_err(|e| e.0)?;
                *spent += IMAGE_COST_ESTIMATE_USD;
                job.note(
                    "done",
                    Some(n),
                    &format!("{tag} · Imagen lista ({IMAGE_COST_ESTIMATE_USD:.2} USD)."),
                );
                (bytes, "video/mp4".into(), None, IMAGE_COST_ESTIMATE_USD)
            }
            _ => {
                // First the scene image: reference face + the wardrobe and setting the Director decided.
                if scene_needs_look(p, scene) && scene["look_key"] != look_key_for(p, scene) {
                    job.note("step", Some(n), &format!("{tag} · Creando la imagen de la escena: tu rostro con el vestuario y la escenografía elegidos (Nano Banana)…"));
                }
                let (look_path, generated) = ensure_look(job, &scene_id).await?;
                if generated {
                    *spent += IMAGE_COST_ESTIMATE_USD;
                    job.note(
                        "done",
                        Some(n),
                        &format!("{tag} · Imagen de la escena lista."),
                    );
                }
                let refs: Vec<Reference> = match read_reference(look_path.as_deref()) {
                    Some(r) => vec![r],
                    None => cast_of(p, scene)
                        .into_iter()
                        .filter_map(|c| read_reference(identity_path(c)))
                        .collect(),
                };
                // With an ElevenLabs voice in narration mode the character does not speak; otherwise it speaks and moves its lips.
                // A scene WITHOUT a character never has anybody talking to the camera: its line is a voice-over.
                let narration = speaker.as_ref().is_some_and(|s| {
                    s["voice_id"].as_str().is_some_and(|v| !v.is_empty())
                        && voice_ok
                        && s["voice_settings"]["mode"] == "narration"
                });
                let speak =
                    !(scene["character_ids"].as_array().is_none_or(Vec::is_empty) || narration);
                job.note("step", Some(n), &format!("{tag} · Gemini está grabando el clip de {seconds:.0} s{}… (puede tardar hasta un par de minutos)", if has_dialogue && speak { " con el personaje hablando" } else { "" }));
                let made = gemini::generate_clip(
                    &gem_key()?,
                    &gemini::ClipRequest {
                        prompt: &scene_prompt(p, scene, speak),
                        aspect,
                        resolution,
                        seconds: seconds as i64,
                        references: &refs,
                    },
                )
                .await
                .map_err(api)?;
                *spent += made.cost_usd;
                job.note(
                    "done",
                    Some(n),
                    &format!(
                        "{tag} · Clip grabado ({seconds:.0} s, {:.3} USD).",
                        made.cost_usd
                    ),
                );
                (made.bytes, made.mime, made.interaction_id, made.cost_usd)
            }
        };

    let mut words = vec![];
    let mut raw: Option<(String, String)> = None;
    if has_dialogue {
        // The original clip (with Gemini's voice) is kept apart: that way the voice can be redone without paying for the video again.
        raw = Some(job.save_hidden(&clip, &mime, "generated_video_raw", "mp4")?);
        let dressed = dress_clip(job, p, scene, clip, voice_ok, n, total).await;
        clip = dressed.bytes;
        words = dressed.words;
    }
    let poster = job.save_poster(&clip).await;
    let (art_id, path) = job.save(
        p,
        &clip,
        &mime,
        "generated_video",
        "mp4",
        VIDEOS_FOLDER,
        &format!("{} escena {n}", text(p, "title")),
    )?;
    let words = words_json(&words);
    job.edit(&move |d| {
        let dub = d["scenes"]
            .as_array()
            .and_then(|a| a.iter().find(|s| s["id"] == scene_id))
            .map(|s| dub_key_for(d, s));
        if let Some(s) = d["scenes"]
            .as_array_mut()
            .and_then(|a| a.iter_mut().find(|s| s["id"] == scene_id))
        {
            s["status"] = json!("done");
            s["artifact_id"] = json!(art_id);
            s["path"] = json!(path);
            s["interaction_id"] = json!(interaction_id);
            s["cost_usd"] = json!(cost);
            s["error"] = Value::Null;
            s["captions"] = words.clone();
            s["raw_artifact_id"] = raw.as_ref().map_or(Value::Null, |r| json!(r.0));
            s["raw_path"] = raw.as_ref().map_or(Value::Null, |r| json!(r.1));
            s["poster_artifact_id"] = poster.as_ref().map_or(Value::Null, |id| json!(id));
            s["dub_key"] = if raw.is_some() {
                json!(dub)
            } else {
                Value::Null
            };
        }
        d["spent_usd"] = json!(round4(d["spent_usd"].as_f64().unwrap_or(0.0) + cost));
        Ok(())
    })
    .map_err(|e| e.message)?;
    Ok(())
}

// ─── redo the voice ──────────────────────────────────────────────────────────

/// Redoes ONLY the voice (and the subtitles that depend on it) of the scenes with dialogue, starting from the original
/// clip of Gemini that was kept: no video or picture is generated again, so Gemini costs nothing (only ElevenLabs characters).
/// `force`: redo every scene that can be redone; otherwise only the ones whose voice is missing or stale. Either way the
/// background music is added if the reel asks for it and has none.
async fn run_redub(job: Job, force: bool) {
    let result: Result<(), String> = async {
        let mut p = job.project().map_err(|e| e.message)?;
        let voice_ok = gemini::eleven_key(&job.app).is_some() || hiveagents::key(&job.app).is_some();
        let total = p["scenes"].as_array().map_or(0, Vec::len);
        let targets: Vec<String> = p["scenes"].as_array().into_iter().flatten().filter(|s| can_redub(s) && (force || s["dub_key"].as_str() != Some(dub_key_for(&p, s).as_str()))).filter_map(|s| s["id"].as_str().map(str::to_owned)).collect();
        if !targets.is_empty() {
            job.note("step", None, &format!("{} la voz de {} escena{} con el clip original de Gemini: no se vuelve a generar video.", if force { "Rehago" } else { "Pongo" }, targets.len(), if targets.len() == 1 { "" } else { "s" }));
        }
        for sid in targets {
            let scene = p["scenes"].as_array().and_then(|a| a.iter().find(|s| s["id"] == sid)).cloned().ok_or("una escena desapareció")?;
            let n = scene_index(&p, &sid);
            let raw = std::fs::read(text(&scene, "raw_path")).map_err(|e| format!("No se pudo leer el clip original: {e}"))?;
            let dressed = dress_clip(&job, &p, &scene, raw, voice_ok, n, total).await;
            let poster = job.save_poster(&dressed.bytes).await;
            let (art_id, path) = job.save(&p, &dressed.bytes, "video/mp4", "generated_video", "mp4", VIDEOS_FOLDER, &format!("{} escena {n}", text(&p, "title")))?;
            let words = words_json(&dressed.words);
            let sid2 = sid.clone();
            job.edit(&move |d| {
                let dub = d["scenes"].as_array().and_then(|a| a.iter().find(|s| s["id"] == sid2)).map(|s| dub_key_for(d, s));
                if let Some(s) = d["scenes"].as_array_mut().and_then(|a| a.iter_mut().find(|s| s["id"] == sid2)) {
                    s["artifact_id"] = json!(art_id);
                    s["path"] = json!(path);
                    s["captions"] = words.clone();
                    s["poster_artifact_id"] = poster.as_ref().map_or(Value::Null, |id| json!(id));
                    s["dub_key"] = json!(dub);
                    s["error"] = Value::Null;
                }
                Ok(())
            })
            .map_err(|e| e.message)?;
            job.note("done", Some(n), &format!("{} · {}", label(n, total), if force { "Voz rehecha." } else { "Voz lista." }));
            p = job.project().map_err(|e| e.message)?;
        }
        ensure_music(&job, false).await;
        finalize_reel(&job).await
    }
    .await;
    if let Err(message) = result {
        fail_project(&job, "Rehacer la voz se detuvo", &message, false);
    }
    release(&job.id);
}

async fn run_music(job: Job) {
    let result: Result<(), String> = async {
        ensure_music(&job, true).await;
        finalize_reel(&job).await
    }
    .await;
    if let Err(message) = result {
        fail_project(&job, "Agregar la música se detuvo", &message, false);
    }
    release(&job.id);
}

// ─── starting the jobs ───────────────────────────────────────────────────────

/// Runs the job on its own thread with its own runtime: the routes are synchronous and the work lasts minutes.
fn spawn(job: Job, kind: &'static str) {
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        match rt {
            Ok(rt) => rt.block_on(async {
                match kind {
                    "redub" => run_redub(job, true).await,
                    "voice" => run_redub(job, false).await,
                    "music" => run_music(job).await,
                    _ => run_production(job).await,
                }
            }),
            Err(_) => release(&job.id),
        }
    });
}

fn begin(app: &Arc<App>, user: &str, id: &str, kind: &'static str) -> Result<Value, StudioError> {
    let job = Job {
        app: app.clone(),
        user: user.to_owned(),
        id: id.to_owned(),
    };
    let started = job.edit(&|d| {
        d["status"] = json!("producing");
        d["error"] = Value::Null;
        Ok(())
    });
    match started {
        Ok(p) => {
            spawn(job, kind);
            Ok(p)
        }
        Err(e) => {
            release(id);
            Err(e)
        }
    }
}

fn busy() -> StudioError {
    StudioError {
        message: "Este proyecto ya se está produciendo.".into(),
        code: "busy",
    }
}

pub(crate) fn start_production(app: &Arc<App>, user: &str, id: &str) -> Result<Value, StudioError> {
    if is_producing(id) {
        return Err(busy());
    }
    if !super::enabled(app) {
        return Err(StudioError {
            message: "Conecta una API key de Gemini en Providers.".into(),
            code: "no_key",
        });
    }
    let (p, _) = load(app, user, id)?;
    assert_editable(&p).or_else(|e| if is_producing(id) { Err(e) } else { Ok(()) })?;
    if p["scenes"].as_array().is_none_or(Vec::is_empty) {
        return Err(StudioError {
            message: "El proyecto no tiene escenas: pide el guion primero.".into(),
            code: "invalid",
        });
    }
    let cost = project_cost(&p);
    if cost["pending_scenes"] == 0 && !p["final_path"].is_null() {
        return Err(StudioError {
            message: "El reel ya está terminado.".into(),
            code: "invalid",
        });
    }
    let total = cost["total_usd"].as_f64().unwrap_or(0.0);
    // Joining clips that already exist costs nothing: approval is only needed when something is left to generate.
    if total > 0.0
        && p["approved_cost_usd"]
            .as_f64()
            .is_none_or(|a| a + 1e-9 < total)
    {
        return Err(StudioError {
            message: format!(
                "Falta que el usuario apruebe el costo ({total:.2} USD) en la pestaña Estudio de video."
            ),
            code: "not_approved",
        });
    }
    if !claim(id) {
        return Err(busy());
    }
    begin(app, user, id, "produce")
}

pub(crate) fn start_redub(app: &Arc<App>, user: &str, id: &str) -> Result<Value, StudioError> {
    if is_producing(id) {
        return Err(busy());
    }
    let (p, _) = load(app, user, id)?;
    let scenes: Vec<&Value> = p["scenes"].as_array().into_iter().flatten().collect();
    if !scenes.iter().any(|s| can_redub(s)) {
        let message = if scenes
            .iter()
            .any(|s| s["status"] == "done" && !text(s, "dialogue").trim().is_empty())
        {
            "Estas escenas se hicieron antes de guardar el clip original, así que para cambiarles la voz hay que volver a generarlas."
        } else {
            "No hay escenas terminadas con diálogo a las que rehacerles la voz."
        };
        return Err(StudioError {
            message: message.into(),
            code: "invalid",
        });
    }
    if !claim(id) {
        return Err(busy());
    }
    begin(app, user, id, "redub")
}

/// Puts the voice where it is missing (and the music): no video is generated and it needs no cost approval.
pub(crate) fn start_voice(app: &Arc<App>, user: &str, id: &str) -> Result<Value, StudioError> {
    if is_producing(id) {
        return Err(busy());
    }
    let (p, _) = load(app, user, id)?;
    let scenes: Vec<&Value> = p["scenes"].as_array().into_iter().flatten().collect();
    let music_possible =
        p["style"]["music"]["enabled"] == true && scenes.iter().any(|s| s["status"] == "done");
    if !scenes.iter().any(|s| can_redub(s)) && !music_possible {
        let message = if scenes
            .iter()
            .any(|s| s["status"] == "done" && !text(s, "dialogue").trim().is_empty())
        {
            "Estas escenas se hicieron antes de guardar el clip original, así que para cambiarles la voz hay que volver a generarlas."
        } else {
            "No hay escenas terminadas con diálogo a las que ponerles la voz."
        };
        return Err(StudioError {
            message: message.into(),
            code: "invalid",
        });
    }
    if !claim(id) {
        return Err(busy());
    }
    begin(app, user, id, "voice")
}

pub(crate) fn start_music(app: &Arc<App>, user: &str, id: &str) -> Result<Value, StudioError> {
    if is_producing(id) {
        return Err(busy());
    }
    let (p, _) = load(app, user, id)?;
    if p["scenes"].as_array().is_none_or(Vec::is_empty)
        || p["scenes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s["status"] != "done")
    {
        return Err(StudioError {
            message: "Primero termina de generar todas las escenas.".into(),
            code: "invalid",
        });
    }
    if p["style"]["music"]["enabled"] != true {
        return Err(StudioError {
            message: "La música de fondo está desactivada en el acabado del reel.".into(),
            code: "invalid",
        });
    }
    if !claim(id) {
        return Err(busy());
    }
    begin(app, user, id, "music")
}

/// The filter of an effect for the voice in `path` (the studio microphone adapts to it).
pub(crate) async fn fx_filter_for_path(id: &str, path: &Path) -> String {
    fx_filter_for(id, path, 0.0).await
}
