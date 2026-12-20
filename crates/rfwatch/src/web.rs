//! Read-only HTTP API, SSE live feed, Prometheus metrics and the embedded web UI.
//!
//! | Route | Content |
//! |---|---|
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
use crate::monitor::Monitor;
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
        })
    }

    fn status(&self) -> serde_json::Value {
        self.monitor.lock().map_or_else(
            |_| json!({ "error": "state poisoned" }),
            |m| m.status(now_unix()),
        )
    }
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/v1/status", get(status))
        .route("/api/v1/heard", get(heard))
        .route("/api/v1/signal", get(signal))
        .route("/api/v1/history", get(history))
        .route("/api/v1/ids", get(ids))
        .route("/api/v1/rf", get(rf))
        .route("/api/v1/events", get(events))
        .route("/metrics", get(metrics))
        .route("/healthz", get(|| async { "ok" }))
        .fallback(static_asset)
        .with_state(app)
}

async fn status(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    Json(app.status())
}

#[derive(Debug, Deserialize)]
struct Page {
    offset: Option<usize>,
    limit: Option<usize>,
}

async fn heard(State(app): State<Arc<App>>, Query(p): Query<Page>) -> Response {
    let offset = p.offset.unwrap_or(0);
    let limit = p.limit.unwrap_or(50).clamp(1, 500);
    let Ok(m) = app.monitor.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let rows: Vec<&Event> = m.history(offset, limit).collect();
    Json(json!({ "total": m.history_len(), "offset": offset, "limit": limit, "rows": rows }))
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

async fn history(
    State(app): State<Arc<App>>,
    Query(p): Query<BTreeMap<String, String>>,
) -> Response {
    let q = match HistoryQuery::parse(&p) {
        Ok(q) => q,
        Err(e) => return bad_request(&e),
    };
    app.monitor.lock().map_or_else(
        |_| poisoned(),
        |m| Json(m.history_query(&q, now_unix())).into_response(),
    )
}

async fn ids(State(app): State<Arc<App>>) -> Response {
    app.monitor
        .lock()
        .map_or_else(|_| poisoned(), |m| Json(m.ids(now_unix())).into_response())
}

async fn rf(State(app): State<Arc<App>>, Query(p): Query<BTreeMap<String, String>>) -> Response {
    let q = match RfQuery::parse(&p) {
        Ok(q) => q,
        Err(e) => return bad_request(&e),
    };
    app.monitor.lock().map_or_else(
        |_| poisoned(),
        |m| Json(m.rf_summary(&q, now_unix())).into_response(),
    )
}

async fn signal(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    Json(
        app.monitor
            .lock()
            .map_or_else(|_| json!([]), |m| m.signal_history()),
    )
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

async fn events(State(app): State<Arc<App>>) -> Response {
    use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
    use broadcast::error::RecvError;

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
        (rx, tick, app, permit),
        |(mut rx, mut tick, app, permit)| async move {
            let item = loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let data = serde_json::to_string(&app.status()).unwrap_or_default();
                        break SseEvent::default().event("status").data(data);
                    }
                    r = rx.recv() => match r {
                        Ok(e) => break SseEvent::default().event("event").data(e.json_line()),
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return None,
                    },
                }
            };
            Some((
                Ok::<_, std::convert::Infallible>(item),
                (rx, tick, app, permit),
            ))
        },
    );
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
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
}
