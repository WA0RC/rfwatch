//! RFWatch: receive-only over-the-air monitor for repeater and hotspot channels
//! (one or several per SDR).

mod analyze;
mod calibrate;
mod decoder;
mod event;
mod export;
mod groundtruth;
mod idgap;
mod monitor;
mod pipeline;
mod query;
mod record;
mod source;
mod timefmt;
mod web;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clap::{Parser, Subcommand};
use rfwatch_config::{Config, SourceKind};
use rfwatch_dsp::ReceiverConfig;
use tokio::sync::{broadcast, mpsc};

use crate::decoder::DecoderMsg;
use crate::event::Event;
use crate::monitor::Monitor;
use crate::pipeline::PipeMsg;
use crate::source::SourceState;
use crate::timefmt::now_unix;

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Receive-only over-the-air monitor for repeaters and hotspots"
)]
struct Cli {
    /// Config file (TOML). Every key can also be set as RFWATCH_<SECTION>_<KEY>.
    #[arg(long, env = "RFWATCH_CONFIG", default_value = "/config/rfwatch.toml")]
    config: PathBuf,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Run the monitor (default).
    Run {
        /// With `sdr.source = "file"`: exit once the file has been processed.
        #[arg(long)]
        exit_at_eof: bool,
    },
    /// Validate the configuration and print it as TOML (channels as a `[[channel]]`
    /// list), followed by the channel plan and any warnings as `#` comments.
    CheckConfig,
    /// Print the `rtl_tcp` arguments for this config, one per line (used by the container).
    RtlTcpArgs,
    /// Print the `rfwatch-soapy-rx` arguments for this config, one per line.
    SoapyArgs,
    /// Measure the dongle's frequency error on a reference carrier of known frequency
    /// (NOAA weather radio, a GPSDO-locked generator, a trusted transmitter) and print
    /// the `sdr.ppm` and `sdr.ppm_fine` to set. Uses the configured source; stop a running instance on
    /// the same dongle first. Offset sign = CFO sign: negative = heard low = crystal fast.
    Calibrate {
        /// Reference frequency in Hz (e.g. 162550000).
        #[arg(long = "freq")]
        freq_hz: u64,
        /// Seconds to measure (3-120).
        #[arg(long, default_value_t = 20.0)]
        seconds: f64,
        /// How far from --freq the carrier may be heard (dongle error plus reference error), Hz.
        #[arg(long, default_value_t = 10_000.0)]
        search_hz: f64,
        /// Live sources: tune this far below --freq, Hz (keeps the DC spike off the reference).
        #[arg(long, default_value_t = 100_000)]
        tune_offset_hz: u32,
        /// Measure with this `sdr.ppm` instead of the configured one (e.g. to check a suggestion).
        #[arg(long, allow_hyphen_values = true)]
        ppm: Option<i32>,
        /// Measure with this `sdr.ppm_fine` (software, -1..1) instead of the configured one.
        #[arg(long, allow_hyphen_values = true)]
        ppm_fine: Option<f64>,
        /// Tuner gain for the measurement, dB (default: `sdr.gain_db`).
        #[arg(long)]
        gain_db: Option<f32>,
        /// Reject below this carrier SNR (dB over the median 11.7 Hz bin).
        #[arg(long, default_value_t = 15.0)]
        min_snr_db: f64,
        /// Reject when the one-second segments spread more than this, Hz (standard deviation).
        #[arg(long, default_value_t = 3.0)]
        max_spread_hz: f64,
        /// Print the result as JSON (docs/data-format.md).
        #[arg(long)]
        json: bool,
    },
    /// Characterise the channel(s) from the event log (`[record]`) or a running
    /// instance, and recommend `[id]`, squelch and alert settings (decision 39).
    /// Record for 1-2 weeks first; with less it says how many more days it needs.
    Analyze {
        /// Log directory (default: `record.dir`).
        #[arg(long)]
        dir: Option<String>,
        /// A running instance, `http://host:port`: its `/api/v1/history` (what the
        /// in-memory ring still holds).
        #[arg(long)]
        url: Option<String>,
        /// With `--url`: fetch the instance's own analysis of its log
        /// (`/api/v1/analysis`, a few kB) instead of its events.
        #[arg(long, requires = "url")]
        remote: bool,
        /// Start of the window (RFC 3339 or Unix seconds).
        #[arg(long, value_parser = parse_time_arg)]
        since: Option<f64>,
        /// End of the window (exclusive).
        #[arg(long, value_parser = parse_time_arg)]
        until: Option<f64>,
        /// The last N days (instead of `--since`).
        #[arg(long, conflicts_with = "since")]
        days: Option<f64>,
        /// Hours east of UTC for the hour-of-day and weekday profiles (e.g. -6).
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        utc_offset_h: i32,
        /// Documented ID behaviour (`[[rule]]` tables) to compare with.
        #[arg(long)]
        rules: Option<String>,
        /// Print the report as JSON (docs/data-format.md).
        #[arg(long)]
        json: bool,
        /// Also write the JSON report to this file (e.g. /data/analysis.json).
        #[arg(long)]
        out: Option<String>,
    },
    /// Write a synthetic hotspot recording (cu8) for this config's channel(s): a CW ID
    /// every `--id-every` seconds and a carrier between every other pair. For demos and tests.
    Synth {
        #[arg(long)]
        out: PathBuf,
        /// Sample format: cu8, cs8, cs16 or cf32 (default: from the `--out` extension, else cu8).
        #[arg(long)]
        format: Option<rfwatch_dsp::IqFormat>,
        #[arg(long, default_value_t = 120.0)]
        seconds: f64,
        #[arg(long, default_value_t = 30.0)]
        id_every: f64,
        /// Multi-channel recording (repeatable): `FREQ_HZ[,CALLSIGN[,CFO_HZ[,ID_EVERY_S[,FIRST_S]]]]`,
        /// tuned to `sdr.center_hz`. Defaults: station callsign, 180 Hz, `--id-every`,
        /// first ID staggered by 1.5 s per channel. Without it, the config's channel(s).
        #[arg(long = "channel", value_name = "SPEC")]
        channels: Vec<rfwatch_dsp::synth::ChannelSpec>,
    },
}

