//! The production end to end: fake Gemini and ElevenLabs servers on loopback and the real ffmpeg. Nothing here
//! reaches the real services, and the tests share process-wide settings (the hosts, the output folder), so they
//! run one at a time.
use super::gemini::{Hosts, set_hosts};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn ffmpeg_ok() -> bool {
    media::have_ffmpeg()
}

fn run(argv: &[&str]) {
    let out = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error"])
        .args(argv)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Media {
    clip: Vec<u8>,
    speech_mp3: Vec<u8>,
    speech_wav: Vec<u8>,
    music: Vec<u8>,
    png: Vec<u8>,
}

fn make_media(dir: &std::path::Path) -> Media {
    let p = |n: &str| dir.join(n).to_string_lossy().into_owned();
    run(&[
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=160x284:r=24:d=4",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=300:d=4",
        "-c:v",
        "mpeg4",
        "-c:a",
        "aac",
        "-shortest",
        &p("clip.mp4"),
    ]);
    run(&[
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:d=2.5",
        "-c:a",
        "libmp3lame",
        &p("s.mp3"),
    ]);
    run(&[
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:d=2.5",
        "-ar",
        "24000",
        "-ac",
        "1",
        &p("s.wav"),
    ]);
    run(&[
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=200:d=8",
        "-c:a",
        "libmp3lame",
        &p("m.mp3"),
    ]);
    run(&[
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=320x320:d=1",
        "-frames:v",
        "1",
        &p("i.png"),
    ]);
    let rd = |n: &str| std::fs::read(dir.join(n)).unwrap();
    Media {
        clip: rd("clip.mp4"),
        speech_mp3: rd("s.mp3"),
        speech_wav: rd("s.wav"),
        music: rd("m.mp3"),
        png: rd("i.png"),
    }
}

type Seen = Arc<StdMutex<Vec<(String, String)>>>;

/// A loopback server standing for Gemini (`/gemini/…`) and ElevenLabs (`/eleven/…`).
async fn fake(m: Arc<Media>) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::new(StdMutex::new(vec![]));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (m, log) = (m.clone(), log.clone());
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 1 << 20];
                let mut read = 0;
                let (head_end, length) = loop {
                    let n = socket.read(&mut buffer[read..]).await.unwrap_or(0);
                    read += n;
                    let text = String::from_utf8_lossy(&buffer[..read]).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if read >= end + 4 + length {
                            break (end, length);
                        }
                    }
                    if n == 0 {
                        return;
                    }
                };
                let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                let path = head
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let body = String::from_utf8_lossy(&buffer[head_end + 4..head_end + 4 + length])
                    .to_string();
                log.lock().unwrap().push((path.clone(), body.clone()));
                let b64 = |b: &[u8]| STANDARD.encode(b);
                let json_body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let (status, ctype, out): (u16, &str, Vec<u8>) = if path.ends_with("/interactions")
                {
                    let model = json_body["model"].as_str().unwrap_or_default();
                    let reply = if model.starts_with("gemini-omni") {
                        json!({"id":"int-1","status":"completed","usage":{"total_output_tokens":1000,"total_input_tokens":100},"steps":[{"content":[{"type":"video","mime_type":"video/mp4","data":b64(&m.clip)}]}]})
                    } else if model.starts_with("lyria") {
                        json!({"steps":[{"content":[{"type":"audio","mime_type":"audio/mpeg","data":b64(&m.music)}]}]})
                    } else {
                        json!({"steps":[{"content":[{"type":"audio","data":b64(&m.speech_wav)}]}]})
                    };
                    (200, "application/json", reply.to_string().into_bytes())
                } else if path.contains(":generateContent") {
                    (200, "application/json", json!({"candidates":[{"content":{"parts":[{"inlineData":{"data":b64(&m.png)}}]}}]}).to_string().into_bytes())
                } else if path.contains("/with-timestamps") {
                    let chars: Vec<String> = "Hola mundo".chars().map(|c| c.to_string()).collect();
                    let starts: Vec<f64> =
                        (0..chars.len()).map(|i| 0.1 + i as f64 * 0.12).collect();
                    let ends: Vec<f64> = starts.iter().map(|s| s + 0.1).collect();
                    (200, "application/json", json!({"audio_base64":b64(&m.speech_mp3),"alignment":{"characters":chars,"character_start_times_seconds":starts,"character_end_times_seconds":ends}}).to_string().into_bytes())
                } else if path.contains("/forced-alignment") {
                    (200, "application/json", json!({"words":[{"text":"Hola","start":0.3,"end":0.7},{"text":"mundo","start":0.8,"end":1.4}]}).to_string().into_bytes())
                } else if path.contains("/v1/text-to-speech/") {
                    (200, "audio/mpeg", m.speech_mp3.clone())
                } else {
                    (404, "application/json", b"{}".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    out.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&out).await;
            });
        }
    });
    (base, seen)
}

