//! Exporters: JSON lines on stdout and OTLP/HTTP (JSON encoding) to a nearby
//! collector such as Grafana Alloy (`otelcol.receiver.otlp`, port 4318).
//!
//! The OTLP client is a minimal HTTP/1.1 POST over plain TCP: the collector
//! runs next to RFWatch (same host or LAN), so no TLS stack is pulled in.

use std::collections::VecDeque;
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;

use crate::event::{Event, Labels};
use crate::monitor::{Metric, Monitor};
use crate::timefmt::now_unix;

/// Print an event as one JSON line on stdout.
pub fn stdout_line(e: &Event) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", e.json_line());
    let _ = out.flush();
}

const MAX_QUEUED_LOGS: usize = 2_000;

fn nanos(t: f64) -> String {
    format!("{}", (t * 1e9) as u128)
}

fn attr(k: &str, v: &str) -> Value {
    json!({ "key": k, "value": { "stringValue": v } })
}

fn resource(l: &Labels) -> Value {
    json!({ "attributes": [
        attr("service.name", "rfwatch"),
        attr("service.instance.id", &l.station),
        attr("station", &l.station),
        attr("site", &l.site),
        attr("mode", &l.mode),
    ]})
}

/// OTLP JSON logs request for a batch of events (body = the same JSON line as stdout).
#[must_use]
pub fn logs_body(l: &Labels, events: &[Event]) -> Value {
    let records: Vec<Value> = events
        .iter()
        .map(|e| {
            let warn = matches!(e.event.as_str(), "id_overdue");
            json!({
                "timeUnixNano": nanos(e.ts_unix),
                "observedTimeUnixNano": nanos(now_unix()),
                "severityNumber": if warn { 13 } else { 9 },
                "severityText": if warn { "WARN" } else { "INFO" },
                "body": { "stringValue": e.json_line() },
                "attributes": [ attr("event", &e.event) ],
            })
        })
        .collect();
    json!({ "resourceLogs": [{
        "resource": resource(l),
        "scopeLogs": [{ "scope": { "name": "rfwatch", "version": env!("CARGO_PKG_VERSION") }, "logRecords": records }],
    }]})
}

/// OTLP JSON metrics request. Counters are cumulative monotonic sums (the
/// collector's Prometheus conversion adds `_total`).
#[must_use]
pub fn metrics_body(l: &Labels, metrics: &[Metric], start: f64, now: f64) -> Value {
    let mut by_name: Vec<(&Metric, Vec<Value>)> = Vec::new();
    for m in metrics {
        let point = json!({
            "startTimeUnixNano": nanos(start),
            "timeUnixNano": nanos(now),
            "asDouble": m.value,
            "attributes": m.labels.iter().map(|(k, v)| attr(k, v)).collect::<Vec<_>>(),
        });
        match by_name.iter_mut().find(|(x, _)| x.name == m.name) {
            Some((_, pts)) => pts.push(point),
            None => by_name.push((m, vec![point])),
        }
    }
    let ms: Vec<Value> = by_name
        .into_iter()
        .map(|(m, pts)| {
            if m.counter {
                json!({ "name": m.name, "description": m.help,
                        "sum": { "aggregationTemporality": 2, "isMonotonic": true, "dataPoints": pts } })
            } else {
                json!({ "name": m.name, "description": m.help, "gauge": { "dataPoints": pts } })
            }
        })
        .collect();
    json!({ "resourceMetrics": [{
        "resource": resource(l),
        "scopeMetrics": [{ "scope": { "name": "rfwatch", "version": env!("CARGO_PKG_VERSION") }, "metrics": ms }],
    }]})
}

/// `http://host:port[/base]` → (`host:port`, `/base`).
#[must_use]
pub fn split_endpoint(ep: &str) -> Option<(String, String)> {
    let rest = ep.strip_prefix("http://")?;
    let (hostport, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    if hostport.is_empty() {
        return None;
    }
    let hostport = if hostport.contains(':') {
        hostport.to_string()
    } else {
        format!("{hostport}:4318")
    };
    let base = format!("/{}", path.trim_end_matches('/'));
    Some((hostport, if base == "/" { String::new() } else { base }))
}

async fn post(hostport: &str, path: &str, body: &Value) -> anyhow::Result<u16> {
    let body = serde_json::to_vec(body)?;
    let host = hostport.rsplit_once(':').map_or(hostport, |h| h.0);
    let fut = async {
        let mut s = TcpStream::connect(hostport).await?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).await?;
        s.write_all(&body).await?;
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await?;
        let line = String::from_utf8_lossy(&resp);
        let code = line
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        anyhow::Ok(code)
    };
    tokio::time::timeout(Duration::from_secs(10), fut).await?
}

