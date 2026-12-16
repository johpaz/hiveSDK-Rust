//! Local voice with Kitten TTS 2 Mini (Spanish, int4), hosted by the authenticated gateway. It replaces Piper.
//!
//! Kitten is a Python worker with its own interpreter, ONNX Runtime (CPU), the weights and the voices, packed
//! once per platform (`hive-kitten-<os>-<arch>.tar.gz`, published with each Hive release together with its
//! `.sha256`). The gateway installs it on first use, starts it as a child process listening on `127.0.0.1` with
//! a random token, and asks it for speech:
//!
//! * `POST /api/tts-local/start` (alias `install`) installs if needed and starts, **in the background**: the
//!   call returns the state at once and the app polls `GET /api/tts-local/status`
//!   (`stopped → installing → starting → ready`, or `error` with the reason).
//! * The package is downloaded and its SHA-256 checked against the published one. If the release for this
//!   version has no package yet (404), it is built from the official sources with `uv`, whose own download is
//!   pinned by hash. Either way nothing is trusted unchecked.
//! * The token travels in the environment, never in the command line; the worker exits when its stdin closes,
//!   so it cannot outlive the gateway.
//! * `POST /api/tts-local/speak` answers `{ok, audio:<base64 wav>, mime}` (the TypeScript gateway answers raw
//!   WAV: the desktop app already reads this shape).
//!
//! It never starts by itself unless it is already installed: a download of ~170 MB is the person's decision.
use crate::{Result, config::App};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

const MODEL: &str = "kitten-tts-2-mini";
const DEFAULT_VOICE: &str = "lucia";
/// The Hive release whose package this gateway asks for (`HIVE_KITTEN_RELEASE` replaces it).
const RELEASE: &str = "1.2.0";
const RELEASE_REPO: &str = "https://github.com/johpaz/hive/releases/download";
const PYTHON: &str = "3.12.13";
const UV_VERSION: &str = "0.11.8";
const MAX_TEXT_CHARS: usize = 20_000;
const MAX_AUDIO_BYTES: usize = 16 * 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const BUILDER: &str = include_str!("kitten/build.py");
const WORKER: &str = include_str!("kitten/worker.py");

/// (package, uv triple, uv sha256) by `os-arch`, as the TypeScript gateway pins them.
const PLATFORMS: [(&str, &str, &str, &str); 5] = [
    (
        "linux-x64",
        "hive-kitten-linux-x64.tar.gz",
        "x86_64-unknown-linux-gnu",
        "56dd1b66701ecb62fe896abb919444e4b83c5e8645cca953e6ddd496ff8a0feb",
    ),
    (
        "linux-arm64",
        "hive-kitten-linux-arm64.tar.gz",
        "aarch64-unknown-linux-gnu",
        "eee8dd658d20e5ac85fec9c2326b6cbc9d83a1eef09ef07433e58698ac849591",
    ),
    (
        "darwin-x64",
        "hive-kitten-darwin-x64.tar.gz",
        "x86_64-apple-darwin",
        "c59d73bf34b58bc8e33a11629f7a255c11789fd00f03cd3e68ab2d1603645de9",
    ),
    (
        "darwin-arm64",
        "hive-kitten-darwin-arm64.tar.gz",
        "aarch64-apple-darwin",
        "c729adb365114e844dd7f9316313a7ed6443b89bb5681d409eebac78b0bd06c8",
    ),
    (
        "win32-x64",
        "hive-kitten-win32-x64.tar.gz",
        "x86_64-pc-windows-msvc",
        "c84629a56e0706b69a47ea35862208af827cb6fbfa1d0ca763c52c67594637e8",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Phase {
    #[default]
    Stopped,
    Installing,
    Starting,
    Ready,
    Error,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Stopped => "stopped",
            Phase::Installing => "installing",
            Phase::Starting => "starting",
            Phase::Ready => "ready",
            Phase::Error => "error",
        }
    }
}

struct Server {
    port: u16,
    token: String,
    /// `(id, name)`: `lucia` → `Lucia`.
    voices: Vec<(String, String)>,
}

