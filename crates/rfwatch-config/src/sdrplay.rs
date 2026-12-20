//! SDRplay RSP gain model for `sdr.source = "soapy"` with `driver=sdrplay`
//! (`SoapySDRPlay3` over the closed SDRplay API 3.x; decision 36, #22).
//!
//! An RSP's gain is two *reductions*, not one dB number: `IFGR` (IF gain
//! reduction, 20-59 dB) and `RFGR` (the LNA state: 0 = no LNA reduction; how many
//! states there are, and what each one is worth, depends on the model and the
//! band). RFWatch always sends both, so the driver's AGC stays off; with no
//! `sdr.gains` it sends [`DEFAULT_IFGR`] / [`DEFAULT_RFGR`].
//!
//! The tables are section 5 ("Gain Reduction Tables") of the SDRplay API 3.15
//! specification; the element, antenna and setting names are `SoapySDRPlay3`'s
//! (`soapy-sdrplay3-0.5.3`, the tag `scripts/build-sdrplay-module.sh` builds).

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

/// The `SoapySDRPlay3` driver key (`driver=sdrplay` in `sdr.args`).
pub const DRIVER: &str = "sdrplay";

/// The only gain elements the module has.
pub const GAIN_ELEMENTS: [&str; 2] = ["IFGR", "RFGR"];

/// IF gain reduction the module accepts, in dB (normal minimum gain reduction).
pub const IFGR_DB: RangeInclusive<u8> = 20..=59;

/// Highest LNA state of any RSP on any band (RSPdx, 250-420 MHz). The device's
/// own limit for the band is checked when it opens ([`lna_states`]).
pub const RFGR_MAX: u8 = 27;

/// IF gain reduction sent when `sdr.gains` is empty: mid-range, leaving room
/// both ways before the ADC clips or the noise floor drops into the ADC's.
pub const DEFAULT_IFGR: u8 = 40;

/// LNA state sent when `sdr.gains` is empty. Valid on every band of every RSP
/// except the original RSP1 (states 0-3); on the RSPdx it is 12 dB at VHF
/// (60-250 MHz), 12 dB at 250-420 MHz and 16 dB at UHF (420-1000 MHz).
pub const DEFAULT_RFGR: u8 = 4;

/// RX port used when `sdr.antenna` is empty. RSPdx/RSPdx-R2 and RSP2: port A
/// (SMA, 1 kHz-2 GHz). The RSP1/1A/1B have one port and ignore the name.
pub const DEFAULT_ANTENNA: &str = "Antenna A";

/// Antenna names across the family (`SoapySDRPlay3`'s `listAntennas`).
pub const ANTENNAS: [&str; 8] = [
    "Antenna A",      // RSP2, RSPdx, RSPdx-R2
    "Antenna B",      // RSP2, RSPdx, RSPdx-R2
    "Antenna C",      // RSPdx, RSPdx-R2: below 200 MHz only
    "Hi-Z",           // RSP2: below 60 MHz only
    "RX",             // RSP1, RSP1A, RSP1B
    "Tuner 1 50 ohm", // RSPduo
    "Tuner 1 Hi-Z",   // RSPduo: below 60 MHz only
    "Tuner 2 50 ohm", // RSPduo
];

/// Highest centre frequency for a port, where the port has a limit.
#[must_use]
pub fn antenna_max_hz(antenna: &str) -> Option<u64> {
    match antenna {
        "Antenna C" => Some(200_000_000),
        "Hi-Z" | "Tuner 1 Hi-Z" => Some(60_000_000),
        _ => None,
    }
}

/// IF filter widths the API has (`sdrplay_api_Bw_MHzT`). Other values are
/// rounded down to one of these by the module.
pub const BANDWIDTHS_HZ: [u32; 8] = [
    200_000, 300_000, 600_000, 1_536_000, 5_000_000, 6_000_000, 7_000_000, 8_000_000,
];

/// Rates up to 2 MS/s are a fixed list (low IF or zero IF with decimation);
/// above that, any rate up to 10.66 MS/s (zero IF, no decimation).
pub const FIXED_RATES: [u32; 10] = [
    62_500, 96_000, 125_000, 192_000, 250_000, 384_000, 500_000, 768_000, 1_000_000, 2_000_000,
];

/// Continuous zero-IF rate range.
pub const RATE_RANGE: RangeInclusive<u32> = 2_000_000..=10_660_000;

/// Whether the module runs this rate exactly (anything else it rejects or rounds).
#[must_use]
pub fn rate_ok(rate: u32) -> bool {
    FIXED_RATES.contains(&rate) || RATE_RANGE.contains(&rate)
}

/// `"true"`/`"false"` settings (`writeSetting`); not every model has every one:
/// `biasT_ctrl` (not the RSP1), `rfnotch_ctrl` (FM broadcast notch, MW too on
/// the RSPdx), `dabnotch_ctrl` (`RSP1A`/`RSP1B`, `RSPduo`, RSPdx), `hdr_ctrl` (RSPdx,
/// below 2 MHz only), `extref_ctrl` (`RSP2`, `RSPduo`), `iqcorr_ctrl` (all, on by
/// default).
pub const BOOL_SETTINGS: [&str; 6] = [
    "biasT_ctrl",
    "dabnotch_ctrl",
    "extref_ctrl",
    "hdr_ctrl",
    "iqcorr_ctrl",
    "rfnotch_ctrl",
];

