//! Carrier frequency measurement for `rfwatch calibrate` (decision 32).
//!
//! The meter mixes the expected carrier to 0 Hz, brings the channel down to
//! [`ANALYSIS_RATE`] with the same [`DecimationChain`] the receivers use (so any
//! sample rate works, including the fractional ones), and keeps that baseband.
//! [`CarrierMeter::measure`] then works in two stages:
//!
//! 1. **Coarse:** an averaged power spectrum ([`COARSE_FFT`] points, Hann,
//!    11.7 Hz bins) over the whole capture. The strongest bin within
//!    `±search_hz` is the carrier; its power over the median bin in that window is
//!    the SNR. A parabola through the log power of the peak and its neighbours
//!    puts the carrier within about a hertz.
//! 2. **Fine:** the baseband is mixed by the coarse estimate, decimated to
//!    [`FINE_RATE`], and cut into [`SEGMENT_S`] segments. Each segment gets a
//!    zero-padded ([`FINE_FFT`] points, 0.06 Hz bins) Hann spectrum, and the peak
//!    within ±[`FINE_WINDOW_HZ`] of the coarse estimate, interpolated the same way,
//!    is that segment's carrier frequency. Segments whose own SNR is below the
//!    limit (a fade, a burst of interference) are dropped.
//!
//! The estimate is the median of the segment frequencies; their standard
//! deviation is the spread, and spread / √n the standard error. A clean carrier
//! at 30 dB SNR gives a spread of a few millihertz; an FM voice signal such as
//! NOAA weather radio still has its carrier line at the transmitter frequency
//! (the voice sidebands sit hundreds of hertz away), so it measures the same way.

use num_complex::Complex64;

use crate::filter::{DecimationChain, Mixer};
use crate::{C32, IqFormat};

/// Rate of the stored baseband (the receivers' channel rate).
pub const ANALYSIS_RATE: u32 = 48_000;
/// Rate of the fine (per-segment) analysis.
pub const FINE_RATE: u32 = 1_000;
/// Coarse FFT length at [`ANALYSIS_RATE`] (11.7 Hz bins).
pub const COARSE_FFT: usize = 4_096;
/// Length of one fine segment, seconds.
pub const SEGMENT_S: f64 = 1.0;
/// Zero-padded fine FFT length at [`FINE_RATE`] (0.061 Hz bins).
pub const FINE_FFT: usize = 16_384;
/// The fine peak is searched within ± this of the coarse estimate.
pub const FINE_WINDOW_HZ: f64 = 20.0;
/// Widest accepted `search_hz`: the channel filter must stay inside the
/// [`ANALYSIS_RATE`] band.
pub const MAX_SEARCH_HZ: f64 = 20_000.0;
/// A second line within this many dB of the peak makes the carrier ambiguous
/// (FM sidebands of a strongly modulated reference, or another signal).
pub const AMBIGUOUS_DB: f64 = 6.0;
/// Coarse bins either side of the peak that belong to it (Hann main lobe plus margin).
const COARSE_GUARD: usize = 3;
/// Baseband discarded at the start while the decimation filters fill.
const SKIP_S: f64 = 0.1;

/// What to measure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterConfig {
    pub sample_rate: u32,
    /// Where the reference carrier should be, relative to the tuner centre.
    pub offset_hz: f64,
    /// How far from `offset_hz` the carrier may be (dongle error plus reference error).
    pub search_hz: f64,
}

/// Collects the channel around the expected carrier at [`ANALYSIS_RATE`].
#[derive(Debug, Clone)]
pub struct CarrierMeter {
    cfg: MeterConfig,
    mixer: Mixer,
    chain: DecimationChain,
    iq: Vec<C32>,
    mixed: Vec<C32>,
    base: Vec<C32>,
}

