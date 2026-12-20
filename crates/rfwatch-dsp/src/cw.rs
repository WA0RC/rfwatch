//! CW ID detection: a Goertzel tone detector on the FM discriminator audio and
//! an adaptive-speed Morse decoder.
//!
//! Repeaters and MMDVM hotspots send their CW ID as an audio tone on an FM
//! carrier, so the keying shows up as a tone switching on and off in the
//! discriminator output while the carrier stays up.

use std::f32::consts::TAU;

/// Rate the tone detector runs at (discriminator audio decimated by 6).
pub const TONE_RATE: f32 = 8_000.0;
/// Samples per tone block (10 ms at 8 kHz).
pub const TONE_BLOCK: usize = 80;
/// Duration of one tone block in seconds.
pub const TONE_BLOCK_S: f32 = TONE_BLOCK as f32 / TONE_RATE;

const PITCH_MIN: f32 = 400.0;
const PITCH_MAX: f32 = 1_300.0;
const PITCH_STEP: f32 = 50.0;
/// Fraction of the block energy that must sit in the tone bin (pure tone ~0.5, noise ~0.0125).
const MIN_RATIO: f32 = 0.2;
/// Minimum tone deviation in Hz.
const MIN_TONE_HZ: f32 = 150.0;
/// Reference bins for the contrast test sit at least this far from the tone.
const CONTRAST_SPACING_HZ: f32 = 200.0;
/// Minimum tone-bin power over the mean reference-bin power (narrowband test).
/// A pure tone scores ~200; a tone that just meets `MIN_RATIO` in white noise
/// still scores ~27 (0.2 * 80 samples / 0.6 noise share), while 4FSK blocks that
/// pass the ratio test mostly score 9-20.
const MIN_CONTRAST: f32 = 25.0;

/// Per-block tone decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneBlock {
    pub on: bool,
    pub pitch_hz: f32,
}

/// Raw per-block tone measurements (what [`ToneDetector::block`] decides on).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneMeasure {
    pub pitch_hz: f32,
    /// Share of the block energy in the tone bin.
    pub ratio: f32,
    /// Tone amplitude (deviation) in Hz.
    pub amp_hz: f32,
    /// Tone bin power over the mean power of the bank bins at least `CONTRAST_SPACING_HZ` away.
    pub contrast: f32,
}

/// Goertzel bank over the CW pitch range (or one fixed pitch).
///
/// The whole 400-1300 Hz grid is always measured: with a fixed pitch it serves
/// as the reference for the narrowband contrast test.
#[derive(Debug, Clone)]
pub struct ToneDetector {
    pitches: Vec<f32>,
    coeffs: Vec<f32>,
    /// Index of the fixed pitch in `pitches`, `None` when scanning.
    fixed: Option<usize>,
}

impl ToneDetector {
    /// `pitch_hz = None` scans 400-1300 Hz.
    #[must_use]
    pub fn new(pitch_hz: Option<f32>) -> Self {
        let n = ((PITCH_MAX - PITCH_MIN) / PITCH_STEP) as usize + 1;
        let mut pitches: Vec<f32> = (0..n).map(|i| PITCH_MIN + i as f32 * PITCH_STEP).collect();
        let fixed = pitch_hz.map(|p| {
            pitches.push(p);
            pitches.len() - 1
        });
        let coeffs = pitches
            .iter()
            .map(|p| 2.0 * (TAU * p / TONE_RATE).cos())
            .collect();
        Self {
            pitches,
            coeffs,
            fixed,
        }
    }

    /// True when the pitch is searched (auto pitch) rather than configured.
    #[must_use]
    pub fn auto_pitch(&self) -> bool {
        self.fixed.is_none()
    }

