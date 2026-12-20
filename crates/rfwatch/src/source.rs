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
    Up,
    Down(String),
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
}

fn command(code: u8, value: u32) -> [u8; 5] {
    let v = value.to_be_bytes();
    [code, v[0], v[1], v[2], v[3]]
}

/// Commands that tune the dongle to the configured channel.
#[must_use]
pub fn tune_commands(cfg: &Config) -> Vec<[u8; 5]> {
    let mut c = vec![
        command(cmd::SET_SAMPLE_RATE, cfg.sdr.sample_rate),
        command(
            cmd::SET_FREQ,
            u32::try_from(cfg.sdr.center_hz).unwrap_or(u32::MAX),
        ),
        command(cmd::SET_FREQ_CORRECTION, cfg.sdr.ppm as u32),
        command(cmd::SET_AGC_MODE, 0),
    ];
    match cfg.sdr.gain_db {
        Some(g) => {
            c.push(command(cmd::SET_GAIN_MODE, 1));
            c.push(command(cmd::SET_GAIN, (g * 10.0).round() as u32));
        }
        None => c.push(command(cmd::SET_GAIN_MODE, 0)),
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
    let (tuner, gains) =
        parse_greeting(&greet).ok_or_else(|| anyhow::anyhow!("not an rtl_tcp server"))?;
    tracing::info!(tuner, gains, addr = %cfg.sdr.rtl_tcp, "rtl_tcp connected");
    for c in tune_commands(cfg) {
        s.write_all(&c).await?;
    }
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
        let c = tune_commands(&cfg);
        assert_eq!(c[0], [0x02, 0x00, 0x0e, 0xa6, 0x00]); // 960000
        assert_eq!(c[1], [0x01, 0x19, 0xd7, 0x72, 0xb0]); // 433550000
        assert_eq!(c[2], [0x05, 0xff, 0xff, 0xff, 0xfd]); // -3 ppm
        assert_eq!(c[4], [0x03, 0, 0, 0, 1]);
        assert_eq!(c[5], [0x04, 0, 0, 0, 125]);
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
