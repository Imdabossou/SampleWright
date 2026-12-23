//! Audio for SampleWright.
//!
//! * [`decode`] any common format (mp3, flac, ogg/vorbis, wav, aiff, m4a/aac, alac)
//! * [`wav`] write 16-bit, 24-bit or 32-bit float WAV files
//! * [`filter`], [`gate`] and [`edit`]: the per-region processing chain
//! * [`onset`] and [`pitch`]: finding and naming the notes and hits to slice
//! * [`peaks`]: waveform overviews for drawing

pub mod edit;
pub mod filter;
pub mod gate;
pub mod onset;
pub mod peaks;
pub mod pitch;
pub mod resample;
pub mod spectrum;
pub mod wav;

use std::path::Path;

use symphonia::core::audio::{Channels, SampleBuffer};
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not decode the audio: {0}")]
    Decode(String),
    #[error("the audio is empty")]
    Empty,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Planar float audio (one Vec per channel), samples in -1.0..1.0.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl Audio {
    pub fn new(sample_rate: u32, channels: Vec<Vec<f32>>) -> Audio {
        Audio { sample_rate, channels }
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.sample_rate.max(1) as f64
    }

    /// Mono mix (for analysis).
    pub fn mono(&self) -> Vec<f32> {
        let n = self.channels.len().max(1) as f32;
        (0..self.frames()).map(|i| self.channels.iter().map(|c| c[i]).sum::<f32>() / n).collect()
    }

    /// Band-limited resampling with exact timing (see [`resample`](mod@resample)).
    pub fn resample(&self, rate: u32) -> Audio {
        if rate == self.sample_rate {
            return self.clone();
        }
        use rayon::prelude::*;
        let channels = self.channels.par_iter().map(|c| resample::resample(c, self.sample_rate, rate)).collect();
        Audio { sample_rate: rate, channels }
    }

    /// Like [`Audio::resample`] for audio that repeats: the end is filtered into
    /// the start and the other way round, so a seamless loop stays seamless.
    pub fn resample_loop(&self, rate: u32) -> Audio {
        if rate == self.sample_rate {
            return self.clone();
        }
        use rayon::prelude::*;
        let channels = self.channels.par_iter().map(|c| resample::resample_loop(c, self.sample_rate, rate)).collect();
        Audio { sample_rate: rate, channels }
    }

    /// Frames `from..to` (clamped).
    pub fn slice(&self, from: usize, to: usize) -> Audio {
        let n = self.frames();
        let (a, b) = (from.min(n), to.min(n).max(from.min(n)));
        Audio { sample_rate: self.sample_rate, channels: self.channels.iter().map(|c| c[a..b].to_vec()).collect() }
    }

    /// Adds `other` (same rate and channel count) scaled by `gain`, sample by sample.
    pub fn mix_in(&mut self, other: &Audio, gain: f32) {
        if self.channels.is_empty() {
            *self = Audio { sample_rate: other.sample_rate, channels: other.channels.iter().map(|c| c.iter().map(|v| v * gain).collect()).collect() };
            return;
        }
        for (d, s) in self.channels.iter_mut().zip(&other.channels) {
            if d.len() < s.len() {
                d.resize(s.len(), 0.0);
            }
            for (d, s) in d.iter_mut().zip(s) {
                *d += s * gain;
            }
        }
    }

    /// Largest absolute sample.
    pub fn peak(&self) -> f32 {
        self.channels.iter().flatten().fold(0f32, |m, v| m.max(v.abs()))
    }
}

/// Decodes an audio file (format detected from its contents and extension).
pub fn decode(path: impl AsRef<Path>) -> Result<Audio> {
    decode_with_layout(path.as_ref()).map(|(a, _)| a)
}

/// Decodes an audio file to exactly two channels: mono is doubled, and
/// surround is folded down, so nothing (usually the vocals, in the centre) is lost.
pub fn decode_stereo(path: impl AsRef<Path>) -> Result<Audio> {
    let (a, layout) = decode_with_layout(path.as_ref())?;
    Ok(fold_to_stereo(a, layout))
}

