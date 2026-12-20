//! Read-only HTTP API, SSE live feed, Prometheus metrics and the embedded web UI.
//!
//! | Route | Content |
//! |---|---|
//! | `GET /api/v1/channels` | every channel: name, frequency, offset, mode, decoder, state |
//! | `GET /api/v1/status` | snapshot: SDR, decoder, on air, last heard, ID estimates, counters |
//! | `GET /api/v1/heard?offset=&limit=` | last-heard rows, newest first |
//! | `GET /api/v1/signal` | channel power and noise floor, 1 s samples, last 5 minutes |
//! | `GET /api/v1/history?since=&until=&kind=&min_dur_s=&after=&limit=` | kept events, oldest first, cursor pages |
//! | `GET /api/v1/ids` | per ID kind (`cw`, `beacon`): last, count, period, next expected, overdue |
//! | `GET /api/v1/rf?n=&kind=` | last/median/p95 of `cfo_hz`, `rssi_dbfs`, `snr_db` over the last `n` transmissions |
//! | `GET /api/v1/events` | SSE: `status` now and every second, `event` for each new event |
//! | `GET /metrics` | Prometheus text (if `export.prometheus`) |
//! | `GET /healthz` | `ok` |
//!
//! `status`, `heard`, `signal`, `history`, `ids`, `rf` and `events` take
//! `?channel=<name>` (default: the first channel, so single-channel clients see
//! no change); `heard`, `history` and `events` also take `channel=*` for every
//! channel. An unknown channel is a 400 with `{"error"}`.
//!
//! There are no write endpoints.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Semaphore, broadcast};

use crate::event::Event;
use crate::monitor::{ChannelSel, Monitor};
use crate::query::{BadParam, HistoryQuery, RfQuery};
use crate::timefmt::now_unix;

const MAX_SSE: usize = 16;

#[derive(RustEmbed)]
#[folder = "../../web/dist/"]
#[allow_missing = true]
struct WebAssets;

#[derive(Debug)]
pub struct App {
    pub monitor: Arc<Mutex<Monitor>>,
    pub events: broadcast::Sender<Event>,
    pub prometheus: bool,
    pub sse_permits: Arc<Semaphore>,
    /// For `/api/v1/analysis` (the event log's directory and the `[id]` in force).
    pub config: Option<Arc<rfwatch_config::Config>>,
    /// One analysis at a time (it reads the whole log).
    pub analysis_permit: Arc<Semaphore>,
}

impl App {
    #[must_use]
    pub fn new(
        monitor: Arc<Mutex<Monitor>>,
        events: broadcast::Sender<Event>,
        prometheus: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            monitor,
            events,
            prometheus,
            sse_permits: Arc::new(Semaphore::new(MAX_SSE)),
            config: None,
            analysis_permit: Arc::new(Semaphore::new(1)),
        })
    }

    /// Attach the config, for `/api/v1/analysis`.
    #[must_use]
    pub fn with_config(self: Arc<Self>, cfg: Arc<rfwatch_config::Config>) -> Arc<Self> {
        let mut a = Arc::try_unwrap(self).unwrap_or_else(|a| Self {
            monitor: Arc::clone(&a.monitor),
            events: a.events.clone(),
            prometheus: a.prometheus,
            sse_permits: Arc::clone(&a.sse_permits),
            config: a.config.clone(),
            analysis_permit: Arc::clone(&a.analysis_permit),
        });
        a.config = Some(cfg);
        Arc::new(a)
    }

    fn status(&self, ch: usize) -> serde_json::Value {
        self.monitor.lock().map_or_else(
            |_| json!({ "error": "state poisoned" }),
            |m| m.status_for(ch, now_unix()),
        )
    }

    /// Resolve `?channel=` (see [`Monitor::resolve_channel`]).
    fn channel(&self, raw: Option<&String>, allow_all: bool) -> Result<ChannelSel, Response> {
        let m = self.monitor.lock().map_err(|_| poisoned())?;
        m.resolve_channel(raw.map(String::as_str), allow_all)
            .map_err(|e| bad_request(&e))
    }

    /// Resolve `?channel=` where only one channel makes sense.
    fn one_channel(&self, raw: Option<&String>) -> Result<usize, Response> {
        match self.channel(raw, false)? {
            ChannelSel::One(i) => Ok(i),
            ChannelSel::All => Ok(0), // not returned when allow_all is false
        }
    }
}

