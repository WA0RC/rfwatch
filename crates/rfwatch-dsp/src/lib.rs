//! Signal processing for one RFWatch channel.
//!
//! Pipeline (all on the CPU, no unsafe):
//!
//! ```text
//! cu8 IQ ─▶ clip count ─▶ mixer (channel to 0 Hz) ─▶ FIR decimators ─▶ 48 kHz complex channel
//!   ├─▶ power per 10 ms block ─▶ noise floor + carrier detector ─▶ carrier start/end events
//!   └─▶ FM discriminator ─▶ audio (s16, for the digital decoder)
//!                         ├─▶ CFO (mean deviation while a carrier is up)
//!                         └─▶ CW tone detector ─▶ Morse decoder ─▶ CW ID text
//! ```

pub mod carrier;
pub mod cw;
pub mod filter;
pub mod fm;
pub mod receiver;
pub mod synth;

pub use num_complex::Complex32 as C32;
pub use receiver::{Receiver, ReceiverConfig, RxEvent, RxOutput, RxStats};

/// Convert unsigned 8-bit interleaved IQ (`rtl_sdr` / `rtl_tcp` format) to complex floats in -1..1.
#[must_use]
pub fn cu8_to_iq(bytes: &[u8]) -> Vec<C32> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            C32::new(
                (f32::from(p[0]) - 127.5) / 127.5,
                (f32::from(p[1]) - 127.5) / 127.5,
            )
        })
        .collect()
}

/// Number of samples sitting at the ADC rails (0 or 255): the dongle is overloaded.
#[must_use]
pub fn count_clipped(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == 0 || b == 255).count()
}

/// Power in dBFS of a block of complex samples (full scale = 1.0 amplitude).
#[must_use]
pub fn power_dbfs(x: &[C32]) -> f32 {
    if x.is_empty() {
        return -200.0;
    }
    let p = x.iter().map(num_complex::Complex::norm_sqr).sum::<f32>() / x.len() as f32;
    10.0 * p.max(1e-20).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cu8_conversion_and_clipping() {
        let iq = cu8_to_iq(&[255, 0, 127, 128]);
        assert!((iq[0].re - 1.0).abs() < 1e-6 && (iq[0].im + 1.0).abs() < 1e-6);
        assert!(iq[1].re.abs() < 0.01 && iq[1].im.abs() < 0.01);
        assert_eq!(count_clipped(&[0, 1, 254, 255, 128]), 2);
    }

    #[test]
    fn power_of_unit_tone_is_zero_dbfs() {
        let x: Vec<C32> = (0..1000)
            .map(|n| C32::from_polar(1.0, n as f32 * 0.1))
            .collect();
        assert!(power_dbfs(&x).abs() < 0.01);
        assert!(power_dbfs(&[]) < -150.0);
    }
}
