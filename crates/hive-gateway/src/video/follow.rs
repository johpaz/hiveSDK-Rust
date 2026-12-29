//! The person's voice on the lips of Gemini's speech, sound by sound. Both audios say the same line, so they are compared
//! with each other (dynamic time warping over the spectrum) to know which instant of one is which of the other: no
//! service, permission or word times are needed. The voice is then stretched continuously, never cut: it runs a little
//! faster or slower to stay on the lips, and what differs most is absorbed by the pauses.
use std::f32::consts::PI;

/// The sample rate the two audios are compared at.
pub(crate) const COMPARE_RATE: usize = 16_000;
/// The step of the comparison and of the time map, in seconds.
const STEP: f64 = 0.01;
const COEFS: usize = 13;
/// How much slower or faster a spoken stretch may run before it stops sounding natural.
const SLOWEST: f64 = 0.72;
const FASTEST: f64 = 1.45;
/// A pause may be stretched or skipped much more: nobody hears it.
const PAUSE_SLOWEST: f64 = 0.05;
const PAUSE_FASTEST: f64 = 5.0;
/// Above this mean distance the two audios do not say the same.
const MAX_DISTANCE: f32 = 1.3;

/// For each step of the clip, the instant of the voice (seconds) that is heard there.
#[derive(Debug, Clone)]
pub(crate) struct TimeMap {
    at: Vec<f64>,
    /// Mean difference (seconds) between where the lips say a sound and where the voice does.
    pub off: f64,
}

impl TimeMap {
    /// When an instant of the voice is heard in the clip.
    pub fn heard_at(&self, t: f64) -> f64 {
        let i = self.at.partition_point(|x| *x < t);
        if i == 0 {
            return 0.0;
        }
        if i == self.at.len() {
            return self.at.len() as f64 * STEP;
        }
        let (a, b) = (self.at[i - 1], self.at[i]);
        ((i - 1) as f64 + if b > a { (t - a) / (b - a) } else { 0.0 }) * STEP
    }

    /// The instant of the voice heard at `t` seconds of the clip.
    fn source(&self, t: f64) -> f64 {
        let x = (t / STEP).max(0.0);
        let i = (x as usize).min(self.at.len() - 1);
        let j = (i + 1).min(self.at.len() - 1);
        self.at[i] + (self.at[j] - self.at[i]) * (x - i as f64).min(1.0)
    }
}

/// In-place radix-2 FFT.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (sin, cos) = (-2.0 * PI * k as f32 / len as f32).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let (r, i) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                (re[b], im[b]) = (re[a] - r, im[a] - i);
                re[a] += r;
                im[a] += i;
            }
        }
        len <<= 1;
    }
}

struct Sound {
    /// Cepstral coefficients, each with the same mean and spread over the speech.
    coefs: Vec<[f32; COEFS]>,
    /// How loud each step is, from 0 (the background) to 1 (the voice).
    level: Vec<f32>,
}

