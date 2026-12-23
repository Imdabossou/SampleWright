//! Writing samples: regions, their slices and whole stems, as WAV files named
//! so a DAW's browser sorts and explains them
//! (`Song_bass_120bpm_bars09-16.wav`, `Song_drums_03_kick.wav`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sw_audio::Audio;
use sw_audio::wav::{self, Format};

use crate::{Error, Kind, Region, Result, Session, Stems, slice};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub format: Format,
    /// 44100 or 48000.
    pub sample_rate: u32,
    pub mono: bool,
    /// One file per stem of a multi-stem region, instead of one mixed file.
    pub separate_stems: bool,
    /// Export folder; `None` means `<Music>/SampleWright/<song>`.
    pub dir: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { format: Format::Pcm24, sample_rate: 44_100, mono: false, separate_stems: false, dir: None }
    }
}

/// Keeps file names portable: letters, digits, space, `-`, `_`, `+`, `#` and `.`.
pub fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || " -_+#.".contains(c) { c } else { '_' }).collect();
    // Windows drops dots and spaces at the end; file names stop at 255 bytes
    let ends = |c: char| c == '.' || c.is_whitespace();
    let t = t.trim_matches(ends);
    let cut = (0..=t.len().min(90)).rev().find(|&i| t.is_char_boundary(i)).unwrap_or(0);
    let t = t[..cut].trim_end_matches(ends);
    if t.is_empty() { "untitled".into() } else { t.to_string() }
}

/// What an export wrote.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Written {
    pub files: Vec<PathBuf>,
    /// How many of them were louder than their format can hold, so their peaks
    /// are cut off.
    pub clipped: usize,
    /// Slices of an earlier export of the same region that this one no longer
    /// has, moved to the folder `old` beside the new ones.
    pub moved: usize,
}

/// Where slices left over from an earlier export go.
const OLD: &str = "old";

/// True for the names slices of `who` get: `who_07.wav`, `who_07_E1.wav`, `who_07_kick.wav`.
fn is_slice_name(name: &str, who: &str) -> bool {
    let Some(rest) = name.strip_prefix(who).and_then(|r| r.strip_prefix('_')).and_then(|r| r.strip_suffix(".wav")) else { return false };
    let (number, label) = rest.split_once('_').map_or((rest, None), |(n, l)| (n, Some(l)));
    let note = |l: &str| {
        l.strip_prefix(|c: char| ('A'..='G').contains(&c)).is_some_and(|o| o.strip_prefix('#').unwrap_or(o).parse::<i8>().is_ok())
    };
    number.len() >= 2 && number.bytes().all(|b| b.is_ascii_digit()) && label.is_none_or(|l| slice::DRUMS.contains(&l) || note(l))
}

impl Written {
    fn save(&mut self, path: PathBuf, audio: &Audio, format: Format) -> Result<()> {
        wav::write(&path, audio, format)?;
        if format != Format::Float32 && audio.peak() > 1.0 {
            self.clipped += 1;
        }
        self.files.push(path);
        Ok(())
    }

    pub fn add(&mut self, other: Written) {
        self.files.extend(other.files);
        self.clipped += other.clipped;
        self.moved += other.moved;
    }

    /// Moves slices of `who` in `dir` that were not written just now out of the
    /// way. Moved, not deleted: a project in a DAW may still use them. Files
    /// with any other name are left alone.
    fn tidy(&mut self, dir: &Path, who: &str) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let (path, name) = (e.path(), e.file_name());
            if self.files.contains(&path) || !path.is_file() || !name.to_str().is_some_and(|n| is_slice_name(n, who)) {
                continue;
            }
            // one that can't be moved (open in another program) stays where it is
            if std::fs::create_dir_all(dir.join(OLD)).is_ok() && std::fs::rename(&path, dir.join(OLD).join(&name)).is_ok() {
                self.moved += 1;
            }
        }
    }
}

/// The default export folder for a song.
pub fn default_dir(title: &str) -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    let music = std::env::var_os("XDG_MUSIC_DIR").map(PathBuf::from).unwrap_or_else(|| home.join("Music"));
    music.join("SampleWright").join(sanitize(title))
}

impl Session {
    pub fn export_dir(&self) -> PathBuf {
        self.export.dir.clone().unwrap_or_else(|| default_dir(&self.title))
    }

    /// The tempo and position part of a name: "120bpm_bars09-16", or the
    /// time in seconds when the region is not on bar lines.
    pub fn position_label(&self, r: &Region) -> String {
        let bpm = self.grid.bpm_label().map(|b| format!("{b}bpm_")).unwrap_or_default();
        match self.grid.bars_of(r.start, r.end) {
            Some((a, b)) if a == b => format!("{bpm}bar{a:02}"),
            Some((a, b)) => format!("{bpm}bars{a:02}-{b:02}"),
            None => format!("{bpm}{:.2}s", r.start),
        }
    }

