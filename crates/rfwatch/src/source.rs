//! IQ sources: an `rtl_tcp` client (always cu8) and a file replayer
//! (`.cu8`/`.cs8`/`.cs16`/`.cf32`).
//!
//! Both feed raw IQ bytes, tagged with their [`IqFormat`], into a bounded
//! channel; the DSP thread converts them to complex floats. A full channel (the DSP
//! thread can't keep up) drops the chunk and counts it, rather than letting
//! `rtl_tcp` buffer without limit.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rfwatch_config::{Config, FileFormat, sdrplay};
use rfwatch_dsp::IqFormat;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::timefmt::now_unix;

/// Bytes per chunk handed to the DSP thread (16 k cu8 IQ pairs; a multiple of
/// every format's sample size, so chunks hold whole samples).
pub const CHUNK: usize = 32_768;

#[derive(Debug)]
pub enum Chunk {
    /// A new stream starts now (Unix seconds): reset stream time.
    Reset(f64),
    /// Raw IQ: whole samples in `format`.
    Data { format: IqFormat, bytes: Vec<u8> },
    /// File replay finished.
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SourceState {
    /// `rtl_tcp` greeted us: the tuner and the settings actually applied (sent before `Up`).
    Tuner(TunerInfo),
    /// The Soapy helper opened the device: what it actually runs (sent before `Up`).
    Device(DeviceInfo),
    Up,
    Down(String),
}

/// Tuner chips as numbered in the `rtl_tcp` greeting (librtlsdr `enum rtlsdr_tuner`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tuner {
    Unknown,
    E4000,
    Fc0012,
    Fc0013,
    Fc2580,
    R820t,
    R828d,
}

impl Tuner {
    #[must_use]
    pub fn from_code(code: u32) -> Self {
        match code {
            1 => Self::E4000,
            2 => Self::Fc0012,
            3 => Self::Fc0013,
            4 => Self::Fc2580,
            5 => Self::R820t,
            6 => Self::R828d,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::E4000 => "E4000",
            Self::Fc0012 => "FC0012",
            Self::Fc0013 => "FC0013",
            Self::Fc2580 => "FC2580",
            Self::R820t => "R820T",
            Self::R828d => "R828D",
        }
    }

    /// Manual gain steps in tenths of a dB, as librtlsdr's `rtlsdr_get_tuner_gains`
    /// (v2.0.2) lists them. Empty: the tuner has no gain table (FC2580, unknown).
    #[must_use]
    pub fn gains(self) -> &'static [i32] {
        match self {
            Self::E4000 => &[
                -10, 15, 40, 65, 90, 115, 140, 165, 190, 215, 240, 290, 340, 420,
            ],
            Self::Fc0012 => &[-99, -40, 71, 179, 192],
            Self::Fc0013 => &[
                -99, -73, -65, -63, -60, -58, -54, 58, 61, 63, 65, 67, 68, 70, 71, 179, 181, 182,
                184, 186, 188, 191, 197,
            ],
            Self::R820t | Self::R828d => &[
                0, 9, 14, 27, 37, 77, 87, 125, 144, 157, 166, 197, 207, 229, 254, 280, 297, 328,
                338, 364, 372, 386, 402, 421, 434, 439, 445, 480, 496,
            ],
            Self::Fc2580 | Self::Unknown => &[],
        }
    }
}

/// The nearest step (tenths of a dB) to `requested_db`; ties go to the lower step.
/// Without a table, the request itself, rounded to tenths.
#[must_use]
pub fn snap_gain(requested_db: f32, steps: &[i32]) -> i32 {
    let want = (requested_db * 10.0).round() as i32;
    steps
        .iter()
        .copied()
        .min_by_key(|s| (s - want).abs())
        .unwrap_or(want)
}

/// What the dongle reported and the gain and bias tee RFWatch applied.
#[derive(Debug, Clone, PartialEq)]
pub struct TunerInfo {
    pub tuner: Tuner,
    /// Gain count from the greeting.
    pub gain_steps: u32,
    /// `sdr.gain_db`; `None` = tuner AGC.
    pub requested_gain_db: Option<f32>,
    /// Gain sent to the tuner, tenths of a dB; `None` = tuner AGC.
    pub gain_tenths: Option<i32>,
    pub bias_tee: bool,
}

impl TunerInfo {
    /// Resolve the configured gain against the tuner the greeting names.
    #[must_use]
    pub fn new(cfg: &Config, tuner_code: u32, gain_steps: u32) -> Self {
        let tuner = Tuner::from_code(tuner_code);
        Self {
            tuner,
            gain_steps,
            requested_gain_db: cfg.sdr.gain_db,
            gain_tenths: cfg.sdr.gain_db.map(|g| snap_gain(g, tuner.gains())),
            bias_tee: cfg.sdr.bias_tee,
        }
    }

    /// Effective gain in dB; `None` = tuner AGC.
    #[must_use]
    pub fn gain_db(&self) -> Option<f32> {
        self.gain_tenths.map(|t| t as f32 / 10.0)
    }

