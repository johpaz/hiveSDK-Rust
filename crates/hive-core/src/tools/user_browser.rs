//! The person's own browser (Brave, Chrome, Chromium or Edge), **with its window visible**, driven
//! over the Chrome DevTools Protocol: the person watches the agent browse and can take over at any
//! moment. Tools are `browser_*`.
//!
//! - **Found, not downloaded.** Native installs and, on Linux, Flatpak apps; macOS and Windows in
//!   their usual folders. An explicit `executable` wins. Nothing is installed.
//! - **A profile of its own.** Hive uses a separate profile (by default `~/.hive/browser-profile/<kind>`,
//!   inside the app's own folder for a Flatpak) that persists: the person signs in there to what the
//!   agent may use, and their everyday profile, passwords and cookies stay out of reach. Chrome 136+
//!   refuses remote debugging on the default profile anyway.
//! - **One window, reused.** If the Hive profile is already open with debugging, it is reused, so a
//!   restart of the host does not open a second window; closing the tools leaves the window open.
//! - **Real input.** Clicks and keys go through `Input.dispatch*` at the element's position, so the
//!   page sees what a person would do (and the person sees it happen).
//! - **Nothing replayed.** A timeout, a cancellation or a lost connection drops the connection; a
//!   click or keypress that was interrupted is reported as uncertain and never repeated.
//! - **Allowed hosts.** With `allowed_hosts`, navigation is refused elsewhere and a page that ends
//!   up elsewhere is left for `about:blank`. Only http(s) can be opened by the model.
//! - **Live view.** After each action a small JPEG of the page, its address and the action are kept
//!   for the host ([`NativeTools::browser_live`](super::NativeTools::browser_live)); it never goes to
//!   the model on its own.
use super::{Inner, invalid};
use crate::{Error, Result, browser::Browser, media, provider::CancellationToken};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BrowserKind {
    /// The first installed of Brave, Chrome, Chromium and Edge.
    #[default]
    Auto,
    Brave,
    Chrome,
    Chromium,
    Edge,
}

impl BrowserKind {
    fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Brave => "brave",
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Edge => "edge",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automático",
            Self::Brave => "Brave",
            Self::Chrome => "Google Chrome",
            Self::Chromium => "Chromium",
            Self::Edge => "Microsoft Edge",
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserBrowserPolicy {
    pub browser: BrowserKind,
    /// An explicit browser binary (absolute); wins over the search.
    pub executable: Option<PathBuf>,
    /// Absolute folder of Hive's profile; see the module docs for the default.
    pub profile_dir: Option<PathBuf>,
    /// Hosts the model may open (`example.com` also allows its subdomains); empty: any.
    pub allowed_hosts: Vec<String>,
    /// How long the window may take to open.
    pub start_timeout_ms: u64,
    pub call_timeout_ms: u64,
    /// Longest page text a snapshot returns.
    pub max_text_chars: usize,
}

impl Default for UserBrowserPolicy {
    fn default() -> Self {
        Self {
            browser: BrowserKind::Auto,
            executable: None,
            profile_dir: None,
            allowed_hosts: Vec::new(),
            start_timeout_ms: 30_000,
            call_timeout_ms: 30_000,
            max_text_chars: 12_000,
        }
    }
}

impl UserBrowserPolicy {
    pub(super) fn validate(&self) -> Result<()> {
        if !(1_000..=120_000).contains(&self.start_timeout_ms)
            || !(1_000..=120_000).contains(&self.call_timeout_ms)
        {
            return Err(invalid(
                "browser timeouts must be between 1000 and 120000 ms",
            ));
        }
        if !(500..=100_000).contains(&self.max_text_chars) {
            return Err(invalid(
                "browser.max_text_chars must be between 500 and 100000",
            ));
        }
        for path in [&self.executable, &self.profile_dir].into_iter().flatten() {
            if !path.is_absolute() {
                return Err(invalid("browser paths must be absolute"));
            }
        }
        if self
            .allowed_hosts
            .iter()
            .any(|h| h.is_empty() || h.len() > 253 || h.contains(['/', ':', ' ', '*']))
        {
            return Err(invalid("browser.allowed_hosts must be plain host names"));
        }
        Ok(())
    }
}

/// An installed browser that can be driven.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Install {
    pub kind: BrowserKind,
    /// Program and the arguments that come before the browser's own (`flatpak run <id>`).
    pub command: Vec<String>,
    /// The Flatpak app id, when it is one: the profile must live inside the app's folder.
    pub flatpak: Option<&'static str>,
}

impl Install {
    fn describe(&self) -> Value {
        json!({"kind":self.kind.name(),"name":self.kind.label(),
            "how": if self.flatpak.is_some() { "flatpak" } else { "native" },
            "program": self.command.join(" ")})
    }
}

