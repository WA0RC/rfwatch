//! Mixer, FIR design and decimation.

use std::f32::consts::PI;

use crate::C32;

/// Numerically controlled oscillator that shifts a signal by `-offset_hz`
/// (moves a channel at `offset_hz` down to 0 Hz).
///
/// A rotating phasor: one complex multiply per sample instead of a `sin_cos`
/// (docs/multichannel.md section 3). The phasor is re-anchored to the exact
/// phase every [`Mixer::ANCHOR`] samples, so neither its magnitude nor its phase
/// drifts however long the stream runs.
#[derive(Debug, Clone)]
pub struct Mixer {
    /// Exact phase (radians, wrapped) at the next anchor.
    phase: f64,
    /// Phase step per sample.
    step: f64,
    /// `exp(i * step)`.
    rot: num_complex::Complex<f64>,
    /// Current oscillator value.
    osc: num_complex::Complex<f64>,
    /// Samples until the next anchor.
    left: usize,
}

impl Mixer {
    /// Samples between re-anchoring the phasor to `sin_cos` of the exact phase.
    pub const ANCHOR: usize = 4_096;

    #[must_use]
    pub fn new(offset_hz: f64, sample_rate: f64) -> Self {
        let step = -std::f64::consts::TAU * offset_hz / sample_rate;
        Self {
            phase: 0.0,
            step,
            rot: num_complex::Complex::from_polar(1.0, step),
            osc: num_complex::Complex::new(1.0, 0.0),
            left: 0,
        }
    }

    fn anchor(&mut self) {
        let (sin, cos) = self.phase.sin_cos();
        self.osc = num_complex::Complex::new(cos, sin);
        let n = Self::ANCHOR as f64;
        self.phase = (self.phase + self.step * n).rem_euclid(std::f64::consts::TAU);
        self.left = Self::ANCHOR;
    }

    #[inline]
    fn next(&mut self) -> C32 {
        if self.left == 0 {
            self.anchor();
        }
        self.left -= 1;
        let o = C32::new(self.osc.re as f32, self.osc.im as f32);
        self.osc *= self.rot;
        o
    }

    /// Mix `x` in place.
    pub fn process(&mut self, x: &mut [C32]) {
        for s in x {
            *s *= self.next();
        }
    }

    /// Mix `input` into `out` (cleared first): the shared IQ chunk stays untouched
    /// for the other channels.
    pub fn process_into(&mut self, input: &[C32], out: &mut Vec<C32>) {
        out.clear();
        out.reserve(input.len());
        for &s in input {
            out.push(s * self.next());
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
///
/// The delay line is stored twice (`buf[i]` and `buf[i + n]`), so the window of
/// the last `n` samples is always one contiguous slice; the dot product runs
/// over plain slices with four partial sums, which the compiler vectorises
/// (SSE2/NEON baseline, no wider SIMD assumed).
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
            buf: vec![C32::new(0.0, 0.0); 2 * n],
            pos: 0,
            factor: factor.max(1),
            count: 0,
        }
    }

    pub fn process(&mut self, input: &[C32], out: &mut Vec<C32>) {
        let n = self.taps.len();
        for &x in input {
            self.buf[self.pos] = x;
            self.buf[self.pos + n] = x;
            self.pos += 1;
            if self.pos == n {
                self.pos = 0;
            }
            self.count += 1;
            if self.count == self.factor {
                self.count = 0;
                // Oldest sample sits at `pos`; taps are symmetric so direction doesn't matter.
                out.push(dot(&self.buf[self.pos..self.pos + n], &self.taps));
            }
        }
    }
}

/// `sum(x[i] * t[i])` with four partial sums per component.
#[inline]
fn dot(x: &[C32], t: &[f32]) -> C32 {
    let mut re = [0.0f32; 4];
    let mut im = [0.0f32; 4];
    let (xc, xr) = x.as_chunks::<4>();
    let (tc, tr) = t.as_chunks::<4>();
    for (xs, ts) in xc.iter().zip(tc) {
        for k in 0..4 {
            re[k] += xs[k].re * ts[k];
            im[k] += xs[k].im * ts[k];
        }
    }
    let mut acc = C32::new(re.iter().sum(), im.iter().sum());
    for (s, &k) in xr.iter().zip(tr) {
        acc += s * k;
    }
    acc
}

/// A cascade of decimators from `in_rate` down to `out_rate` (an integer ratio),
/// with the last stage doing the channel filtering.
#[derive(Debug, Clone)]
pub struct DecimationChain {
    stages: Vec<FirDecimator>,
    scratch: Vec<C32>,
    cur: Vec<C32>,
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
            cur: Vec::new(),
        }
    }

    /// Multiply-accumulates per input sample (complex sample x real tap = 2 MACs
    /// per tap per output), for the CPU budget in `docs/multichannel.md`.
    #[must_use]
    pub fn macs_per_input_sample(&self) -> f64 {
        let mut rate = 1.0;
        let mut macs = 0.0;
        for st in &self.stages {
            rate /= st.factor as f64;
            macs += 2.0 * st.taps.len() as f64 * rate;
        }
        macs
    }

    pub fn process(&mut self, input: &[C32], out: &mut Vec<C32>) {
        let Some((first, rest)) = self.stages.split_first_mut() else {
            out.extend_from_slice(input);
            return;
        };
        self.cur.clear();
        first.process(input, &mut self.cur);
        for st in rest {
            self.scratch.clear();
            st.process(&self.cur, &mut self.scratch);
            std::mem::swap(&mut self.cur, &mut self.scratch);
        }
        out.extend_from_slice(&self.cur);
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

    /// The phasor NCO matches `sin_cos` per sample over a long run (no drift), at
    /// the test bed's offsets and rate, and through every anchor boundary.
    #[test]
    fn phasor_nco_matches_exact_oscillator() {
        let rate = 2_400_000.0;
        for offset in [100_000.0, 200_000.0, -312_345.6, 18_750.0] {
            let mut m = Mixer::new(offset, rate);
            let n = 2_400_000; // one second, 585 anchors
            let mut x = vec![C32::new(1.0, 0.0); n];
            // Odd chunk sizes so anchors fall mid-chunk.
            for c in x.chunks_mut(10_007) {
                m.process(c);
            }
            let step = -std::f64::consts::TAU * offset / rate;
            let mut worst = 0.0f32;
            for (i, s) in x.iter().enumerate().step_by(997) {
                let (sin, cos) = (step * i as f64).sin_cos();
                worst = worst.max((s - C32::new(cos as f32, sin as f32)).norm());
            }
            assert!(worst < 1e-5, "offset {offset}: error {worst}");
            let mut y = Vec::new();
            Mixer::new(offset, rate).process_into(&vec![C32::new(0.5, 0.0); 9_000], &mut y);
            let (sin, cos) = (step * 8_999.0).sin_cos();
            assert!((y[8_999] - C32::new(0.5 * cos as f32, 0.5 * sin as f32)).norm() < 1e-6);
        }
    }

    #[test]
    fn chain_cost_matches_the_design_table() {
        // docs/multichannel.md section 3: 2.4 MS/s -> 5, 5, 2 with 41, 41, 63 taps.
        let c = DecimationChain::new(2_400_000, 48_000, 12_500);
        let macs = c.macs_per_input_sample() * 2_400_000.0;
        assert!((macs / 1e6 - 53.3).abs() < 0.5, "{macs}");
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
