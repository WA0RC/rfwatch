//! Synthetic cu8 IQ for tests, demos and the screenshot fixture: FM carriers
//! with optional CW ID keying on a noise floor. Deterministic (seeded LCG).

use std::f64::consts::TAU;

use crate::cw::keying;

/// One transmission in a synthetic recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Burst {
    /// Start, seconds from the beginning of the recording.
    pub start_s: f64,
    /// Carrier length when `cw` is `None`.
    pub dur_s: f64,
    /// CW text to key (20 wpm, 800 Hz tone); the carrier spans the ID plus 0.3 s each side.
    pub cw: Option<String>,
    /// Frequency error of this transmitter.
    pub cfo_hz: f64,
    /// Peak amplitude (0..1 full scale).
    pub amplitude: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Synth {
    pub sample_rate: u32,
    /// Channel offset from the tuner centre.
    pub offset_hz: f64,
    pub total_s: f64,
    /// Noise amplitude (uniform, per I and Q).
    pub noise: f64,
    pub seed: u64,
    pub bursts: Vec<Burst>,
}

impl Burst {
    fn span(&self) -> f64 {
        match &self.cw {
            Some(t) => 0.6 + keying(t, 6).len() as f64 * 0.01,
            None => self.dur_s,
        }
    }
}

impl Synth {
    /// Write the recording as cu8 bytes through `sink` in chunks (keeps memory flat).
    pub fn render(&self, mut sink: impl FnMut(&[u8])) {
        let rate = f64::from(self.sample_rate);
        let n = (self.total_s * rate) as u64;
        let mut seed = self.seed.max(1);
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as f64 / f64::from(1u32 << 31)) * 2.0 - 1.0
        };
        let keys: Vec<Vec<bool>> = self
            .bursts
            .iter()
            .map(|b| b.cw.as_deref().map_or_else(Vec::new, |t| keying(t, 6)))
            .collect();
        let (mut phase, mut tone) = (0.0f64, 0.0f64);
        let mut buf = Vec::with_capacity(65_536);
        for i in 0..n {
            let t = i as f64 / rate;
            let mut x = (0.0, 0.0);
            if let Some((bi, b)) = self
                .bursts
                .iter()
                .enumerate()
                .find(|(_, b)| t >= b.start_s && t < b.start_s + b.span())
            {
                let ct = t - b.start_s - 0.3;
                let key = ct >= 0.0 && keys[bi].get((ct / 0.01) as usize).copied().unwrap_or(false);
                tone += TAU * 800.0 / rate;
                let dev = if key { 1_500.0 * tone.sin() } else { 0.0 };
                phase = (phase + TAU * (self.offset_hz + b.cfo_hz + dev) / rate) % TAU;
                x = (b.amplitude * phase.cos(), b.amplitude * phase.sin());
            }
            for v in [x.0 + self.noise * rnd(), x.1 + self.noise * rnd()] {
                buf.push((v * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8);
            }
            if buf.len() >= 65_536 {
                sink(&buf);
                buf.clear();
            }
        }
        if !buf.is_empty() {
            sink(&buf);
        }
    }

    /// A hotspot-like recording: CW ID every `id_every_s`, a few carriers in between.
    #[must_use]
    pub fn hotspot(
        sample_rate: u32,
        offset_hz: f64,
        total_s: f64,
        id_every_s: f64,
        callsign: &str,
    ) -> Self {
        let mut bursts = Vec::new();
        let mut t = 2.0;
        let mut k = 0u32;
        while t + 5.0 < total_s {
            bursts.push(Burst {
                start_s: t,
                dur_s: 0.0,
                cw: Some(callsign.to_string()),
                cfo_hz: 180.0,
                amplitude: 0.4,
            });
            // A "call" halfway to the next ID on every other cycle.
            let mid = t + id_every_s / 2.0;
            if k.is_multiple_of(2) && mid + 4.0 < total_s {
                bursts.push(Burst {
                    start_s: mid,
                    dur_s: 3.5,
                    cw: None,
                    cfo_hz: 180.0,
                    amplitude: 0.4,
                });
            }
            t += id_every_s;
            k += 1;
        }
        Self {
            sample_rate,
            offset_hz,
            total_s,
            noise: 0.02,
            seed: 7,
            bursts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_length_deterministically() {
        let s = Synth::hotspot(240_000, 50_000.0, 1.0, 30.0, "NZ0P");
        let mut a = Vec::new();
        s.render(|b| a.extend_from_slice(b));
        assert_eq!(a.len(), 480_000);
        let mut b = Vec::new();
        s.render(|c| b.extend_from_slice(c));
        assert_eq!(a, b);
    }
}