const KINDS: [BrowserKind; 4] = [
    BrowserKind::Brave,
    BrowserKind::Chrome,
    BrowserKind::Chromium,
    BrowserKind::Edge,
];

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn in_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Every browser this machine has, in preference order (Brave, Chrome, Chromium, Edge).
pub(crate) fn installs() -> Vec<Install> {
    let mut found = Vec::new();
    for kind in KINDS {
        #[cfg(target_os = "linux")]
        {
            let (bins, app): (&[&str], &'static str) = match kind {
                BrowserKind::Brave => (
                    &["brave-browser", "brave-browser-stable", "brave"],
                    "com.brave.Browser",
                ),
                BrowserKind::Chrome => (
                    &["google-chrome-stable", "google-chrome"],
                    "com.google.Chrome",
                ),
                BrowserKind::Chromium => {
                    (&["chromium", "chromium-browser"], "org.chromium.Chromium")
                }
                _ => (
                    &["microsoft-edge-stable", "microsoft-edge"],
                    "com.microsoft.Edge",
                ),
            };
            if let Some(bin) = bins.iter().find_map(|b| in_path(b)) {
                found.push(Install {
                    kind,
                    command: vec![bin.display().to_string()],
                    flatpak: None,
                });
            } else {
                let installed = [PathBuf::from("/var/lib/flatpak/app")]
                    .into_iter()
                    .chain(home().map(|h| h.join(".local/share/flatpak/app")))
                    .any(|dir| dir.join(app).join("current").exists());
                if installed && in_path("flatpak").is_some() {
                    found.push(Install {
                        kind,
                        command: vec!["flatpak".into(), "run".into(), app.into()],
                        flatpak: Some(app),
                    });
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            let app = match kind {
                BrowserKind::Brave => "Brave Browser",
                BrowserKind::Chrome => "Google Chrome",
                BrowserKind::Chromium => "Chromium",
                _ => "Microsoft Edge",
            };
            let candidates = [PathBuf::from("/Applications")]
                .into_iter()
                .chain(home().map(|h| h.join("Applications")))
                .map(|dir| dir.join(format!("{app}.app/Contents/MacOS/{app}")));
            if let Some(bin) = candidates.into_iter().find(|p| p.is_file()) {
                found.push(Install {
                    kind,
                    command: vec![bin.display().to_string()],
                    flatpak: None,
                });
            }
        }
        #[cfg(windows)]
        {
            let rel = match kind {
                BrowserKind::Brave => r"BraveSoftware\Brave-Browser\Application\brave.exe",
                BrowserKind::Chrome => r"Google\Chrome\Application\chrome.exe",
                BrowserKind::Chromium => r"Chromium\Application\chrome.exe",
                _ => r"Microsoft\Edge\Application\msedge.exe",
            };
            let bin = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
                .into_iter()
                .filter_map(std::env::var_os)
                .map(|dir| PathBuf::from(dir).join(rel))
                .find(|p| p.is_file());
            if let Some(bin) = bin {
                found.push(Install {
                    kind,
                    command: vec![bin.display().to_string()],
                    flatpak: None,
                });
            }
        }
        let _ = kind;
    }
    found
}

/// The install the policy asks for.
fn pick(policy: &UserBrowserPolicy) -> Result<Install> {
    if let Some(bin) = &policy.executable {
        if !bin.is_file() {
            return Err(Error::State(format!(
                "BROWSER_NOT_FOUND: {} does not exist",
                bin.display()
            )));
        }
        let kind = if policy.browser == BrowserKind::Auto {
            BrowserKind::Chromium
        } else {
            policy.browser
        };
        return Ok(Install {
            kind,
            command: vec![bin.display().to_string()],
            flatpak: None,
        });
    }
    let all = installs();
    all.iter()
        .find(|i| policy.browser == BrowserKind::Auto || i.kind == policy.browser)
        .cloned()
        .ok_or_else(|| {
            let have: Vec<&str> = all.iter().map(|i| i.kind.label()).collect();
            Error::State(format!(
                "BROWSER_NOT_FOUND: {} is not installed on this computer{}",
                if policy.browser == BrowserKind::Auto {
                    "no Chromium-based browser (Brave, Chrome, Chromium, Edge)".to_string()
                } else {
                    policy.browser.label().to_string()
                },
                if have.is_empty() {
                    String::new()
                } else {
                    format!("; found: {}", have.join(", "))
                }
            ))
        })
}

/// Hive's own profile for that install.
fn profile_dir(policy: &UserBrowserPolicy, install: &Install) -> Result<PathBuf> {
    if let Some(dir) = &policy.profile_dir {
        return Ok(dir.clone());
    }
    let home =
        home().ok_or_else(|| Error::State("no home folder for the browser profile".into()))?;
    Ok(match install.flatpak {
        // A Flatpak app only sees its own folder, which has the same path inside and outside.
        Some(app) => home
            .join(".var/app")
            .join(app)
            .join("data/hive-browser-profile"),
        None => home.join(".hive/browser-profile").join(install.kind.name()),
    })
}

/// The port of a browser already running with this profile and debugging, if it answers.
async fn running_port(profile: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let port: u16 = text.lines().next()?.trim().parse().ok()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(800))
        .build()
        .ok()?;
    client
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
        .ok()?
        .status()
        .is_success()
        .then_some(port)
}

/// Open the window (or find it open) and return its DevTools port.
async fn launch(policy: &UserBrowserPolicy) -> Result<(u16, Install)> {
    let install = pick(policy)?;
    let profile = profile_dir(policy, &install)?;
    if let Some(port) = running_port(&profile).await {
        return Ok((port, install));
    }
    if signing_in(&profile) {
        return Err(Error::State(format!(
            "BROWSER_SIGNING_IN: the Hive window of {} is open without debugging, for the person to sign in. Ask them to close that window when they are done; then try again",
            install.kind.label()
        )));
    }
    std::fs::create_dir_all(&profile)
        .map_err(|e| Error::State(format!("cannot create the browser profile folder ({e})")))?;
    let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
    let (program, prefix) = install.command.split_first().expect("non-empty command");
    let mut command = std::process::Command::new(program);
    command
        .args(prefix)
        .arg("--remote-debugging-port=0")
        .arg("--remote-allow-origins=http://127.0.0.1")
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "about:blank",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // The window belongs to the person: it outlives these tools and the host.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| {
        Error::State(format!(
            "BROWSER_START_FAILED: {} ({e})",
            install.kind.label()
        ))
    })?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    let deadline = Instant::now() + Duration::from_millis(policy.start_timeout_ms);
    while Instant::now() < deadline {
        if let Some(port) = running_port(&profile).await {
            return Ok((port, install));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(Error::State(format!(
        "BROWSER_START_FAILED: {} did not open its debugging port in time. If that profile is already open in a window without debugging, close it and try again",
        install.kind.label()
    )))
}

/// The WebSocket of the page to drive: the first ordinary tab, or a new one.
async fn page_socket(port: u16) -> Result<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| Error::State(e.to_string()))?;
    let base = format!("http://127.0.0.1:{port}");
    let list: Value = client
        .get(format!("{base}/json/list"))
        .send()
        .await
        .map_err(|e| Error::State(format!("BROWSER_ERROR: {e}")))?
        .json()
        .await
        .map_err(|e| Error::State(format!("BROWSER_ERROR: {e}")))?;
    let page = list.as_array().into_iter().flatten().find(|t| {
        t["type"] == "page"
            && t["url"].as_str().is_some_and(|u| {
                !u.starts_with("devtools://") && !u.starts_with("chrome-extension://")
            })
    });
    let page = match page {
        Some(page) => page.clone(),
        None => client
            .put(format!("{base}/json/new?about:blank"))
            .send()
            .await
            .map_err(|e| Error::State(format!("BROWSER_ERROR: {e}")))?
            .json()
            .await
            .map_err(|e| Error::State(format!("BROWSER_ERROR: {e}")))?,
    };
    page["webSocketDebuggerUrl"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::State("BROWSER_ERROR: the tab has no debugging address".into()))
}