#[derive(Default)]
struct Inner {
    phase: Phase,
    error: Option<String>,
    child: Option<Child>,
    /// Held open: the worker exits when this closes.
    stdin: Option<ChildStdin>,
    server: Option<Server>,
    working: bool,
    /// Bumped by `stop`: work started before it must not publish its result.
    epoch: u64,
}

#[derive(Default)]
pub(crate) struct Runtime {
    inner: Arc<Mutex<Inner>>,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.stdin = None;
            if let Some(mut child) = inner.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn platform() -> String {
    let os = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

fn release() -> String {
    std::env::var("HIVE_KITTEN_RELEASE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| RELEASE.to_owned())
}

fn root(app: &App) -> PathBuf {
    std::env::var_os("HIVE_TTS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| app.home.join("tts"))
        .join("kitten")
}

/// `<root>/kitten/<release>-<os>-<arch>`: the same folder the TypeScript gateway uses, so one install serves both.
fn bundle(root: &Path) -> PathBuf {
    root.join(format!("{}-{}", release(), platform()))
}

fn python(bundle: &Path) -> PathBuf {
    if cfg!(windows) {
        bundle.join("python").join("python.exe")
    } else {
        bundle.join("python").join("bin").join("python3.12")
    }
}

fn installed(bundle: &Path) -> bool {
    [
        "worker.py",
        "model/config.json",
        "model/vocab.json",
        "model/voices_es.npz",
        "model/kitten_tts_2_mini_int4.onnx",
    ]
    .iter()
    .all(|file| bundle.join(file).is_file())
        && python(bundle).is_file()
}

#[derive(Debug)]
struct HttpStatus(u16, String);
impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "No se pudo descargar {} (HTTP {})", self.1, self.0)
    }
}
impl std::error::Error for HttpStatus {}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(900))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()?)
}

/// Download to a file, hashing as it goes (the package is large: it is not held in memory).
async fn download(url: &str, path: &Path, limit: u64) -> Result<String> {
    use std::io::Write;
    let name = url.rsplit('/').next().unwrap_or(url).to_owned();
    let mut response = client()?
        .get(url)
        .send()
        .await
        .map_err(|_| format!("No se pudo contactar con {name}"))?;
    if !response.status().is_success() {
        return Err(Box::new(HttpStatus(response.status().as_u16(), name)));
    }
    let mut file = std::fs::File::create(path)?;
    let mut hash = Sha256::new();
    let mut size = 0u64;
    while let Some(chunk) = response.chunk().await? {
        size += chunk.len() as u64;
        if size > limit {
            return Err(format!("{name} es más grande de lo esperado").into());
        }
        hash.update(&chunk);
        file.write_all(&chunk)?;
    }
    Ok(hex::encode(hash.finalize()))
}

fn file_sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn first_word(text: &str) -> &str {
    text.split_whitespace().next().unwrap_or_default()
}

