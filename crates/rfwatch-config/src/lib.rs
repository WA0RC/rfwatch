//! RFWatch configuration.
//!
//! One RFWatch instance owns one SDR and watches one or more fixed channels
//! inside its span (decision 17, `docs/multichannel.md`). `channel` is either a
//! single `[channel]` table (one channel, today's configs) or a `[[channel]]`
//! list; both normalise to [`Config::channels`]. The configuration comes from a
//! TOML file, and every scalar key can be overridden by an environment variable
//! named `RFWATCH_<SECTION>_<KEY>` (for example `RFWATCH_SDR_GAIN_DB=12.5` or
//! `RFWATCH_WEB_LISTEN=0.0.0.0:8090`). For a `[[channel]]` list, channel keys
//! are `RFWATCH_CHANNEL_<NAME>_<KEY>` (name upper-cased, `-` as `_`).
//! Environment values are parsed as TOML scalars (integer, float, boolean),
//! falling back to a string.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

mod groundtruth;
pub mod sdrplay;
pub use groundtruth::{
    DEFAULT_CA_FILE, FERROSPOT_STREAM_PATH, GroundTruth, GroundTruthSource, HttpUrl, parse_http_url,
};

/// Sample rate of the demodulated audio handed to the decoder (DSD-neo's default).
pub const AUDIO_RATE: u32 = 48_000;

/// Environment variable prefix for overrides.
pub const ENV_PREFIX: &str = "RFWATCH_";

/// Sections that may be overridden from the environment.
const SECTIONS: &[&str] = &[
    "station",
    "sdr",
    "channel",
    "id",
    "decoder",
    "export",
    "web",
    "groundtruth",
    "record",
];

/// Most channels per instance (CPU budget, `docs/multichannel.md` section 3).
pub const MAX_CHANNELS: usize = 8;
/// Above this many channels `check-config` warns about CPU.
pub const WARN_CHANNELS: usize = 5;
/// Usable share of the sample rate, each side of DC: `abs(offset) + bw/2 <= 0.375 fs`.
pub const USABLE_SPAN: f64 = 0.375;
/// Guard band between two channels' edges.
pub const GUARD_HZ: u64 = 12_500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub station: Station,
    pub sdr: Sdr,
    /// The channels, in config order. Written as one `[channel]` table or a
    /// `[[channel]]` list; always at least one after loading.
    #[serde(rename = "channel")]
    pub channels: Vec<Channel>,
    pub id: Id,
    pub decoder: Decoder,
    pub export: Export,
    pub web: Web,
    pub groundtruth: GroundTruth,
    /// Durable event log for `rfwatch analyze` (decision 39).
    pub record: Record,
    /// `true` when the file used the `[[channel]]` list shape: list configs get
    /// the channel-plan rules and `channel[i].` paths; a single `[channel]`
    /// table keeps the single-channel rules it always had.
    #[serde(skip)]
    pub channel_list: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            station: Station::default(),
            sdr: Sdr::default(),
            channels: vec![Channel::default()],
            id: Id::default(),
            decoder: Decoder::default(),
            export: Export::default(),
            web: Web::default(),
            groundtruth: GroundTruth::default(),
            record: Record::default(),
            channel_list: false,
        }
    }
}

/// What is being watched. `name` becomes the `station` label on every event and metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Station {
    pub name: String,
    /// Site label (e.g. `wa0rc`, `home`).
    pub site: String,
    /// The station's callsign, used to recognise its CW ID.
    pub callsign: String,
}

impl Default for Station {
    fn default() -> Self {
        Self {
            name: "station".into(),
            site: "default".into(),
            callsign: String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// An `rtl_tcp` server (the container runs one on loopback for the local dongle).
    RtlTcp,
    /// Replay an IQ capture (`.cu8` as written by `rtl_sdr`, or `.cs8`/`.cs16`/`.cf32`).
    File,
    /// Any SoapySDR device (`HackRF`, SDRplay, Airspy, ...) through the supervised
    /// `rfwatch-soapy-rx` helper, which only ever opens an RX stream (decision 24).
    Soapy,
}

/// What a source can do, checked at config time. The device itself is checked
/// again when it opens (`rtl_tcp` snaps the gain to the tuner; the Soapy helper
/// reports the rate, gain and format it actually runs).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceLimits {
    /// Shown in validation messages.
    pub hardware: &'static str,
    /// Accepted `sdr.sample_rate` ranges. Any rate in them works: multiples of
    /// [`AUDIO_RATE`] decimate by integers only, others add a fractional stage.
    pub sample_rates: &'static [std::ops::RangeInclusive<u32>],
    /// Accepted `channel.freq_hz`.
    pub freq_hz: std::ops::RangeInclusive<u64>,
    /// Accepted `sdr.gain_db`; `None` = the source has no gain.
    pub gain_db: Option<std::ops::RangeInclusive<f32>>,
}

/// Rates the DSP chain is sized for when the hardware imposes no tighter limit:
/// 48 kS/s up to 61.44 MS/s (PlutoSDR's maximum).
#[allow(clippy::single_range_in_vec_init)] // a list of ranges with one entry, not a Vec of numbers
const GENERIC_RATES: &[std::ops::RangeInclusive<u32>] = &[48_000..=61_440_000];

impl SourceKind {
    #[must_use]
    pub fn limits(self) -> SourceLimits {
        match self {
            Self::RtlTcp => SourceLimits {
                hardware: "RTL2832U",
                sample_rates: &[225_001..=300_000, 900_001..=3_200_000],
                freq_hz: 24_000_000..=1_766_000_000,
                gain_db: Some(GAIN_DB_RANGE),
            },
            // Captures from any SDR; the file carries no gain.
            Self::File => SourceLimits {
                hardware: "file replay",
                sample_rates: GENERIC_RATES,
                freq_hz: 1_000_000..=6_000_000_000,
                gain_db: None,
            },
            // A wide sanity range; the helper checks the device's own ranges when it opens.
            Self::Soapy => SourceLimits {
                hardware: "SoapySDR",
                sample_rates: GENERIC_RATES,
                freq_hz: 1_000_000..=6_000_000_000,
                gain_db: Some(-20.0..=100.0),
            },
        }
    }
}

/// Sample format of an IQ file (interleaved I/Q, little-endian for 16/32-bit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFormat {
    /// Unsigned 8-bit (`rtl_sdr`).
    Cu8,
    /// Signed 8-bit (`HackRF`).
    Cs8,
    /// Signed 16-bit little-endian.
    Cs16,
    /// 32-bit float little-endian.
    Cf32,
}

impl FileFormat {
    /// Infer from the file extension (`.cu8`, `.cs8`, `.cs16`, `.cf32`, any case).
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let (_, ext) = name.rsplit_once('.')?;
        match ext.to_ascii_lowercase().as_str() {
            "cu8" => Some(Self::Cu8),
            "cs8" => Some(Self::Cs8),
            "cs16" => Some(Self::Cs16),
            "cf32" => Some(Self::Cf32),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sdr {
    pub source: SourceKind,
    /// `host:port` of the `rtl_tcp` server.
    pub rtl_tcp: String,
    /// Start and supervise `rtl_tcp` for the local dongle (off for a remote `rtl_tcp`).
    pub run_rtl_tcp: bool,
    /// The `rtl_tcp` program.
    pub rtl_tcp_path: String,
    /// Dongle serial (set with `rtl_eeprom -s`) or index, passed to `rtl_tcp -d`.
    pub device: String,
    /// IQ file for `source = "file"`.
    pub file: String,
    /// Sample format of `file`; unset = inferred from its extension.
    pub file_format: Option<FileFormat>,
    /// Pace file replay at the real sample rate (otherwise as fast as possible).
    pub realtime: bool,
    /// Tuner centre frequency. Keep it 50-200 kHz away from the channel so the
    /// dongle's DC spike and LO leakage stay off the channel.
    pub center_hz: u64,
    /// Inside the source's ranges ([`SourceKind::limits`]). A multiple of 48 kHz
    /// keeps the DSP chain integer; any other rate adds a fractional resampler.
    pub sample_rate: u32,
    /// Fixed tuner gain in dB; `None` = tuner AGC (not recommended near transmitters).
    /// For `rtl_tcp`, checked against [`GAIN_DB_RANGE`] here; once `rtl_tcp` reports the
    /// tuner, it is snapped to the nearest step that tuner supports. For `soapy`, the
    /// overall gain (the driver distributes it), clamped to the device's range.
    pub gain_db: Option<f32>,
    /// Crystal correction in whole ppm, sent to the tuner (`rtl_tcp -P`, command
    /// 0x05; Soapy `--ppm`). `rfwatch calibrate` suggests it.
    pub ppm: i32,
    /// Sub-ppm remainder of the correction, applied in software (decision 33): each
    /// channel's mixer is moved by `-ppm_fine × freq_hz / 10⁶` Hz, so CFO, the
    /// channel filter and the decoder audio sit in the corrected frame. The total
    /// correction is `ppm + ppm_fine` (same sign as `ppm`); `calibrate` prints both.
    /// Within [`PPM_FINE_RANGE`]; 0 = off (the DSP chain is unchanged).
    pub ppm_fine: f64,
    /// Power the antenna port (bias tee, e.g. RTL-SDR Blog V3/V4) for an LNA or
    /// active antenna. Off unless set: `rtl_tcp -T` and command 0x0e are only
    /// sent when this is true. `rtl_tcp` only; for `soapy`, use the driver's setting
    /// in `settings` (e.g. `biastee` for rtlsdr, `bias_tx` for hackrf).
    pub bias_tee: bool,
    /// SoapySDR device string for `source = "soapy"`, e.g. `driver=hackrf,serial=...`
    /// or `driver=sdrplay`. Empty = the first device SoapySDR finds.
    pub args: String,
    /// SoapySDR RX antenna port (e.g. `Antenna B` on an RSPdx). Empty = driver
    /// default; for `driver=sdrplay`, [`sdrplay::DEFAULT_ANTENNA`].
    pub antenna: String,
    /// Per-element gains in dB for `soapy` (e.g. `{ LNA = 16, VGA = 20 }` on a
    /// `HackRF`). When set, `gain_db` is not sent. Element names are the driver's.
    /// For `driver=sdrplay`: `{ IFGR = <20..59 dB reduction>, RFGR = <LNA state> }`,
    /// both or neither (neither = [`sdrplay::default_gains`]); `gain_db` is never
    /// sent and the AGC stays off (decision 36).
    pub gains: BTreeMap<String, f32>,
    /// Analog bandwidth for `soapy`; 0 = driver default.
    pub bandwidth_hz: u32,
    /// IQ format the `soapy` helper streams; unset = the device's native format if
    /// RFWatch reads it, else cs16, else cf32.
    pub stream_format: Option<FileFormat>,
    /// Driver settings for `soapy` (`writeSetting`), e.g. `{ biastee = "true" }`.
    pub settings: BTreeMap<String, String>,
    /// The SoapySDR helper program.
    pub soapy_path: String,
}

/// Accepted `sdr.gain_db` range: covers every librtlsdr tuner table (FC0012/FC0013
/// reach -9.9 dB, E4000 -1 dB, R820T/R828D top out at 49.6 dB).
pub const GAIN_DB_RANGE: std::ops::RangeInclusive<f32> = -10.0..=50.0;

/// Accepted `sdr.ppm_fine`: the remainder after whole ppm (`calibrate` suggests
/// ±0.5), with room for a value kept across a re-rounded `sdr.ppm`. Bigger errors
/// belong in `sdr.ppm`, where the tuner corrects the sample clock too.
pub const PPM_FINE_RANGE: std::ops::RangeInclusive<f64> = -1.0..=1.0;

impl Sdr {
    /// The file's sample format: `file_format`, else the one its extension names.
    #[must_use]
    pub fn resolved_file_format(&self) -> Option<FileFormat> {
        self.file_format
            .or_else(|| FileFormat::from_path(&self.file))
    }

    /// The SoapySDR driver named in `args` (`driver=...`), if any.
    #[must_use]
    pub fn soapy_driver(&self) -> Option<&str> {
        self.args.split(',').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k.trim() == "driver").then(|| v.trim())
        })
    }

    /// `source = "soapy"` with `driver=sdrplay`: the SDRplay gain model applies.
    #[must_use]
    pub fn is_sdrplay(&self) -> bool {
        self.source == SourceKind::Soapy && self.soapy_driver() == Some(sdrplay::DRIVER)
    }

    /// The gain elements sent to the helper: `gains`, or for SDRplay with none
    /// set, [`sdrplay::default_gains`] (so the AGC stays off).
    #[must_use]
    pub fn effective_gains(&self) -> std::borrow::Cow<'_, BTreeMap<String, f32>> {
        if self.gains.is_empty() && self.is_sdrplay() {
            std::borrow::Cow::Owned(sdrplay::default_gains())
        } else {
            std::borrow::Cow::Borrowed(&self.gains)
        }
    }

    /// The antenna sent to the helper: `antenna`, or for SDRplay with none set,
    /// [`sdrplay::DEFAULT_ANTENNA`].
    #[must_use]
    pub fn effective_antenna(&self) -> &str {
        if self.antenna.is_empty() && self.is_sdrplay() {
            sdrplay::DEFAULT_ANTENNA
        } else {
            &self.antenna
        }
    }

    /// Whether `settings` turns the RSPdx HDR mode on.
    #[must_use]
    pub fn sdrplay_hdr(&self) -> bool {
        self.settings.get("hdr_ctrl").is_some_and(|v| v == "true")
    }

    /// `sdr.gains` for SDRplay: IFGR and RFGR only, both or neither, whole numbers.
    fn validate_sdrplay_gains(&self, bad: &mut impl FnMut(&str, String)) {
        use sdrplay::{GAIN_ELEMENTS, IFGR_DB, RFGR_MAX, whole};
        for k in self.gains.keys() {
            if !GAIN_ELEMENTS.contains(&k.as_str()) {
                bad(
                    "sdr.gains",
                    format!(
                        "'{k}' is not an SDRplay gain element; use IFGR (IF gain reduction, {}-{} dB) and RFGR (LNA state, 0 = most gain)",
                        IFGR_DB.start(),
                        IFGR_DB.end()
                    ),
                );
            }
        }
        if !self.gains.is_empty() && GAIN_ELEMENTS.iter().any(|e| !self.gains.contains_key(*e)) {
            bad(
                "sdr.gains",
                "set both IFGR and RFGR (or neither for the defaults); a missing one would stay at the driver's default (IFGR 50, LNA state 0 = full LNA gain)".into(),
            );
        }
        if let Some(&v) = self.gains.get("IFGR")
            && whole(v, IFGR_DB).is_none()
        {
            bad(
                "sdr.gains",
                format!(
                    "IFGR = {v}: a whole number of dB within {}..{} (gain reduction: higher = less gain)",
                    IFGR_DB.start(),
                    IFGR_DB.end()
                ),
            );
        }
        if let Some(&v) = self.gains.get("RFGR")
            && whole(v, 0..=RFGR_MAX).is_none()
        {
            bad(
                "sdr.gains",
                format!(
                    "RFGR = {v}: an LNA state, a whole number within 0..{RFGR_MAX} (the top state depends on the model and band; RSPdx: 0..26 at 60-250 MHz, 0..20 at 420-1000 MHz)"
                ),
            );
        }
    }

    /// Extra checks for `driver=sdrplay` (decision 36): the two gain-reduction
    /// elements, the module's rates, IF filters, ports and settings. The LNA state
    /// is checked against the model and band once the device reports its model.
    fn validate_sdrplay(&self, bad: &mut impl FnMut(&str, String)) {
        use sdrplay::BOOL_SETTINGS;
        self.validate_sdrplay_gains(bad);
        if !sdrplay::rate_ok(self.sample_rate) {
            bad(
                "sdr.sample_rate",
                format!(
                    "{} S/s is not an SDRplay rate: one of {:?} or {}-{} S/s (e.g. 2016000)",
                    self.sample_rate,
                    sdrplay::FIXED_RATES,
                    sdrplay::RATE_RANGE.start(),
                    sdrplay::RATE_RANGE.end()
                ),
            );
        }
        if self.bandwidth_hz != 0 {
            if !sdrplay::BANDWIDTHS_HZ.contains(&self.bandwidth_hz) {
                bad(
                    "sdr.bandwidth_hz",
                    format!(
                        "0 (from the rate) or an SDRplay IF filter: {:?}",
                        sdrplay::BANDWIDTHS_HZ
                    ),
                );
            } else if self.bandwidth_hz > self.sample_rate {
                bad(
                    "sdr.bandwidth_hz",
                    format!(
                        "{} Hz is wider than sdr.sample_rate {} S/s; the excess aliases into the band",
                        self.bandwidth_hz, self.sample_rate
                    ),
                );
            }
        }
        let antenna = self.effective_antenna();
        if !sdrplay::ANTENNAS.contains(&antenna) {
            bad(
                "sdr.antenna",
                format!(
                    "'{antenna}' is not an SDRplay port: one of {:?}",
                    sdrplay::ANTENNAS
                ),
            );
        } else if let Some(max) = sdrplay::antenna_max_hz(antenna)
            && self.center_hz > max
        {
            bad(
                "sdr.antenna",
                format!(
                    "'{antenna}' covers up to {} MHz only; use 'Antenna A' or 'Antenna B' at {} Hz",
                    max / 1_000_000,
                    self.center_hz
                ),
            );
        }
        if matches!(self.stream_format, Some(FileFormat::Cu8 | FileFormat::Cs8)) {
            bad(
                "sdr.stream_format",
                "SDRplay streams cs16 (native, 14-bit ADC) or cf32".into(),
            );
        }
        for (k, v) in &self.settings {
            if k == "agc_setpoint" {
                bad(
                    "sdr.settings",
                    "agc_setpoint: RFWatch keeps the SDRplay AGC off (it would move the gain under the clip and SNR readings); set sdr.gains IFGR/RFGR instead".into(),
                );
            } else if !BOOL_SETTINGS.contains(&k.as_str()) {
                bad(
                    "sdr.settings",
                    format!("'{k}' is not an SDRplay setting: one of {BOOL_SETTINGS:?}"),
                );
            } else if v != "true" && v != "false" {
                bad(
                    "sdr.settings",
                    format!("{k} = \"{v}\": \"true\" or \"false\""),
                );
            }
        }
        if self.sdrplay_hdr() && self.center_hz >= sdrplay::HDR_MAX_HZ {
            bad(
                "sdr.settings",
                "hdr_ctrl = \"true\": the RSPdx HDR mode only works below 2 MHz; leave it off at VHF/UHF".into(),
            );
        }
    }

    /// Checks for `source = "soapy"`. Device ranges (rate, gain, antenna names,
    /// gain elements) are checked by the helper when the device opens.
    fn validate_soapy(&self, bad: &mut impl FnMut(&str, String)) {
        let name_ok = |k: &str| {
            !k.is_empty()
                && k.len() <= 32
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
        };
        if self.soapy_path.is_empty() {
            bad(
                "sdr.soapy_path",
                "required when sdr.source = \"soapy\"".into(),
            );
        }
        if self.args.len() > 256 || self.args.chars().any(char::is_control) {
            bad(
                "sdr.args",
                "a SoapySDR device string (key=value,...), at most 256 characters".into(),
            );
        }
        if self.antenna.len() > 64 || self.antenna.chars().any(char::is_control) {
            bad(
                "sdr.antenna",
                "an antenna name, at most 64 characters".into(),
            );
        }
        if self.gains.len() > MAX_SOAPY_PAIRS {
            bad(
                "sdr.gains",
                format!("at most {MAX_SOAPY_PAIRS} gain elements"),
            );
        }
        for (k, v) in &self.gains {
            if !name_ok(k) {
                bad(
                    "sdr.gains",
                    format!("'{k}' is not a gain element name (letters, digits, '_', '-', '.')"),
                );
            }
            if !(-50.0..=150.0).contains(v) {
                bad("sdr.gains", format!("{k} = {v} is outside -50..150 dB"));
            }
        }
        if self.settings.len() > MAX_SOAPY_PAIRS {
            bad(
                "sdr.settings",
                format!("at most {MAX_SOAPY_PAIRS} settings"),
            );
        }
        for (k, v) in &self.settings {
            if !name_ok(k) || v.len() > 64 || v.chars().any(char::is_control) {
                bad(
                    "sdr.settings",
                    format!(
                        "'{k}': names use letters, digits, '_', '-', '.'; values at most 64 characters"
                    ),
                );
            }
        }
        if self.bandwidth_hz != 0 && !(10_000..=100_000_000).contains(&self.bandwidth_hz) {
            bad(
                "sdr.bandwidth_hz",
                "0 (driver default) or 10000-100000000".into(),
            );
        }
        if self.bias_tee {
            bad(
                "sdr.bias_tee",
                "rtl_tcp only; for soapy set the driver's setting in sdr.settings (e.g. biastee = \"true\" for rtlsdr, bias_tx = \"true\" for hackrf, biasT_ctrl = \"true\" for sdrplay)".into(),
            );
        }
        if self.is_sdrplay() {
            self.validate_sdrplay(bad);
        }
    }
}