fn fold_to_stereo(mut a: Audio, layout: Channels) -> Audio {
    match a.channels.len() {
        0 | 2 => return a,
        1 => {
            a.channels.push(a.channels[0].clone());
            return a;
        }
        _ => {}
    }
    const SIDE: f32 = std::f32::consts::FRAC_1_SQRT_2;
    // how much of each channel goes left and right (ITU-R BS.775; no LFE)
    let gains: Vec<(f32, f32)> = if layout.count() == a.channels.len() {
        layout
            .iter()
            .map(|c| match c {
                Channels::FRONT_LEFT => (1.0, 0.0),
                Channels::FRONT_RIGHT => (0.0, 1.0),
                Channels::FRONT_CENTRE => (SIDE, SIDE),
                Channels::REAR_LEFT | Channels::SIDE_LEFT | Channels::FRONT_LEFT_CENTRE => (SIDE, 0.0),
                Channels::REAR_RIGHT | Channels::SIDE_RIGHT | Channels::FRONT_RIGHT_CENTRE => (0.0, SIDE),
                Channels::REAR_CENTRE => (0.5, 0.5),
                _ => (0.0, 0.0),
            })
            .collect()
    } else {
        Vec::new()
    };
    let sum = |side: fn(&(f32, f32)) -> f32| gains.iter().map(side).sum::<f32>();
    let total = sum(|g| g.0).max(sum(|g| g.1));
    if total <= 0.0 {
        a.channels.truncate(2); // unknown layout: the first two are the front pair
        return a;
    }
    // scaled so it can't clip
    let mix = |side: fn(&(f32, f32)) -> f32| -> Vec<f32> {
        (0..a.frames()).map(|i| a.channels.iter().zip(&gains).map(|(c, g)| c[i] * side(g)).sum::<f32>() / total).collect()
    };
    Audio { sample_rate: a.sample_rate, channels: vec![mix(|g| g.0), mix(|g| g.1)] }
}

fn decode_with_layout(path: &Path) -> Result<(Audio, Channels)> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        // gapless: trim MP3/AAC encoder delay and padding, so cut points line up
        // with the song as other players play it
        .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
        .map_err(|e| Error::Decode(e.to_string()))?;
    let mut format = probed.format;
    let track = format.default_track().ok_or_else(|| Error::Decode("no audio track".into()))?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| Error::Decode(e.to_string()))?;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let mut channels: Vec<Vec<f32>> = Vec::new();
    let mut layout = Channels::empty();

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(Error::Decode(e.to_string())),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt frame
            Err(e) => return Err(Error::Decode(e.to_string())),
        };
        let spec = *decoded.spec();
        sample_rate = spec.rate;
        let n = spec.channels.count();
        if channels.is_empty() {
            channels = vec![Vec::new(); n];
            layout = spec.channels;
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks_exact(n) {
            // a file may switch between mono and stereo: every channel keeps the same length
            for (k, c) in channels.iter_mut().enumerate() {
                c.push(frame[k.min(n - 1)]);
            }
        }
    }
    if channels.is_empty() || channels[0].is_empty() {
        return Err(Error::Empty);
    }
    Ok((Audio { sample_rate, channels }, layout))
}

/// Converts a level in dB to a linear gain.
pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Converts a linear gain to dB (-inf for 0).
pub fn gain_to_db(g: f32) -> f32 {
    20.0 * g.max(1e-12).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_what_wav_writes() {
        let sr = 44_100;
        let tone: Vec<f32> = (0..sr).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let a = Audio::new(sr, vec![tone.clone(), tone.iter().map(|v| -v).collect()]);
        let dir = std::env::temp_dir().join(format!("sw-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for fmt in [wav::Format::Pcm16, wav::Format::Pcm24, wav::Format::Float32] {
            let p = dir.join(format!("{fmt:?}.wav"));
            wav::write(&p, &a, fmt).unwrap();
            let b = decode(&p).unwrap();
            assert_eq!(b.sample_rate, sr);
            assert_eq!(b.frames(), a.frames());
            let tol = match fmt {
                wav::Format::Pcm16 => 1e-4,
                wav::Format::Pcm24 => 1e-6,
                wav::Format::Float32 => 0.0,
            };
            let err = a.channels.iter().flatten().zip(b.channels.iter().flatten()).fold(0f32, |m, (x, y)| m.max((x - y).abs()));
            assert!(err <= tol, "{fmt:?}: {err}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn surround_keeps_the_centre_channel() {
        let layout = Channels::FRONT_LEFT | Channels::FRONT_RIGHT | Channels::FRONT_CENTRE | Channels::LFE1 | Channels::REAR_LEFT | Channels::REAR_RIGHT;
        let mut a = Audio::new(48_000, vec![vec![0.0; 4]; 6]);
        a.channels[2] = vec![1.0; 4]; // the voice
        a.channels[4] = vec![1.0; 4]; // rear left
        let s = fold_to_stereo(a, layout);
        assert_eq!(s.channels.len(), 2);
        assert!(s.channels[0][0] > s.channels[1][0] && s.channels[1][0] > 0.25 && s.peak() <= 1.0, "{:?}", s.channels);
        assert_eq!(fold_to_stereo(Audio::new(8_000, vec![vec![0.5; 3]]), Channels::FRONT_LEFT).channels, vec![vec![0.5; 3]; 2]);
    }

    #[test]
    fn db_round_trip() {
        assert!((db_to_gain(-6.0) - 0.501).abs() < 1e-3);
        assert!((gain_to_db(db_to_gain(-12.5)) + 12.5).abs() < 1e-4);
    }
}