type Params = Query<BTreeMap<String, String>>;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/v1/channels", get(channels))
        .route("/api/v1/status", get(status))
        .route("/api/v1/heard", get(heard))
        .route("/api/v1/signal", get(signal))
        .route("/api/v1/history", get(history))
        .route("/api/v1/analysis", get(analysis))
        .route("/api/v1/ids", get(ids))
        .route("/api/v1/rf", get(rf))
        .route("/api/v1/events", get(events))
        .route("/metrics", get(metrics))
        .route("/healthz", get(|| async { "ok" }))
        .fallback(static_asset)
        .with_state(app)
}

async fn channels(State(app): State<Arc<App>>) -> Response {
    app.monitor.lock().map_or_else(
        |_| poisoned(),
        |m| Json(m.channels(now_unix())).into_response(),
    )
}

async fn status(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    match app.one_channel(p.get("channel")) {
        Ok(ch) => Json(app.status(ch)).into_response(),
        Err(r) => r,
    }
}

#[derive(Debug, Deserialize)]
struct Page {
    offset: Option<usize>,
    limit: Option<usize>,
    channel: Option<String>,
}

async fn heard(State(app): State<Arc<App>>, Query(p): Query<Page>) -> Response {
    let offset = p.offset.unwrap_or(0);
    let limit = p.limit.unwrap_or(50).clamp(1, 500);
    let sel = match app.channel(p.channel.as_ref(), true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Ok(m) = app.monitor.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let channel = match sel {
        ChannelSel::One(i) => json!(m.channel_name(i)),
        ChannelSel::All => json!("*"),
    };
    let rows: Vec<&Event> = m.history(sel, offset, limit).collect();
    Json(json!({
        "channel": channel,
        "total": m.history_len(sel),
        "offset": offset,
        "limit": limit,
        "rows": rows,
    }))
    .into_response()
}

fn bad_request(e: &BadParam) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": e.0 }))).into_response()
}

fn poisoned() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": "state poisoned" })),
    )
        .into_response()
}

async fn history(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    let mut q = match HistoryQuery::parse(&p) {
        Ok(q) => q,
        Err(e) => return bad_request(&e),
    };
    let sel = match app.channel(p.get("channel"), true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    app.monitor.lock().map_or_else(
        |_| poisoned(),
        |m| {
            q.channel = match sel {
                ChannelSel::One(i) => m.channel_name(i).map(str::to_string),
                ChannelSel::All => None,
            };
            let mut v = m.history_query(&q, now_unix());
            v["channel"] = json!(q.channel.as_deref().unwrap_or("*"));
            Json(v).into_response()
        },
    )
}

/// `rfwatch analyze` on this instance's event log (decision 39): the report and
/// its text, a few kB, so a site on a metered link can be checked without
/// pulling its events. 404 when `[record]` is off.
async fn analysis(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    let Some(cfg) = app.config.clone().filter(|c| c.record.enabled) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "the event log is off ([record] enabled = false)" })),
        )
            .into_response();
    };
    if let Some(k) = p.keys().find(|k| k.as_str() != "days") {
        return bad_request(&crate::query::BadParam(format!(
            "unknown parameter '{k}' (accepted: days)"
        )));
    }
    let days = match p.get("days").map(|d| d.parse::<f64>()) {
        None => None,
        Some(Ok(d)) if d > 0.0 && d <= 400.0 => Some(d),
        Some(_) => {
            return bad_request(&crate::query::BadParam(
                "days must be a number 0-400".into(),
            ));
        }
    };
    let Ok(_permit) = app.analysis_permit.clone().try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "an analysis is already running" })),
        )
            .into_response();
    };
    let r =
        tokio::task::spawn_blocking(move || crate::analyze::local_report(&cfg, days, now_unix()))
            .await;
    match r {
        Ok(Ok(report)) => Json(json!({
            "text": crate::analyze::render_text(&report),
            "report": report,
        }))
        .into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn ids(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    let ch = match app.one_channel(p.get("channel")) {
        Ok(ch) => ch,
        Err(r) => return r,
    };
    app.monitor.lock().map_or_else(
        |_| poisoned(),
        |m| Json(m.ids(ch, now_unix())).into_response(),
    )
}

async fn rf(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    let q = match RfQuery::parse(&p) {
        Ok(q) => q,
        Err(e) => return bad_request(&e),
    };
    let ch = match app.one_channel(p.get("channel")) {
        Ok(ch) => ch,
        Err(r) => return r,
    };
    app.monitor.lock().map_or_else(
        |_| poisoned(),
        |m| Json(m.rf_summary(ch, &q, now_unix())).into_response(),
    )
}

async fn signal(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    let ch = match app.one_channel(p.get("channel")) {
        Ok(ch) => ch,
        Err(r) => return r,
    };
    Json(
        app.monitor
            .lock()
            .map_or_else(|_| json!([]), |m| m.signal_history(ch)),
    )
    .into_response()
}

async fn metrics(State(app): State<Arc<App>>) -> Response {
    if !app.prometheus {
        return StatusCode::NOT_FOUND.into_response();
    }
    let text = app
        .monitor
        .lock()
        .map_or_else(|_| String::new(), |m| m.prometheus(now_unix()));
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text).into_response()
}

