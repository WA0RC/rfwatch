//! Signal processing for RFWatch channels (one or several per IQ stream).
//!
//! Pipeline (all on the CPU, no unsafe):
//!
//! ```text
//! IQ bytes (cu8/cs8/cs16/cf32, see `iq`) ─▶ clip count + to C32 ─▶ mixer (channel to 0 Hz) ─▶ FIR decimators [─▶ fractional resampler] ─▶ 48 kHz complex channel
//!   ├─▶ power per 10 ms block ─▶ noise floor + carrier detector ─▶ carrier start/end events
//!   └─▶ FM discriminator ─▶ audio (s16, for the digital decoder)
//!                         ├─▶ CFO (mean deviation while a carrier is up)
//!                         └─▶ CW tone detector ─▶ Morse decoder ─▶ CW ID text
//! ```
//!
//! The resampler only runs when the input rate isn't a multiple of 48 kHz
//! ([`filter::DecimationChain`]).
//!
//! With several channels ([`MultiReceiver`]) the conversion and clip count run
//! once per chunk and everything from the mixer on runs once per channel.

pub mod calibrate;
pub mod carrier;
pub mod cw;
pub mod filter;
pub mod fm;
pub mod iq;
pub mod receiver;
pub mod synth;

pub use iq::IqFormat;
pub use num_complex::Complex32 as C32;
pub use receiver::{MultiReceiver, Receiver, ReceiverConfig, RxEvent, RxOutput, RxStats};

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
    fn power_of_unit_tone_is_zero_dbfs() {
        let x: Vec<C32> = (0..1000)
            .map(|n| C32::from_polar(1.0, n as f32 * 0.1))
            .collect();
        assert!(power_dbfs(&x).abs() < 0.01);
        assert!(power_dbfs(&[]) < -150.0);
    }
}