#[allow(clippy::too_many_lines)] // one arm per subcommand
fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("RFWATCH_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let path = cli.config.exists().then_some(cli.config.as_path());
    let cfg = Config::load(path)?;
    match cli.cmd.unwrap_or(Cmd::Run { exit_at_eof: false }) {
        Cmd::CheckConfig => {
            println!(
                "{}",
                toml::to_string_pretty(&cfg).unwrap_or_else(|_| format!("{cfg:#?}"))
            );
            print!("{}", plan_text(&cfg));
            Ok(())
        }
        Cmd::RtlTcpArgs => {
            for a in cfg.rtl_tcp_args() {
                println!("{a}");
            }
            Ok(())
        }
        Cmd::SoapyArgs => {
            for a in cfg.soapy_args() {
                println!("{a}");
            }
            Ok(())
        }
        Cmd::Synth {
            out,
            format,
            seconds,
            id_every,
            channels,
        } => {
            let format = format
                .or_else(|| {
                    rfwatch_config::FileFormat::from_path(&out.to_string_lossy())
                        .map(source::iq_format)
                })
                .unwrap_or_default();
            write_synth(&cfg, &out, format, seconds, id_every, &channels)
        }
        Cmd::Calibrate {
            freq_hz,
            seconds,
            search_hz,
            tune_offset_hz,
            ppm,
            ppm_fine,
            gain_db,
            min_snr_db,
            max_spread_hz,
            json,
        } => calibrate::run(
            &cfg,
            &calibrate::Opts {
                freq_hz,
                seconds,
                search_hz,
                tune_offset_hz,
                ppm,
                ppm_fine,
                gain_db,
                min_snr_db,
                max_spread_hz,
            },
            json,
        ),
        Cmd::Analyze {
            dir,
            url,
            remote,
            since,
            until,
            days,
            utc_offset_h,
            rules,
            json,
            out,
        } => analyze::run(
            &cfg,
            &analyze::Opts {
                dir,
                url,
                remote,
                since,
                until,
                days,
                utc_offset_h,
                rules,
                json,
                out,
            },
        ),
        Cmd::Run { exit_at_eof } => {
            if path.is_none() {
                tracing::warn!(config = %cli.config.display(), "config file not found; using defaults + environment");
            }
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(run(cfg, exit_at_eof))
        }
    }
}

