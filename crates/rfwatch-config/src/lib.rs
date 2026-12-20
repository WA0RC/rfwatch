//! RFWatch configuration.
//!
//! One RFWatch instance watches one channel with one SDR. The configuration
//! comes from a TOML file, and every scalar key can be overridden by an
//! environment variable named `RFWATCH_<SECTION>_<KEY>` (for example
//! `RFWATCH_SDR_GAIN_DB=12.5` or `RFWATCH_WEB_LISTEN=0.0.0.0:8090`).
//! Environment values are parsed as TOML scalars (integer, float, boolean),
//! falling back to a string.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

mod groundtruth;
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
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub station: Station,
    pub sdr: Sdr,
    pub channel: Channel,
    pub id: Id,
    pub decoder: Decoder,
    pub export: Export,
    pub web: Web,
    pub groundtruth: GroundTruth,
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
    /// Accepted `sdr.sample_rate` ranges (it must also be a multiple of [`AUDIO_RATE`]).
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
    /// Must be a multiple of 48 kHz inside the source's ranges ([`SourceKind::limits`]).
    pub sample_rate: u32,
    /// Fixed tuner gain in dB; `None` = tuner AGC (not recommended near transmitters).
    /// For `rtl_tcp`, checked against [`GAIN_DB_RANGE`] here; once `rtl_tcp` reports the
    /// tuner, it is snapped to the nearest step that tuner supports. For `soapy`, the
    /// overall gain (the driver distributes it), clamped to the device's range.
    pub gain_db: Option<f32>,
    /// Crystal correction in ppm.
    pub ppm: i32,
    /// Power the antenna port (bias tee, e.g. RTL-SDR Blog V3/V4) for an LNA or
    /// active antenna. Off unless set: `rtl_tcp -T` and command 0x0e are only
    /// sent when this is true. `rtl_tcp` only; for `soapy`, use the driver's setting
    /// in `settings` (e.g. `biastee` for rtlsdr, `bias_tx` for hackrf).
    pub bias_tee: bool,
    /// SoapySDR device string for `source = "soapy"`, e.g. `driver=hackrf,serial=...`
    /// or `driver=sdrplay`. Empty = the first device SoapySDR finds.
    pub args: String,
    /// SoapySDR RX antenna port (e.g. `Antenna A` on an RSPdx). Empty = driver default.
    pub antenna: String,
    /// Per-element gains in dB for `soapy` (e.g. `{ LNA = 16, VGA = 20 }` on a
    /// `HackRF`). When set, `gain_db` is not sent. Element names are the driver's.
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

impl Sdr {
    /// The file's sample format: `file_format`, else the one its extension names.
    #[must_use]
    pub fn resolved_file_format(&self) -> Option<FileFormat> {
        self.file_format
            .or_else(|| FileFormat::from_path(&self.file))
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
                "rtl_tcp only; for soapy set the driver's setting in sdr.settings (e.g. biastee = \"true\" for rtlsdr, bias_tx = \"true\" for hackrf)".into(),
            );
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
    pub freq_hz: u64,
    pub mode: Mode,
    /// Channel filter width.
    pub bandwidth_hz: u32,
    /// Carrier detection threshold above the learned noise floor.
    pub squelch_db: f32,
    /// A carrier must stay below the threshold this long before it counts as ended.
    pub hang_ms: u32,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            freq_hz: 0,
            mode: Mode::Auto,
            bandwidth_hz: 12_500,
            squelch_db: 10.0,
            hang_ms: 400,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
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
}