    /// Measure one block of `TONE_BLOCK` samples (discriminator Hz at 8 kHz).
    #[must_use]
    pub fn measure(&self, x: &[f32]) -> ToneMeasure {
        let n = x.len().max(1) as f32;
        let mean = x.iter().sum::<f32>() / n;
        let energy: f32 = x
            .iter()
            .map(|v| (v - mean) * (v - mean))
            .sum::<f32>()
            .max(1e-9);
        let powers: Vec<f32> = self
            .coeffs
            .iter()
            .map(|c| {
                let (mut s1, mut s2) = (0.0f32, 0.0f32);
                for v in x {
                    let s = (v - mean) + c * s1 - s2;
                    s2 = s1;
                    s1 = s;
                }
                (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0)
            })
            .collect();
        let best = self.fixed.unwrap_or_else(|| {
            let grid = &powers[..powers.len().min(self.pitches.len())];
            grid.iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map_or(0, |(i, _)| i)
        });
        let pitch = self.pitches[best];
        let (sum, cnt) = self
            .pitches
            .iter()
            .zip(&powers)
            .filter(|(p, _)| (*p - pitch).abs() >= CONTRAST_SPACING_HZ)
            .fold((0.0f32, 0u32), |(s, c), (_, w)| (s + w, c + 1));
        let reference = if cnt > 0 { sum / cnt as f32 } else { 0.0 };
        ToneMeasure {
            pitch_hz: pitch,
            ratio: powers[best] / (n * energy),
            amp_hz: 2.0 * powers[best].sqrt() / n,
            contrast: powers[best] / reference.max(1e-9 * energy),
        }
    }

    /// Decide one block of `TONE_BLOCK` samples (discriminator Hz at 8 kHz).
    #[must_use]
    pub fn block(&self, x: &[f32]) -> ToneBlock {
        let m = self.measure(x);
        ToneBlock {
            on: m.ratio >= MIN_RATIO && m.amp_hz >= MIN_TONE_HZ && m.contrast >= MIN_CONTRAST,
            pitch_hz: m.pitch_hz,
        }
    }
}

/// A decoded CW message.
#[derive(Debug, Clone, PartialEq)]
pub struct CwMessage {
    pub text: String,
    /// Offset of the first mark from the decoder's start, in blocks.
    pub start_block: u64,
    pub dur_s: f32,
    pub wpm: f32,
    pub pitch_hz: f32,
    /// Keying statistics for [`CwMessage::check`].
    pub marks: u32,
    /// Share of the tone blocks within one bank step of `pitch_hz`.
    pub pitch_agree: f32,
    /// Share of marks and gaps whose length fits Morse timing (1/3 units, gaps 1/3/7+).
    pub timing_fit: f32,
}

/// Plausible CW ID speeds.
/// Real IDs run about 10-30 wpm; the upper bound leaves room for 40 wpm keyers with jitter.
pub const WPM_RANGE: std::ops::RangeInclusive<f32> = 5.0..=45.0;
/// Shortest plausible ID (a callsign has at least three characters).
const MIN_CHARS: usize = 3;
const MIN_PITCH_AGREE: f32 = 0.75;
const MIN_TIMING_FIT: f32 = 0.8;

/// Why a decoded message is not taken as a CW ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CwReject {
    /// Dot length gives a speed outside [`WPM_RANGE`].
    Speed,
    /// Fewer than three characters.
    TooShort,
    /// Auto-pitch median at the edge of the search band (energy below/above it, not a tone in it).
    PitchEdge,
    /// The tone pitch wanders between marks.
    PitchUnstable,
    /// Mark and gap lengths do not follow Morse timing.
    Timing,
}

impl CwReject {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Speed => "speed",
            Self::TooShort => "too_short",
            Self::PitchEdge => "pitch_edge",
            Self::PitchUnstable => "pitch_unstable",
            Self::Timing => "timing",
        }
    }
}