/// One fine segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    /// Carrier frequency relative to the tuner centre.
    pub freq_hz: f64,
    /// Peak over the median of the segment's spectrum, dB.
    pub snr_db: f64,
    /// Passed the SNR limit and went into the estimate.
    pub used: bool,
}

/// The result of [`CarrierMeter::measure`]. Check it with [`Measurement::check`].
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// Measured carrier frequency relative to the tuner centre (median of the used segments).
    pub freq_hz: f64,
    /// Coarse estimate, relative to the tuner centre.
    pub coarse_hz: f64,
    /// Carrier over the median noise bin of the averaged spectrum (11.7 Hz bins), dB.
    pub snr_db: f64,
    /// The strongest other line in the search window: its frequency relative to the
    /// tuner centre and its level relative to the carrier (dB, ≤ 0).
    pub second: Option<(f64, f64)>,
    /// Standard deviation of the used segments' frequencies.
    pub spread_hz: f64,
    /// Largest minus smallest used segment frequency.
    pub range_hz: f64,
    /// `spread_hz / sqrt(used)`.
    pub stderr_hz: f64,
    pub segments: Vec<Segment>,
    /// Seconds of baseband analysed.
    pub seconds: f64,
}

/// Why a measurement can't be trusted.
#[derive(Debug, Clone, PartialEq)]
pub enum Reject {
    /// The averaged spectrum has no carrier above the limit.
    LowSnr { snr_db: f64, min_db: f64 },
    /// Fewer than three, or under half, of the segments saw the carrier.
    FewSegments { used: usize, total: usize },
    /// Another line within [`AMBIGUOUS_DB`] of the strongest one: which is the carrier?
    Ambiguous {
        peak_hz: f64,
        other_hz: f64,
        rel_db: f64,
    },
    /// The carrier moved more than the limit between segments.
    Unstable { spread_hz: f64, max_hz: f64 },
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LowSnr { snr_db, min_db } => write!(
                f,
                "no carrier: SNR {snr_db:.1} dB is below {min_db:.1} dB (wrong frequency, no signal, or --search-hz too small)"
            ),
            Self::Ambiguous {
                peak_hz,
                other_hz,
                rel_db,
            } => write!(
                f,
                "ambiguous: a second line {:.1} dB below the peak, {:.0} Hz away (heavy FM modulation or another signal); use an unmodulated reference or a smaller --search-hz",
                -rel_db,
                other_hz - peak_hz
            ),
            Self::FewSegments { used, total } => write!(
                f,
                "no steady carrier: only {used} of {total} one-second segments saw it"
            ),
            Self::Unstable { spread_hz, max_hz } => write!(
                f,
                "carrier not stable: segments spread {spread_hz:.2} Hz (limit {max_hz:.2} Hz)"
            ),
        }
    }
}

impl CarrierMeter {
    #[must_use]
    pub fn new(cfg: MeterConfig) -> Self {
        let search = cfg.search_hz.clamp(100.0, MAX_SEARCH_HZ);
        // Channel filter: the search window plus room for the filter skirt.
        let bw = (2.0 * search + 4_000.0).min(44_000.0) as u32;
        Self {
            cfg: MeterConfig {
                search_hz: search,
                ..cfg
            },
            mixer: Mixer::new(cfg.offset_hz, f64::from(cfg.sample_rate)),
            chain: DecimationChain::new(cfg.sample_rate, ANALYSIS_RATE, bw),
            iq: Vec::new(),
            mixed: Vec::new(),
            base: Vec::new(),
        }
    }

    #[must_use]
    pub fn config(&self) -> MeterConfig {
        self.cfg
    }

    /// Drop everything collected (a new stream started).
    pub fn reset(&mut self) {
        *self = Self::new(self.cfg);
    }

    /// Feed raw IQ bytes.
    pub fn push(&mut self, format: IqFormat, bytes: &[u8]) {
        let mut iq = std::mem::take(&mut self.iq);
        iq.clear();
        format.to_iq(bytes, &mut iq);
        self.push_iq(&iq);
        self.iq = iq;
    }

