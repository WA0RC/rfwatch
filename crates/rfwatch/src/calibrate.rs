//! `rfwatch calibrate` (decision 32): measure the dongle's frequency error on a
//! reference carrier of known frequency and suggest `sdr.ppm`.
//!
//! It tunes the configured source (`rtl_tcp`, `soapy` or a `file` recording)
//! like `run` does, but centred `--tune-offset-hz` below the reference, collects
//! `--seconds` of the channel and measures the carrier with
//! [`rfwatch_dsp::calibrate`].
//!
//! # Sign convention
//!
//! `offset_hz = measured - reference`, the same sign as RFWatch's CFO: negative
//! means the dongle hears the reference low. librtlsdr computes its tuning with
//! the crystal at `nominal × (1 + ppm / 10⁶)` (`APPLY_PPM_CORR` in `librtlsdr.c`),
//! so a crystal running `e` ppm fast, corrected by `p`, tunes `(e - p)` ppm high
//! and every signal shows up `(e - p)` ppm low:
//!
//! ```text
//! offset_ppm = offset_hz / reference_hz × 10⁶ = -(e - p)
//! e (dongle_ppm) = p (applied_ppm) - offset_ppm      suggested sdr.ppm = round(e)
//! ```
//!
//! After applying the suggestion, readings at any frequency `f` keep a residual
//! offset of `(suggested - e) × f / 10⁶` Hz (CFO sign), because `rtl_tcp` takes
//! whole ppm: the dongle's remaining share of every CFO reading at `f`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use rfwatch_config::{Config, SourceKind, USABLE_SPAN};
use rfwatch_dsp::calibrate::{CarrierMeter, MAX_SEARCH_HZ, Measurement, MeterConfig};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::source::{Chunk, SourceCounters, SourceState};

/// Give up when no IQ has arrived after this long.
const NO_DATA_TIMEOUT: Duration = Duration::from_secs(30);
/// Accepted `--seconds`.
pub const SECONDS: std::ops::RangeInclusive<f64> = 3.0..=120.0;

/// Command-line options (see `Cmd::Calibrate`).
#[derive(Debug, Clone, PartialEq)]
pub struct Opts {
    /// Reference frequency.
    pub freq_hz: u64,
    pub seconds: f64,
    pub search_hz: f64,
    /// Live sources: tune this far below the reference (keeps the DC spike off it).
    pub tune_offset_hz: u32,
    /// Measure with this `sdr.ppm` instead of the configured one.
    pub ppm: Option<i32>,
    pub gain_db: Option<f32>,
    pub min_snr_db: f64,
    pub max_spread_hz: f64,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            freq_hz: 0,
            seconds: 20.0,
            search_hz: 10_000.0,
            tune_offset_hz: 100_000,
            ppm: None,
            gain_db: None,
            min_snr_db: 15.0,
            max_spread_hz: 3.0,
        }
    }
}

/// Expected residual at one configured channel after applying the suggestion.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChannelResidual {
    pub channel: String,
    pub freq_hz: u64,
    pub residual_hz: f64,
}

/// The `--json` document (docs/data-format.md, "calibrate").
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub ok: bool,
    /// Why the measurement was rejected (`ok = false`).
    pub reason: Option<String>,
    pub source: &'static str,
    pub reference_hz: u64,
    pub center_hz: u64,
    pub sample_rate: u32,
    pub seconds: f64,
    /// Measured carrier frequency (centre + baseband offset, nominal frame).
    pub measured_hz: f64,
    /// `measured_hz - reference_hz` (same sign as CFO).
    pub offset_hz: f64,
    pub offset_ppm: f64,
    /// `sdr.ppm` in force while measuring.
    pub applied_ppm: i32,
    /// The dongle's error with no correction: `applied_ppm - offset_ppm` (positive = crystal fast).
    pub dongle_ppm: f64,
    /// `round(dongle_ppm)`: the `sdr.ppm` to set.
    pub suggested_ppm: i32,
    /// `suggested_ppm - dongle_ppm`: the offset (CFO sign) still read with the
    /// suggestion applied, because `rtl_tcp` takes whole ppm.
    pub residual_ppm: f64,
    /// `residual_ppm` at the reference frequency.
    pub residual_hz: f64,
    /// `residual_ppm` at each configured channel: the dongle's share of every CFO
    /// reading there once the suggestion is applied.
    pub channels: Vec<ChannelResidual>,
    /// Carrier over the median noise bin (11.7 Hz bins), dB.
    pub snr_db: f64,
    /// Standard deviation of the one-second segment frequencies.
    pub spread_hz: f64,
    pub range_hz: f64,
    pub stderr_hz: f64,
    pub segments: usize,
    pub segments_used: usize,
    /// Strongest other line in the search window, dB relative to the carrier.
    pub second_line_db: Option<f64>,
    /// IQ chunks the source dropped (DSP too slow); each one is a gap.
    pub dropped_chunks: u64,
    /// `high`, `medium`, `low`, or `none` when rejected.
    pub confidence: &'static str,
}

