//! The beat grid: beats and bar lines from Beat This!, the tempo, and
//! snapping selections to them.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Grid {
    /// Beat times in seconds.
    pub beats: Vec<f64>,
    /// Bar starts (downbeats) in seconds.
    pub downbeats: Vec<f64>,
}

/// What a selection edge snaps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Snap {
    Off,
    Beat,
    #[default]
    Bar,
}

impl Snap {
    pub const ALL: [Snap; 3] = [Snap::Off, Snap::Beat, Snap::Bar];

    pub fn label(self) -> &'static str {
        match self {
            Snap::Off => "Off",
            Snap::Beat => "Beat",
            Snap::Bar => "Bar",
        }
    }
}

/// Closer than this to a grid line counts as on it.
const ON_LINE: f64 = 0.005;

impl Grid {
    /// Tempo: the mean of the beat intervals near the median. The tracker works
    /// in 20 ms steps, so one interval alone (or the median) can be 4% off, but
    /// those errors cancel out over the song.
    pub fn bpm(&self) -> Option<f64> {
        let mut d: Vec<f64> = self.beats.windows(2).map(|w| w[1] - w[0]).filter(|d| *d > 0.2 && *d < 2.0).collect();
        if d.len() < 4 {
            return None;
        }
        d.sort_by(f64::total_cmp);
        let median = d[d.len() / 2];
        d.retain(|x| (x / median - 1.0).abs() < 0.15);
        Some(60.0 * d.len() as f64 / d.iter().sum::<f64>())
    }

    /// The tempo as text: "101", or "92.5" if it is steady and not a whole number.
    pub fn bpm_label(&self) -> Option<String> {
        let b = self.bpm()?;
        let whole = (b - b.round()).abs() < 0.05 || self.steady().is_none();
        Some(if whole { format!("{b:.0}") } else { format!("{b:.1}") })
    }

    /// This grid with evenly spaced beats, if the song keeps one tempo
    /// throughout (as anything made to a click does). The tracker's 20 ms steps
    /// put each line up to 25 ms off; the straight line through all of them is
    /// right to about a millisecond. `None` for a tempo that moves.
    pub fn steady(&self) -> Option<Grid> {
        const MIN_BEATS: usize = 16;
        let mut period = 60.0 / self.bpm()?;
        let mut phase = *self.beats.first()?;
        // number the beats by counting on from each to the next (one may be missing)
        let mut at = 0.0;
        let mut pts: Vec<(f64, f64)> = vec![(0.0, phase)];
        for w in self.beats.windows(2) {
            at += ((w[1] - w[0]) / period).round();
            pts.push((at, w[1]));
        }
        if pts.len() < MIN_BEATS || pts.windows(2).any(|w| w[1].0 <= w[0].0) {
            return None;
        }
        let all = pts.len();
        for _ in 0..2 {
            // least squares line through (number, time)
            let n = pts.len() as f64;
            let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
            let sxx = pts.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>();
            period = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / sxx;
            phase = my - period * mx;
            // the odd beat may be plain wrong; more than that is not a steady tempo
            pts.retain(|p| (p.1 - phase - period * p.0).abs() < 0.045);
            if pts.len() * 50 < all * 49 {
                return None;
            }
        }
        let off: Vec<f64> = pts.iter().map(|p| p.1 - phase - period * p.0).collect();
        let rms = (off.iter().map(|o| o * o).sum::<f64>() / off.len() as f64).sqrt();
        // a slow drift shows as neighbouring beats all being off the same way
        let drift = off.chunks(MIN_BEATS).filter(|c| c.len() == MIN_BEATS).map(|c| (c.iter().sum::<f64>() / c.len() as f64).abs()).fold(0.0, f64::max);
        if rms > 0.010 || drift > 0.007 {
            return None;
        }
        let time = |k: f64| (phase + period * k).max(0.0);
        let mut downbeats: Vec<f64> = self.downbeats.iter().map(|d| time(((d - phase) / period).round())).collect();
        downbeats.dedup();
        Some(Grid { beats: (0..=at as usize).map(|k| time(k as f64)).collect(), downbeats })
    }

