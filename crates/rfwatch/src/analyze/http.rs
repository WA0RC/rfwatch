//! A minimal HTTP/1.1 GET for `--url` (plain HTTP on the LAN or Tailscale;
//! RFWatch's own API has no TLS). Paginates `/api/v1/history`.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

/// `http://host:port[/prefix]` → (`host:port`, host, prefix).
fn split(url: &str) -> anyhow::Result<(String, String, String)> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("--url must be http://host:port (got {url})"))?;
    let (authority, prefix) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(h, _)| h)
        .to_string();
    let addr = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("/{}", prefix.trim_end_matches('/'))
    };
    Ok((addr, host, prefix))
}

/// Body of `GET url + path`; errors on a non-200 status.
pub fn get(url: &str, path: &str) -> anyhow::Result<String> {
    use std::net::ToSocketAddrs as _;
    let (addr, host, prefix) = split(url)?;
    let sock = addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| anyhow::anyhow!("{addr}: no address"))?;
    let mut s = TcpStream::connect_timeout(&sock, Duration::from_secs(10))?;
    s.set_read_timeout(Some(Duration::from_secs(120)))?;
    write!(
        s,
        "GET {prefix}{path} HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\nUser-Agent: rfwatch-analyze\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    parse_response(&raw)
}

/// Status line, headers, then a plain or chunked body.
pub fn parse_response(raw: &[u8]) -> anyhow::Result<String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = &raw[split + 4..];
    let status = head.split_whitespace().nth(1).unwrap_or("");
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_vec()
    };
    let text = String::from_utf8(body)?;
    if status != "200" {
        anyhow::bail!(
            "HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        );
    }
    Ok(text)
}

fn dechunk(mut b: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = b
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow::anyhow!("bad chunk"))?;
        let size_s = String::from_utf8_lossy(&b[..eol]);
        let size = usize::from_str_radix(size_s.split(';').next().unwrap_or("").trim(), 16)?;
        b = &b[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        anyhow::ensure!(b.len() >= size, "short chunk");
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
}

/// Every channel's history between `since` and `until`, all pages.
pub fn history(url: &str, since: Option<f64>, until: Option<f64>) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut after: Option<u64> = None;
    let mut warned = false;
    loop {
        let mut path = "/api/v1/history?channel=*&limit=5000".to_string();
        if let Some(s) = since {
            let _ = write!(path, "&since={s}");
        }
        if let Some(u) = until {
            let _ = write!(path, "&until={u}");
        }
        if let Some(a) = after {
            let _ = write!(path, "&after={a}");
        }
        let v: Value = serde_json::from_str(&get(url, &path)?)?;
        if v["truncated"].as_bool() == Some(true) && !warned {
            warned = true;
            eprintln!(
                "note: the instance's history ring no longer holds the start of this window (oldest {}); \
                 enable [record] for a full log",
                v["oldest"].as_str().unwrap_or("?")
            );
        }
        if let Some(rows) = v["rows"].as_array() {
            out.extend(rows.iter().cloned());
        }
        match v["next"].as_u64() {
            Some(n) => after = Some(n),
            None => return Ok(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_chunked_responses() {
        let plain = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(parse_response(plain).unwrap(), "{}");
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n{\"a\r\n4\r\n\":1}\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), "{\"a\":1}");
        let e = parse_response(b"HTTP/1.1 404 Not Found\r\n\r\nnope").unwrap_err();
        assert!(e.to_string().contains("404"));
        assert_eq!(
            split("http://10.10.100.130:8090").unwrap(),
            (
                "10.10.100.130:8090".into(),
                "10.10.100.130".into(),
                String::new()
            )
        );
        assert_eq!(split("http://h/rf/").unwrap().2, "/rf");
        assert!(split("https://h").is_err());
    }
}
