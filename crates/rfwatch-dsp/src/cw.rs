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

/// Per-block tone decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneBlock {
    pub on: bool,
    pub pitch_hz: f32,
}

/// Goertzel bank over the CW pitch range (or one fixed pitch).
#[derive(Debug, Clone)]
pub struct ToneDetector {
    pitches: Vec<f32>,
    coeffs: Vec<f32>,
}

impl ToneDetector {
    /// `pitch_hz = None` scans 400-1300 Hz.
    #[must_use]
    pub fn new(pitch_hz: Option<f32>) -> Self {
        let pitches: Vec<f32> = if let Some(p) = pitch_hz {
            vec![p]
        } else {
            let n = ((PITCH_MAX - PITCH_MIN) / PITCH_STEP) as usize + 1;
            (0..n).map(|i| PITCH_MIN + i as f32 * PITCH_STEP).collect()
        };
        let coeffs = pitches
            .iter()
            .map(|p| 2.0 * (TAU * p / TONE_RATE).cos())
            .collect();
        Self { pitches, coeffs }
    }

    /// Decide one block of `TONE_BLOCK` samples (discriminator Hz at 8 kHz).
    #[must_use]
    pub fn block(&self, x: &[f32]) -> ToneBlock {
        let n = x.len().max(1) as f32;
        let mean = x.iter().sum::<f32>() / n;
        let energy: f32 = x
            .iter()
            .map(|v| (v - mean) * (v - mean))
            .sum::<f32>()
            .max(1e-9);
        let mut best = (0.0f32, 0usize);
        for (i, c) in self.coeffs.iter().enumerate() {
            let (mut s1, mut s2) = (0.0f32, 0.0f32);
            for v in x {
                let s = (v - mean) + c * s1 - s2;
                s2 = s1;
                s1 = s;
            }
            let p = s1 * s1 + s2 * s2 - c * s1 * s2;
            if p > best.0 {
                best = (p, i);
            }
        }
        let ratio = best.0 / (n * energy);
        let amp = 2.0 * best.0.sqrt() / n;
        ToneBlock {
            on: ratio >= MIN_RATIO && amp >= MIN_TONE_HZ,
            pitch_hz: self.pitches[best.1],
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
        Some(CwMessage {
            text: text.trim().to_string(),
            start_block: start,
            dur_s: total as f32 * TONE_BLOCK_S,
            wpm: 1.2 / (unit * TONE_BLOCK_S),
            pitch_hz: pitches.get(pitches.len() / 2).copied().unwrap_or(0.0),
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
        let mut d = MorseDecoder::new();
        let mut got = None;
        for (i, &on) in keys
            .iter()
            .chain(std::iter::repeat_n(&false, 150))
            .enumerate()
        {
            if let Some(m) = d.push(ToneBlock {
                on,
                pitch_hz: 800.0,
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
        }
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
        assert_eq!(decode(&k).unwrap().text, "NZ0P");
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
    }
}