    /// Feed complex samples at `sample_rate`.
    pub fn push_iq(&mut self, iq: &[C32]) {
        self.mixer.process_into(iq, &mut self.mixed);
        self.chain.process(&self.mixed, &mut self.base);
    }

    /// Seconds of baseband collected so far.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        self.base.len() as f64 / f64::from(ANALYSIS_RATE)
    }

    /// Measure the carrier. `None` if there isn't one full segment of baseband
    /// (plus the filter start-up) yet. Segments below `min_snr_db` are not used.
    #[must_use]
    pub fn measure(&self, min_snr_db: f64) -> Option<Measurement> {
        let rate = f64::from(ANALYSIS_RATE);
        let skip = (SKIP_S * rate) as usize;
        let x = self.base.get(skip..)?;
        if x.len() < COARSE_FFT || (x.len() as f64) < (SEGMENT_S + 0.3) * rate {
            return None;
        }
        let x: Vec<Complex64> = x
            .iter()
            .map(|s| Complex64::new(f64::from(s.re), f64::from(s.im)))
            .collect();

        // Coarse: averaged spectrum.
        let mut power = vec![0.0f64; COARSE_FFT];
        let window = hann(COARSE_FFT);
        let mut buf = vec![Complex64::new(0.0, 0.0); COARSE_FFT];
        let (blocks, _) = x.as_chunks::<COARSE_FFT>();
        for block in blocks {
            for ((b, s), w) in buf.iter_mut().zip(block).zip(&window) {
                *b = s * w;
            }
            fft(&mut buf);
            for (p, b) in power.iter_mut().zip(&buf) {
                *p += b.norm_sqr();
            }
        }
        let search = self.cfg.search_hz;
        let pk = find_peak(&power, rate, search, COARSE_GUARD, |f| f.abs() <= search)?;
        let coarse = interp(&power, pk.k, rate);
        let snr_db = db(power[pk.k] / pk.floor);
        let second = pk.other.map(|j| {
            (
                self.cfg.offset_hz + bin_hz(j, COARSE_FFT, rate),
                db(power[j] / power[pk.k]),
            )
        });

        // Fine: mix the coarse estimate to 0 Hz, decimate, one spectrum per segment.
        let mut fine_in: Vec<C32> = x
            .iter()
            .map(|s| C32::new(s.re as f32, s.im as f32))
            .collect();
        Mixer::new(coarse, rate).process(&mut fine_in);
        let mut fine = Vec::new();
        DecimationChain::new(ANALYSIS_RATE, FINE_RATE, 800).process(&fine_in, &mut fine);
        let fine_rate = f64::from(FINE_RATE);
        let seg_len = (SEGMENT_S * fine_rate) as usize;
        let fine = fine.get((0.2 * fine_rate) as usize..).unwrap_or_default();
        let seg_window = hann(seg_len);
        let mut buf = vec![Complex64::new(0.0, 0.0); FINE_FFT];
        let mut segments = Vec::new();
        for seg in fine.chunks_exact(seg_len) {
            buf.fill(Complex64::new(0.0, 0.0));
            for ((b, s), w) in buf.iter_mut().zip(seg).zip(&seg_window) {
                *b = Complex64::new(f64::from(s.re), f64::from(s.im)) * w;
            }
            fft(&mut buf);
            let p: Vec<f64> = buf.iter().map(Complex64::norm_sqr).collect();
            // Zero padding spreads one line over FINE_FFT / seg_len bins; keep
            // the main lobe (±2 natural bins) out of the noise median.
            let guard = 2 * FINE_FFT / seg_len;
            // Noise: the passband outside the search window (the filter rolls off from 400 Hz).
            let Some(pk) = find_peak(&p, fine_rate, FINE_WINDOW_HZ, guard, |f| {
                f.abs() > FINE_WINDOW_HZ && f.abs() < 350.0
            }) else {
                continue;
            };
            let snr_db = db(p[pk.k] / pk.floor);
            segments.push(Segment {
                freq_hz: self.cfg.offset_hz + coarse + interp(&p, pk.k, fine_rate),
                snr_db,
                used: snr_db >= min_snr_db,
            });
        }
        let used: Vec<f64> = segments
            .iter()
            .filter(|s| s.used)
            .map(|s| s.freq_hz)
            .collect();
        let (freq_hz, spread_hz, range_hz) = if used.is_empty() {
            (self.cfg.offset_hz + coarse, 0.0, 0.0)
        } else {
            let mut sorted = used.clone();
            sorted.sort_by(f64::total_cmp);
            let n = sorted.len();
            let median = if n % 2 == 1 {
                sorted[n / 2]
            } else {
                f64::midpoint(sorted[n / 2 - 1], sorted[n / 2])
            };
            let mean = used.iter().sum::<f64>() / n as f64;
            let var = used.iter().map(|f| (f - mean).powi(2)).sum::<f64>() / n as f64;
            (median, var.sqrt(), sorted[n - 1] - sorted[0])
        };
        Some(Measurement {
            freq_hz,
            coarse_hz: self.cfg.offset_hz + coarse,
            snr_db,
            second,
            spread_hz,
            range_hz,
            stderr_hz: spread_hz / (used.len().max(1) as f64).sqrt(),
            segments,
            seconds: x.len() as f64 / rate,
        })
    }
}