/// SSE: `status` (of the selected channel; the first for `channel=*`) now and
/// every second, `event` for each of the selected channel's events (stream
/// events without a channel always pass).
async fn events(State(app): State<Arc<App>>, Query(p): Params) -> Response {
    use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
    use broadcast::error::RecvError;

    let sel = match app.channel(p.get("channel"), true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let (status_ch, want) = match sel {
        ChannelSel::One(i) => (
            i,
            app.monitor
                .lock()
                .ok()
                .and_then(|m| m.channel_name(i).map(str::to_string)),
        ),
        ChannelSel::All => (0, None),
    };
    let Ok(permit) = Arc::clone(&app.sse_permits).try_acquire_owned() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "too many live subscribers" })),
        )
            .into_response();
    };
    let rx = app.events.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let stream = futures_util::stream::unfold(
        (rx, tick, app, permit, want),
        move |(mut rx, mut tick, app, permit, want)| async move {
            let item = loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let data = serde_json::to_string(&app.status(status_ch)).unwrap_or_default();
                        break SseEvent::default().event("status").data(data);
                    }
                    r = rx.recv() => match r {
                        Ok(e) => {
                            if sse_wants(want.as_deref(), &e) {
                                break SseEvent::default().event("event").data(e.json_line());
                            }
                        }
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return None,
                    },
                }
            };
            Some((
                Ok::<_, std::convert::Infallible>(item),
                (rx, tick, app, permit, want),
            ))
        },
    );
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// `want`: the selected channel's name, `None` for `channel=*`.
fn sse_wants(want: Option<&str>, e: &Event) -> bool {
    want.is_none_or(|w| e.channel.as_deref().is_none_or(|c| c == w))
}

async fn static_asset(uri: Uri) -> Response {
    serve_static(uri.path(), |p| WebAssets::get(p).map(|f| f.data))
}