impl CwMessage {
    /// Is this plausibly a CW ID? `auto_pitch` enables the pitch checks (a
    /// configured pitch is always the same bin).
    ///
    /// # Errors
    /// The first failed check.
    pub fn check(&self, auto_pitch: bool) -> Result<(), CwReject> {
        if !WPM_RANGE.contains(&self.wpm) {
            return Err(CwReject::Speed);
        }
        if self.text.chars().filter(|c| *c != ' ').count() < MIN_CHARS {
            return Err(CwReject::TooShort);
        }
        if auto_pitch {
            if self.pitch_hz <= PITCH_MIN || self.pitch_hz >= PITCH_MAX {
                return Err(CwReject::PitchEdge);
            }
            if self.pitch_agree < MIN_PITCH_AGREE {
                return Err(CwReject::PitchUnstable);
            }
        }
        if self.timing_fit < MIN_TIMING_FIT {
            return Err(CwReject::Timing);
        }
        Ok(())
    }
}

/// Streaming Morse decoder over per-block on/off decisions.
#[derive(Debug, Clone, Default)]
pub struct MorseDecoder {
    block: u64,
    /// Runs of (on, length in blocks), current message.
    runs: Vec<(bool, u32)>,
    start: Option<u64>,
    pitches: Vec<f32>,
}

/// Silence that ends a message.
const END_GAP_S: f32 = 1.0;

impl MorseDecoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one tone block; returns a message when a long enough gap ends one.
    pub fn push(&mut self, t: ToneBlock) -> Option<CwMessage> {
        let b = self.block;
        self.block += 1;
        if t.on {
            self.start.get_or_insert(b);
            self.pitches.push(t.pitch_hz);
        }
        self.start?;
        match self.runs.last_mut() {
            Some((on, len)) if *on == t.on => *len += 1,
            _ => self.runs.push((t.on, 1)),
        }
        if let Some((false, len)) = self.runs.last()
            && *len as f32 * TONE_BLOCK_S >= END_GAP_S
        {
            return self.flush();
        }
        None
    }

    /// Skip `n` blocks with no audio (no carrier): ends any message in progress.
    pub fn gap(&mut self, n: u64) -> Option<CwMessage> {
        let m = self.flush();
        self.block += n;
        m
    }

    /// Decode what has been collected and reset.
    pub fn flush(&mut self) -> Option<CwMessage> {
        let start = self.start.take()?;
        let mut runs = std::mem::take(&mut self.runs);
        let mut pitches = std::mem::take(&mut self.pitches);
        while runs.last().is_some_and(|r| !r.0) {
            runs.pop();
        }
        let runs = debounce(runs);
        let marks: Vec<u32> = runs.iter().filter(|r| r.0).map(|r| r.1).collect();
        if marks.len() < 2 {
            return None;
        }
        let unit = unit_blocks(&marks, &runs);
        let mut text = String::new();
        let mut sym = String::new();
        for (on, len) in &runs {
            let l = *len as f32;
            if *on {
                sym.push(if l >= 2.0 * unit { '-' } else { '.' });
            } else if l >= 5.0 * unit {
                text.push(lookup(&sym));
                text.push(' ');
                sym.clear();
            } else if l >= 2.0 * unit {
                text.push(lookup(&sym));
                sym.clear();
            }
        }
        if !sym.is_empty() {
            text.push(lookup(&sym));
        }
        let total: u32 = runs.iter().map(|r| r.1).sum();
        pitches.sort_by(f32::total_cmp);
        let pitch = pitches.get(pitches.len() / 2).copied().unwrap_or(0.0);
        let agree = pitches
            .iter()
            .filter(|p| (*p - pitch).abs() <= PITCH_STEP)
            .count() as f32
            / pitches.len().max(1) as f32;
        let fit = runs
            .iter()
            .filter(|(on, len)| {
                let u = *len as f32 / unit;
                (0.5..=1.5).contains(&u) || (2.0..=4.5).contains(&u) || (!on && u >= 5.0)
            })
            .count() as f32
            / runs.len() as f32;
        Some(CwMessage {
            text: text.trim().to_string(),
            start_block: start,
            dur_s: total as f32 * TONE_BLOCK_S,
            wpm: 1.2 / (unit * TONE_BLOCK_S),
            pitch_hz: pitch,
            marks: marks.len() as u32,
            pitch_agree: agree,
            timing_fit: fit,
        })
    }
}