    fn log(&self, code: u32, addr: &str) {
        let (tuner, steps) = (self.tuner.name(), self.gain_steps);
        tracing::info!(
            tuner,
            tuner_code = code,
            gain_steps = steps,
            requested_gain_db = ?self.requested_gain_db,
            gain_db = ?self.gain_db(),
            bias_tee = self.bias_tee,
            addr,
            "rtl_tcp connected"
        );
        let table = self.tuner.gains();
        if table.is_empty() {
            tracing::warn!(
                tuner,
                tuner_code = code,
                "no gain table for this tuner; sending sdr.gain_db unchanged"
            );
        } else if usize::try_from(steps).ok() != Some(table.len()) {
            tracing::warn!(
                tuner,
                gain_steps = steps,
                expected = table.len(),
                "rtl_tcp reports a different gain count than librtlsdr's table for this tuner"
            );
        }
        if let (Some(req), Some(eff)) = (self.requested_gain_db, self.gain_db())
            && (req - eff).abs() > 1.0
        {
            tracing::warn!(
                tuner,
                requested_gain_db = req,
                gain_db = eff,
                "sdr.gain_db is outside this tuner's range; using the nearest step"
            );
        }
    }
}

#[derive(Debug, Default)]
pub struct SourceCounters {
    pub dropped_chunks: AtomicU64,
}

/// `rtl_tcp` command codes (librtlsdr `rtl_tcp.c`).
mod cmd {
    pub const SET_FREQ: u8 = 0x01;
    pub const SET_SAMPLE_RATE: u8 = 0x02;
    pub const SET_GAIN_MODE: u8 = 0x03;
    pub const SET_GAIN: u8 = 0x04;
    pub const SET_FREQ_CORRECTION: u8 = 0x05;
    pub const SET_AGC_MODE: u8 = 0x08;
    pub const SET_BIAS_TEE: u8 = 0x0e;
}

fn command(code: u8, value: u32) -> [u8; 5] {
    let v = value.to_be_bytes();
    [code, v[0], v[1], v[2], v[3]]
}

/// Commands that tune the dongle to the configured channel, with the gain
/// already snapped to the tuner (`TunerInfo::gain_tenths`; `None` = AGC).
/// Bias tee is switched on only when configured, and never switched off here, so
/// a remote `rtl_tcp` started with `-T` keeps its own setting.
#[must_use]
pub fn tune_commands(cfg: &Config, gain_tenths: Option<i32>) -> Vec<[u8; 5]> {
    let mut c = vec![
        command(cmd::SET_SAMPLE_RATE, cfg.sdr.sample_rate),
        command(
            cmd::SET_FREQ,
            u32::try_from(cfg.sdr.center_hz).unwrap_or(u32::MAX),
        ),
        command(cmd::SET_FREQ_CORRECTION, cfg.sdr.ppm as u32),
        command(cmd::SET_AGC_MODE, 0),
    ];
    match gain_tenths {
        Some(g) => {
            c.push(command(cmd::SET_GAIN_MODE, 1));
            // Two's complement on the wire: rtl_tcp reads the value back as an int.
            c.push(command(cmd::SET_GAIN, g as u32));
        }
        None => c.push(command(cmd::SET_GAIN_MODE, 0)),
    }
    if cfg.sdr.bias_tee {
        c.push(command(cmd::SET_BIAS_TEE, 1));
    }
    c
}

/// Parse the 12-byte `rtl_tcp` greeting: magic `RTL0`, tuner type, gain count.
#[must_use]
pub fn parse_greeting(b: &[u8; 12]) -> Option<(u32, u32)> {
    (&b[..4] == b"RTL0").then(|| {
        (
            u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            u32::from_be_bytes([b[8], b[9], b[10], b[11]]),
        )
    })
}

fn send(tx: &mpsc::Sender<Chunk>, c: Chunk, counters: &SourceCounters) {
    if tx.try_send(c).is_err() {
        counters.dropped_chunks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Connect to `rtl_tcp`, tune, stream; reconnect with backoff. Never returns.
pub async fn run_rtl_tcp(
    cfg: Arc<Config>,
    data: mpsc::Sender<Chunk>,
    state: mpsc::Sender<SourceState>,
    counters: Arc<SourceCounters>,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        match stream_once(&cfg, &data, &state, &counters).await {
            Ok(()) => {}
            Err(e) => {
                let _ = state.send(SourceState::Down(e.to_string())).await;
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn stream_once(
    cfg: &Config,
    data: &mpsc::Sender<Chunk>,
    state: &mpsc::Sender<SourceState>,
    counters: &SourceCounters,
) -> anyhow::Result<()> {
    let mut s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&cfg.sdr.rtl_tcp))
        .await??;
    s.set_nodelay(true)?;
    let mut greet = [0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut greet)).await??;
    let (code, gains) =
        parse_greeting(&greet).ok_or_else(|| anyhow::anyhow!("not an rtl_tcp server"))?;
    let info = TunerInfo::new(cfg, code, gains);
    info.log(code, &cfg.sdr.rtl_tcp);
    for c in tune_commands(cfg, info.gain_tenths) {
        s.write_all(&c).await?;
    }
    state.send(SourceState::Tuner(info)).await?;
    // Let the tuner settle; drop what it sent meanwhile.
    let mut buf = vec![0u8; CHUNK];
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_millis(200) {
        tokio::time::timeout(Duration::from_secs(5), s.read(&mut buf)).await??;
    }
    state.send(SourceState::Up).await?;
    send(data, Chunk::Reset(now_unix()), counters);
    loop {
        let n = tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut buf))
            .await
            .map_err(|_| anyhow::anyhow!("no IQ data for 5 s"))??;
        send(
            data,
            Chunk::Data {
                format: IqFormat::Cu8,
                bytes: buf[..n].to_vec(),
            },
            counters,
        );
    }
}

