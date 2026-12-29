//! The media work of the studio with ffmpeg: putting a voice on a clip, cutting the dead air, joining the clips
//! with transitions, burning subtitles and graphics, and building the whole audio of the reel once at the end
//! (the master track). Same filter graphs as the TypeScript gateway, so both sound and look the same.
use super::{eleven::Word, follow};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;

/// Encoders to try in order: not every ffmpeg has libx264 (Fedora's does not).
pub(crate) const ENCODERS: [&[&str]; 3] = [
    &["-c:v", "libx264", "-crf", "18", "-pix_fmt", "yuv420p"],
    &["-c:v", "libopenh264", "-b:v", "6M", "-pix_fmt", "yuv420p"],
    &["-c:v", "mpeg4", "-q:v", "2", "-pix_fmt", "yuv420p"],
];

pub(crate) const SR: u32 = 48000;

#[derive(Debug)]
pub(crate) struct MediaError(pub String);

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) type MediaResult<T> = Result<T, MediaError>;

fn fail<T>(message: impl Into<String>) -> MediaResult<T> {
    Err(MediaError(message.into()))
}

/// A temporary folder that is removed when it goes out of scope.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> MediaResult<Self> {
        let dir =
            std::env::temp_dir().join(format!("hive-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| MediaError(format!("No se pudo crear una carpeta temporal: {e}")))?;
        Ok(Self(dir))
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    pub fn dir(&self) -> &Path {
        &self.0
    }
    pub fn write(&self, name: &str, bytes: &[u8]) -> MediaResult<PathBuf> {
        let p = self.path(name);
        std::fs::write(&p, bytes)
            .map_err(|e| MediaError(format!("No se pudo escribir {name}: {e}")))?;
        Ok(p)
    }
    pub fn read(&self, name: &str) -> MediaResult<Vec<u8>> {
        std::fs::read(self.path(name))
            .map_err(|e| MediaError(format!("No se pudo leer {name}: {e}")))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn have_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Runs ffmpeg in `cwd` (or here); `(exit ok, last 300 characters of its error)`.
pub(crate) async fn ffmpeg(args: &[String], cwd: Option<&Path>) -> MediaResult<(bool, String)> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-v", "error"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let out = cmd.output().await.map_err(|_| {
        MediaError(
            "No se encontró ffmpeg: instálalo para editar el audio y los subtítulos del reel."
                .into(),
        )
    })?;
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let tail: String = err
        .chars()
        .rev()
        .take(300)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Ok((out.status.success(), tail))
}

pub(crate) fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

async fn probe(path: &Path, extra: &[&str]) -> Option<String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error"])
        .args(extra)
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Duration of a media file in seconds (0 when it cannot be read).
pub(crate) async fn duration_of(path: &Path) -> f64 {
    probe(
        path,
        &["-show_entries", "format=duration", "-of", "csv=p=0"],
    )
    .await
    .and_then(|s| s.parse().ok())
    .filter(|n: &f64| n.is_finite())
    .unwrap_or(0.0)
}

/// Duration of a clip held in memory, in seconds (0 when it cannot be read).
pub(crate) async fn seconds_of(clip: &[u8]) -> f64 {
    let Ok(s) = Scratch::new("dur") else {
        return 0.0;
    };
    match s.write("clip.mp4", clip) {
        Ok(p) => duration_of(&p).await,
        Err(_) => 0.0,
    }
}

pub(crate) async fn probe_dims(path: &Path) -> (u32, u32) {
    let text = probe(
        path,
        &[
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=s=x:p=0",
        ],
    )
    .await
    .unwrap_or_default();
    let mut it = text.split('x').filter_map(|n| n.trim().parse::<u32>().ok());
    match (it.next(), it.next()) {
        (Some(w), Some(h)) => (w, h),
        _ => (1080, 1920),
    }
}

/// Audio data of a clip: `(has an audio track, channels)`; None if it is not a readable media file.
pub(crate) async fn probe_audio(path: &Path) -> Option<(bool, u32)> {
    let text = probe(
        path,
        &[
            "-show_entries",
            "stream=codec_type,channels",
            "-of",
            "csv=p=0",
        ],
    )
    .await?;
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(match lines.iter().find(|l| l.starts_with("audio")) {
        Some(l) => (
            true,
            l.split(',')
                .nth(1)
                .and_then(|c| c.parse().ok())
                .unwrap_or(2),
        ),
        None => (false, 2),
    })
}

fn num(n: f64) -> String {
    format!("{n:.4}")
}

// ─── a still of a clip ───────────────────────────────────────────────────────

/// A small JPEG of a clip (half a second in, or the first frame if it is shorter), to show it without playing it.
pub(crate) async fn poster_frame(clip: &[u8]) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("poster")?;
    s.write("clip.mp4", clip)?;
    for seek in ["0.5", "0"] {
        let (ok, _) = ffmpeg(
            &[
                args(&[
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-ss",
                    seek,
                    "-i",
                    "clip.mp4",
                ]),
                args(&[
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale=-2:360",
                    "-q:v",
                    "4",
                    "poster.jpg",
                ]),
            ]
            .concat(),
            Some(s.dir()),
        )
        .await?;
        if ok
            && let Ok(bytes) = s.read("poster.jpg")
            && !bytes.is_empty()
        {
            return Ok(bytes);
        }
    }
    fail("No se pudo sacar un fotograma del clip.")
}

// ─── voice on a clip ─────────────────────────────────────────────────────────

/// The audio of a clip as mono 44.1 kHz WAV (what the voice changer expects).
pub(crate) async fn extract_audio(clip: &[u8]) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("audio")?;
    let src = s.write("clip.mp4", clip)?;
    let (ok, err) = ffmpeg(
        &[
            args(&["-y", "-i"]),
            vec![src.to_string_lossy().into()],
            args(&["-vn", "-ac", "1", "-ar", "44100"]),
            vec![s.path("a.wav").to_string_lossy().into()],
        ]
        .concat(),
        None,
    )
    .await?;
    if !ok {
        return fail(format!("El clip no tiene audio utilizable: {err}"));
    }
    s.read("a.wav")
}

/// The speed [`mix_dialogue`] gives a voice so that it fits in its clip.
fn dialogue_tempo(clip_sec: f64, voice_sec: f64) -> f64 {
    let tempo = if clip_sec > 0.0 && voice_sec > clip_sec {
        (voice_sec / clip_sec).min(1.3)
    } else {
        1.0
    };
    if tempo > 1.01 { tempo } else { 1.0 }
}

/// When the words of a voice are heard once [`mix_dialogue`] has put it on the clip.
pub(crate) async fn words_on_clip(clip: &[u8], voice: &[u8], words: &[Word]) -> Vec<Word> {
    let clip_sec = seconds_of(clip).await;
    let tempo = dialogue_tempo(clip_sec, seconds_of(voice).await);
    let at = |t: f64| {
        let t = t / tempo;
        if clip_sec > 0.0 { t.min(clip_sec) } else { t }
    };
    words
        .iter()
        .map(|w| Word {
            text: w.text.clone(),
            start: at(w.start),
            end: at(w.end),
        })
        .collect()
}

/// Mixes the voice over the clip: the clip's ambient sound goes down to `ambient` and the voice stays in front at
/// `voice`. A voice longer than the clip is sped up to 1.3x; with a clip without audio the voice is padded with
/// silence so the video is never cut to the length of the voice.
pub(crate) async fn mix_dialogue(
    clip: &[u8],
    voice: &[u8],
    voice_gain: f64,
    ambient_gain: f64,
) -> MediaResult<Vec<u8>> {
    let (vg, ag) = (voice_gain.clamp(0.5, 2.0), ambient_gain.clamp(0.0, 1.0));
    let s = Scratch::new("dub")?;
    let clip_path = s.write("clip.mp4", clip)?;
    s.write("voice.mp3", voice)?;
    let (clip_sec, voice_sec) = (
        duration_of(&clip_path).await,
        duration_of(&s.path("voice.mp3")).await,
    );
    let tempo = dialogue_tempo(clip_sec, voice_sec);
    let voice_chain = format!(
        "[1:a]{}volume={vg:.3}[v]",
        if tempo > 1.0 {
            format!("atempo={tempo:.3},")
        } else {
            String::new()
        }
    );
    let filter = |limiter: bool, ambient: bool| {
        let tail = if limiter { ",alimiter=limit=0.97" } else { "" };
        if ambient {
            format!(
                "[0:a]volume={ag:.3}[a0];{voice_chain};[a0][v]amix=inputs=2:duration=first:dropout_transition=0:normalize=0{tail}[a]"
            )
        } else {
            let pad = if clip_sec > 0.0 {
                format!("apad=whole_dur={clip_sec:.3},")
            } else {
                String::new()
            };
            format!(
                "{};[v0]{pad}anull{tail}[a]",
                voice_chain.replace("[v]", "[v0]")
            )
        }
    };
    let mut last = String::new();
    for f in [
        filter(true, true),
        filter(false, true),
        filter(true, false),
        filter(false, false),
    ] {
        let _ = std::fs::remove_file(s.path("out.mp4"));
        let (ok, err) = ffmpeg(
            &args(&[
                "-y",
                "-i",
                "clip.mp4",
                "-i",
                "voice.mp3",
                "-filter_complex",
                &f,
                "-map",
                "0:v",
                "-map",
                "[a]",
                "-c:v",
                "copy",
                "-c:a",
                "aac",
                "-b:a",
                "256k",
                "-shortest",
                "-movflags",
                "+faststart",
                "out.mp4",
            ]),
            Some(s.dir()),
        )
        .await?;
        if ok {
            return s.read("out.mp4");
        }
        last = err;
    }
    fail(format!("No se pudo mezclar la voz con el clip: {last}"))
}