    /// Where a position on this grid's lines is on `to`, another grid of the
    /// same song. Positions off the lines stay where they are.
    pub fn carry(&self, t: f64, to: &Grid) -> f64 {
        [Snap::Bar, Snap::Beat]
            .into_iter()
            .filter(|&s| (self.snap(t, s) - t).abs() < ON_LINE)
            .map(|s| to.snap(t, s))
            .find(|n| (n - t).abs() < 0.06)
            .unwrap_or(t)
    }

    /// The end of `start..end` after its start moves to `to`: the same number of
    /// bars (or beats) if both edges are on them, else the same length. `None` if
    /// the song has no room for that many.
    pub fn moved_end(&self, start: f64, end: f64, to: f64) -> Option<f64> {
        let mut bars = self.downbeats.clone();
        bars.extend(bars.last().and_then(|&l| self.bar_end(l)));
        for lines in [&bars, &self.beats] {
            let at = |t: f64| lines.iter().position(|l| (l - t).abs() < ON_LINE);
            if let (Some(a), Some(b), Some(c)) = (at(start), at(end), at(to)) {
                return lines.get((c + b).checked_sub(a)?).copied();
            }
        }
        Some(to + end - start)
    }

    /// Start and end of bars `a..=b` (1-based).
    pub fn bar_range(&self, a: usize, b: usize) -> Option<(f64, f64)> {
        if a < 1 || b < a {
            return None;
        }
        Some((*self.downbeats.get(a - 1)?, self.bar_end(*self.downbeats.get(b - 1)?)?))
    }

    /// Beats per bar, the most common count between downbeats.
    pub fn beats_per_bar(&self) -> Option<usize> {
        let mut counts = [0usize; 13];
        for w in self.downbeats.windows(2) {
            let n = self.beats.iter().filter(|&&b| b >= w[0] - 1e-3 && b < w[1] - 1e-3).count();
            if n < counts.len() {
                counts[n] += 1;
            }
        }
        counts.iter().enumerate().skip(1).max_by_key(|(_, c)| **c).filter(|(_, c)| **c > 0).map(|(n, _)| n)
    }

    /// 1-based bar number at `t` (0 before the first bar line).
    pub fn bar_at(&self, t: f64) -> usize {
        self.downbeats.partition_point(|&d| d <= t + 1e-6)
    }

    /// Bars covered by `start..end`, if both edges sit on bar lines.
    pub fn bars_of(&self, start: f64, end: f64) -> Option<(usize, usize)> {
        let on = |t: f64| self.downbeats.iter().any(|d| (d - t).abs() < ON_LINE) || self.downbeats.last().is_some_and(|l| t > *l && self.bar_end(*l).is_some_and(|e| (e - t).abs() < ON_LINE));
        if !(on(start) && on(end)) {
            return None;
        }
        let a = self.bar_at(start);
        let b = self.bar_at(end - 0.01);
        (a >= 1 && b >= a).then_some((a, b))
    }

    /// Where the bar starting at `downbeat` ends (the next downbeat, or one
    /// average bar later for the last one).
    fn bar_end(&self, downbeat: f64) -> Option<f64> {
        let i = self.downbeats.iter().position(|d| (*d - downbeat).abs() < 1e-9)?;
        self.downbeats.get(i + 1).copied().or_else(|| {
            let n = self.downbeats.len();
            (n >= 2).then(|| downbeat + (self.downbeats[n - 1] - self.downbeats[0]) / (n - 1) as f64)
        })
    }