impl Report {
    /// Turn a measurement into the suggestion. `checked` is the accept/reject verdict.
    #[must_use]
    pub fn new(
        cfg: &Config,
        reference_hz: u64,
        m: &Measurement,
        checked: Result<(), String>,
    ) -> Self {
        let reference = reference_hz as f64;
        let measured_hz = cfg.sdr.center_hz as f64 + m.freq_hz;
        let offset_hz = measured_hz - reference;
        let offset_ppm = offset_hz / reference * 1e6;
        let applied_ppm = cfg.sdr.ppm;
        let dongle_ppm = f64::from(applied_ppm) - offset_ppm;
        let suggested_ppm = dongle_ppm.round().clamp(-200.0, 200.0) as i32;
        let residual_ppm = f64::from(suggested_ppm) - dongle_ppm;
        let channels = cfg
            .plan()
            .into_iter()
            .map(|r| ChannelResidual {
                residual_hz: round3(residual_ppm * r.freq_hz as f64 / 1e6),
                channel: r.name,
                freq_hz: r.freq_hz,
            })
            .collect();
        let used = m.used();
        let ok = checked.is_ok();
        let frac = used as f64 / m.segments.len().max(1) as f64;
        let confidence = if !ok {
            "none"
        } else if m.snr_db >= 25.0 && m.spread_hz <= 0.5 && frac >= 0.9 {
            "high"
        } else if m.spread_hz <= 1.5 && frac >= 0.7 {
            "medium"
        } else {
            "low"
        };
        Self {
            ok,
            reason: checked.err(),
            source: source_name(cfg.sdr.source),
            reference_hz,
            center_hz: cfg.sdr.center_hz,
            sample_rate: cfg.sdr.sample_rate,
            seconds: round3(m.seconds),
            measured_hz: round3(measured_hz),
            offset_hz: round3(offset_hz),
            offset_ppm: round4(offset_ppm),
            applied_ppm,
            dongle_ppm: round4(dongle_ppm),
            suggested_ppm,
            residual_ppm: round4(residual_ppm),
            residual_hz: round3(residual_ppm * reference / 1e6),
            channels,
            snr_db: round3(m.snr_db),
            spread_hz: round3(m.spread_hz),
            range_hz: round3(m.range_hz),
            stderr_hz: round3(m.stderr_hz),
            segments: m.segments.len(),
            segments_used: used,
            second_line_db: m.second.map(|s| round3(s.1)),
            dropped_chunks: 0,
            confidence,
        }
    }