/// Puts an audio in place of the clip's sound, keeping the length of the clip.
pub(crate) async fn replace_audio(clip: &[u8], audio: &[u8], gain: f64) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("swap")?;
    let clip_path = s.write("clip.mp4", clip)?;
    s.write("voz.mp3", audio)?;
    let clip_sec = duration_of(&clip_path).await;
    let mut a = args(&["-y", "-i", "clip.mp4", "-i", "voz.mp3", "-filter_complex"]);
    a.push(format!(
        "[1:a]volume={:.3},alimiter=limit=0.97,apad[a]",
        gain.clamp(0.5, 2.0)
    ));
    a.extend(args(&[
        "-map", "0:v", "-map", "[a]", "-c:v", "copy", "-c:a", "aac", "-b:a", "256k",
    ]));
    if clip_sec > 0.0 {
        a.extend(args(&["-t", &format!("{clip_sec:.3}")]));
    }
    a.extend(args(&["-movflags", "+faststart", "out.mp4"]));
    let (ok, err) = ffmpeg(&a, Some(s.dir())).await?;
    if !ok {
        return fail(format!("No se pudo poner la voz en el clip: {err}"));
    }
    s.read("out.mp4")
}

// ─── when the words are said ─────────────────────────────────────────────────

/// Where the speech starts and ends in an audio, by detecting silences, trying thresholds from strict to loose.
pub(crate) async fn speech_span(audio: &[u8]) -> MediaResult<(f64, f64, f64)> {
    let s = Scratch::new("vad")?;
    let path = s.write("a.wav", audio)?;
    let duration = duration_of(&path).await;
    let mut fallback: Option<(f64, f64)> = None;
    for noise in ["-30dB", "-35dB", "-40dB"] {
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-i"])
            .arg(&path)
            .args([
                "-af",
                &format!("silencedetect=noise={noise}:d=0.2"),
                "-f",
                "null",
                "-",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|_| MediaError("No se encontró ffmpeg".into()))?;
        let log = String::from_utf8_lossy(&out.stderr).to_string();
        let grab = |key: &str| -> Vec<f64> {
            log.split(key)
                .skip(1)
                .filter_map(|rest| rest.split_whitespace().next().and_then(|n| n.parse().ok()))
                .collect()
        };
        let starts: Vec<f64> = grab("silence_start: ")
            .into_iter()
            .map(|x: f64| x.max(0.0))
            .collect();
        let ends = grab("silence_end: ");
        let (mut segments, mut cursor) = (vec![], 0.0);
        for (i, st) in starts.iter().enumerate() {
            if st - cursor > 0.02 {
                segments.push((cursor, *st));
            }
            cursor = ends.get(i).copied().unwrap_or(duration);
        }
        if duration - cursor > 0.02 {
            segments.push((cursor, duration));
        }
        segments.retain(|(a, b)| b - a >= 0.25);
        let (Some(first), Some(last)) = (segments.first(), segments.last()) else {
            continue;
        };
        let span = (first.0, last.1);
        // A threshold that leaves "speech" in the whole audio separated nothing: try the next, keep this as a fallback.
        if span.1 - span.0 < duration * 0.97 || span.0 > 0.05 {
            return Ok((span.0, span.1, duration));
        }
        fallback.get_or_insert(span);
    }
    let (a, b) = fallback.unwrap_or((0.0, duration));
    Ok((a, b, duration))
}

/// Spreads the words over the spoken stretch by their length (a longer pause after punctuation). A fallback when there is no alignment.
pub(crate) fn spread_words(text: &str, start: f64, end: f64) -> Vec<Word> {
    let clean = super::gemini::strip_audio_tags(text);
    let words: Vec<&str> = clean.split_whitespace().collect();
    if words.is_empty() {
        return vec![];
    }
    let weight = |w: &str| {
        (w.chars().filter(|c| c.is_alphanumeric()).count()
            + 1
            + if w.ends_with(['.', ',', ';', ':', '!', '?', '…']) {
                2
            } else {
                0
            }) as f64
    };
    let total: f64 = words.iter().map(|w| weight(w)).sum();
    let len = (end - start).max(0.2);
    let mut t = start;
    words
        .iter()
        .map(|w| {
            let dur = weight(w) / total * len;
            let word = Word {
                text: (*w).to_owned(),
                start: t,
                end: t + dur,
            };
            t += dur;
            word
        })
        .collect()
}

// ─── sync mode: the person's voice on the lips of Gemini's speech ────────────

/// One slice of the synthesized voice and where it lands: `(source start, source end, tempo, delay)` in seconds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Piece {
    pub from: f64,
    pub to: f64,
    pub tempo: f64,
    pub delay: f64,
}

/// The voice may run this much slower or faster to follow the lips before it stops sounding natural.
const MIN_TEMPO: f64 = 0.88;
const MAX_TEMPO: f64 = 1.12;
/// The most a voice that does not fit in its clip is sped up (evenly, from start to end).
const FIT_TEMPO: f64 = 1.5;

/// Does the voice pause after word `i`? Only there can it be cut without breaking a phrase.
fn pauses_after(words: &[Word], i: usize) -> bool {
    let Some(next) = words.get(i + 1) else {
        return true;
    };
    let gap = next.start - words[i].end;
    gap >= 0.25 || (gap >= 0.06 && words[i].text.ends_with(['.', ',', ';', ':', '!', '?', '…']))
}

/// Plans the slices: the voice is cut only in its own pauses, so every phrase stays whole, and each phrase starts where
/// the target says it does, at a single speed (0.88x–1.12x). Returns the slices and when each word is said afterwards.
pub(crate) fn plan_phrases(
    from: &[Word],
    to: &[Word],
    source_len: f64,
    total: f64,
) -> (Vec<Piece>, Vec<Word>) {
    let (n, m) = (from.len(), to.len());
    if n == 0 || m == 0 {
        return (vec![], vec![]);
    }
    // The margin kept around a phrase: half the pause, up to 0.12 s.
    let margin = |i: usize| ((from[i + 1].start - from[i].end) / 2.0).clamp(0.0, 0.12);
    let (mut pieces, mut ranges, mut first) = (Vec::<Piece>::new(), vec![], 0);
    for last in (0..n).filter(|i| pauses_after(from, *i)) {
        let cut_start = if first == 0 {
            (from[0].start - 0.03).max(0.0)
        } else {
            from[first].start - margin(first - 1)
        };
        let cut_end = if last + 1 == n {
            (from[last].end + 0.2).min(source_len.max(from[last].end))
        } else {
            from[last].end + margin(last)
        };
        // The same stretch of the target, also when the two do not have the same number of words.
        let (a, b) = (first * m / n, ((last + 1) * m).div_ceil(n) - 1);
        let source = (from[last].end - from[first].start).max(0.05);
        let target = (to[b].end - to[a].start).max(0.05);
        let tempo = (source / target).clamp(MIN_TEMPO, MAX_TEMPO);
        pieces.push(Piece {
            from: cut_start,
            to: cut_end,
            tempo,
            delay: to[a].start - (from[first].start - cut_start) / tempo,
        });
        ranges.push((first, last));
        first = last + 1;
    }
    let len = |p: &Piece| (p.to - p.from) / p.tempo;
    let whole: f64 = pieces.iter().map(len).sum();
    if whole > total {
        // It does not fit: every phrase is sped up by the same amount, one after another.
        for p in &mut pieces {
            p.tempo = (p.tempo * whole / total).min(FIT_TEMPO);
        }
    }
    let mut cursor = 0.0_f64;
    for p in &mut pieces {
        p.delay = p.delay.max(cursor);
        cursor = p.delay + len(p);
    }
    // Nothing is left out at the end: what goes past the clip is pulled back.
    let mut limit = total;
    for p in pieces.iter_mut().rev() {
        p.delay = p.delay.min(limit - len(p)).max(0.0);
        limit = p.delay;
    }
    let mut words = vec![];
    for (p, (a, b)) in pieces.iter().zip(&ranges) {
        words.extend(from[*a..=*b].iter().map(|w| said_at(w, p, total)));
    }
    (pieces, words)
}

/// When a word of the source is said once its slice is in place.
fn said_at(w: &Word, p: &Piece, total: f64) -> Word {
    let at = |t: f64| (p.delay + (t - p.from) / p.tempo).clamp(0.0, total);
    Word {
        text: w.text.clone(),
        start: at(w.start),
        end: at(w.end),
    }
}