    fn prepare(&self, a: &Audio, looped: bool) -> Audio {
        let rate = self.export.sample_rate;
        let mut a = if looped { a.resample_loop(rate) } else { a.resample(rate) };
        if self.export.mono {
            a.channels = vec![a.mono()];
        }
        a
    }

    /// [`Session::prepare`] for a region's sample. Resampling and mixing to mono
    /// change the peak, so normalising is done on the result.
    fn finish(&self, r: &Region, a: &Audio) -> Audio {
        let mut a = self.prepare(a, r.kind == Kind::Loop);
        if r.chain.normalize {
            sw_audio::edit::normalize(&mut a.channels, r.chain.normalize_db);
        }
        a
    }

    /// Ends the file names of a region that would otherwise overwrite those of
    /// an earlier one with the same name and position: "", "_2", "_3"...
    fn twin_suffix(&self, r: &Region) -> String {
        let key = |r: &Region| (sanitize(&r.name).to_lowercase(), self.position_label(r), r.kind == Kind::Slices);
        let Some(at) = self.regions.iter().position(|o| o.id == r.id) else { return String::new() };
        match self.regions[..at].iter().filter(|o| key(o) == key(r)).count() {
            0 => String::new(),
            n => format!("_{}", n + 1),
        }
    }

    /// Exports a region into `dir`.
    pub fn export_region(&self, stems: &Stems, r: &Region, dir: &Path) -> Result<Written> {
        if let Some(gone) = r.stems.iter().find(|s| stems.get(s).is_none()) {
            return Err(Error::Other(format!("\"{}\" uses the {gone} stem, which these stems don't have. Untick it, or switch back to the model that has it.", r.name)));
        }
        let twin = self.twin_suffix(r);
        let song = sanitize(&self.title);
        let groups: Vec<Vec<String>> =
            if self.export.separate_stems && r.stems.len() > 1 { r.stems.iter().map(|s| vec![s.clone()]).collect() } else { vec![r.stems.clone()] };
        let mut written = Written::default();
        for lanes in groups {
            let who = if lanes.len() == 1 && lanes[0] != r.name && r.stems.len() > 1 { format!("{}_{}", sanitize(&r.name), lanes[0]) } else { sanitize(&r.name) };
            match r.kind {
                Kind::Loop | Kind::OneShot => {
                    let path = dir.join(format!("{song}_{who}_{}{twin}.wav", self.position_label(r)));
                    written.save(path, &self.finish(r, &r.render(stems, &lanes)), self.export.format)?;
                }
                Kind::Slices => {
                    // detect on everything the region holds, cut each lane at the same points
                    let cuts = slice::detect(r, stems);
                    let p = r.process(stems, &lanes);
                    let sub = dir.join(format!("{song}_{who}_slices_{}{twin}", self.position_label(r)));
                    for (i, s) in cuts.iter().enumerate() {
                        let label = s.label.as_deref().map(|l| format!("_{l}")).unwrap_or_default();
                        let path = sub.join(format!("{who}_{:02}{label}.wav", i + 1));
                        written.save(path, &self.finish(r, &slice::render(r, &p, s)), self.export.format)?;
                    }
                    if !cuts.is_empty() {
                        written.tidy(&sub, &who);
                    }
                }
            }
        }
        Ok(written)
    }