struct Env {
    _home: tempfile::TempDir,
    _out: tempfile::TempDir,
    app: Arc<App>,
    seen: Seen,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

async fn env() -> Env {
    let guard = SERIAL.lock().await;
    let home = tempfile::tempdir().unwrap();
    crate::server::tests::seed(home.path(), "http://127.0.0.1:1");
    let app = Arc::new(App::open(home.path().to_owned()).unwrap());
    let out = tempfile::tempdir().unwrap();
    // SAFETY: the tests of this module run one at a time (SERIAL) and nothing else reads the variable meanwhile.
    unsafe { std::env::set_var("HIVE_OUTPUT_DIR", out.path()) };
    let scratch = tempfile::tempdir().unwrap();
    let media = Arc::new(make_media(scratch.path()));
    let (base, seen) = fake(media).await;
    set_hosts(Some(Hosts {
        gemini: format!("{base}/gemini"),
        eleven: format!("{base}/eleven"),
    }));
    crate::config::store_secret(&app, "provider:gemini:api_key", "gem-key").unwrap();
    crate::config::store_secret(&app, "provider:elevenlabs:api_key", "el-key").unwrap();
    Env {
        _home: home,
        _out: out,
        app,
        seen,
        _guard: guard,
    }
}

fn call(app: &Arc<App>, method: &str, path: &str, body: Value) -> (u16, Value) {
    let bytes = if body.is_null() {
        vec![]
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    set_current(app);
    route(app, "u1", method, path, &bytes)
        .unwrap()
        .expect("route handled")
}

async fn wait_idle(id: &str) {
    for _ in 0..600 {
        if !produce::is_producing(id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the production did not finish");
}

fn project_of(app: &Arc<App>, id: &str) -> Value {
    call(
        app,
        "GET",
        &format!("/api/video/projects/{id}"),
        Value::Null,
    )
    .1["project"]
        .clone()
}

async fn make_reel(e: &Env, narrator: bool) -> String {
    let mut input = json!({"title":"Prueba de producción","brief":"un tema","resolution":"360p"});
    if narrator {
        input["narrator"] = json!({"voice_id":"voz1","voice_name":"Voz de prueba"});
    }
    let (_, out) = call(&e.app, "POST", "/api/video/projects", input);
    let id = out["project"]["id"].as_str().unwrap().to_owned();
    let (status, out) = call(
        &e.app,
        "PATCH",
        &format!("/api/video/projects/{id}"),
        json!({"style":{"transition":{"type":"fade","duration":0.4}},"scenes":[
            {"seconds":4,"prompt":"un paisaje","dialogue":"Hola mundo"},
            {"seconds":3,"source":"card","card":{"kind":"stat","value":"73 %","title":"adoptan IA"}},
            {"seconds":3,"source":"image","prompt":"producto sobre mesa"},
        ]}),
    );
    assert_eq!(status, 200, "{out}");
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reel_is_produced_end_to_end_within_the_approved_cost() {
    if !ffmpeg_ok() {
        return;
    }
    let e = env().await;
    let id = make_reel(&e, true).await;
    // nothing starts without the person approving the cost
    let (status, out) = call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/produce"),
        Value::Null,
    );
    assert_eq!((status, out["code"].as_str()), (409, Some("not_approved")));
    let (_, out) = call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/approve"),
        Value::Null,
    );
    let approved = out["project"]["approved_cost_usd"].as_f64().unwrap();
    // clip 4 s * 0.023 + image 0.04 + music 0.08
    assert!((approved - 0.212).abs() < 1e-9, "{approved}");
    let (status, out) = call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/produce"),
        Value::Null,
    );
    assert_eq!(status, 202, "{out}");
    assert_eq!(out["project"]["status"], "producing");
    // a second start while it runs is refused
    assert_eq!(
        call(
            &e.app,
            "POST",
            &format!("/api/video/projects/{id}/produce"),
            Value::Null
        )
        .0,
        409
    );
    wait_idle(&id).await;

    let p = project_of(&e.app, &id);
    assert_eq!(p["status"], "done", "{} {}", p["error"], p["activity"]);
    let activity: Vec<String> = p["activity"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["text"].as_str().unwrap().to_owned())
        .collect();
    for expect in [
        "Narrando con la voz «Voz de prueba»",
        "Tarjeta lista",
        "Imagen lista",
        "Componiendo la música",
        "Música de fondo lista",
        "Reel terminado",
    ] {
        assert!(
            activity.iter().any(|a| a.contains(expect)),
            "falta «{expect}» en {activity:#?}"
        );
    }
    // every scene is done, with its file; the spoken one has captions and keeps the original clip
    let scenes = p["scenes"].as_array().unwrap();
    assert!(scenes.iter().all(
        |s| s["status"] == "done" && std::path::Path::new(s["path"].as_str().unwrap()).exists()
    ));
    assert_eq!(scenes[0]["captions"].as_array().unwrap().len(), 2);
    assert!(std::path::Path::new(scenes[0]["raw_path"].as_str().unwrap()).exists());
    assert_eq!(scenes[0]["dub_key"], dub_key_for(&p, &scenes[0]));
    assert!(
        scenes[1]["raw_path"].is_null() && scenes[2]["captions"].as_array().unwrap().is_empty()
    );
    // the reel exists, has video and one audio track, and is about the sum of the scenes minus the overlaps
    let final_path = std::path::PathBuf::from(p["final_path"].as_str().unwrap());
    assert!(final_path.exists() && final_path.to_string_lossy().contains("estudio-videos"));
    let dur = media::duration_of(&final_path).await;
    // 4 + 3 + 3 s, minus two 0.4 s transitions, minus the dead air trimmed from the spoken scene (its words span 0.3–1.4 s)
    assert!(dur > 6.0 && dur < 9.3, "{dur}");
    assert_eq!(
        media::probe_audio(&final_path).await.map(|(a, _)| a),
        Some(true)
    );
    // the reel takes the size of its first clip (the fake Gemini clip is 160x284) and the card is fitted to it
    assert_eq!(media::probe_dims(&final_path).await, (160, 284));
    // the cost: clip by tokens (1100 tokens), image, music; never above the approved plus tolerance
    let spent = p["spent_usd"].as_f64().unwrap();
    assert!(
        spent > 0.1 && spent <= approved * 1.25,
        "{spent} {approved}"
    );
    assert!(p["approved_cost_usd"].is_null() && p["music"]["path"].as_str().is_some());
    // what was asked: the narrator speaks, nobody talks to the camera, the card cost nothing
    let calls = e.seen.lock().unwrap().clone();
    let clip_request = calls
        .iter()
        .find(|(path, body)| path.ends_with("/interactions") && body.contains("gemini-omni"))
        .unwrap();
    assert!(
        clip_request.1.contains("A voice-over will be added later"),
        "{}",
        clip_request.1
    );
    assert!(clip_request.0.contains("/gemini/"));
    assert_eq!(
        calls
            .iter()
            .filter(|(_, b)| b.contains("gemini-omni"))
            .count(),
        1
    );
    assert!(
        calls
            .iter()
            .any(|(path, _)| path.contains("/v1/text-to-speech/voz1"))
    );
    assert!(
        calls
            .iter()
            .any(|(path, b)| path.contains("generateContent")
                && b.contains("producto sobre mesa")
                && b.contains("lower fifth"))
    );
    // done: a project that is finished cannot be produced again
    assert_eq!(
        call(
            &e.app,
            "POST",
            &format!("/api/video/projects/{id}/produce"),
            Value::Null
        )
        .0,
        400
    );
    set_hosts(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_an_elevenlabs_narrator_gemini_speaks_and_the_voice_can_be_redone_for_free() {
    if !ffmpeg_ok() {
        return;
    }
    let e = env().await;
    let id = make_reel(&e, false).await;
    call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/approve"),
        Value::Null,
    );
    assert_eq!(
        call(
            &e.app,
            "POST",
            &format!("/api/video/projects/{id}/produce"),
            Value::Null
        )
        .0,
        202
    );
    wait_idle(&id).await;
    let p = project_of(&e.app, &id);
    assert_eq!(p["status"], "done", "{} {}", p["error"], p["activity"]);
    let activity = p["activity"].to_string();
    assert!(
        activity.contains("Generando la voz en off con Gemini"),
        "{activity}"
    );
    assert_eq!(p["scenes"][0]["captions"].as_array().unwrap().len(), 2);
    let calls_after_produce = e.seen.lock().unwrap().len();
    assert!(
        !e.seen
            .lock()
            .unwrap()
            .iter()
            .any(|(path, _)| path.contains("/v1/text-to-speech/")),
        "ElevenLabs does not speak here"
    );

    // redo the voice: new narrator voice, no new video, no new picture, no new music
    let (_, out) = call(
        &e.app,
        "PATCH",
        &format!("/api/video/projects/{id}"),
        json!({"narrator":{"voice_id":"voz2"}}),
    );
    assert_eq!(out["project"]["cost"]["redub_stale"], 1);
    assert_eq!(out["project"]["cost"]["total_usd"], 0.0);
    let (status, out) = call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/redub"),
        Value::Null,
    );
    assert_eq!(status, 202, "{out}");
    wait_idle(&id).await;
    let p = project_of(&e.app, &id);
    assert_eq!(p["status"], "done", "{} {}", p["error"], p["activity"]);
    assert_eq!(p["cost"]["redub_stale"], 0);
    let calls = e.seen.lock().unwrap().clone();
    let new_calls = &calls[calls_after_produce..];
    assert!(
        new_calls
            .iter()
            .any(|(path, _)| path.contains("/v1/text-to-speech/voz2"))
    );
    assert!(
        !new_calls.iter().any(|(_, b)| b.contains("gemini-omni")
            || b.contains("lyria")
            || b.contains("responseModalities\":[\"IMAGE")),
        "{new_calls:#?}"
    );
    assert!(p["activity"].to_string().contains("Voz rehecha"));

    // "put the voice": only what is missing or stale, again with no new video, picture or music
    assert_eq!(p["cost"]["voice_pending"], 0);
    let (_, out) = call(
        &e.app,
        "PATCH",
        &format!("/api/video/projects/{id}"),
        json!({"narrator":{"voice_id":"voz3"}}),
    );
    assert_eq!(out["project"]["cost"]["voice_pending"], 1);
    let before = e.seen.lock().unwrap().len();
    let (status, out) = call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/voice"),
        Value::Null,
    );
    assert_eq!(status, 202, "{out}");
    wait_idle(&id).await;
    let p = project_of(&e.app, &id);
    assert_eq!(p["status"], "done", "{} {}", p["error"], p["activity"]);
    assert_eq!(p["cost"]["voice_pending"], 0);
    let calls = e.seen.lock().unwrap().clone();
    let new_calls = &calls[before..];
    assert!(
        new_calls
            .iter()
            .any(|(path, _)| path.contains("/v1/text-to-speech/voz3"))
    );
    assert!(
        !new_calls.iter().any(|(_, b)| b.contains("gemini-omni")),
        "{new_calls:#?}"
    );
    assert!(p["activity"].to_string().contains("Voz lista"));
    // with nothing pending and no music to add, there is nothing to do
    let nothing = call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/voice"),
        Value::Null,
    );
    assert!(
        nothing.0 == 202 || nothing.0 == 400 || nothing.0 == 422,
        "{nothing:?}"
    );
    wait_idle(&id).await;
    set_hosts(None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_clip_stops_the_production_and_asks_for_a_new_approval() {
    if !ffmpeg_ok() {
        return;
    }
    let e = env().await;
    let id = make_reel(&e, false).await;
    // a Gemini key that is revoked: the fake answers 404 to everything under another host
    set_hosts(Some(Hosts {
        gemini: "http://127.0.0.1:1/gemini".into(),
        eleven: "http://127.0.0.1:1/eleven".into(),
    }));
    call(
        &e.app,
        "POST",
        &format!("/api/video/projects/{id}/approve"),
        Value::Null,
    );
    assert_eq!(
        call(
            &e.app,
            "POST",
            &format!("/api/video/projects/{id}/produce"),
            Value::Null
        )
        .0,
        202
    );
    wait_idle(&id).await;
    let p = project_of(&e.app, &id);
    assert_eq!(p["status"], "failed");
    assert!(
        p["approved_cost_usd"].is_null(),
        "to try again the cost must be approved again"
    );
    assert_eq!(p["scenes"][0]["status"], "failed");
    assert!(
        p["error"]
            .as_str()
            .unwrap()
            .contains("No se pudo contactar a Gemini"),
        "{}",
        p["error"]
    );
    // the card is free and was not reached because the first scene failed; the project can be edited again
    assert_eq!(
        call(
            &e.app,
            "PATCH",
            &format!("/api/video/projects/{id}"),
            json!({"title":"Otro nombre"})
        )
        .0,
        200
    );
    set_hosts(None);
}

/// A character with the person's voice: in «lips» the mouth is redone to the whole voice (here by a stand-in of the
/// HyperFrames CLI), and when that fails the same voice, generated once, is fitted by phrases.
#[cfg(unix)] // the stand-in of the CLI is a shell script
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_voice_goes_first_and_falls_back_to_the_phrases() {
    use std::os::unix::fs::PermissionsExt;
    if !ffmpeg_ok() {
        return;
    }
    let e = env().await;
    let (_, out) = call(
        &e.app,
        "POST",
        "/api/video/projects",
        json!({"title":"Voz primero","brief":"x","resolution":"360p"}),
    );
    let id = out["project"]["id"].as_str().unwrap().to_owned();
    let url = format!("/api/video/projects/{id}");
    let (_, out) = call(
        &e.app,
        "PATCH",
        &url,
        json!({"characters":[{"name":"Ana","description":"d","voice_id":"voz1","voice_name":"Mi voz","voice_settings":{"mode":"lips"}}]}),
    );
    let cid = out["project"]["characters"][0]["id"].clone();
    let (_, out) = call(
        &e.app,
        "PATCH",
        &url,
        json!({"style":{"music":{"enabled":false}},"scenes":[{"seconds":4,"prompt":"habla","dialogue":"Hola mundo","character_ids":[cid]}]}),
    );
    assert_eq!(out["project"]["cost"]["lips_credits"], 28, "{out}");
    let bin = tempfile::tempdir().unwrap();
    let cli = |name: &str, body: &str| {
        let p = bin.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    let asked = bin.path().join("asked");
    let good = cli(
        "good",
        &format!("echo \"$@\" > {}; cp clip.mp4 labios.mp4", asked.display()),
    );
    let bad = cli(
        "bad",
        "echo '{\"ok\":false,\"error\":\"sin saldo\"}'; exit 1",
    );
    *lips::TEST_CLI.lock().unwrap() = Some(good);
    call(&e.app, "POST", &format!("{url}/approve"), Value::Null);
    let (status, out) = call(&e.app, "POST", &format!("{url}/produce"), Value::Null);
    assert_eq!(status, 202, "{out}");
    wait_idle(&id).await;
    let p = project_of(&e.app, &id);
    assert_eq!(p["status"], "done", "{} {}", p["error"], p["activity"]);
    let log = p["activity"].to_string();
    assert!(
        log.contains("seguir tu voz completa") && !log.contains("Ajustando"),
        "{log}"
    );
    let args = std::fs::read_to_string(&asked).unwrap();
    assert!(
        args.contains("--type lipsync") && args.contains("--max-credits 42"),
        "{args}"
    );
    assert_eq!(p["scenes"][0]["captions"].as_array().unwrap().len(), 2);
    assert_eq!(p["cost"]["lips_redub_credits"], 28);

    *lips::TEST_CLI.lock().unwrap() = Some(bad);
    let before = e.seen.lock().unwrap().len();
    call(&e.app, "POST", &format!("{url}/redub"), Value::Null);
    wait_idle(&id).await;
    *lips::TEST_CLI.lock().unwrap() = None;
    let p = project_of(&e.app, &id);
    let log = p["activity"].to_string();
    assert!(
        log.contains("sin saldo") && log.contains("Ajustando tu voz a los labios"),
        "{log}"
    );
    assert!(!log.contains("Se conserva la voz de Gemini"), "{log}");
    let calls = e.seen.lock().unwrap()[before..].to_vec();
    let voices = calls
        .iter()
        .filter(|(p, _)| p.contains("/text-to-speech/"))
        .count();
    assert_eq!(voices, 1, "the voice is paid once");
    set_hosts(None);
}

#[test]
fn only_the_character_speaks_and_the_same_person_twice_is_one() {
    let me = |id: &str, name: &str| json!({"id":id,"name":name,"description":"","voice_id":"v","voice_settings":{},"face_path":format!("/{id}.png"),"face_artifact_id":id});
    let p = json!({"aspect_ratio":"9:16","characters":[me("a","Protagonista"),me("b","protagonista "),me("c","Luis")]});
    let mut s = json!({"prompt":"la docente gira y habla a cámara","dialogue":"Hola","wardrobe":"camisa","setting":"aula","character_ids":["a","b"]});
    assert_eq!(cast_of(&p, &s).len(), 1);
    let clip = produce::scene_prompt(&p, &s, true);
    assert_eq!(clip.matches("Protagonista: ").count(), 1, "{clip}");
    assert!(clip.contains("ONLY Protagonista") && clip.contains("that somebody IS Protagonista"));
    let look = produce::look_prompt(&p, &s, &identity_of(&p, &s));
    assert!(look.contains("identity of Protagonista:"), "{look}");
    assert!(
        look.contains("Protagonista is the only one who speaks"),
        "{look}"
    );
    // nobody talks: nothing about who speaks
    assert!(!produce::scene_prompt(&p, &s, false).contains("ONLY"));
    s["dialogue"] = json!("");
    assert!(!produce::look_prompt(&p, &s, &identity_of(&p, &s)).contains("only one who speaks"));
    // two different people stay two
    s["character_ids"] = json!(["a", "c"]);
    assert_eq!(cast_of(&p, &s).len(), 2);
    // of the two, the one with a picture
    let mut q = p.clone();
    q["characters"][0]["face_path"] = Value::Null;
    s["character_ids"] = json!(["a", "b"]);
    assert_eq!(identity_of(&q, &s)[0]["id"], "b");
}