/// An audio as mono samples at `rate`.
async fn samples(audio: &[u8], rate: usize) -> MediaResult<Vec<f32>> {
    let s = Scratch::new("muestras")?;
    s.write("a.bin", audio)?;
    let (ok, err) = ffmpeg(
        &args(&[
            "-y",
            "-i",
            "a.bin",
            "-vn",
            "-ac",
            "1",
            "-ar",
            &rate.to_string(),
            "-f",
            "s16le",
            "a.pcm",
        ]),
        Some(s.dir()),
    )
    .await?;
    if !ok {
        return fail(format!("No se pudo leer el audio: {err}"));
    }
    Ok(s.read("a.pcm")?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0)
        .collect())
}

/// Puts the voice on the lips of a clip by comparing it with what the clip says, sound by sound (no word times or
/// service needed). `words` are the times of the voice; they come back as they are heard, with the mean difference that is
/// left between the voice and the lips (seconds). An error means that the two
/// audios could not be matched.
pub(crate) async fn follow_lips(
    voice: &[u8],
    speech: &[u8],
    words: &[Word],
    total: f64,
) -> MediaResult<(Vec<u8>, Vec<Word>, f64)> {
    const RATE: usize = 44_100;
    let (compared, lips, full) = tokio::try_join!(
        samples(voice, follow::COMPARE_RATE),
        samples(speech, follow::COMPARE_RATE),
        samples(voice, RATE)
    )?;
    let Some(map) = follow::follow(&compared, &lips) else {
        return fail("el clip no dice lo mismo que tu voz, o tu voz no cabe en él");
    };
    let pcm: Vec<u8> = follow::stretch(&full, RATE, &map, total)
        .iter()
        .flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect();
    let at = |t: f64| map.heard_at(t).min(total);
    let words = words
        .iter()
        .map(|w| Word {
            text: w.text.clone(),
            start: at(w.start),
            end: at(w.end),
        })
        .collect();
    Ok((super::gemini::pcm_to_wav(&pcm, RATE as u32), words, map.off))
}

/// Puts the synthesized voice on the timing of Gemini's speech, phrase by phrase. Returns the audio and when each word
/// of it is said (the subtitles follow the voice that is heard, not the one it replaces).
pub(crate) async fn warp_to_timing(
    tts: &[u8],
    from: &[Word],
    to: &[Word],
    total: f64,
) -> MediaResult<(Vec<u8>, Vec<Word>)> {
    if from.is_empty() || to.is_empty() {
        return fail("Faltan los tiempos de las palabras para ajustar la voz.");
    }
    place_voice(tts, total, |len| Ok(plan_phrases(from, to, len, total))).await
}

/// Lays the voice in one piece on `total` seconds, starting around `start`: earlier if it would not fit, and faster
/// (evenly, up to 1.5x) only when it is longer than the clip.
pub(crate) async fn lay_whole(
    tts: &[u8],
    from: &[Word],
    start: f64,
    total: f64,
) -> MediaResult<(Vec<u8>, Vec<Word>)> {
    let (Some(first), Some(last)) = (from.first(), from.last()) else {
        return fail("Faltan los tiempos de las palabras para colocar la voz.");
    };
    place_voice(tts, total, |len| {
        let cut = (first.start - 0.05).max(0.0);
        let end = (last.end + 0.2).min(len.max(last.end));
        let tempo = ((end - cut) / total).max(1.0);
        if tempo > FIT_TEMPO {
            return fail(
                "la voz es demasiado larga para este clip: acorta el diálogo o alarga la escena",
            );
        }
        let piece = Piece {
            from: cut,
            to: end,
            tempo,
            delay: start.min(total - (end - cut) / tempo).max(0.0),
        };
        let words = from.iter().map(|w| said_at(w, &piece, total)).collect();
        Ok((vec![piece], words))
    })
    .await
}

/// Cuts the voice as planned and places the slices on `total` seconds. The level is left as the voice came: the
/// loudness is set once, on the whole reel.
async fn place_voice(
    tts: &[u8],
    total: f64,
    plan: impl FnOnce(f64) -> MediaResult<(Vec<Piece>, Vec<Word>)>,
) -> MediaResult<(Vec<u8>, Vec<Word>)> {
    let s = Scratch::new("warp")?;
    s.write("tts.bin", tts)?;
    let (ok, err) = ffmpeg(
        &args(&[
            "-y",
            "-i",
            "tts.bin",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "44100",
            "-c:a",
            "pcm_s16le",
            "tts.wav",
        ]),
        Some(s.dir()),
    )
    .await?;
    if !ok {
        return fail(format!("No se pudo leer la voz generada: {err}"));
    }
    let source_len = duration_of(&s.path("tts.wav")).await;
    let (pieces, words) = plan(source_len)?;
    let mut chains = vec![];
    for (i, p) in pieces.iter().enumerate() {
        let ms = (p.delay * 1000.0).round().max(0.0) as i64;
        let dur = (p.to - p.from).max(0.01);
        let out_len = dur / p.tempo;
        let tempo = if (p.tempo - 1.0).abs() > 0.01 {
            format!("atempo={:.4},", p.tempo)
        } else {
            String::new()
        };
        let fade = 0.004_f64.min(out_len / 2.0);
        chains.push(format!(
            "[0:a]atrim=start={}:end={},asetpts=PTS-STARTPTS,{tempo}afade=t=in:st=0:d={fade:.4},afade=t=out:st={:.4}:d={fade:.4},adelay={ms}|{ms}[p{i}]",
            num(p.from), num(p.to), (out_len - fade).max(0.0)
        ));
    }
    let labels: String = (0..pieces.len()).map(|i| format!("[p{i}]")).collect();
    let filter = format!(
        "{};{labels}amix=inputs={}:duration=longest:normalize=0:dropout_transition=0,apad=whole_dur={total:.3},aresample=44100[a]",
        chains.join(";"),
        pieces.len()
    );
    let (ok, err) = ffmpeg(
        &args(&[
            "-y",
            "-i",
            "tts.wav",
            "-filter_complex",
            &filter,
            "-map",
            "[a]",
            "-t",
            &format!("{total:.3}"),
            "-ar",
            "44100",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            "warp.wav",
        ]),
        Some(s.dir()),
    )
    .await?;
    if !ok {
        return fail(format!("No se pudo ajustar la voz a los labios: {err}"));
    }
    Ok((s.read("warp.wav")?, words))
}

// ─── trimming, joining, burning ──────────────────────────────────────────────

/// Window `[start, end]` of a clip worth keeping: from a little before the first word to a little after the last.
/// None when there is nothing to cut (no words, or it would save less than 0.3 s).
pub(crate) fn trim_window(
    words: &[Word],
    duration: f64,
    enabled: bool,
    lead: f64,
    tail: f64,
) -> Option<(f64, f64)> {
    if !enabled || words.is_empty() || duration <= 0.0 {
        return None;
    }
    let start = (words[0].start - lead).max(0.0);
    let end = (words[words.len() - 1].end + tail).min(duration);
    if end - start < 1.0 || duration - (end - start) < 0.3 {
        None
    } else {
        Some((start, end))
    }
}

pub(crate) async fn trim_clip_file(
    src: &Path,
    out: &Path,
    start: f64,
    end: f64,
    with_audio: bool,
) -> MediaResult<()> {
    let mut last = String::new();
    for enc in ENCODERS {
        let mut a = args(&[
            "-y",
            "-ss",
            &format!("{start:.3}"),
            "-to",
            &format!("{end:.3}"),
            "-i",
        ]);
        a.push(src.to_string_lossy().into());
        a.extend(args(enc));
        a.extend(if with_audio {
            args(&["-c:a", "aac", "-b:a", "256k"])
        } else {
            args(&["-an"])
        });
        a.extend(args(&["-movflags", "+faststart"]));
        a.push(out.to_string_lossy().into());
        let (ok, err) = ffmpeg(&a, None).await?;
        if ok {
            return Ok(());
        }
        last = err;
    }
    fail(format!("No se pudo recortar el clip: {last}"))
}

/// Seconds two scenes overlap: the effect cannot be longer than about 40 % of the shortest one.
pub(crate) fn effective_transition(kind: &str, duration: f64, durations: &[f64]) -> f64 {
    if kind == "none" || durations.len() < 2 {
        return 0.0;
    }
    let shortest = durations.iter().cloned().fold(f64::INFINITY, f64::min);
    duration.min(shortest * 0.4).max(0.0)
}

/// Start of each scene in the reel: the sum of the previous ones minus what overlaps in every transition.
pub(crate) fn scene_starts(durations: &[f64], overlap: f64) -> Vec<f64> {
    let mut acc = 0.0;
    durations
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let start = (acc - i as f64 * overlap).max(0.0);
            acc += d;
            start
        })
        .collect()
}