impl Default for Id {
    fn default() -> Self {
        Self {
            cw: true,
            cw_pitch_hz: 0,
            expected_interval_s: 0,
            min_samples: 6,
            grace_s: 60,
            beacon: true,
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
    /// How often metrics are pushed over OTLP.
    pub otlp_interval_s: u32,
    /// Serve Prometheus text metrics on `/metrics`.
    pub prometheus: bool,
}

impl Default for Export {
    fn default() -> Self {
        Self {
            stdout_json: true,
            otlp_endpoint: String::new(),
            otlp_interval_s: 30,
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
        let cfg: Config = toml::Value::Table(root)
            .try_into()
            .map_err(|e: toml::de::Error| Error::Parse(e.to_string()))?;
        let mut cfg = cfg;
        cfg.fill_defaults();
        let problems = cfg.validate();
        if problems.is_empty() {
            Ok(cfg)
        } else {
            Err(Error::Invalid(problems))
        }
    }

    /// Derived defaults that depend on other keys.
    fn fill_defaults(&mut self) {
        if self.sdr.center_hz == 0 && self.channel.freq_hz != 0 {
            // Default: tune 100 kHz below the channel, off the DC spike.
            self.sdr.center_hz = self.channel.freq_hz.saturating_sub(100_000);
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
        if !rate.is_multiple_of(AUDIO_RATE) {
            bad(
                "sdr.sample_rate",
                format!("{rate} must be a multiple of {AUDIO_RATE} (e.g. 960000 or 1152000)"),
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

        let f = self.channel.freq_hz;
        if limits.freq_hz.contains(&f) {
            let offset = f.abs_diff(self.sdr.center_hz);
            let usable = (u64::from(rate) / 2).saturating_sub(u64::from(self.channel.bandwidth_hz));
            if offset > usable {
                bad(
                    "sdr.center_hz",
                    format!(
                        "channel is {offset} Hz from the centre; at {rate} S/s keep it within {usable} Hz"
                    ),
                );
            }
        } else {
            bad(
                "channel.freq_hz",
                format!(
                    "{f} is outside the {} range {}-{} MHz (or not set)",
                    limits.hardware,
                    limits.freq_hz.start() / 1_000_000,
                    limits.freq_hz.end() / 1_000_000
                ),
            );
        }
        if !(6_250..=25_000).contains(&self.channel.bandwidth_hz) {
            bad("channel.bandwidth_hz", "must be 6250-25000".into());
        }
        if !(3.0..=40.0).contains(&self.channel.squelch_db) {
            bad("channel.squelch_db", "must be 3-40 dB".into());
        }
        if !(50..=5_000).contains(&self.channel.hang_ms) {
            bad("channel.hang_ms", "must be 50-5000 ms".into());
        }

        if self.id.cw_pitch_hz != 0 && !(300..=2_000).contains(&self.id.cw_pitch_hz) {
            bad("id.cw_pitch_hz", "0 (auto) or 300-2000 Hz".into());
        }
        if self.id.min_samples < 3 {
            bad("id.min_samples", "at least 3".into());
        }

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
        p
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
    /// entry (no shell). `gains` replaces `gain_db`; neither = AGC.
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
        if s.gains.is_empty() {
            if let Some(g) = s.gain_db {
                a.push("--gain".into());
                a.push(format!("{g}"));
            }
        } else {
            for (k, v) in &s.gains {
                a.push("--gain-element".into());
                a.push(format!("{k}={v}"));
            }
        }
        if !s.antenna.is_empty() {
            a.push("--antenna".into());
            a.push(s.antenna.clone());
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

    /// Arguments for DSD-neo reading our PCM over UDP and serving its API on loopback.
    #[must_use]
    pub fn dsd_neo_args(&self) -> Vec<String> {
        let mut a = vec![
            "-i".into(),
            format!("udp:127.0.0.1:{}", self.decoder.pcm_port),
            "-s".into(),
            AUDIO_RATE.to_string(),
            "-o".into(),
            "null".into(),
            "--api".into(),
            self.decoder.api_port.to_string(),
        ];
        if let Some(flag) = self.channel.mode.dsd_neo_flag() {
            a.push(flag.into());
        }
        a.extend(self.decoder.extra_args.iter().cloned());
        a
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
        let table = root
            .entry(section.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let toml::Value::Table(t) = table else {
            return Err(Error::Env {
                name: name.clone(),
                message: format!("[{section}] is not a table"),
            });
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
        assert_eq!(c.channel.mode, Mode::Dmr);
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
        assert_eq!(c.channel.freq_hz, 433_700_000);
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
            "[sdr]\nsample_rate = 1000000\ncenter_hz = 430000000\n[channel]\nfreq_hz = 438750000\n",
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
        let d = c.dsd_neo_args().join(" ");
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
            ("soapy", "2000000", false), // not a multiple of 48 kHz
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
}