/// Merge single-block glitches into their neighbours when elements are longer.
fn debounce(runs: Vec<(bool, u32)>) -> Vec<(bool, u32)> {
    let min_mark = runs
        .iter()
        .filter(|r| r.0 && r.1 > 1)
        .map(|r| r.1)
        .min()
        .unwrap_or(1);
    if min_mark <= 2 {
        return runs;
    }
    let mut out: Vec<(bool, u32)> = Vec::new();
    for (on, len) in runs {
        let state = if len == 1 {
            out.last().map_or(on, |l| l.0)
        } else {
            on
        };
        match out.last_mut() {
            Some(l) if l.0 == state => l.1 += len,
            _ => out.push((state, len)),
        }
    }
    out
}

/// Estimate the dot length in blocks from marks (and intra-character gaps when all marks look alike).
fn unit_blocks(marks: &[u32], runs: &[(bool, u32)]) -> f32 {
    let min = *marks.iter().min().unwrap_or(&1) as f32;
    let max = *marks.iter().max().unwrap_or(&1) as f32;
    if max >= 2.0 * min {
        let dots: Vec<f32> = marks
            .iter()
            .map(|&m| m as f32)
            .filter(|&m| m < 2.0 * min)
            .collect();
        return dots.iter().sum::<f32>() / dots.len() as f32;
    }
    // All marks the same length: dots or dashes? The shortest gap is one unit.
    let min_gap = runs
        .iter()
        .filter(|r| !r.0)
        .map(|r| r.1)
        .min()
        .unwrap_or(min as u32) as f32;
    if min >= 2.0 * min_gap { min / 3.0 } else { min }
}

const TABLE: &[(&str, char)] = &[
    (".-", 'A'),
    ("-...", 'B'),
    ("-.-.", 'C'),
    ("-..", 'D'),
    (".", 'E'),
    ("..-.", 'F'),
    ("--.", 'G'),
    ("....", 'H'),
    ("..", 'I'),
    (".---", 'J'),
    ("-.-", 'K'),
    (".-..", 'L'),
    ("--", 'M'),
    ("-.", 'N'),
    ("---", 'O'),
    (".--.", 'P'),
    ("--.-", 'Q'),
    (".-.", 'R'),
    ("...", 'S'),
    ("-", 'T'),
    ("..-", 'U'),
    ("...-", 'V'),
    (".--", 'W'),
    ("-..-", 'X'),
    ("-.--", 'Y'),
    ("--..", 'Z'),
    ("-----", '0'),
    (".----", '1'),
    ("..---", '2'),
    ("...--", '3'),
    ("....-", '4'),
    (".....", '5'),
    ("-....", '6'),
    ("--...", '7'),
    ("---..", '8'),
    ("----.", '9'),
    ("-..-.", '/'),
    ("..--..", '?'),
    (".-.-.-", '.'),
    ("--..--", ','),
    ("-...-", '='),
    (".-.-.", '+'),
    ("-....-", '-'),
];

fn lookup(sym: &str) -> char {
    TABLE
        .iter()
        .find(|(s, _)| *s == sym)
        .map_or('*', |(_, c)| *c)
}

