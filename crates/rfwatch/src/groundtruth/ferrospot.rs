//! FerroSpot's typed live stream (`GET /api/v1/stream`, FerroSpot #146 and its
//! decision 44), as far as the correlator needs it.
//!
//! Events read (anonymous viewer, `?topics=calls,modem,health`):
//!
//! - `snapshot` (first, or after a gap the server can't replay):
//!   `{status: {radio: {duplex, rx_frequency_hz, tx_frequency_hz}, last_heard: [Call…], connected, …}, health, …}`
//! - `call`: `{action: "start"|"update"|"end", call: Call}` where `Call` is
//!   `{mode, source: "rf"|"network", slot?, from, from_id?, to, started (RFC 3339),
//!   duration_s? (absent while active), state: "start"|"end"|"lost"|"timeout"|"rejected", late_entry?}`
//! - `modem`: `{mode, radio: {duplex, …}, …}`
//! - `health`: `{status, version, broker_connected}`
//! - `heartbeat` (no id): `{interval_ms, server_ms, version}`
//!
//! A call is identified as FerroSpot does (`same_call`): mode, slot, `started`, `from`.
//! The hotspot transmits a network call, and an RF call only when duplex (it
//! repeats it); `ferrospot_modem_transmitting` uses the same rule. A
//! `rejected` call was never relayed. FerroSpot does not report CW IDs or DMR
//! beacons yet.

use serde_json::Value;

use super::sse::SseEvent;
use crate::query::parse_time;

/// One call as the correlator sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct FsCall {
    /// mode|slot|started|from.
    pub key: String,
    pub mode: String,
    pub slot: Option<u64>,
    /// `rf` or `network`.
    pub source: String,
    pub from: String,
    pub to: String,
    /// Unix seconds (FerroSpot's clock).
    pub start: f64,
    /// `None` while active.
    pub end: Option<f64>,
    pub state: String,
}

impl FsCall {
    #[must_use]
    pub fn active(&self) -> bool {
        self.state == "start"
    }
}

/// What a stream event tells the correlator.
#[derive(Debug, Clone, PartialEq)]
pub enum FsUpdate {
    Snapshot {
        duplex: Option<bool>,
        broker: Option<bool>,
        calls: Vec<FsCall>,
    },
    Call(FsCall),
    Duplex(bool),
    Broker(bool),
    Heartbeat {
        server_s: f64,
    },
}

/// Parse one call object; `None` when a required field is missing.
#[must_use]
pub fn call(v: &Value) -> Option<FsCall> {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    let mode = s("mode")?.to_string();
    let from = s("from").unwrap_or_default().to_string();
    let started = s("started")?;
    let start = parse_time(started)?;
    let slot = v.get("slot").and_then(Value::as_u64);
    let state = s("state").unwrap_or("end").to_string();
    let end = if state == "start" {
        None
    } else {
        Some(
            start
                + v.get("duration_s")
                    .and_then(Value::as_f64)
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .unwrap_or(0.0),
        )
    };
    Some(FsCall {
        key: format!(
            "{mode}|{}|{started}|{from}",
            slot.map_or(String::new(), |n| n.to_string())
        ),
        mode,
        slot,
        source: s("source").unwrap_or_default().to_string(),
        from,
        to: s("to").unwrap_or_default().to_string(),
        start,
        end,
        state,
    })
}

fn duplex(radio_parent: &Value) -> Option<bool> {
    radio_parent
        .get("radio")
        .and_then(|r| r.get("duplex"))
        .and_then(Value::as_bool)
}