struct Session {
    page: Arc<Browser>,
    kind: BrowserKind,
}

/// What the host shows of the browser: the last view of the page and what the agent did.
#[derive(Default)]
struct Live {
    jpeg: Option<String>,
    url: String,
    title: String,
    action: String,
    at: Option<Instant>,
    seq: u64,
}

#[derive(Default)]
pub(crate) struct State {
    session: tokio::sync::Mutex<Option<Session>>,
    stopped: AtomicBool,
    /// The connection in use, so the host's stop can cut the action in progress.
    current: Mutex<Option<Arc<Browser>>>,
    live: Mutex<Live>,
}

impl State {
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(page) = self.current.lock().ok().and_then(|c| c.clone()) {
            page.cancel();
        }
    }
    pub(crate) fn resume(&self) {
        self.stopped.store(false, Ordering::SeqCst);
    }
    /// `{stopped, active, url, title, action, action_ms, seq, image?:{mime_type,data}}`.
    pub(crate) fn live(&self, with_image: bool) -> Value {
        let Ok(live) = self.live.lock() else {
            return json!({"active":false});
        };
        let ago = live.at.map(|t| t.elapsed().as_millis() as u64);
        let mut out = json!({"stopped":self.stopped.load(Ordering::SeqCst),
            "active": ago.is_some_and(|ms| ms < 45_000),
            "url":live.url,"title":live.title,"action":live.action,"action_ms":ago,"seq":live.seq});
        if with_image && let Some(jpeg) = &live.jpeg {
            out["image"] = json!({"mime_type":"image/jpeg","data":jpeg});
        }
        out
    }
    /// Let go of the connection; the window stays open.
    pub(crate) async fn shutdown(&self) {
        if let Some(session) = self.session.lock().await.take() {
            session.page.close().await;
        }
    }
}