fn parse_time_arg(s: &str) -> Result<f64, String> {
    query::parse_time(s).ok_or_else(|| format!("'{s}' is not RFC 3339 or Unix seconds"))
}

/// The `synth` subcommand: one channel from the config, or several from `--channel`.
fn write_synth(
    cfg: &Config,
    out: &std::path::Path,
    format: rfwatch_dsp::IqFormat,
    seconds: f64,
    id_every: f64,
    channels: &[rfwatch_dsp::synth::ChannelSpec],
) -> anyhow::Result<()> {
    use rfwatch_dsp::synth::{MultiSynth, Synth, SynthChannel};
    use std::io::Write as _;
    let call = if cfg.station.callsign.is_empty() {
        "N0CALL"
    } else {
        &cfg.station.callsign
    };
    let centre = cfg.sdr.center_hz as f64;
    // A [[channel]] list without --channel: one hotspot per configured channel.
    let from_cfg: Vec<rfwatch_dsp::synth::ChannelSpec> =
        if channels.is_empty() && cfg.channels.len() > 1 {
            (0..cfg.channels.len())
                .map(|i| rfwatch_dsp::synth::ChannelSpec {
                    freq_hz: cfg.channels[i].freq_hz,
                    callsign: Some(cfg.channel_callsign(i)).filter(|c| !c.is_empty()),
                    cfo_hz: None,
                    id_every_s: None,
                    first_s: None,
                })
                .collect()
        } else {
            Vec::new()
        };
    let channels = if from_cfg.is_empty() {
        channels
    } else {
        &from_cfg
    };
    let synth = if channels.is_empty() {
        let s = Synth::hotspot(
            cfg.sdr.sample_rate,
            cfg.channel().freq_hz as f64 - centre,
            seconds,
            id_every,
            call,
        );
        MultiSynth {
            sample_rate: s.sample_rate,
            total_s: s.total_s,
            noise: s.noise,
            seed: s.seed,
            channels: vec![SynthChannel {
                offset_hz: s.offset_hz,
                bursts: s.bursts,
            }],
        }
    } else {
        let half = f64::from(cfg.sdr.sample_rate) / 2.0;
        let mut chans = Vec::new();
        for (i, c) in channels.iter().enumerate() {
            let offset = c.freq_hz as f64 - centre;
            anyhow::ensure!(
                offset.abs() < half,
                "--channel {}: {offset} Hz from sdr.center_hz is outside ±{half} Hz",
                c.freq_hz
            );
            chans.push(SynthChannel::hotspot(
                offset,
                seconds,
                c.id_every_s.unwrap_or(id_every),
                c.callsign.as_deref().unwrap_or(call),
                c.cfo_hz.unwrap_or(180.0),
                c.first_s.unwrap_or(2.0 + 1.5 * i as f64),
            ));
        }
        // Keep the summed peak inside full scale.
        let amp = (0.8 / chans.len() as f64).min(0.4);
        for b in chans.iter_mut().flat_map(|c| c.bursts.iter_mut()) {
            b.amplitude = amp;
        }
        MultiSynth {
            sample_rate: cfg.sdr.sample_rate,
            total_s: seconds,
            noise: 0.02,
            seed: 7,
            channels: chans,
        }
    };
    let mut w = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut err = None;
    synth.render_as(format, |b| {
        if err.is_none() {
            err = w.write_all(b).err();
        }
    });
    if let Some(e) = err {
        return Err(e.into());
    }
    w.flush()?;
    let bursts: usize = synth.channels.iter().map(|c| c.bursts.len()).sum();
    eprintln!(
        "wrote {} ({format}, {} channel(s), {bursts} bursts)",
        out.display(),
        synth.channels.len()
    );
    Ok(())
}