/// Most `sdr.gains` / `sdr.settings` entries (the helper's limit).
pub const MAX_SOAPY_PAIRS: usize = 16;

impl Default for Sdr {
    fn default() -> Self {
        Self {
            source: SourceKind::RtlTcp,
            rtl_tcp: "127.0.0.1:1234".into(),
            run_rtl_tcp: true,
            rtl_tcp_path: "rtl_tcp".into(),
            device: "0".into(),
            file: String::new(),
            file_format: None,
            realtime: true,
            center_hz: 0,
            sample_rate: 960_000,
            gain_db: Some(10.0),
            ppm: 0,
            ppm_fine: 0.0,
            bias_tee: false,
            args: String::new(),
            antenna: String::new(),
            gains: BTreeMap::new(),
            bandwidth_hz: 0,
            stream_format: None,
            settings: BTreeMap::new(),
            soapy_path: "rfwatch-soapy-rx".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Dmr,
    Dstar,
    Ysf,
    M17,
    /// Let DSD-neo detect the mode.
    Auto,
    /// Analog FM: carrier and CW ID only, no digital decoder.
    Fm,
}

impl Mode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Dmr => "dmr",
            Mode::Dstar => "dstar",
            Mode::Ysf => "ysf",
            Mode::M17 => "m17",
            Mode::Auto => "auto",
            Mode::Fm => "fm",
        }
    }

    /// DSD-neo frame-type option for this mode, `None` for analog.
    #[must_use]
    pub fn dsd_neo_flag(self) -> Option<&'static str> {
        match self {
            Mode::Dmr => Some("-fs"),
            Mode::Dstar => Some("-fd"),
            Mode::Ysf => Some("-fy"),
            Mode::M17 => Some("-fz"),
            Mode::Auto => Some("-fa"),
            Mode::Fm => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Channel {
    /// The `channel` label on events and metrics, `[a-z0-9_-]{1,32}`, unique.
    /// Required in a `[[channel]]` list; a single `[channel]` defaults to `station.name`.
    pub name: String,
    pub freq_hz: u64,
    pub mode: Mode,
    /// CW match target for this channel; unset = `station.callsign`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callsign: Option<String>,
    /// Channel filter width.
    pub bandwidth_hz: u32,
    /// Carrier detection threshold above the learned noise floor.
    pub squelch_db: f32,
    /// A carrier must stay below the threshold this long before it counts as ended.
    pub hang_ms: u32,
    /// Run a DSD-neo child for this channel; unset = `decoder.enabled` for digital
    /// modes (`fm` never has one). `false` = CW/carrier only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoder: Option<bool>,
    /// UDP port this channel's audio goes to; unset = `decoder.pcm_port + index`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoder_pcm_port: Option<u16>,
    /// This channel's DSD-neo API port; unset = `decoder.api_port + index`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoder_api_port: Option<u16>,
    /// Per-channel `[id]` keys (`[channel.id]`); unset keys come from `[id]`.
    #[serde(skip_serializing_if = "IdOverride::is_empty")]
    pub id: IdOverride,
    /// `[channel.groundtruth]`: this channel's own ground-truth feed (a full
    /// `[groundtruth]` table). A single `[channel]` may instead use the top-level
    /// `[groundtruth]`; a `[[channel]]` list must use this (decision 30).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groundtruth: Option<GroundTruth>,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            name: String::new(),
            freq_hz: 0,
            mode: Mode::Auto,
            callsign: None,
            bandwidth_hz: 12_500,
            squelch_db: 10.0,
            hang_ms: 400,
            decoder: None,
            decoder_pcm_port: None,
            decoder_api_port: None,
            id: IdOverride::default(),
            groundtruth: None,
        }
    }
}

/// `[channel.id]`: any `[id]` key, for one channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct IdOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cw: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cw_pitch_hz: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_interval_s: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_samples: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grace_s: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beacon: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tx_without_id_s: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_gap_idle_s: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_gap_beacon: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_gap_unmatched_cw: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inband_id: Option<InbandId>,
}

impl IdOverride {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `base` with this override's keys applied.
    #[must_use]
    pub fn apply(&self, base: &Id) -> Id {
        Id {
            cw: self.cw.unwrap_or(base.cw),
            cw_pitch_hz: self.cw_pitch_hz.unwrap_or(base.cw_pitch_hz),
            expected_interval_s: self.expected_interval_s.unwrap_or(base.expected_interval_s),
            min_samples: self.min_samples.unwrap_or(base.min_samples),
            grace_s: self.grace_s.unwrap_or(base.grace_s),
            beacon: self.beacon.unwrap_or(base.beacon),
            max_tx_without_id_s: self.max_tx_without_id_s.unwrap_or(base.max_tx_without_id_s),
            id_gap_idle_s: self.id_gap_idle_s.unwrap_or(base.id_gap_idle_s),
            id_gap_beacon: self.id_gap_beacon.unwrap_or(base.id_gap_beacon),
            id_gap_unmatched_cw: self.id_gap_unmatched_cw.unwrap_or(base.id_gap_unmatched_cw),
            inband_id: self.inband_id.unwrap_or(base.inband_id),
        }
    }
}

/// `true` for a valid channel name / label value: `[a-z0-9_-]{1,32}`.
#[must_use]
pub fn channel_name_ok(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c))
}

/// One row of the channel plan (`check-config`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanRow {
    pub name: String,
    pub freq_hz: u64,
    pub mode: Mode,
    /// `freq_hz - sdr.center_hz`.
    pub offset_hz: i64,
    /// Room left to the usable span edge (`0.375 fs`), Hz; negative = outside.
    pub edge_margin_hz: i64,
    /// Distance to the nearest other channel, Hz.
    pub neighbour_hz: Option<u64>,
    /// `(pcm_port, api_port)` when the channel runs a decoder.
    pub ports: Option<(u16, u16)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
#[allow(clippy::struct_excessive_bools)] // independent TOML switches, not a state machine
pub struct Id {
    /// Detect and decode CW ID on the channel.
    pub cw: bool,
    /// CW tone pitch; 0 = find it automatically.
    pub cw_pitch_hz: u32,
    /// Known ID interval; 0 = learn it from observed IDs.
    pub expected_interval_s: u32,
    /// Gaps needed before the learner trusts its estimate.
    pub min_samples: u32,
    /// Lateness (beyond the learned tolerance) before an ID counts as overdue.
    pub grace_s: u32,
    /// On DMR channels, count short undecoded carriers (0.3-5 s) as roaming beacons.
    pub beacon: bool,
    /// Longest a transmission may end after the last ID while a communication goes on
    /// (Part 97.119(a): 10 minutes); 0 = no `id_gap` detection (decision 37).
    pub max_tx_without_id_s: u32,
    /// Seconds without a transmission that end a communication (and its `id_gap` clock).
    pub id_gap_idle_s: u32,
    /// Let a DMR roaming beacon reset the `id_gap` clock (off: a beacon carries a DMR ID, not the callsign).
    pub id_gap_beacon: bool,
    /// Let a plausible CW decode that doesn't match the callsign reset the `id_gap` clock.
    pub id_gap_unmatched_cw: bool,
    /// Count a decoded transmission whose header names the station's callsign as an
    /// ID of kind `inband` (decision 40). Off by default.
    pub inband_id: InbandId,
}

