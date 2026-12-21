//! DSD-neo: run it as a child process fed with our discriminator audio over
//! UDP, and read decoded calls from its NDJSON API (`--api`, loopback).
//!
//! The API's event rows carry `source_id`/`target_id`, `src_str`/`tgt_str`
//! (D-Star/YSF/M17 callsigns), `access_code_kind`/`access_code` (DMR colour
//! code), `crc_invalid`, `sysid_string` and `alias` (DMR/P25 talker alias).
//! `rpt1`/`rpt2` (D-Star RPT1/RPT2, YSF uplink/downlink) come from RFWatch's
//! DSD-neo patch (`patches/dsd-neo`, decision 40). Field use here is tolerant:
//! a row missing a field just leaves it out.

use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// What the decoder said about one call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decoded {
    /// Protocol hint, e.g. `DMR_CC_1` or `DSTAR`.
    pub protocol: Option<String>,
    pub src: Option<String>,
    pub dst: Option<String>,
    /// D-Star RPT1 / RPT2 (YSF: uplink / downlink), as decoded (`WA0RC  B`).
    pub rpt1: Option<String>,
    pub rpt2: Option<String>,
    /// Talker alias (DMR embedded LC / data, P25), as decoded so far.
    pub alias: Option<String>,
    pub src_id: Option<u64>,
    pub dst_id: Option<u64>,
    pub slot: Option<u64>,
    pub cc: Option<u64>,
    pub crc_err: bool,
    /// The decoder revised a row it already sent.
    pub update: bool,
}

/// Messages from the decoder task.
#[derive(Debug, Clone, PartialEq)]
pub enum DecoderMsg {
    Up,
    Down(String),
    Call(Decoded),
}

/// Parse one API line; `None` for lines that aren't committed event rows.
#[must_use]
pub fn parse_line(line: &str) -> Option<Decoded> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("type")?.as_str()? != "event" {
        return None;
    }
    let row = v.get("row")?;
    let s = |k: &str| {
        row.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
    };
    let n = |k: &str| row.get(k).and_then(Value::as_u64).filter(|x| *x != 0);
    let cc = match row.get("access_code_kind").and_then(Value::as_u64) {
        Some(1) => row.get("access_code").and_then(Value::as_u64),
        _ => None,
    };
    let d = Decoded {
        protocol: s("sysid_string"),
        src: s("src_str"),
        dst: s("tgt_str"),
        rpt1: s("rpt1"),
        rpt2: s("rpt2"),
        alias: s("alias"),
        src_id: n("source_id"),
        dst_id: n("target_id"),
        slot: row.get("slot").and_then(Value::as_u64),
        cc,
        crc_err: row.get("crc_invalid").and_then(Value::as_u64) == Some(1),
        update: v.get("update").and_then(Value::as_bool).unwrap_or(false),
    };
    // A row with no identity at all says nothing useful.
    (d.src.is_some()
        || d.dst.is_some()
        || d.rpt1.is_some()
        || d.rpt2.is_some()
        || d.src_id.is_some()
        || d.dst_id.is_some())
    .then_some(d)
}