    /// Exports whole stems (the full song length, unprocessed).
    pub fn export_stems(&self, stems: &Stems, names: &[String], dir: &Path) -> Result<Written> {
        let song = sanitize(&self.title);
        let mut written = Written::default();
        for n in names {
            if let Some(a) = stems.get(n) {
                let path = dir.join(format!("{song}_{n}.wav"));
                written.save(path, &self.prepare(a, false), self.export.format)?;
            }
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Grid, MIX, SAMPLE_RATE};
    use std::sync::Arc;

    #[test]
    fn knows_its_own_slices() {
        for yes in ["bass_01.wav", "bass_12_E1.wav", "bass_07_C#4.wav", "bass_07_A-1.wav", "bass_103_kick.wav"] {
            assert!(is_slice_name(yes, "bass"), "{yes}");
        }
        for no in ["bass_1.wav", "bass_01_my take.wav", "bass_01_E.wav", "bass_01_EE1.wav", "bass_01_E##1.wav", "bass_01_E1.mp3", "bass.wav", "sub bass_01.wav", "bass_01_E1_loud.wav"] {
            assert!(!is_slice_name(no, "bass"), "{no}");
        }
    }

    #[test]
    fn names_are_portable() {
        assert_eq!(sanitize("AC/DC: Back in Black?"), "AC_DC_ Back in Black_");
        assert_eq!(sanitize("..."), "untitled");
        assert_eq!(sanitize("bass+drums C#2"), "bass+drums C#2");
        assert_eq!(sanitize(" Wait for it . . "), "Wait for it");
        assert!(sanitize(&"長い".repeat(100)).len() <= 90);
    }

    #[test]
    fn exports_a_bar_loop_with_a_useful_name() {
        let beats: Vec<f64> = (0..32).map(|i| i as f64 * 0.5).collect();
        let grid = Grid { downbeats: beats.iter().step_by(4).copied().collect(), beats };
        let tmp = std::env::temp_dir().join(format!("sw-export-{}", std::process::id()));
        let mut s = Session {
            format: 1,
            source: "x.mp3".into(),
            title: "Demo: Song".into(),
            model: "htdemucs".into(),
            stems: vec!["bass".into()],
            device: String::new(),
            duration: 16.0,
            grid,
            tracked: None,
            regions: vec![],
            export: Settings { sample_rate: 48_000, ..Default::default() },
            dir: tmp.clone(),
        };
        let x: Vec<f32> = (0..SAMPLE_RATE as usize * 16).map(|i| (i as f32 * 0.01).sin() * 0.3).collect();
        let mut stems = Stems::default();
        stems.0.insert("bass".into(), Arc::new(Audio::new(SAMPLE_RATE, vec![x.clone(), x.clone()])));
        stems.0.insert(MIX.into(), Arc::new(Audio::new(SAMPLE_RATE, vec![x.clone(), x])));
        let r = Region::new(1, 2.0, 6.0, vec!["bass".into()]);
        let files = s.export_region(&stems, &r, &tmp).unwrap().files;
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name().unwrap().to_string_lossy(), "Demo_ Song_bass_120bpm_bars02-03.wav");
        let back = sw_audio::decode(&files[0]).unwrap();
        assert_eq!(back.sample_rate, 48_000);
        assert_eq!(back.frames(), 4 * 48_000);

        // a second region in the same place gets its own file
        let mut twin = Region { id: 2, kind: Kind::OneShot, ..r.clone() };
        s.regions = vec![r.clone(), twin.clone()];
        let name = |w: Written| w.files[0].file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(name(s.export_region(&stems, &r, &tmp).unwrap()), "Demo_ Song_bass_120bpm_bars02-03.wav");
        assert_eq!(name(s.export_region(&stems, &twin, &tmp).unwrap()), "Demo_ Song_bass_120bpm_bars02-03_2.wav");

        // the peak asked for is the peak in the file, whatever the format
        twin.chain.normalize = true;
        s.export.mono = true;
        let one_sided = Audio::new(SAMPLE_RATE, vec![(0..SAMPLE_RATE as usize * 16).map(|i| (i as f32 * 0.9).sin() * 0.3).collect(), vec![0.0; SAMPLE_RATE as usize * 16]]);
        stems.0.insert("bass".into(), Arc::new(one_sided));
        let w = s.export_region(&stems, &twin, &tmp).unwrap();
        assert!((sw_audio::decode(&w.files[0]).unwrap().peak() - sw_audio::db_to_gain(-1.0)).abs() < 1e-3);
        assert_eq!(w.clipped, 0);
        twin.chain.normalize = false;
        twin.chain.gain_db = 24.0;
        assert_eq!(s.export_region(&stems, &twin, &tmp).unwrap().clipped, 1);

        // fewer slices than last time: the extra ones make way, other files stay
        let hits: Vec<f32> = (0..SAMPLE_RATE as usize * 16).map(|i| { let t = i as f32 / SAMPLE_RATE as f32 % 0.5; (t * 1400.0).sin() * (-t * 30.0).exp() * 0.5 }).collect();
        stems.0.insert("drums".into(), Arc::new(Audio::new(SAMPLE_RATE, vec![hits.clone(), hits])));
        let mut cut = Region { kind: Kind::Slices, ..Region::new(3, 2.0, 6.0, vec!["drums".into()]) };
        let first = s.export_region(&stems, &cut, &tmp).unwrap();
        assert!(first.files.len() >= 6 && first.moved == 0, "{first:?}");
        let sub = first.files[0].parent().unwrap().to_path_buf();
        for mine in ["drums_99_mix.wav", "my drums_01.wav", "drums_01.txt"] {
            std::fs::write(sub.join(mine), b"mine").unwrap();
        }
        cut.slicing.min_gap_ms = 900.0;
        let second = s.export_region(&stems, &cut, &tmp).unwrap();
        assert!(second.files.len() < first.files.len() && second.moved > 0, "{second:?}");
        let count = |d: &Path| std::fs::read_dir(d).unwrap().flatten().filter(|e| e.path().is_file()).count();
        assert_eq!(count(&sub), second.files.len() + 3);
        assert_eq!(count(&sub.join(OLD)), second.moved);

        // a stem the model does not have is an error, not a silent file
        twin.stems.push("guitar".into());
        assert_eq!(s.missing_stems(&twin), ["guitar"]);
        assert!(s.export_region(&stems, &twin, &tmp).unwrap_err().to_string().contains("guitar"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
