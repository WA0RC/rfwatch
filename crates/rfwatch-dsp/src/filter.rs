//! Mixer, FIR design and decimation.

use std::f32::consts::PI;

use crate::C32;

/// Numerically controlled oscillator that shifts a signal by `-offset_hz`
/// (moves a channel at `offset_hz` down to 0 Hz).
#[derive(Debug, Clone)]
pub struct Mixer {
    phase: f64,
    step: f64,
}

impl Mixer {
    #[must_use]
    pub fn new(offset_hz: f64, sample_rate: f64) -> Self {
        Self {
            phase: 0.0,
            step: -2.0 * std::f64::consts::PI * offset_hz / sample_rate,
        }
    }

    pub fn process(&mut self, x: &mut [C32]) {
        for s in x {
            let (sin, cos) = self.phase.sin_cos();
            *s *= C32::new(cos as f32, sin as f32);
            self.phase += self.step;
            if self.phase > std::f64::consts::PI {
                self.phase -= std::f64::consts::TAU;
            } else if self.phase < -std::f64::consts::PI {
                self.phase += std::f64::consts::TAU;
            }
        }
    }
}

/// Windowed-sinc (Blackman) low-pass taps with unity DC gain.
/// `cutoff` is the -6 dB point as a fraction of the sample rate (0..0.5).
///
/// # Panics
/// If `num_taps` is even.
#[must_use]
pub fn lowpass(num_taps: usize, cutoff: f32) -> Vec<f32> {
    assert!(!num_taps.is_multiple_of(2), "use an odd tap count");
    let m = (num_taps - 1) as f32;
    let mut taps: Vec<f32> = (0..num_taps)
        .map(|i| {
            let n = i as f32 - m / 2.0;
            let sinc = if n == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * PI * cutoff * n).sin() / (PI * n)
            };
            let w = 0.42 - 0.5 * (2.0 * PI * i as f32 / m).cos()
                + 0.08 * (4.0 * PI * i as f32 / m).cos();
            sinc * w
        })
        .collect();
    let sum: f32 = taps.iter().sum();
    for t in &mut taps {
        *t /= sum;
    }
    taps
}

/// FIR low-pass followed by keep-one-in-`factor`.
#[derive(Debug, Clone)]
pub struct FirDecimator {
    taps: Vec<f32>,
    buf: Vec<C32>,
    pos: usize,
    factor: usize,
    count: usize,
}

impl FirDecimator {
    #[must_use]
    pub fn new(taps: Vec<f32>, factor: usize) -> Self {
        let n = taps.len();
        Self {
            taps,
            buf: vec![C32::new(0.0, 0.0); n],
            pos: 0,
            factor: factor.max(1),
            count: 0,
        }
    }

    pub fn process(&mut self, input: &[C32], out: &mut Vec<C32>) {
        let n = self.taps.len();
        for &x in input {
            self.buf[self.pos] = x;
            self.pos = (self.pos + 1) % n;
            self.count += 1;
            if self.count == self.factor {
                self.count = 0;
                // Oldest sample sits at `pos`; taps are symmetric so direction doesn't matter.
                let mut acc = C32::new(0.0, 0.0);
                let (head, tail) = self.buf.split_at(self.pos);
                for (s, t) in tail.iter().chain(head.iter()).zip(&self.taps) {
                    acc += s * t;
                }
                out.push(acc);
            }
        }
    }
}

/// A cascade of decimators from `in_rate` down to `out_rate` (an integer ratio),
/// with the last stage doing the channel filtering.
#[derive(Debug, Clone)]
pub struct DecimationChain {
    stages: Vec<FirDecimator>,
    scratch: Vec<C32>,
}