/// One receiver per configured channel, in config order.
fn receiver_configs(cfg: &Config) -> Vec<ReceiverConfig> {
    (0..cfg.channels.len())
        .map(|i| {
            let c = &cfg.channels[i];
            let id = cfg.channel_id(i);
            ReceiverConfig {
                sample_rate: cfg.sdr.sample_rate,
                // Includes the software fine correction (decision 33); exactly
                // `freq_hz - center_hz` when `sdr.ppm_fine` is 0.
                offset_hz: cfg.mixer_offset_hz(c.freq_hz),
                bandwidth_hz: c.bandwidth_hz,
                squelch_db: c.squelch_db,
                hang_ms: c.hang_ms,
                cw: id.cw,
                cw_pitch_hz: (id.cw_pitch_hz > 0).then_some(id.cw_pitch_hz as f32),
            }
        })
        .collect()
}

/// The channel plan and warnings as TOML comments (for `check-config`).
fn plan_text(cfg: &Config) -> String {
    use std::fmt::Write as _;
    let mut s = format!(
        "# Channel plan: centre {} Hz, {} S/s, usable +-{:.0} Hz\n",
        cfg.sdr.center_hz,
        cfg.sdr.sample_rate,
        rfwatch_config::USABLE_SPAN * f64::from(cfg.sdr.sample_rate)
    );
    for r in cfg.plan() {
        let _ = writeln!(
            s,
            "#   {:<12} {:>11} Hz {:<5} offset {:>+8} Hz, edge margin {:>7} Hz, nearest {}, decoder {}",
            r.name,
            r.freq_hz,
            r.mode.as_str(),
            r.offset_hz,
            r.edge_margin_hz,
            r.neighbour_hz
                .map_or_else(|| "-".to_string(), |d| format!("{d} Hz")),
            r.ports
                .map_or_else(|| "none".to_string(), |(p, a)| format!("pcm {p} api {a}")),
        );
    }
    for w in cfg.warnings() {
        let _ = writeln!(s, "# warning: {w}");
    }
    s
}

/// Start the SDR source task.
fn spawn_source(
    cfg: &Arc<Config>,
    chunks: mpsc::Sender<source::Chunk>,
    state: mpsc::Sender<SourceState>,
    counters: &Arc<source::SourceCounters>,
) {
    match cfg.sdr.source {
        SourceKind::RtlTcp => {
            if cfg.sdr.run_rtl_tcp {
                tokio::spawn(source::run_rtl_tcp_server(
                    cfg.sdr.rtl_tcp_path.clone(),
                    cfg.rtl_tcp_args(),
                ));
            }
            tokio::spawn(source::run_rtl_tcp(
                Arc::clone(cfg),
                chunks,
                state,
                Arc::clone(counters),
            ));
        }
        SourceKind::Soapy => {
            tokio::spawn(source::run_soapy(
                Arc::clone(cfg),
                chunks,
                state,
                Arc::clone(counters),
            ));
        }
        SourceKind::File => {
            let c = Arc::clone(cfg);
            tokio::spawn(async move {
                if let Err(e) = source::run_file(c, chunks, state).await {
                    tracing::error!(error = %e, "file source failed");
                }
            });
        }
    }
}

fn apply_stats(m: &mut Monitor, cfg: &Config, stats: &[rfwatch_dsp::RxStats], t0: f64, now: f64) {
    let Some(s) = stats.first() else { return };
    m.set_adc_counts(t0, s.samples, s.clipped);
    for (i, c) in stats.iter().enumerate() {
        m.apply_rx_stats(i, c);
    }
    m.sdr.last_data = Some(now);
    m.sample_signal(now);
    let paced = cfg.sdr.source == SourceKind::RtlTcp || cfg.sdr.realtime;
    m.sdr.stream_lag_s = if paced {
        (now - t0 - s.stream_s).max(0.0)
    } else {
        0.0
    };
}