/// On/off keying for `text`, `unit` blocks per dot (for tests and simulators).
#[must_use]
pub fn keying(text: &str, unit: u32) -> Vec<bool> {
    let mut out = Vec::new();
    for (wi, word) in text.split_whitespace().enumerate() {
        if wi > 0 {
            out.extend(std::iter::repeat_n(false, 7 * unit as usize));
        }
        for (ci, ch) in word.chars().enumerate() {
            if ci > 0 {
                out.extend(std::iter::repeat_n(false, 3 * unit as usize));
            }
            let Some((sym, _)) = TABLE.iter().find(|(_, c)| *c == ch.to_ascii_uppercase()) else {
                continue;
            };
            for (ei, e) in sym.chars().enumerate() {
                if ei > 0 {
                    out.extend(std::iter::repeat_n(false, unit as usize));
                }
                let n = if e == '-' { 3 } else { 1 } * unit as usize;
                out.extend(std::iter::repeat_n(true, n));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(keys: &[bool]) -> Option<CwMessage> {
        decode_pitch(keys, |_| 800.0)
    }

    /// Decode with the tone detector reporting `pitch(block)` for each block.
    fn decode_pitch(keys: &[bool], pitch: impl Fn(usize) -> f32) -> Option<CwMessage> {
        let mut d = MorseDecoder::new();
        let mut got = None;
        for (i, &on) in keys
            .iter()
            .chain(std::iter::repeat_n(&false, 150))
            .enumerate()
        {
            if let Some(m) = d.push(ToneBlock {
                on,
                pitch_hz: pitch(i),
            }) {
                assert!(got.is_none(), "two messages, second at {i}");
                got = Some(m);
            }
        }
        got
    }

    #[test]
    fn decodes_callsigns_at_several_speeds() {
        for (text, unit) in [
            ("NZ0P", 6),
            ("WA0RC", 4),
            ("KD0JWD", 3),
            ("DE NZ0P", 5),
            ("NZ0P/R", 8),
        ] {
            let m = decode(&keying(text, unit)).unwrap();
            assert_eq!(m.text, text, "unit {unit}");
            let wpm = 1.2 / (unit as f32 * TONE_BLOCK_S);
            assert!((m.wpm - wpm).abs() < 0.5, "{} vs {wpm}", m.wpm);
            assert_eq!(m.check(true), Ok(()), "{text} unit {unit}: {m:?}");
        }
    }

    #[test]
    fn rejects_the_dmr_false_decode() {
        // Real RF, DMR and YSF hotspots: two single-block tone hits -> "E E" at 120 wpm.
        let m = decode(&keying("E E", 1)).unwrap();
        assert_eq!(m.text, "E E");
        assert!((m.wpm - 120.0).abs() < 0.5, "{}", m.wpm);
        assert_eq!(m.check(true), Err(CwReject::Speed));
        assert_eq!(m.check(false), Err(CwReject::Speed));
    }

    #[test]
    fn rejects_implausible_speeds_and_short_text() {
        // 4 blocks per dot = 30 wpm (ok); 2 blocks = 60 wpm; 30 blocks = 4 wpm.
        assert_eq!(decode(&keying("NZ0P", 4)).unwrap().check(true), Ok(()));
        assert_eq!(
            decode(&keying("NZ0P", 2)).unwrap().check(true),
            Err(CwReject::Speed)
        );
        assert_eq!(
            decode(&keying("NZ0P", 30)).unwrap().check(true),
            Err(CwReject::Speed)
        );
        assert_eq!(
            decode(&keying("EE", 6)).unwrap().check(true),
            Err(CwReject::TooShort)
        );
        assert_eq!(decode(&keying("K1A", 6)).unwrap().check(true), Ok(()));
    }

    #[test]
    fn rejects_pitch_at_band_edge_or_wandering() {
        let k = keying("NZ0P", 6);
        for edge in [PITCH_MIN, PITCH_MAX] {
            let m = decode_pitch(&k, |_| edge).unwrap();
            assert_eq!(m.text, "NZ0P");
            assert_eq!(m.check(true), Err(CwReject::PitchEdge), "{edge}");
            // A configured pitch is not searched, so the edge test does not apply.
            assert_eq!(m.check(false), Ok(()));
        }
        assert_eq!(decode_pitch(&k, |_| 1_250.0).unwrap().check(true), Ok(()));
        // Pitch hopping block to block across the band (broadband energy, not a tone).
        let m = decode_pitch(&k, |i| [500.0, 1_100.0, 800.0][i % 3]).unwrap();
        assert_eq!(m.check(true), Err(CwReject::PitchUnstable));
    }

    #[test]
    fn rejects_irregular_keying() {
        // Dots of ~5.5 blocks mixed with tones 5-7 units long: no Morse element is that long.
        let mut k = Vec::new();
        for on in [5, 30, 6, 28, 5, 40, 6, 35] {
            k.extend(std::iter::repeat_n(true, on));
            k.extend(std::iter::repeat_n(false, 17));
        }
        let m = decode(&k).unwrap();
        assert!(m.text.len() >= 3 && WPM_RANGE.contains(&m.wpm), "{m:?}");
        assert_eq!(m.check(true), Err(CwReject::Timing), "{m:?}");
    }

    #[test]
    fn same_length_marks_are_resolved() {
        assert_eq!(decode(&keying("EEE", 6)).unwrap().text, "EEE");
        assert_eq!(decode(&keying("TM", 6)).unwrap().text, "TM");
    }

    #[test]
    fn tolerates_single_block_glitches() {
        let mut k = keying("NZ0P", 6);
        // N = dash (blocks 0-17), gap, dot (24-29), then a character gap (30-47).
        k[5] = false; // one-block drop inside the dash
        k[40] = true; // one-block spike inside the character gap
        let m = decode(&k).unwrap();
        assert_eq!(m.text, "NZ0P");
        assert_eq!(m.check(true), Ok(()));
    }

    #[test]
    fn tone_detector_finds_pitch_and_ignores_noise() {
        let det = ToneDetector::new(None);
        let tone: Vec<f32> = (0..TONE_BLOCK)
            .map(|n| 300.0 + 1_000.0 * (TAU * 850.0 * n as f32 / TONE_RATE).sin())
            .collect();
        let b = det.block(&tone);
        assert!(b.on);
        assert!((b.pitch_hz - 850.0).abs() <= 50.0, "{}", b.pitch_hz);
        // Unmodulated carrier with a frequency offset: DC only.
        assert!(!det.block(&[250.0; TONE_BLOCK]).on);
        // Pseudo-random noise.
        let mut s = 12_345u32;
        let noise: Vec<f32> = (0..TONE_BLOCK)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (s >> 16) as f32 / 32_768.0 * 4_000.0 - 4_000.0
            })
            .collect();
        assert!(!det.block(&noise).on);
        // A tone off the bank grid still has high contrast; so does a fixed pitch.
        let off_grid: Vec<f32> = (0..TONE_BLOCK)
            .map(|n| 400.0 * (TAU * 1_025.0 * n as f32 / TONE_RATE).sin())
            .collect();
        assert!(
            det.measure(&off_grid).contrast > 50.0,
            "{:?}",
            det.measure(&off_grid)
        );
        assert!(det.block(&off_grid).on);
        let fixed = ToneDetector::new(Some(1_025.0));
        assert!(!fixed.auto_pitch());
        let b = fixed.block(&off_grid);
        assert!(b.on && (b.pitch_hz - 1_025.0).abs() < 1e-3, "{b:?}");
        assert!(
            !fixed.block(&tone).on,
            "850 Hz tone at a 1025 Hz fixed pitch"
        );
    }

    #[test]
    fn contrast_rejects_broadband_blocks() {
        // Lowpass "random symbol" audio: energy spread over the band, no single tone.
        let mut s = 99u32;
        let mut y = 0.0f32;
        let mut sym = 0.0f32;
        let det = ToneDetector::new(None);
        let mut on = 0;
        for _ in 0..2_000 {
            let x: Vec<f32> = (0..TONE_BLOCK)
                .map(|n| {
                    if n % 2 == 0 {
                        s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                        sym = [-1_944.0, -648.0, 648.0, 1_944.0][(s >> 30) as usize];
                    }
                    y += 0.6 * (sym - y);
                    y
                })
                .collect();
            on += usize::from(det.block(&x).on);
        }
        assert!(
            on <= 4,
            "{on} of 2000 broadband blocks keyed the tone detector"
        );
    }
}