impl DecimationChain {
    /// # Panics
    /// If `in_rate` is not an integer multiple of `out_rate`.
    #[must_use]
    pub fn new(in_rate: u32, out_rate: u32, channel_bw_hz: u32) -> Self {
        assert!(
            in_rate.is_multiple_of(out_rate),
            "in_rate must be a multiple of out_rate"
        );
        let mut m = in_rate / out_rate;
        let mut factors = Vec::new();
        for f in [5u32, 4, 3, 2] {
            while m.is_multiple_of(f) && m > 1 {
                factors.push(f);
                m /= f;
            }
        }
        if m > 1 {
            factors.push(m);
        }
        let mut rate = in_rate;
        let last = factors.len().saturating_sub(1);
        let mut stages = Vec::new();
        for (i, f) in factors.iter().enumerate() {
            let out = rate / f;
            let (taps, cutoff) = if i == last {
                // Channel filter: half the channel bandwidth at the output rate.
                (63, (channel_bw_hz as f32 / 2.0) / rate as f32)
            } else {
                (8 * *f as usize + 1, 0.4 * out as f32 / rate as f32)
            };
            stages.push(FirDecimator::new(lowpass(taps, cutoff), *f as usize));
            rate = out;
        }
        if stages.is_empty() {
            // Same rate in and out: just the channel filter.
            stages.push(FirDecimator::new(
                lowpass(63, (channel_bw_hz as f32 / 2.0) / in_rate as f32),
                1,
            ));
        }
        Self {
            stages,
            scratch: Vec::new(),
        }
    }

    pub fn process(&mut self, input: &[C32], out: &mut Vec<C32>) {
        let mut cur: Vec<C32> = input.to_vec();
        for st in &mut self.stages {
            self.scratch.clear();
            st.process(&cur, &mut self.scratch);
            std::mem::swap(&mut cur, &mut self.scratch);
        }
        out.extend_from_slice(&cur);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f64, rate: f64, n: usize) -> Vec<C32> {
        (0..n)
            .map(|i| {
                let p = std::f64::consts::TAU * freq * i as f64 / rate;
                C32::new(p.cos() as f32, p.sin() as f32)
            })
            .collect()
    }

    #[test]
    fn mixer_moves_tone_to_dc() {
        let mut x = tone(100_000.0, 960_000.0, 960);
        Mixer::new(100_000.0, 960_000.0).process(&mut x);
        for s in &x {
            assert!((s.re - 1.0).abs() < 1e-3 && s.im.abs() < 1e-3, "{s}");
        }
    }

    #[test]
    fn chain_passes_channel_and_rejects_neighbour() {
        let rate = 960_000;
        let n = 96_000;
        let mut chain = DecimationChain::new(rate, 48_000, 12_500);
        let mut out = Vec::new();
        chain.process(&tone(2_000.0, f64::from(rate), n), &mut out);
        assert_eq!(out.len(), n / 20);
        let inband = crate::power_dbfs(&out[500..]);
        assert!(inband.abs() < 1.0, "in-band {inband} dB");

        let mut chain = DecimationChain::new(rate, 48_000, 12_500);
        let mut out = Vec::new();
        chain.process(&tone(25_000.0, f64::from(rate), n), &mut out);
        let adjacent = crate::power_dbfs(&out[500..]);
        assert!(adjacent < -40.0, "adjacent channel only {adjacent} dB down");
    }

    #[test]
    fn chain_factors_cover_common_rates() {
        for rate in [
            240_000, 288_000, 960_000, 1_152_000, 1_200_000, 2_400_000, 2_880_000,
        ] {
            let mut c = DecimationChain::new(rate, 48_000, 12_500);
            let mut out = Vec::new();
            c.process(&vec![C32::new(1.0, 0.0); rate as usize / 10], &mut out);
            assert_eq!(out.len(), 4_800, "rate {rate}");
        }
    }

    #[test]
    fn lowpass_has_unity_dc_gain() {
        let t = lowpass(31, 0.1);
        assert!((t.iter().sum::<f32>() - 1.0).abs() < 1e-5);
    }
}
