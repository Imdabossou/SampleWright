//! Opening a song: decode it, separate the stems with Demucs (once per
//! model; they are kept in the session folder) and find the beat grid.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use sw_audio::Audio;
use sw_models::download::Asset;
use sw_models::{beat_this, demucs};

use crate::{Error, FORMAT, Grid, MIX, Result, SAMPLE_RATE, Session, stem_path};

/// What the separation is doing, for progress display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stage {
    Decoding,
    Separating(f64),
    Beats(f64),
    Saving,
}

impl Stage {
    pub fn label(self) -> String {
        match self {
            Stage::Decoding => "Reading the song".into(),
            Stage::Separating(f) => format!("Separating stems {:.0}%", f * 100.0),
            Stage::Beats(f) => format!("Finding the beats {:.0}%", f * 100.0),
            Stage::Saving => "Saving stems".into(),
        }
    }

    /// Overall progress 0..1 (separation is most of the work).
    pub fn fraction(self) -> f64 {
        match self {
            Stage::Decoding => 0.0,
            Stage::Separating(f) => 0.02 + 0.85 * f,
            Stage::Beats(f) => 0.87 + 0.1 * f,
            Stage::Saving => 0.98,
        }
    }
}

/// The model used when none is named.
pub const DEFAULT_MODEL: &str = "htdemucs_6s";

fn has_stems(dir: &Path, model: &str) -> bool {
    let names = demucs::stems_of(model);
    !names.is_empty() && names.iter().all(|n| stem_path(dir, model, n).is_file())
}

/// True if `s` can be opened with `model` ("" for the one it has) as it is.
fn is_ready(s: &Session, model: &str) -> bool {
    (model.is_empty() || s.model == model) && has_stems(&s.dir, &s.model) && s.stem_path(MIX).is_file()
}

/// The model files a separation with `model` needs that are not installed.
pub fn missing_models(model: &str) -> Vec<&'static Asset> {
    missing([demucs::model_file(model), beat_this::DEFAULT_MODEL.to_string()])
}

/// The model files [`open`] needs for this song that are not installed: none if
/// the song was separated with `model` before.
pub fn missing_models_for(song: &Path, model: &str) -> Vec<&'static Asset> {
    let known = crate::session_dir_for(song).ok().and_then(|d| Session::load(&d).ok());
    if known.as_ref().is_some_and(|s| is_ready(s, model)) {
        return Vec::new();
    }
    let model = if model.is_empty() { DEFAULT_MODEL } else { model };
    let stems = known.as_ref().is_none_or(|s| !has_stems(&s.dir, model)).then(|| demucs::model_file(model));
    let beats = known.is_none_or(|s| s.grid.beats.is_empty()).then(|| beat_this::DEFAULT_MODEL.to_string());
    missing(stems.into_iter().chain(beats))
}

fn missing(files: impl IntoIterator<Item = String>) -> Vec<&'static Asset> {
    files.into_iter().filter_map(|f| sw_models::download::asset(&f)).filter(|a| sw_models::find_model(a.file).is_err()).collect()
}

