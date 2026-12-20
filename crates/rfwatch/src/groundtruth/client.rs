//! The ground-truth stream client: a read-only SSE `GET` over HTTPS (rustls,
//! ring provider, roots from the system CA bundle) or plain HTTP, with
//! reconnects and exponential backoff (1 s → 60 s).
//!
//! The request is HTTP/1.0, so the server sends the stream close-delimited and
//! no chunked decoder is needed. A reconnect sends the last event id back as
//! `Last-Event-ID`; FerroSpot then replays what was missed, or starts with a
//! fresh `snapshot`. No credentials are ever sent (FerroSpot's anonymous view).

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use rfwatch_config::{GroundTruth, HttpUrl};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

use super::GtMsg;
use super::sse::SseParser;

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A session that lasted this long resets the backoff.
const STABLE: Duration = Duration::from_secs(60);
/// Connect, TLS handshake and response head.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// No bytes for this long = dead stream (FerroSpot sends a heartbeat every 5 s).
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_HEAD: usize = 16 * 1024;

trait Conn: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Conn for T {}

/// Run until the receiver is dropped.
pub async fn run(cfg: GroundTruth, tx: mpsc::Sender<GtMsg>) {
    let url = match cfg.stream_url() {
        Ok(u) => u,
        Err(e) => {
            let _ = tx.send(GtMsg::Down(format!("bad url: {e}"))).await;
            return;
        }
    };
    let mut tls: Option<TlsConnector> = None;
    let mut parser = SseParser::default();
    let mut backoff = BACKOFF_MIN;
    loop {
        let began = Instant::now();
        let why = match session(&cfg, &url, &mut tls, &mut parser, &tx).await {
            Ok(()) => "stream closed by the server".to_string(),
            Err(e) => format!("{e:#}"),
        };
        if tx.send(GtMsg::Down(why)).await.is_err() {
            return;
        }
        if began.elapsed() >= STABLE {
            backoff = BACKOFF_MIN;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

fn tls_connector(ca_path: &str) -> anyhow::Result<TlsConnector> {
    let certs = CertificateDer::pem_file_iter(ca_path)
        .with_context(|| format!("reading CA bundle {ca_path}"))?;
    let mut roots = RootCertStore::empty();
    let (added, _skipped) = roots.add_parsable_certificates(certs.filter_map(Result::ok));
    if added == 0 {
        bail!("no usable CA certificates in {ca_path}");
    }
    // rustls 0.23.48 deprecates the ring provider for its lack of post-quantum key
    // exchange; that protects long-term secrecy, which a read-only status feed does
    // not need, and ring keeps the cross build free of CMake (decision 23).
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("TLS setup")?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// The request head. `last_id` only when it is plain printable ASCII.
pub fn request(url: &HttpUrl, last_id: Option<&str>) -> String {
    let mut r = format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nUser-Agent: rfwatch/{}\r\n",
        url.path,
        url.host_header(),
        env!("CARGO_PKG_VERSION")
    );
    if let Some(id) =
        last_id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic()))
    {
        r.push_str("Last-Event-ID: ");
        r.push_str(id);
        r.push_str("\r\n");
    }
    r.push_str("\r\n");
    r
}

/// Check a response head: status 200 and an event stream.
pub fn check_head(head: &str) -> anyhow::Result<()> {
    let status = head.split("\r\n").next().unwrap_or_default();
    let code: u16 = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| {
            anyhow!(
                "bad status line '{}'",
                status.chars().take(80).collect::<String>()
            )
        })?;
    let header = |name: &str| {
        head.split("\r\n").skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };
    if code != 200 {
        let to = header("location").map_or(String::new(), |l| format!(" to {l}"));
        bail!("HTTP {code}{to}");
    }
    let ct = header("content-type").unwrap_or_default();
    if !ct.to_ascii_lowercase().starts_with("text/event-stream") {
        bail!("not an event stream (content-type '{ct}')");
    }
    Ok(())
}

async fn connect(
    cfg: &GroundTruth,
    url: &HttpUrl,
    tls: &mut Option<TlsConnector>,
) -> anyhow::Result<Box<dyn Conn>> {
    let tcp = TcpStream::connect((url.host.as_str(), url.port))
        .await
        .with_context(|| format!("connecting to {}:{}", url.host, url.port))?;
    let _ = tcp.set_nodelay(true);
    if !url.tls {
        return Ok(Box::new(tcp));
    }
    let connector = match tls {
        Some(c) => c.clone(),
        None => tls.insert(tls_connector(cfg.ca_path())?).clone(),
    };
    let name = ServerName::try_from(url.host.clone()).context("TLS server name")?;
    let stream = connector
        .connect(name, tcp)
        .await
        .context("TLS handshake")?;
    Ok(Box::new(stream))
}

