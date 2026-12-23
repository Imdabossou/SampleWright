//! Onset detection: where the notes and hits of a stem start, and how long
//! each one rings.
//!
//! Spectral flux of a log-compressed spectrum (each frame's rise in energy,
//! summed over frequency), peak-picked against a moving average. Each peak is
//! moved back to the quiet point just before the attack, so slices start
//! before the transient rather than in it.

use realfft::RealFftPlanner;

const FRAME: usize = 2048;
const HOP: usize = 256;

/// A detected note or hit, in frames of the analysed audio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Onset {
    pub start: usize,
    pub end: usize,
    /// Strength of the attack, 0..1 relative to the strongest in the audio.
    pub strength: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// 0 (only the strongest attacks) .. 1 (every small bump).
    pub sensitivity: f32,
    /// Two onsets are at least this far apart.
    pub min_gap_ms: f32,
    /// A note ends when it decays this far below its peak (dB, positive)...
    pub decay_db: f32,
    /// ...or at the next onset, or after this long.
    pub max_len_ms: f32,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { sensitivity: 0.5, min_gap_ms: 60.0, decay_db: 40.0, max_len_ms: 4_000.0 }
    }
}

/// Quieter than this (RMS) is what separation leaves in silence, not a note.
const SILENCE_DB: f32 = -70.0;
/// Attacks this close to an edge of the range belong to the downbeat there: the
/// one at the start is in, the one at the end is not.
const EDGE_MS: f32 = 30.0;

/// Onset strength per hop (spectral flux).
fn novelty(x: &[f32]) -> Vec<f32> {
    let window: Vec<f32> = (0..FRAME).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / FRAME as f64).cos()) as f32).collect();
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FRAME);
    let mut input = fft.make_input_vec();
    let mut spec = fft.make_output_vec();
    let frames = x.len() / HOP + 1;
    let mut prev = vec![0f32; FRAME / 2 + 1];
    let mut flux = Vec::with_capacity(frames);
    for f in 0..frames {
        // frames are centred on their hop position
        let centre = (f * HOP) as isize;
        for (i, v) in input.iter_mut().enumerate() {
            let j = centre - (FRAME / 2) as isize + i as isize;
            *v = if j >= 0 && (j as usize) < x.len() { x[j as usize] * window[i] } else { 0.0 };
        }
        if fft.process(&mut input, &mut spec).is_err() {
            flux.push(0.0);
            continue;
        }
        let mut sum = 0f32;
        for (k, c) in spec.iter().enumerate() {
            let m = (1.0 + 100.0 * c.norm()).ln();
            sum += (m - prev[k]).max(0.0);
            prev[k] = m;
        }
        flux.push(sum);
    }
    flux
}

/// RMS envelope over `HOP`-sized blocks.
fn envelope(x: &[f32]) -> Vec<f32> {
    x.chunks(HOP).map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt()).collect()
}

/// Finds the onsets of mono audio at `sr`.
pub fn detect(x: &[f32], sr: u32, s: &Settings) -> Vec<Onset> {
    detect_within(x, sr, s, 0, x.len())
}