pub(super) fn specs(
    _policy: &UserBrowserPolicy,
) -> Vec<(&'static str, &'static str, Value, Vec<&'static str>)> {
    let target = json!({
        "ref":{"type":"string","maxLength":16,"description":"An element ref (e3) from the last browser_snapshot."},
        "selector":{"type":"string","maxLength":512,"description":"A CSS selector, when there is no ref."}});
    let with = |extra: Value| {
        let mut props = target.clone();
        props
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        props
    };
    vec![
        (
            "browser_navigate",
            "Open an http(s) address in the person's browser (a visible window they are watching) and wait for it to load. Returns the final address and title.",
            json!({"url":{"type":"string","minLength":1,"maxLength":4096}}),
            vec!["url"],
        ),
        (
            "browser_snapshot",
            "Read the current page: address, title, visible text and the interactive elements, each with a ref (e3) to use in browser_click and browser_type. Refs are valid until the page changes: take a new snapshot after navigating or clicking.",
            json!({}),
            vec![],
        ),
        (
            "browser_click",
            "Click an element (by ref or selector) as a person would, then wait for the page to settle.",
            target.clone(),
            vec![],
        ),
        (
            "browser_type",
            "Type into a field (by ref or selector): it is focused, emptied unless clear is false, and the text typed. With submit, Enter is pressed afterwards.",
            with(
                json!({"text":{"type":"string","maxLength":5000},"clear":{"type":"boolean"},"submit":{"type":"boolean"}}),
            ),
            vec!["text"],
        ),
        (
            "browser_press_key",
            "Press one key on the focused element: Enter, Tab, Escape, Backspace, Delete, Space, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, PageUp, PageDown, Home or End.",
            json!({"key":{"type":"string","enum":["Enter","Tab","Escape","Backspace","Delete","Space","ArrowUp","ArrowDown","ArrowLeft","ArrowRight","PageUp","PageDown","Home","End"]}}),
            vec!["key"],
        ),
        (
            "browser_scroll",
            "Scroll the page by pixels (positive dy: down).",
            json!({"dy":{"type":"integer","minimum":-20000,"maximum":20000},"dx":{"type":"integer","minimum":-20000,"maximum":20000}}),
            vec![],
        ),
        (
            "browser_back",
            "Go back to the previous page.",
            json!({}),
            vec![],
        ),
        (
            "browser_screenshot",
            "See the visible part of the page as an image (for layouts, images, captchas or anything the text snapshot misses).",
            json!({}),
            vec![],
        ),
        (
            "browser_wait",
            "Wait for the page (at most 10 seconds).",
            json!({"ms":{"type":"integer","minimum":1,"maximum":10000}}),
            vec!["ms"],
        ),
    ]
}

fn host_allowed(policy: &UserBrowserPolicy, url: &str) -> bool {
    if policy.allowed_hosts.is_empty() || url == "about:blank" {
        return true;
    }
    let Some(host) = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    else {
        return false;
    };
    policy.allowed_hosts.iter().any(|allowed| {
        let allowed = allowed.to_ascii_lowercase();
        host == allowed || host.ends_with(&format!(".{allowed}"))
    })
}

/// Script that marks the visible interactive elements with `data-hive-ref` and describes the page.
const SNAPSHOT_JS: &str = r#"(() => {
  const max = __MAX__;
  document.querySelectorAll('[data-hive-ref]').forEach(e => e.removeAttribute('data-hive-ref'));
  const sel = 'a[href],button,input:not([type=hidden]),textarea,select,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[contenteditable=""],[contenteditable=true],summary';
  const out = [];
  let n = 0;
  for (const e of document.querySelectorAll(sel)) {
    const r = e.getBoundingClientRect();
    const st = getComputedStyle(e);
    if (r.width < 2 || r.height < 2 || st.visibility === 'hidden' || st.display === 'none') continue;
    n += 1;
    const ref = 'e' + n;
    e.setAttribute('data-hive-ref', ref);
    const label = (e.getAttribute('aria-label') || e.innerText || e.value || e.placeholder || e.title || e.alt || '').trim().replace(/\s+/g, ' ').slice(0, 80);
    const item = {ref, tag: e.tagName.toLowerCase()};
    if (e.type && e.tagName !== 'BUTTON') item.type = e.type;
    if (label) item.label = label;
    if (e.name) item.name = e.name;
    if (e.href) item.href = String(e.href).slice(0, 200);
    if (r.bottom < 0 || r.top > innerHeight) item.offscreen = true;
    out.push(item);
    if (out.length >= 150) break;
  }
  const text = (document.body ? document.body.innerText : '').replace(/\n{3,}/g, '\n\n');
  return {url: location.href, title: document.title, text: text.slice(0, max), truncated: text.length > max, elements: out};
})()"#;

/// Script that finds the target, brings it into view and returns its center in viewport pixels.
fn locate_js(arguments: &Value) -> Result<String> {
    let query = match (arguments["ref"].as_str(), arguments["selector"].as_str()) {
        (Some(r), _) if !r.is_empty() => {
            if !r.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(invalid("ref is like e3"));
            }
            format!("[data-hive-ref=\"{r}\"]")
        }
        (_, Some(s)) if !s.is_empty() => s.to_owned(),
        _ => return Err(invalid("give ref (from browser_snapshot) or selector")),
    };
    let query = serde_json::to_string(&query)?;
    Ok(format!(
        "(() => {{ const e = document.querySelector({query}); if (!e) return null; e.scrollIntoView({{block:'center',inline:'center'}}); const r = e.getBoundingClientRect(); return {{x: r.left + r.width/2, y: r.top + r.height/2, w: r.width, h: r.height}}; }})()"
    ))
}