/// One connection: returns `Ok` at a clean end of stream, else the error.
async fn session(
    cfg: &GroundTruth,
    url: &HttpUrl,
    tls: &mut Option<TlsConnector>,
    parser: &mut SseParser,
    tx: &mpsc::Sender<GtMsg>,
) -> anyhow::Result<()> {
    parser.reset();
    let opened = tokio::time::timeout(CONNECT_TIMEOUT, async {
        let mut conn = connect(cfg, url, tls).await?;
        conn.write_all(request(url, parser.last_id()).as_bytes())
            .await?;
        conn.flush().await?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = conn.read(&mut chunk).await?;
            if n == 0 {
                bail!("connection closed before the response head");
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let rest = buf.split_off(i + 4);
                check_head(&String::from_utf8_lossy(&buf[..i]))?;
                return Ok((conn, rest));
            }
            if buf.len() > MAX_HEAD {
                bail!("response head larger than {MAX_HEAD} bytes");
            }
        }
    })
    .await;
    let (mut conn, rest) = match opened {
        Ok(r) => r?,
        Err(_) => bail!("no response within {}s", CONNECT_TIMEOUT.as_secs()),
    };
    if tx.send(GtMsg::Up).await.is_err() {
        return Ok(());
    }
    let mut pending = rest;
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        for e in parser.feed(&pending).map_err(|e| anyhow!(e))? {
            if tx.send(GtMsg::Event(e)).await.is_err() {
                return Ok(());
            }
        }
        let n = match tokio::time::timeout(IDLE_TIMEOUT, conn.read(&mut chunk)).await {
            Ok(r) => r.context("reading the stream")?,
            Err(_) => bail!("no data for {}s", IDLE_TIMEOUT.as_secs()),
        };
        if n == 0 {
            return Ok(());
        }
        pending = chunk[..n].to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rfwatch_config::{GroundTruthSource, parse_http_url};
    use tokio::net::TcpListener;

    #[test]
    fn request_head_and_last_event_id() {
        let u =
            parse_http_url("https://pi5.example", rfwatch_config::FERROSPOT_STREAM_PATH).unwrap();
        let r = request(&u, None);
        assert!(r.starts_with(
            "GET /api/v1/stream?topics=calls,modem,health HTTP/1.0\r\nHost: pi5.example\r\n"
        ));
        assert!(r.ends_with("\r\n\r\n") && !r.contains("Last-Event-ID"));
        assert!(!r.to_ascii_lowercase().contains("authorization") && !r.contains("Cookie"));
        let r = request(&u, Some("7fcfd565-108"));
        assert!(r.contains("\r\nLast-Event-ID: 7fcfd565-108\r\n"));
        // An id that could break the header is not sent.
        assert!(!request(&u, Some("a\rb")).contains("Last-Event-ID"));
    }

    #[test]
    fn heads_are_checked() {
        assert!(
            check_head(
                "HTTP/1.0 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache"
            )
            .is_ok()
        );
        let e = check_head(
            "HTTP/1.1 308 Permanent Redirect\r\nlocation: https://10.10.100.130/api/v1/stream",
        )
        .unwrap_err()
        .to_string();
        assert_eq!(e, "HTTP 308 to https://10.10.100.130/api/v1/stream");
        assert!(check_head("HTTP/1.0 401 Unauthorized\r\ncontent-type: application/json").is_err());
        assert!(check_head("HTTP/1.0 200 OK\r\ncontent-type: application/json").is_err());
        assert!(check_head("garbage").is_err());
    }

    #[test]
    fn tls_setup_reads_a_pem_bundle() {
        assert!(tls_connector("/nonexistent/ca.pem").is_err());
        let dir = std::env::temp_dir().join(format!("rfwatch-gt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.pem");
        std::fs::write(&empty, "").unwrap();
        assert!(tls_connector(empty.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A local plain-HTTP server: first connection sends a snapshot and closes,
    /// the second must carry `Last-Event-ID`.
    #[tokio::test]
    async fn streams_events_and_reconnects_with_last_event_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut heads = Vec::new();
            for body in [
                "id: b-1\nevent: snapshot\ndata: {\"status\":{}}\n\n",
                "id: b-2\nevent: heartbeat\ndata: {\"server_ms\":1000}\n\n",
            ] {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 2048];
                let n = s.read(&mut buf).await.unwrap();
                heads.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                s.write_all(b"HTTP/1.0 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
                    .await
                    .unwrap();
                s.write_all(body.as_bytes()).await.unwrap();
                s.shutdown().await.unwrap();
            }
            heads
        });
        let cfg = GroundTruth {
            source: GroundTruthSource::FerrospotSse,
            url: format!("http://{addr}"),
            ..GroundTruth::default()
        };
        let (tx, mut rx) = mpsc::channel(16);
        let client = tokio::spawn(run(cfg, tx));
        let mut got = Vec::new();
        while got.len() < 6 {
            let m = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap()
                .unwrap();
            got.push(m);
        }
        client.abort();
        assert_eq!(got[0], GtMsg::Up);
        assert!(matches!(&got[1], GtMsg::Event(e) if e.event == "snapshot"));
        assert_eq!(got[2], GtMsg::Down("stream closed by the server".into()));
        assert_eq!(got[3], GtMsg::Up);
        assert!(matches!(&got[4], GtMsg::Event(e) if e.event == "heartbeat"));
        let heads = server.await.unwrap();
        assert!(!heads[0].contains("Last-Event-ID"));
        assert!(heads[1].contains("Last-Event-ID: b-1\r\n"), "{}", heads[1]);
    }
}