    /// Human-readable report.
    #[must_use]
    pub fn text(&self) -> String {
        use std::fmt::Write as _;
        let mut s = String::new();
        let _ = writeln!(
            s,
            "reference    {} Hz ({} source, centre {} Hz, {} S/s, {:.1} s)",
            self.reference_hz, self.source, self.center_hz, self.sample_rate, self.seconds
        );
        let _ = writeln!(s, "measured     {:.3} Hz", self.measured_hz);
        let _ = writeln!(
            s,
            "offset       {:+.3} Hz ({:+.4} ppm)   measured - reference, same sign as CFO",
            self.offset_hz, self.offset_ppm
        );
        let _ = writeln!(
            s,
            "quality      SNR {:.1} dB, spread {:.3} Hz (range {:.3} Hz, std error {:.3} Hz), {}/{} one-second segments used",
            self.snr_db,
            self.spread_hz,
            self.range_hz,
            self.stderr_hz,
            self.segments_used,
            self.segments
        );
        if self.dropped_chunks > 0 {
            let _ = writeln!(
                s,
                "warning      {} IQ chunks dropped (CPU too slow?)",
                self.dropped_chunks
            );
        }
        if let Some(r) = &self.reason {
            let _ = writeln!(s, "REJECTED     {r}");
            return s;
        }
        let _ = writeln!(
            s,
            "dongle       {:+.4} ppm with no correction ({}; measured with sdr.ppm = {})",
            self.dongle_ppm,
            if self.dongle_ppm >= 0.0 {
                "crystal fast, hears signals low"
            } else {
                "crystal slow, hears signals high"
            },
            self.applied_ppm
        );
        let _ = writeln!(
            s,
            "suggested    sdr.ppm = {}   (residual {:+.4} ppm: {:+.1} Hz here)",
            self.suggested_ppm, self.residual_ppm, self.residual_hz
        );
        for c in &self.channels {
            let _ = writeln!(
                s,
                "             residual at {} ({} Hz): {:+.1} Hz",
                c.channel, c.freq_hz, c.residual_hz
            );
        }
        let _ = writeln!(s, "confidence   {}", self.confidence);
        s
    }
}

fn source_name(s: SourceKind) -> &'static str {
    match s {
        SourceKind::RtlTcp => "rtl_tcp",
        SourceKind::File => "file",
        SourceKind::Soapy => "soapy",
    }
}

fn round3(x: f64) -> f64 {
    (x * 1e3).round() / 1e3
}

fn round4(x: f64) -> f64 {
    (x * 1e4).round() / 1e4
}

/// The config the measurement runs with: the reference `tune_offset_hz` above
/// the centre (live sources), the optional ppm/gain overrides, unpaced file replay.
pub fn tuned_config(cfg: &Config, o: &Opts) -> anyhow::Result<Config> {
    let mut c = cfg.clone();
    anyhow::ensure!(o.freq_hz > 0, "--freq is required");
    anyhow::ensure!(
        SECONDS.contains(&o.seconds),
        "--seconds must be within {}..{}",
        SECONDS.start(),
        SECONDS.end()
    );
    anyhow::ensure!(
        (100.0..=MAX_SEARCH_HZ).contains(&o.search_hz),
        "--search-hz must be within 100..{MAX_SEARCH_HZ}"
    );
    if let Some(p) = o.ppm {
        anyhow::ensure!((-200..=200).contains(&p), "--ppm must be within -200..200");
        c.sdr.ppm = p;
    }
    if o.gain_db.is_some() {
        c.sdr.gain_db = o.gain_db;
        c.sdr.gains.clear();
    }
    if c.sdr.source == SourceKind::File {
        c.sdr.realtime = false;
    } else {
        let limits = c.sdr.source.limits();
        anyhow::ensure!(
            limits.freq_hz.contains(&o.freq_hz),
            "--freq {} Hz is outside the {} range {}..{} Hz",
            o.freq_hz,
            limits.hardware,
            limits.freq_hz.start(),
            limits.freq_hz.end()
        );
        c.sdr.center_hz = o
            .freq_hz
            .checked_sub(u64::from(o.tune_offset_hz))
            .context("--tune-offset-hz is larger than --freq")?;
    }
    let offset = o.freq_hz as f64 - c.sdr.center_hz as f64;
    let span = USABLE_SPAN * f64::from(c.sdr.sample_rate);
    anyhow::ensure!(
        offset.abs() + o.search_hz <= span,
        "the reference ±--search-hz ({offset:+.0} ± {:.0} Hz from centre {} Hz) is outside the usable ±{span:.0} Hz at {} S/s{}",
        o.search_hz,
        c.sdr.center_hz,
        c.sdr.sample_rate,
        if c.sdr.source == SourceKind::File {
            "; is sdr.center_hz the recording's centre?"
        } else {
            "; lower --tune-offset-hz or --search-hz"
        }
    );
    anyhow::ensure!(
        offset.abs() > o.search_hz + 2_000.0,
        "the tuner's DC spike ({offset:+.0} Hz from the reference) falls inside ±--search-hz {:.0} Hz; {}",
        o.search_hz,
        if c.sdr.source == SourceKind::File {
            "record with the centre off the reference, or lower --search-hz"
        } else {
            "raise --tune-offset-hz or lower --search-hz"
        }
    );
    Ok(c)
}