/// Run the local `rtl_tcp` server for the dongle, restarting it with backoff. Never returns.
pub async fn run_rtl_tcp_server(path: String, args: Vec<String>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        tracing::info!(%path, ?args, "starting rtl_tcp");
        let started = Instant::now();
        match tokio::process::Command::new(&path)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(mut child) => {
                let status = child.wait().await;
                tracing::warn!(?status, "rtl_tcp exited");
            }
            Err(e) => tracing::error!(error = %e, %path, "cannot start rtl_tcp"),
        }
        // A server that ran for a while gets a quick restart; a crash loop backs off.
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// What `rfwatch-soapy-rx` reports in its header line once the RX stream runs.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    /// SoapySDR driver key (`sdrplay`, `hackrf`, `rtlsdr`, ...).
    pub driver: String,
    /// Hardware key (`RSPdx`, `HackRF One`, ...).
    pub hardware: String,
    pub format: IqFormat,
    /// Sample value that means full scale after the helper's left-justification.
    pub full_scale: f64,
    pub rate: f64,
    pub freq_hz: f64,
    /// Overall gain the driver reports; `None` = AGC.
    pub gain_db: Option<f32>,
    /// `sdr.gain_db` as sent (`None` = AGC, or per-element `sdr.gains`); not in the header.
    pub requested_gain_db: Option<f32>,
    pub antenna: String,
    pub bandwidth_hz: f64,
}

/// Magic at the start of the helper's header line.
pub const SOAPY_MAGIC: &str = "RFWSOAPY1";

/// Parse the helper's header line (`RFWSOAPY1\tkey=value...`, without the newline).
pub fn parse_soapy_header(line: &str) -> anyhow::Result<DeviceInfo> {
    let mut parts = line.split('\t');
    anyhow::ensure!(
        parts.next() == Some(SOAPY_MAGIC),
        "not an rfwatch-soapy-rx header: {:?}",
        line.chars().take(40).collect::<String>()
    );
    let kv: std::collections::BTreeMap<&str, &str> =
        parts.filter_map(|p| p.split_once('=')).collect();
    let get = |k: &str| kv.get(k).copied().unwrap_or("");
    let num = |k: &str| -> anyhow::Result<f64> {
        get(k)
            .parse::<f64>()
            .map_err(|_| anyhow::anyhow!("helper header: bad {k}={:?}", get(k)))
    };
    let format: IqFormat = get("format")
        .parse()
        .map_err(|_| anyhow::anyhow!("helper header: unknown format {:?}", get("format")))?;
    let gain_db = match get("gain") {
        "agc" => None,
        _ => Some(num("gain")? as f32),
    };
    Ok(DeviceInfo {
        driver: get("driver").to_string(),
        hardware: get("hardware").to_string(),
        format,
        full_scale: num("full_scale")?,
        rate: num("rate")?,
        freq_hz: num("freq")?,
        gain_db,
        requested_gain_db: None,
        antenna: get("antenna").to_string(),
        bandwidth_hz: num("bandwidth").unwrap_or(0.0),
    })
}