/// Batch events into OTLP logs every 5 s and push metrics every `interval`
/// (`None`: no metrics, `export.otlp_metrics = false`). Only events for which
/// `keep` is true are sent (`export.otlp_events`).
pub async fn run_otlp(
    endpoint: String,
    interval: Option<Duration>,
    keep: impl Fn(&str) -> bool,
    monitor: Arc<Mutex<Monitor>>,
    mut events: broadcast::Receiver<Event>,
    start: f64,
) {
    let Some((hostport, base)) = split_endpoint(&endpoint) else {
        tracing::error!(%endpoint, "bad OTLP endpoint");
        return;
    };
    let labels = monitor.lock().map(|m| m.labels().clone()).ok();
    let Some(labels) = labels else { return };
    let mut queue: VecDeque<Event> = VecDeque::new();
    let mut log_tick = tokio::time::interval(Duration::from_secs(5));
    let push_metrics = interval.is_some();
    let mut metric_tick = tokio::time::interval(interval.unwrap_or(Duration::from_secs(3_600)));
    let mut failing = false;
    loop {
        tokio::select! {
            e = events.recv() => match e {
                Ok(e) if !keep(&e.event) => {}
                Ok(e) => {
                    queue.push_back(e);
                    if queue.len() > MAX_QUEUED_LOGS { queue.pop_front(); }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => tracing::warn!(n, "OTLP exporter lagged; events skipped"),
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = log_tick.tick() => {
                if queue.is_empty() { continue; }
                let batch: Vec<Event> = queue.iter().cloned().collect();
                match post(&hostport, &format!("{base}/v1/logs"), &logs_body(&labels, &batch)).await {
                    Ok(c) if (200..300).contains(&c) => { queue.clear(); report(&mut failing, None); }
                    Ok(c) => report(&mut failing, Some(format!("logs HTTP {c}"))),
                    Err(e) => report(&mut failing, Some(format!("logs: {e}"))),
                }
            }
            _ = metric_tick.tick(), if push_metrics => {
                let now = now_unix();
                let ms = monitor.lock().map_or_else(|_| Vec::new(), |m| m.metrics(now));
                match post(&hostport, &format!("{base}/v1/metrics"), &metrics_body(&labels, &ms, start, now)).await {
                    Ok(c) if (200..300).contains(&c) => report(&mut failing, None),
                    Ok(c) => report(&mut failing, Some(format!("metrics HTTP {c}"))),
                    Err(e) => report(&mut failing, Some(format!("metrics: {e}"))),
                }
            }
        }
    }
}

/// Log failures once per outage, and the recovery.
fn report(failing: &mut bool, err: Option<String>) {
    match (err, *failing) {
        (Some(e), false) => {
            tracing::warn!(error = %e, "OTLP export failing (events are queued)");
            *failing = true;
        }
        (None, true) => {
            tracing::info!("OTLP export recovered");
            *failing = false;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels() -> Labels {
        Labels {
            station: "ferro-2w".into(),
            channel: None,
            site: "home".into(),
            mode: "ysf".into(),
        }
    }

    #[test]
    fn endpoint_parsing() {
        assert_eq!(
            split_endpoint("http://alloy:4318"),
            Some(("alloy:4318".into(), String::new()))
        );
        assert_eq!(
            split_endpoint("http://10.0.0.250"),
            Some(("10.0.0.250:4318".into(), String::new()))
        );
        assert_eq!(
            split_endpoint("http://h:1/otlp/"),
            Some(("h:1".into(), "/otlp".into()))
        );
        assert_eq!(split_endpoint("https://h"), None);
    }

    #[test]
    fn logs_and_metrics_shapes() {
        let e = Event::new(&labels(), "id_overdue", 1.5).with("late_s", 30.0);
        let v = logs_body(&labels(), &[e]);
        let rec = &v["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(rec["timeUnixNano"], "1500000000");
        assert_eq!(rec["severityText"], "WARN");
        let body: Value =
            serde_json::from_str(rec["body"]["stringValue"].as_str().unwrap()).unwrap();
        assert_eq!(body["event"], "id_overdue");
        let res = &v["resourceLogs"][0]["resource"]["attributes"];
        assert!(
            res.as_array()
                .unwrap()
                .iter()
                .any(|a| a["key"] == "station" && a["value"]["stringValue"] == "ferro-2w")
        );

        let ms = vec![
            Metric {
                name: "rfwatch_sdr_up",
                help: "h",
                counter: false,
                labels: vec![],
                value: 1.0,
            },
            Metric {
                name: "rfwatch_transmissions",
                help: "h",
                counter: true,
                labels: vec![("kind", "call".into())],
                value: 3.0,
            },
            Metric {
                name: "rfwatch_transmissions",
                help: "h",
                counter: true,
                labels: vec![("kind", "beacon".into())],
                value: 1.0,
            },
        ];
        let v = metrics_body(&labels(), &ms, 0.0, 10.0);
        let m = &v["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
        assert_eq!(m.as_array().unwrap().len(), 2);
        assert_eq!(m[0]["gauge"]["dataPoints"][0]["asDouble"], 1.0);
        assert_eq!(m[1]["sum"]["isMonotonic"], true);
        assert_eq!(m[1]["sum"]["dataPoints"].as_array().unwrap().len(), 2);
    }

    /// `export.otlp_events` drops the other events from the OTLP log batches.
    #[tokio::test]
    async fn otlp_logs_send_only_kept_events() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (got_tx, mut got_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = vec![0u8; 65_536];
                // Read until the body announced by Content-Length is in.
                loop {
                    let n = s.read(&mut buf).await.unwrap();
                    req.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        head.lines()
                            .find_map(|h| h.strip_prefix("Content-Length: "))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .is_some_and(|len| body.len() >= len)
                    });
                    if done || n == 0 {
                        break;
                    }
                }
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                    .await
                    .unwrap();
                let _ = got_tx.send(String::from_utf8_lossy(&req).to_string());
            }
        });
        let cfg = rfwatch_config::Config::from_parts(
            "[station]\nname = \"ferro-2w\"\nsite = \"home\"\ncallsign = \"NZ0P\"\n\
             [sdr]\ndevice = \"RFW-B\"\ncenter_hz = 438_650_000\n\
             [channel]\nfreq_hz = 438_750_000\nmode = \"ysf\"\n\
             [export]\notlp_events = \"rf_end,stats\"\notlp_metrics = false\n",
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let monitor = Arc::new(Mutex::new(Monitor::new(&cfg, 0.0)));
        let (tx, rx) = broadcast::channel(16);
        assert!(!cfg.export.otlp_metrics);
        let keep = cfg.export.clone();
        tokio::spawn(run_otlp(
            format!("http://{addr}"),
            None,
            move |e| keep.otlp_exports(e),
            monitor,
            rx,
            0.0,
        ));
        for name in ["rf_start", "rf_end", "cw_id", "stats"] {
            tx.send(Event::new(&labels(), name, 1.0)).unwrap();
        }
        let logs = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let r = got_rx.recv().await.unwrap();
                // The metrics tick fires at once when on, so this is the first request.
                assert!(!r.starts_with("POST /v1/metrics "), "metrics are off");
                if r.starts_with("POST /v1/logs ") {
                    return r;
                }
            }
        })
        .await
        .unwrap();
        let body: Value = serde_json::from_str(logs.split_once("\r\n\r\n").unwrap().1).unwrap();
        let names: Vec<&str> = body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["attributes"][0]["value"]["stringValue"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["rf_end", "stats"]);
    }

    #[tokio::test]
    async fn posts_to_a_collector() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        let code = post(&addr.to_string(), "/v1/logs", &json!({"a":1}))
            .await
            .unwrap();
        assert_eq!(code, 200);
        let req = server.await.unwrap();
        assert!(req.starts_with("POST /v1/logs HTTP/1.1\r\n"), "{req}");
        assert!(req.ends_with("{\"a\":1}"), "{req}");
    }
}