/// Collect the channel and measure it. With `rtl_tcp`, a local server is started
/// as for `run` (`sdr.run_rtl_tcp`); the dongle must not be in use by a running instance.
pub async fn measure(cfg: Config, o: &Opts) -> anyhow::Result<Report> {
    let cfg = Arc::new(cfg);
    let mut meter = CarrierMeter::new(MeterConfig {
        sample_rate: cfg.sdr.sample_rate,
        offset_hz: o.freq_hz as f64 - cfg.sdr.center_hz as f64,
        search_hz: o.search_hz,
    });
    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Chunk>(64);
    let (state_tx, mut state_rx) = mpsc::channel::<SourceState>(16);
    let counters = Arc::new(SourceCounters::default());
    crate::spawn_source(&cfg, chunk_tx, state_tx, &counters);
    tracing::info!(
        reference_hz = o.freq_hz,
        center_hz = cfg.sdr.center_hz,
        ppm = cfg.sdr.ppm,
        seconds = o.seconds,
        "calibrating"
    );
    // The meter drops its first 0.3 s while its filters fill: collect that on
    // top, so `--seconds N` gives N one-second segments.
    let want = o.seconds + 0.4;
    let no_data = tokio::time::sleep(NO_DATA_TIMEOUT);
    tokio::pin!(no_data);
    let mut got_data = false;
    let mut last_down: Option<String> = None;
    let mut states_open = true;
    loop {
        tokio::select! {
            c = chunk_rx.recv() => match c {
                Some(Chunk::Reset(_)) => meter.reset(),
                Some(Chunk::Data { format, bytes }) => {
                    got_data = true;
                    meter.push(format, &bytes);
                    if meter.seconds() >= want {
                        break;
                    }
                }
                Some(Chunk::Eof) | None => break,
            },
            s = state_rx.recv(), if states_open => match s {
                Some(SourceState::Down(msg)) => {
                    if got_data {
                        tracing::warn!(%msg, "source down; restarting the measurement when it returns");
                    }
                    last_down = Some(msg);
                }
                Some(_) => {}
                None => states_open = false,
            },
            () = &mut no_data, if !got_data => {
                anyhow::bail!(
                    "no IQ data within {} s{}. If RFWatch is running on this dongle, stop it first (the dongle opens once), or point sdr.rtl_tcp at a remote rtl_tcp (sdr.run_rtl_tcp = false)",
                    NO_DATA_TIMEOUT.as_secs(),
                    last_down.map_or_default(|m| format!(" (last error: {m})"))
                );
            }
        }
    }
    // Keep the channel open: a file replay still sending would log its send
    // failing as an error. It waits on the full channel until the runtime stops.
    tokio::spawn(async move {
        let _open = chunk_rx;
        std::future::pending::<()>().await;
    });
    let m = meter.measure(o.min_snr_db).with_context(|| {
        format!(
            "only {:.1} s of IQ before the source ended; need at least 1.5 s{}",
            meter.seconds(),
            last_down.map_or_default(|m| format!(" (last error: {m})"))
        )
    })?;
    if meter.seconds() + 0.5 < o.seconds {
        tracing::warn!(
            seconds = meter.seconds(),
            "the recording ended before --seconds; measured what there was"
        );
    }
    let checked = m
        .check(o.min_snr_db, o.max_spread_hz)
        .map_err(|e| e.to_string());
    let mut r = Report::new(&cfg, o.freq_hz, &m, checked);
    r.dropped_chunks = counters
        .dropped_chunks
        .load(std::sync::atomic::Ordering::Relaxed);
    Ok(r)
}