/// Run `rfwatch-soapy-rx` and stream its stdout; restart it with backoff when it
/// exits or stalls (unplugged device, driver crash). Never returns.
pub async fn run_soapy(
    cfg: Arc<Config>,
    data: mpsc::Sender<Chunk>,
    state: mpsc::Sender<SourceState>,
    counters: Arc<SourceCounters>,
) {
    let args = cfg.soapy_args();
    let mut backoff = Duration::from_secs(1);
    loop {
        tracing::info!(path = %cfg.sdr.soapy_path, ?args, "starting rfwatch-soapy-rx");
        let started = Instant::now();
        let mut up_for = Duration::ZERO;
        let msg = match soapy_once(&cfg, &args, &data, &state, &counters, &mut up_for).await {
            Ok(()) => "rfwatch-soapy-rx stopped".to_string(),
            Err(e) => e.to_string(),
        };
        let _ = state.send(SourceState::Down(msg)).await;
        // A stream that ran for a while gets a quick restart; a failing open backs off.
        if up_for > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        tracing::debug!(ran = ?started.elapsed(), ?backoff, "soapy source restarting");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

/// One helper run: spawn, read the header, stream until EOF or a stall.
async fn soapy_once(
    cfg: &Config,
    args: &[String],
    data: &mpsc::Sender<Chunk>,
    state: &mpsc::Sender<SourceState>,
    counters: &SourceCounters,
    up_for: &mut Duration,
) -> anyhow::Result<()> {
    use tokio::io::AsyncBufReadExt;
    let mut child = tokio::process::Command::new(&cfg.sdr.soapy_path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot start {}: {e}", cfg.sdr.soapy_path))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
    let mut out = tokio::io::BufReader::with_capacity(CHUNK * 2, stdout);
    let result = async {
        // Opening a device can take seconds (SDRplay service, firmware load).
        let mut line = Vec::new();
        let n = tokio::time::timeout(
            Duration::from_secs(20),
            (&mut out).take(1024).read_until(b'\n', &mut line),
        )
        .await
        .map_err(|_| anyhow::anyhow!("rfwatch-soapy-rx: no header within 20 s"))??;
        if n == 0 || line.last() != Some(&b'\n') {
            anyhow::bail!("rfwatch-soapy-rx exited before streaming");
        }
        let mut info = parse_soapy_header(String::from_utf8_lossy(&line).trim_end())?;
        info.requested_gain_db = cfg
            .sdr
            .gain_db
            .filter(|_| cfg.sdr.effective_gains().is_empty());
        check_device(cfg, &info)?;
        tracing::info!(
            driver = %info.driver,
            hardware = %info.hardware,
            format = %info.format,
            full_scale = info.full_scale,
            rate = info.rate,
            gain_db = ?info.gain_db,
            antenna = %info.antenna,
            "soapy device streaming"
        );
        let format = info.format;
        state.send(SourceState::Device(info)).await?;
        state.send(SourceState::Up).await?;
        send(data, Chunk::Reset(now_unix()), counters);
        let up = Instant::now();
        let mut buf = vec![0u8; CHUNK];
        let r: anyhow::Result<()> = loop {
            match tokio::time::timeout(Duration::from_secs(5), out.read_exact(&mut buf)).await {
                Err(_) => break Err(anyhow::anyhow!("no IQ data for 5 s")),
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    break Err(anyhow::anyhow!("rfwatch-soapy-rx stopped streaming"));
                }
                Ok(Err(e)) => break Err(e.into()),
                Ok(Ok(_)) => send(
                    data,
                    Chunk::Data {
                        format,
                        bytes: buf.clone(),
                    },
                    counters,
                ),
            }
        };
        *up_for = up.elapsed();
        r
    }
    .await;
    // Closing the pipe makes a healthy helper hit EPIPE and close the device
    // cleanly; one that hangs (stalled USB) is killed after 3 s.
    drop(out);
    let mut status = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
    if status.is_err() {
        let _ = child.start_kill();
        status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    }
    match (result, status) {
        (Err(e), Ok(Ok(st))) if !st.success() => Err(anyhow::anyhow!("{e} ({st})")),
        (r, _) => r,
    }
}

/// The device must run what the DSP chain is set up for.
fn check_device(cfg: &Config, info: &DeviceInfo) -> anyhow::Result<()> {
    let want = f64::from(cfg.sdr.sample_rate);
    anyhow::ensure!(
        (info.rate - want).abs() < 0.5,
        "{} runs {} S/s, sdr.sample_rate is {}; pick a rate the device supports",
        info.hardware,
        info.rate,
        cfg.sdr.sample_rate
    );
    if let Some(f) = cfg.sdr.stream_format {
        anyhow::ensure!(
            iq_format(f) == info.format,
            "helper streams {}, sdr.stream_format asks for {}",
            info.format,
            iq_format(f)
        );
    }
    check_sdrplay(cfg, info)
}

/// SDRplay (decision 36): the SDRplay rules need `driver=sdrplay` in `sdr.args`,
/// and the LNA state must exist on this model and band (the module takes any
/// state up to 27 for an RSPdx, whatever the band).
fn check_sdrplay(cfg: &Config, info: &DeviceInfo) -> anyhow::Result<()> {
    if info.driver != sdrplay::DRIVER {
        return Ok(());
    }
    anyhow::ensure!(
        cfg.sdr.is_sdrplay(),
        "the device is an SDRplay {}; put driver=sdrplay in sdr.args so RFWatch sets IFGR/RFGR and keeps the AGC off",
        info.hardware
    );
    let Some(&rfgr) = cfg.sdr.effective_gains().get("RFGR") else {
        return Ok(());
    };
    let freq = info.freq_hz.max(0.0) as u64;
    let hdr = cfg.sdr.sdrplay_hdr();
    if let Some(n) = sdrplay::lna_states(&info.hardware, freq, &info.antenna, hdr) {
        anyhow::ensure!(
            (rfgr as u32) < u32::from(n),
            "{} has LNA states 0..{} at {:.3} MHz on {}; sdr.gains RFGR is {rfgr}",
            info.hardware,
            n - 1,
            freq as f64 / 1e6,
            info.antenna
        );
    }
    if let Some(db) = sdrplay::rspdx_lna_gr_db(&info.hardware, freq, rfgr as u8, hdr) {
        tracing::info!(
            hardware = %info.hardware,
            rfgr,
            lna_reduction_db = db,
            ifgr = ?cfg.sdr.effective_gains().get("IFGR"),
            "sdrplay gain reduction"
        );
    }
    Ok(())
}

/// The DSP format for a config file format.
#[must_use]
pub fn iq_format(f: FileFormat) -> IqFormat {
    match f {
        FileFormat::Cu8 => IqFormat::Cu8,
        FileFormat::Cs8 => IqFormat::Cs8,
        FileFormat::Cs16 => IqFormat::Cs16,
        FileFormat::Cf32 => IqFormat::Cf32,
    }
}

/// Fill `buf` from `r` until it is full or the input ends; returns bytes read.
async fn read_full<R: AsyncReadExt + Unpin>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]).await? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Replay an IQ file in `sdr.file_format` (or the format its extension names),
/// paced at the sample rate if `realtime`.
pub async fn run_file(
    cfg: Arc<Config>,
    data: mpsc::Sender<Chunk>,
    state: mpsc::Sender<SourceState>,
) -> anyhow::Result<()> {
    let format = cfg
        .sdr
        .resolved_file_format()
        .map(iq_format)
        .ok_or_else(|| anyhow::anyhow!("no IQ format for {}", cfg.sdr.file))?;
    let f = tokio::fs::File::open(&cfg.sdr.file).await?;
    tracing::info!(file = %cfg.sdr.file, %format, "replaying IQ file");
    let _ = state.send(SourceState::Up).await;
    replay(f, format, &cfg, &data).await?;
    let _ = state.send(SourceState::Down("end of file".into())).await;
    Ok(())
}