fn source_state(m: &mut Monitor, s: &SourceState, now: f64) -> Vec<Event> {
    let was = m.sdr.up;
    match s {
        SourceState::Tuner(t) => {
            m.sdr.tuner = Some(t.tuner.name().to_string());
            m.sdr.gain_requested_db = t.requested_gain_db;
            m.sdr.gain_db = t.gain_db();
            m.sdr.bias_tee = t.bias_tee;
            return Vec::new();
        }
        SourceState::Device(d) => {
            m.sdr.tuner = Some(d.hardware.clone());
            m.sdr.driver = Some(d.driver.clone());
            m.sdr.antenna = (!d.antenna.is_empty()).then(|| d.antenna.clone());
            m.sdr.iq_format = Some(d.format.to_string());
            m.sdr.gain_requested_db = d.requested_gain_db;
            m.sdr.gain_db = d.gain_db;
            m.sdr.bias_tee = false;
            return Vec::new();
        }
        SourceState::Up => {
            m.sdr.up = true;
            m.sdr.message = None;
        }
        SourceState::Down(msg) => {
            tracing::warn!(%msg, "SDR source down");
            m.sdr.up = false;
            m.sdr.message = Some(msg.clone());
        }
    }
    if was == m.sdr.up {
        return Vec::new();
    }
    m.sdr.since = Some(now);
    let name = if m.sdr.up { "sdr_up" } else { "sdr_down" };
    vec![m.stats_event(now).with("change", name)]
}

fn decoder_msg(m: &mut Monitor, ch: usize, msg: DecoderMsg, now: f64) -> Vec<Event> {
    match msg {
        DecoderMsg::Up => {
            m.set_decoder(ch, None);
            Vec::new()
        }
        DecoderMsg::Down(s) => {
            m.set_decoder(ch, Some(s));
            Vec::new()
        }
        DecoderMsg::Call(d) => m.on_decoded(ch, d, now),
    }
}