impl Measurement {
    /// Segments that went into the estimate.
    #[must_use]
    pub fn used(&self) -> usize {
        self.segments.iter().filter(|s| s.used).count()
    }

    /// Accept or reject: SNR, enough segments, spread.
    pub fn check(&self, min_snr_db: f64, max_spread_hz: f64) -> Result<(), Reject> {
        if self.snr_db < min_snr_db {
            return Err(Reject::LowSnr {
                snr_db: self.snr_db,
                min_db: min_snr_db,
            });
        }
        if let Some((other_hz, rel_db)) = self.second.filter(|s| s.1 > -AMBIGUOUS_DB) {
            return Err(Reject::Ambiguous {
                peak_hz: self.coarse_hz,
                other_hz,
                rel_db,
            });
        }
        let (used, total) = (self.used(), self.segments.len());
        if used < 3 || 2 * used < total {
            return Err(Reject::FewSegments { used, total });
        }
        if self.spread_hz > max_spread_hz {
            return Err(Reject::Unstable {
                spread_hz: self.spread_hz,
                max_hz: max_spread_hz,
            });
        }
        Ok(())
    }
}

fn hann(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos())
        .collect()
}

/// Frequency of FFT bin `k` of `n` at `rate` (negative frequencies in the upper half).
fn bin_hz(k: usize, n: usize, rate: f64) -> f64 {
    let k = if k < n / 2 {
        k as f64
    } else {
        k as f64 - n as f64
    };
    k * rate / n as f64
}

/// The strongest bin of a power spectrum within `±window_hz` (`k`), the median
/// power of the bins in `noise` (the floor), and the strongest other local
/// maximum in the window more than `guard` bins from `k` (a second line).
struct Peak {
    k: usize,
    floor: f64,
    other: Option<usize>,
}