    /// The nearest grid line to `t` (or `t` itself with no grid).
    pub fn snap(&self, t: f64, snap: Snap) -> f64 {
        let lines: &[f64] = match snap {
            Snap::Off => return t,
            Snap::Beat => &self.beats,
            Snap::Bar => &self.downbeats,
        };
        let mut best = t;
        let mut dist = f64::INFINITY;
        let i = lines.partition_point(|&l| l < t);
        for &l in lines[i.saturating_sub(1)..(i + 1).min(lines.len())].iter() {
            if (l - t).abs() < dist {
                dist = (l - t).abs();
                best = l;
            }
        }
        // past the last bar line: the end of the last bar
        if snap == Snap::Bar
            && let Some(&last) = lines.last()
            && let Some(e) = self.bar_end(last)
            && (e - t).abs() < dist
        {
            best = e;
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        // 120 bpm in 4/4 from 0.5 s
        let beats: Vec<f64> = (0..64).map(|i| 0.5 + i as f64 * 0.5).collect();
        let downbeats = beats.iter().step_by(4).copied().collect();
        Grid { beats, downbeats }
    }

    #[test]
    fn tempo_bars_and_snapping() {
        let g = grid();
        assert!((g.bpm().unwrap() - 120.0).abs() < 1e-9);
        assert_eq!(g.beats_per_bar(), Some(4));
        assert_eq!(g.bar_at(0.2), 0);
        assert_eq!(g.bar_at(0.5), 1);
        assert_eq!(g.bar_at(2.6), 2);
        assert_eq!(g.snap(2.4, Snap::Bar), 2.5);
        assert_eq!(g.snap(2.8, Snap::Beat), 3.0);
        assert_eq!(g.snap(2.8, Snap::Off), 2.8);
        // bars 2..3 are 2.5..6.5
        assert_eq!(g.bars_of(2.5, 6.5), Some((2, 3)));
        assert_eq!(g.bars_of(2.5, 6.0), None);
        // the last bar ends one bar after its downbeat
        let last = *g.downbeats.last().unwrap();
        assert_eq!(g.snap(last + 1.9, Snap::Bar), last + 2.0);
        assert_eq!(g.bars_of(last, last + 2.0), Some((16, 16)));
        assert_eq!(g.bar_range(2, 3), Some((2.5, 6.5)));
        assert_eq!(g.bar_range(16, 16), Some((last, last + 2.0)));
        assert_eq!((g.bar_range(16, 17), g.bar_range(0, 1), g.bar_range(3, 2)), (None, None, None));
    }

    /// What the tracker makes of beats at `times`: rounded to its 20 ms frames.
    fn tracked(times: impl Iterator<Item = f64>) -> Grid {
        let beats: Vec<f64> = times.map(|t| (t * 50.0).round() / 50.0).collect();
        Grid { downbeats: beats.iter().step_by(4).copied().collect(), beats }
    }

    #[test]
    fn tempo_is_right_in_spite_of_the_trackers_steps() {
        for bpm in [87.0, 92.5, 101.0, 128.0, 174.0] {
            let beat = 60.0 / bpm;
            let g = tracked((0..300).map(|i| 0.313 + i as f64 * beat));
            assert!((g.bpm().unwrap() - bpm).abs() < 0.05, "{bpm}: {:?}", g.bpm());
            let s = g.steady().unwrap();
            assert_eq!((s.beats.len(), s.downbeats.len()), (300, 75));
            let worst = s.beats.iter().enumerate().map(|(i, b)| (b - 0.313 - i as f64 * beat).abs()).fold(0.0, f64::max);
            assert!(worst < 0.003, "{bpm}: {worst}");
            assert_eq!(s.bpm_label().unwrap(), if bpm == 92.5 { "92.5".to_string() } else { format!("{bpm}") });
        }
    }

    #[test]
    fn steady_survives_a_missed_beat_and_refuses_a_moving_tempo() {
        let g = tracked((0..200).filter(|i| *i != 57).map(|i| i as f64 * 0.47));
        assert_eq!(g.steady().unwrap().beats.len(), 200);
        // 100 to 103 bpm over the song, and a player who wanders by 30 ms
        assert_eq!(tracked((0..200).map(|i| i as f64 * 0.6 - (i * i) as f64 * 0.00005)).steady(), None);
        assert_eq!(tracked((0..200).map(|i| i as f64 * 0.6 + 0.03 * (i as f64 * 0.1).sin())).steady(), None);
        assert_eq!(tracked((0..8).map(|i| i as f64 * 0.5)).steady(), None);
        assert_eq!(Grid::default().steady(), None);
    }

    #[test]
    fn moving_keeps_whole_bars() {
        // bars of 2.00, 2.02, 1.98, 2.04 s
        let g = Grid { beats: vec![], downbeats: vec![0.0, 2.0, 4.02, 6.0, 8.04] };
        assert_eq!(g.moved_end(0.0, 4.02, 2.0), Some(6.0));
        assert_eq!(g.moved_end(0.0, 4.02, 8.04), None);
        // off the grid: the length stays
        assert_eq!(g.moved_end(0.5, 1.5, 3.0), Some(4.0));
    }
}