/// `id.inband_id`: which decoded identity fields count as the station's ID (decision 40).
///
/// Matching compares the base callsign (upper case, before a space, `/` or `-`:
/// `WA0RC  B` is `WA0RC`) with the channel's callsign. A DMR radio or repeater ID
/// is a number, not a callsign, and is never matched: it doesn't identify the
/// station under Part 97.119(b).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InbandId {
    /// Decoded headers don't count as IDs.
    #[default]
    Off,
    /// D-Star RPT1 or RPT2 names the station: a D-Star repeater's own callsign,
    /// in the header of every transmission it sends.
    DstarRpt,
    /// Any decoded identity text of the transmitting side names the station:
    /// D-Star RPT1/RPT2/MY, YSF/M17 source (and YSF uplink/downlink), DMR talker alias.
    Callsign,
}

impl InbandId {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::DstarRpt => "dstar_rpt",
            Self::Callsign => "callsign",
        }
    }

    /// The event fields this setting reads (`rf_end` / `call`).
    #[must_use]
    pub fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Off => &[],
            Self::DstarRpt => &["rpt1", "rpt2"],
            Self::Callsign => &["rpt1", "rpt2", "my", "src", "alias"],
        }
    }
}

/// The base callsign of a decoded identity field: upper case, before a space,
/// `/` or `-` (`WA0RC  B` → `WA0RC`, `K1ORY /ID52` → `K1ORY`).
#[must_use]
pub fn base_callsign(s: &str) -> String {
    s.trim()
        .split([' ', '/', '-'])
        .next()
        .unwrap_or("")
        .to_ascii_uppercase()
}

/// `max_tx_without_id_s`: 0 (off) or this range.
pub const MAX_TX_WITHOUT_ID_S: std::ops::RangeInclusive<u32> = 60..=3_600;
/// `id_gap_idle_s` range.
pub const ID_GAP_IDLE_S: std::ops::RangeInclusive<u32> = 60..=7_200;

impl Default for Id {
    fn default() -> Self {
        Self {
            cw: true,
            cw_pitch_hz: 0,
            expected_interval_s: 0,
            min_samples: 6,
            grace_s: 60,
            beacon: true,
            max_tx_without_id_s: 600,
            id_gap_idle_s: 600,
            id_gap_beacon: false,
            id_gap_unmatched_cw: false,
            inband_id: InbandId::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Decoder {
    /// Run DSD-neo for digital modes.
    pub enabled: bool,
    pub path: String,
    /// DSD-neo's NDJSON API port (loopback).
    pub api_port: u16,
    /// UDP port DSD-neo reads 48 kHz s16le discriminator audio from (loopback).
    pub pcm_port: u16,
    /// Extra DSD-neo arguments, appended as-is.
    pub extra_args: Vec<String>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            enabled: true,
            path: "dsd-neo".into(),
            api_port: 9911,
            pcm_port: 7355,
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Export {
    /// One JSON object per event on stdout (picked up by Alloy's Docker log source).
    pub stdout_json: bool,
    /// OTLP/HTTP base URL, e.g. `http://alloy:4318` (plain HTTP to a nearby collector). Empty = off.
    pub otlp_endpoint: String,
    /// Push metrics over OTLP (every `otlp_interval_s`). Off when a local
    /// Prometheus scrapes `/metrics` and the collector only takes logs.
    pub otlp_metrics: bool,
    /// How often metrics are pushed over OTLP.
    pub otlp_interval_s: u32,
    /// Event names sent as OTLP log records (an array, or a comma list such as
    /// `RFWATCH_EXPORT_OTLP_EVENTS=rf_end,cw_id,stats`). Empty = every event.
    /// stdout JSON, the API and SSE are not filtered (decision 35).
    #[serde(deserialize_with = "names_or_comma_list")]
    pub otlp_events: Vec<String>,
    /// Serve Prometheus text metrics on `/metrics`.
    pub prometheus: bool,
}

/// Every event name RFWatch emits (`docs/data-format.md`).
pub const EVENT_NAMES: &[&str] = &[
    "rf_start",
    "rf_end",
    "call",
    "cw_id",
    "id_overdue",
    "id_ok",
    "gt_missing",
    "gt_unexpected",
    "id_gap",
    "id_gap_end",
    "stats",
];

impl Export {
    /// Whether `event` goes out as an OTLP log record.
    #[must_use]
    pub fn otlp_exports(&self, event: &str) -> bool {
        self.otlp_events.is_empty() || self.otlp_events.iter().any(|e| e == event)
    }
}

/// A TOML array of strings, or one comma-separated string (env overrides are scalars).
fn names_or_comma_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Names {
        List(Vec<String>),
        Comma(String),
    }
    Ok(match Names::deserialize(d)? {
        Names::List(v) => v.into_iter().map(|s| s.trim().to_string()).collect(),
        Names::Comma(s) => s
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
    })
}

impl Default for Export {
    fn default() -> Self {
        Self {
            stdout_json: true,
            otlp_endpoint: String::new(),
            otlp_metrics: true,
            otlp_interval_s: 30,
            otlp_events: Vec::new(),
            prometheus: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Web {
    pub listen: String,
    /// Last-heard rows kept in memory.
    pub history: usize,
    /// Events kept in memory for `/api/v1/history` (ring buffer, by count).
    pub query_history: usize,
}

impl Default for Web {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8090".into(),
            history: 200,
            query_history: 20_000,
        }
    }
}

/// The durable event log (`[record]`, decision 39): daily NDJSON files of the
/// events plus periodic `stats` snapshots, read back by `rfwatch analyze`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Record {
    /// Write the log. Off by default: it needs a writable volume (`/data`).
    pub enabled: bool,
    /// Directory of the `events-YYYY-MM-DD.ndjson` files.
    pub dir: String,
    /// Days of files kept (today included).
    pub retention_days: u32,
    /// Cap on all files together, MB (10^6 bytes); the oldest go first.
    pub max_mb: u32,
    /// Seconds between `stats` snapshots in the log.
    pub stats_interval_s: u32,
    /// Seconds between batched writes (one write and one fsync each).
    pub flush_s: u32,
}

/// `record.retention_days` range.
pub const RECORD_RETENTION_DAYS: std::ops::RangeInclusive<u32> = 1..=400;
/// `record.max_mb` range.
pub const RECORD_MAX_MB: std::ops::RangeInclusive<u32> = 1..=100_000;
/// `record.stats_interval_s` range.
pub const RECORD_STATS_INTERVAL_S: std::ops::RangeInclusive<u32> = 30..=3_600;
/// `record.flush_s` range.
pub const RECORD_FLUSH_S: std::ops::RangeInclusive<u32> = 1..=900;

impl Default for Record {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: "/data/events".into(),
            retention_days: 60,
            max_mb: 500,
            stats_interval_s: 300,
            flush_s: 300,
        }
    }
}

impl Record {
    fn problems(&self) -> Vec<Problem> {
        let mut p = Vec::new();
        let mut bad = |path: &str, message: String| {
            p.push(Problem {
                path: format!("record.{path}"),
                message,
            });
        };
        if self.enabled && self.dir.trim().is_empty() {
            bad("dir", "must not be empty when record.enabled".into());
        }
        let ranges = [
            (
                "retention_days",
                self.retention_days,
                &RECORD_RETENTION_DAYS,
            ),
            ("max_mb", self.max_mb, &RECORD_MAX_MB),
            (
                "stats_interval_s",
                self.stats_interval_s,
                &RECORD_STATS_INTERVAL_S,
            ),
            ("flush_s", self.flush_s, &RECORD_FLUSH_S),
        ];
        for (key, v, r) in ranges {
            if !r.contains(&v) {
                bad(key, format!("must be {}-{}", r.start(), r.end()));
            }
        }
        p
    }
}

/// A configuration problem, addressed by its TOML path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("parsing config: {0}")]
    Parse(String),
    #[error("environment override {name}: {message}")]
    Env { name: String, message: String },
    #[error("invalid config:\n{}", .0.iter().map(|p| format!("  {p}")).collect::<Vec<_>>().join("\n"))]
    Invalid(Vec<Problem>),
}

impl Config {
    /// Load a TOML file (missing file = defaults), apply the process environment, validate.
    pub fn load(path: Option<&Path>) -> Result<Self, Error> {
        let text = match path {
            Some(p) => std::fs::read_to_string(p).map_err(|source| Error::Io {
                path: p.display().to_string(),
                source,
            })?,
            None => String::new(),
        };
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self::from_parts(&text, &env)
    }

    /// Parse `text`, apply overrides from `env`, validate.
    pub fn from_parts(text: &str, env: &BTreeMap<String, String>) -> Result<Self, Error> {
        let mut root: toml::Table = text
            .parse()
            .map_err(|e: toml::de::Error| Error::Parse(e.to_string()))?;
        apply_env(&mut root, env)?;
        // `[channel]` (one table) and `[[channel]]` (a list) both become a list.
        let channel_list = match root.remove("channel") {
            None => {
                root.insert(
                    "channel".into(),
                    toml::Value::Array(vec![toml::Table::new().into()]),
                );
                false
            }
            Some(t @ toml::Value::Table(_)) => {
                root.insert("channel".into(), toml::Value::Array(vec![t]));
                false
            }
            Some(toml::Value::Array(a)) => {
                if a.is_empty() {
                    return Err(Error::Parse(
                        "channel: the [[channel]] list is empty".into(),
                    ));
                }
                root.insert("channel".into(), toml::Value::Array(a));
                true
            }
            Some(_) => {
                return Err(Error::Parse(
                    "channel: must be a table or a list of tables".into(),
                ));
            }
        };
        let cfg: Config = toml::Value::Table(root)
            .try_into()
            .map_err(|e: toml::de::Error| Error::Parse(e.to_string()))?;
        let mut cfg = cfg;
        cfg.channel_list = channel_list;
        cfg.fill_defaults();
        let problems = cfg.validate();
        if problems.is_empty() {
            Ok(cfg)
        } else {
            Err(Error::Invalid(problems))
        }
    }

    /// The first channel (the only one in a single-channel config).
    #[must_use]
    pub fn channel(&self) -> &Channel {
        &self.channels[0]
    }

    /// TOML path prefix of channel `i`: `channel` for a single table, `channel[i]` in a list.
    #[must_use]
    pub fn channel_path(&self, i: usize) -> String {
        if self.channel_list {
            format!("channel[{i}]")
        } else {
            "channel".into()
        }
    }

    /// The `[id]` settings in force on channel `i` (`[id]` plus `[channel.id]`).
    #[must_use]
    pub fn channel_id(&self, i: usize) -> Id {
        self.channels[i].id.apply(&self.id)
    }

    /// `id.inband_id` in force on each channel: needs a callsign to match, the
    /// decoder, and for `dstar_rpt` a D-Star (or auto) channel. A problem is
    /// reported at the key that set it (`[channel.id]`, else `[id]`).
    fn validate_inband(&self, bad: &mut impl FnMut(&str, String)) {
        for i in 0..self.channels.len() {
            let v = self.channel_id(i).inband_id;
            if v == InbandId::Off {
                continue;
            }
            let path = if self.channels[i].id.inband_id.is_some() {
                format!("{}.id.inband_id", self.channel_path(i))
            } else {
                "id.inband_id".to_string()
            };
            let ch = &self.channels[i].name;
            if self.channel_callsign(i).is_empty() {
                bad(
                    &path,
                    format!(
                        "'{}' on channel '{ch}' needs station.callsign (or channel.callsign) to match",
                        v.as_str()
                    ),
                );
            }
            if !self.decoder_on(i) {
                bad(
                    &path,
                    format!(
                        "'{}' on channel '{ch}' needs the digital decoder (a digital mode, decoder enabled)",
                        v.as_str()
                    ),
                );
            }
            let mode = self.channels[i].mode;
            if v == InbandId::DstarRpt && !matches!(mode, Mode::Dstar | Mode::Auto) {
                bad(
                    &path,
                    format!(
                        "'dstar_rpt' on {} channel '{ch}': RPT1/RPT2 are D-Star fields; use 'callsign' or set it per channel",
                        mode.as_str()
                    ),
                );
            }
        }
    }

    /// CW match target of channel `i` (upper-case; empty = any plausible callsign).
    #[must_use]
    pub fn channel_callsign(&self, i: usize) -> String {
        self.channels[i]
            .callsign
            .as_deref()
            .unwrap_or(&self.station.callsign)
            .to_ascii_uppercase()
    }

    /// The ground-truth feed of channel `i`, if it has one: its own
    /// `[channel.groundtruth]`, or for a single `[channel]` the top-level
    /// `[groundtruth]`. A `[[channel]]` list never inherits the top-level table
    /// (validation rejects a source there), so reordering the list can't move a
    /// station's reports onto another channel.
    #[must_use]
    pub fn channel_groundtruth(&self, i: usize) -> Option<&GroundTruth> {
        let own = self.channels.get(i)?.groundtruth.as_ref();
        if let Some(g) = own.filter(|g| g.source != GroundTruthSource::None) {
            return Some(g);
        }
        (!self.channel_list && i == 0 && self.groundtruth.source != GroundTruthSource::None)
            .then_some(&self.groundtruth)
    }

    /// Channel `i` runs a DSD-neo child.
    #[must_use]
    pub fn decoder_on(&self, i: usize) -> bool {
        let c = &self.channels[i];
        c.mode.dsd_neo_flag().is_some() && c.decoder.unwrap_or(self.decoder.enabled)
    }