/// The saved session in `dir`, if there is one. A damaged file is set aside
/// (its stems are still good); one from a newer version is an error, because
/// saving over it would lose its regions.
fn saved_session(dir: &Path) -> Result<Option<Session>> {
    match Session::load(dir) {
        Ok(s) => Ok(Some(s)),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(Error::Json(_)) => {
            std::fs::rename(Session::file(dir), dir.join("session.damaged.json"))?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Opens `song`: reuses its session (and stems) if it was opened before,
/// separating again only if `model`'s stems are not there yet. Setting `cancel`
/// stops a separation with [`sw_models::Error::Cancelled`].
pub fn open(song: &Path, model: &str, device: demucs::Device, progress: &(dyn Fn(Stage) + Sync), cancel: &AtomicBool) -> Result<Session> {
    if !model.is_empty() && demucs::stems_of(model).is_empty() {
        return Err(Error::Other(format!("there is no model '{model}' (have: {})", demucs::models().collect::<Vec<_>>().join(", "))));
    }
    let song = &std::path::absolute(song)?;
    let dir = crate::session_dir_for(song)?;
    let existing = saved_session(&dir)?;
    if let Some(s) = &existing
        && is_ready(s, model)
    {
        let mut s = s.clone();
        if s.source != *song {
            // the song was moved or renamed since
            s.source = song.clone();
            s.save()?;
        }
        return Ok(s);
    }
    let model = if model.is_empty() { DEFAULT_MODEL } else { model };
    let stopped = || if cancel.load(Ordering::Relaxed) { Err(Error::Model(sw_models::Error::Cancelled)) } else { Ok(()) };

    progress(Stage::Decoding);
    let mix_path = stem_path(&dir, model, MIX);
    let mix = if mix_path.is_file() { sw_audio::decode(&mix_path)? } else { sw_audio::decode_stereo(song)?.resample(SAMPLE_RATE) };
    if mix.frames() < SAMPLE_RATE as usize / 2 {
        return Err(Error::Other("the song is shorter than half a second".into()));
    }
    stopped()?;
    let names = demucs::stems_of(model);
    let mut device_name = existing.as_ref().map(|s| s.device.clone()).unwrap_or_default();
    if !has_stems(&dir, model) {
        // loading the model and the first piece take a while
        progress(Stage::Separating(0.0));
        let sep = demucs::separate(model, &names, device, &mix.channels[0], &mix.channels[1], &|f| progress(Stage::Separating(f)), cancel)?;
        progress(Stage::Saving);
        for (name, l, r) in sep.stems {
            sw_audio::wav::write(&stem_path(&dir, model, &name), &Audio::new(SAMPLE_RATE, vec![l, r]), sw_audio::wav::Format::Float32)?;
        }
        device_name = sep.device;
    }
    if !mix_path.is_file() {
        sw_audio::wav::write(&mix_path, &mix, sw_audio::wav::Format::Float32)?;
    }

    stopped()?;
    let tracked = if existing.as_ref().is_none_or(|s| s.grid.beats.is_empty()) {
        progress(Stage::Beats(0.0));
        let tracker = beat_this::BeatThis::load_default()?;
        let y = sw_audio::resample::resample(&mix.mono(), SAMPLE_RATE, beat_this::SAMPLE_RATE);
        let b = tracker.track(&y, &mut |f| progress(Stage::Beats(f)))?;
        Some(Grid { beats: b.beats, downbeats: b.downbeats })
    } else {
        None
    };
    // read again: its regions may have been edited while the separation ran
    let mut session = saved_session(&dir)?.or(existing).unwrap_or_else(|| Session {
        format: FORMAT,
        source: song.clone(),
        title: crate::title_of(song),
        model: String::new(),
        stems: Vec::new(),
        device: String::new(),
        duration: 0.0,
        grid: Grid::default(),
        tracked: None,
        regions: Vec::new(),
        export: Default::default(),
        dir: dir.clone(),
    });
    session.source = song.clone();
    session.model = model.to_string();
    session.stems = names.iter().map(|s| s.to_string()).collect();
    session.device = device_name;
    session.duration = mix.duration();
    if let Some(grid) = tracked {
        session.grid = grid;
        session.tracked = None;
        session.set_steady(true);
    }
    session.save()?;
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(dir: &Path) -> Session {
        serde_json::from_str::<Session>(
            r#"{"format":1,"source":"old/place.mp3","title":"T","model":"htdemucs","stems":["drums"],"duration":1.0,"grid":{"beats":[],"downbeats":[]},"regions":[]}"#,
        )
        .map(|s| Session { dir: dir.to_path_buf(), ..s })
        .unwrap()
    }

    #[test]
    fn saved_sessions_are_never_silently_lost() {
        let dir = std::env::temp_dir().join(format!("sw-session-{}", std::process::id()));
        assert_eq!(saved_session(&dir).unwrap(), None);
        let s = session(&dir);
        s.save().unwrap();
        assert_eq!(saved_session(&dir).unwrap(), Some(s.clone()));
        // from a newer version: refuse, and leave it alone
        Session { format: FORMAT + 1, ..s }.save().unwrap();
        assert!(saved_session(&dir).unwrap_err().to_string().contains("newer"));
        assert!(Session::file(&dir).is_file());
        // damaged: set aside
        std::fs::write(Session::file(&dir), "{").unwrap();
        assert_eq!(saved_session(&dir).unwrap(), None);
        assert!(dir.join("session.damaged.json").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_models_are_refused_before_anything_is_saved() {
        let e = open(Path::new("/nowhere.mp3"), "htdemucs_9s", demucs::Device::Cpu, &|_| (), &AtomicBool::new(false)).unwrap_err();
        assert!(e.to_string().contains("htdemucs_6s"), "{e}");
        assert!(!has_stems(Path::new("/"), "htdemucs_9s"));
    }
}