async fn locate(page: &Browser, arguments: &Value) -> Result<(f64, f64)> {
    let at = page.evaluate(&locate_js(arguments)?).await?;
    match (at["x"].as_f64(), at["y"].as_f64()) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => Err(Error::State(
            "BROWSER_ELEMENT_NOT_FOUND: that element is not on the page; take a new browser_snapshot".into(),
        )),
    }
}

async fn click_at(page: &Browser, x: f64, y: f64) -> Result<()> {
    for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
        page.command(
            "Input.dispatchMouseEvent",
            json!({"type":kind,"x":x,"y":y,"button": if kind == "mouseMoved" {"none"} else {"left"},"buttons":buttons,"clickCount":1}),
        )
        .await?;
    }
    Ok(())
}

/// `key`, `code` and Windows virtual key of the keys `browser_press_key` offers.
fn key_codes(key: &str) -> Option<(&'static str, &'static str, u32, Option<&'static str>)> {
    Some(match key {
        "Enter" => ("Enter", "Enter", 13, Some("\r")),
        "Tab" => ("Tab", "Tab", 9, None),
        "Escape" => ("Escape", "Escape", 27, None),
        "Backspace" => ("Backspace", "Backspace", 8, None),
        "Delete" => ("Delete", "Delete", 46, None),
        "Space" => (" ", "Space", 32, Some(" ")),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38, None),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40, None),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39, None),
        "PageUp" => ("PageUp", "PageUp", 33, None),
        "PageDown" => ("PageDown", "PageDown", 34, None),
        "Home" => ("Home", "Home", 36, None),
        "End" => ("End", "End", 35, None),
        _ => return None,
    })
}

async fn press(page: &Browser, key: &str) -> Result<()> {
    let (key, code, vk, text) = key_codes(key).ok_or_else(|| invalid("unsupported key"))?;
    let mut down = json!({"type": if text.is_some() {"keyDown"} else {"rawKeyDown"},"key":key,"code":code,"windowsVirtualKeyCode":vk});
    if let Some(text) = text {
        down["text"] = json!(text);
    }
    page.command("Input.dispatchKeyEvent", down).await?;
    page.command(
        "Input.dispatchKeyEvent",
        json!({"type":"keyUp","key":key,"code":code,"windowsVirtualKeyCode":vk}),
    )
    .await?;
    Ok(())
}

/// Give a navigation time to start, then wait for the document to be complete (or 10 s).
async fn settle(page: &Browser) {
    tokio::time::sleep(Duration::from_millis(250)).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        // While a new document replaces the old one the call can fail: that is "not ready yet".
        if page
            .evaluate("document.readyState")
            .await
            .ok()
            .as_ref()
            .and_then(Value::as_str)
            == Some("complete")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

async fn location(page: &Browser) -> (String, String) {
    let here = page
        .evaluate("({url: location.href, title: document.title})")
        .await
        .unwrap_or_default();
    (
        here["url"].as_str().unwrap_or_default().to_owned(),
        here["title"].as_str().unwrap_or_default().to_owned(),
    )
}

/// After an action that may have changed page: refuse a host that is not allowed.
async fn check_host(policy: &UserBrowserPolicy, page: &Browser) -> Result<(String, String)> {
    let (url, title) = location(page).await;
    if !host_allowed(policy, &url) {
        let _ = page.navigate("about:blank").await;
        return Err(Error::State(format!(
            "BROWSER_HOST_NOT_ALLOWED: the page went to {url}, which is not in the allowed hosts; it was closed"
        )));
    }
    Ok((url, title))
}

/// A small view of the page for the host's live panel (never sent to the model by itself).
async fn record_live(state: &State, page: &Browser, action: &str) {
    let (url, title) = location(page).await;
    let width = page
        .evaluate("innerWidth")
        .await
        .ok()
        .and_then(|v| v.as_f64())
        .filter(|w| *w > 0.0)
        .unwrap_or(1280.0);
    let height = page
        .evaluate("innerHeight")
        .await
        .ok()
        .and_then(|v| v.as_f64())
        .filter(|h| *h > 0.0)
        .unwrap_or(800.0);
    let scale = (720.0 / width).min(1.0);
    let jpeg = page
        .command(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":55,"clip":{"x":0,"y":0,"width":width,"height":height,"scale":scale}}),
        )
        .await
        .ok()
        .and_then(|r| r["data"].as_str().map(str::to_owned));
    if let Ok(mut live) = state.live.lock() {
        if jpeg.is_some() {
            live.jpeg = jpeg;
        }
        live.url = url;
        live.title = title;
        live.action = action.to_owned();
        live.at = Some(Instant::now());
        live.seq += 1;
    }
}

fn describe(name: &str, arguments: &Value) -> String {
    let target = arguments["ref"]
        .as_str()
        .or(arguments["selector"].as_str())
        .unwrap_or_default();
    match name {
        "browser_navigate" => format!("Abriendo {}", arguments["url"].as_str().unwrap_or_default()),
        "browser_snapshot" => "Leyendo la página".into(),
        "browser_click" => format!("Haciendo clic en {target}"),
        "browser_type" => format!("Escribiendo en {target}"),
        "browser_press_key" => {
            format!("Pulsando {}", arguments["key"].as_str().unwrap_or_default())
        }
        "browser_scroll" => "Desplazando la página".into(),
        "browser_back" => "Volviendo atrás".into(),
        "browser_screenshot" => "Mirando la página".into(),
        _ => "Esperando".into(),
    }
}

async fn connect(policy: &UserBrowserPolicy) -> Result<Session> {
    let (port, install) = launch(policy).await?;
    let socket = page_socket(port).await?;
    let page = Browser::connect(&socket, policy.call_timeout_ms).await?;
    Ok(Session {
        page,
        kind: install.kind,
    })
}

/// For the host: open the window (for the person to sign in, say) without the agent doing anything.
pub(crate) async fn open(inner: &Inner) -> Result<Value> {
    let policy = inner
        .user_browser
        .as_ref()
        .ok_or_else(|| invalid("browser tools are disabled"))?;
    let state = &inner.user_browser_state;
    let mut slot = state.session.lock().await;
    if slot.is_none() {
        *slot = Some(connect(policy).await?);
    }
    let session = slot.as_ref().expect("connected");
    let _ = session.page.command("Page.bringToFront", json!({})).await;
    Ok(json!({"ok":true,"browser":session.kind.label()}))
}

/// Whether a browser has this profile open without debugging: the sign-in window. Only Linux can
/// tell (from the command lines in `/proc`, which also show Flatpak's sandboxed browsers);
/// elsewhere the launch waits for its port and says to close the window.
fn signing_in(profile: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let wanted = format!("--user-data-dir={}", profile.display());
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return false;
        };
        entries.flatten().any(|entry| {
            let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
                return false;
            };
            let args: Vec<&[u8]> = cmdline.split(|b| *b == 0).collect();
            args.contains(&wanted.as_bytes())
                && !args.iter().any(|a| a.starts_with(b"--type="))
                && !args
                    .iter()
                    .any(|a| a.starts_with(b"--remote-debugging-port"))
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile;
        false
    }
}

