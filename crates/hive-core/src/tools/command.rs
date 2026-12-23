use super::{Inner, fs::resolve, invalid};
use crate::{Error, Result, provider::CancellationToken};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const MAX_TIMEOUT_MS: u64 = 600_000;

/// Dropping a JoinHandle normally detaches it, leaving inherited pipes alive.
struct PipeTask<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for PipeTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn default_timeout() -> u64 {
    30_000
}

/// Programs are matched by exact name and executed directly, never through a
/// shell. The child gets a cleared environment: the host `PATH` plus `env`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandPolicy {
    pub allowed_programs: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_timeout")]
    pub max_timeout_ms: u64,
}

impl CommandPolicy {
    pub(super) fn validate(&self) -> Result<()> {
        if self.allowed_programs.is_empty() {
            return Err(invalid("command policy needs at least one allowed program"));
        }
        if self.allowed_programs.iter().any(|name| {
            name.is_empty() || name.contains(['/', '\\']) || name.contains(char::is_whitespace)
        }) {
            return Err(invalid(
                "allowed programs must be bare names without separators",
            ));
        }
        if self.max_timeout_ms == 0 || self.max_timeout_ms > MAX_TIMEOUT_MS {
            return Err(invalid(format!(
                "max_timeout_ms must be 1..={MAX_TIMEOUT_MS}"
            )));
        }
        Ok(())
    }
}

/// The child leads its own process group, so what it started can be ended with it.
/// Armed until the child has been waited for: its id cannot have been reused before that.
#[cfg(unix)]
struct Group(Option<i32>);
#[cfg(unix)]
impl Group {
    fn kill(&mut self) {
        if let Some(id) = self.0.take().filter(|id| *id > 1) {
            // SAFETY: plain system call without pointers; the group is the one created above.
            unsafe { libc::kill(-id, libc::SIGKILL) };
        }
    }
}
#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What a pipe has given so far and whether some was left out. Shared, so that it survives a
/// reader that has to be abandoned.
type Captured = Arc<Mutex<(Vec<u8>, bool)>>;

/// Keep draining after the cap so a chatty child never blocks on a full pipe.
async fn capped(mut stream: impl AsyncRead + Unpin, max: usize, captured: Captured) {
    let mut buffer = [0u8; 8192];
    while let Ok(read) = stream.read(&mut buffer).await {
        if read == 0 {
            break;
        }
        let mut captured = captured.lock().unwrap_or_else(PoisonError::into_inner);
        let room = max.saturating_sub(captured.0.len());
        captured.1 |= read > room;
        captured.0.extend_from_slice(&buffer[..read.min(room)]);
    }
}

pub(super) async fn run(
    inner: &Inner,
    arguments: &Value,
    cancel: &CancellationToken,
) -> Result<Value> {
    let policy = inner
        .command
        .as_ref()
        .ok_or_else(|| invalid("commands are disabled"))?;
    let program = arguments["program"].as_str().unwrap_or_default();
    if !policy.allowed_programs.iter().any(|name| name == program) {
        return Err(invalid("program is not in the allowlist"));
    }
    let args: Vec<&str> = arguments["args"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let cwd = resolve(&inner.root, arguments["cwd"].as_str().unwrap_or("."), false)?;
    if !cwd.is_dir() {
        return Err(invalid("cwd is not a directory"));
    }
    let timeout = arguments["timeout_ms"]
        .as_u64()
        .unwrap_or(policy.max_timeout_ms);
    if timeout > policy.max_timeout_ms {
        return Err(invalid("timeout_ms exceeds the policy maximum"));
    }
    let stdin = arguments["stdin"].as_str();

    let mut command = Command::new(program);
    command
        .args(&args)
        .current_dir(&cwd)
        .env_clear()
        .envs(&policy.env)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if !policy.env.contains_key("PATH")
        && let Some(path) = std::env::var_os("PATH")
    {
        command.env("PATH", path);
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| Error::State(format!("could not start program: {}", error.kind())))?;
    #[cfg(unix)]
    let mut group = Group(child.id().and_then(|id| i32::try_from(id).ok()));
    let _input = if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let text = text.to_owned();
        Some(PipeTask(tokio::spawn(async move {
            let _ = pipe.write_all(text.as_bytes()).await;
        })))
    } else {
        None
    };
    let max = inner.max_output;
    let (stdout, stderr) = (Captured::default(), Captured::default());
    let out = PipeTask(tokio::spawn(capped(
        child.stdout.take().expect("piped stdout"),
        max,
        stdout.clone(),
    )));
    let err = PipeTask(tokio::spawn(capped(
        child.stderr.take().expect("piped stderr"),
        max,
        stderr.clone(),
    )));

    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        status = tokio::time::timeout(Duration::from_millis(timeout), child.wait()) => Some(status),
    };
    let (exit_code, timed_out) = match outcome {
        None => {
            #[cfg(unix)]
            group.kill();
            let _ = child.kill().await;
            return Err(Error::Cancelled);
        }
        Some(Ok(status)) => {
            // It ended by itself: what it left running in the background is its own business.
            #[cfg(unix)]
            {
                group.0 = None;
            }
            let status = status.map_err(|e| Error::State(format!("wait failed: {}", e.kind())))?;
            (status.code(), false)
        }
        Some(Err(_)) => {
            #[cfg(unix)]
            group.kill();
            let _ = child.kill().await;
            (None, true)
        }
    };
    // A descendant holding the pipes must not hang the tool; what was read until then is kept.
    let drain = |mut handle: PipeTask<()>, captured: Captured| async move {
        let ended = tokio::time::timeout(Duration::from_secs(2), &mut handle.0).await;
        let mut captured = captured.lock().unwrap_or_else(PoisonError::into_inner);
        let (bytes, cut) = std::mem::take(&mut *captured);
        (bytes, cut || !matches!(ended, Ok(Ok(()))))
    };
    let ((stdout, out_cut), (stderr, err_cut)) =
        tokio::join!(drain(out, stdout), drain(err, stderr));
    Ok(json!({
        "exit_code":exit_code,"timed_out":timed_out,
        "stdout":String::from_utf8_lossy(&stdout),"stderr":String::from_utf8_lossy(&stderr),
        "truncated":out_cut || err_cut
    }))
}