fn analyze(x: &[f32]) -> Sound {
    const WINDOW: usize = 400;
    const SIZE: usize = 512;
    const BANDS: usize = 26;
    let hop = (COMPARE_RATE as f64 * STEP) as usize;
    let mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
    let hz = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
    let (lo, hi) = (mel(100.0), mel(7000.0));
    let edges: Vec<f32> = (0..BANDS + 2)
        .map(|i| {
            hz(lo + (hi - lo) * i as f32 / (BANDS + 1) as f32) * SIZE as f32 / COMPARE_RATE as f32
        })
        .collect();
    let (mut coefs, mut db) = (vec![], vec![]);
    for f in 0..x.len() / hop {
        let (mut re, mut im) = ([0f32; SIZE], [0f32; SIZE]);
        for (k, v) in re.iter_mut().enumerate().take(WINDOW) {
            // Centred on the step, so that the times are not late by half a window.
            let i = (f * hop + k) as isize - (WINDOW / 2) as isize;
            let s = |i: isize| {
                usize::try_from(i)
                    .ok()
                    .and_then(|i| x.get(i))
                    .copied()
                    .unwrap_or(0.0)
            };
            *v = (s(i) - 0.95 * s(i - 1))
                * (0.54 - 0.46 * (2.0 * PI * k as f32 / WINDOW as f32).cos());
        }
        fft(&mut re, &mut im);
        let mut bands = [0f32; BANDS];
        for (b, band) in bands.iter_mut().enumerate() {
            let (l, c, r) = (edges[b], edges[b + 1], edges[b + 2]);
            for k in l as usize..=(r as usize).min(SIZE / 2) {
                let k_f = k as f32;
                let w = ((k_f - l) / (c - l)).min((r - k_f) / (r - c)).max(0.0);
                *band += w * (re[k] * re[k] + im[k] * im[k]);
            }
        }
        db.push(10.0 * (bands.iter().sum::<f32>() + 1e-7).log10());
        let logs = bands.map(|b| (b + 1e-5).ln());
        let mut c = [0f32; COEFS];
        for (q, v) in c.iter_mut().enumerate() {
            *v = logs
                .iter()
                .enumerate()
                .map(|(b, l)| l * (PI * (q + 1) as f32 * (b as f32 + 0.5) / BANDS as f32).cos())
                .sum();
        }
        coefs.push(c);
    }
    let mut sorted = db.clone();
    sorted.sort_by(f32::total_cmp);
    let pick = |q: f32| {
        sorted
            .get((sorted.len() as f32 * q) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let top = pick(0.95);
    let floor = pick(0.05).max(top - 45.0).min(top - 6.0);
    // Digital silence has no voice, however even it is.
    let silent = top < -40.0;
    let level: Vec<f32> = db
        .iter()
        .map(|d| {
            if silent {
                0.0
            } else {
                ((d - floor) / (top - floor)).clamp(0.0, 1.0)
            }
        })
        .collect();
    // The voice and the microphone are different: only the shape over time is compared.
    let spoken: Vec<usize> = (0..coefs.len()).filter(|i| level[*i] > 0.5).collect();
    let n = spoken.len().max(1) as f32;
    for q in 0..COEFS {
        let mean = spoken.iter().map(|i| coefs[*i][q]).sum::<f32>() / n;
        let var = spoken
            .iter()
            .map(|i| (coefs[*i][q] - mean).powi(2))
            .sum::<f32>()
            / n;
        let sd = var.sqrt().max(1e-3);
        for c in &mut coefs {
            c[q] = ((c[q] - mean) / sd).clamp(-3.0, 3.0);
        }
    }
    Sound { coefs, level }
}

/// Which instant of `voice` goes on each instant of `lips` (both mono at [`COMPARE_RATE`]). None when they do not say the
/// same or the voice cannot follow.
pub(crate) fn follow(voice: &[f32], lips: &[f32]) -> Option<TimeMap> {
    let (v, l) = (analyze(voice), analyze(lips));
    let (n, m) = (v.coefs.len(), l.coefs.len());
    let first = v.level.iter().position(|x| *x > 0.35)?;
    let last = v.level.iter().rposition(|x| *x > 0.35)?;
    let rows = last + 1 - first;
    if rows < 20 || m < 20 || n == 0 {
        return None;
    }
    let distance = |i: usize, j: usize| {
        let (a, b) = (&v.coefs[first + i], &l.coefs[j]);
        let (la, lb) = (v.level[first + i], l.level[j]);
        let shape =
            (a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f32>() / COEFS as f32).sqrt();
        // In a pause the spectrum is only background: there the level decides.
        shape * la.max(lb) + 2.0 * (la - lb).abs()
    };
    // Time that passes in one audio only is cheap in a pause and costs in the middle of a word.
    let hold = |level: f32| 0.05 + 0.6 * level;
    let mut cost = vec![f32::INFINITY; rows * m];
    let mut from = vec![0u8; rows * m];
    let mut skipped = 0.0;
    for j in 0..m {
        // What the clip has before the voice starts is left out; leaving speech out costs.
        cost[j] = skipped + distance(0, j);
        from[j] = 3;
        skipped += 1.5 * l.level[j].powi(2);
        if j > 0 {
            let stay = cost[j - 1] + distance(0, j) + hold(l.level[j]);
            if stay < cost[j] {
                (cost[j], from[j]) = (stay, 2);
            }
        }
    }
    for i in 1..rows {
        for j in 0..m {
            let d = distance(i, j);
            let mut best = (cost[(i - 1) * m + j] + d + hold(v.level[first + i]), 1);
            if j > 0 {
                let both = cost[(i - 1) * m + j - 1] + d;
                if both <= best.0 {
                    best = (both, 0);
                }
                let stay = cost[i * m + j - 1] + d + hold(l.level[j]);
                if stay < best.0 {
                    best = (stay, 2);
                }
            }
            (cost[i * m + j], from[i * m + j]) = best;
        }
    }
    let (mut end, mut best, mut after) = (m - 1, f32::INFINITY, 0.0);
    for j in (0..m).rev() {
        let c = cost[(rows - 1) * m + j] + after;
        if c < best {
            (end, best) = (j, c);
        }
        after += 1.5 * l.level[j].powi(2);
    }
    // Back along the path: the instants of the voice that go on each step of the clip.
    let mut sums = vec![(0.0_f64, 0u32); m];
    let (mut i, mut j) = (rows - 1, end);
    let (mut total, mut count) = (0.0, 0u32);
    loop {
        sums[j].0 += (first + i) as f64 * STEP;
        sums[j].1 += 1;
        total += distance(i, j);
        count += 1;
        match from[i * m + j] {
            0 => (i, j) = (i - 1, j - 1),
            1 => i -= 1,
            2 => j -= 1,
            _ => break,
        }
    }
    let start = j;
    if total / count as f32 > MAX_DISTANCE {
        return None;
    }
    let mut wanted: Vec<f64> = (0..m)
        .map(|j| {
            if j < start {
                first as f64 * STEP - (start - j) as f64 * STEP
            } else if j > end {
                last as f64 * STEP + (j - end) as f64 * STEP
            } else {
                sums[j].0 / f64::from(sums[j].1.max(1))
            }
        })
        .collect();
    // The path may wait on the first sound after a pause; the wait belongs to the whole pause, which can be stretched.
    let quiet = |k: usize| v.level[k] <= 0.3;
    let mut k = first;
    while k <= last {
        if !quiet(k) {
            k += 1;
            continue;
        }
        let begin = k;
        while k <= last && quiet(k) {
            k += 1;
        }
        if k - begin < 8 {
            continue;
        }
        let (a, b) = (begin as f64 * STEP, (k + 3) as f64 * STEP);
        let j0 = (start..=end)
            .rev()
            .find(|j| wanted[*j] <= a)
            .unwrap_or(start);
        let j1 = (j0..=end).find(|j| wanted[*j] >= b).unwrap_or(end);
        let (w0, w1) = (wanted[j0], wanted[j1]);
        for (k, w) in wanted[j0..j1].iter_mut().enumerate() {
            *w = w0 + (w1 - w0) * k as f64 / (j1 - j0) as f64;
        }
    }
    // The path goes in steps: smoothed over a tenth of a second it is a speed.
    let raw = wanted.clone();
    for (j, w) in wanted.iter_mut().enumerate() {
        let r = 5.min(j).min(m - 1 - j);
        *w = raw[j - r..=j + r].iter().sum::<f64>() / (2 * r + 1) as f64;
    }
    // The voice goes after the wanted instant, looking a little ahead, at a speed that still sounds natural.
    let speech = |t: f64| {
        let k = (t / STEP).max(0.0) as usize;
        t >= 0.0 && (k.saturating_sub(3)..=k + 3).any(|k| v.level.get(k).is_some_and(|x| *x > 0.3))
    };
    const AHEAD: usize = 8;
    let mut at = Vec::with_capacity(m);
    let mut t = wanted[0];
    for j in 0..m {
        at.push(t);
        let goal = wanted[(j + AHEAD).min(m - 1)] + (AHEAD - (m - 1 - j).min(AHEAD)) as f64 * STEP;
        let (slow, fast) = if speech(t) {
            (SLOWEST, FASTEST)
        } else {
            (PAUSE_SLOWEST, PAUSE_FASTEST)
        };
        t += ((goal - t) / AHEAD as f64).clamp(slow * STEP, fast * STEP);
    }
    // Nothing of the line may be left out.
    if t < last as f64 * STEP {
        return None;
    }
    let spoken: Vec<usize> = (start..=end).filter(|j| speech(at[*j])).collect();
    let off = spoken
        .iter()
        .map(|j| (at[*j] - wanted[*j]).abs())
        .sum::<f64>()
        / spoken.len().max(1) as f64;
    Some(TimeMap { at, off })
}

/// The voice (mono, at `rate`) stretched along the map to `total` seconds. Each piece is taken where it continues the
/// wave of the one before (WSOLA), so the pitch does not change and no joint is heard.
pub(crate) fn stretch(voice: &[f32], rate: usize, map: &TimeMap, total: f64) -> Vec<f32> {
    let half = rate / 50;
    let seek = (rate / 100) as isize;
    let len = (total * rate as f64).round() as usize;
    let sample = |i: isize| {
        usize::try_from(i)
            .ok()
            .and_then(|i| voice.get(i))
            .copied()
            .unwrap_or(0.0)
    };
    let mut out = vec![0f32; len + 2 * half];
    let mut next: Option<isize> = None;
    for start in (0..len).step_by(half) {
        let centre = (start + half) as f64 / rate as f64;
        let wanted = (map.source(centre) * rate as f64) as isize - half as isize;
        let begin = match next {
            Some(next) if (next - wanted).abs() > 1 => {
                let score = |shift: isize| {
                    let (mut dot, mut energy) = (0f32, 1e-6f32);
                    for k in (0..half as isize).step_by(4) {
                        let (a, b) = (sample(next + k), sample(wanted + shift + k));
                        dot += a * b;
                        energy += b * b;
                    }
                    dot / energy.sqrt()
                };
                let shift = (-seek..=seek)
                    .step_by(2)
                    .map(|s| (s, score(s)))
                    .fold((0, score(0)), |best, x| if x.1 > best.1 { x } else { best })
                    .0;
                wanted + shift
            }
            _ => wanted,
        };
        for k in 0..2 * half {
            let w = 0.5 - 0.5 * (PI * k as f32 / half as f32).cos();
            out[start + k] += w * sample(begin + k as isize);
        }
        next = Some(begin + half as isize);
    }
    out.truncate(len);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line made of "vowels" (a pitch with two formants): `(formants, seconds)`, with `None` for a pause.
    fn say(rate: usize, pitch: f32, sounds: &[(Option<(f32, f32)>, f64)]) -> Vec<f32> {
        let mut out: Vec<f32> = vec![];
        for (sound, secs) in sounds {
            let n = (secs * rate as f64) as usize;
            for k in 0..n {
                let t = out.len() as f32 / rate as f32;
                let fade = (k.min(n - k) as f32 / (0.01 * rate as f32)).min(1.0);
                out.push(sound.map_or(0.0, |(f1, f2)| {
                    (1..30)
                        .map(|h| {
                            let f = pitch * h as f32;
                            let near = |c: f32| (-((f - c) / 150.0).powi(2)).exp();
                            (near(f1) + 0.6 * near(f2) + 0.01) * (2.0 * PI * f * t).sin()
                        })
                        .sum::<f32>()
                        * 0.15
                        * fade
                }));
            }
        }
        out
    }

    const A: Option<(f32, f32)> = Some((800.0, 1300.0));
    const E: Option<(f32, f32)> = Some((450.0, 2100.0));
    const I: Option<(f32, f32)> = Some((300.0, 2500.0));
    const O: Option<(f32, f32)> = Some((500.0, 900.0));

    #[test]
    fn a_voice_follows_the_lips_of_another_with_other_pitch_speed_and_pauses() {
        let voice = [
            (A, 0.3),
            (E, 0.3),
            (O, 0.3),
            (None, 0.3),
            (I, 0.3),
            (A, 0.3),
            (O, 0.3),
        ];
        // slower here, faster there, a pause three times as long and a later start
        let lips = [
            (None, 0.6),
            (A, 0.36),
            (E, 0.25),
            (O, 0.33),
            (None, 0.9),
            (I, 0.26),
            (A, 0.36),
            (O, 0.3),
            (None, 0.6),
        ];
        let map = follow(
            &say(COMPARE_RATE, 120.0, &voice),
            &say(COMPARE_RATE, 205.0, &lips),
        )
        .unwrap();
        let starts = |line: &[(Option<(f32, f32)>, f64)]| -> Vec<f64> {
            let mut t = 0.0;
            line.iter()
                .filter_map(|(s, d)| {
                    t += d;
                    s.map(|_| t - d)
                })
                .collect()
        };
        for (from, to) in starts(&voice).iter().zip(starts(&lips)) {
            let heard = map.heard_at(from + 0.02);
            assert!(
                (heard - to).abs() < 0.07,
                "{from} is heard at {heard}, not {to}"
            );
        }
        let total = 3.96;
        let out = stretch(&say(44_100, 120.0, &voice), 44_100, &map, total);
        assert_eq!(out.len(), (total * 44_100.0) as usize);
        let loud = |a: f64, b: f64| {
            let s = &out[(a * 44_100.0) as usize..(b * 44_100.0) as usize];
            (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
        };
        assert!(loud(0.0, 0.5) < 0.01 && loud(1.7, 2.3) < 0.01 && loud(3.5, 3.9) < 0.01);
        assert!(loud(0.7, 1.4) > 0.05 && loud(2.6, 3.2) > 0.05);
        // no joint is heard: a cut would be a jump far larger than those of the wave itself
        let jump = |x: &[f32]| {
            x.windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0, f32::max)
        };
        assert!(jump(&out) < 1.5 * jump(&say(44_100, 120.0, &voice)));
    }

    #[test]
    fn without_speech_there_is_nothing_to_follow() {
        assert!(follow(&vec![0.0; 16_000], &vec![0.0; 16_000]).is_none());
        assert!(follow(&[], &[]).is_none());
        // a line that cannot fit in the clip is refused instead of being cut
        let long = say(COMPARE_RATE, 120.0, &[(A, 1.5), (E, 1.5), (O, 1.5)]);
        let short = say(COMPARE_RATE, 120.0, &[(A, 0.3), (E, 0.3), (O, 0.3)]);
        assert!(follow(&long, &short).is_none());
    }
}