/// HDR mode (RSPdx) only exists below this frequency.
pub const HDR_MAX_HZ: u64 = 2_000_000;

/// Gains sent when `sdr.gains` is empty: both elements, so the AGC stays off.
#[must_use]
pub fn default_gains() -> BTreeMap<String, f32> {
    BTreeMap::from([
        ("IFGR".to_string(), f32::from(DEFAULT_IFGR)),
        ("RFGR".to_string(), f32::from(DEFAULT_RFGR)),
    ])
}

/// RSPdx / RSPdx-R2 LNA gain reduction in dB per LNA state: (upper band edge in
/// Hz, exclusive; table). API 3.15 section 5.
const RSPDX_LNA_GR: [(u64, &[u8]); 7] = [
    (
        12_000_000,
        &[
            0, 3, 6, 9, 12, 15, 24, 27, 30, 33, 36, 39, 42, 45, 48, 51, 54, 57, 60,
        ],
    ),
    (
        50_000_000,
        &[
            0, 3, 6, 9, 12, 15, 18, 24, 27, 30, 33, 36, 39, 42, 45, 48, 51, 54, 57, 60,
        ],
    ),
    (
        60_000_000,
        &[
            0, 3, 6, 9, 12, 20, 23, 26, 29, 32, 35, 38, 44, 47, 50, 53, 56, 59, 62, 65, 68, 71, 74,
            77, 80,
        ],
    ),
    (
        250_000_000,
        &[
            0, 3, 6, 9, 12, 15, 24, 27, 30, 33, 36, 39, 42, 45, 48, 51, 54, 57, 60, 63, 66, 69, 72,
            75, 78, 81, 84,
        ],
    ),
    (
        420_000_000,
        &[
            0, 3, 6, 9, 12, 15, 18, 24, 27, 30, 33, 36, 39, 42, 45, 48, 51, 54, 57, 60, 63, 66, 69,
            72, 75, 78, 81, 84,
        ],
    ),
    (
        1_000_000_000,
        &[
            0, 7, 10, 13, 16, 19, 22, 25, 31, 34, 37, 40, 43, 46, 49, 52, 55, 58, 61, 64, 67,
        ],
    ),
    (
        u64::MAX,
        &[
            0, 5, 8, 11, 14, 17, 20, 32, 35, 38, 41, 44, 47, 50, 53, 56, 59, 62, 65,
        ],
    ),
];

/// RSPdx HDR mode (below 2 MHz).
const RSPDX_LNA_GR_HDR: &[u8] = &[
    0, 3, 6, 9, 12, 15, 18, 21, 24, 25, 27, 30, 33, 36, 39, 42, 45, 48, 51, 54, 57, 60,
];

fn is_rspdx(hardware: &str) -> bool {
    matches!(hardware, "RSPdx" | "RSPdx-R2")
}

fn rspdx_table(freq_hz: u64, hdr: bool) -> &'static [u8] {
    if hdr && freq_hz < HDR_MAX_HZ {
        return RSPDX_LNA_GR_HDR;
    }
    RSPDX_LNA_GR
        .iter()
        .find(|(edge, _)| freq_hz < *edge)
        .map_or(&[][..], |(_, t)| *t)
}

/// Number of LNA states (valid `RFGR` is `0..n`) for the hardware key the
/// module reports (`RSP1`, `RSP1A`, `RSP1B`, `RSP2`, `RSPduo`, `RSPdx`,
/// `RSPdx-R2`) at `freq_hz` on `antenna`. `None` for an unknown model.
#[must_use]
pub fn lna_states(hardware: &str, freq_hz: u64, antenna: &str, hdr: bool) -> Option<u8> {
    let mhz = |m: u64| m * 1_000_000;
    let banded = |bands: &[(u64, u8)]| {
        bands
            .iter()
            .find(|(edge, _)| freq_hz < *edge)
            .map(|(_, n)| *n)
    };
    match hardware {
        "RSP1" => Some(4),
        "RSP1A" | "RSPduo" if antenna != "Tuner 1 Hi-Z" => {
            banded(&[(mhz(60), 7), (mhz(1000), 10), (u64::MAX, 9)])
        }
        "RSP1B" => banded(&[(mhz(50), 7), (mhz(1000), 10), (u64::MAX, 9)]),
        "RSP2" if antenna == "Hi-Z" => Some(5),
        "RSP2" => banded(&[(mhz(420), 9), (u64::MAX, 6)]),
        "RSPduo" => Some(5), // Tuner 1 Hi-Z
        h if is_rspdx(h) => Some(rspdx_table(freq_hz, hdr).len() as u8),
        _ => None,
    }
}