    /// `(pcm_port, api_port)` of channel `i`: its own, else `decoder.*_port + i`.
    /// `None` if the allocated port would overflow (a validation problem).
    #[must_use]
    pub fn decoder_ports(&self, i: usize) -> Option<(u16, u16)> {
        let c = &self.channels[i];
        let k = u16::try_from(i).ok()?;
        let pcm = match c.decoder_pcm_port {
            Some(p) => p,
            None => self.decoder.pcm_port.checked_add(k)?,
        };
        let api = match c.decoder_api_port {
            Some(p) => p,
            None => self.decoder.api_port.checked_add(k)?,
        };
        Some((pcm, api))
    }

    /// The software part of the frequency correction at `freq_hz` (decision 33):
    /// `-sdr.ppm_fine × freq_hz / 10⁶` Hz, added to the channel's mixer offset.
    /// A dongle `e` ppm fast, corrected by whole `sdr.ppm` in the tuner, hears a
    /// signal at `f` about `(e - ppm) × f / 10⁶` Hz low (sample-clock error
    /// included, to first order); `ppm_fine = e - ppm` moves the mixer there.
    #[must_use]
    pub fn fine_correction_hz(&self, freq_hz: u64) -> f64 {
        -self.sdr.ppm_fine * freq_hz as f64 / 1e6
    }

    /// Mixer offset for a channel at `freq_hz`: `freq_hz - sdr.center_hz`, plus
    /// [`Config::fine_correction_hz`] when `sdr.ppm_fine` is set. With
    /// `ppm_fine = 0` it is exactly the uncorrected offset (bit for bit).
    #[must_use]
    pub fn mixer_offset_hz(&self, freq_hz: u64) -> f64 {
        let nominal = freq_hz as f64 - self.sdr.center_hz as f64;
        if self.sdr.ppm_fine == 0.0 {
            nominal
        } else {
            nominal + self.fine_correction_hz(freq_hz)
        }
    }

    /// The correction in force: `sdr.ppm + sdr.ppm_fine`.
    #[must_use]
    pub fn ppm_total(&self) -> f64 {
        f64::from(self.sdr.ppm) + self.sdr.ppm_fine
    }

    /// The channel plan: offsets, edge margins, neighbours and ports.
    #[must_use]
    pub fn plan(&self) -> Vec<PlanRow> {
        let span = USABLE_SPAN * f64::from(self.sdr.sample_rate);
        self.channels
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let offset = c.freq_hz as i64 - self.sdr.center_hz as i64;
                let edge = span - (offset.unsigned_abs() as f64 + f64::from(c.bandwidth_hz) / 2.0);
                PlanRow {
                    name: c.name.clone(),
                    freq_hz: c.freq_hz,
                    mode: c.mode,
                    offset_hz: offset,
                    edge_margin_hz: edge.round() as i64,
                    neighbour_hz: self
                        .channels
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, o)| o.freq_hz.abs_diff(c.freq_hz))
                        .min(),
                    ports: self.decoder_on(i).then(|| self.decoder_ports(i)).flatten(),
                }
            })
            .collect()
    }

    /// Advice that doesn't stop the monitor: IQ-image pairs, many channels.
    #[must_use]
    pub fn warnings(&self) -> Vec<Problem> {
        let mut w = Vec::new();
        if self.channels.len() > WARN_CHANNELS {
            w.push(Problem {
                path: "channel".into(),
                message: format!(
                    "{} channels: above {WARN_CHANNELS} the DSP may need more than half a core (docs/multichannel.md section 3)",
                    self.channels.len()
                ),
            });
        }
        let off = |c: &Channel| c.freq_hz as i64 - self.sdr.center_hz as i64;
        for (i, a) in self.channels.iter().enumerate() {
            for (j, b) in self.channels.iter().enumerate().skip(i + 1) {
                let bw = i64::from(a.bandwidth_hz.max(b.bandwidth_hz));
                if (off(a) + off(b)).abs() < bw {
                    w.push(Problem {
                        path: format!("{}.freq_hz", self.channel_path(j)),
                        message: format!(
                            "sits on the IQ image of {} ({} Hz from the mirror of {} Hz); keep all channels on one side of DC",
                            a.name,
                            (off(a) + off(b)).abs(),
                            off(a)
                        ),
                    });
                }
            }
        }
        w
    }

    /// Derived defaults that depend on other keys.
    fn fill_defaults(&mut self) {
        let lowest = self
            .channels
            .iter()
            .map(|c| c.freq_hz)
            .filter(|f| *f != 0)
            .min();
        if self.sdr.center_hz == 0
            && let Some(f) = lowest
        {
            // Default: tune 100 kHz below the (lowest) channel, off the DC spike.
            self.sdr.center_hz = f.saturating_sub(100_000);
        }
        if !self.channel_list && self.channels[0].name.is_empty() {
            self.channels[0].name.clone_from(&self.station.name);
        }
    }

    /// Semantic checks; empty = valid.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one flat list of checks reads best
    pub fn validate(&self) -> Vec<Problem> {
        let mut p = Vec::new();
        let mut bad = |path: &str, message: String| {
            p.push(Problem {
                path: path.into(),
                message,
            });
        };

        if self.station.name.is_empty()
            || !self
                .station
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
        {
            bad(
                "station.name",
                "must be non-empty and use only letters, digits, space, '-', '_' or '.'".into(),
            );
        }
        if !self
            .station
            .site
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        {
            bad(
                "station.site",
                "use only letters, digits, '-', '_' or '.'".into(),
            );
        }
        if !self
            .station
            .callsign
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/')
        {
            bad(
                "station.callsign",
                "use only letters, digits and '/'".into(),
            );
        }

        let limits = self.sdr.source.limits();
        let rate = self.sdr.sample_rate;
        if !limits.sample_rates.iter().any(|r| r.contains(&rate)) {
            let ranges: Vec<String> = limits
                .sample_rates
                .iter()
                .map(|r| format!("{}-{}", r.start(), r.end()))
                .collect();
            bad(
                "sdr.sample_rate",
                format!(
                    "{rate} is outside the {} range(s) {}",
                    limits.hardware,
                    ranges.join(" and ")
                ),
            );
        }
        if let (Some(g), Some(range)) = (self.sdr.gain_db, &limits.gain_db)
            && !range.contains(&g)
        {
            bad(
                "sdr.gain_db",
                format!(
                    "{g} is outside {}..{} dB for {}",
                    range.start(),
                    range.end(),
                    limits.hardware
                ),
            );
        }
        if !(-200..=200).contains(&self.sdr.ppm) {
            bad("sdr.ppm", "must be within -200..200".into());
        }
        if !PPM_FINE_RANGE.contains(&self.sdr.ppm_fine) {
            bad(
                "sdr.ppm_fine",
                format!(
                    "must be within {}..{} (whole ppm go in sdr.ppm)",
                    PPM_FINE_RANGE.start(),
                    PPM_FINE_RANGE.end()
                ),
            );
        }
        match self.sdr.source {
            SourceKind::RtlTcp => {
                if self.sdr.rtl_tcp.parse::<SocketAddr>().is_err() {
                    bad(
                        "sdr.rtl_tcp",
                        format!("'{}' is not host:port with a numeric IP", self.sdr.rtl_tcp),
                    );
                }
                if self.sdr.device.is_empty()
                    || !self
                        .sdr
                        .device
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
                {
                    bad(
                        "sdr.device",
                        "dongle index or serial: letters, digits, '-' or '_'".into(),
                    );
                }
            }
            SourceKind::File => {
                if self.sdr.file.is_empty() {
                    bad("sdr.file", "required when sdr.source = \"file\"".into());
                } else if self.sdr.resolved_file_format().is_none() {
                    bad(
                        "sdr.file_format",
                        format!(
                            "cannot infer the IQ format of '{}' from its extension; name it .cu8, .cs8, .cs16 or .cf32, or set file_format",
                            self.sdr.file
                        ),
                    );
                }
            }
            SourceKind::Soapy => self.sdr.validate_soapy(&mut bad),
        }

        self.validate_channels(&limits, &mut bad);

        if self.id.cw_pitch_hz != 0 && !(300..=2_000).contains(&self.id.cw_pitch_hz) {
            bad("id.cw_pitch_hz", "0 (auto) or 300-2000 Hz".into());
        }
        if self.id.min_samples < 3 {
            bad("id.min_samples", "at least 3".into());
        }
        id_gap_checks(
            "id",
            Some(self.id.max_tx_without_id_s),
            Some(self.id.id_gap_idle_s),
            &mut bad,
        );
        self.validate_inband(&mut bad);

        if self.decoder.enabled && self.decoder.path.is_empty() {
            bad(
                "decoder.path",
                "required when the decoder is enabled".into(),
            );
        }
        if self.decoder.api_port == 0
            || self.decoder.pcm_port == 0
            || self.decoder.api_port == self.decoder.pcm_port
        {
            bad(
                "decoder",
                "api_port and pcm_port must be set and different".into(),
            );
        }
        self.validate_ports(&mut bad);

        let ep = &self.export.otlp_endpoint;
        if !ep.is_empty() && !ep.starts_with("http://") {
            bad(
                "export.otlp_endpoint",
                "must start with http:// (plain OTLP/HTTP to a local collector; TLS is not supported yet)".into(),
            );
        }
        if !(5..=3_600).contains(&self.export.otlp_interval_s) {
            bad("export.otlp_interval_s", "must be 5-3600".into());
        }
        for e in &self.export.otlp_events {
            if !EVENT_NAMES.contains(&e.as_str()) {
                bad(
                    "export.otlp_events",
                    format!("unknown event '{e}' (events: {})", EVENT_NAMES.join(", ")),
                );
            }
        }
        if self.web.listen.parse::<SocketAddr>().is_err() {
            bad(
                "web.listen",
                format!("'{}' is not ip:port", self.web.listen),
            );
        }
        if !(10..=10_000).contains(&self.web.history) {
            bad("web.history", "must be 10-10000".into());
        }
        if !(100..=200_000).contains(&self.web.query_history) {
            bad("web.query_history", "must be 100-200000".into());
        }
        p.extend(self.groundtruth.problems());
        p.extend(self.groundtruth_channel_problems());
        p.extend(self.record.problems());
        p
    }

    /// `[channel.groundtruth]` tables and where the top-level `[groundtruth]` may be used.
    fn groundtruth_channel_problems(&self) -> Vec<Problem> {
        let mut p = Vec::new();
        let top_on = self.groundtruth.source != GroundTruthSource::None;
        if self.channel_list && top_on {
            p.push(Problem {
                path: "groundtruth.source".into(),
                message: "with a [[channel]] list, set ground truth per channel in [channel.groundtruth] \
                          (one station's reports describe one channel)"
                    .into(),
            });
        }
        for (i, c) in self.channels.iter().enumerate() {
            let Some(g) = &c.groundtruth else { continue };
            let path = format!("{}.groundtruth", self.channel_path(i));
            p.extend(g.problems_at(&path));
            if !self.channel_list && top_on && g.source != GroundTruthSource::None {
                p.push(Problem {
                    path: format!("{path}.source"),
                    message: "set either [groundtruth] or [channel.groundtruth], not both".into(),
                });
            }
        }
        p
    }

    /// Per-channel keys and, for a `[[channel]]` list, the channel plan
    /// (`docs/multichannel.md` section 2).
    #[allow(clippy::too_many_lines)] // one flat list of checks reads best
    fn validate_channels(&self, limits: &SourceLimits, bad: &mut impl FnMut(&str, String)) {
        let rate = self.sdr.sample_rate;
        if self.channels.len() > MAX_CHANNELS {
            bad(
                "channel",
                format!(
                    "{} channels; at most {MAX_CHANNELS} per instance",
                    self.channels.len()
                ),
            );
        }
        for (i, c) in self.channels.iter().enumerate() {
            let p = self.channel_path(i);
            let f = c.freq_hz;
            // A single table keeps its name from station.name, which has its own rule.
            let defaulted = !self.channel_list && c.name == self.station.name;
            if !defaulted && !channel_name_ok(&c.name) {
                bad(
                    &format!("{p}.name"),
                    if c.name.is_empty() {
                        "required in a [[channel]] list ([a-z0-9_-], 1-32 characters)".into()
                    } else {
                        format!(
                            "'{}' must be 1-32 characters of a-z, 0-9, '_' or '-'",
                            c.name
                        )
                    },
                );
            }
            if let Some(cs) = &c.callsign
                && !cs.chars().all(|c| c.is_ascii_alphanumeric() || c == '/')
            {
                bad(
                    &format!("{p}.callsign"),
                    "use only letters, digits and '/'".into(),
                );
            }
            if !limits.freq_hz.contains(&f) {
                bad(
                    &format!("{p}.freq_hz"),
                    format!(
                        "{f} is outside the {} range {}-{} MHz (or not set)",
                        limits.hardware,
                        limits.freq_hz.start() / 1_000_000,
                        limits.freq_hz.end() / 1_000_000
                    ),
                );
            } else if self.channel_list {
                let offset = f.abs_diff(self.sdr.center_hz);
                let half_bw = u64::from(c.bandwidth_hz) / 2;
                let span = (USABLE_SPAN * f64::from(rate)) as u64;
                if offset + half_bw > span {
                    bad(
                        &format!("{p}.freq_hz"),
                        format!(
                            "{offset} Hz from sdr.center_hz; at {rate} S/s keep offset + bandwidth/2 within {span} Hz (0.375 x sample rate)"
                        ),
                    );
                }
                if offset.saturating_sub(half_bw) < u64::from(c.bandwidth_hz) {
                    bad(
                        &format!("{p}.freq_hz"),
                        format!(
                            "{offset} Hz from sdr.center_hz is too close to the DC spike; keep it at least {} Hz away",
                            half_bw + u64::from(c.bandwidth_hz)
                        ),
                    );
                }
            } else {
                // One [channel] table: the single-channel rule it always had.
                let offset = f.abs_diff(self.sdr.center_hz);
                let usable = (u64::from(rate) / 2).saturating_sub(u64::from(c.bandwidth_hz));
                if offset > usable {
                    bad(
                        "sdr.center_hz",
                        format!(
                            "channel is {offset} Hz from the centre; at {rate} S/s keep it within {usable} Hz"
                        ),
                    );
                }
            }
            if !(6_250..=25_000).contains(&c.bandwidth_hz) {
                bad(&format!("{p}.bandwidth_hz"), "must be 6250-25000".into());
            }
            if !(3.0..=40.0).contains(&c.squelch_db) {
                bad(&format!("{p}.squelch_db"), "must be 3-40 dB".into());
            }
            if !(50..=5_000).contains(&c.hang_ms) {
                bad(&format!("{p}.hang_ms"), "must be 50-5000 ms".into());
            }
            // [id] is checked under its own path; [channel.id] keys under the channel's.
            if let Some(h) = c.id.cw_pitch_hz
                && h != 0
                && !(300..=2_000).contains(&h)
            {
                bad(
                    &format!("{p}.id.cw_pitch_hz"),
                    "0 (auto) or 300-2000 Hz".into(),
                );
            }
            if c.id.min_samples.is_some_and(|n| n < 3) {
                bad(&format!("{p}.id.min_samples"), "at least 3".into());
            }
            id_gap_checks(
                &format!("{p}.id"),
                c.id.max_tx_without_id_s,
                c.id.id_gap_idle_s,
                bad,
            );
            for (j, o) in self.channels.iter().enumerate().take(i) {
                if !c.name.is_empty() && o.name == c.name {
                    bad(
                        &format!("{p}.name"),
                        format!("'{}' is already used by {}", c.name, self.channel_path(j)),
                    );
                }
                if o.freq_hz == f {
                    bad(
                        &format!("{p}.freq_hz"),
                        format!("{f} is already used by {}", self.channel_path(j)),
                    );
                } else {
                    let need =
                        u64::from(o.bandwidth_hz).midpoint(u64::from(c.bandwidth_hz)) + GUARD_HZ;
                    let d = o.freq_hz.abs_diff(f);
                    if d < need {
                        bad(
                            &format!("{p}.freq_hz"),
                            format!(
                                "{d} Hz from {} ({}); channels need at least {need} Hz between centres",
                                o.name,
                                self.channel_path(j)
                            ),
                        );
                    }
                }
            }
        }
    }

    /// Decoder ports: allocated or set per channel, unique, not the web port.
    fn validate_ports(&self, bad: &mut impl FnMut(&str, String)) {
        let web_port = self.web.listen.parse::<SocketAddr>().ok().map(|a| a.port());
        let mut used: Vec<(u16, String)> = Vec::new();
        for i in 0..self.channels.len() {
            if !self.decoder_on(i) {
                continue;
            }
            let p = self.channel_path(i);
            let Some((pcm, api)) = self.decoder_ports(i) else {
                bad(
                    &format!("{p}.decoder_pcm_port"),
                    format!(
                        "decoder.pcm_port/api_port + {i} is above 65535; set the channel's ports"
                    ),
                );
                continue;
            };
            for (port, key) in [(pcm, "decoder_pcm_port"), (api, "decoder_api_port")] {
                let path = format!("{p}.{key}");
                if port == 0 {
                    bad(&path, "must not be 0".into());
                } else if Some(port) == web_port {
                    bad(&path, format!("{port} is the web.listen port"));
                } else if let Some((_, other)) = used.iter().find(|(q, _)| *q == port) {
                    bad(&path, format!("{port} is already used by {other}"));
                }
                used.push((port, path));
            }
        }
    }

    /// Arguments for `rtl_tcp` serving this dongle on the configured address.
    #[must_use]
    pub fn rtl_tcp_args(&self) -> Vec<String> {
        let (host, port) = self
            .sdr
            .rtl_tcp
            .rsplit_once(':')
            .unwrap_or(("127.0.0.1", "1234"));
        let mut a = vec![
            "-a".into(),
            host.into(),
            "-p".into(),
            port.into(),
            "-d".into(),
            self.sdr.device.clone(),
            "-s".into(),
            self.sdr.sample_rate.to_string(),
            "-f".into(),
            self.sdr.center_hz.to_string(),
        ];
        if let Some(g) = self.sdr.gain_db {
            a.push("-g".into());
            a.push(format!("{g}"));
        }
        if self.sdr.ppm != 0 {
            a.push("-P".into());
            a.push(self.sdr.ppm.to_string());
        }
        if self.sdr.bias_tee {
            a.push("-T".into());
        }
        a
    }

    /// Arguments for `rfwatch-soapy-rx` (`source = "soapy"`). Each value is one argv
    /// entry (no shell). `gains` replaces `gain_db`; neither = AGC. SDRplay always
    /// gets both gain-reduction elements (AGC off) and never `--gain` (decision 36).
    #[must_use]
    pub fn soapy_args(&self) -> Vec<String> {
        let s = &self.sdr;
        let mut a = vec![
            "--args".into(),
            s.args.clone(),
            "--rate".into(),
            s.sample_rate.to_string(),
            "--freq".into(),
            s.center_hz.to_string(),
        ];
        if s.ppm != 0 {
            a.push("--ppm".into());
            a.push(s.ppm.to_string());
        }
        let gains = s.effective_gains();
        if gains.is_empty() {
            if let Some(g) = s.gain_db {
                a.push("--gain".into());
                a.push(format!("{g}"));
            }
        } else {
            for (k, v) in gains.iter() {
                a.push("--gain-element".into());
                a.push(format!("{k}={v}"));
            }
        }
        let antenna = s.effective_antenna();
        if !antenna.is_empty() {
            a.push("--antenna".into());
            a.push(antenna.into());
        }
        if s.bandwidth_hz != 0 {
            a.push("--bandwidth".into());
            a.push(s.bandwidth_hz.to_string());
        }
        for (k, v) in &s.settings {
            a.push("--setting".into());
            a.push(format!("{k}={v}"));
        }
        a.push("--format".into());
        a.push(
            match s.stream_format {
                None => "auto",
                Some(FileFormat::Cu8) => "cu8",
                Some(FileFormat::Cs8) => "cs8",
                Some(FileFormat::Cs16) => "cs16",
                Some(FileFormat::Cf32) => "cf32",
            }
            .into(),
        );
        a
    }

    /// Arguments for channel `i`'s DSD-neo, reading its PCM over UDP and serving
    /// its API on loopback (ports from [`Config::decoder_ports`]).
    #[must_use]
    pub fn dsd_neo_args(&self, i: usize) -> Vec<String> {
        let (pcm, api) = self
            .decoder_ports(i)
            .unwrap_or((self.decoder.pcm_port, self.decoder.api_port));
        let mut a = vec![
            "-i".into(),
            format!("udp:127.0.0.1:{pcm}"),
            "-s".into(),
            AUDIO_RATE.to_string(),
            "-o".into(),
            "null".into(),
            "--api".into(),
            api.to_string(),
        ];
        if let Some(flag) = self.channels[i].mode.dsd_neo_flag() {
            a.push(flag.into());
        }
        a.extend(self.decoder.extra_args.iter().cloned());
        a
    }
}