/// Unpack with the system `tar` (also reads the zip `uv` ships for Windows).
fn unpack(archive: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    let mut command = Command::new("tar");
    command.arg("-xf").arg(archive).arg("-C").arg(destination);
    hide_window(&mut command);
    let output = command
        .output()
        .map_err(|_| "No se encontró `tar` para extraer el paquete")?;
    if !output.status.success() {
        return Err(format!(
            "No se pudo extraer el paquete: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(())
}

#[cfg(windows)]
fn hide_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    // The desktop gateway has no console: without this every child opens a black window.
    command.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn hide_window(_: &mut Command) {}

/// The published package, verified against its `.sha256`.
async fn fetch_package(staging: &Path, file: &str, release: &str) -> Result<PathBuf> {
    let archive = staging.join(file);
    if let Some(local) = std::env::var_os("HIVE_KITTEN_ARCHIVE") {
        // A package built locally (CI smoke test, offline machine): its checksum sits next to it.
        let local = PathBuf::from(local);
        let expected = std::fs::read_to_string(format!("{}.sha256", local.display()))?;
        std::fs::copy(&local, &archive)?;
        if file_sha256(&archive)? != first_word(&expected) {
            return Err("Checksum de Kitten inválido".into());
        }
        return Ok(archive);
    }
    let url = format!("{RELEASE_REPO}/v{release}/{file}");
    let expected = client()?
        .get(format!("{url}.sha256"))
        .send()
        .await
        .map_err(|_| "No se pudo contactar con GitHub")?;
    if !expected.status().is_success() {
        return Err(Box::new(HttpStatus(
            expected.status().as_u16(),
            format!("{file}.sha256"),
        )));
    }
    let expected = expected.text().await?;
    let actual = download(&url, &archive, 1024 * 1024 * 1024).await?;
    if actual != first_word(&expected) {
        return Err("Checksum de Kitten inválido".into());
    }
    Ok(archive)
}

/// No package for this release yet: build it from the official sources with `uv` (hash-pinned download).
async fn build_from_upstream(
    staging: &Path,
    unpacked: &Path,
    triple: &str,
    uv_sha256: &str,
) -> Result<()> {
    let is_windows = cfg!(windows);
    let directory = format!("uv-{triple}");
    let file = format!("{directory}.{}", if is_windows { "zip" } else { "tar.gz" });
    let uv_archive = staging.join(&file);
    let actual = download(
        &format!("https://github.com/astral-sh/uv/releases/download/{UV_VERSION}/{file}"),
        &uv_archive,
        256 * 1024 * 1024,
    )
    .await?;
    if actual != uv_sha256 {
        return Err("Checksum de uv inválido".into());
    }
    let uv_root = staging.join("uv");
    unpack(&uv_archive, &uv_root)?;
    let executable = if is_windows { "uv.exe" } else { "uv" };
    let flat = uv_root.join(executable);
    let uv = if flat.is_file() {
        flat
    } else {
        uv_root.join(&directory).join(executable)
    };
    let builder = staging.join("build-kitten.py");
    let worker = staging.join("worker.py");
    std::fs::write(&builder, BUILDER)?;
    std::fs::write(&worker, WORKER)?;
    let (uv_run, builder_run, worker_run, unpacked_run) =
        (uv.clone(), builder, worker, unpacked.to_owned());
    let staging_run = staging.to_owned();
    let status = tokio::task::spawn_blocking(move || {
        let mut command = Command::new(&uv_run);
        command
            .args([
                "run",
                "--no-config",
                "--no-project",
                "--no-env-file",
                "--managed-python",
                "--python",
                PYTHON,
            ])
            .args(["python", "-I", "-B"])
            .arg(&builder_run)
            .arg(&unpacked_run)
            .arg("--worker")
            .arg(&worker_run)
            .arg("--unpacked")
            .current_dir(&staging_run)
            .env("HIVE_KITTEN_UV", &uv_run)
            .env("UV_CACHE_DIR", staging_run.join("uv-cache"))
            .env("UV_PYTHON_INSTALL_DIR", staging_run.join("managed"))
            .env("UV_NO_CONFIG", "1")
            .env("UV_NO_PROGRESS", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_window(&mut command);
        command.status()
    })
    .await??;
    if !status.success() {
        return Err(format!(
            "Falló la instalación de Kitten desde sus fuentes oficiales (código {})",
            status.code().unwrap_or(-1)
        )
        .into());
    }
    Ok(())
}

async fn install(root: PathBuf) -> Result<()> {
    let key = platform();
    let (_, file, triple, uv_sha256) = PLATFORMS
        .iter()
        .find(|p| p.0 == key)
        .copied()
        .ok_or_else(|| format!("Kitten no está disponible para {key}"))?;
    let target = bundle(&root);
    let parent = target
        .parent()
        .ok_or("Ruta de instalación inválida")?
        .to_owned();
    std::fs::create_dir_all(&parent)?;
    let staging = parent.join(format!(".install-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&staging)?;
    let unpacked = staging.join("bundle");
    let result = async {
        match fetch_package(&staging, file, &release()).await {
            Ok(archive) => unpack(&archive, &unpacked)?,
            Err(error)
                if error
                    .downcast_ref::<HttpStatus>()
                    .is_some_and(|s| s.0 == 404) =>
            {
                build_from_upstream(&staging, &unpacked, triple, uv_sha256).await?;
            }
            Err(error) => return Err(error),
        }
        if !installed(&unpacked) {
            return Err("Paquete Kitten incompleto".into());
        }
        if let Err(error) = std::fs::rename(&unpacked, &target)
            && !installed(&target)
        {
            return Err(error.into());
        }
        Ok(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&staging);
    result
}

struct Started {
    child: Child,
    stdin: ChildStdin,
    server: Server,
}

/// Start the worker and wait for it to say where it listens.
fn launch(bundle: &Path) -> Result<Started> {
    let mut token_bytes = [0u8; 24];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut token_bytes)
        .map_err(|_| "No se pudo generar el token de Kitten")?;
    let token = hex::encode(token_bytes);
    let mut command = Command::new(python(bundle));
    command
        .args(["-I", "-B"])
        .arg(bundle.join("worker.py"))
        .env("HIVE_KITTEN_TOKEN", &token)
        .env("HF_HUB_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("No se pudo iniciar Kitten: {e}"))?;
    let stdin = child.stdin.take().ok_or("Kitten no abrió su entrada")?;
    let stdout = child.stdout.take().ok_or("Kitten no abrió su salida")?;
    // Read the one startup line on a thread so a stuck worker cannot hang the gateway.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).take(8192).read_line(&mut line);
        let _ = sender.send(line);
    });
    let line = match receiver.recv_timeout(STARTUP_TIMEOUT) {
        Ok(line) if !line.trim().is_empty() => line,
        Ok(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Kitten terminó antes de cargar el modelo".into());
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Kitten tardó demasiado en cargar el modelo".into());
        }
    };
    let parsed = serde_json::from_str::<Value>(&line).ok();
    let port = parsed
        .as_ref()
        .and_then(|v| v["port"].as_u64())
        .filter(|p| (1..=65535).contains(p))
        .map(|p| p as u16);
    let voices: Vec<(String, String)> = parsed
        .as_ref()
        .and_then(|v| v["voices"].as_object())
        .map(|map| {
            map.iter()
                .filter_map(|(id, name)| Some((id.clone(), name.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let (Some(port), true) = (port, voices.iter().any(|(id, _)| id == DEFAULT_VOICE)) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Respuesta de inicio de Kitten inválida".into());
    };
    Ok(Started {
        child,
        stdin,
        server: Server {
            port,
            token,
            voices,
        },
    })
}

fn fail(inner: &Arc<Mutex<Inner>>, epoch: u64, message: String) {
    if let Ok(mut state) = inner.lock()
        && state.epoch == epoch
    {
        state.phase = Phase::Error;
        state.error = Some(message);
        state.working = false;
    }
}

/// Install (if needed) and start, on a thread: the request that asked does not wait for it.
fn start(app: &App) -> bool {
    let inner = app.kitten.inner.clone();
    let epoch = {
        let Ok(mut state) = inner.lock() else {
            return false;
        };
        if state.working || state.child.is_some() {
            return false;
        }
        state.working = true;
        state.error = None;
        let target = bundle(&root(app));
        state.phase = if installed(&target) {
            Phase::Starting
        } else {
            Phase::Installing
        };
        state.epoch
    };
    let root = root(app);
    std::thread::spawn(move || {
        let target = bundle(&root);
        if !installed(&target)
            && let Err(error) = crate::integrations::blocking(install(root.clone()))
        {
            return fail(&inner, epoch, error.to_string());
        }
        if let Ok(mut state) = inner.lock() {
            if state.epoch != epoch {
                return;
            }
            state.phase = Phase::Starting;
        }
        match launch(&target) {
            Ok(mut started) => {
                if let Ok(mut state) = inner.lock()
                    && state.epoch == epoch
                {
                    state.child = Some(started.child);
                    state.stdin = Some(started.stdin);
                    state.server = Some(started.server);
                    state.phase = Phase::Ready;
                    state.working = false;
                    return;
                }
                // Stopped while it was loading: do not leave it running.
                drop(started.stdin);
                let _ = started.child.kill();
                let _ = started.child.wait();
            }
            Err(error) => fail(&inner, epoch, error.to_string()),
        }
    });
    true
}

fn stop(app: &App) {
    let child = {
        let Ok(mut state) = app.kitten.inner.lock() else {
            return;
        };
        state.epoch += 1;
        state.phase = Phase::Stopped;
        state.error = None;
        state.working = false;
        state.server = None;
        state.stdin = None;
        state.child.take()
    };
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Start the worker at boot only if it is already installed (never a download nobody asked for).
pub(crate) fn autostart(app: &App) {
    if installed(&bundle(&root(app))) {
        start(app);
    }
}

fn voices_of(state: &Inner) -> Vec<Value> {
    state
        .server
        .as_ref()
        .map(|s| {
            s.voices
                .iter()
                .map(|(id, name)| {
                    json!({"id":id,"name":if id == DEFAULT_VOICE {"Lucía"} else {name.as_str()}})
                })
                .collect()
        })
        .unwrap_or_default()
}

fn status(app: &App) -> Value {
    let installed = installed(&bundle(&root(app)));
    let Ok(mut state) = app.kitten.inner.lock() else {
        return json!({"phase":"error","installed":installed,"running":false,"error":"Estado de Kitten bloqueado"});
    };
    // The worker died by itself: say so instead of claiming it is ready.
    if state.phase == Phase::Ready
        && let Some(child) = state.child.as_mut()
        && let Ok(Some(code)) = child.try_wait()
    {
        state.child = None;
        state.stdin = None;
        state.server = None;
        state.phase = Phase::Error;
        state.error = Some(format!(
            "Kitten se detuvo (código {})",
            code.code().unwrap_or(-1)
        ));
    }
    json!({"phase":state.phase.name(),"installed":installed,
        "running":state.phase == Phase::Ready,"installing":state.phase == Phase::Installing,
        "modelId":MODEL,"error":state.error,"voices":voices_of(&state),"service":"gateway-native"})
}

async fn synthesize(port: u16, token: String, text: String, voice: String) -> Result<Value> {
    let response = client()?
        .post(format!("http://127.0.0.1:{port}/tts"))
        .header("Authorization", token)
        .timeout(Duration::from_secs(30))
        .json(&json!({"text":text,"voice":voice}))
        .send()
        .await
        .map_err(|_| "No se pudo sintetizar con Kitten")?;
    if !response.status().is_success() {
        return Err("No se pudo sintetizar con Kitten".into());
    }
    let bytes = crate::integrations::limited(response, MAX_AUDIO_BYTES).await?;
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Kitten no produjo audio WAV válido".into());
    }
    Ok(json!({"ok":true,"audio":STANDARD.encode(bytes),"mime":"audio/wav"}))
}

/// The WAV of `text` spoken by the running local voice (`voice`, or the default one).
pub(crate) async fn speak(app: &App, text: &str, voice: Option<&str>) -> Result<Vec<u8>> {
    use base64::Engine as _;
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!("Escribe de 1 a {MAX_TEXT_CHARS} caracteres para la voz").into());
    }
    let voice = voice
        .map(|v| v.trim().to_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_VOICE.to_owned());
    let (port, token) = {
        let state = app
            .kitten
            .inner
            .lock()
            .map_err(|_| "Estado de Kitten bloqueado")?;
        match &state.server {
            None => {
                return Err(state
                    .error
                    .clone()
                    .unwrap_or_else(|| "Kitten TTS aún no está listo".into())
                    .into());
            }
            Some(server) if !server.voices.iter().any(|(id, _)| *id == voice) => {
                return Err("Voz de Kitten desconocida".into());
            }
            Some(server) => (server.port, server.token.clone()),
        }
    };
    let reply = synthesize(port, token, text.to_owned(), voice).await?;
    let audio = reply["audio"].as_str().ok_or("Kitten no devolvió audio")?;
    Ok(base64::engine::general_purpose::STANDARD.decode(audio)?)
}

pub(crate) fn route(
    app: &App,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Option<(u16, Value)>> {
    let Some(operation) = path.strip_prefix("/api/tts-local/") else {
        return Ok(None);
    };
    Ok(Some(match (method, operation) {
        ("GET", "status") => (200, status(app)),
        ("GET", "voices") => {
            let state = app
                .kitten
                .inner
                .lock()
                .map_err(|_| "Estado de Kitten bloqueado")?;
            (200, json!({"voices":voices_of(&state)}))
        }
        ("POST", "start" | "install") => {
            start(app);
            (200, json!({"started":true,"status":status(app)}))
        }
        ("POST", "stop") => {
            stop(app);
            (200, json!({"stopped":true,"status":status(app)}))
        }
        ("POST", "speak") => {
            let doc: Value = serde_json::from_slice(body)?;
            let text = doc["text"]
                .as_str()
                .map(str::trim)
                .unwrap_or_default()
                .to_owned();
            if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
                return Ok(Some((
                    400,
                    json!({"ok":false,"error":format!("Escribe de 1 a {MAX_TEXT_CHARS} caracteres para la voz")}),
                )));
            }
            let voice = doc["voice"]
                .as_str()
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| DEFAULT_VOICE.to_owned());
            let target = {
                let state = app
                    .kitten
                    .inner
                    .lock()
                    .map_err(|_| "Estado de Kitten bloqueado")?;
                match &state.server {
                    None => {
                        return Ok(Some((
                            503,
                            json!({"ok":false,"error":state.error.clone().unwrap_or_else(|| "Kitten TTS aún no está listo".into())}),
                        )));
                    }
                    Some(server) if !server.voices.iter().any(|(id, _)| *id == voice) => {
                        return Ok(Some((
                            400,
                            json!({"ok":false,"error":"Voz de Kitten desconocida"}),
                        )));
                    }
                    Some(server) => (server.port, server.token.clone()),
                }
            };
            match crate::integrations::blocking(synthesize(target.0, target.1, text, voice)) {
                Ok(audio) => (200, audio),
                Err(error) => (503, json!({"ok":false,"error":error.to_string()})),
            }
        }
        _ => (404, json!({"error":"Operación de voz local desconocida"})),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[cfg(unix)]
    fn fake_bundle(root: &Path, port: u16, token_file: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let target = bundle(root);
        std::fs::create_dir_all(target.join("model")).unwrap();
        std::fs::create_dir_all(target.join("python/bin")).unwrap();
        for file in [
            "worker.py",
            "model/config.json",
            "model/vocab.json",
            "model/voices_es.npz",
            "model/kitten_tts_2_mini_int4.onnx",
        ] {
            std::fs::write(target.join(file), "x").unwrap();
        }
        // A worker that behaves like the real one: says where it listens, keeps running until stdin closes.
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"$HIVE_KITTEN_TOKEN\" > '{}'\necho '{{\"port\":{port},\"voices\":{{\"lucia\":\"Lucia\",\"sofia\":\"Sofia\"}}}}'\ncat > /dev/null\n",
            token_file.display()
        );
        let path = python(&target);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        target
    }

    /// A TTS endpoint that records the Authorization it saw and answers a tiny WAV.
    fn fake_tts() -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buffer = vec![0u8; 8192];
            let mut read = 0;
            loop {
                let n = socket.read(&mut buffer[read..]).unwrap();
                read += n;
                let text = String::from_utf8_lossy(&buffer[..read]).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if read >= end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let mut wav = vec![0u8; 46];
            wav[..4].copy_from_slice(b"RIFF");
            wav[8..12].copy_from_slice(b"WAVE");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                wav.len()
            );
            socket.write_all(head.as_bytes()).unwrap();
            socket.write_all(&wav).unwrap();
            request
        });
        (port, handle)
    }

    fn wait_for(app: &App, phase: &str) -> Value {
        for _ in 0..200 {
            let status = status(app);
            if status["phase"] == phase {
                return status;
            }
            assert_ne!(status["phase"], "error", "{status}");
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("Kitten no llegó a {phase}");
    }

    #[cfg(unix)]
    #[test]
    fn it_starts_a_worker_speaks_through_it_and_stops_it() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        let (port, tts) = fake_tts();
        let token_file = home.path().join("token-seen");
        fake_bundle(&root(&app), port, &token_file);

        // Nothing starts by itself until asked; the state says so.
        assert_eq!(status(&app)["phase"], "stopped");
        assert_eq!(status(&app)["installed"], true);
        let (code, body) = route(&app, "POST", "/api/tts-local/speak", br#"{"text":"Hola"}"#)
            .unwrap()
            .unwrap();
        assert_eq!((code, body["ok"].clone()), (503, json!(false)));

        let (code, started) = route(&app, "POST", "/api/tts-local/start", b"{}")
            .unwrap()
            .unwrap();
        assert_eq!((code, started["started"].clone()), (200, json!(true)));
        let ready = wait_for(&app, "ready");
        assert_eq!(ready["running"], true);
        assert_eq!(ready["modelId"], "kitten-tts-2-mini");
        let voices = route(&app, "GET", "/api/tts-local/voices", b"")
            .unwrap()
            .unwrap()
            .1;
        assert!(
            voices["voices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "lucia" && v["name"] == "Lucía")
        );
        // A second start while running does nothing.
        assert!(!start(&app));

        let (code, speech) = route(
            &app,
            "POST",
            "/api/tts-local/speak",
            br#"{"text":"Hola, soy Hive","voice":"Lucia"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(code, 200, "{speech}");
        assert_eq!(speech["mime"], "audio/wav");
        assert_eq!(
            STANDARD
                .decode(speech["audio"].as_str().unwrap())
                .unwrap()
                .len(),
            46
        );
        // The worker got a random token through its environment, and the request carried that same token.
        let token = std::fs::read_to_string(&token_file).unwrap();
        assert_eq!(token.len(), 48);
        let request = tts.join().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("post /tts "));
        assert!(request.contains(&format!("authorization: {token}")));
        assert!(request.contains("\"voice\":\"lucia\"") && request.contains("hola, soy hive"));

        // Unknown voices and empty text are refused before reaching the worker.
        assert_eq!(
            route(
                &app,
                "POST",
                "/api/tts-local/speak",
                br#"{"text":"x","voice":"zzz"}"#
            )
            .unwrap()
            .unwrap()
            .0,
            400
        );
        assert_eq!(
            route(&app, "POST", "/api/tts-local/speak", br#"{"text":"  "}"#)
                .unwrap()
                .unwrap()
                .0,
            400
        );

        let (code, stopped) = route(&app, "POST", "/api/tts-local/stop", b"{}")
            .unwrap()
            .unwrap();
        assert_eq!(code, 200);
        assert_eq!(stopped["status"]["phase"], "stopped");
        assert!(app.kitten.inner.lock().unwrap().child.is_none());
    }

    #[test]
    fn a_missing_package_is_reported_not_guessed_and_removed_routes_are_gone() {
        let home = tempfile::tempdir().unwrap();
        crate::server::tests::seed(home.path(), "http://127.0.0.1:9/v1");
        let app = App::open(home.path().to_owned()).unwrap();
        // Piper's endpoints that no longer exist.
        for operation in ["models", "models/download", "logs", "config"] {
            let method = if operation == "models" || operation == "logs" {
                "GET"
            } else {
                "POST"
            };
            assert_eq!(
                route(&app, method, &format!("/api/tts-local/{operation}"), b"{}")
                    .unwrap()
                    .unwrap()
                    .0,
                404,
                "{operation}"
            );
        }
        assert!(route(&app, "GET", "/api/other", b"").unwrap().is_none());
        assert_eq!(status(&app)["installed"], false);
    }

    #[test]
    fn the_platform_table_covers_what_the_release_publishes() {
        assert_eq!(PLATFORMS.len(), 5);
        for (key, file, triple, sha) in PLATFORMS {
            assert_eq!(file, format!("hive-kitten-{key}.tar.gz"));
            assert!(triple.contains('-') && sha.len() == 64, "{key}");
        }
        assert_eq!(first_word("abc  file.tar.gz\n"), "abc");
    }
}