fn serve_static<F>(uri_path: &str, lookup: F) -> Response
where
    F: Fn(&str) -> Option<Cow<'static, [u8]>>,
{
    let path = uri_path.trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let served = if !path.is_empty() && lookup(path).is_some() {
        path
    } else {
        "index.html"
    };
    match lookup(served) {
        Some(data) => {
            let mime = mime_guess::from_path(served).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref())], data).into_response()
        }
        None => (StatusCode::NOT_FOUND, "web UI not built").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt as _;
    use rfwatch_config::Config;
    use rfwatch_dsp::RxEvent;
    use std::collections::BTreeMap;
    use tower::ServiceExt as _;

    fn app() -> Arc<App> {
        let cfg = Config::from_parts(
            "[station]\nname = \"ferro-2w\"\n[channel]\nfreq_hz = 438750000\nmode = \"ysf\"\n[decoder]\nenabled = false\n",
            &BTreeMap::new(),
        )
        .unwrap();
        let mut m = Monitor::new(&cfg, now_unix());
        m.on_rx(
            0,
            RxEvent::CarrierStart {
                t_s: 0.0,
                rssi_dbfs: -40.0,
            },
            now_unix() - 5.0,
            now_unix(),
        );
        m.on_rx(
            0,
            RxEvent::CarrierEnd {
                t_start_s: 0.0,
                t_end_s: 2.0,
                peak_dbfs: -38.0,
                mean_dbfs: -40.0,
                floor_dbfs: -72.0,
                cfo_hz: None,
            },
            now_unix() - 5.0,
            now_unix(),
        );
        let (tx, _) = broadcast::channel(16);
        App::new(Arc::new(Mutex::new(m)), tx, true)
    }

    async fn get_body(app: Arc<App>, uri: &str) -> (StatusCode, String) {
        let r = router(app)
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let b = r.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&b).to_string())
    }

    #[tokio::test]
    async fn analysis_endpoint_reads_the_event_log() {
        // Off: 404, so a remote `rfwatch analyze --remote` says why.
        let (s, b) = get_body(app(), "/api/v1/analysis").await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        assert!(b.contains("[record]"));
        let dir = std::env::temp_dir().join(format!("rfwatch-web-analysis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::from_parts(
            "[station]\nname = \"ferro-2w\"\ncallsign = \"NZ0P\"\n[channel]\nfreq_hz = 438750000\nmode = \"ysf\"\n",
            &BTreeMap::new(),
        )
        .unwrap();
        cfg.record.enabled = true;
        cfg.record.dir = dir.to_string_lossy().into_owned();
        let mut rec =
            crate::record::Recorder::new(crate::record::RecordConfig::from_config(&cfg.record));
        let mon = Monitor::new(&cfg, now_unix());
        let now = now_unix();
        rec.push_snapshot(&mon.record_snapshot(now - 60.0));
        rec.push(
            &crate::event::Event::new(&mon.labels_of(0), "cw_id", now - 30.0)
                .with("text", "NZ0P")
                .with("match", true),
        );
        rec.flush(now);
        let with_log = app().with_config(Arc::new(cfg));
        let (s, b) = get_body(Arc::clone(&with_log), "/api/v1/analysis?days=7").await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["report"]["channels"][0]["channel"], "ferro-2w");
        assert!(v["text"].as_str().unwrap().contains("Station ID"));
        let (s, _) = get_body(Arc::clone(&with_log), "/api/v1/analysis?days=x").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = get_body(with_log, "/api/v1/analysis?since=1").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn status_heard_metrics() {
        let (s, b) = get_body(app(), "/api/v1/status").await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["station"], "ferro-2w");
        assert_eq!(v["transmissions"]["carrier"], 1);

        let (_, b) = get_body(app(), "/api/v1/heard?limit=5").await;
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["total"], 1);
        assert_eq!(v["rows"][0]["event"], "rf_end");

        let (s, b) = get_body(app(), "/metrics").await;
        assert_eq!(s, StatusCode::OK);
        assert!(
            b.contains("rfwatch_transmissions_total{station=\"ferro-2w\""),
            "{b}"
        );

        let (s, _) = get_body(app(), "/api/v1/nope").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn history_ids_rf_endpoints() {
        let (s, b) = get_body(app(), "/api/v1/history?kind=carrier&limit=10").await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["rows"][0]["kind"], "carrier");
        assert_eq!(v["rows"][0]["seq"], 1);
        assert_eq!(v["truncated"], false);
        assert!(v["oldest"].is_string());

        let (_, b) = get_body(
            app(),
            "/api/v1/history?since=2026-12-19T00:00:00Z&kind=beacon",
        )
        .await;
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["count"], 0);

        for bad in [
            "/api/v1/history?kind=dmr_beacon",
            "/api/v1/history?since=yesterday",
            "/api/v1/history?limit=100000",
            "/api/v1/history?offset=3",
            "/api/v1/rf?n=0",
        ] {
            let (s, b) = get_body(app(), bad).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
            let v: serde_json::Value = serde_json::from_str(&b).unwrap();
            assert!(v["error"].is_string(), "{bad}: {b}");
        }

        let (s, b) = get_body(app(), "/api/v1/ids").await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["ids"]["cw"]["count"], 0);
        assert_eq!(v["ids"]["beacon"]["enabled"], false, "YSF channel");

        let (s, b) = get_body(app(), "/api/v1/rf?n=5").await;
        assert_eq!(s, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["rssi_dbfs"]["median"], -40.0);
        assert_eq!(v["cfo_hz"]["count"], 0);
        assert_eq!(v["ppm"], 0);

        let (_, b) = get_body(app(), "/metrics").await;
        assert!(
            b.contains(
                "rfwatch_carrier_duration_seconds{station=\"ferro-2w\",site=\"default\",channel=\"ferro-2w\"} 0"
            ),
            "{b}"
        );
    }

    #[test]
    fn static_fallback_serves_index() {
        let lookup = |p: &str| (p == "index.html").then(|| Cow::Borrowed(&b"<html>"[..]));
        let r = serve_static("/some/page", lookup);
        assert_eq!(r.status(), StatusCode::OK);
        let r = serve_static("/x", |_| None);
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }
    fn bed_app() -> Arc<App> {
        let cfg = Config::from_parts(
            "[station]\nname = \"ferro-bed\"\n[sdr]\ncenter_hz = 438_550_000\nsample_rate = 2_400_000\n[decoder]\nenabled = false\n\
             [[channel]]\nname = \"ferro-pi5\"\nfreq_hz = 438_650_000\nmode = \"dmr\"\n\
             [[channel]]\nname = \"ferro-2w\"\nfreq_hz = 438_750_000\nmode = \"ysf\"\n",
            &BTreeMap::new(),
        )
        .unwrap();
        let now = now_unix();
        let mut m = Monitor::new(&cfg, now);
        // ferro-pi5: one 2 s carrier; ferro-2w: two 1 s carriers.
        for (ch, t) in [(0, 0.0), (1, 10.0), (1, 20.0)] {
            m.on_rx(
                ch,
                RxEvent::CarrierStart {
                    t_s: t,
                    rssi_dbfs: -40.0,
                },
                now - 60.0,
                now,
            );
            m.on_rx(
                ch,
                RxEvent::CarrierEnd {
                    t_start_s: t,
                    t_end_s: t + if ch == 0 { 2.0 } else { 1.0 },
                    peak_dbfs: -38.0,
                    mean_dbfs: -40.0 - f32::from(u8::try_from(ch).unwrap()),
                    floor_dbfs: -72.0,
                    cfo_hz: None,
                },
                now - 60.0,
                now,
            );
        }
        let (tx, _) = broadcast::channel(16);
        App::new(Arc::new(Mutex::new(m)), tx, true)
    }

    async fn get_json(app: Arc<App>, uri: &str) -> (StatusCode, serde_json::Value) {
        let (s, b) = get_body(app, uri).await;
        (
            s,
            serde_json::from_str(&b).unwrap_or(serde_json::Value::Null),
        )
    }

    #[tokio::test]
    async fn channel_list_endpoint() {
        let (s, v) = get_json(bed_app(), "/api/v1/channels").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["default"], "ferro-pi5");
        let c = &v["channels"][1];
        assert_eq!(c["name"], "ferro-2w");
        assert_eq!(c["freq_hz"], 438_750_000);
        assert_eq!(c["offset_hz"], 200_000);
        assert_eq!(c["mode"], "ysf");
        assert_eq!(c["decoder"]["enabled"], false);
        assert_eq!(c["state"], "sdr_down");
        // Single channel: one entry, named after the station.
        let (_, v) = get_json(app(), "/api/v1/channels").await;
        assert_eq!(v["channels"].as_array().unwrap().len(), 1);
        assert_eq!(v["channels"][0]["name"], "ferro-2w");
    }

    #[tokio::test]
    async fn routes_filter_by_channel() {
        let (_, v) = get_json(bed_app(), "/api/v1/status?channel=ferro-2w").await;
        assert_eq!(
            (v["channel"].as_str(), v["freq_hz"].as_u64()),
            (Some("ferro-2w"), Some(438_750_000))
        );
        assert_eq!(v["transmissions"]["carrier"], 2);
        let (_, v) = get_json(bed_app(), "/api/v1/status").await;
        assert_eq!(v["channel"], "ferro-pi5", "default = first channel");
        assert_eq!(v["transmissions"]["beacon"], 1, "2 s undecoded DMR");

        let (_, v) = get_json(bed_app(), "/api/v1/heard?channel=ferro-2w").await;
        assert_eq!(
            (v["total"].as_u64(), v["channel"].as_str()),
            (Some(2), Some("ferro-2w"))
        );
        assert!(
            v["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["channel"] == "ferro-2w")
        );
        let (_, v) = get_json(bed_app(), "/api/v1/heard").await;
        assert_eq!(
            (v["total"].as_u64(), v["rows"][0]["channel"].as_str()),
            (Some(1), Some("ferro-pi5"))
        );
        let (_, v) = get_json(bed_app(), "/api/v1/heard?channel=*").await;
        assert_eq!(
            (v["total"].as_u64(), v["channel"].as_str()),
            (Some(3), Some("*"))
        );

        let (_, v) = get_json(bed_app(), "/api/v1/history?channel=ferro-2w&kind=carrier").await;
        assert_eq!(
            (v["count"].as_u64(), v["channel"].as_str()),
            (Some(2), Some("ferro-2w"))
        );
        let (_, v) = get_json(bed_app(), "/api/v1/history").await;
        assert_eq!(
            (v["count"].as_u64(), v["channel"].as_str()),
            (Some(1), Some("ferro-pi5"))
        );
        let (_, v) = get_json(bed_app(), "/api/v1/history?channel=*").await;
        assert_eq!(v["count"], 3);
        let seqs: Vec<u64> = v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, [1, 2, 3]);

        let (_, v) = get_json(bed_app(), "/api/v1/ids?channel=ferro-2w").await;
        assert_eq!(v["channel"], "ferro-2w");
        assert_eq!(v["ids"]["beacon"]["enabled"], false, "YSF");
        let (_, v) = get_json(bed_app(), "/api/v1/ids").await;
        assert_eq!(v["ids"]["beacon"]["enabled"], true, "DMR");

        let (_, v) = get_json(bed_app(), "/api/v1/rf?channel=ferro-2w&n=5").await;
        assert_eq!(
            (v["count"].as_u64(), v["rssi_dbfs"]["median"].as_f64()),
            (Some(2), Some(-41.0))
        );
        let (_, v) = get_json(bed_app(), "/api/v1/rf").await;
        assert_eq!(
            (v["count"].as_u64(), v["freq_hz"].as_u64()),
            (Some(1), Some(438_650_000))
        );

        let (s, v) = get_json(bed_app(), "/api/v1/signal?channel=ferro-2w").await;
        assert_eq!((s, v.is_array()), (StatusCode::OK, true));
    }

    #[tokio::test]
    async fn unknown_or_misplaced_channel_is_a_400() {
        for uri in [
            "/api/v1/status?channel=nope",
            "/api/v1/heard?channel=nope",
            "/api/v1/history?channel=nope",
            "/api/v1/ids?channel=nope",
            "/api/v1/rf?channel=nope",
            "/api/v1/signal?channel=nope",
            "/api/v1/events?channel=nope",
            "/api/v1/status?channel=",
            "/api/v1/status?channel=*",
            "/api/v1/ids?channel=*",
            "/api/v1/rf?channel=*",
            "/api/v1/signal?channel=*",
        ] {
            let (s, v) = get_json(bed_app(), uri).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{uri}");
            assert!(v["error"].is_string(), "{uri}: {v}");
        }
        let (_, v) = get_json(bed_app(), "/api/v1/status?channel=nope").await;
        assert_eq!(
            v["error"],
            "unknown channel 'nope' (channels: ferro-pi5, ferro-2w)"
        );
    }

    /// Single-channel clients that never send `channel=` see the same answers as
    /// before, and naming the one channel gives the same body.
    #[tokio::test]
    async fn single_channel_default_is_unchanged() {
        for (plain, named) in [
            (
                "/api/v1/heard?limit=5",
                "/api/v1/heard?limit=5&channel=ferro-2w",
            ),
            (
                "/api/v1/history?limit=10",
                "/api/v1/history?limit=10&channel=ferro-2w",
            ),
            (
                "/api/v1/history?limit=10",
                "/api/v1/history?limit=10&channel=*",
            ),
            ("/api/v1/ids", "/api/v1/ids?channel=ferro-2w"),
            ("/api/v1/rf?n=5", "/api/v1/rf?n=5&channel=ferro-2w"),
            ("/api/v1/signal", "/api/v1/signal?channel=ferro-2w"),
        ] {
            let one = app();
            let (_, mut a) = get_json(Arc::clone(&one), plain).await;
            let (_, mut b) = get_json(one, named).await;
            for v in [&mut a, &mut b] {
                if let Some(o) = v.as_object_mut() {
                    o.remove("now");
                    o.remove("channel");
                }
            }
            assert_eq!(a, b, "{plain} vs {named}");
        }
        let (_, v) = get_json(app(), "/api/v1/heard?limit=5").await;
        assert_eq!(
            (v["total"].as_u64(), v["rows"][0]["event"].as_str()),
            (Some(1), Some("rf_end"))
        );
        let (_, v) = get_json(app(), "/api/v1/status").await;
        assert_eq!(v["channel"], "ferro-2w");
        assert_eq!(v["sdr"]["carrier"], false);
        assert!(v["groundtruth"].is_null());
        // Parameters nobody validated before still pass on status/ids/heard.
        let (s, _) = get_json(app(), "/api/v1/status?_=123").await;
        assert_eq!(s, StatusCode::OK);
    }

    #[test]
    fn sse_filter_passes_own_and_stream_events() {
        let lab = |c: Option<&str>| crate::event::Labels {
            station: "s".into(),
            channel: c.map(str::to_string),
            site: "x".into(),
            mode: "dmr".into(),
        };
        let a = Event::new(&lab(Some("a")), "rf_end", 1.0);
        let b = Event::new(&lab(Some("b")), "rf_end", 1.0);
        let stream = Event::new(&lab(None), "sdr_down", 1.0);
        assert!(sse_wants(Some("a"), &a));
        assert!(!sse_wants(Some("a"), &b));
        assert!(sse_wants(Some("a"), &stream));
        assert!(sse_wants(None, &a) && sse_wants(None, &b));
    }

    /// Reads SSE frames until `n` `event:` messages arrived (or 3 s passed).
    async fn sse_events(
        app: Arc<App>,
        uri: &str,
        send: Vec<Event>,
        n: usize,
    ) -> (StatusCode, Vec<serde_json::Value>, String) {
        let tx = app.events.clone();
        let r = router(Arc::clone(&app))
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let mut body = r.into_body();
        let mut text = String::new();
        let mut first_status = String::new();
        let mut pushed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut got = Vec::new();
        while got.len() < n && tokio::time::Instant::now() < deadline {
            let Ok(Some(Ok(frame))) =
                tokio::time::timeout(Duration::from_millis(500), body.frame()).await
            else {
                if !pushed {
                    for e in &send {
                        let _ = tx.send(e.clone());
                    }
                    pushed = true;
                }
                continue;
            };
            if let Ok(d) = frame.into_data() {
                text.push_str(&String::from_utf8_lossy(&d));
            }
            if !pushed {
                // The first status frame arrived: the subscription is live.
                for e in &send {
                    let _ = tx.send(e.clone());
                }
                pushed = true;
            }
            while let Some(i) = text.find("\n\n") {
                let msg: String = text.drain(..i + 2).collect();
                let data: String = msg
                    .lines()
                    .filter_map(|l| l.strip_prefix("data: "))
                    .collect();
                if msg.contains("event: event") {
                    got.push(serde_json::from_str(&data).unwrap());
                } else if msg.contains("event: status") && first_status.is_empty() {
                    first_status = data;
                }
            }
        }
        (status, got, first_status)
    }

    #[tokio::test]
    async fn sse_stream_filters_by_channel() {
        let lab = |c: &str| crate::event::Labels {
            station: "ferro-bed".into(),
            channel: Some(c.into()),
            site: "default".into(),
            mode: "dmr".into(),
        };
        let evs = vec![
            Event::new(&lab("ferro-pi5"), "rf_start", 1.0),
            Event::new(&lab("ferro-2w"), "rf_start", 2.0),
            Event::new(&lab("ferro-2w"), "rf_end", 3.0),
        ];
        let (s, got, status) =
            sse_events(bed_app(), "/api/v1/events?channel=ferro-2w", evs.clone(), 2).await;
        assert_eq!(s, StatusCode::OK);
        let chans: Vec<&str> = got.iter().map(|e| e["channel"].as_str().unwrap()).collect();
        assert_eq!(chans, ["ferro-2w", "ferro-2w"]);
        let st: serde_json::Value = serde_json::from_str(&status).unwrap();
        assert_eq!(
            st["channel"], "ferro-2w",
            "status message follows the channel"
        );

        let (_, got, status) = sse_events(bed_app(), "/api/v1/events", evs.clone(), 1).await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["channel"], "ferro-pi5", "default = first channel");
        let st: serde_json::Value = serde_json::from_str(&status).unwrap();
        assert_eq!(st["channel"], "ferro-pi5");

        let (_, got, _) = sse_events(bed_app(), "/api/v1/events?channel=*", evs, 3).await;
        assert_eq!(got.len(), 3);
    }
}