/// The subcommand: measure, print (text or JSON), fail on a rejected measurement.
pub fn run(cfg: &Config, o: &Opts, json: bool) -> anyhow::Result<()> {
    let tuned = tuned_config(cfg, o)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let report = rt.block_on(measure(tuned, o));
    // Kills a local rtl_tcp / Soapy helper (kill_on_drop) without waiting on its restart loop.
    rt.shutdown_timeout(Duration::from_secs(2));
    let report = report?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", report.text());
    }
    match &report.reason {
        Some(r) => anyhow::bail!("calibration rejected: {r}"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rfwatch_dsp::IqFormat;
    use rfwatch_dsp::calibrate::Segment;
    use rfwatch_dsp::synth::{Burst, MultiSynth, SynthChannel};
    use std::collections::BTreeMap;

    const NOAA: u64 = 162_550_000;

    fn cfg(extra: &str) -> Config {
        Config::from_parts(
            &format!("[sdr]\ncenter_hz = 438500000\n{extra}\n[channel]\nfreq_hz = 438600000\n"),
            &BTreeMap::new(),
        )
        .unwrap()
    }

    fn measurement(freq_hz: f64) -> Measurement {
        Measurement {
            freq_hz,
            coarse_hz: freq_hz,
            snr_db: 40.0,
            second: None,
            spread_hz: 0.01,
            range_hz: 0.03,
            stderr_hz: 0.003,
            segments: vec![
                Segment {
                    freq_hz,
                    snr_db: 50.0,
                    used: true,
                };
                10
            ],
            seconds: 10.0,
        }
    }

    #[test]
    fn sign_convention() {
        // A dongle 0.684 ppm fast hears a 162.55 MHz reference 111.2 Hz low.
        let mut c = cfg("");
        c.sdr.center_hz = NOAA - 100_000;
        let low = 0.684 * NOAA as f64 / 1e6;
        let r = Report::new(&c, NOAA, &measurement(100_000.0 - low), Ok(()));
        assert!(
            r.offset_hz < 0.0 && (r.offset_hz + low).abs() < 1e-3,
            "{r:?}"
        );
        assert!((r.offset_ppm + 0.684).abs() < 1e-4);
        assert!(
            (r.dongle_ppm - 0.684).abs() < 1e-4,
            "positive = crystal fast"
        );
        assert_eq!(r.suggested_ppm, 1);
        assert!((r.residual_ppm - 0.316).abs() < 1e-4);
        assert!((r.residual_hz - 0.316 * 162.55).abs() < 0.01);
        // At the 438.6 MHz channel the integer step leaves 0.316 ppm = 138.6 Hz.
        assert_eq!(r.channels.len(), 1);
        assert!((r.channels[0].residual_hz - 138.6).abs() < 0.1, "{r:?}");
        assert_eq!(r.confidence, "high");
        assert!(r.text().contains("sdr.ppm = 1"), "{}", r.text());

        // The same dongle measured with sdr.ppm = 3 already applied: overcorrected
        // by 2.316 ppm, it hears the reference high. The suggestion doesn't change.
        c.sdr.ppm = 3;
        let high = (3.0 - 0.684) * NOAA as f64 / 1e6;
        let r = Report::new(&c, NOAA, &measurement(100_000.0 + high), Ok(()));
        assert!(r.offset_hz > 0.0);
        assert!((r.dongle_ppm - 0.684).abs() < 1e-4);
        assert_eq!((r.applied_ppm, r.suggested_ppm), (3, 1));

        // A slow crystal: negative ppm.
        c.sdr.ppm = 0;
        let r = Report::new(&c, NOAA, &measurement(100_000.0 + 7.6 * 162.55), Ok(()));
        assert_eq!(r.suggested_ppm, -8);
    }

    #[test]
    fn rejected_report_says_why_and_suggests_nothing_trustworthy() {
        let c = cfg("");
        let r = Report::new(&c, NOAA, &measurement(0.0), Err("no carrier".into()));
        assert!(!r.ok && r.confidence == "none");
        let t = r.text();
        assert!(
            t.contains("REJECTED     no carrier") && !t.contains("suggested"),
            "{t}"
        );
        let j = serde_json::to_value(&r).unwrap();
        assert_eq!(j["ok"], false);
        assert_eq!(j["reason"], "no carrier");
    }

    #[test]
    fn live_sources_tune_below_the_reference() {
        let o = Opts {
            freq_hz: NOAA,
            ppm: Some(-2),
            gain_db: Some(20.0),
            ..Opts::default()
        };
        let t = tuned_config(&cfg("ppm = 5\ngain_db = 0"), &o).unwrap();
        assert_eq!(t.sdr.center_hz, NOAA - 100_000);
        assert_eq!((t.sdr.ppm, t.sdr.gain_db), (-2, Some(20.0)));
        assert!(t.rtl_tcp_args().contains(&(NOAA - 100_000).to_string()));
        // Too close to DC, outside the span, bad options.
        for bad in [
            Opts {
                tune_offset_hz: 5_000,
                ..o.clone()
            },
            Opts {
                tune_offset_hz: 400_000,
                ..o.clone()
            },
            Opts {
                seconds: 1.0,
                ..o.clone()
            },
            Opts {
                ppm: Some(500),
                ..o.clone()
            },
            Opts {
                freq_hz: 5_000_000,
                ..o.clone()
            },
            Opts {
                freq_hz: 0,
                ..o.clone()
            },
        ] {
            assert!(tuned_config(&cfg(""), &bad).is_err(), "{bad:?}");
        }
    }

    /// A recording of a reference at `NOAA` heard by a dongle `dongle_ppm` fast,
    /// corrected by `applied_ppm`, centred 100 kHz below the reference.
    fn recording(rate: u32, dongle_ppm: f64, applied_ppm: i32, path: &std::path::Path) {
        let seen = -(dongle_ppm - f64::from(applied_ppm)) * NOAA as f64 / 1e6;
        let s = MultiSynth {
            sample_rate: rate,
            total_s: 4.0,
            noise: 0.15,
            seed: 21,
            channels: vec![SynthChannel {
                offset_hz: 100_000.0,
                bursts: vec![Burst {
                    start_s: 0.0,
                    dur_s: 5.0,
                    cw: None,
                    cfo_hz: seen,
                    amplitude: 0.2,
                    fsk4: None,
                }],
            }],
        };
        let mut bytes = Vec::new();
        s.render_as(IqFormat::Cu8, |b| bytes.extend_from_slice(b));
        std::fs::write(path, bytes).unwrap();
    }

    fn file_cfg(rate: u32, path: &std::path::Path, ppm: i32) -> Config {
        let mut env = BTreeMap::new();
        env.insert("RFWATCH_SDR_SOURCE".into(), "file".into());
        env.insert("RFWATCH_SDR_FILE".into(), path.display().to_string());
        env.insert("RFWATCH_SDR_SAMPLE_RATE".into(), rate.to_string());
        env.insert("RFWATCH_SDR_CENTER_HZ".into(), (NOAA - 100_000).to_string());
        env.insert("RFWATCH_SDR_PPM".into(), ppm.to_string());
        Config::from_parts("[channel]\nfreq_hz = 162500000\n", &env).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn suggested_ppm_cancels_the_offset_on_a_rerun() {
        // 960k is a multiple of 48 kHz; 1.024M runs the fractional resampler.
        for (rate, dongle) in [(960_000u32, 12.4f64), (1_024_000, -3.7)] {
            let dir = std::env::temp_dir();
            let path = dir.join(format!("rfwatch-cal-{}-{rate}.cu8", std::process::id()));
            let o = Opts {
                freq_hz: NOAA,
                seconds: 3.0,
                ..Opts::default()
            };
            recording(rate, dongle, 0, &path);
            let c = tuned_config(&file_cfg(rate, &path, 0), &o).unwrap();
            let r = measure(c, &o).await.unwrap();
            assert!(r.ok, "{r:?}");
            assert!((r.dongle_ppm - dongle).abs() < 0.002, "{rate}: {r:?}");
            let p = r.suggested_ppm;
            assert_eq!(p, dongle.round() as i32);

            // Re-record with the suggestion applied and measure with it in the config.
            recording(rate, dongle, p, &path);
            let c = tuned_config(&file_cfg(rate, &path, p), &o).unwrap();
            let r2 = measure(c, &o).await.unwrap();
            std::fs::remove_file(&path).ok();
            assert!(r2.ok, "{r2:?}");
            assert!(
                r2.offset_ppm.abs() <= 0.5 && (r2.offset_ppm - r.residual_ppm).abs() < 0.002,
                "{rate}: residual {} ppm predicted, {} measured",
                r.residual_ppm,
                r2.offset_ppm
            );
            assert_eq!(r2.suggested_ppm, p, "stable on a re-run");
            assert!((r2.dongle_ppm - dongle).abs() < 0.002);
        }
    }

    #[tokio::test]
    async fn short_file_is_an_error_not_a_guess() {
        let path =
            std::env::temp_dir().join(format!("rfwatch-cal-short-{}.cu8", std::process::id()));
        std::fs::write(&path, vec![127u8; 960_000]).unwrap(); // 0.5 s
        let o = Opts {
            freq_hz: NOAA,
            seconds: 3.0,
            ..Opts::default()
        };
        let c = tuned_config(&file_cfg(960_000, &path, 0), &o).unwrap();
        let e = measure(c, &o).await.unwrap_err();
        std::fs::remove_file(&path).ok();
        assert!(e.to_string().contains("only 0.5 s"), "{e}");
    }

    /// A fake `rtl_tcp`: greets as an R820T, records the tuning commands, and
    /// streams a carrier that sits where a dongle `dongle_ppm` fast would hear it.
    #[tokio::test(flavor = "multi_thread")]
    async fn rtl_tcp_source_is_tuned_and_measured() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let rate = 960_000u32;
        let dongle = 2.3;
        let path = std::env::temp_dir().join(format!("rfwatch-cal-tcp-{}.cu8", std::process::id()));
        recording(rate, dongle, 0, &path);
        let iq = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<[u8; 5]>();
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let (mut rd, mut wr) = s.into_split();
            tokio::spawn(async move {
                let mut c = [0u8; 5];
                while rd.read_exact(&mut c).await.is_ok() {
                    let _ = cmd_tx.send(c);
                }
            });
            wr.write_all(b"RTL0\0\0\0\x05\0\0\0\x1d").await.unwrap();
            // About half real time, so a slow debug build doesn't drop chunks.
            for chunk in iq.chunks(32_768) {
                if wr.write_all(chunk).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            // Then silence until the client gives up.
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let mut env = BTreeMap::new();
        env.insert("RFWATCH_SDR_RUN_RTL_TCP".into(), "false".into());
        env.insert("RFWATCH_SDR_RTL_TCP".into(), addr.to_string());
        let c = Config::from_parts("[channel]\nfreq_hz = 438600000\n", &env).unwrap();
        let o = Opts {
            freq_hz: NOAA,
            seconds: 3.0,
            ..Opts::default()
        };
        let r = measure(tuned_config(&c, &o).unwrap(), &o).await.unwrap();
        assert!(r.ok, "{r:?}");
        assert_eq!(r.source, "rtl_tcp");
        assert_eq!(r.center_hz, NOAA - 100_000);
        assert!((r.dongle_ppm - dongle).abs() < 0.01, "{r:?}");
        assert_eq!(r.suggested_ppm, 2);
        assert_eq!(r.dropped_chunks, 0);
        let mut cmds = Vec::new();
        while let Ok(c) = cmd_rx.try_recv() {
            cmds.push(c);
        }
        let freq = cmds.iter().find(|c| c[0] == 0x01).expect("SET_FREQ");
        assert_eq!(
            u64::from(u32::from_be_bytes([freq[1], freq[2], freq[3], freq[4]])),
            NOAA - 100_000
        );
    }
}