async fn replay<R: AsyncReadExt + Unpin>(
    mut f: R,
    format: IqFormat,
    cfg: &Config,
    data: &mpsc::Sender<Chunk>,
) -> anyhow::Result<()> {
    let start = now_unix();
    data.send(Chunk::Reset(start)).await?;
    let bps = format.bytes_per_sample();
    let bytes_per_s = (bps as f64) * f64::from(cfg.sdr.sample_rate);
    let t0 = Instant::now();
    let mut total = 0usize;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = read_full(&mut f, &mut buf).await?;
        // Whole samples only; a truncated last sample is dropped.
        let n = n / bps * bps;
        if n == 0 {
            break;
        }
        total += n;
        // Blocking send: file replay never drops.
        data.send(Chunk::Data {
            format,
            bytes: buf[..n].to_vec(),
        })
        .await?;
        if cfg.sdr.realtime {
            let due = Duration::from_secs_f64(total as f64 / bytes_per_s);
            if let Some(wait) = due.checked_sub(t0.elapsed()) {
                tokio::time::sleep(wait).await;
            }
        }
    }
    data.send(Chunk::Eof).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn greeting_and_commands() {
        let mut g = *b"RTL0\0\0\0\x05\0\0\0\x1d";
        assert_eq!(parse_greeting(&g), Some((5, 29)));
        g[0] = b'X';
        assert_eq!(parse_greeting(&g), None);

        let cfg = Config::from_parts(
            "[sdr]\ncenter_hz = 433550000\ngain_db = 12.5\nppm = -3\n[channel]\nfreq_hz = 433650000\n",
            &BTreeMap::new(),
        )
        .unwrap();
        let info = TunerInfo::new(&cfg, 5, 29);
        let c = tune_commands(&cfg, info.gain_tenths);
        assert_eq!(c[0], [0x02, 0x00, 0x0e, 0xa6, 0x00]); // 960000
        assert_eq!(c[1], [0x01, 0x19, 0xd7, 0x72, 0xb0]); // 433550000
        assert_eq!(c[2], [0x05, 0xff, 0xff, 0xff, 0xfd]); // -3 ppm
        assert_eq!(c[4], [0x03, 0, 0, 0, 1]);
        assert_eq!(c[5], [0x04, 0, 0, 0, 125]);
        assert_eq!(c.len(), 6, "no bias tee command unless configured");
        // Negative gains go out as two's complement; AGC sends gain mode 0 only.
        assert_eq!(
            tune_commands(&cfg, Some(-99))[5],
            [0x04, 0xff, 0xff, 0xff, 0x9d]
        );
        let agc = tune_commands(&cfg, None);
        assert_eq!((agc.len(), agc[4]), (5, [0x03, 0, 0, 0, 0]));
    }

    #[test]
    fn bias_tee_only_when_configured() {
        let base = "[sdr]\ncenter_hz = 433550000\n[channel]\nfreq_hz = 433650000\n";
        let off = Config::from_parts(base, &BTreeMap::new()).unwrap();
        assert!(!off.sdr.bias_tee);
        assert!(tune_commands(&off, Some(0)).iter().all(|c| c[0] != 0x0e));
        assert!(!TunerInfo::new(&off, 5, 29).bias_tee);
        let mut env = BTreeMap::new();
        env.insert("RFWATCH_SDR_BIAS_TEE".into(), "true".into());
        let on = Config::from_parts(base, &env).unwrap();
        let c = tune_commands(&on, Some(0));
        assert_eq!(c.last(), Some(&[0x0e, 0, 0, 0, 1]));
        assert!(TunerInfo::new(&on, 5, 29).bias_tee);
    }

    #[test]
    fn tuner_codes_and_tables() {
        let names: Vec<_> = (0..=7).map(|c| Tuner::from_code(c).name()).collect();
        assert_eq!(
            names,
            [
                "unknown", "E4000", "FC0012", "FC0013", "FC2580", "R820T", "R828D", "unknown"
            ]
        );
        // The test-bed dongles (R820T) report these 29 steps.
        let r820t = [
            0.0, 0.9, 1.4, 2.7, 3.7, 7.7, 8.7, 12.5, 14.4, 15.7, 16.6, 19.7, 20.7, 22.9, 25.4,
            28.0, 29.7, 32.8, 33.8, 36.4, 37.2, 38.6, 40.2, 42.1, 43.4, 43.9, 44.5, 48.0, 49.6,
        ];
        let got: Vec<f32> = Tuner::R820t
            .gains()
            .iter()
            .map(|&t| t as f32 / 10.0)
            .collect();
        assert_eq!(got, r820t);
        assert_eq!(Tuner::R828d.gains(), Tuner::R820t.gains());
        for t in [Tuner::E4000, Tuner::Fc0012, Tuner::Fc0013, Tuner::R820t] {
            assert!(t.gains().windows(2).all(|w| w[0] < w[1]), "{t:?} sorted");
            assert!(
                t.gains()
                    .iter()
                    .all(|&g| rfwatch_config::GAIN_DB_RANGE.contains(&(g as f32 / 10.0)))
            );
        }
        assert_eq!(Tuner::E4000.gains().len(), 14);
        assert_eq!(Tuner::Fc0012.gains().len(), 5);
        assert_eq!(Tuner::Fc0013.gains().len(), 23);
        assert_eq!(Tuner::Fc2580.gains().len(), 0);
    }

    #[test]
    fn gain_snaps_to_nearest_step() {
        let r = Tuner::R820t.gains();
        assert_eq!(snap_gain(10.0, r), 87); // 8.7 is 1.3 away, 12.5 is 2.5
        assert_eq!(snap_gain(12.5, r), 125);
        assert_eq!(snap_gain(0.0, r), 0);
        assert_eq!(snap_gain(-5.0, r), 0);
        assert_eq!(snap_gain(50.0, r), 496);
        assert_eq!(snap_gain(46.25, r), 480); // 46.3: 44.5 is 1.8 away, 48.0 is 1.7
        assert_eq!(snap_gain(5.7, r), 37); // tie between 3.7 and 7.7 goes low
        assert_eq!(snap_gain(-10.0, Tuner::Fc0012.gains()), -99);
        assert_eq!(snap_gain(10.0, Tuner::E4000.gains()), 90);
        assert_eq!(snap_gain(50.0, Tuner::E4000.gains()), 420);
        assert_eq!(snap_gain(12.34, &[]), 123);

        let cfg = Config::from_parts(
            "[sdr]\ncenter_hz = 433550000\ngain_db = 10\n[channel]\nfreq_hz = 433650000\n",
            &BTreeMap::new(),
        )
        .unwrap();
        let i = TunerInfo::new(&cfg, 5, 29);
        assert_eq!(
            (i.tuner, i.requested_gain_db, i.gain_db()),
            (Tuner::R820t, Some(10.0), Some(8.7))
        );
        let i = TunerInfo::new(&cfg, 4, 0);
        assert_eq!(i.gain_db(), Some(10.0), "no table: sent as configured");
    }

    #[tokio::test]
    async fn file_source_reports_up_then_down() {
        let path = std::env::temp_dir().join(format!("rfwatch-src-{}.cs8", std::process::id()));
        std::fs::write(&path, [0u8; 1_000]).unwrap();
        let mut env = BTreeMap::new();
        env.insert("RFWATCH_SDR_SOURCE".into(), "file".into());
        env.insert("RFWATCH_SDR_REALTIME".into(), "false".into());
        env.insert("RFWATCH_SDR_FILE".into(), path.display().to_string());
        env.insert("RFWATCH_SDR_SAMPLE_RATE".into(), "240000".into());
        let cfg = Config::from_parts("[channel]\nfreq_hz = 433650000\n", &env).unwrap();
        let (tx, mut rx) = mpsc::channel(16);
        let (stx, mut srx) = mpsc::channel(4);
        run_file(Arc::new(cfg), tx, stx).await.unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(srx.recv().await, Some(SourceState::Up));
        assert!(matches!(srx.recv().await, Some(SourceState::Down(_))));
        assert!(matches!(rx.recv().await, Some(Chunk::Reset(_))));
        let Some(Chunk::Data { format, bytes }) = rx.recv().await else {
            panic!("no data");
        };
        assert_eq!((format, bytes.len()), (IqFormat::Cs8, 1_000));
    }

    /// The helper's C source, checked for transmit APIs (NFR-1); the same rules as
    /// `scripts/check-soapy-rx-only.sh`, so a plain `cargo test` catches them too.
    const HELPER_SRC: &str = include_str!("../../../helpers/soapy-rx/rfwatch-soapy-rx.c");

    #[test]
    fn soapy_helper_is_receive_only() {
        for tx in [
            "SOAPY_SDR_TX",
            "writeStream",
            "acquireWriteBuffer",
            "releaseWriteBuffer",
            "readStreamStatus",
            "SOAPY_SDR_END_BURST",
        ] {
            assert!(!HELPER_SRC.contains(tx), "helper uses transmit API {tx}");
        }
        assert_eq!(
            HELPER_SRC.matches("SOAPY_SDR_RX").count(),
            1,
            "SOAPY_SDR_RX only in the RFW_RX define"
        );
        assert!(HELPER_SRC.contains("\n#define RFW_RX SOAPY_SDR_RX\n"));
        assert_eq!(HELPER_SRC.matches("SoapySDRDevice_setupStream(").count(), 1);
        assert_eq!(
            HELPER_SRC
                .matches("SoapySDRDevice_setupStream(dev, RFW_RX,")
                .count(),
            1
        );
        // Every direction argument is RFW_RX, never a number.
        for (i, l) in HELPER_SRC.lines().enumerate() {
            if let Some(rest) = l.split("SoapySDRDevice_").nth(1)
                && let Some(args) = rest.split_once("(dev, ").map(|x| x.1)
            {
                assert!(
                    !args.starts_with(|c: char| c.is_ascii_digit()),
                    "line {}: numeric direction: {l}",
                    i + 1
                );
            }
        }
        // The header magic the Rust side expects.
        assert!(HELPER_SRC.contains(&format!("\"{SOAPY_MAGIC}\\t")));
    }

    #[test]
    fn soapy_header_parses() {
        let h = "RFWSOAPY1\tformat=cs16\tfull_scale=32768\tdriver=sdrplay\thardware=RSPdx\trate=2016000\tfreq=433550000\tgain=agc\tantenna=Antenna A\tbandwidth=1536000";
        let d = parse_soapy_header(h).unwrap();
        assert_eq!(
            (d.driver.as_str(), d.hardware.as_str(), d.format),
            ("sdrplay", "RSPdx", IqFormat::Cs16)
        );
        assert_eq!(
            (d.rate, d.freq_hz, d.gain_db),
            (2_016_000.0, 433_550_000.0, None)
        );
        assert_eq!(
            (d.antenna.as_str(), d.bandwidth_hz),
            ("Antenna A", 1_536_000.0)
        );
        let g = parse_soapy_header(&h.replace("gain=agc", "gain=40.5")).unwrap();
        assert_eq!(g.gain_db, Some(40.5));
        assert!(parse_soapy_header("RTL0junk").is_err());
        assert!(parse_soapy_header(&h.replace("cs16", "cs12")).is_err());
        assert!(parse_soapy_header(&h.replace("rate=2016000", "rate=x")).is_err());
    }

    #[test]
    fn sdrplay_lna_state_is_checked_per_model_and_band() {
        let cfg = |gains: &str, center: u64| {
            Config::from_parts(
                &format!(
                    "[sdr]\nsource = \"soapy\"\nargs = \"driver=sdrplay\"\nsample_rate = 2_016_000\ncenter_hz = {center}\n{gains}\n[channel]\nfreq_hz = {}\n",
                    center + 100_000
                ),
                &BTreeMap::new(),
            )
            .unwrap()
        };
        let dev = |hw: &str, freq: u64| {
            parse_soapy_header(&format!(
                "RFWSOAPY1\tformat=cs16\tfull_scale=32768\tdriver=sdrplay\thardware={hw}\trate=2016000\tfreq={freq}\tgain=44.0\tantenna=Antenna A\tbandwidth=1536000"
            ))
            .unwrap()
        };
        let uhf = 438_550_000;
        let vhf = 145_130_000;
        // Defaults (RFGR 4) and the band's top state pass; one more fails.
        assert!(check_device(&cfg("", uhf), &dev("RSPdx", uhf)).is_ok());
        assert!(
            check_device(
                &cfg("gains = { IFGR = 40, RFGR = 20 }", uhf),
                &dev("RSPdx-R2", uhf)
            )
            .is_ok()
        );
        let e = check_device(
            &cfg("gains = { IFGR = 40, RFGR = 21 }", uhf),
            &dev("RSPdx", uhf),
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("RSPdx has LNA states 0..20 at 438.550 MHz"),
            "{e}"
        );
        assert!(
            check_device(
                &cfg("gains = { IFGR = 40, RFGR = 26 }", vhf),
                &dev("RSPdx", vhf)
            )
            .is_ok()
        );
        assert!(
            check_device(
                &cfg("gains = { IFGR = 40, RFGR = 27 }", vhf),
                &dev("RSPdx", vhf)
            )
            .is_err()
        );
        // Smaller models: the RSP1A tops out at 9, the RSP1 at 3 (so the default fails).
        assert!(
            check_device(
                &cfg("gains = { IFGR = 40, RFGR = 10 }", uhf),
                &dev("RSP1A", uhf)
            )
            .is_err()
        );
        assert!(check_device(&cfg("", uhf), &dev("RSP1", uhf)).is_err());
        assert!(
            check_device(
                &cfg("gains = { IFGR = 40, RFGR = 3 }", uhf),
                &dev("RSP1", uhf)
            )
            .is_ok()
        );
        // An unknown model is left to the driver.
        assert!(
            check_device(
                &cfg("gains = { IFGR = 40, RFGR = 27 }", uhf),
                &dev("UNKNOWN", uhf)
            )
            .is_ok()
        );
        // An SDRplay found without driver=sdrplay would run on the AGC: refuse.
        let plain = Config::from_parts(
            "[sdr]\nsource = \"soapy\"\nsample_rate = 2_016_000\ncenter_hz = 438_550_000\n[channel]\nfreq_hz = 438_650_000\n",
            &BTreeMap::new(),
        )
        .unwrap();
        let e = check_device(&plain, &dev("RSPdx", uhf))
            .unwrap_err()
            .to_string();
        assert!(e.contains("driver=sdrplay"), "{e}");
        // Other drivers are untouched.
        let mut hackrf = dev("HackRF One", uhf);
        hackrf.driver = "hackrf".into();
        assert!(check_device(&plain, &hackrf).is_ok());
    }

    /// A fake `rfwatch-soapy-rx` (shell script) so CI covers the streaming path
    /// without hardware or SoapySDR.
    fn fake_helper(name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("rfwatch-fake-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rfwatch-soapy-rx");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn soapy_cfg(helper: &std::path::Path) -> Config {
        let mut env = BTreeMap::new();
        env.insert(
            "RFWATCH_SDR_SOAPY_PATH".into(),
            helper.display().to_string(),
        );
        Config::from_parts(
            "[sdr]\nsource = \"soapy\"\nargs = \"driver=fake\"\nantenna = \"Antenna B\"\ngain_db = 32\n[channel]\nfreq_hz = 433650000\n",
            &env,
        )
        .unwrap()
    }

    async fn next_state(rx: &mut mpsc::Receiver<SourceState>) -> SourceState {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("state within 10 s")
            .expect("state channel open")
    }

    #[tokio::test]
    async fn soapy_source_streams_and_restarts_the_helper() {
        let helper = fake_helper(
            "ok",
            "printf '%s\\n' \"$@\" > \"$0.args\"\n\
             printf 'RFWSOAPY1\\tformat=cs16\\tfull_scale=32768\\tdriver=fake\\thardware=Fake One\\trate=960000\\tfreq=433550000\\tgain=32.0\\tantenna=Antenna B\\tbandwidth=0\\n'\n\
             head -c 131072 /dev/zero\n\
             exit 3",
        );
        let cfg = Arc::new(soapy_cfg(&helper));
        let (tx, mut rx) = mpsc::channel(64);
        let (stx, mut srx) = mpsc::channel(16);
        let counters = Arc::new(SourceCounters::default());
        let task = tokio::spawn(run_soapy(Arc::clone(&cfg), tx, stx, counters));

        let SourceState::Device(d) = next_state(&mut srx).await else {
            panic!("expected Device first");
        };
        assert_eq!(
            (
                d.hardware.as_str(),
                d.format,
                d.gain_db,
                d.requested_gain_db
            ),
            ("Fake One", IqFormat::Cs16, Some(32.0), Some(32.0))
        );
        assert_eq!(next_state(&mut srx).await, SourceState::Up);
        let SourceState::Down(msg) = next_state(&mut srx).await else {
            panic!("expected Down after the helper exits");
        };
        assert!(msg.contains("stopped streaming"), "{msg}");
        assert!(msg.contains('3'), "exit status in {msg}");
        // Backoff (1 s), then the helper runs again.
        assert!(matches!(next_state(&mut srx).await, SourceState::Device(_)));
        task.abort();

        assert!(matches!(rx.recv().await, Some(Chunk::Reset(_))));
        let mut bytes = 0;
        while let Ok(Some(c)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            match c {
                Chunk::Data { format, bytes: b } => {
                    assert_eq!(format, IqFormat::Cs16);
                    bytes += b.len();
                }
                Chunk::Reset(_) => {}
                Chunk::Eof => panic!("live source sent Eof"),
            }
        }
        assert!(bytes >= 131_072, "got {bytes} bytes");
        let args = std::fs::read_to_string(helper.with_extension("args")).unwrap();
        assert_eq!(args.lines().collect::<Vec<_>>(), cfg.soapy_args());
        assert!(args.contains("Antenna B\n"), "antenna is one argv entry");
        std::fs::remove_dir_all(helper.parent().unwrap()).ok();
    }

    #[tokio::test]
    async fn soapy_source_reports_open_failures() {
        // Not a helper header.
        let junk = fake_helper("junk", "echo hello; sleep 1");
        let (tx, _rx) = mpsc::channel(4);
        let (stx, mut srx) = mpsc::channel(4);
        let task = tokio::spawn(run_soapy(
            Arc::new(soapy_cfg(&junk)),
            tx,
            stx,
            Arc::default(),
        ));
        let SourceState::Down(msg) = next_state(&mut srx).await else {
            panic!()
        };
        assert!(msg.contains("not an rfwatch-soapy-rx header"), "{msg}");
        task.abort();
        // The device runs a different rate than the DSP chain expects: stay down.
        let rate = fake_helper(
            "rate",
            "printf 'RFWSOAPY1\\tformat=cs8\\tfull_scale=128\\tdriver=fake\\thardware=Fake\\trate=2000000\\tfreq=1\\tgain=agc\\tantenna=\\tbandwidth=0\\n'; sleep 1",
        );
        let (tx, _rx) = mpsc::channel(4);
        let (stx, mut srx) = mpsc::channel(4);
        let task = tokio::spawn(run_soapy(
            Arc::new(soapy_cfg(&rate)),
            tx,
            stx,
            Arc::default(),
        ));
        let SourceState::Down(msg) = next_state(&mut srx).await else {
            panic!()
        };
        assert!(msg.contains("runs 2000000 S/s"), "{msg}");
        task.abort();
        // Exits before the header (no device): the message says so.
        let gone = fake_helper("gone", "echo 'no device' >&2; exit 2");
        let (tx, _rx) = mpsc::channel(4);
        let (stx, mut srx) = mpsc::channel(4);
        let task = tokio::spawn(run_soapy(
            Arc::new(soapy_cfg(&gone)),
            tx,
            stx,
            Arc::default(),
        ));
        let SourceState::Down(msg) = next_state(&mut srx).await else {
            panic!()
        };
        assert!(msg.contains("exited before streaming"), "{msg}");
        task.abort();
        // Missing program.
        let (tx, _rx) = mpsc::channel(4);
        let (stx, mut srx) = mpsc::channel(4);
        let task = tokio::spawn(run_soapy(
            Arc::new(soapy_cfg(std::path::Path::new(
                "/nonexistent/rfwatch-soapy-rx",
            ))),
            tx,
            stx,
            Arc::default(),
        ));
        let SourceState::Down(msg) = next_state(&mut srx).await else {
            panic!()
        };
        assert!(msg.contains("cannot start"), "{msg}");
        task.abort();
        for p in [junk, rate, gone] {
            std::fs::remove_dir_all(p.parent().unwrap()).ok();
        }
    }

    #[test]
    fn chunk_holds_whole_samples_of_every_format() {
        for f in IqFormat::ALL {
            assert_eq!(CHUNK % f.bytes_per_sample(), 0, "{f}");
        }
    }

    #[tokio::test]
    async fn replay_sends_whole_samples_and_paces_by_format() {
        let mut env = BTreeMap::new();
        env.insert("RFWATCH_SDR_REALTIME".into(), "true".into());
        env.insert("RFWATCH_SDR_SOURCE".into(), "file".into());
        env.insert("RFWATCH_SDR_FILE".into(), "x.cf32".into());
        env.insert("RFWATCH_SDR_SAMPLE_RATE".into(), "240000".into());
        let cfg = Config::from_parts("[channel]\nfreq_hz = 433650000\n", &env).unwrap();
        assert_eq!(cfg.sdr.resolved_file_format(), Some(FileFormat::Cf32));
        // 0.05 s of cf32 at 240 kS/s plus 3 stray bytes; a reader that returns short reads.
        let len = 12_000 * 8 + 3;
        let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let reader = tokio::io::BufReader::with_capacity(1_000, &bytes[..]);
        let (tx, mut rx) = mpsc::channel(64);
        let t = Instant::now();
        replay(reader, IqFormat::Cf32, &cfg, &tx).await.unwrap();
        let el = t.elapsed();
        assert!(el >= Duration::from_millis(45), "paced {el:?}");
        let mut got = 0;
        assert!(matches!(rx.recv().await, Some(Chunk::Reset(_))));
        loop {
            match rx.recv().await {
                Some(Chunk::Data { format, bytes }) => {
                    assert_eq!(format, IqFormat::Cf32);
                    assert_eq!(bytes.len() % 8, 0);
                    got += bytes.len();
                }
                Some(Chunk::Eof) => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(got, 12_000 * 8);
    }
}
