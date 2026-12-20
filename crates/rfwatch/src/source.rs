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

use rfwatch_config::{Config, FileFormat};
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
