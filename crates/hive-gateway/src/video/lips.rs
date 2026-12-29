//! «Voice first»: the person's voice is generated whole and HeyGen redoes the mouth of the clip to follow it. It runs
//! through the HyperFrames CLI on the person's own HeyGen sign-in, so it spends the credits of their plan and no API key
//! is stored here.
use super::media::{MediaError, MediaResult, Scratch, duration_of};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

/// The version whose `lipsync` command this module was checked against.
const CLI: &str = "hyperframes@0.10.80";
const WAIT: Duration = Duration::from_secs(20 * 60);

#[cfg(test)]
pub(crate) static TEST_CLI: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

fn test_cli() -> Option<PathBuf> {
    #[cfg(test)]
    return TEST_CLI.lock().ok().and_then(|c| c.clone());
    #[cfg(not(test))]
    None
}

fn signed_in() -> bool {
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".hyperframes/credentials"))
        .is_some_and(|p| p.exists())
}

fn has_npx() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("npx").is_file()))
}

/// Why it cannot be used on this computer, in the person's words. None when it can.
pub(crate) fn missing() -> Option<&'static str> {
    if test_cli().is_some() {
        None
    } else if cfg!(test) {
        // A test never reaches the real service.
        Some("sin conexión en las pruebas")
    } else if !has_npx() {
        Some("falta Node.js (npx) en este equipo")
    } else if !signed_in() {
        Some("falta iniciar sesión en HeyGen: ejecuta «npx hyperframes auth login» en una terminal")
    } else {
        None
    }
}

/// What the CLI answered when it failed: its `error` or `message`, else the end of the text.
fn reason(stdout: &str, stderr: &str) -> String {
    let parsed = stdout
        .find('{')
        .and_then(|i| serde_json::from_str::<serde_json::Value>(&stdout[i..]).ok());
    let said = parsed.as_ref().and_then(|v| {
        [&v["error"]["message"], &v["error"], &v["message"]]
            .into_iter()
            .find_map(|x| x.as_str().map(str::to_owned))
    });
    said.unwrap_or_else(|| {
        let text = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        let chars: Vec<char> = text.trim().chars().collect();
        chars[chars.len().saturating_sub(200)..].iter().collect()
    })
}

/// The same clip with the mouth moving to `voice` (a WAV as long as the clip). Never spends more than `max_credits`.
pub(crate) async fn redo_mouth(
    clip: &[u8],
    voice: &[u8],
    max_credits: u64,
) -> MediaResult<Vec<u8>> {
    if let Some(why) = missing() {
        return Err(MediaError(why.into()));
    }
    let s = Scratch::new("labios")?;
    let clip_path = s.write("clip.mp4", clip)?;
    s.write("voz.wav", voice)?;
    let mut cmd = match test_cli() {
        Some(program) => Command::new(program),
        None => {
            let mut c = Command::new("npx");
            c.args(["--yes", CLI]);
            c
        }
    };
    let max = max_credits.to_string();
    let run = cmd
        .args([
            "media-use",
            "generate",
            "--type",
            "lipsync",
            "--video",
            "clip.mp4",
            "--audio",
            "voz.wav",
            "--out",
            "labios.mp4",
            "--max-credits",
            &max,
        ])
        .current_dir(s.dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(WAIT, run)
        .await
        .map_err(|_| MediaError("HeyGen tardó demasiado en rehacer los labios".into()))?
        .map_err(|e| MediaError(format!("no se pudo abrir HyperFrames: {e}")))?;
    let made = s.path("labios.mp4");
    if !out.status.success() || !made.exists() {
        return Err(MediaError(reason(
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        )));
    }
    // A clip of another length would put the voice and the lips out of step.
    let (before, after) = (duration_of(&clip_path).await, duration_of(&made).await);
    if (before - after).abs() > 0.35 {
        return Err(MediaError(format!(
            "HeyGen devolvió un clip de {after:.1} s en lugar de {before:.1} s"
        )));
    }
    s.read("labios.mp4")
}

#[cfg(test)]
mod tests {
    use super::reason;

    #[test]
    fn the_reason_of_a_failure_is_what_the_cli_said() {
        assert_eq!(
            reason("{\"ok\":false,\"error\":\"sin créditos\"}", "x"),
            "sin créditos"
        );
        assert_eq!(reason("aviso\n{\"error\":{\"message\":\"no\"}}", ""), "no");
        assert_eq!(reason("", " se cayó \n"), "se cayó");
    }
}
