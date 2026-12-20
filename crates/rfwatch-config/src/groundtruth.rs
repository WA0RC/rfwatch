//! `[groundtruth]`: where RFWatch learns what the station says it transmitted
//! (FR-16), to compare with what it heard over the air.

use serde::{Deserialize, Serialize};

use crate::Problem;

/// The ground-truth feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GroundTruthSource {
    /// No correlation (the default).
    #[default]
    None,
    /// FerroSpot's typed live stream (`GET /api/v1/stream`, SSE), read anonymously.
    FerrospotSse,
}

impl GroundTruthSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FerrospotSse => "ferrospot-sse",
        }
    }
}

/// Path used when `url` has none: FerroSpot's typed stream with the topics the
/// correlator reads (calls, modem for duplex, health for the MQTT broker).
pub const FERROSPOT_STREAM_PATH: &str = "/api/v1/stream?topics=calls,modem,health";

/// CA bundle used when `ca_file` is empty (Debian's `ca-certificates`).
pub const DEFAULT_CA_FILE: &str = "/etc/ssl/certs/ca-certificates.crt";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GroundTruth {
    /// `none` or `ferrospot-sse`.
    pub source: GroundTruthSource,
    /// `https://host[:port]` (or `http://` for a LAN address). Without a path the
    /// typed stream path is added ([`FERROSPOT_STREAM_PATH`]).
    pub url: String,
    /// How far apart the station's TX report and the carrier may be, each way.
    pub tolerance_ms: u32,
    /// PEM CA bundle for `https://`; empty = [`DEFAULT_CA_FILE`].
    pub ca_file: String,
}

impl Default for GroundTruth {
    fn default() -> Self {
        Self {
            source: GroundTruthSource::None,
            url: String::new(),
            tolerance_ms: 3_000,
            ca_file: String::new(),
        }
    }
}

/// A parsed `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpUrl {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

impl HttpUrl {
    /// The `Host` header value (port only when not the scheme's default).
    #[must_use]
    pub fn host_header(&self) -> String {
        let default = if self.tls { 443 } else { 80 };
        if self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Parse `http(s)://host[:port][/path]`; `default_path` when the path is empty or `/`.
/// No userinfo, no IPv6 literals, no fragments.
pub fn parse_http_url(url: &str, default_path: &str) -> Result<HttpUrl, String> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("must not contain spaces or control characters".into());
    }
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("must start with https:// or http://".into());
    };
    let (authority, path) = rest
        .find(['/', '?'])
        .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    if authority.contains('@') || authority.contains('[') || path.contains('#') {
        return Err("no user info, IPv6 literal or fragment".into());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| format!("bad port '{p}'"))?,
        ),
        None => (authority, if tls { 443 } else { 80 }),
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(format!("bad host '{host}'"));
    }
    let path = match path {
        "" | "/" => default_path.to_string(),
        p if p.starts_with('?') => format!("/{p}"),
        p => p.to_string(),
    };
    Ok(HttpUrl {
        tls,
        host: host.to_ascii_lowercase(),
        port,
        path,
    })
}

impl GroundTruth {
    /// The stream URL, if the source needs one and it parses.
    pub fn stream_url(&self) -> Result<HttpUrl, String> {
        parse_http_url(&self.url, FERROSPOT_STREAM_PATH)
    }

    /// The CA bundle path in force.
    #[must_use]
    pub fn ca_path(&self) -> &str {
        if self.ca_file.is_empty() {
            DEFAULT_CA_FILE
        } else {
            &self.ca_file
        }
    }

    /// Path-addressed problems of the top-level `[groundtruth]` (part of `Config::validate`).
    #[must_use]
    pub fn problems(&self) -> Vec<Problem> {
        self.problems_at("groundtruth")
    }

    /// Problems with paths under `prefix` (`groundtruth`, `channel[1].groundtruth`).
    #[must_use]
    pub fn problems_at(&self, prefix: &str) -> Vec<Problem> {
        let mut p = Vec::new();
        let mut bad = |key: &str, message: String| {
            p.push(Problem {
                path: format!("{prefix}.{key}"),
                message,
            });
        };
        if !(250..=30_000).contains(&self.tolerance_ms) {
            bad("tolerance_ms", "must be 250-30000".into());
        }
        if self.ca_file.chars().any(char::is_control) {
            bad("ca_file", "must not contain control characters".into());
        }
        match self.source {
            GroundTruthSource::None => {}
            GroundTruthSource::FerrospotSse => {
                if self.url.is_empty() {
                    bad(
                        "url",
                        "required when groundtruth.source = \"ferrospot-sse\" (e.g. https://pi5.example.net)"
                            .into(),
                    );
                } else if let Err(e) = self.stream_url() {
                    bad("url", format!("'{}': {e}", self.url));
                }
            }
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gt(source: GroundTruthSource, url: &str) -> GroundTruth {
        GroundTruth {
            source,
            url: url.into(),
            ..GroundTruth::default()
        }
    }

    #[test]
    fn off_by_default_and_valid() {
        let g = GroundTruth::default();
        assert_eq!(g.source, GroundTruthSource::None);
        assert_eq!(g.problems(), Vec::<Problem>::new());
        assert_eq!(g.ca_path(), DEFAULT_CA_FILE);
    }

    #[test]
    fn urls_parse_with_default_path() {
        let u = parse_http_url("https://pi5.ferro.op.rowkar.net", FERROSPOT_STREAM_PATH).unwrap();
        assert!(u.tls);
        assert_eq!(u.host, "pi5.ferro.op.rowkar.net");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, FERROSPOT_STREAM_PATH);
        assert_eq!(u.host_header(), "pi5.ferro.op.rowkar.net");
        let u = parse_http_url("http://10.10.100.130:8080/", "/x").unwrap();
        assert!(!u.tls);
        assert_eq!((u.port, u.path.as_str()), (8080, "/x"));
        assert_eq!(u.host_header(), "10.10.100.130:8080");
        let u = parse_http_url("https://h/api/v1/stream?topics=calls", "/x").unwrap();
        assert_eq!(u.path, "/api/v1/stream?topics=calls");
        let u = parse_http_url("https://H.example:8443?topics=calls", "/x").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("h.example", 8443));
        assert_eq!(u.path, "/?topics=calls");
    }

    #[test]
    fn bad_urls_are_rejected() {
        for u in [
            "ftp://h",
            "https://",
            "https://h:0",
            "https://h:99999",
            "https://u@h",
            "https://[::1]:80",
            "https://h/a b",
            "https://h_x",
            "https://h/#frag",
        ] {
            assert!(parse_http_url(u, "/").is_err(), "{u}");
        }
    }

    #[test]
    fn source_needs_a_url_and_sane_tolerance() {
        let paths = |g: &GroundTruth| g.problems().into_iter().map(|p| p.path).collect::<Vec<_>>();
        assert_eq!(
            paths(&gt(GroundTruthSource::FerrospotSse, "")),
            ["groundtruth.url"]
        );
        assert_eq!(
            paths(&gt(GroundTruthSource::FerrospotSse, "pi5:8080")),
            ["groundtruth.url"]
        );
        assert_eq!(
            paths(&gt(GroundTruthSource::FerrospotSse, "https://pi5.example")),
            Vec::<String>::new()
        );
        let mut g = gt(GroundTruthSource::None, "");
        g.tolerance_ms = 100;
        assert_eq!(paths(&g), ["groundtruth.tolerance_ms"]);
    }
}