/// Joins the clips with a transition between every pair (`xfade`). The video is re-encoded.
pub(crate) async fn join_with_transitions(
    paths: &[PathBuf],
    durations: &[f64],
    kind: &str,
    duration: f64,
    with_audio: bool,
) -> MediaResult<Vec<u8>> {
    let t = effective_transition(kind, duration, durations);
    if t <= 0.0 || paths.len() < 2 {
        return fail("No hay transición que aplicar.");
    }
    let s = Scratch::new("xfade")?;
    // The reel takes the size of its first clip; the others are fitted to it (xfade needs equal sizes).
    let (w, h) = probe_dims(&paths[0]).await;
    let build = |audio: bool| {
        let mut f = vec![];
        let mut acc = durations[0];
        // xfade needs the same time base, fps, format, size and SAR in every input: cards and Gemini clips differ.
        for i in 0..paths.len() {
            f.push(format!("[{i}:v]settb=AVTB,fps=24,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p[n{i}]"));
        }
        let (mut vl, mut al) = ("[n0]".to_owned(), "[0:a]".to_owned());
        #[allow(clippy::needless_range_loop)]
        for i in 1..paths.len() {
            let off = acc - t;
            f.push(format!(
                "{vl}[n{i}]xfade=transition={kind}:duration={t:.3}:offset={off:.3}[v{i}]"
            ));
            vl = format!("[v{i}]");
            if audio {
                f.push(format!("{al}[{i}:a]acrossfade=d={t:.3}[a{i}]"));
                al = format!("[a{i}]");
            }
            acc = off + durations[i];
        }
        (f.join(";"), vl, al)
    };
    let mut last = String::new();
    for with in if with_audio {
        vec![true, false]
    } else {
        vec![false]
    } {
        let (filter, vl, al) = build(with);
        for enc in ENCODERS {
            let _ = std::fs::remove_file(s.path("out.mp4"));
            let mut a = args(&["-y"]);
            for p in paths {
                a.extend(args(&["-i", &p.to_string_lossy()]));
            }
            a.extend(args(&["-filter_complex", &filter, "-map", &vl]));
            a.extend(if with {
                args(&["-map", &al, "-c:a", "aac", "-b:a", "256k"])
            } else {
                args(&["-an"])
            });
            a.extend(args(enc));
            a.extend(args(&[
                "-movflags",
                "+faststart",
                &s.path("out.mp4").to_string_lossy(),
            ]));
            let (ok, err) = ffmpeg(&a, None).await?;
            if ok {
                return s.read("out.mp4");
            }
            last = err;
        }
    }
    fail(format!(
        "No se pudieron unir los clips con transiciones: {last}"
    ))
}

/// Joins the clips in order. First by copying the streams (fast, lossless); if that fails, re-encoding.
pub(crate) async fn concat_clips(paths: &[PathBuf], silent: bool) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("reel")?;
    let list: String = paths
        .iter()
        .map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\'', "'\\''")))
        .collect();
    s.write("list.txt", list.as_bytes())?;
    let attempts: Vec<Vec<&str>> = if silent {
        vec![
            vec!["-c", "copy", "-an"],
            vec!["-c:v", "libx264", "-pix_fmt", "yuv420p", "-an"],
            vec!["-c:v", "libopenh264", "-pix_fmt", "yuv420p", "-an"],
            vec!["-c:v", "mpeg4", "-q:v", "3", "-an"],
        ]
    } else {
        vec![
            vec!["-c", "copy"],
            vec![
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "256k",
            ],
            vec![
                "-c:v",
                "libopenh264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "256k",
            ],
            vec!["-c:v", "mpeg4", "-q:v", "3", "-c:a", "aac", "-b:a", "256k"],
        ]
    };
    let mut last = String::new();
    for codec in attempts {
        let _ = std::fs::remove_file(s.path("reel.mp4"));
        let mut a = args(&["-y", "-f", "concat", "-safe", "0", "-i", "list.txt"]);
        a.extend(args(&codec));
        a.extend(args(&["-movflags", "+faststart", "reel.mp4"]));
        let (ok, err) = ffmpeg(&a, Some(s.dir())).await?;
        if ok {
            return s.read("reel.mp4");
        }
        last = err;
    }
    fail(format!("ffmpeg falló al unir los clips: {last}"))
}

// ─── subtitles and graphics (ASS) ────────────────────────────────────────────

pub(crate) fn ass(hex: &str, alpha: u8) -> String {
    let h = hex.trim_start_matches('#');
    format!(
        "&H{alpha:02X}{}{}{}",
        h.get(4..6).unwrap_or("00"),
        h.get(2..4).unwrap_or("00"),
        h.get(0..2).unwrap_or("00")
    )
    .to_uppercase()
}

pub(crate) fn fmt_time(sec: f64) -> String {
    let s = sec.max(0.0);
    let whole = s.floor() as u64;
    format!(
        "{}:{:02}:{:02}.{:02}",
        whole / 3600,
        (whole % 3600) / 60,
        whole % 60,
        ((s.fract() * 100.0).round() as u64).min(99)
    )
}