/// Where the sign-in window opens.
const SIGN_IN_PAGE: &str = "https://accounts.google.com/";

/// For the host: reopen Hive's profile as an ordinary window, without debugging, so the person can
/// sign in. Google (and sites that sign in with it) refuse a browser under remote debugging; the
/// session they start here stays in the profile, and the agent's next action reopens it with
/// debugging. The window with debugging, if open, is closed first (its tabs come back as usual).
/// `{ok, browser, signing_in: true}`.
pub(crate) async fn login(inner: &Inner) -> Result<Value> {
    let policy = inner
        .user_browser
        .as_ref()
        .ok_or_else(|| invalid("browser tools are disabled"))?;
    let state = &inner.user_browser_state;
    let install = pick(policy)?;
    let profile = profile_dir(policy, &install)?;
    let mut slot = state.session.lock().await;
    if let Some(session) = slot.take() {
        session.page.close().await;
    }
    if signing_in(&profile) {
        return Ok(
            json!({"ok":true,"browser":install.kind.label(),"signing_in":true,"already_open":true}),
        );
    }
    if let Some(port) = running_port(&profile).await {
        close_browser(port).await;
        let deadline = Instant::now() + Duration::from_secs(15);
        while running_port(&profile).await.is_some() || browser_running(&profile) {
            if Instant::now() > deadline {
                return Err(Error::State(format!(
                    "BROWSER_START_FAILED: the Hive window of {} did not close; close it and try again",
                    install.kind.label()
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    std::fs::create_dir_all(&profile)
        .map_err(|e| Error::State(format!("cannot create the browser profile folder ({e})")))?;
    let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
    let (program, prefix) = install.command.split_first().expect("non-empty command");
    let mut command = std::process::Command::new(program);
    command
        .args(prefix)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check", SIGN_IN_PAGE])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| {
        Error::State(format!(
            "BROWSER_START_FAILED: {} ({e})",
            install.kind.label()
        ))
    })?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(json!({"ok":true,"browser":install.kind.label(),"signing_in":true}))
}

/// Any browser process (with or without debugging) on this profile, where that can be told.
fn browser_running(profile: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let wanted = format!("--user-data-dir={}", profile.display());
        std::fs::read_dir("/proc").is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                std::fs::read(entry.path().join("cmdline"))
                    .is_ok_and(|c| c.split(|b| *b == 0).any(|a| a == wanted.as_bytes()))
            })
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile;
        false
    }
}

/// Ask the browser on this DevTools port to close, as its own close button would.
async fn close_browser(port: u16) {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return;
    };
    let Ok(response) = client
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
    else {
        return;
    };
    let Ok(version) = response.json::<Value>().await else {
        return;
    };
    let Some(socket) = version["webSocketDebuggerUrl"].as_str() else {
        return;
    };
    if let Ok(browser) = Browser::connect(socket, 5_000).await {
        // The browser closes the connection as it goes: no reply is expected.
        let _ = browser.command("Browser.close", json!({})).await;
    }
}