/// Range checks of the `id_gap` keys under `prefix` (`id` or `channel[i].id`).
fn id_gap_checks(
    prefix: &str,
    max_tx: Option<u32>,
    idle: Option<u32>,
    bad: &mut impl FnMut(&str, String),
) {
    if let Some(s) = max_tx
        && s != 0
        && !MAX_TX_WITHOUT_ID_S.contains(&s)
    {
        bad(
            &format!("{prefix}.max_tx_without_id_s"),
            format!(
                "0 (off) or {}-{} s",
                MAX_TX_WITHOUT_ID_S.start(),
                MAX_TX_WITHOUT_ID_S.end()
            ),
        );
    }
    if let Some(s) = idle
        && !ID_GAP_IDLE_S.contains(&s)
    {
        bad(
            &format!("{prefix}.id_gap_idle_s"),
            format!("{}-{} s", ID_GAP_IDLE_S.start(), ID_GAP_IDLE_S.end()),
        );
    }
}

/// Apply `RFWATCH_<SECTION>_<KEY>` variables to the parsed TOML table.
fn apply_env(root: &mut toml::Table, env: &BTreeMap<String, String>) -> Result<(), Error> {
    for (name, raw) in env {
        let Some(rest) = name.strip_prefix(ENV_PREFIX) else {
            continue;
        };
        let lower = rest.to_ascii_lowercase();
        let Some((section, key)) = lower.split_once('_') else {
            continue;
        };
        if !SECTIONS.contains(&section) || key.is_empty() {
            continue; // e.g. RFWATCH_CONFIG, RFWATCH_LOG
        }
        if raw.chars().any(char::is_control) {
            return Err(Error::Env {
                name: name.clone(),
                message: "control characters are not allowed".into(),
            });
        }
        let value = parse_scalar(raw);
        let entry = root
            .entry(section.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let (t, key) = match entry {
            toml::Value::Table(t) => (t, key),
            // `[[channel]]`: RFWATCH_CHANNEL_<NAME>_<KEY>, the longest name that matches.
            toml::Value::Array(list) if section == "channel" => {
                let found = list
                    .iter_mut()
                    .filter_map(|v| {
                        let toml::Value::Table(t) = v else {
                            return None;
                        };
                        let n = t
                            .get("name")?
                            .as_str()?
                            .to_ascii_lowercase()
                            .replace('-', "_");
                        let k = key.strip_prefix(&n)?.strip_prefix('_')?;
                        (!k.is_empty()).then_some((n.len(), t, k))
                    })
                    .max_by_key(|(n, _, _)| *n);
                let Some((_, t, k)) = found else {
                    return Err(Error::Env {
                        name: name.clone(),
                        message: "with a [[channel]] list, channel keys are RFWATCH_CHANNEL_<NAME>_<KEY> for a configured name".into(),
                    });
                };
                (t, k)
            }
            _ => {
                return Err(Error::Env {
                    name: name.clone(),
                    message: format!("[{section}] is not a table"),
                });
            }
        };
        t.insert(key.to_string(), value);
    }
    Ok(())
}

fn parse_scalar(raw: &str) -> toml::Value {
    let s = raw.trim();
    if let Ok(i) = s.replace('_', "").parse::<i64>() {
        return toml::Value::Integer(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return toml::Value::Float(f);
    }
    match s {
        "true" => toml::Value::Boolean(true),
        "false" => toml::Value::Boolean(false),
        _ => toml::Value::String(raw.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME_DMR: &str = r#"
[station]
name = "ferro-pi5"
site = "home"
callsign = "NZ0P"

[sdr]
device = "RFW-A"
center_hz = 433_550_000

[channel]
freq_hz = 433_650_000
mode = "dmr"
"#;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn example_parses_and_validates() {
        let c = Config::from_parts(HOME_DMR, &env(&[])).unwrap();
        assert_eq!(c.channel().mode, Mode::Dmr);
        assert_eq!(c.channels.len(), 1);
        assert_eq!(
            c.channel().name,
            "ferro-pi5",
            "single [channel] is named after the station"
        );
        assert!(!c.channel_list);
        assert_eq!(c.sdr.sample_rate, 960_000);
        assert_eq!(c.station.callsign, "NZ0P");
    }

    #[test]
    fn shipped_examples_validate() {
        for f in [
            "home-dmr.toml",
            "home-ysf.toml",
            "wa0rc-dstar.toml",
            "wa0rc-dmr.toml",
            "soapy-rspdx.toml",
            "soapy-rspdx-vhf.toml",
            "home-testbed-multichannel.toml",
        ] {
            let p = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples")
                .join(f);
            let text = std::fs::read_to_string(&p).unwrap();
            Config::from_parts(&text, &env(&[])).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
    }

    #[test]
    fn file_format_inferred_or_explicit() {
        let file = |name: &str, fmt: Option<&str>| {
            let mut e = vec![("RFWATCH_SDR_SOURCE", "file"), ("RFWATCH_SDR_FILE", name)];
            if let Some(f) = fmt {
                e.push(("RFWATCH_SDR_FILE_FORMAT", f));
            }
            Config::from_parts(HOME_DMR, &env(&e))
        };
        for (name, f) in [
            ("/r/a.cu8", FileFormat::Cu8),
            ("b.CS8", FileFormat::Cs8),
            ("c.cs16", FileFormat::Cs16),
            ("d.x/e.cf32", FileFormat::Cf32),
        ] {
            let c = file(name, None).unwrap();
            assert_eq!(c.sdr.file_format, None);
            assert_eq!(c.sdr.resolved_file_format(), Some(f), "{name}");
        }
        // Explicit format wins over (or replaces) the extension.
        let c = file("capture.bin", Some("cs16")).unwrap();
        assert_eq!(c.sdr.resolved_file_format(), Some(FileFormat::Cs16));
        let c = file("x.cu8", Some("cf32")).unwrap();
        assert_eq!(c.sdr.resolved_file_format(), Some(FileFormat::Cf32));
        // Unknown extension without an explicit format is a validation problem.
        let Err(Error::Invalid(p)) = file("capture.bin", None) else {
            panic!("expected invalid");
        };
        assert!(p.iter().any(|p| p.path == "sdr.file_format"), "{p:?}");
        let dir_dot = file("/data.v2/capture", None);
        assert!(dir_dot.is_err());
        // Unknown format names are rejected by the parser.
        assert!(matches!(file("x.cu8", Some("cs12")), Err(Error::Parse(_))));
        // rtl_tcp ignores file settings.
        assert!(Config::from_parts(HOME_DMR, &env(&[("RFWATCH_SDR_FILE", "x.bin")])).is_ok());
    }

    #[test]
    fn env_overrides_scalars() {
        let c = Config::from_parts(
            HOME_DMR,
            &env(&[
                ("RFWATCH_SDR_GAIN_DB", "20.7"),
                ("RFWATCH_WEB_LISTEN", "0.0.0.0:9000"),
                ("RFWATCH_ID_CW", "false"),
                ("RFWATCH_CHANNEL_FREQ_HZ", "433_700_000"),
                ("RFWATCH_CONFIG", "/config/x.toml"),
                ("UNRELATED", "x"),
            ]),
        )
        .unwrap();
        assert_eq!(c.sdr.gain_db, Some(20.7));
        assert_eq!(c.web.listen, "0.0.0.0:9000");
        assert_eq!(c.web.query_history, 20_000);
        assert!(!c.id.cw);
        assert_eq!(c.channel().freq_hz, 433_700_000);
    }

    #[test]
    fn otlp_events_filter_from_toml_or_env() {
        let all = Config::from_parts(HOME_DMR, &env(&[])).unwrap();
        assert_eq!(all.export.otlp_events, Vec::<String>::new());
        assert!(all.export.otlp_exports("rf_start") && all.export.otlp_exports("stats"));

        let toml = format!("{HOME_DMR}\n[export]\notlp_events = [\"rf_end\", \" stats \"]\n");
        let c = Config::from_parts(&toml, &env(&[])).unwrap();
        assert_eq!(c.export.otlp_events, ["rf_end", "stats"]);
        assert!(c.export.otlp_exports("rf_end") && c.export.otlp_exports("stats"));
        assert!(!c.export.otlp_exports("rf_start") && !c.export.otlp_exports("cw_id"));

        let c = Config::from_parts(
            HOME_DMR,
            &env(&[("RFWATCH_EXPORT_OTLP_EVENTS", "rf_end, cw_id,,id_overdue")]),
        )
        .unwrap();
        assert_eq!(c.export.otlp_events, ["rf_end", "cw_id", "id_overdue"]);
        assert!(all.export.otlp_metrics);
        let off = Config::from_parts(HOME_DMR, &env(&[("RFWATCH_EXPORT_OTLP_METRICS", "false")]))
            .unwrap();
        assert!(!off.export.otlp_metrics);

        assert_eq!(
            problems(
                HOME_DMR,
                &[("RFWATCH_EXPORT_OTLP_EVENTS", "rf_end,rf_stop")]
            ),
            ["export.otlp_events"]
        );
    }

    /// The WA0RC deployment configs load, and their R820T LO (centre + 3.57 MHz)
    /// and its third harmonic stay clear of the co-sited UHF receivers: the
    /// KD0JWD-5 iGate (446.175) and the WA0RC-B input (447.525). Decision 35.
    #[test]
    fn wa0rc_examples_keep_the_lo_off_site_receivers() {
        const R820T_IF_HZ: u64 = 3_570_000;
        const SITE_RX_HZ: [u64; 2] = [446_175_000, 447_525_000];
        for (text, lo_harmonic) in [
            (include_str!("../../../examples/wa0rc-dstar.toml"), 1),
            (include_str!("../../../examples/wa0rc-dmr.toml"), 3),
        ] {
            let c = Config::from_parts(text, &env(&[])).unwrap();
            assert!(!c.export.otlp_metrics);
            assert!(!c.export.otlp_exports("rf_start") && c.export.otlp_exports("stats"));
            let spur = (c.sdr.center_hz + R820T_IF_HZ) * lo_harmonic;
            for rx in SITE_RX_HZ {
                assert!(
                    spur.abs_diff(rx) >= 800_000,
                    "{}: LO x{lo_harmonic} {spur}",
                    c.station.name
                );
            }
        }
    }

    #[test]
    fn ppm_fine_is_validated_and_moves_the_mixer() {
        let c = Config::from_parts(HOME_DMR, &env(&[])).unwrap();
        assert_eq!(c.sdr.ppm_fine, 0.0);
        let f = c.channel().freq_hz;
        assert_eq!(
            c.mixer_offset_hz(f).to_bits(),
            (f as f64 - c.sdr.center_hz as f64).to_bits(),
            "off = unchanged offset"
        );
        let c = Config::from_parts(
            HOME_DMR,
            &env(&[("RFWATCH_SDR_PPM", "1"), ("RFWATCH_SDR_PPM_FINE", "-0.37")]),
        )
        .unwrap();
        assert!((c.ppm_total() - 0.63).abs() < 1e-12);
        // -(-0.37) ppm at 438.65 MHz: the mixer moves 162.3 Hz up.
        assert!((c.fine_correction_hz(438_650_000) - 162.3005).abs() < 1e-6);
        assert!(
            (c.mixer_offset_hz(f) - (f as f64 - c.sdr.center_hz as f64) - c.fine_correction_hz(f))
                .abs()
                < 1e-9
        );
        // An integer in TOML is accepted for the float key.
        let text = HOME_DMR.replacen(
            "center_hz = 433_550_000",
            "center_hz = 433_550_000\nppm_fine = 1",
            1,
        );
        assert_eq!(
            Config::from_parts(&text, &env(&[])).unwrap().sdr.ppm_fine,
            1.0
        );
        for bad in ["1.01", "-3", "nan", "inf"] {
            let text = HOME_DMR.replacen(
                "center_hz = 433_550_000",
                &format!("center_hz = 433_550_000\nppm_fine = {bad}"),
                1,
            );
            let res = Config::from_parts(&text, &env(&[]));
            let Err(Error::Invalid(probs)) = res else {
                panic!("{bad}: {res:?}")
            };
            assert!(probs.iter().any(|x| x.path == "sdr.ppm_fine"), "{bad}");
        }
    }

    #[test]
    fn gain_range_allows_negative_tuner_steps() {
        for (g, ok) in [
            ("-9.9", true),
            ("-10", true),
            ("49.6", true),
            ("50", true),
            ("-10.5", false),
            ("50.1", false),
        ] {
            let r = Config::from_parts(HOME_DMR, &env(&[("RFWATCH_SDR_GAIN_DB", g)]));
            assert_eq!(r.is_ok(), ok, "{g}: {r:?}");
            if let Err(Error::Invalid(p)) = r {
                assert!(p.iter().any(|x| x.path == "sdr.gain_db"));
            }
        }
    }

    #[test]
    fn env_rejects_control_characters() {
        let e =
            Config::from_parts(HOME_DMR, &env(&[("RFWATCH_STATION_NAME", "a\nb")])).unwrap_err();
        assert!(matches!(e, Error::Env { .. }), "{e}");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let e = Config::from_parts("[sdr]\ngian_db = 3\n", &env(&[])).unwrap_err();
        assert!(e.to_string().contains("gian_db"), "{e}");
    }

    #[test]
    fn center_defaults_below_channel() {
        let c = Config::from_parts("[channel]\nfreq_hz = 438_750_000\n", &env(&[])).unwrap();
        assert_eq!(c.sdr.center_hz, 438_650_000);
    }

    #[test]
    fn semantic_problems_are_path_addressed() {
        let e = Config::from_parts(
            "[sdr]\nsample_rate = 500000\ncenter_hz = 430000000\n[channel]\nfreq_hz = 438750000\n",
            &env(&[]),
        )
        .unwrap_err();
        let Error::Invalid(p) = e else { panic!("{e}") };
        let paths: Vec<_> = p.iter().map(|x| x.path.as_str()).collect();
        assert!(paths.contains(&"sdr.sample_rate"), "{paths:?}");
        assert!(paths.contains(&"sdr.center_hz"), "{paths:?}");
    }

    #[test]
    fn missing_frequency_is_reported() {
        let Error::Invalid(p) = Config::from_parts("", &env(&[])).unwrap_err() else {
            panic!()
        };
        assert!(p.iter().any(|x| x.path == "channel.freq_hz"));
    }

    #[test]
    fn rtl_tcp_and_decoder_args() {
        let c = Config::from_parts(HOME_DMR, &env(&[])).unwrap();
        let a = c.rtl_tcp_args().join(" ");
        assert_eq!(
            a,
            "-a 127.0.0.1 -p 1234 -d RFW-A -s 960000 -f 433550000 -g 10"
        );
        assert!(!c.sdr.bias_tee, "bias tee must default off");
        let t = Config::from_parts(HOME_DMR, &env(&[("RFWATCH_SDR_BIAS_TEE", "true")])).unwrap();
        assert_eq!(t.rtl_tcp_args().last().map(String::as_str), Some("-T"));
        let d = c.dsd_neo_args(0).join(" ");
        assert_eq!(d, "-i udp:127.0.0.1:7355 -s 48000 -o null --api 9911 -fs");
    }

    const SOAPY: &str = r#"
[station]
name = "rspdx"
[sdr]
source = "soapy"
args = "driver=sdrplay,serial=24070C4D06"
antenna = "Antenna B"
sample_rate = 2_016_000
center_hz = 433_550_000
ppm = 1
bandwidth_hz = 600_000
gains = { IFGR = 40, RFGR = 4 }
settings = { rfnotch_ctrl = "false" }
stream_format = "cs16"
[channel]
freq_hz = 433_650_000
mode = "dmr"
"#;

    #[test]
    fn soapy_config_and_helper_args() {
        let c = Config::from_parts(SOAPY, &env(&[])).unwrap();
        assert_eq!(c.sdr.source, SourceKind::Soapy);
        assert_eq!(c.sdr.gains.get("IFGR"), Some(&40.0));
        assert_eq!(c.sdr.soapy_path, "rfwatch-soapy-rx");
        // gains replace gain_db (default 10); BTreeMap order keeps argv stable.
        assert_eq!(
            c.soapy_args(),
            [
                "--args",
                "driver=sdrplay,serial=24070C4D06",
                "--rate",
                "2016000",
                "--freq",
                "433550000",
                "--ppm",
                "1",
                "--gain-element",
                "IFGR=40",
                "--gain-element",
                "RFGR=4",
                "--antenna",
                "Antenna B",
                "--bandwidth",
                "600000",
                "--setting",
                "rfnotch_ctrl=false",
                "--format",
                "cs16",
            ]
        );
        // Minimal: overall gain, native format, no antenna/bandwidth/ppm.
        let m = Config::from_parts(
            "[sdr]\nsource = \"soapy\"\nargs = \"driver=hackrf\"\nsample_rate = 2_400_000\ngain_db = 32.5\n[channel]\nfreq_hz = 438_750_000\n",
            &env(&[]),
        )
        .unwrap();
        assert_eq!(
            m.soapy_args().join(" "),
            "--args driver=hackrf --rate 2400000 --freq 438650000 --gain 32.5 --format auto"
        );
        // Env overrides reach scalar soapy keys.
        let e = Config::from_parts(
            SOAPY,
            &env(&[
                ("RFWATCH_SDR_ARGS", "driver=hackrf"),
                ("RFWATCH_SDR_STREAM_FORMAT", "cs8"),
            ]),
        )
        .unwrap();
        assert_eq!(e.sdr.args, "driver=hackrf");
        assert_eq!(e.sdr.stream_format, Some(FileFormat::Cs8));
    }

    const SDRPLAY_UHF: &str = r#"
[sdr]
source = "soapy"
args = "driver=sdrplay"
sample_rate = 2_016_000
center_hz = 438_550_000
[channel]
freq_hz = 438_650_000
mode = "dmr"
"#;

    /// `SDRPLAY_UHF` with `extra` appended to `[sdr]` (TOML keys).
    fn sdrplay(extra: &str) -> Result<Config, Error> {
        let text = SDRPLAY_UHF.replace(
            "center_hz = 438_550_000\n",
            &format!("center_hz = 438_550_000\n{extra}\n"),
        );
        Config::from_parts(&text, &env(&[]))
    }

    #[test]
    fn sdrplay_defaults_keep_agc_off_and_use_antenna_a() {
        let cfg = sdrplay("").unwrap();
        assert!(cfg.sdr.is_sdrplay());
        assert!(
            cfg.sdr.gains.is_empty(),
            "defaults are applied when building argv, not stored"
        );
        // gain_db (default 10) is never sent; both elements are, so the helper
        // turns the AGC off.
        assert_eq!(
            cfg.soapy_args().join(" "),
            "--args driver=sdrplay --rate 2016000 --freq 438550000 --gain-element IFGR=40 --gain-element RFGR=4 --antenna Antenna A --format auto"
        );
        // Explicit values win; the antenna is passed as one argv entry.
        let explicit = sdrplay("gains = { IFGR = 50, RFGR = 8 }\nantenna = \"Antenna B\"\nsettings = { rfnotch_ctrl = \"true\", biasT_ctrl = \"false\" }").unwrap();
        let argv = explicit.soapy_args();
        let has = |x: &[&str]| argv.windows(x.len()).any(|w| w == x);
        assert!(
            has(&["--gain-element", "IFGR=50", "--gain-element", "RFGR=8"]),
            "{argv:?}"
        );
        assert!(has(&["--antenna", "Antenna B"]), "{argv:?}");
        assert!(
            has(&[
                "--setting",
                "biasT_ctrl=false",
                "--setting",
                "rfnotch_ctrl=true"
            ]),
            "{argv:?}"
        );
        assert!(!argv.iter().any(|x| x == "--gain"), "{argv:?}");
        // The driver key is found anywhere in the device string.
        let mut sdr = cfg.sdr.clone();
        sdr.args = "serial=2407 , driver = sdrplay".into();
        assert!(sdr.is_sdrplay());
        sdr.args = "driver=sdrplay3".into();
        assert!(!sdr.is_sdrplay());
        // Other drivers keep the generic rules: no defaults, any element names.
        let hackrf = Config::from_parts(
            "[sdr]\nsource = \"soapy\"\nargs = \"driver=hackrf\"\nsample_rate = 2_016_000\ngains = { AMP = 0, LNA = 16, VGA = 20 }\n[channel]\nfreq_hz = 438_650_000\n",
            &env(&[]),
        )
        .unwrap();
        assert!(!hackrf.sdr.is_sdrplay());
        assert!(
            hackrf.soapy_args().join(" ").contains(
                "--gain-element AMP=0 --gain-element LNA=16 --gain-element VGA=20 --format"
            )
        );
        assert!(!hackrf.soapy_args().iter().any(|x| x == "--antenna"));
    }

    #[test]
    fn sdrplay_config_is_validated() {
        for (extra, path, ok) in [
            ("gains = { IFGR = 20, RFGR = 0 }", "", true),
            ("gains = { IFGR = 59, RFGR = 27 }", "", true),
            ("gains = { LNA = 16, VGA = 20 }", "sdr.gains", false),
            (
                "gains = { IFGR = 40, RFGR = 4, LNA = 1 }",
                "sdr.gains",
                false,
            ),
            ("gains = { IFGR = 40 }", "sdr.gains", false),
            ("gains = { RFGR = 4 }", "sdr.gains", false),
            ("gains = { IFGR = 19, RFGR = 4 }", "sdr.gains", false),
            ("gains = { IFGR = 60, RFGR = 4 }", "sdr.gains", false),
            ("gains = { IFGR = 40.5, RFGR = 4 }", "sdr.gains", false),
            ("gains = { IFGR = 40, RFGR = 28 }", "sdr.gains", false),
            ("gains = { IFGR = 40, RFGR = -1 }", "sdr.gains", false),
            ("gains = { IFGR = 40, RFGR = 3.5 }", "sdr.gains", false),
            ("bandwidth_hz = 1_536_000", "", true),
            ("bandwidth_hz = 600_000", "", true),
            ("bandwidth_hz = 1_000_000", "sdr.bandwidth_hz", false),
            ("bandwidth_hz = 5_000_000", "sdr.bandwidth_hz", false),
            ("antenna = \"Antenna B\"", "", true),
            ("antenna = \"Antenna D\"", "sdr.antenna", false),
            ("antenna = \"Antenna C\"", "sdr.antenna", false),
            ("antenna = \"Tuner 1 Hi-Z\"", "sdr.antenna", false),
            ("antenna = \"Tuner 2 50 ohm\"", "", true),
            ("stream_format = \"cs16\"", "", true),
            ("stream_format = \"cf32\"", "", true),
            ("stream_format = \"cs8\"", "sdr.stream_format", false),
            (
                "settings = { rfnotch_ctrl = \"true\", dabnotch_ctrl = \"false\", iqcorr_ctrl = \"true\" }",
                "",
                true,
            ),
            ("settings = { biasT_ctrl = \"true\" }", "", true),
            (
                "settings = { rfnotch_ctrl = \"yes\" }",
                "sdr.settings",
                false,
            ),
            (
                "settings = { agc_setpoint = \"-30\" }",
                "sdr.settings",
                false,
            ),
            ("settings = { bias_tx = \"true\" }", "sdr.settings", false),
            ("settings = { hdr_ctrl = \"true\" }", "sdr.settings", false),
            ("settings = { hdr_ctrl = \"false\" }", "", true),
            ("bias_tee = true", "sdr.bias_tee", false),
        ] {
            let r = sdrplay(extra);
            assert_eq!(r.is_ok(), ok, "{extra}: {r:?}");
            if let Err(Error::Invalid(p)) = r {
                assert!(p.iter().all(|x| x.path == path), "{extra}: {p:?}");
            }
        }
        // Antenna C is fine below 200 MHz (VHF).
        let vhf = SDRPLAY_UHF
            .replace("438_550_000", "145_130_000")
            .replace("438_650_000", "145_230_000")
            .replace("[channel]", "antenna = \"Antenna C\"\n[channel]");
        assert!(Config::from_parts(&vhf, &env(&[])).is_ok());
        // Rates: the module's list up to 2 MS/s, any rate from 2 to 10.66 MS/s.
        for (rate, ok) in [
            ("2016000", true),
            ("2000000", true),
            ("2400000", true),
            ("8064000", true),
            ("960000", false),
            ("1920000", false),
            ("10752000", false),
        ] {
            let r = Config::from_parts(SDRPLAY_UHF, &env(&[("RFWATCH_SDR_SAMPLE_RATE", rate)]));
            assert_eq!(r.is_ok(), ok, "{rate}: {r:?}");
            if let Err(Error::Invalid(p)) = r {
                assert!(
                    p.iter().all(|x| x.path == "sdr.sample_rate"),
                    "{rate}: {p:?}"
                );
            }
        }
    }

    #[test]
    fn sdrplay_examples_use_valid_lna_states() {
        for (f, freq, gr_db) in [
            ("soapy-rspdx.toml", 438_650_000, 16),
            ("soapy-rspdx-vhf.toml", 145_230_000, 24),
        ] {
            let p = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples")
                .join(f);
            let c = Config::from_parts(&std::fs::read_to_string(&p).unwrap(), &env(&[])).unwrap();
            assert!(c.sdr.is_sdrplay(), "{f}");
            assert_eq!(c.channel().freq_hz, freq, "{f}");
            assert_eq!(c.sdr.effective_antenna(), "Antenna A", "{f}");
            let rfgr = c.sdr.effective_gains()["RFGR"] as u8;
            let n = sdrplay::lna_states("RSPdx", c.sdr.center_hz, "Antenna A", false).unwrap();
            assert!(rfgr < n, "{f}: RFGR {rfgr} of {n}");
            assert_eq!(
                sdrplay::rspdx_lna_gr_db("RSPdx", c.sdr.center_hz, rfgr, false),
                Some(gr_db),
                "{f}"
            );
        }
    }

    #[test]
    fn rate_limits_are_per_source() {
        // 2.016 MS/s and 10.08 MS/s: fine for soapy and file, 10.08 is not an RTL rate.
        for (source, rate, ok) in [
            ("rtl_tcp", "2016000", true),
            ("rtl_tcp", "10080000", false),
            ("rtl_tcp", "480000", false),
            ("soapy", "10080000", true),
            ("soapy", "480000", true),
            ("soapy", "62000000", false),
            // Not multiples of 48 kHz: the fractional resampler handles them (#20).
            ("soapy", "2000000", true),
            ("soapy", "2500000", true),  // Airspy R2
            ("soapy", "3000000", true),  // Airspy Mini
            ("soapy", "10000000", true), // Airspy R2
            ("rtl_tcp", "2048000", true),
            ("rtl_tcp", "1024000", true),
            // The RTL2832U ranges still apply to rtl_tcp.
            ("rtl_tcp", "2500000", true),
            ("rtl_tcp", "3300000", false),
            ("rtl_tcp", "250000", true),
            ("rtl_tcp", "500000", false),
        ] {
            let r = Config::from_parts(
                "[channel]\nfreq_hz = 433650000\n",
                &env(&[
                    ("RFWATCH_SDR_SOURCE", source),
                    ("RFWATCH_SDR_SAMPLE_RATE", rate),
                ]),
            );
            assert_eq!(r.is_ok(), ok, "{source} {rate}: {r:?}");
            if let Err(Error::Invalid(p)) = r {
                assert!(p.iter().all(|x| x.path == "sdr.sample_rate"), "{p:?}");
            }
        }
        let file = Config::from_parts(
            "[channel]\nfreq_hz = 433650000\n",
            &env(&[
                ("RFWATCH_SDR_SOURCE", "file"),
                ("RFWATCH_SDR_FILE", "hackrf.cs8"),
                ("RFWATCH_SDR_SAMPLE_RATE", "10080000"),
            ]),
        );
        assert!(file.is_ok(), "{file:?}");
        // Gain and frequency limits follow the source too.
        let soapy = |k: &str, v: &str| {
            Config::from_parts(
                "[sdr]\nsource = \"soapy\"\n[channel]\nfreq_hz = 433650000\n",
                &env(&[(k, v)]),
            )
        };
        assert!(soapy("RFWATCH_SDR_GAIN_DB", "70").is_ok());
        assert!(Config::from_parts(HOME_DMR, &env(&[("RFWATCH_SDR_GAIN_DB", "70")])).is_err());
        assert!(soapy("RFWATCH_SDR_GAIN_DB", "101").is_err());
        assert!(soapy("RFWATCH_CHANNEL_FREQ_HZ", "2400000000").is_ok());
        assert!(
            Config::from_parts(HOME_DMR, &env(&[("RFWATCH_CHANNEL_FREQ_HZ", "2400000000")]))
                .is_err()
        );
    }

    #[test]
    fn soapy_problems_are_path_addressed() {
        let bad = |extra: &str| {
            let text =
                format!("[sdr]\nsource = \"soapy\"\n{extra}\n[channel]\nfreq_hz = 433650000\n");
            match Config::from_parts(&text, &env(&[])) {
                Err(Error::Invalid(p)) => p.into_iter().map(|x| x.path).collect::<Vec<_>>(),
                other => panic!("{extra}: {other:?}"),
            }
        };
        assert_eq!(bad("bias_tee = true"), ["sdr.bias_tee"]);
        assert_eq!(bad("gains = { \"L NA\" = 3 }"), ["sdr.gains"]);
        assert_eq!(bad("gains = { LNA = 200 }"), ["sdr.gains"]);
        assert_eq!(bad("settings = { biastee = \"a\\nb\" }"), ["sdr.settings"]);
        assert_eq!(bad("bandwidth_hz = 5"), ["sdr.bandwidth_hz"]);
        assert_eq!(bad("soapy_path = \"\""), ["sdr.soapy_path"]);
        assert_eq!(bad("antenna = \"A\\u0007\""), ["sdr.antenna"]);
        // rtl_tcp-only keys are not checked for soapy (and vice versa).
        assert!(
            Config::from_parts(
                "[sdr]\nsource = \"soapy\"\ndevice = \"\"\nrtl_tcp = \"x\"\n[channel]\nfreq_hz = 433650000\n",
                &env(&[])
            )
            .is_ok()
        );
        assert!(
            Config::from_parts(
                "[sdr]\ngains = { \"L NA\" = 300 }\n[channel]\nfreq_hz = 433650000\n",
                &env(&[])
            )
            .is_ok()
        );
    }

    const BED: &str = r#"
[station]
name = "ferro-bed"
callsign = "NZ0P"
[sdr]
center_hz = 438_550_000
sample_rate = 2_400_000
[[channel]]
name = "ferro-pi5"
freq_hz = 438_650_000
mode = "dmr"
[[channel]]
name = "ferro-2w"
freq_hz = 438_750_000
mode = "ysf"
callsign = "N0CALL"
[channel.id]
beacon = false
expected_interval_s = 900
[[channel]]
name = "m17-a"
freq_hz = 438_700_000
mode = "m17"
decoder = false
"#;

    fn problems(text: &str, e: &[(&str, &str)]) -> Vec<String> {
        match Config::from_parts(text, &env(e)) {
            Err(Error::Invalid(p)) => p.into_iter().map(|x| x.path).collect(),
            other => panic!("expected invalid: {other:?}"),
        }
    }

    #[test]
    fn id_gap_keys_default_override_and_validate() {
        let c = Config::from_parts(BED, &env(&[])).unwrap();
        let id = c.channel_id(0);
        assert_eq!(
            (
                id.max_tx_without_id_s,
                id.id_gap_idle_s,
                id.id_gap_beacon,
                id.id_gap_unmatched_cw
            ),
            (600, 600, false, false)
        );
        let text = BED.replacen(
            "[channel.id]\n",
            "[channel.id]\nmax_tx_without_id_s = 0\nid_gap_beacon = true\n",
            1,
        );
        let c = Config::from_parts(&text, &env(&[("RFWATCH_ID_ID_GAP_IDLE_S", "900")])).unwrap();
        assert_eq!(c.channel_id(0).max_tx_without_id_s, 600);
        assert_eq!(c.channel_id(1).max_tx_without_id_s, 0);
        assert!(c.channel_id(1).id_gap_beacon && !c.channel_id(0).id_gap_beacon);
        assert_eq!(c.channel_id(1).id_gap_idle_s, 900);
        let mut p = problems(
            &BED.replacen(
                "[channel.id]\n",
                "[channel.id]\nmax_tx_without_id_s = 30\nid_gap_idle_s = 10\n",
                1,
            ),
            &[("RFWATCH_ID_MAX_TX_WITHOUT_ID_S", "4000")],
        );
        p.sort();
        assert_eq!(
            p,
            [
                "channel[1].id.id_gap_idle_s",
                "channel[1].id.max_tx_without_id_s",
                "id.max_tx_without_id_s"
            ]
        );
    }

    #[test]
    fn inband_id_defaults_off_overrides_and_validates() {
        let c = Config::from_parts(BED, &env(&[])).unwrap();
        assert!((0..3).all(|i| c.channel_id(i).inband_id == InbandId::Off));
        // Per channel, and from the environment (a plain string value).
        let text = BED.replacen(
            "[channel.id]\n",
            "[channel.id]\ninband_id = \"callsign\"\n",
            1,
        ) + "[decoder]\nenabled = true\n";
        let c = Config::from_parts(&text, &env(&[])).unwrap();
        assert_eq!(c.channel_id(1).inband_id, InbandId::Callsign);
        assert_eq!(c.channel_id(0).inband_id, InbandId::Off);
        let dstar = "[station]\nname = \"WA0RC-B\"\ncallsign = \"WA0RC\"\n[channel]\nfreq_hz = 442525000\nmode = \"dstar\"\n[decoder]\nenabled = true\n";
        let c = Config::from_parts(dstar, &env(&[("RFWATCH_ID_INBAND_ID", "dstar_rpt")])).unwrap();
        assert_eq!(c.channel_id(0).inband_id, InbandId::DstarRpt);
        assert_eq!(c.channel_id(0).inband_id.fields(), ["rpt1", "rpt2"]);
        // Unknown values are refused by the parser.
        assert!(matches!(
            Config::from_parts(&format!("{dstar}[id]\ninband_id = \"dmr_id\"\n"), &env(&[])),
            Err(Error::Parse(_))
        ));
        // dstar_rpt on DMR/YSF channels, on a channel without the decoder, without a callsign.
        let mut p = problems(&text, &[("RFWATCH_ID_INBAND_ID", "dstar_rpt")]);
        p.sort();
        // [id] applies to ferro-pi5 (DMR) and m17-a (M17, decoder off); ferro-2w overrides.
        assert_eq!(p, ["id.inband_id", "id.inband_id", "id.inband_id"]);
        let p = problems(
            &dstar.replace("callsign = \"WA0RC\"\n", ""),
            &[("RFWATCH_ID_INBAND_ID", "callsign")],
        );
        assert_eq!(p, ["id.inband_id"]);
        let p = problems(
            &dstar.replace("enabled = true", "enabled = false"),
            &[("RFWATCH_ID_INBAND_ID", "dstar_rpt")],
        );
        assert_eq!(p, ["id.inband_id"]);
        let fm = BED.replacen("mode = \"ysf\"", "mode = \"fm\"", 1).replacen(
            "[channel.id]\n",
            "[channel.id]\ninband_id = \"callsign\"\n",
            1,
        );
        assert_eq!(problems(&fm, &[]), ["channel[1].id.inband_id"]);
        // Base callsign matching.
        assert_eq!(base_callsign("WA0RC  B"), "WA0RC");
        assert_eq!(base_callsign(" wa0rc  g"), "WA0RC");
        assert_eq!(base_callsign("N0XYZ /ID51"), "N0XYZ");
        assert_eq!(base_callsign("KD0JWD-7"), "KD0JWD");
    }

    #[test]
    fn channel_list_loads_with_per_channel_keys() {
        let c = Config::from_parts(BED, &env(&[])).unwrap();
        assert!(c.channel_list);
        let names: Vec<_> = c.channels.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["ferro-pi5", "ferro-2w", "m17-a"]);
        assert_eq!(c.channel_callsign(0), "NZ0P");
        assert_eq!(c.channel_callsign(1), "N0CALL");
        assert!(c.channel_id(0).beacon && !c.channel_id(1).beacon);
        assert_eq!(c.channel_id(1).expected_interval_s, 900);
        assert_eq!(c.channel_id(1).min_samples, c.id.min_samples);
        assert!(c.decoder_on(0) && c.decoder_on(1) && !c.decoder_on(2));
        assert_eq!(c.decoder_ports(1), Some((7356, 9912)));
        assert_eq!(
            c.dsd_neo_args(1).join(" "),
            "-i udp:127.0.0.1:7356 -s 48000 -o null --api 9912 -fy"
        );
        let plan = c.plan();
        assert_eq!(plan[0].offset_hz, 100_000);
        assert_eq!(plan[1].edge_margin_hz, 900_000 - 200_000 - 6_250);
        assert_eq!(plan[2].neighbour_hz, Some(50_000));
        assert_eq!(plan[2].ports, None);
        assert!(c.warnings().is_empty(), "{:?}", c.warnings());
        // check-config output round-trips.
        let text = toml::to_string_pretty(&c).unwrap();
        let back = Config::from_parts(&text, &env(&[])).unwrap();
        assert_eq!(back.channels, c.channels);
    }

    #[test]
    fn single_table_is_a_one_element_list() {
        let c = Config::from_parts(HOME_DMR, &env(&[])).unwrap();
        assert_eq!(c.channels.len(), 1);
        assert_eq!(c.channel_path(0), "channel");
        assert_eq!(c.decoder_ports(0), Some((7355, 9911)));
        // An explicit name in a single table must be label-safe.
        let named = HOME_DMR.replace("[channel]\n", "[channel]\nname = \"pi5\"\n");
        assert_eq!(
            Config::from_parts(&named, &env(&[]))
                .unwrap()
                .channel()
                .name,
            "pi5"
        );
        let bad = HOME_DMR.replace("[channel]\n", "[channel]\nname = \"Pi 5\"\n");
        assert_eq!(problems(&bad, &[]), ["channel.name"]);
        // The single-table shape keeps its old offset rule: 300 kHz at 960 kS/s is fine
        // (the list rule would cap it at 360 kHz - 6.25 kHz, also fine), DC is allowed.
        let dc = HOME_DMR.replace("center_hz = 433_550_000", "center_hz = 433_650_000");
        assert!(Config::from_parts(&dc, &env(&[])).is_ok());
        let wide = HOME_DMR.replace("center_hz = 433_550_000", "center_hz = 433_200_000");
        assert!(
            Config::from_parts(&wide, &env(&[])).is_ok(),
            "450 kHz at 960 kS/s"
        );
        assert!(
            Config::from_parts(
                "[[channel]]\nname = \"a\"\nfreq_hz = 438750000\n",
                &env(&[])
            )
            .is_ok()
        );
        assert!(matches!(
            Config::from_parts("channel = []\n", &env(&[])),
            Err(Error::Parse(_))
        ));
    }

    #[test]
    fn channel_plan_rules_are_path_addressed() {
        use std::fmt::Write as _;
        let bed = |from: &str, to: &str| BED.replace(from, to);
        // Outside the usable span: 0.375 x 2.4 MS/s = 900 kHz incl. half the bandwidth.
        assert_eq!(
            problems(&bed("freq_hz = 438_700_000", "freq_hz = 439_445_000"), &[]),
            ["channel[2].freq_hz"]
        );
        assert!(
            Config::from_parts(
                &bed("freq_hz = 438_700_000", "freq_hz = 439_443_750"),
                &env(&[])
            )
            .is_ok()
        );
        // On DC: 12.5 kHz channel needs >= 18.75 kHz.
        assert_eq!(
            problems(&bed("freq_hz = 438_700_000", "freq_hz = 438_568_000"), &[]),
            ["channel[2].freq_hz"]
        );
        assert!(
            Config::from_parts(
                &bed("freq_hz = 438_700_000", "freq_hz = 438_568_750"),
                &env(&[])
            )
            .is_ok()
        );
        // Spacing: 25 kHz for two 12.5 kHz channels.
        assert_eq!(
            problems(&bed("freq_hz = 438_700_000", "freq_hz = 438_730_000"), &[]),
            ["channel[2].freq_hz"]
        );
        assert!(
            Config::from_parts(
                &bed("freq_hz = 438_700_000", "freq_hz = 438_725_000"),
                &env(&[])
            )
            .is_ok()
        );
        assert_eq!(
            problems(&bed("freq_hz = 438_700_000", "freq_hz = 438_650_000"), &[]),
            ["channel[2].freq_hz"]
        );
        // Names: required, label-safe, unique.
        assert_eq!(
            problems(&bed("name = \"m17-a\"", "name = \"ferro-2w\""), &[]),
            ["channel[2].name"]
        );
        assert_eq!(
            problems(&bed("name = \"m17-a\"", "name = \"M17 A\""), &[]),
            ["channel[2].name"]
        );
        assert_eq!(
            problems(&bed("name = \"m17-a\"\n", ""), &[]),
            ["channel[2].name"]
        );
        assert_eq!(
            problems(
                &bed(
                    "name = \"m17-a\"",
                    &format!("name = \"{}\"", "x".repeat(33))
                ),
                &[]
            ),
            ["channel[2].name"]
        );
        // Per-channel [id] keys are checked under the channel's path.
        assert_eq!(
            problems(&bed("expected_interval_s = 900", "min_samples = 2"), &[]),
            ["channel[1].id.min_samples"]
        );
        assert!(matches!(
            Config::from_parts(&bed("beacon = false", "becaon = false"), &env(&[])),
            Err(Error::Parse(_))
        ));
        // At most 8 channels.
        let mut many = String::from("[sdr]\ncenter_hz = 438_000_000\nsample_rate = 2_400_000\n");
        for i in 0..9 {
            let _ = write!(
                many,
                "[[channel]]\nname = \"c{i}\"\nfreq_hz = {}\n",
                438_100_000 + i * 50_000
            );
        }
        assert_eq!(
            problems(&many, &[("RFWATCH_DECODER_ENABLED", "false")]),
            ["channel"]
        );
    }

    #[test]
    fn decoder_ports_are_allocated_and_checked() {
        // A channel's own port colliding with another's allocated one.
        let p = problems(
            &BED.replace("mode = \"ysf\"", "mode = \"ysf\"\ndecoder_pcm_port = 7355"),
            &[],
        );
        assert_eq!(p, ["channel[1].decoder_pcm_port"]);
        // The web port.
        let p = problems(BED, &[("RFWATCH_WEB_LISTEN", "127.0.0.1:9912")]);
        assert_eq!(p, ["channel[1].decoder_api_port"]);
        // Analog/CW-only channels need no ports: m17-a's would be 7357/9913.
        assert!(Config::from_parts(BED, &env(&[("RFWATCH_WEB_LISTEN", "127.0.0.1:9913")])).is_ok());
        // decoder.enabled = false switches every channel off unless it opts in.
        let c = Config::from_parts(BED, &env(&[("RFWATCH_DECODER_ENABLED", "false")])).unwrap();
        assert!((0..3).all(|i| !c.decoder_on(i)));
        // Overflow of the allocation.
        let p = problems(BED, &[("RFWATCH_DECODER_API_PORT", "65535")]);
        assert_eq!(p, ["channel[1].decoder_pcm_port"]);
    }

    #[test]
    fn image_pairs_and_counts_warn() {
        let c = Config::from_parts(
            &BED.replace("freq_hz = 438_700_000", "freq_hz = 438_450_000"),
            &env(&[]),
        )
        .unwrap();
        let w = c.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].path, "channel[2].freq_hz");
        assert!(
            w[0].message.contains("IQ image of ferro-pi5"),
            "{}",
            w[0].message
        );
    }

    #[test]
    fn env_overrides_reach_named_list_channels() {
        let c = Config::from_parts(
            BED,
            &env(&[
                ("RFWATCH_CHANNEL_FERRO_2W_SQUELCH_DB", "14"),
                ("RFWATCH_CHANNEL_M17_A_DECODER", "true"),
                ("RFWATCH_SDR_GAIN_DB", "3"),
            ]),
        )
        .unwrap();
        assert!((c.channels[1].squelch_db - 14.0).abs() < 1e-6);
        assert!((c.channels[0].squelch_db - 10.0).abs() < 1e-6);
        assert!(c.decoder_on(2));
        // The single-table form doesn't name a channel in a list.
        let e =
            Config::from_parts(BED, &env(&[("RFWATCH_CHANNEL_FREQ_HZ", "438700000")])).unwrap_err();
        assert!(matches!(e, Error::Env { .. }), "{e}");
        let e =
            Config::from_parts(BED, &env(&[("RFWATCH_CHANNEL_NOPE_FREQ_HZ", "1")])).unwrap_err();
        assert!(
            e.to_string().contains("RFWATCH_CHANNEL_<NAME>_<KEY>"),
            "{e}"
        );
    }
    #[test]
    fn groundtruth_per_channel_or_inherited_by_a_single_channel() {
        let gt = "source = \"ferrospot-sse\"\nurl = \"https://pi5.example\"\n";
        // Single [channel]: the top-level table applies to it, as before.
        let one = format!(
            "[station]\nname = \"ferro-pi5\"\n[channel]\nfreq_hz = 438_650_000\n[groundtruth]\n{gt}"
        );
        let c = Config::from_parts(&one, &BTreeMap::new()).unwrap();
        assert_eq!(
            c.channel_groundtruth(0).map(|g| g.url.as_str()),
            Some("https://pi5.example")
        );
        // ... or its own [channel.groundtruth].
        let own = format!(
            "[station]\nname = \"ferro-pi5\"\n[channel]\nfreq_hz = 438_650_000\n[channel.groundtruth]\n{gt}"
        );
        let c = Config::from_parts(&own, &BTreeMap::new()).unwrap();
        assert_eq!(
            c.channel_groundtruth(0).map(|g| g.url.as_str()),
            Some("https://pi5.example")
        );
        // Not both.
        let both = format!("{one}[channel.groundtruth]\n{gt}");
        let e = Config::from_parts(&both, &BTreeMap::new())
            .unwrap_err()
            .to_string();
        assert!(e.contains("channel.groundtruth.source: set either"), "{e}");
        // No ground truth: none.
        let off =
            Config::from_parts("[channel]\nfreq_hz = 438_650_000\n", &BTreeMap::new()).unwrap();
        assert!(off.channel_groundtruth(0).is_none());

        // A list: per channel only, validated under the channel's path.
        let list = format!(
            "[sdr]\ncenter_hz = 438_550_000\nsample_rate = 2_400_000\n\
             [[channel]]\nname = \"a\"\nfreq_hz = 438_650_000\n\
             [[channel]]\nname = \"b\"\nfreq_hz = 438_750_000\n[channel.groundtruth]\n{gt}tolerance_ms = 2000\n"
        );
        let c = Config::from_parts(&list, &BTreeMap::new()).unwrap();
        assert!(c.channel_groundtruth(0).is_none());
        assert_eq!(c.channel_groundtruth(1).map(|g| g.tolerance_ms), Some(2000));
        let e = Config::from_parts(&format!("{list}[groundtruth]\n{gt}"), &BTreeMap::new())
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("groundtruth.source: with a [[channel]] list"),
            "{e}"
        );
        let e = Config::from_parts(
            &list.replace("https://pi5.example", "pi5"),
            &BTreeMap::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("channel[1].groundtruth.url"), "{e}");
        // A top-level table without a source stays allowed with a list.
        let ok = format!("{list}[groundtruth]\ntolerance_ms = 1000\n");
        assert!(Config::from_parts(&ok, &BTreeMap::new()).is_ok());
    }

    #[test]
    fn record_defaults_env_and_ranges() {
        let c = Config::from_parts(HOME_DMR, &BTreeMap::new()).unwrap();
        assert!(!c.record.enabled, "off unless asked for");
        assert_eq!(c.record.dir, "/data/events");
        assert_eq!((c.record.retention_days, c.record.max_mb), (60, 500));
        assert_eq!((c.record.stats_interval_s, c.record.flush_s), (300, 300));
        let on = Config::from_parts(
            HOME_DMR,
            &env(&[
                ("RFWATCH_RECORD_ENABLED", "true"),
                ("RFWATCH_RECORD_MAX_MB", "50"),
            ]),
        )
        .unwrap();
        assert!(on.record.enabled);
        assert_eq!(on.record.max_mb, 50);
        for (k, v) in [
            ("retention_days", "0"),
            ("max_mb", "0"),
            ("stats_interval_s", "10"),
            ("flush_s", "1000"),
        ] {
            let text = format!("{HOME_DMR}\n[record]\n{k} = {v}\n");
            let e = Config::from_parts(&text, &BTreeMap::new()).unwrap_err();
            assert!(e.to_string().contains(&format!("record.{k}")), "{k}: {e}");
        }
        let empty = format!("{HOME_DMR}\n[record]\nenabled = true\ndir = \" \"\n");
        assert!(Config::from_parts(&empty, &BTreeMap::new()).is_err());
    }
}