fn find_peak(
    p: &[f64],
    rate: f64,
    window_hz: f64,
    guard: usize,
    noise: impl Fn(f64) -> bool,
) -> Option<Peak> {
    let n = p.len();
    let inside: Vec<usize> = (0..n)
        .filter(|&k| bin_hz(k, n, rate).abs() <= window_hz)
        .collect();
    let &k = inside.iter().max_by(|&&a, &&b| p[a].total_cmp(&p[b]))?;
    let dist = |j: usize| {
        let d = (j as isize - k as isize).rem_euclid(n as isize) as usize;
        d.min(n - d)
    };
    let at = |j: isize| p[j.rem_euclid(n as isize) as usize];
    let other = inside
        .iter()
        .copied()
        .filter(|&j| dist(j) > guard && p[j] >= at(j as isize - 1) && p[j] >= at(j as isize + 1))
        .max_by(|&a, &b| p[a].total_cmp(&p[b]));
    let mut floor: Vec<f64> = (0..n)
        .filter(|&j| dist(j) > guard && noise(bin_hz(j, n, rate)))
        .map(|j| p[j])
        .collect();
    floor.sort_by(f64::total_cmp);
    let floor = floor
        .get(floor.len() / 2)
        .copied()
        .unwrap_or(0.0)
        .max(1e-300);
    Some(Peak { k, floor, other })
}

fn db(ratio: f64) -> f64 {
    10.0 * ratio.max(1e-300).log10()
}