/// Finds the onsets in frames `from..to` of `x`. The audio around the range
/// tells a hit right on its first beat from a sound that was already ringing.
/// An onset may start a few ms before `from`, so its attack is whole.
pub fn detect_within(x: &[f32], sr: u32, s: &Settings, from: usize, to: usize) -> Vec<Onset> {
    let to = to.min(x.len());
    if to.saturating_sub(from) < HOP * 4 {
        return Vec::new();
    }
    let mut nov = novelty(x);
    if from > 0 {
        // the cut at the start of the context is not an attack
        for v in nov.iter_mut().take((FRAME / 2 / HOP + 1).min(from / HOP)) {
            *v = 0.0;
        }
    }
    let fps = sr as f32 / HOP as f32;
    let edge = ((EDGE_MS / 1000.0 * sr as f32) as usize).min((to - from) / 8);
    let (first, last) = (from.saturating_sub(edge) / HOP, (to / HOP + 1).min(nov.len()));
    let max = nov[first..last].iter().copied().fold(0f32, f32::max).max(1e-9);
    nov.iter_mut().for_each(|v| *v /= max);
    let avg_w = (0.1 * fps) as usize; // 100 ms either side
    let gap = ((s.min_gap_ms / 1000.0 * fps) as usize).max(1);
    // sensitivity 1 -> threshold 0.02 above the local mean, 0 -> 0.4
    let delta = 0.4 * (1.0 - s.sensitivity.clamp(0.0, 1.0)).powi(2) + 0.02;
    let mut peaks: Vec<usize> = Vec::new();
    for i in first..last {
        let (a, b) = (i.saturating_sub(avg_w), (i + avg_w + 1).min(nov.len()));
        let mean = nov[a..b].iter().sum::<f32>() / (b - a) as f32;
        let local_max = nov[i.saturating_sub(3)..(i + 4).min(nov.len())].iter().all(|&v| v <= nov[i]);
        if local_max && nov[i] >= mean + delta {
            match peaks.last() {
                Some(&p) if i - p < gap => {
                    if nov[i] > nov[p] {
                        *peaks.last_mut().expect("non-empty") = i;
                    }
                }
                _ => peaks.push(i),
            }
        }
    }

    let env = envelope(x);
    let max_len = (s.max_len_ms / 1000.0 * sr as f32) as usize;
    let decay = crate::db_to_gain(-s.decay_db.abs());
    let mut starts: Vec<usize> = peaks
        .iter()
        .map(|&p| {
            // back to the quiet point before the attack: the last block around
            // the flux peak (which comes up to 15 ms before the attack) that is
            // near that stretch's minimum. Not further back: the blocks of a low
            // bass note dip too, and the slice would start with the note before.
            let hi = (p + 2).min(env.len().saturating_sub(1));
            let lo = p.saturating_sub((0.02 * fps) as usize).min(hi);
            let w = &env[lo..=hi];
            let (min, max) = (w.iter().copied().fold(f32::MAX, f32::min), w.iter().copied().fold(0f32, f32::max));
            let quiet = min + 0.05 * (max - min);
            let hop = (lo..=hi).rev().find(|&h| env[h] <= quiet).unwrap_or(lo);
            hop * HOP
        })
        .collect();
    // close attacks can look back past each other: keep them in order
    for k in 1..starts.len() {
        starts[k] = starts[k].max(starts[k - 1]);
    }
    let silence = crate::db_to_gain(SILENCE_DB);
    let mut out = Vec::with_capacity(starts.len());
    for (k, &start) in starts.iter().enumerate() {
        let next = starts.get(k + 1).copied().unwrap_or(to).min(to);
        let limit = next.min(start + max_len);
        // the attack itself: the first block at half the level it rises to
        let near = &env[(start / HOP).min(env.len() - 1)..(peaks[k] + 6).min(env.len())];
        let top = near.iter().copied().fold(0f32, f32::max);
        let attack = start + near.iter().position(|&v| v >= top * 0.5).unwrap_or(0) * HOP;
        if limit <= start || attack + edge < from || attack + edge > to {
            continue;
        }
        let (h0, h1) = (start / HOP, limit.div_ceil(HOP).min(env.len()));
        let peak = env[h0..h1].iter().copied().fold(0f32, f32::max);
        if peak < silence {
            continue;
        }
        let peak_at = env[h0..h1].iter().position(|&v| v == peak).unwrap_or(0) + h0;
        let end = (peak_at..h1).find(|&h| env[h] < peak * decay).map_or(limit, |h| (h * HOP).min(limit));
        if end > start {
            out.push(Onset { start, end, strength: nov[peaks[k]] });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plucked notes: decaying sines at the given times.
    fn plucks(times: &[f32], sr: u32, len: f32) -> Vec<f32> {
        let mut x = vec![0f32; (len * sr as f32) as usize];
        for (k, &t) in times.iter().enumerate() {
            let a = (t * sr as f32) as usize;
            let f = 110.0 * (1.0 + k as f32 * 0.25);
            for i in 0..(sr as usize).min(x.len() - a) {
                let tt = i as f32 / sr as f32;
                x[a + i] += 0.6 * (2.0 * std::f32::consts::PI * f * tt).sin() * (-tt * 6.0).exp();
            }
        }
        x
    }

    #[test]
    fn finds_each_pluck_at_the_right_time() {
        let sr = 44_100;
        let times = [0.25, 0.75, 1.25, 1.5, 2.2];
        let x = plucks(&times, sr, 3.0);
        let found = detect(&x, sr, &Settings::default());
        assert_eq!(found.len(), times.len(), "{found:?}");
        for (o, t) in found.iter().zip(times) {
            let at = o.start as f32 / sr as f32;
            assert!(at <= t + 0.003 && at > t - 0.03, "onset at {at}, want {t}");
            assert!(o.end > o.start);
        }
        // each note stops at the next one
        assert!(found[2].end <= found[3].start);
    }

    #[test]
    fn a_hit_on_the_first_beat_counts_and_the_next_bars_does_not() {
        let sr = 44_100;
        let x = plucks(&[0.5, 1.0, 1.5, 2.0, 2.5], sr, 3.0);
        let at = |t: f32| (t * sr as f32) as usize;
        // bar 0.5..2.5 with audio around it, and the same with the bar line 10 ms late or early
        for off in [-0.01f32, 0.0, 0.01] {
            let found = detect_within(&x, sr, &Settings::default(), at(0.5 + off), at(2.5 + off));
            assert_eq!(found.len(), 4, "bar line off by {off}: {found:?}");
            assert!(found[0].start <= at(0.5) + 64, "{found:?}");
        }
        // a song that starts on its first hit has nothing before it
        assert_eq!(detect(&x[at(0.5)..at(2.4)], sr, &Settings::default()).len(), 4);
        // a range that starts while a note rings does not start with an onset
        let found = detect_within(&x, sr, &Settings::default(), at(0.7), at(2.4));
        assert_eq!(found.len(), 3, "{found:?}");
    }

    #[test]
    fn silence_has_no_notes() {
        let mut s = 1u32;
        let mut noise = |g: f32| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s as f32 / u32::MAX as f32 - 0.5) * g
        };
        let x: Vec<f32> = (0..88_200).map(|i| noise(if i % 9000 < 3000 { 2e-5 } else { 1e-6 })).collect();
        assert_eq!(detect(&x, 44_100, &Settings::default()), vec![]);
    }

    #[test]
    fn any_settings_on_any_audio_stay_in_order() {
        let mut s = 7u32;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s as f32 / u32::MAX as f32
        };
        for _ in 0..60 {
            // bursts a few ms apart, as in a drum roll
            let (mut x, mut level) = (vec![0f32; 30_000], 0.0);
            for (i, v) in x.iter_mut().enumerate() {
                if i % 256 == 0 {
                    level = if rnd() < 0.4 { rnd().powi(3) } else { level * 0.6 };
                }
                *v = (rnd() - 0.5) * level;
            }
            let set = Settings { sensitivity: 1.0, min_gap_ms: 10.0, decay_db: 6.0, max_len_ms: 100.0 };
            let found = detect(&x, 44_100, &set);
            assert!(found.iter().all(|o| o.end > o.start && o.end <= x.len()));
            assert!(found.windows(2).all(|w| w[0].end <= w[1].start), "{found:?}");
        }
    }
}