/// For the host's settings: the browsers this computer has.
pub(crate) fn available() -> Value {
    json!(installs().iter().map(Install::describe).collect::<Vec<_>>())
}

pub(super) async fn run(
    inner: &Arc<Inner>,
    name: &str,
    arguments: &Value,
    cancel: &CancellationToken,
) -> Result<Value> {
    let policy = inner
        .user_browser
        .as_ref()
        .ok_or_else(|| invalid("browser tools are disabled"))?;
    let state = &inner.user_browser_state;
    if state.stopped.load(Ordering::SeqCst) {
        return Err(Error::State(
            "the browser was stopped by the person; no action was performed".into(),
        ));
    }
    if name == "browser_wait" {
        let ms = arguments["ms"].as_u64().unwrap_or(1).min(10_000);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
        }
        return Ok(json!({"ok":true,"waited_ms":ms}));
    }
    if name == "browser_navigate" {
        let url = arguments["url"].as_str().unwrap_or_default();
        let parsed = reqwest::Url::parse(url).map_err(|_| invalid("that is not a web address"))?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(invalid(
                "only http(s) addresses without credentials can be opened",
            ));
        }
        if !host_allowed(policy, url) {
            return Err(Error::State(format!(
                "BROWSER_HOST_NOT_ALLOWED: {} is not in the allowed hosts",
                parsed.host_str().unwrap_or_default()
            )));
        }
    }
    let mut slot = state.session.lock().await;
    if slot.is_none() {
        let connected = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            r = connect(policy) => r?,
        };
        *slot = Some(connected);
    }
    let page = slot.as_ref().expect("connected").page.clone();
    if let Ok(mut current) = state.current.lock() {
        *current = Some(page.clone());
    }
    let acting = matches!(name, "browser_click" | "browser_type" | "browser_press_key");
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        r = act(policy, &page, name, arguments) => r,
    };
    if let Ok(mut current) = state.current.lock() {
        *current = None;
    }
    match &outcome {
        Ok(_) => record_live(state, &page, &describe(name, arguments)).await,
        Err(Error::Timeout | Error::Cancelled) => {
            // The connection is in an unknown state: drop it; the next call reconnects to the same window.
            page.cancel();
            *slot = None;
            if acting {
                return Err(Error::State(
                    "BROWSER_ACTION_UNCERTAIN: the action was interrupted and may have happened; look at the page (browser_snapshot) before doing anything else, and do not repeat it blindly".into(),
                ));
            }
        }
        Err(Error::State(message)) if message.contains("connection") => {
            *slot = None;
        }
        Err(_) => {}
    }
    outcome
}

