//! RFWatch: receive-only over-the-air monitor for one repeater or hotspot channel.

mod decoder;
mod event;
mod export;
mod groundtruth;
mod monitor;
mod pipeline;
mod query;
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
    /// Validate the configuration and print it as TOML.
    CheckConfig,
    /// Print the `rtl_tcp` arguments for this config, one per line (used by the container).
    RtlTcpArgs,
    /// Print the `rfwatch-soapy-rx` arguments for this config, one per line.
    SoapyArgs,
    /// Write a synthetic hotspot recording (cu8) for this config's channel: a CW ID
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
        /// first ID staggered by 1.5 s per channel. Without it, the config's single channel.
        #[arg(long = "channel", value_name = "SPEC")]
        channels: Vec<rfwatch_dsp::synth::ChannelSpec>,
    },
}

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
    let synth = if channels.is_empty() {
        let s = Synth::hotspot(
            cfg.sdr.sample_rate,
            cfg.channel.freq_hz as f64 - centre,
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

fn receiver_config(cfg: &Config) -> ReceiverConfig {
    ReceiverConfig {
        sample_rate: cfg.sdr.sample_rate,
        offset_hz: cfg.channel.freq_hz as f64 - cfg.sdr.center_hz as f64,
        bandwidth_hz: cfg.channel.bandwidth_hz,
        squelch_db: cfg.channel.squelch_db,
        hang_ms: cfg.channel.hang_ms,
        cw: cfg.id.cw,
        cw_pitch_hz: (cfg.id.cw_pitch_hz > 0).then_some(cfg.id.cw_pitch_hz as f32),
    }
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

fn apply_stats(m: &mut Monitor, cfg: &Config, s: &rfwatch_dsp::RxStats, t0: f64, now: f64) {
    m.sdr.samples = s.samples;
    m.sdr.clipped = s.clipped;
    m.sdr.floor_dbfs = s.floor_dbfs;
    m.sdr.power_dbfs = Some(s.power_dbfs);
    m.sdr.carrier = s.carrier;
    m.sdr.cfo_hz = s.cfo_hz;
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

fn decoder_msg(m: &mut Monitor, msg: DecoderMsg, now: f64) -> Vec<Event> {
    match msg {
        DecoderMsg::Up => {
            m.decoder_up = true;
            m.decoder_message = None;
            Vec::new()
        }
        DecoderMsg::Down(s) => {
            m.decoder_up = false;
            m.decoder_message = Some(s);
            Vec::new()
        }
        DecoderMsg::Call(d) => m.on_decoded(d, now),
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

    let decoder_on = cfg.decoder.enabled && cfg.channel.mode.dsd_neo_flag().is_some();
    let rx_cfg = receiver_config(&cfg);
    let (pipe_tx, mut pipe_rx) = mpsc::unbounded_channel::<PipeMsg>();
    let pcm_port = decoder_on.then_some(cfg.decoder.pcm_port);
    std::thread::Builder::new()
        .name("dsp".into())
        .spawn(move || pipeline::run(&rx_cfg, pcm_port, chunk_rx, &pipe_tx))?;

    let (dec_tx, mut dec_rx) = mpsc::channel::<DecoderMsg>(256);
    if decoder_on {
        tokio::spawn(decoder::run(
            cfg.decoder.path.clone(),
            cfg.dsd_neo_args(),
            cfg.decoder.api_port,
            dec_tx,
        ));
    } else {
        drop(dec_tx);
    }

    if !cfg.export.otlp_endpoint.is_empty() {
        tokio::spawn(export::run_otlp(
            cfg.export.otlp_endpoint.clone(),
            Duration::from_secs(u64::from(cfg.export.otlp_interval_s)),
            Arc::clone(&monitor),
            events_tx.subscribe(),
            start,
        ));
    }

    let (gt_tx, mut gt_rx) = mpsc::channel::<groundtruth::GtMsg>(256);
    let mut gt_open = cfg.groundtruth.source != rfwatch_config::GroundTruthSource::None;
    if gt_open {
        tokio::spawn(groundtruth::client::run(cfg.groundtruth.clone(), gt_tx));
    } else {
        drop(gt_tx);
    }

    let app = web::App::new(
        Arc::clone(&monitor),
        events_tx.clone(),
        cfg.export.prometheus,
    );
    let listener = tokio::net::TcpListener::bind(&cfg.web.listen).await?;
    tracing::info!(listen = %cfg.web.listen, station = %cfg.station.name, "web UI and API up");
    let server = axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown_signal());
    let server = tokio::spawn(async move { server.await });

    let stdout_json = cfg.export.stdout_json;
    let emit = |evs: Vec<Event>| {
        for e in evs {
            if stdout_json {
                export::stdout_line(&e);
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
    let mut eof_at: Option<f64> = None;
    let mut dec_open = decoder_on;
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
                        PipeMsg::Rx(rx, t0) => rx.into_iter().flat_map(|e| m.on_rx(e, t0, now)).collect(),
                        PipeMsg::Stats(s, t0) => { apply_stats(&mut m, &cfg, &s, t0, now); Vec::new() }
                        PipeMsg::Eof => { eof_at = Some(now); Vec::new() }
                    }
                };
                emit(evs);
            }
            msg = dec_rx.recv(), if dec_open => {
                match msg {
                    Some(msg) => {
                        let evs = decoder_msg(&mut *lock()?, msg, now_unix());
                        emit(evs);
                    }
                    None => dec_open = false,
                }
            }
            msg = gt_rx.recv(), if gt_open => {
                match msg {
                    Some(msg) => lock()?.on_groundtruth(msg, now_unix()),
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
        }
    }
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
