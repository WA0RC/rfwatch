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

/// Largest 5-smooth `m` (only factors 2, 3 and 5, so the 5/4/3/2 stages cover
/// it) with `in_rate / m >= out_rate`: the integer part of a fractional chain.
#[must_use]
pub fn fractional_factor(in_rate: u32, out_rate: u32) -> u32 {
    let smooth = |m: u32| {
        let mut x = m;
        for f in [2, 3, 5] {
            while x.is_multiple_of(f) {
                x /= f;
            }
        }
        x == 1
    };
    (1..=(in_rate / out_rate).max(1))
        .rev()
        .find(|&m| smooth(m))
        .unwrap_or(1)
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Fractional resampler for a channel that is already band-limited: polyphase
/// windowed-sinc (Blackman) with [`Resampler::PHASES`] phases and linear
/// interpolation between neighbouring phases (a first-order Farrow structure).
///
/// The input/output ratio is an exact rational `step_num / den` input samples per
/// output, so output time never drifts: output `n` sits exactly at input time
/// `n * step_num / den`. The filter is zero-phase around that instant (the delay
/// line starts with `taps / 2 - 1` zeros), so stream times stay aligned.
///
/// Design: -6 dB at the output Nyquist (24 kHz at 48 kHz out), flat to 12 kHz,
/// stopband from 36 kHz, where the first images of the channel start (at
/// `in_rate - 12 kHz` and up). Images, ripple and interpolation error together
/// stay below -70 dB (`resampler_reproduces_band_limited_tones`). The channel
/// filter ahead of it has already removed everything above about 11 kHz, so
/// nothing aliases.
#[derive(Debug, Clone)]
pub struct Resampler {
    taps: usize,
    /// `PHASES + 1` rows of `taps` coefficients (row `p` = delay `p / PHASES`).
    table: Vec<f32>,
    /// `table[p + 1] - table[p]`, for the linear interpolation.
    diff: Vec<f32>,
    coef: Vec<f32>,
    step_num: u64,
    den: u64,
    /// Fractional position of the next output, in `1 / den` input samples.
    frac: u64,
    /// Delay line; `idx` is the first sample of the next output's window.
    buf: Vec<C32>,
    idx: usize,
    out_per_in: f64,
}

impl Resampler {
    /// Phases in the table; between them the coefficients are interpolated.
    pub const PHASES: usize = 128;
    /// Passband edge that must stay flat (Hz).
    const PASS_HZ: f64 = 12_000.0;

    /// From `in_num / in_den` S/s (e.g. 2 048 000 / 40) to `out_rate` S/s.
    ///
    /// # Panics
    /// If the input rate is below `out_rate` (this only decimates).
    #[must_use]
    pub fn new(in_num: u64, in_den: u64, out_rate: u64) -> Self {
        let g = gcd(in_num, in_den * out_rate);
        let (step_num, den) = (in_num / g, in_den * out_rate / g);
        assert!(step_num >= den, "the resampler only decimates");
        let in_rate = in_num as f64 / in_den as f64;
        let out = out_rate as f64;
        // Blackman: transition about 5.5 / taps of the input rate, centred on
        // the output Nyquist: PASS_HZ to out - PASS_HZ (12 to 36 kHz at 48 kHz).
        let width = (out - 2.0 * Self::PASS_HZ) / in_rate;
        let mut taps = (5.5 / width).ceil() as usize;
        taps = (taps + taps % 2).max(8);
        let fc = 0.5 * out / in_rate;
        let half = taps as f64 / 2.0;
        let h = |x: f64| {
            if x.abs() >= half {
                return 0.0;
            }
            let sinc = if x == 0.0 {
                2.0 * fc
            } else {
                (std::f64::consts::TAU * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let w = 0.42
                + 0.5 * (std::f64::consts::TAU * x / taps as f64).cos()
                + 0.08 * (2.0 * std::f64::consts::TAU * x / taps as f64).cos();
            sinc * w
        };
        let mut table = Vec::with_capacity((Self::PHASES + 1) * taps);
        for p in 0..=Self::PHASES {
            let mu = p as f64 / Self::PHASES as f64;
            // Window sample k is input time floor(t) - (half - 1) + k.
            let row: Vec<f64> = (0..taps).map(|k| h(mu + half - 1.0 - k as f64)).collect();
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|&c| (c / sum) as f32));
        }
        let diff = (0..Self::PHASES * taps)
            .map(|i| table[i + taps] - table[i])
            .collect();
        Self {
            taps,
            table,
            diff,
            coef: vec![0.0; taps],
            step_num,
            den,
            frac: 0,
            buf: vec![C32::new(0.0, 0.0); taps / 2 - 1],
            idx: 0,
            out_per_in: out / in_rate,
        }
    }

    /// Filter length in input samples.
    #[must_use]
    pub fn taps(&self) -> usize {
        self.taps
    }

    /// Input samples per output sample, as an exact fraction.
    #[must_use]
    pub fn ratio(&self) -> (u64, u64) {
        (self.step_num, self.den)
    }

    /// Multiply-accumulates per resampler input sample: per output, `taps` real MACs for
    /// the coefficient interpolation and `2 * taps` for the complex dot product.
    #[must_use]
    pub fn macs_per_input_sample(&self) -> f64 {
        3.0 * self.taps as f64 * self.out_per_in
    }

    pub fn process(&mut self, input: &[C32], out: &mut Vec<C32>) {
        self.buf.extend_from_slice(input);
        let k = self.taps;
        let phases = Self::PHASES as u64;
        while self.idx + k <= self.buf.len() {
            let pos = self.frac * phases;
            let p = (pos / self.den) as usize;
            let a = ((pos % self.den) as f64 / self.den as f64) as f32;
            let row = &self.table[p * k..(p + 1) * k];
            let d = &self.diff[p * k..(p + 1) * k];
            for ((c, &r), &dd) in self.coef.iter_mut().zip(row).zip(d) {
                *c = r + a * dd;
            }
            out.push(dot(&self.buf[self.idx..self.idx + k], &self.coef));
            self.frac += self.step_num;
            self.idx += (self.frac / self.den) as usize;
            self.frac %= self.den;
        }
        let used = self.idx.min(self.buf.len());
        self.buf.drain(..used);
        self.idx -= used;
    }
}

/// A cascade of decimators from `in_rate` down to `out_rate`, with the last
/// stage doing the channel filtering.
///
/// If `in_rate` is a multiple of `out_rate` the chain is integer only (factors
/// 5/4/3/2, and any other prime left over), exactly as before the fractional
/// stage existed. Otherwise the integer stages decimate by
/// [`fractional_factor`] to the nearest rate at or above `out_rate`, and a
/// [`Resampler`] takes that down to `out_rate`.
#[derive(Debug, Clone)]
pub struct DecimationChain {
    stages: Vec<FirDecimator>,
    resampler: Option<Resampler>,
    scratch: Vec<C32>,
    cur: Vec<C32>,
}

impl DecimationChain {
    #[must_use]
    pub fn new(in_rate: u32, out_rate: u32, channel_bw_hz: u32) -> Self {
        let integer = in_rate.is_multiple_of(out_rate);
        let mut m = if integer {
            in_rate / out_rate
        } else {
            fractional_factor(in_rate, out_rate)
        };
        let resampler = (!integer)
            .then(|| Resampler::new(u64::from(in_rate), u64::from(m), u64::from(out_rate)));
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
        // Rates in f64: the integer path's rates are exact integers, so the
        // `as f32` below rounds them exactly as the old u32 code did.
        let mut rate = f64::from(in_rate);
        let last = factors.len().saturating_sub(1);
        let mut stages = Vec::new();
        for (i, f) in factors.iter().enumerate() {
            let out = rate / f64::from(*f);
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
            resampler,
            scratch: Vec::new(),
            cur: Vec::new(),
        }
    }

    /// Integer decimation factors, first stage first.
    #[must_use]
    pub fn factors(&self) -> Vec<usize> {
        self.stages.iter().map(|s| s.factor).collect()
    }

    /// The fractional stage, if `in_rate` is not a multiple of `out_rate`.
    #[must_use]
    pub fn resampler(&self) -> Option<&Resampler> {
        self.resampler.as_ref()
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
        // The resampler runs at the rate the integer stages leave (`rate` per input sample).
        macs + rate
            * self
                .resampler
                .as_ref()
                .map_or(0.0, Resampler::macs_per_input_sample)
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
        match &mut self.resampler {
            Some(r) => r.process(&self.cur, out),
            None => out.extend_from_slice(&self.cur),
        }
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
    fn fractional_factor_picks_the_nearest_smooth_rate() {
        for (rate, m) in [
            (2_048_000, 40), // 51.2 kHz
            (2_500_000, 50), // 50 kHz
            (3_000_000, 60),
            (6_000_000, 125), // a multiple of 48 kHz anyway
            (10_000_000, 200),
            (20_000_000, 405),
            (95_000, 1),
        ] {
            assert_eq!(fractional_factor(rate, 48_000), m, "{rate}");
        }
    }

    /// Multiples of 48 kHz keep the integer chain: same factors as before, no
    /// fractional stage (bit-exactness: `receiver::tests::integer_path_golden`).
    #[test]
    fn integer_rates_have_no_resampler() {
        for (rate, f) in [
            (240_000, vec![5]),
            (2_400_000, vec![5, 5, 2]),
            (2_304_000, vec![4, 4, 3]),
            (336_000, vec![7]),
            (48_000, vec![1]),
        ] {
            let c = DecimationChain::new(rate, 48_000, 12_500);
            assert!(c.resampler().is_none(), "{rate}");
            assert_eq!(c.factors(), f, "{rate}");
        }
        let c = DecimationChain::new(2_048_000, 48_000, 12_500);
        assert_eq!(c.factors(), vec![5, 4, 2]);
        assert_eq!(c.resampler().map(Resampler::ratio), Some((16, 15)));
    }

    /// Complex tones across the channel (DC to 10 kHz, both sides), resampled
    /// from each intermediate rate, against the exact tone values at the output
    /// instants: the error (interpolation, images, ripple) stays below -70 dB (measured
    /// -75 to -84 dB).
    #[test]
    fn resampler_reproduces_band_limited_tones() {
        let tones = [
            (0.0, 0.1),
            (1_000.0, 0.2),
            (-3_700.0, 0.2),
            (6_100.0, 0.2),
            (-9_500.0, 0.15),
            (10_000.0, 0.15),
        ];
        let x = |t: f64| {
            tones.iter().fold(C32::new(0.0, 0.0), |acc, &(f, a)| {
                let p = std::f64::consts::TAU * f * t;
                acc + C32::new((a * p.cos()) as f32, (a * p.sin()) as f32)
            })
        };
        // (input rate as num / den): 2.048 MS/s / 40, 2.5 MS/s / 50, 3 MS/s / 60 = 50 k, 95 kS/s / 1.
        for (num, den) in [
            (2_048_000u64, 40u64),
            (2_500_000, 50),
            (3_000_000, 60),
            (95_000, 1),
        ] {
            let fs = num as f64 / den as f64;
            let n_in = (fs * 0.5) as usize;
            let input: Vec<C32> = (0..n_in).map(|i| x(i as f64 / fs)).collect();
            let mut r = Resampler::new(num, den, 48_000);
            let mut out = Vec::new();
            for c in input.chunks(1_237) {
                r.process(c, &mut out);
            }
            let expect = (n_in as f64 * 48_000.0 / fs) as usize;
            assert!(
                out.len().abs_diff(expect) <= r.taps(),
                "{fs}: {} outputs",
                out.len()
            );
            let skip = r.taps();
            let (mut err, mut sig) = (0.0f64, 0.0f64);
            for (n, y) in out.iter().enumerate().skip(skip) {
                let want = x(n as f64 / 48_000.0);
                err += f64::from((y - want).norm_sqr());
                sig += f64::from(want.norm_sqr());
            }
            let db = 10.0 * (err / sig).log10();
            assert!(db < -70.0, "{fs} S/s: error {db:.1} dB ({} taps)", r.taps());
        }
    }

    /// Output instants are exact rationals: chunking doesn't change a single
    /// bit, and the count after a minute is exactly what the ratio says.
    #[test]
    fn resampler_is_chunk_independent_and_never_drifts() {
        let fs = 51_200;
        let input: Vec<C32> = (0..fs * 60)
            .map(|i| C32::new((i as f32 * 0.01).sin(), (i as f32 * 0.013).cos()))
            .collect();
        let run = |chunk: usize| {
            let mut r = Resampler::new(2_048_000, 40, 48_000);
            let mut out = Vec::new();
            for c in input.chunks(chunk) {
                r.process(c, &mut out);
            }
            (out, r.taps())
        };
        let (a, taps) = run(4_096);
        let (b, _) = run(997);
        assert_eq!(a, b);
        // Output n needs input up to floor(n * 16 / 15) + taps / 2.
        let last = (fs * 60 - taps / 2) * 15 / 16;
        assert!(a.len().abs_diff(last) <= 1, "{} vs {last}", a.len());
    }

    #[test]
    fn fractional_chains_give_48k() {
        for rate in [2_048_000u32, 2_500_000, 3_000_000, 10_000_000, 250_000] {
            let mut c = DecimationChain::new(rate, 48_000, 12_500);
            assert!(c.resampler().is_some());
            let mut out = Vec::new();
            for ch in vec![C32::new(1.0, 0.0); rate as usize / 5].chunks(65_536) {
                c.process(ch, &mut out);
            }
            assert!(
                out.len().abs_diff(9_600) <= 16,
                "rate {rate}: {}",
                out.len()
            );
            // Unity DC gain through every stage.
            let dc = out[out.len() - 1];
            assert!(
                (dc.re - 1.0).abs() < 1e-3 && dc.im.abs() < 1e-3,
                "rate {rate}: {dc}"
            );
        }
    }

    #[test]
    fn fractional_chain_passes_channel_and_rejects_neighbour() {
        let rate = 2_048_000;
        let n = 204_800;
        let mut chain = DecimationChain::new(rate, 48_000, 12_500);
        let mut out = Vec::new();
        chain.process(&tone(2_000.0, f64::from(rate), n), &mut out);
        assert!(out.len().abs_diff(4_800) <= 8, "{}", out.len());
        let inband = crate::power_dbfs(&out[500..]);
        assert!(inband.abs() < 1.0, "in-band {inband} dB");

        let mut chain = DecimationChain::new(rate, 48_000, 12_500);
        let mut out = Vec::new();
        chain.process(&tone(25_000.0, f64::from(rate), n), &mut out);
        let adjacent = crate::power_dbfs(&out[500..]);
        assert!(adjacent < -40.0, "adjacent channel only {adjacent} dB down");
    }

    /// The fractional stage costs a few % of the chain (docs/multichannel.md section 3).
    #[test]
    fn fractional_chain_cost() {
        for (rate, lo, hi) in [(2_048_000u32, 45.0, 52.0), (2_500_000, 52.0, 62.0)] {
            let c = DecimationChain::new(rate, 48_000, 12_500);
            let macs = c.macs_per_input_sample() * f64::from(rate) / 1e6;
            let r = c.resampler().expect("fractional");
            let m = f64::from(fractional_factor(rate, 48_000));
            let frac = r.macs_per_input_sample() * f64::from(rate) / m / 1e6;
            assert!((lo..hi).contains(&macs), "{rate}: {macs:.1} M MAC/s");
            assert!(frac < 2.0, "{rate}: resampler {frac:.2} M MAC/s");
        }
    }

    #[test]
    fn lowpass_has_unity_dc_gain() {
        let t = lowpass(31, 0.1);
        assert!((t.iter().sum::<f32>() - 1.0).abs() < 1e-5);
    }
}