#[allow(clippy::too_many_lines)] // all task wiring in one place
async fn run(cfg: Config, exit_at_eof: bool) -> anyhow::Result<()> {
    let cfg = Arc::new(cfg);
    let start = now_unix();
    let monitor = Arc::new(Mutex::new(Monitor::new(&cfg, start)));
    let (events_tx, _) = broadcast::channel::<Event>(1024);

    // SDR source -> DSP thread -> events.
    let (chunk_tx, chunk_rx) = mpsc::channel(64);
    let (state_tx, mut state_rx) = mpsc::channel::<SourceState>(16);
    let counters = Arc::new(source::SourceCounters::default());
    spawn_source(&cfg, chunk_tx, state_tx, &counters);

    for w in cfg.warnings() {
        tracing::warn!(%w, "channel plan");
    }
    let rx_cfgs = receiver_configs(&cfg);
    let decoders: Vec<usize> = (0..cfg.channels.len())
        .filter(|&i| cfg.decoder_on(i))
        .collect();
    let pcm_ports: Vec<Option<u16>> = (0..cfg.channels.len())
        .map(|i| {
            cfg.decoder_on(i)
                .then(|| cfg.decoder_ports(i).map(|(pcm, _)| pcm))
                .flatten()
        })
        .collect();
    let (pipe_tx, mut pipe_rx) = mpsc::unbounded_channel::<PipeMsg>();
    std::thread::Builder::new()
        .name("dsp".into())
        .spawn(move || pipeline::run(&rx_cfgs, &pcm_ports, chunk_rx, &pipe_tx))?;

    // One supervised DSD-neo per digital channel; messages tagged with the channel index.
    let (dec_tx, mut dec_rx) = mpsc::channel::<(usize, DecoderMsg)>(256);
    for &i in &decoders {
        let (tx, mut rx) = mpsc::channel::<DecoderMsg>(256);
        let api_port = cfg
            .decoder_ports(i)
            .map_or(cfg.decoder.api_port, |(_, api)| api);
        tokio::spawn(decoder::run(
            cfg.decoder.path.clone(),
            cfg.dsd_neo_args(i),
            api_port,
            tx,
        ));
        let fwd = dec_tx.clone();
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if fwd.send((i, m)).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(dec_tx);

    if !cfg.export.otlp_endpoint.is_empty() {
        let filter = cfg.export.clone();
        tokio::spawn(export::run_otlp(
            cfg.export.otlp_endpoint.clone(),
            cfg.export
                .otlp_metrics
                .then(|| Duration::from_secs(u64::from(cfg.export.otlp_interval_s))),
            move |event| filter.otlp_exports(event),
            Arc::clone(&monitor),
            events_tx.subscribe(),
            start,
        ));
    }

    // One ground-truth stream per channel that has a feed (decision 30); messages
    // reach the monitor tagged with the channel index.
    let (gt_tx, mut gt_rx) = mpsc::channel::<(usize, groundtruth::GtMsg)>(256);
    let mut gt_open = false;
    for i in 0..cfg.channels.len() {
        let Some(g) = cfg.channel_groundtruth(i) else {
            continue;
        };
        gt_open = true;
        let (tx, mut rx) = mpsc::channel::<groundtruth::GtMsg>(256);
        tokio::spawn(groundtruth::client::run(g.clone(), tx));
        let fwd = gt_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if fwd.send((i, msg)).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(gt_tx);

    let app = web::App::new(
        Arc::clone(&monitor),
        events_tx.clone(),
        cfg.export.prometheus,
    )
    .with_config(Arc::clone(&cfg));
    let listener = tokio::net::TcpListener::bind(&cfg.web.listen).await?;
    tracing::info!(listen = %cfg.web.listen, station = %cfg.station.name, channels = cfg.channels.len(), "web UI and API up");
    let server = axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown_signal());
    let server = tokio::spawn(async move { server.await });

    // Durable event log for `rfwatch analyze` (decision 39).
    let recorder = cfg.record.enabled.then(|| {
        tracing::info!(dir = %cfg.record.dir, retention_days = cfg.record.retention_days, max_mb = cfg.record.max_mb, "recording events");
        std::cell::RefCell::new(record::Recorder::new(record::RecordConfig::from_config(
            &cfg.record,
        )))
    });
    let flush_record = |now: f64| {
        if let Some(r) = &recorder {
            tokio::task::block_in_place(|| r.borrow_mut().flush(now));
        }
    };
    let stdout_json = cfg.export.stdout_json;
    let emit = |evs: Vec<Event>| {
        for e in evs {
            if stdout_json {
                export::stdout_line(&e);
            }
            if let Some(r) = &recorder {
                r.borrow_mut().push(&e);
            }
            let _ = events_tx.send(e);
        }
    };
    let lock = || {
        monitor
            .lock()
            .map_err(|_| anyhow::anyhow!("monitor state poisoned"))
    };

    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut stats_tick = tokio::time::interval(Duration::from_secs(600));
    let mut record_stats_tick =
        tokio::time::interval(Duration::from_secs(u64::from(cfg.record.stats_interval_s)));
    let mut record_flush_tick =
        tokio::time::interval(Duration::from_secs(u64::from(cfg.record.flush_s)));
    let recording = recorder.is_some();
    let mut eof_at: Option<f64> = None;
    let mut dec_open = !decoders.is_empty();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            Some(s) = state_rx.recv() => {
                let evs = source_state(&mut *lock()?, &s, now_unix());
                emit(evs);
            }
            Some(p) = pipe_rx.recv() => {
                let now = now_unix();
                let evs = {
                    let mut m = lock()?;
                    match p {
                        PipeMsg::Rx(ch, rx, t0) => rx.into_iter().flat_map(|e| m.on_rx(ch, e, t0, now)).collect(),
                        PipeMsg::Stats(s, t0) => { apply_stats(&mut m, &cfg, &s, t0, now); Vec::new() }
                        PipeMsg::Eof => { eof_at = Some(now); Vec::new() }
                    }
                };
                emit(evs);
            }
            msg = dec_rx.recv(), if dec_open => {
                match msg {
                    Some((ch, msg)) => {
                        let evs = decoder_msg(&mut *lock()?, ch, msg, now_unix());
                        emit(evs);
                    }
                    None => dec_open = false,
                }
            }
            msg = gt_rx.recv(), if gt_open => {
                match msg {
                    Some((ch, msg)) => lock()?.on_groundtruth(ch, msg, now_unix()),
                    None => gt_open = false,
                }
            }
            _ = tick.tick() => {
                let now = now_unix();
                let evs = lock()?.tick(now);
                emit(evs);
                if exit_at_eof && eof_at.is_some_and(|t| now - t > monitor::DECODE_WAIT_S + 0.5) {
                    break;
                }
            }
            _ = stats_tick.tick() => {
                let now = now_unix();
                let dropped = counters.dropped_chunks.load(std::sync::atomic::Ordering::Relaxed);
                let e = lock()?.stats_event(now).with("dropped_chunks", dropped);
                emit(vec![e]);
            }
            _ = record_stats_tick.tick(), if recording => {
                let now = now_unix();
                let dropped = counters.dropped_chunks.load(std::sync::atomic::Ordering::Relaxed);
                let e = lock()?.record_snapshot(now).with("dropped_chunks", dropped);
                if let Some(r) = &recorder {
                    r.borrow_mut().push_snapshot(&e);
                }
            }
            _ = record_flush_tick.tick(), if recording => flush_record(now_unix()),
        }
    }
    flush_record(now_unix());
    server.abort();
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// `sdr.ppm_fine` moves every channel's mixer by `-ppm_fine × freq / 10⁶`;
    /// unset, the offsets are bit-for-bit the uncorrected ones, so the DSP
    /// output (golden hashes in rfwatch-dsp) can't change.
    #[test]
    fn receiver_offsets_carry_the_fine_correction() {
        let toml = "[sdr]\ncenter_hz = 438500000\n\
                    [[channel]]\nname = \"a\"\nfreq_hz = 438650000\n\
                    [[channel]]\nname = \"b\"\nfreq_hz = 438400000\n";
        let mut cfg = Config::from_parts(toml, &BTreeMap::new()).unwrap();
        let off: Vec<u64> = receiver_configs(&cfg)
            .iter()
            .map(|r| r.offset_hz.to_bits())
            .collect();
        assert_eq!(off, [150_000f64.to_bits(), (-100_000f64).to_bits()]);
        cfg.sdr.ppm_fine = 0.37;
        let rx = receiver_configs(&cfg);
        assert!((rx[0].offset_hz - (150_000.0 - 162.3005)).abs() < 1e-6);
        assert!((rx[1].offset_hz - (-100_000.0 - 162.208)).abs() < 1e-6);
    }

    #[test]
    fn tuner_state_reaches_status_and_metrics() {
        let cfg = Config::from_parts(
            "[sdr]\ngain_db = 10\n[channel]\nfreq_hz = 433650000\n",
            &BTreeMap::new(),
        )
        .unwrap();
        let mut m = Monitor::new(&cfg, 0.0);
        assert!(
            m.metrics(1.0)
                .iter()
                .all(|x| x.name != "rfwatch_sdr_gain_db")
        );
        let info = source::TunerInfo::new(&cfg, 5, 29);
        assert_eq!(
            source_state(&mut m, &SourceState::Tuner(info), 1.0).len(),
            0
        );
        assert!(!m.sdr.up, "tuner info alone is not sdr_up");
        let st = m.status(1.0);
        assert_eq!(st["sdr"]["tuner"], "R820T");
        assert_eq!(st["sdr"]["gain_requested_db"], 10.0);
        assert!((st["sdr"]["gain_db"].as_f64().unwrap() - 8.7).abs() < 1e-5);
        assert_eq!(st["sdr"]["bias_tee"], false);
        let g = m
            .metrics(1.0)
            .into_iter()
            .find(|x| x.name == "rfwatch_sdr_gain_db")
            .expect("gain gauge");
        assert!((g.value - 8.7).abs() < 1e-5 && !g.counter);
    }
}