async fn act(
    policy: &UserBrowserPolicy,
    page: &Browser,
    name: &str,
    arguments: &Value,
) -> Result<Value> {
    let _ = page.command("Page.bringToFront", json!({})).await;
    match name {
        "browser_navigate" => {
            page.navigate(arguments["url"].as_str().unwrap_or_default())
                .await?;
            settle(page).await;
            let (url, title) = check_host(policy, page).await?;
            Ok(json!({"ok":true,"url":url,"title":title}))
        }
        "browser_snapshot" => {
            let script = SNAPSHOT_JS.replace("__MAX__", &policy.max_text_chars.to_string());
            let mut snapshot = page.evaluate(&script).await?;
            snapshot["ok"] = json!(true);
            Ok(snapshot)
        }
        "browser_click" => {
            let (x, y) = locate(page, arguments).await?;
            click_at(page, x, y).await?;
            settle(page).await;
            let (url, title) = check_host(policy, page).await?;
            Ok(json!({"ok":true,"url":url,"title":title}))
        }
        "browser_type" => {
            let (x, y) = locate(page, arguments).await?;
            click_at(page, x, y).await?;
            if arguments["clear"].as_bool() != Some(false) {
                // Select what is there so the typing replaces it (fields and editable areas alike).
                page.evaluate("(() => { const e = document.activeElement; if (e && 'select' in e) { e.select(); } else { document.execCommand('selectAll'); } return true; })()").await?;
            }
            let text = arguments["text"].as_str().unwrap_or_default();
            page.command("Input.insertText", json!({"text":text}))
                .await?;
            if arguments["submit"].as_bool() == Some(true) {
                press(page, "Enter").await?;
                settle(page).await;
            }
            let (url, title) = check_host(policy, page).await?;
            Ok(json!({"ok":true,"typed_chars":text.chars().count(),"url":url,"title":title}))
        }
        "browser_press_key" => {
            press(page, arguments["key"].as_str().unwrap_or_default()).await?;
            settle(page).await;
            let (url, title) = check_host(policy, page).await?;
            Ok(json!({"ok":true,"url":url,"title":title}))
        }
        "browser_scroll" => {
            let (dx, dy) = (
                arguments["dx"].as_i64().unwrap_or(0),
                arguments["dy"].as_i64().unwrap_or(0),
            );
            if dx == 0 && dy == 0 {
                return Err(invalid("give dy or dx"));
            }
            page.command(
                "Input.dispatchMouseEvent",
                json!({"type":"mouseWheel","x":200,"y":200,"deltaX":dx,"deltaY":dy}),
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(250)).await;
            let at = page
                .evaluate("({x: scrollX, y: scrollY})")
                .await
                .unwrap_or_default();
            Ok(json!({"ok":true,"scroll":at}))
        }
        "browser_back" => {
            page.evaluate("history.back(), true").await?;
            settle(page).await;
            let (url, title) = check_host(policy, page).await?;
            Ok(json!({"ok":true,"url":url,"title":title}))
        }
        "browser_screenshot" => {
            let shot = page
                .command(
                    "Page.captureScreenshot",
                    json!({"format":"jpeg","quality":70}),
                )
                .await?;
            let data = shot["data"]
                .as_str()
                .ok_or_else(|| Error::State("BROWSER_ERROR: no image".into()))?;
            let (url, title) = location(page).await;
            Ok(
                json!({"ok":true,"mime_type":"image/jpeg","data":data,"url":url,"title":title,
                "bytes": media::decode_base64(data).map(|b| b.len()).unwrap_or(0)}),
            )
        }
        _ => Err(invalid("unknown browser tool")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_matched_with_their_subdomains_only() {
        let policy = UserBrowserPolicy {
            allowed_hosts: vec!["example.com".into()],
            ..Default::default()
        };
        assert!(host_allowed(&policy, "https://example.com/a"));
        assert!(host_allowed(&policy, "https://www.example.com/"));
        assert!(host_allowed(&policy, "about:blank"));
        assert!(!host_allowed(&policy, "https://notexample.com/"));
        assert!(!host_allowed(&policy, "https://example.com.evil.net/"));
        assert!(!host_allowed(&policy, "chrome://settings"));
        assert!(host_allowed(
            &UserBrowserPolicy::default(),
            "https://anything.net"
        ));
    }

    #[test]
    fn the_policy_is_checked() {
        let bad = [
            json!({"allowed_hosts":["*.example.com"]}),
            json!({"allowed_hosts":["https://x.com"]}),
            json!({"profile_dir":"relative"}),
            json!({"call_timeout_ms":5}),
        ];
        for doc in bad {
            let policy: UserBrowserPolicy = serde_json::from_value(doc.clone()).unwrap();
            assert!(policy.validate().is_err(), "{doc}");
        }
        assert!(serde_json::from_value::<UserBrowserPolicy>(json!({"surprise":1})).is_err());
        assert!(UserBrowserPolicy::default().validate().is_ok());
    }

    #[test]
    fn a_target_is_a_ref_or_a_selector_and_refs_cannot_inject_script() {
        assert!(
            locate_js(&json!({"ref":"e3"}))
                .unwrap()
                .contains(r#"[data-hive-ref=\"e3\"]"#)
        );
        assert!(
            locate_js(&json!({"selector":"#q"}))
                .unwrap()
                .contains(r##""#q""##)
        );
        assert!(locate_js(&json!({"ref":"e3\"]; alert(1)//"})).is_err());
        assert!(locate_js(&json!({})).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_window_on_the_profile_without_debugging_is_the_sign_in_window() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("perfil");
        let arg = format!("--user-data-dir={}", profile.display());
        let spawn = |extra: &[&str]| {
            std::process::Command::new("sh")
                .args(["-c", "sleep 5; true", "brave"])
                .args(extra)
                .arg(&arg)
                .spawn()
                .unwrap()
        };
        assert!(
            !signing_in(&profile) && !browser_running(&profile),
            "nothing open yet"
        );
        let mut debugging = spawn(&["--remote-debugging-port=0"]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!signing_in(&profile), "the agent's window has debugging");
        assert!(browser_running(&profile));
        debugging.kill().unwrap();
        debugging.wait().unwrap();
        let mut plain = spawn(&[]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(signing_in(&profile), "an ordinary window on Hive's profile");
        plain.kill().unwrap();
        plain.wait().unwrap();
        assert!(!signing_in(&profile));
    }

    #[test]
    fn the_profile_is_hives_own_and_a_flatpak_keeps_it_in_its_own_folder() {
        let policy = UserBrowserPolicy::default();
        let native = Install {
            kind: BrowserKind::Brave,
            command: vec!["/usr/bin/brave".into()],
            flatpak: None,
        };
        let flat = Install {
            kind: BrowserKind::Brave,
            command: vec!["flatpak".into()],
            flatpak: Some("com.brave.Browser"),
        };
        let home = home().unwrap();
        assert_eq!(
            profile_dir(&policy, &native).unwrap(),
            home.join(".hive/browser-profile/brave")
        );
        assert_eq!(
            profile_dir(&policy, &flat).unwrap(),
            home.join(".var/app/com.brave.Browser/data/hive-browser-profile")
        );
    }
}
