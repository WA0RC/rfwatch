//! Device-independent IQ sample formats. Raw bytes from a source are tagged
//! with an [`IqFormat`] and converted to [`C32`] once, at the DSP edge.
//!
//! Scaling (full scale = 1.0 per component, so dBFS means the same on every device):
//!
//! | Format | Layout per sample | Scale | Clipped component |
//! |---|---|---|---|
//! | `cu8`  | u8 I, u8 Q (`rtl_sdr`) | (x - 127.5) / 127.5 | code 0 or 255 (the ADC rails) |
//! | `cs8`  | i8 I, i8 Q (`HackRF`) | x / 128 | code -128 or 127 |
//! | `cs16` | i16 LE I, Q | x / 32768 | \|x\| >= 32440 (99 % of full scale, -0.09 dBFS) |
//! | `cf32` | f32 LE I, Q | as is | \|x\| >= 1.0 (or not finite) |
//!
//! The cs16 threshold sits just below the top codes of left-justified 12-, 14-
//! and 16-bit converters (32752, 32764, 32767), so a 12-bit Pluto or a 14-bit
//! `SDRplay` delivering left-justified samples counts its rails. Clip counts are per
//! component, like `rfwatch_adc_clip_ratio` (clipped components / (2 x samples)).

use crate::C32;

/// cs16 components at or above this magnitude count as clipped.
pub const CS16_CLIP: u16 = 32_440;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IqFormat {
    /// Unsigned 8-bit interleaved (`rtl_sdr`, `rtl_tcp`).
    #[default]
    Cu8,
    /// Signed 8-bit interleaved.
    Cs8,
    /// Signed 16-bit little-endian interleaved.
    Cs16,
    /// 32-bit float little-endian interleaved.
    Cf32,
}

impl IqFormat {
    pub const ALL: [Self; 4] = [Self::Cu8, Self::Cs8, Self::Cs16, Self::Cf32];