/// Parabolic interpolation of bin `k` in log power.
fn interp(p: &[f64], k: usize, rate: f64) -> f64 {
    let n = p.len();
    let at = |j: isize| {
        p[(k as isize + j).rem_euclid(n as isize) as usize]
            .max(1e-300)
            .ln()
    };
    let (lo, mid, hi) = (at(-1), at(0), at(1));
    let den = lo - 2.0 * mid + hi;
    let delta = if den.abs() > 1e-12 {
        (0.5 * (lo - hi) / den).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    bin_hz(k, n, rate) + delta * rate / n as f64
}

/// In-place radix-2 FFT (forward, unscaled). `x.len()` must be a power of two.
fn fft(x: &mut [Complex64]) {
    let n = x.len();
    debug_assert!(n.is_power_of_two());
    let bits = n.trailing_zeros();
    for idx in 0..n {
        let rev = idx.reverse_bits() >> (usize::BITS - bits);
        if rev > idx {
            x.swap(idx, rev);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = Complex64::from_polar(1.0, -std::f64::consts::TAU / len as f64);
        for start in (0..n).step_by(len) {
            let mut twiddle = Complex64::new(1.0, 0.0);
            for idx in start..start + len / 2 {
                let top = x[idx];
                let bottom = x[idx + len / 2] * twiddle;
                x[idx] = top + bottom;
                x[idx + len / 2] = top - bottom;
                twiddle *= step;
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{Burst, MultiSynth, SynthChannel};

    /// A steady carrier `err_hz` away from `offset_hz`, through the real synthesizer.
    fn carrier(rate: u32, offset_hz: f64, err_hz: f64, seconds: f64, noise: f64) -> Vec<u8> {
        let s = MultiSynth {
            sample_rate: rate,
            total_s: seconds,
            noise,
            seed: 11,
            channels: vec![SynthChannel {
                offset_hz,
                bursts: vec![Burst {
                    start_s: 0.0,
                    dur_s: seconds + 1.0,
                    cw: None,
                    cfo_hz: err_hz,
                    amplitude: 0.3,
                    fsk4: None,
                }],
            }],
        };
        let mut out = Vec::new();
        s.render_as(IqFormat::Cf32, |b| out.extend_from_slice(b));
        out
    }

    fn meter(rate: u32, offset_hz: f64) -> CarrierMeter {
        CarrierMeter::new(MeterConfig {
            sample_rate: rate,
            offset_hz,
            search_hz: 10_000.0,
        })
    }

    fn feed(m: &mut CarrierMeter, format: IqFormat, bytes: &[u8]) {
        for c in bytes.chunks(32_768) {
            m.push(format, c);
        }
    }

    #[test]
    fn fft_finds_a_bin_tone() {
        let n = 64;
        let mut x: Vec<Complex64> = (0..n)
            .map(|i| Complex64::from_polar(1.0, std::f64::consts::TAU * 5.0 * i as f64 / n as f64))
            .collect();
        fft(&mut x);
        assert!((x[5].norm() - n as f64).abs() < 1e-9);
        assert!(x.iter().enumerate().all(|(k, v)| k == 5 || v.norm() < 1e-9));
        assert!((bin_hz(60, 64, 64.0) + 4.0).abs() < 1e-12);
    }

    #[test]
    fn measures_known_offset_at_several_rates() {
        // 960k and 2.4M are multiples of 48 kHz; 1.024M and 250k use the
        // fractional resampler (decision 29).
        for (rate, err) in [
            (960_000, -87.31),
            (1_024_000, 1_234.56),
            (250_000, -4_321.0),
            (2_400_000, 0.42),
        ] {
            let offset = if rate < 500_000 { 60_000.0 } else { 100_000.0 };
            let mut m = meter(rate, offset);
            feed(
                &mut m,
                IqFormat::Cf32,
                &carrier(rate, offset, err, 4.0, 0.1),
            );
            let r = m.measure(15.0).expect("enough data");
            r.check(15.0, 1.0).unwrap();
            let got = r.freq_hz - offset;
            assert!((got - err).abs() < 0.05, "{rate}: {got} vs {err}");
            assert!(r.spread_hz < 0.05, "{rate}: spread {}", r.spread_hz);
            assert!(r.snr_db > 30.0, "{rate}: snr {}", r.snr_db);
            assert_eq!(r.used(), r.segments.len());
            assert!(r.segments.len() >= 3);
        }
    }

    #[test]
    fn cu8_quantisation_and_weak_carrier_still_measure() {
        let rate = 1_200_000;
        let s = MultiSynth {
            sample_rate: rate,
            total_s: 4.0,
            noise: 0.3,
            seed: 3,
            channels: vec![SynthChannel {
                offset_hz: 100_000.0,
                bursts: vec![Burst {
                    start_s: 0.0,
                    dur_s: 5.0,
                    cw: None,
                    cfo_hz: -240.0,
                    amplitude: 0.02,
                    fsk4: None,
                }],
            }],
        };
        let mut bytes = Vec::new();
        s.render(|b| bytes.extend_from_slice(b));
        let mut m = meter(rate, 100_000.0);
        feed(&mut m, IqFormat::Cu8, &bytes);
        let r = m.measure(15.0).unwrap();
        r.check(15.0, 1.0).unwrap();
        assert!((r.freq_hz - 100_000.0 + 240.0).abs() < 0.2, "{r:?}");
    }

    /// A carrier FM-modulated by a 1 kHz tone at `dev_hz`, keyed on for the first
    /// `duty` of every 0.7 s (speech and pauses).
    fn fm_tone(rate: u32, offset: f64, err: f64, dev_hz: f64, duty: f64) -> Vec<C32> {
        let n = 4 * rate as usize;
        let mut phase = 0.0f64;
        (0..n)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                let on = (t / 0.7).fract() < duty;
                let dev = if on {
                    dev_hz * (std::f64::consts::TAU * 1_000.0 * t).sin()
                } else {
                    0.0
                };
                phase += std::f64::consts::TAU * (offset + err + dev) / f64::from(rate);
                C32::from_polar(0.3, phase as f32)
            })
            .collect()
    }

    #[test]
    fn fm_voice_like_reference_measures_its_carrier() {
        // NOAA-like: speech half the time. The carrier line stays at the
        // transmitter frequency; the sidebands sit 1 kHz away.
        let (rate, offset, err) = (960_000u32, 100_000.0, 61.7);
        let mut m = meter(rate, offset);
        for c in fm_tone(rate, offset, err, 1_000.0, 0.5).chunks(16_384) {
            m.push_iq(c);
        }
        let r = m.measure(15.0).unwrap();
        r.check(15.0, 1.0).unwrap();
        // Keying the tone on and off steps the carrier phase (as syllables do),
        // so a voice reference is good to a few tenths of a hertz, not millihertz.
        assert!((r.freq_hz - offset - err).abs() < 0.5, "{r:?}");
        let (other, rel) = r.second.unwrap();
        assert!(
            rel < -AMBIGUOUS_DB && (other - offset - err).abs() > 900.0,
            "{r:?}"
        );
    }

    #[test]
    fn rejects_a_reference_whose_sideband_rivals_the_carrier() {
        // β = 1.43, continuously: J0 = J1, so the carrier line and the first
        // sidebands are equally strong.
        let (rate, offset) = (960_000u32, 100_000.0);
        let mut m = meter(rate, offset);
        m.push_iq(&fm_tone(rate, offset, 0.0, 1_430.0, 1.0));
        let r = m.measure(15.0).unwrap();
        assert!(
            matches!(r.check(15.0, 1.0), Err(Reject::Ambiguous { .. })),
            "{r:?}"
        );
    }

    #[test]
    fn rejects_noise_only() {
        let rate = 960_000;
        let s = MultiSynth {
            sample_rate: rate,
            total_s: 3.0,
            noise: 0.2,
            seed: 5,
            channels: Vec::new(),
        };
        let mut bytes = Vec::new();
        s.render_as(IqFormat::Cf32, |b| bytes.extend_from_slice(b));
        let mut m = meter(rate, 100_000.0);
        feed(&mut m, IqFormat::Cf32, &bytes);
        let r = m.measure(15.0).unwrap();
        assert!(
            matches!(r.check(15.0, 1.0), Err(Reject::LowSnr { .. })),
            "{r:?}"
        );
    }

    #[test]
    fn rejects_a_drifting_carrier_and_reports_the_spread() {
        // 30 Hz/s chirp: a strong line in every segment, but not a steady one.
        let rate = 960_000u32;
        let offset = 100_000.0;
        let n = 5 * rate as usize;
        let mut phase = 0.0f64;
        let iq: Vec<C32> = (0..n)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                phase += std::f64::consts::TAU * (offset - 75.0 + 30.0 * t) / f64::from(rate);
                C32::from_polar(0.3, phase as f32)
            })
            .collect();
        let mut m = meter(rate, offset);
        m.push_iq(&iq);
        let r = m.measure(15.0).unwrap();
        let Err(Reject::Unstable { spread_hz, .. }) = r.check(15.0, 1.0) else {
            panic!("{r:?}")
        };
        assert!(spread_hz > 10.0, "{spread_hz}");
        assert!(r.range_hz > 30.0, "{}", r.range_hz);
    }

    #[test]
    fn rejects_a_carrier_that_is_mostly_off() {
        let rate = 960_000;
        let s = MultiSynth {
            sample_rate: rate,
            total_s: 6.0,
            noise: 0.1,
            seed: 9,
            channels: vec![SynthChannel {
                offset_hz: 100_000.0,
                bursts: vec![Burst {
                    start_s: 0.0,
                    dur_s: 1.6,
                    cw: None,
                    cfo_hz: 0.0,
                    amplitude: 0.3,
                    fsk4: None,
                }],
            }],
        };
        let mut bytes = Vec::new();
        s.render_as(IqFormat::Cf32, |b| bytes.extend_from_slice(b));
        let mut m = meter(rate, 100_000.0);
        feed(&mut m, IqFormat::Cf32, &bytes);
        let r = m.measure(15.0).unwrap();
        assert!(
            matches!(r.check(15.0, 1.0), Err(Reject::FewSegments { .. })),
            "{r:?}"
        );
    }

    #[test]
    fn too_little_data_is_none_and_reset_clears() {
        let mut m = meter(960_000, 100_000.0);
        m.push_iq(&vec![C32::new(0.1, 0.0); 480_000]);
        assert!(m.measure(15.0).is_none());
        assert!(m.seconds() > 0.4);
        m.reset();
        assert!(m.seconds() < 1e-9);
    }
}
