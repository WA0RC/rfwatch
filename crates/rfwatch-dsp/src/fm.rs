//! FM discriminator.

use crate::C32;

/// Quadrature discriminator: instantaneous frequency in Hz of each sample.
#[derive(Debug, Clone)]
pub struct Discriminator {
    prev: C32,
    scale: f32,
}

impl Discriminator {
    #[must_use]
    pub fn new(sample_rate: f32) -> Self {
        Self {
            prev: C32::new(1.0, 0.0),
            scale: sample_rate / std::f32::consts::TAU,
        }
    }

    pub fn process(&mut self, x: &[C32], out_hz: &mut Vec<f32>) {
        for &s in x {
            let d = s * self.prev.conj();
            out_hz.push(d.im.atan2(d.re) * self.scale);
            self.prev = s;
        }
    }
}

/// Full-scale deviation of the s16 audio handed to the decoder. DSD-neo
/// levels itself, so this only needs to keep 4FSK/GMSK peaks well inside s16.
pub const AUDIO_FULL_SCALE_HZ: f32 = 8_000.0;

/// Limit of the decoder audio, in Hz of deviation (-1.8 dBFS at
/// [`AUDIO_FULL_SCALE_HZ`]). Between carriers the discriminator sees noise,
/// which in a 12.5 kHz channel exceeds 8 kHz on 5-10 % of samples; clamped to
/// the s16 rail, DSD-neo counts each as clipped and warns `Input Level CLIP`
/// (at ≥ 0.1 % of a block at ±32767) or `HOT` (peak ≥ -1 dBFS). The limit
/// stays below both, so neither can fire, and above every digital voice
/// signal: DMR/YSF/M17 4FSK peak at 1.8-2.4 kHz plus CFO (real RF: 99.9 % of
/// in-carrier samples under 3.2 kHz on DMR, 4.0 kHz on YSF), D-Star GMSK
/// lower still. Decision 27.
pub const AUDIO_LIMIT_HZ: f32 = 6_500.0;

/// Convert discriminator output (Hz) to s16 audio, limited to ±[`AUDIO_LIMIT_HZ`].
#[must_use]
pub fn hz_to_s16(hz: &[f32]) -> Vec<i16> {
    hz.iter()
        .map(|h| (h.clamp(-AUDIO_LIMIT_HZ, AUDIO_LIMIT_HZ) / AUDIO_FULL_SCALE_HZ * 32_767.0) as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_frequency_offset() {
        let rate = 48_000.0_f32;
        let f = 1_234.0_f32;
        let x: Vec<C32> = (0..4_800)
            .map(|n| C32::from_polar(1.0, std::f32::consts::TAU * f * n as f32 / rate))
            .collect();
        let mut d = Discriminator::new(rate);
        let mut out = Vec::new();
        d.process(&x, &mut out);
        let mean = out[10..].iter().sum::<f32>() / (out.len() - 10) as f32;
        assert!((mean - f).abs() < 1.0, "{mean}");
        let a = hz_to_s16(&[4_000.0, -2_000.0, 0.0]);
        assert_eq!(a, vec![16_383, -8_191, 0]);
    }

    /// DSD-neo's input-level check: a sample is clipped at +32767 or -32768,
    /// a block CLIPs at 0.1 % of them, and is HOT at a peak of -1 dBFS.
    fn dsd_neo_would_warn(a: &[i16]) -> bool {
        let clipped = a
            .iter()
            .filter(|&&s| s == i16::MAX || s == i16::MIN)
            .count();
        let peak = a.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        clipped > 0 || f32::from(peak) / 32_768.0 >= 10f32.powf(-1.0 / 20.0)
    }

    /// Discriminator noise spans ±rate/2 (±24 kHz at 48 kHz); none of it may
    /// reach the rail or -1 dBFS, while in-band deviation stays linear.
    #[test]
    fn noise_never_clips_and_signal_is_untouched() {
        let noise: Vec<f32> = (0..=48_000).map(|i| i as f32 - 24_000.0).collect();
        let a = hz_to_s16(&noise);
        assert!(!dsd_neo_would_warn(&a));
        assert_eq!(a.iter().max(), Some(&26_623));
        assert_eq!(a.iter().min(), Some(&-26_623));
        assert_eq!(
            hz_to_s16(&[f32::INFINITY, f32::NEG_INFINITY]),
            vec![26_623, -26_623]
        );
        // 4FSK outer symbols plus a few hundred Hz of CFO: linear, no limiting.
        for h in [1_944.0_f32, -1_944.0 - 240.0, 2_400.0 + 300.0, -3_400.0] {
            let s = hz_to_s16(&[h])[0];
            let expect = (h / AUDIO_FULL_SCALE_HZ * 32_767.0) as i16;
            assert_eq!(s, expect, "{h}");
        }
    }
}