    /// Bytes per complex sample (I and Q).
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Cu8 | Self::Cs8 => 2,
            Self::Cs16 => 4,
            Self::Cf32 => 8,
        }
    }

    /// Lower-case name, also the file extension.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cu8 => "cu8",
            Self::Cs8 => "cs8",
            Self::Cs16 => "cs16",
            Self::Cf32 => "cf32",
        }
    }

    /// Parse a name (case-insensitive): `cu8`, `cs8`, `cs16`, `cf32`.
    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.name().eq_ignore_ascii_case(s))
    }

    /// Infer from a path's extension (`.cu8`, `.cs8`, `.cs16`, `.cf32`).
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let (_, ext) = path.rsplit_once('.')?;
        Self::from_name(ext)
    }

    /// Convert whole samples in `bytes` to complex floats (full scale 1.0),
    /// appending to `out`. A trailing partial sample is ignored.
    pub fn to_iq(self, bytes: &[u8], out: &mut Vec<C32>) {
        out.reserve(bytes.len() / self.bytes_per_sample());
        match self {
            Self::Cu8 => out.extend(bytes.as_chunks::<2>().0.iter().map(|p| {
                C32::new(
                    (f32::from(p[0]) - 127.5) / 127.5,
                    (f32::from(p[1]) - 127.5) / 127.5,
                )
            })),
            Self::Cs8 => out.extend(bytes.as_chunks::<2>().0.iter().map(|p| {
                C32::new(
                    f32::from(p[0].cast_signed()) / 128.0,
                    f32::from(p[1].cast_signed()) / 128.0,
                )
            })),
            Self::Cs16 => out.extend(bytes.as_chunks::<4>().0.iter().map(|p| {
                C32::new(
                    f32::from(i16::from_le_bytes([p[0], p[1]])) / 32_768.0,
                    f32::from(i16::from_le_bytes([p[2], p[3]])) / 32_768.0,
                )
            })),
            Self::Cf32 => out.extend(bytes.as_chunks::<8>().0.iter().map(|p| {
                C32::new(
                    f32::from_le_bytes([p[0], p[1], p[2], p[3]]),
                    f32::from_le_bytes([p[4], p[5], p[6], p[7]]),
                )
            })),
        }
    }

    /// Number of clipped I/Q components among the whole samples in `bytes`
    /// (thresholds in the module docs).
    #[must_use]
    pub fn count_clipped(self, bytes: &[u8]) -> usize {
        let whole = bytes.len() / self.bytes_per_sample() * self.bytes_per_sample();
        let b = &bytes[..whole];
        match self {
            Self::Cu8 => b.iter().filter(|&&x| x == 0 || x == 255).count(),
            Self::Cs8 => b.iter().filter(|&&x| x == 0x80 || x == 0x7f).count(),
            Self::Cs16 => b
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|p| i16::from_le_bytes(**p).unsigned_abs() >= CS16_CLIP)
                .count(),
            Self::Cf32 => b
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| {
                    let v = f32::from_le_bytes(**p);
                    v.abs() >= 1.0 || v.is_nan()
                })
                .count(),
        }
    }

    /// Encode one component (full scale 1.0) the way a device would deliver it:
    /// integer formats round and saturate at their rails, cf32 passes through.
    pub fn encode(self, v: f64, out: &mut Vec<u8>) {
        match self {
            Self::Cu8 => out.push((v * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8),
            Self::Cs8 => out.push(((v * 128.0).round().clamp(-128.0, 127.0) as i8).cast_unsigned()),
            Self::Cs16 => out.extend_from_slice(
                &((v * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16).to_le_bytes(),
            ),
            Self::Cf32 => out.extend_from_slice(&(v as f32).to_le_bytes()),
        }
    }
}

impl std::fmt::Display for IqFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for IqFormat {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_name(s).ok_or_else(|| format!("'{s}' is not one of cu8, cs8, cs16, cf32"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(f: IqFormat, vals: &[f64]) -> Vec<u8> {
        let mut b = Vec::new();
        for &v in vals {
            f.encode(v, &mut b);
        }
        b
    }

    #[test]
    fn names_and_extensions() {
        for f in IqFormat::ALL {
            assert_eq!(IqFormat::from_name(f.name()), Some(f));
            assert_eq!(f.to_string().parse::<IqFormat>(), Ok(f));
        }
        assert_eq!(IqFormat::from_path("/x/rec.CS16"), Some(IqFormat::Cs16));
        assert_eq!(IqFormat::from_path("a.b/rec.cf32"), Some(IqFormat::Cf32));
        assert_eq!(IqFormat::from_path("rec.bin"), None);
        assert_eq!(IqFormat::from_path("rec"), None);
        assert!("cs12".parse::<IqFormat>().is_err());
    }

    #[test]
    fn cu8_conversion_and_clipping() {
        let mut iq = Vec::new();
        IqFormat::Cu8.to_iq(&[255, 0, 127, 128, 9], &mut iq);
        assert_eq!(iq.len(), 2);
        assert!((iq[0].re - 1.0).abs() < 1e-6 && (iq[0].im + 1.0).abs() < 1e-6);
        assert!(iq[1].re.abs() < 0.01 && iq[1].im.abs() < 0.01);
        assert_eq!(
            IqFormat::Cu8.count_clipped(&[0, 1, 254, 255, 128, 0]),
            2 + 1
        );
    }

    #[test]
    fn every_format_round_trips_and_clips_at_full_scale() {
        let vals = [0.0, 0.5, -0.5, 0.25, -0.98, 0.9, 1.4, -1.4];
        for f in IqFormat::ALL {
            let b = enc(f, &vals);
            assert_eq!(b.len(), vals.len() / 2 * f.bytes_per_sample(), "{f}");
            let mut iq = Vec::new();
            f.to_iq(&b, &mut iq);
            assert_eq!(iq.len(), 4);
            let tol = if matches!(f, IqFormat::Cu8 | IqFormat::Cs8) {
                0.01
            } else {
                1e-4
            };
            for (k, v) in vals[..6].iter().enumerate() {
                let c = iq[k / 2];
                let got = if k % 2 == 0 { c.re } else { c.im };
                assert!((f64::from(got) - v).abs() < tol, "{f} {k}: {got} vs {v}");
            }
            // Only the two overdriven components clip; 0.98 stays inside.
            assert_eq!(f.count_clipped(&b), 2, "{f}");
            // A trailing partial sample is ignored.
            let mut long = b.clone();
            long.push(0);
            assert_eq!(f.count_clipped(&long), 2, "{f}");
        }
    }

    #[test]
    fn rails_and_thresholds() {
        assert_eq!(IqFormat::Cs8.count_clipped(&[0x80, 0x7f, 0x81, 0x7e]), 2);
        let s16: Vec<u8> = [32_767i16, -32_768, 32_752, -32_440, 32_439, 0, 1, -1]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(IqFormat::Cs16.count_clipped(&s16), 4);
        let f32s: Vec<u8> = [1.0f32, -1.0, 0.999, f32::NAN]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(IqFormat::Cf32.count_clipped(&f32s), 3);
    }
}