pub(crate) fn esc(t: &str) -> String {
    t.chars()
        .filter(|c| !matches!(c, '{' | '}' | '\\'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Groups words into lines of up to `max_words`, cutting at punctuation.
pub(crate) fn group_words(words: &[Word], max_words: usize) -> Vec<Vec<Word>> {
    let (mut out, mut cur) = (vec![], vec![]);
    for w in words {
        cur.push(w.clone());
        if cur.len() >= max_words || w.text.ends_with(['.', '!', '?', '…', ';', ',']) {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub(crate) struct OverlayScene {
    pub start: f64,
    pub duration: f64,
    pub words: Vec<Word>,
    pub graphic: Value,
}

pub(crate) struct OverlaySpec {
    pub scenes: Vec<OverlayScene>,
    pub total: f64,
    pub subtitles: Option<Value>,
    pub graphics: Value,
}

fn font_name(f: &str) -> &'static str {
    match f {
        "sans" => "DejaVu Sans",
        "serif" => "DejaVu Serif",
        _ => "Montserrat",
    }
}

/// The ASS file with subtitles, graphics and the progress bar for a reel of `w`×`h`.
pub(crate) fn build_overlay_ass(spec: &OverlaySpec, w: u32, h: u32) -> String {
    let (wf, hf) = (w as f64, h as f64);
    let vertical = h >= w;
    let sub = spec.subtitles.as_ref();
    let g = &spec.graphics;
    let preset = sub.and_then(|s| s["preset"].as_str()).unwrap_or("classic");
    let base = (hf * if vertical { 0.042 } else { 0.06 }).round();
    let size_mul = match sub.and_then(|s| s["size"].as_str()).unwrap_or("m") {
        "s" => 0.8,
        "l" => 1.3,
        _ => 1.0,
    };
    let sub_size = (base
        * size_mul
        * if preset == "minimal" {
            0.85
        } else if preset == "pop" {
            1.15
        } else {
            1.0
        })
    .round();
    let outline = ((sub_size * 0.09).round()).max(2.0);
    let position = sub.and_then(|s| s["position"].as_str()).unwrap_or("bottom");
    let align = match position {
        "middle" => 5,
        "top" => 8,
        _ => 2,
    };
    let margin_v = (hf
        * match position {
            "middle" => 0.0,
            "top" => {
                if vertical {
                    0.12
                } else {
                    0.08
                }
            }
            _ => {
                if vertical {
                    0.17
                } else {
                    0.09
                }
            }
        })
    .round();
    let m_h = (wf * 0.07).round();
    let font = font_name(sub.and_then(|s| s["font"].as_str()).unwrap_or("montserrat"));
    let text = ass(
        sub.and_then(|s| s["color"].as_str()).unwrap_or("#FFFFFF"),
        0,
    );
    let hl = ass(
        sub.and_then(|s| s["highlight"].as_str())
            .unwrap_or("#FACC15"),
        0,
    );
    let accent = ass(g["accent"].as_str().unwrap_or("#2563EB"), 0);
    let boxed = preset == "box";
    let bold = if preset == "minimal" { 0 } else { -1 };
    let black = ass("#000000", 0);
    let styles = vec![
        format!(
            "Style: Sub,{font},{sub_size},{},{text},{},{},{bold},0,0,0,100,100,0,0,{},{},{},{align},{m_h},{m_h},{margin_v},1",
            if preset == "pop" { &hl } else { &text },
            if boxed {
                ass("#000000", 0x66)
            } else {
                black.clone()
            },
            ass("#000000", 0x80),
            if boxed { 3 } else { 1 },
            if boxed {
                (sub_size * 0.28).round()
            } else {
                outline
            },
            if boxed { 0.0 } else { 1.0 },
        ),
        format!(
            "Style: GTitle,{font},{},&H00FFFFFF,&H00FFFFFF,{accent},{accent},-1,0,0,0,100,100,0,0,3,{},0,8,{m_h},{m_h},{},1",
            (base * 1.35).round(),
            (base * 0.35).round(),
            (hf * 0.1).round()
        ),
        format!(
            "Style: GName,{font},{},&H00FFFFFF,&H00FFFFFF,{accent},{accent},-1,0,0,0,100,100,0,0,3,{},0,1,{m_h},{m_h},{},1",
            (base * 1.05).round(),
            (base * 0.28).round(),
            (hf * 0.3).round()
        ),
        format!(
            "Style: GRole,{font},{},&H00FFFFFF,&H00FFFFFF,{},{},0,0,0,0,100,100,0,0,3,{},0,1,{m_h},{m_h},{},1",
            (base * 0.78).round(),
            ass("#000000", 0x4d),
            ass("#000000", 0x4d),
            (base * 0.2).round(),
            (hf * 0.3).round() - (base * 1.9).round()
        ),
        format!(
            "Style: GStat,{font},{},{accent},{accent},&H00FFFFFF,&H80000000,-1,0,0,0,100,100,0,0,1,{},1,5,{m_h},{m_h},0,1",
            (base * 3.2).round(),
            ((base * 0.16).round()).max(3.0)
        ),
        format!(
            "Style: GStatLabel,{font},{},&H00FFFFFF,&H00FFFFFF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,{outline},1,5,{m_h},{m_h},0,1",
            base.round()
        ),
        format!(
            "Style: GCta,{font},{},&H00FFFFFF,&H00FFFFFF,{accent},{accent},-1,0,0,0,100,100,0,0,3,{},0,2,{m_h},{m_h},{},1",
            (base * 1.1).round(),
            (base * 0.4).round(),
            (hf * if vertical { 0.3 } else { 0.22 }).round()
        ),
    ];
    let mut ev: Vec<String> = vec![];
    let mut line = |layer: u8, a: f64, b: f64, style: &str, t: String| {
        ev.push(format!(
            "Dialogue: {layer},{},{},{style},,0,0,0,,{t}",
            fmt_time(a),
            fmt_time(b.max(a + 0.05))
        ))
    };
    // Progress bar: a rectangle on top that grows from 0 to 100 % over the whole reel.
    if g["enabled"] == true && g["progress_bar"] == true && spec.total > 0.0 {
        let bh = (hf * 0.008).round().max(4.0);
        line(
            0,
            0.0,
            spec.total,
            "Sub",
            format!(
                "{{\\an7\\pos(0,0)\\bord0\\shad0\\1c{accent}\\fscx0\\t(0,{},\\fscx100)\\p1}}m 0 0 l {w} 0 l {w} {bh} l 0 {bh}{{\\p0}}",
                (spec.total * 1000.0).round()
            ),
        );
    }
    for sc in &spec.scenes {
        let end = sc.start + sc.duration;
        let gr = &sc.graphic;
        let kind = gr["kind"].as_str().unwrap_or("none");
        let gtext = esc(gr["text"].as_str().unwrap_or_default());
        if g["enabled"] == true && kind != "none" && !gtext.is_empty() {
            let (cx, cy) = ((wf / 2.0).round(), (hf * 0.7).round());
            match kind {
                "title" => line(
                    1,
                    sc.start + 0.25,
                    (sc.start + 3.0).min(end - 0.25),
                    "GTitle",
                    format!(
                        "{{\\fad(250,250)\\move({cx},{},{cx},{},0,350)\\an8}}{gtext}",
                        (hf * 0.07).round(),
                        (hf * 0.1).round()
                    ),
                ),
                "lower_third" => {
                    let (a, b) = (sc.start + 0.5, (sc.start + 4.2).min(end - 0.2));
                    let off = -(wf * 0.4).round();
                    line(
                        1,
                        a,
                        b,
                        "GName",
                        format!(
                            "{{\\fad(250,250)\\move({off},{cy},{m_h},{cy},0,350)\\an1}}{gtext}"
                        ),
                    );
                    let sub_text = esc(gr["sub"].as_str().unwrap_or_default());
                    if !sub_text.is_empty() {
                        let y = cy + (base * 1.9).round();
                        line(
                            1,
                            a + 0.1,
                            b,
                            "GRole",
                            format!(
                                "{{\\fad(250,250)\\move({off},{y},{m_h},{y},0,350)\\an1}}{sub_text}"
                            ),
                        );
                    }
                }
                "stat" => {
                    let (a, b) = (sc.start + 0.3, (sc.start + 3.6).min(end - 0.2));
                    let y = (hf * 0.38).round();
                    line(
                        1,
                        a,
                        b,
                        "GStat",
                        format!(
                            "{{\\an5\\pos({cx},{y})\\fad(150,250)\\fscx40\\fscy40\\t(0,260,\\fscx108\\fscy108)\\t(260,420,\\fscx100\\fscy100)}}{gtext}"
                        ),
                    );
                    let sub_text = esc(gr["sub"].as_str().unwrap_or_default());
                    if !sub_text.is_empty() {
                        line(
                            1,
                            a + 0.15,
                            b,
                            "GStatLabel",
                            format!(
                                "{{\\an5\\pos({cx},{})\\fad(200,250)}}{sub_text}",
                                y + (base * 2.4).round()
                            ),
                        );
                    }
                }
                "cta" => {
                    let (a, b) = ((sc.start + 0.4).max(end - 3.4), end - 0.15);
                    line(
                        1,
                        a,
                        b,
                        "GCta",
                        format!(
                            "{{\\an2\\pos({cx},{})\\fad(300,200)\\fscx85\\fscy85\\t(0,300,\\fscx100\\fscy100)}}{gtext}  ➜",
                            (hf * if vertical { 0.7 } else { 0.78 }).round()
                        ),
                    );
                }
                _ => {}
            }
        }
        if let Some(sub) = sub {
            if sc.words.is_empty() {
                continue;
            }
            let upper = sub["uppercase"] == true || preset == "pop";
            let up = |x: String| if upper { x.to_uppercase() } else { x };
            let cleaned: Vec<Word> = sc
                .words
                .iter()
                .map(|w| Word {
                    text: super::gemini::strip_audio_tags(&w.text),
                    start: w.start,
                    end: w.end,
                })
                .filter(|w| !w.text.is_empty())
                .collect();
            let groups = group_words(&cleaned, 4);
            for (gi, grp) in groups.iter().enumerate() {
                // The last one leaves before the next scene starts to speak: during a transition the two would pile up.
                let next_start = groups
                    .get(gi + 1)
                    .and_then(|g| g.first())
                    .map(|w| w.start)
                    .or_else(|| {
                        let next = spec.scenes.iter().find(|n| n.start > sc.start)?;
                        Some(next.start + next.words.first()?.start - sc.start)
                    });
                let g_end = (grp[grp.len() - 1].end + 0.2).min(next_start.unwrap_or(f64::INFINITY));
                if preset == "karaoke" {
                    for (wi, w) in grp.iter().enumerate() {
                        let a = sc.start + w.start;
                        let b = sc.start
                            + if wi + 1 < grp.len() {
                                grp[wi + 1].start
                            } else {
                                g_end
                            };
                        let txt = grp
                            .iter()
                            .enumerate()
                            .map(|(xi, x)| {
                                if xi == wi {
                                    format!("{{\\c{hl}}}{}{{\\c{text}}}", up(esc(&x.text)))
                                } else {
                                    up(esc(&x.text))
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" ");
                        line(2, a, b, "Sub", txt);
                    }
                } else {
                    let pop = if preset == "pop" {
                        "{\\fscx70\\fscy70\\t(0,110,\\fscx104\\fscy104)\\t(110,200,\\fscx100\\fscy100)}"
                    } else {
                        ""
                    };
                    line(
                        2,
                        sc.start + grp[0].start,
                        sc.start + g_end,
                        "Sub",
                        format!(
                            "{pop}{}",
                            grp.iter()
                                .map(|x| up(esc(&x.text)))
                                .collect::<Vec<_>>()
                                .join(" ")
                        ),
                    );
                }
            }
        }
    }
    let mut out = vec![
        "[Script Info]".to_owned(), "ScriptType: v4.00+".into(), format!("PlayResX: {w}"), format!("PlayResY: {h}"), "WrapStyle: 0".into(), "ScaledBorderAndShadow: yes".into(), String::new(),
        "[V4+ Styles]".into(),
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding".into(),
    ];
    out.extend(styles);
    out.extend([
        "".into(),
        "[Events]".into(),
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text".into(),
    ]);
    out.extend(ev);
    out.push(String::new());
    out.join("\n")
}

/// Burns subtitles, graphics and the progress bar on the reel (re-encodes the video; the audio is not touched).
pub(crate) async fn burn_overlays(clip: &[u8], spec: &OverlaySpec) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("overlay")?;
    let input = s.write("in.mp4", clip)?;
    let (w, h) = probe_dims(&input).await;
    s.write("o.ass", build_overlay_ass(spec, w, h).as_bytes())?;
    let mut last = String::new();
    for enc in ENCODERS {
        let _ = std::fs::remove_file(s.path("out.mp4"));
        let mut a = args(&["-y", "-i", "in.mp4", "-vf", "ass=o.ass"]);
        a.extend(args(enc));
        a.extend(args(&[
            "-c:a",
            "copy",
            "-movflags",
            "+faststart",
            "out.mp4",
        ]));
        let (ok, err) = ffmpeg(&a, Some(s.dir())).await?;
        if ok {
            return s.read("out.mp4");
        }
        last = err;
    }
    fail(format!(
        "No se pudieron grabar los subtítulos y gráficos: {last}"
    ))
}

// ─── master audio ────────────────────────────────────────────────────────────

const MASTER_LUFS: f64 = -16.5;
const MASTER_LOUDNESS: &str = "loudnorm=I=-16.5:TP=-2:LRA=11";

pub(crate) struct MasterScene {
    pub path: PathBuf,
    pub start: f64,
    pub duration: f64,
    pub from: f64,
    pub has_audio: bool,
    pub channels: u32,
    pub fx: String,
}

pub(crate) struct MasterSpec {
    pub total: f64,
    pub overlap: f64,
    pub scenes: Vec<MasterScene>,
    pub music: Option<(PathBuf, f64)>,
}

/// The ffmpeg inputs and filter graph that build the whole audio of the reel in one pass.
pub(crate) fn build_master_filter(spec: &MasterSpec) -> (Vec<String>, String) {
    let n = spec.scenes.len();
    let (mut inputs, mut f, mut labels) = (vec![], vec![], String::new());
    let input_count = |inputs: &Vec<String>| inputs.iter().filter(|x| *x == "-i").count();
    for (i, s) in spec.scenes.iter().enumerate() {
        let fade_in = if i == 0 { 0.01 } else { spec.overlap.max(0.01) };
        let fade_out = if i == n - 1 {
            0.03
        } else {
            spec.overlap.max(0.01)
        };
        let dur = s.duration.max(0.05);
        let ms = (s.start * 1000.0).round().max(0.0) as i64;
        let fx = if s.fx.is_empty() {
            String::new()
        } else {
            format!("{},", s.fx)
        };
        let fi = fade_in.min(dur / 2.0);
        let fo = fade_out.min(dur / 2.0);
        let tail = format!(
            "{fx}afade=t=in:st=0:d={}:curve=qsin,afade=t=out:st={}:d={}:curve=qsin,adelay={ms}|{ms}",
            num(fi),
            num((dur - fo).max(0.0)),
            num(fo)
        );
        if s.has_audio {
            inputs.extend(["-i".to_owned(), s.path.to_string_lossy().into()]);
            let idx = input_count(&inputs) - 1;
            // Mono to stereo by duplicating the channel: `aformat` alone drops 3 dB.
            let to_stereo = if s.channels == 1 {
                format!("aresample={SR},pan=stereo|c0=c0|c1=c0")
            } else {
                format!("aresample={SR},aformat=channel_layouts=stereo")
            };
            f.push(format!(
                "[{idx}:a]atrim=start={}:end={},asetpts=PTS-STARTPTS,{to_stereo},{tail}[v{i}]",
                num(s.from),
                num(s.from + dur)
            ));
        } else {
            f.push(format!(
                "anullsrc=r={SR}:cl=stereo,atrim=0:{},{tail}[v{i}]",
                num(dur)
            ));
        }
        labels.push_str(&format!("[v{i}]"));
    }
    f.push(format!(
        "{labels}amix=inputs={n}:duration=longest:normalize=0:dropout_transition=0[voice]"
    ));
    let mut out = "[voice]".to_owned();
    if let Some((path, volume)) = &spec.music {
        inputs.extend([
            "-stream_loop".to_owned(),
            "-1".into(),
            "-i".into(),
            path.to_string_lossy().into(),
        ]);
        let mi = input_count(&inputs) - 1;
        let vol = volume.clamp(0.02, 0.6);
        let fo = (spec.total / 3.0).min(2.5);
        f.push(format!("[{mi}:a]aresample={SR},aformat=channel_layouts=stereo,volume={vol:.3},afade=t=in:d=1.5,afade=t=out:st={}:d={}[m]", num((spec.total - fo).max(0.0)), num(fo)));
        f.push("[voice]asplit=2[vv][sc]".into());
        f.push(
            "[m][sc]sidechaincompress=threshold=0.02:ratio=6:attack=15:release=350[duck]".into(),
        );
        f.push(
            "[vv][duck]amix=inputs=2:duration=first:normalize=0:dropout_transition=0[mix]".into(),
        );
        out = "[mix]".into();
    }
    // Social-media loudness (about −15 LUFS, peaks at −2 dB): without it the mix sat glued to the ceiling.
    f.push(format!(
        "{out}{MASTER_LOUDNESS},aresample={SR},alimiter=limit=0.85,apad=whole_dur={},atrim=0:{}[a]",
        num(spec.total + 0.2),
        num(spec.total)
    ));
    (inputs, f.join(";"))
}

/// The gain in dB that takes the mix to the loudness of the reel. None when it cannot be measured (or it is silence).
async fn master_gain(inputs: &[String], filter: &str) -> Option<f64> {
    let measure = filter.replace(
        MASTER_LOUDNESS,
        &format!("{MASTER_LOUDNESS}:print_format=json"),
    );
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-nostats"])
        .args(inputs)
        .args([
            "-filter_complex",
            &measure,
            "-map",
            "[a]",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .ok()?;
    let log = String::from_utf8_lossy(&out.stderr);
    let level: f64 = log
        .split("\"input_i\"")
        .nth(1)?
        .split('"')
        .nth(1)?
        .parse()
        .ok()?;
    (level.is_finite() && level > -60.0).then(|| (MASTER_LUFS - level).clamp(-20.0, 20.0))
}

/// Builds the master track (one 192k AAC) and returns the bytes of an .m4a.
pub(crate) async fn build_master_audio(spec: &MasterSpec) -> MediaResult<Vec<u8>> {
    if spec.scenes.is_empty() {
        return fail("No hay escenas de las que armar el audio.");
    }
    let s = Scratch::new("master")?;
    let (inputs, mut filter) = build_master_filter(spec);
    // One gain for the whole reel: `loudnorm` in a single pass rides the level and the voice swells and sinks.
    if let Some(gain) = master_gain(&inputs, &filter).await {
        filter = filter.replace(
            MASTER_LOUDNESS,
            &format!("volume={gain:.2}dB,alimiter=limit=0.79:attack=5:release=80:level=false"),
        );
    }
    let mut a = args(&["-y"]);
    a.extend(inputs);
    a.extend(args(&[
        "-filter_complex",
        &filter,
        "-map",
        "[a]",
        "-t",
        &format!("{:.3}", spec.total),
        "-ar",
        &SR.to_string(),
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        &s.path("master.m4a").to_string_lossy(),
    ]));
    let (ok, err) = ffmpeg(&a, None).await?;
    if !ok {
        return fail(format!("No se pudo armar el audio final: {err}"));
    }
    s.read("master.m4a")
}

/// Joins the video (without audio) and the master track without re-encoding either.
pub(crate) async fn mux_audio(video: &[u8], audio: &[u8]) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("mux")?;
    s.write("v.mp4", video)?;
    s.write("a.m4a", audio)?;
    let (ok, err) = ffmpeg(
        &args(&[
            "-y",
            "-i",
            "v.mp4",
            "-i",
            "a.m4a",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
            "out.mp4",
        ]),
        Some(s.dir()),
    )
    .await?;
    if !ok {
        return fail(format!("No se pudo unir el audio al video: {err}"));
    }
    s.read("out.mp4")
}

/// Background music under the voice of an already joined reel (used when the audio is not built as a master track).
pub(crate) async fn mix_background_music(
    reel: &[u8],
    music: &Path,
    volume: f64,
    total: f64,
) -> MediaResult<Vec<u8>> {
    let s = Scratch::new("music")?;
    let reel_path = s.write("reel.mp4", reel)?;
    let total = total.max(1.0);
    let fade_out = (total / 3.0).min(2.5);
    let vol = volume.clamp(0.02, 0.6);
    let has_audio = probe_audio(&reel_path).await.is_some_and(|(a, _)| a);
    let channels = probe_audio(&reel_path).await.map_or(2, |(_, c)| c);
    let to_stereo = if channels == 1 {
        "aformat=sample_rates=44100,pan=stereo|c0=c0|c1=c0"
    } else {
        "aformat=sample_rates=44100:channel_layouts=stereo"
    };
    let m = music.to_string_lossy().to_string();
    let mut a = args(&[
        "-y",
        "-i",
        "reel.mp4",
        "-stream_loop",
        "-1",
        "-i",
        &m,
        "-filter_complex",
    ]);
    a.push(if has_audio {
        format!("[1:a]aformat=sample_rates=44100:channel_layouts=stereo,volume={vol:.3},afade=t=in:d=1.5,afade=t=out:st={:.2}:d={fade_out:.2}[m];[0:a]{to_stereo},asplit=2[v][sc];[m][sc]sidechaincompress=threshold=0.02:ratio=6:attack=15:release=350[duck];[v][duck]amix=inputs=2:duration=first:normalize=0:dropout_transition=0,alimiter=limit=0.95[a]", (total - fade_out).max(0.0))
    } else {
        format!("[1:a]volume={:.3},afade=t=in:d=1.5,afade=t=out:st={:.2}:d={fade_out:.2}[a]", (vol * 2.0).min(0.6), (total - fade_out).max(0.0))
    });
    a.extend(args(&[
        "-map",
        "0:v",
        "-map",
        "[a]",
        "-t",
        &format!("{total:.2}"),
        "-c:v",
        "copy",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-movflags",
        "+faststart",
        "out.mp4",
    ]));
    let (ok, err) = ffmpeg(&a, Some(s.dir())).await?;
    if !ok {
        return fail(format!("No se pudo mezclar la música: {err}"));
    }
    s.read("out.mp4")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(t: &str, a: f64, b: f64) -> Word {
        Word {
            text: t.into(),
            start: a,
            end: b,
        }
    }

    #[test]
    fn the_trim_keeps_the_speech_with_a_margin_and_skips_small_savings() {
        let words = [w("a", 1.0, 1.4), w("b", 5.0, 5.5)];
        assert_eq!(trim_window(&words, 8.0, true, 0.2, 0.35), Some((0.8, 5.85)));
        assert_eq!(trim_window(&words, 8.0, false, 0.2, 0.35), None);
        assert_eq!(trim_window(&[], 8.0, true, 0.2, 0.35), None);
        // it would save less than 0.3 s
        assert_eq!(trim_window(&[w("a", 0.1, 7.5)], 8.0, true, 0.2, 0.35), None);
    }

    #[test]
    fn transitions_never_exceed_forty_percent_of_the_shortest_scene() {
        assert_eq!(effective_transition("fade", 0.4, &[5.0, 5.0]), 0.4);
        assert!((effective_transition("fade", 1.0, &[3.0, 5.0]) - 1.0).abs() < 1e-9);
        assert!((effective_transition("fade", 1.0, &[2.0, 5.0]) - 0.8).abs() < 1e-9);
        assert_eq!(effective_transition("none", 0.4, &[5.0, 5.0]), 0.0);
        assert_eq!(effective_transition("fade", 0.4, &[5.0]), 0.0);
        assert_eq!(scene_starts(&[4.0, 5.0, 6.0], 0.4), vec![0.0, 3.6, 8.2]);
    }

    #[test]
    fn words_are_spread_over_the_speech_by_their_length() {
        let spread = spread_words("[excited] Hola, mundo grande", 1.0, 3.0);
        assert_eq!(spread.len(), 3);
        assert!((spread[0].start - 1.0).abs() < 1e-9);
        assert!((spread[2].end - 3.0).abs() < 1e-9);
        assert!(spread[0].end <= spread[1].start + 1e-9);
        assert!(spread_words("", 0.0, 1.0).is_empty());
    }

    #[test]
    fn captions_group_by_four_words_and_at_punctuation() {
        let words: Vec<Word> = [
            "Hola", "a", "todos.", "Hoy", "vemos", "cinco", "cosas", "nuevas",
        ]
        .iter()
        .enumerate()
        .map(|(i, t)| w(t, i as f64, i as f64 + 0.5))
        .collect();
        let g = group_words(&words, 4);
        assert_eq!(g.iter().map(Vec::len).collect::<Vec<_>>(), vec![3, 4, 1]);
    }

    #[test]
    fn the_voice_is_cut_only_in_its_pauses_and_nothing_overlaps_or_is_lost() {
        let from = [
            w("Hola", 0.1, 0.4),
            w("a", 0.45, 0.5),
            w("todos.", 0.55, 1.0),
            w("Hoy", 1.4, 1.6),
            w("vemos", 1.65, 2.0),
        ];
        let to = [
            w("Hola", 0.3, 0.9),
            w("a", 0.9, 1.0),
            w("todos.", 1.0, 1.4),
            w("Hoy", 1.9, 2.0),
            w("vemos", 2.1, 2.5),
        ];
        let (pieces, words) = plan_phrases(&from, &to, 2.4, 4.0);
        assert_eq!(pieces.len(), 2, "one slice per phrase: {pieces:?}");
        for p in &pieces {
            assert!((MIN_TEMPO..=MAX_TEMPO).contains(&p.tempo), "{p:?}");
        }
        let end = |p: &Piece| p.delay + (p.to - p.from) / p.tempo;
        assert!(pieces[1].delay + 1e-9 >= end(&pieces[0]));
        // each phrase starts where the lips start it, and the subtitles follow the voice
        assert!((words[0].start - 0.3).abs() < 0.01 && (words[3].start - 1.9).abs() < 0.01);
        assert_eq!(words.len(), 5);
        assert!(words.windows(2).all(|p| p[1].start >= p[0].end - 1e-9));
        // a target that ends too late is pulled back inside the clip
        let late: Vec<Word> = to
            .iter()
            .map(|x| w(&x.text, x.start + 1.6, x.end + 1.6))
            .collect();
        let (pieces, _) = plan_phrases(&from, &late, 2.4, 4.0);
        assert!(end(&pieces[1]) <= 4.0 + 1e-9, "{pieces:?}");
        // a voice longer than the clip is sped up by the same amount everywhere
        let (pieces, _) = plan_phrases(&from, &to, 2.4, 1.6);
        assert!(end(&pieces[1]) <= 1.6 + 1e-9, "{pieces:?}");
        // a target with other words (Gemini said it differently) does not break it
        assert_eq!(plan_phrases(&from, &to[..2], 2.4, 4.0).1.len(), 5);
        assert!(plan_phrases(&[], &to, 2.4, 4.0).0.is_empty());
    }

    fn base_spec() -> MasterSpec {
        MasterSpec {
            total: 9.0,
            overlap: 0.4,
            scenes: vec![
                MasterScene {
                    path: "a.mp4".into(),
                    start: 0.0,
                    duration: 5.0,
                    from: 0.2,
                    has_audio: true,
                    channels: 1,
                    fx: "highpass=f=100".into(),
                },
                MasterScene {
                    path: "b.mp4".into(),
                    start: 4.6,
                    duration: 4.4,
                    from: 0.0,
                    has_audio: false,
                    channels: 2,
                    fx: String::new(),
                },
            ],
            music: Some(("m.mp3".into(), 0.14)),
        }
    }

    #[test]
    fn the_master_filter_places_every_scene_ducks_the_music_and_normalizes_once() {
        let (inputs, filter) = build_master_filter(&base_spec());
        // the clip, then the looping music
        assert_eq!(
            inputs,
            vec!["-i", "a.mp4", "-stream_loop", "-1", "-i", "m.mp3"]
        );
        assert!(
            filter.contains("[0:a]atrim=start=0.2000:end=5.2000"),
            "{filter}"
        );
        assert!(
            filter.contains("pan=stereo|c0=c0|c1=c0"),
            "mono voices are duplicated, not attenuated"
        );
        assert!(
            filter.contains("highpass=f=100,afade=t=in"),
            "the effect is applied before the fades"
        );
        assert!(filter.contains("adelay=4600|4600"));
        assert!(
            filter.contains("anullsrc=r=48000:cl=stereo,atrim=0:4.4000"),
            "a clip without audio gives silence"
        );
        assert!(
            filter.contains("[1:a]aresample=48000,aformat=channel_layouts=stereo,volume=0.140")
        );
        assert!(filter.contains("sidechaincompress"));
        assert_eq!(filter.matches("loudnorm").count(), 1);
        assert!(filter.ends_with("atrim=0:9.0000[a]"));
        let mut no_music = base_spec();
        no_music.music = None;
        let (inputs, filter) = build_master_filter(&no_music);
        assert_eq!(inputs, vec!["-i", "a.mp4"]);
        assert!(!filter.contains("sidechaincompress"));
        assert!(filter.contains("[voice]loudnorm"));
    }

    fn overlay() -> OverlaySpec {
        OverlaySpec {
            total: 8.0,
            subtitles: Some(
                serde_json::json!({"preset":"karaoke","position":"bottom","size":"m","uppercase":false,"color":"#FFFFFF","highlight":"#FACC15","font":"montserrat"}),
            ),
            graphics: serde_json::json!({"enabled":true,"accent":"#2563EB","progress_bar":true}),
            scenes: vec![
                OverlayScene {
                    start: 0.0,
                    duration: 4.0,
                    words: vec![w("Hola", 0.5, 0.9), w("mundo", 1.0, 1.5)],
                    graphic: serde_json::json!({"kind":"title","text":"Bienvenida","sub":""}),
                },
                OverlayScene {
                    start: 3.6,
                    duration: 4.4,
                    words: vec![w("[excited]", 0.0, 0.0), w("Adiós.", 0.4, 0.9)],
                    graphic: serde_json::json!({"kind":"stat","text":"73 %","sub":"adoptan IA"}),
                },
            ],
        }
    }

    #[test]
    fn the_overlay_file_has_subtitles_graphics_and_the_progress_bar() {
        let ass = build_overlay_ass(&overlay(), 720, 1280);
        assert!(ass.contains("PlayResX: 720") && ass.contains("PlayResY: 1280"));
        assert!(ass.contains("Style: Sub,Montserrat,"));
        assert!(ass.contains(",GTitle,,0,0,0,,{\\fad(250,250)"), "{ass}");
        assert!(ass.contains("Bienvenida"));
        assert!(ass.contains("73 %") && ass.contains("adoptan IA"));
        assert!(ass.contains("\\p1}m 0 0 l 720 0"), "the progress bar");
        // karaoke: one line per word, the active one in the highlight color (BGR of #FACC15)
        assert!(
            ass.contains("{\\c&H0015CCFA}Hola{\\c&H00FFFFFF} mundo"),
            "{ass}"
        );
        // audio tags are not captioned
        assert!(!ass.contains("excited"));
        assert!(ass.contains("Adiós."));
    }

    #[test]
    fn the_last_subtitle_leaves_before_the_next_scene_speaks() {
        let mut o = overlay();
        o.scenes[0].words[1].end = 3.95;
        o.scenes[1].words = vec![w("Adiós.", 0.2, 0.9)];
        let ass = build_overlay_ass(&o, 720, 1280);
        let line = ass.lines().find(|l| l.contains("}mundo")).unwrap();
        assert!(line.contains(&fmt_time(3.8)), "{line}");
    }

    #[test]
    fn graphics_can_be_turned_off_and_uppercase_applies() {
        let mut o = overlay();
        o.graphics["enabled"] = serde_json::json!(false);
        o.subtitles.as_mut().unwrap()["preset"] = serde_json::json!("classic");
        o.subtitles.as_mut().unwrap()["uppercase"] = serde_json::json!(true);
        let ass = build_overlay_ass(&o, 720, 1280);
        assert!(!ass.contains("Bienvenida") && !ass.contains("\\p1}m"));
        assert!(ass.contains("HOLA MUNDO"));
    }

    #[test]
    fn times_and_colors_follow_the_ass_format() {
        assert_eq!(fmt_time(3.456), "0:00:03.46");
        assert_eq!(fmt_time(3725.0), "1:02:05.00");
        assert_eq!(ass("#FACC15", 0), "&H0015CCFA");
        assert_eq!(ass("#000000", 0x66), "&H66000000");
    }

    // ── real ffmpeg ──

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

    async fn make_clips(s: &Scratch) -> (PathBuf, PathBuf) {
        let a = s.path("a.mp4");
        let b = s.path("b.mp4");
        run(&[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=160x284:r=24:d=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:d=3",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "-shortest",
            a.to_str().unwrap(),
        ]);
        run(&[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=160x284:r=24:d=3",
            "-c:v",
            "mpeg4",
            b.to_str().unwrap(),
        ]);
        (a, b)
    }

    #[tokio::test]
    async fn real_ffmpeg_takes_a_still_of_a_clip() {
        if !have_ffmpeg() {
            return;
        }
        let s = Scratch::new("test").unwrap();
        let (a, _) = make_clips(&s).await;
        let jpg = poster_frame(&std::fs::read(&a).unwrap()).await.unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8]), "es un JPEG");
        assert!(poster_frame(b"no es un video").await.is_err());
    }

    #[tokio::test]
    async fn real_ffmpeg_joins_burns_and_builds_the_master_audio() {
        if !have_ffmpeg() {
            return;
        }
        let s = Scratch::new("test").unwrap();
        let (a, b) = make_clips(&s).await;
        assert!((duration_of(&a).await - 3.0).abs() < 0.2);
        assert_eq!(probe_audio(&a).await, Some((true, 1)));
        assert_eq!(probe_audio(&b).await, Some((false, 2)));
        assert_eq!(probe_audio(&s.path("nope.mp4")).await, None);
        // join with a transition: shorter by the overlap, both clips present
        let joined =
            join_with_transitions(&[a.clone(), b.clone()], &[3.0, 3.0], "fade", 0.4, false)
                .await
                .unwrap();
        let jp = s.write("joined.mp4", &joined).unwrap();
        assert!(
            (duration_of(&jp).await - 5.6).abs() < 0.25,
            "{}",
            duration_of(&jp).await
        );
        // plain concatenation copies the streams
        let cat = concat_clips(&[b.clone(), b.clone()], true).await.unwrap();
        assert!((duration_of(&s.write("cat.mp4", &cat).unwrap()).await - 6.0).abs() < 0.3);
        // burn subtitles and graphics
        let spec = OverlaySpec {
            total: 5.6,
            subtitles: Some(serde_json::json!({"preset":"classic"})),
            graphics: serde_json::json!({"enabled":true,"accent":"#2563EB","progress_bar":true}),
            scenes: vec![OverlayScene {
                start: 0.0,
                duration: 3.0,
                words: vec![w("Hola", 0.2, 0.6)],
                graphic: serde_json::json!({"kind":"title","text":"Hola"}),
            }],
        };
        let burned = burn_overlays(&joined, &spec).await.unwrap();
        assert!(burned.len() > 1000);
        // master audio: clip with voice + silent clip, exact length, one AAC
        let master = build_master_audio(&MasterSpec {
            total: 5.6,
            overlap: 0.4,
            scenes: vec![
                MasterScene {
                    path: a.clone(),
                    start: 0.0,
                    duration: 3.0,
                    from: 0.0,
                    has_audio: true,
                    channels: 1,
                    fx: fx_none(),
                },
                MasterScene {
                    path: b.clone(),
                    start: 2.6,
                    duration: 3.0,
                    from: 0.0,
                    has_audio: false,
                    channels: 2,
                    fx: String::new(),
                },
            ],
            music: None,
        })
        .await
        .unwrap();
        let mp = s.write("master.m4a", &master).unwrap();
        assert!(
            (duration_of(&mp).await - 5.6).abs() < 0.15,
            "{}",
            duration_of(&mp).await
        );
        let muxed = mux_audio(&joined, &master).await.unwrap();
        assert_eq!(
            probe_audio(&s.write("muxed.mp4", &muxed).unwrap())
                .await
                .map(|(h, _)| h),
            Some(true)
        );
    }

    fn fx_none() -> String {
        super::super::fx::filter("studio").to_owned()
    }

    #[tokio::test]
    async fn real_ffmpeg_puts_a_voice_on_a_silent_clip_without_cutting_the_video() {
        if !have_ffmpeg() {
            return;
        }
        let s = Scratch::new("test").unwrap();
        let (_, b) = make_clips(&s).await;
        let voice = s.path("v.mp3");
        run(&[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:d=1",
            "-c:a",
            "libmp3lame",
            voice.to_str().unwrap(),
        ]);
        let clip = std::fs::read(&b).unwrap();
        let out = mix_dialogue(&clip, &std::fs::read(&voice).unwrap(), 1.0, 0.3)
            .await
            .unwrap();
        let op = s.write("out.mp4", &out).unwrap();
        // a 1 s voice over a 3 s clip keeps the 3 s
        assert!(
            (duration_of(&op).await - 3.0).abs() < 0.2,
            "{}",
            duration_of(&op).await
        );
        assert_eq!(probe_audio(&op).await.map(|(h, _)| h), Some(true));
        let swapped = replace_audio(&clip, &std::fs::read(&voice).unwrap(), 1.0)
            .await
            .unwrap();
        assert!((duration_of(&s.write("sw.mp4", &swapped).unwrap()).await - 3.0).abs() < 0.2);
        let wav = extract_audio(&out).await.unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        // the speech span of a 1 s tone inside 3 s of mixed audio
        let (start, end, dur) = speech_span(&wav).await.unwrap();
        assert!(dur > 2.5 && start < 0.5 && end > 0.5, "{start} {end} {dur}");
    }

    #[tokio::test]
    async fn real_ffmpeg_warps_a_voice_onto_target_timings() {
        if !have_ffmpeg() {
            return;
        }
        let s = Scratch::new("test").unwrap();
        let tts = s.path("tts.mp3");
        run(&[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:d=2",
            "-c:a",
            "libmp3lame",
            tts.to_str().unwrap(),
        ]);
        let from = [w("a", 0.1, 0.8), w("b", 1.0, 1.9)];
        let to = [w("a", 0.5, 1.2), w("b", 2.0, 2.9)];
        let (out, words) = warp_to_timing(&std::fs::read(&tts).unwrap(), &from, &to, 4.0)
            .await
            .unwrap();
        assert!((words[0].start - 0.5).abs() < 0.02, "{words:?}");
        let op = s.write("w.wav", &out).unwrap();
        assert!(
            (duration_of(&op).await - 4.0).abs() < 0.1,
            "{}",
            duration_of(&op).await
        );
        assert!(warp_to_timing(&[1, 2, 3], &[], &to, 4.0).await.is_err());
        // the whole voice in one piece: as long as the clip, and refused when it cannot fit
        let bytes = std::fs::read(&tts).unwrap();
        let (out, words) = lay_whole(&bytes, &from, 1.0, 4.0).await.unwrap();
        let op = s.write("l.wav", &out).unwrap();
        assert!((duration_of(&op).await - 4.0).abs() < 0.1);
        assert!((words[0].start - 1.05).abs() < 0.02 && (words[1].end - 2.85).abs() < 0.02);
        assert!(lay_whole(&bytes, &from, 0.0, 1.0).await.is_err());
    }
}
