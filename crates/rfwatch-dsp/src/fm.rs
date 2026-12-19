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

/// Convert discriminator output (Hz) to s16 audio.
#[must_use]
pub fn hz_to_s16(hz: &[f32]) -> Vec<i16> {
    hz.iter()
        .map(|h| (h / AUDIO_FULL_SCALE_HZ * 32_767.0).clamp(-32_767.0, 32_767.0) as i16)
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
        let a = hz_to_s16(&[8_000.0, -16_000.0, 0.0]);
        assert_eq!(a, vec![32_767, -32_767, 0]);
    }
}