/// Run DSD-neo and follow its API, restarting with backoff. Never returns.
pub async fn run(path: String, args: Vec<String>, api_port: u16, tx: mpsc::Sender<DecoderMsg>) {
    let mut backoff = Duration::from_secs(2);
    loop {
        tracing::info!(%path, ?args, "starting decoder");
        let child = tokio::process::Command::new(&path)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                let _ = tx
                    .send(DecoderMsg::Down(format!("spawn failed: {e}")))
                    .await;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(60));
                continue;
            }
        };
        let follow = follow_api(api_port, &tx);
        tokio::select! {
            status = child.wait() => {
                let msg = format!("decoder exited: {status:?}");
                tracing::warn!("{msg}");
                let _ = tx.send(DecoderMsg::Down(msg)).await;
            }
            r = follow => {
                let msg = format!("decoder API lost: {r:?}");
                tracing::warn!("{msg}");
                let _ = tx.send(DecoderMsg::Down(msg)).await;
                let _ = child.kill().await;
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

async fn follow_api(port: u16, tx: &mpsc::Sender<DecoderMsg>) -> anyhow::Result<()> {
    // DSD-neo starts its API before decoding; give it a moment.
    let mut stream = None;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Ok(s) = TcpStream::connect(("127.0.0.1", port)).await {
            stream = Some(s);
            break;
        }
    }
    let stream = stream.ok_or_else(|| anyhow::anyhow!("API port {port} never opened"))?;
    let (r, mut w) = stream.into_split();
    w.write_all(b"{\"id\":1,\"cmd\":\"subscribe\",\"topics\":[\"event\"]}\n")
        .await?;
    tx.send(DecoderMsg::Up).await?;
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(d) = parse_line(&line) {
            tx.send(DecoderMsg::Call(d)).await?;
        }
    }
    anyhow::bail!("API closed the connection")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dmr_and_dstar_rows() {
        let dmr = r#"{"type":"event","seq":12,"update":false,"row":{"source_id":3192577,"target_id":313136,"src_str":"","tgt_str":"","slot":1,"access_code_kind":1,"access_code":1,"crc_invalid":0,"sysid_string":"DMR_CC_1"}}"#;
        let d = parse_line(dmr).unwrap();
        assert_eq!(d.src_id, Some(3_192_577));
        assert_eq!(d.dst_id, Some(313_136));
        assert_eq!((d.slot, d.cc, d.crc_err), (Some(1), Some(1), false));
        assert_eq!(d.protocol.as_deref(), Some("DMR_CC_1"));

        let ds = r#"{"type":"event","seq":3,"update":true,"row":{"source_id":0,"target_id":0,"src_str":"K1ORY /ID52","tgt_str":"CQCQCQ  ","crc_invalid":1}}"#;
        let d = parse_line(ds).unwrap();
        assert_eq!(d.src.as_deref(), Some("K1ORY /ID52"));
        assert_eq!(d.dst.as_deref(), Some("CQCQCQ"));
        assert_eq!((d.src_id, d.crc_err, d.update), (None, true, true));
    }

    #[test]
    fn parses_rpt_and_alias_fields() {
        // A patched DSD-neo row (patches/dsd-neo): the repeater's callsigns in RPT1/RPT2.
        let ds = r#"{"type":"event","seq":4,"update":false,"row":{"source_id":0,"target_id":0,"src_str":"KD0JWD  ","tgt_str":"CQCQCQ  ","rpt1":"WA0RC  B","rpt2":"WA0RC  G","alias":"","crc_invalid":0,"sysid_string":"DSTAR"}}"#;
        let d = parse_line(ds).unwrap();
        assert_eq!(d.rpt1.as_deref(), Some("WA0RC  B"));
        assert_eq!(d.rpt2.as_deref(), Some("WA0RC  G"));
        assert_eq!(d.alias, None);
        // An unpatched decoder: no rpt keys, nothing invented.
        let old = r#"{"type":"event","seq":5,"row":{"src_str":"KD0JWD","tgt_str":"CQCQCQ"}}"#;
        let d = parse_line(old).unwrap();
        assert_eq!((d.rpt1, d.rpt2), (None, None));
        // DMR talker alias.
        let dmr = r#"{"type":"event","seq":6,"update":true,"row":{"source_id":3192577,"target_id":9,"src_str":"","tgt_str":"","alias":"KD0JWD Derek","access_code_kind":1,"access_code":1}}"#;
        let d = parse_line(dmr).unwrap();
        assert_eq!(d.alias.as_deref(), Some("KD0JWD Derek"));
        // Route text alone is an identity.
        assert!(parse_line(r#"{"type":"event","row":{"rpt1":"WA0RC  B"}}"#).is_some());
    }

    #[test]
    fn ignores_other_lines() {
        assert!(parse_line(r#"{"type":"call","slots":[]}"#).is_none());
        assert!(parse_line(r#"{"id":1,"status":"ok"}"#).is_none());
        assert!(parse_line("not json").is_none());
        assert!(parse_line(r#"{"type":"event","row":{"source_id":0}}"#).is_none());
    }
}