/// Parse a stream event. `Ok(None)` for events the correlator ignores.
pub fn parse(e: &SseEvent) -> Result<Option<FsUpdate>, String> {
    let known = matches!(
        e.event.as_str(),
        "snapshot" | "call" | "modem" | "health" | "heartbeat"
    );
    if !known {
        return Ok(None);
    }
    let v: Value =
        serde_json::from_str(&e.data).map_err(|err| format!("{} event: {err}", e.event))?;
    let bad = |what: &str| format!("{} event without {what}", e.event);
    Ok(Some(match e.event.as_str() {
        "snapshot" => {
            let status = v.get("status").ok_or_else(|| bad("status"))?;
            let calls = status
                .get("last_heard")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |a| a.iter().filter_map(call).collect());
            FsUpdate::Snapshot {
                duplex: duplex(status),
                broker: v
                    .get("health")
                    .and_then(|h| h.get("broker_connected"))
                    .or_else(|| status.get("connected"))
                    .and_then(Value::as_bool),
                calls,
            }
        }
        "call" => FsUpdate::Call(
            v.get("call")
                .and_then(call)
                .ok_or_else(|| bad("a call with mode and started"))?,
        ),
        "modem" => match duplex(&v) {
            Some(d) => FsUpdate::Duplex(d),
            None => return Ok(None), // no radio settings known yet
        },
        "health" => FsUpdate::Broker(
            v.get("broker_connected")
                .and_then(Value::as_bool)
                .ok_or_else(|| bad("broker_connected"))?,
        ),
        _ => FsUpdate::Heartbeat {
            server_s: v
                .get("server_ms")
                .and_then(Value::as_f64)
                .ok_or_else(|| bad("server_ms"))?
                / 1000.0,
        },
    }))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Shapes recorded from ferro-pi5's anonymous stream on 2026-12-20 (callsigns replaced).
    pub const SNAPSHOT: &str = r#"{"health":{"broker_connected":true,"status":"ok","version":"0.1.0"},"history":{"calls":[],"minutes":[],"samples":[]},"services":{"run":[]},"status":{"connected":true,"dmr_networks":{"BM":{"state":"logged_in"}},"host":"ferro-pi5","last_heard":[{"ber_pct":0.0,"duration_s":0.8399832248687744,"from":"N0AAA","from_id":3118583,"lookup":"found","loss_pct":0.0,"mode":"DMR","slot":2,"source":"network","started":"2026-12-20T03:09:35.044Z","state":"end","to":"TG 313136"},{"from":"N0BBB","mode":"DMR","slot":2,"source":"network","started":"2026-12-20T03:09:40.000Z","state":"start","to":"TG 313136"}],"mode":"DMR","modem_open":true,"radio":{"duplex":true,"rx_frequency_hz":433650000,"tx_frequency_hz":438650000}}}"#;

    pub fn ev(event: &str, data: &str) -> SseEvent {
        SseEvent {
            event: event.into(),
            data: data.into(),
            id: Some("7fcfd565-108".into()),
        }
    }

    #[test]
    fn snapshot_gives_duplex_broker_and_calls() {
        let Some(FsUpdate::Snapshot {
            duplex,
            broker,
            calls,
        }) = parse(&ev("snapshot", SNAPSHOT)).unwrap()
        else {
            panic!("not a snapshot");
        };
        assert_eq!((duplex, broker), (Some(true), Some(true)));
        assert_eq!(calls.len(), 2);
        let c = &calls[0];
        assert_eq!(c.key, "DMR|2|2026-12-20T03:09:35.044Z|N0AAA");
        assert_eq!(c.source, "network");
        assert!(!c.active());
        let start = parse_time("2026-12-20T03:09:35.044Z").unwrap();
        assert!((c.start - start).abs() < 1e-6);
        assert!((c.end.unwrap() - start - 0.84).abs() < 1e-3);
        assert!(calls[1].active() && calls[1].end.is_none());
    }

    #[test]
    fn call_modem_health_heartbeat() {
        let start = r#"{"action":"start","call":{"from":"N0CCC","mode":"YSF","source":"rf","started":"2026-12-20T03:10:00.000Z","state":"start","to":"DG-ID 0"}}"#;
        let Some(FsUpdate::Call(c)) = parse(&ev("call", start)).unwrap() else {
            panic!()
        };
        assert_eq!((c.slot, c.end), (None, None));
        assert_eq!(c.key, "YSF||2026-12-20T03:10:00.000Z|N0CCC");
        let end = start
            .replace(r#""action":"start""#, r#""action":"end""#)
            .replace(r#""state":"start""#, r#""state":"rejected""#);
        let Some(FsUpdate::Call(c)) = parse(&ev("call", &end)).unwrap() else {
            panic!()
        };
        assert_eq!(c.end, Some(c.start)); // no duration: zero length
        assert_eq!(c.state, "rejected");
        assert_eq!(
            parse(&ev("modem", r#"{"mode":"idle","radio":{"duplex":false}}"#)).unwrap(),
            Some(FsUpdate::Duplex(false))
        );
        assert_eq!(
            parse(&ev("modem", r#"{"mode":"idle","radio":null}"#)).unwrap(),
            None
        );
        assert_eq!(
            parse(&ev("health", r#"{"status":"ok","broker_connected":false}"#)).unwrap(),
            Some(FsUpdate::Broker(false))
        );
        assert_eq!(
            parse(&ev(
                "heartbeat",
                r#"{"interval_ms":5000,"server_ms":1797736229888,"version":"0.1.0"}"#
            ))
            .unwrap(),
            Some(FsUpdate::Heartbeat {
                server_s: 1_797_736_229.888
            })
        );
    }

    #[test]
    fn unknown_events_are_ignored_and_bad_json_is_an_error() {
        assert_eq!(parse(&ev("link", "{}")).unwrap(), None);
        assert_eq!(parse(&ev("service", "not json")).unwrap(), None);
        assert!(parse(&ev("call", "not json")).is_err());
        assert!(parse(&ev("call", r#"{"action":"end","call":{"mode":"DMR"}}"#)).is_err());
        assert!(parse(&ev("snapshot", "{}")).is_err());
    }
}