/// LNA gain reduction in dB of `state` on an RSPdx / RSPdx-R2 at `freq_hz`;
/// `None` for other models or a state the band doesn't have.
#[must_use]
pub fn rspdx_lna_gr_db(hardware: &str, freq_hz: u64, state: u8, hdr: bool) -> Option<u8> {
    if !is_rspdx(hardware) {
        return None;
    }
    rspdx_table(freq_hz, hdr).get(usize::from(state)).copied()
}

/// A gain value that must be a whole number in `range`.
#[must_use]
pub fn whole(v: f32, range: RangeInclusive<u8>) -> Option<u8> {
    (v.fract() == 0.0 && v >= f32::from(*range.start()) && v <= f32::from(*range.end()))
        .then_some(v as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rspdx_tables_match_the_api_state_counts() {
        // sdrplay_api_rspDx.h: RSPDX_NUM_LNA_STATES* constants.
        for (f, n) in [
            (1_000_000, 19),     // 0-12 MHz
            (14_000_000, 20),    // 12-50 MHz
            (55_000_000, 25),    // 50-60 MHz
            (145_230_000, 27),   // VHF and Band III
            (300_000_000, 28),   // 250-420 MHz
            (438_650_000, 21),   // 420 MHz band
            (1_296_000_000, 19), // L band
        ] {
            assert_eq!(lna_states("RSPdx", f, "Antenna A", false), Some(n), "{f}");
            assert_eq!(
                lna_states("RSPdx-R2", f, "Antenna B", false),
                Some(n),
                "{f}"
            );
        }
        assert_eq!(lna_states("RSPdx", 1_000_000, "Antenna A", true), Some(22));
        // HDR is ignored above 2 MHz.
        assert_eq!(
            lna_states("RSPdx", 145_230_000, "Antenna A", true),
            Some(27)
        );
        // The band maximum is the family maximum.
        assert_eq!(usize::from(RFGR_MAX) + 1, RSPDX_LNA_GR[4].1.len());
        for (_, t) in RSPDX_LNA_GR {
            assert!(t.windows(2).all(|w| w[0] < w[1]), "{t:?} rises");
        }
    }

    #[test]
    fn rspdx_lna_reduction_at_the_home_frequencies() {
        let gr = |f, s| rspdx_lna_gr_db("RSPdx", f, s, false);
        assert_eq!(gr(145_230_000, DEFAULT_RFGR), Some(12));
        assert_eq!(gr(438_650_000, DEFAULT_RFGR), Some(16));
        assert_eq!(gr(438_650_000, 20), Some(67));
        assert_eq!(gr(438_650_000, 21), None);
        assert_eq!(gr(145_230_000, 26), Some(84));
        assert_eq!(gr(145_230_000, 27), None);
        assert_eq!(rspdx_lna_gr_db("RSP1A", 438_650_000, 4, false), None);
    }

    #[test]
    fn other_models() {
        assert_eq!(lna_states("RSP1", 438_650_000, "RX", false), Some(4));
        assert_eq!(lna_states("RSP1A", 438_650_000, "RX", false), Some(10));
        assert_eq!(lna_states("RSP1A", 14_000_000, "RX", false), Some(7));
        assert_eq!(lna_states("RSP1B", 55_000_000, "RX", false), Some(10));
        assert_eq!(lna_states("RSP2", 145_230_000, "Antenna A", false), Some(9));
        assert_eq!(lna_states("RSP2", 438_650_000, "Antenna B", false), Some(6));
        assert_eq!(lna_states("RSP2", 7_000_000, "Hi-Z", false), Some(5));
        assert_eq!(
            lna_states("RSPduo", 438_650_000, "Tuner 1 50 ohm", false),
            Some(10)
        );
        assert_eq!(
            lna_states("RSPduo", 7_000_000, "Tuner 1 Hi-Z", false),
            Some(5)
        );
        assert_eq!(lna_states("UNKNOWN", 438_650_000, "", false), None);
        // The default LNA state is valid everywhere but on the RSP1.
        for hw in ["RSP1A", "RSP1B", "RSP2", "RSPduo", "RSPdx", "RSPdx-R2"] {
            for f in [145_230_000, 438_650_000] {
                assert!(
                    lna_states(hw, f, "Antenna A", false).unwrap() > DEFAULT_RFGR,
                    "{hw} {f}"
                );
            }
        }
    }

    #[test]
    fn rates_and_whole_values() {
        assert!(
            rate_ok(2_016_000) && rate_ok(2_000_000) && rate_ok(768_000) && rate_ok(10_660_000)
        );
        assert!(!rate_ok(960_000) && !rate_ok(1_920_000) && !rate_ok(10_752_000));
        assert_eq!(whole(40.0, IFGR_DB), Some(40));
        assert_eq!(whole(40.5, IFGR_DB), None);
        assert_eq!(whole(19.0, IFGR_DB), None);
        assert_eq!(whole(60.0, IFGR_DB), None);
        assert_eq!(whole(0.0, 0..=RFGR_MAX), Some(0));
        assert_eq!(whole(-1.0, 0..=RFGR_MAX), None);
    }
}
