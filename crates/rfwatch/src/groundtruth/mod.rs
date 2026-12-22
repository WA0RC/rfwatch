//! Ground-truth correlation (FR-16): what the station says it transmitted
//! against what RFWatch heard on the air.
//!
//! The first source is FerroSpot's typed SSE stream ([`ferrospot`], fetched by
//! [`client`]). Each FerroSpot call becomes a *window* `[start, end]` on the
//! hotspot's clock; each carrier RFWatch hears (`rf_start` … `rf_end`, or a
//! decoded `call` without a carrier) becomes a *heard* interval. A window and a
//! heard interval match when they overlap after widening the window by
//! `groundtruth.tolerance_ms` on both sides (clock offset, MQTT and SSE delay,
//! squelch and hang time). A carrier still open overlaps every later window, for
//! as long as the SDR has watched since it began (decision 46, #81).
//!
//! - A window the hotspot transmitted (network call; RF call when duplex) with
//!   a matching carrier counts as `matched`.
//! - Such a window with none, once it is `tolerance + SETTLE_S` past its end,
//!   is a `gt_missing` event.
//! - A heard `call` or `carrier` that no FerroSpot call explains (any call:
//!   an RF call on a simplex hotspot is the user's radio on the same channel),
//!   judged at the same delay, is a `gt_unexpected` event. `cw_id` and `beacon`
//!   transmissions are never unexpected: FerroSpot does not report them yet.
//!
//! Judging needs both sides to be watching: a window is only judged missing
//! when the SDR was up from the window's start, and a carrier is only judged
//! unexpected when the stream was up (connected) from before it started.
//! Everything is synchronous with `now` passed in, like [`crate::monitor`].

pub mod client;
pub mod ferrospot;
pub mod sse;

use std::collections::VecDeque;

use rfwatch_config::{GroundTruth, GroundTruthSource};
use serde_json::{Value, json};

use crate::event::{Event, Labels};
use crate::query::parse_time;
use crate::timefmt::rfc3339;
use ferrospot::{FsCall, FsUpdate};

/// Extra wait after `end + tolerance` before judging (an `rf_end` comes after
/// the hang time; a FerroSpot `end` after MMDVM-Host's MQTT message).
pub const SETTLE_S: f64 = 1.0;
/// Heard intervals kept for matching late windows (e.g. replayed after a reconnect).
const HEARD_KEEP_S: f64 = 900.0;
/// A window with no end is dropped after this long (a lost `end`; MMDVM-Host
/// times calls out well before).
const OPEN_MAX_S: f64 = 900.0;
/// Bounds on what is kept, whatever the traffic.
const MAX_WINDOWS: usize = 512;
const MAX_HEARD: usize = 2_048;

/// Messages from the stream client to the monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GtMsg {
    /// Connected and the stream started (HTTP 200, `text/event-stream`).
    Up,
    /// Disconnected; why.
    Down(String),
    Event(sse::SseEvent),
}

#[derive(Debug, Clone)]
struct Window {
    key: String,
    /// The hotspot transmitted it.
    expect: bool,
    /// `network_call` or `rf_repeat` (expected), `rf_call` (heard by the hotspot, not repeated).
    gt_kind: &'static str,
    start: f64,
    end: Option<f64>,
    matched: bool,
    mode: String,
    slot: Option<u64>,
    from: String,
    to: String,
}

#[derive(Debug, Clone)]
struct Heard {
    start: f64,
    end: Option<f64>,
    /// `rf_end.kind`, or `call` for a decode without a carrier; `None` while open.
    rf_kind: Option<String>,
    explained: bool,
    judged: bool,
}

fn overlaps(a0: f64, a1: f64, b0: f64, b1: f64) -> bool {
    a0 <= b1 && b0 <= a1
}

/// The correlator's state.
#[derive(Debug)]
pub struct Correlator {
    labels: Labels,
    source: GroundTruthSource,
    url: String,
    tol: f64,
    duplex: bool,
    up: bool,
    up_since: Option<f64>,
    message: Option<String>,
    broker: Option<bool>,
    clock_offset_s: Option<f64>,
    windows: Vec<Window>,
    heard: VecDeque<Heard>,
    matched: u64,
    missing: u64,
    unexpected: u64,
    bad_events: u64,
}

impl Correlator {
    #[must_use]
    pub fn new(labels: Labels, cfg: &GroundTruth) -> Self {
        Self {
            labels,
            source: cfg.source,
            url: cfg.url.clone(),
            tol: f64::from(cfg.tolerance_ms) / 1000.0,
            duplex: false,
            up: false,
            up_since: None,
            message: None,
            broker: None,
            clock_offset_s: None,
            windows: Vec::new(),
            heard: VecDeque::new(),
            matched: 0,
            missing: 0,
            unexpected: 0,
            bad_events: 0,
        }
    }

    /// A message from the stream client.
    pub fn on_msg(&mut self, msg: GtMsg, now: f64) {
        match msg {
            GtMsg::Up => {
                if !self.up {
                    tracing::info!(url = %self.url, "ground-truth stream up");
                }
                self.up = true;
                self.up_since = Some(now);
                self.message = None;
            }
            GtMsg::Down(why) => {
                if self.up {
                    tracing::warn!(url = %self.url, %why, "ground-truth stream down");
                }
                self.up = false;
                self.up_since = None;
                self.message = Some(why);
            }
            GtMsg::Event(e) => match ferrospot::parse(&e) {
                Ok(Some(u)) => self.on_update(u, now),
                Ok(None) => {}
                Err(err) => {
                    self.bad_events += 1;
                    tracing::debug!(%err, "unreadable ground-truth event ignored");
                }
            },
        }
    }

    /// A parsed FerroSpot update.
    pub fn on_update(&mut self, u: FsUpdate, now: f64) {
        match u {
            FsUpdate::Snapshot {
                duplex,
                broker,
                calls,
            } => {
                if let Some(d) = duplex {
                    self.duplex = d;
                }
                self.broker = broker.or(self.broker);
                // Ended calls in a snapshot only close windows already open (they may
                // predate RFWatch); active ones open windows.
                for c in calls.into_iter().rev() {
                    if c.active() || self.windows.iter().any(|w| w.key == c.key) {
                        self.call(c);
                    }
                }
            }
            FsUpdate::Call(c) => self.call(c),
            FsUpdate::Duplex(d) => self.duplex = d,
            FsUpdate::Broker(b) => self.broker = Some(b),
            FsUpdate::Heartbeat { server_s } => self.clock_offset_s = Some(server_s - now),
        }
        self.correlate();
    }

    fn call(&mut self, c: FsCall) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.key == c.key) {
            w.end = c.end.or(w.end);
            if c.state == "rejected" {
                w.expect = false;
            }
            return;
        }
        let expect = c.state != "rejected" && (c.source == "network" || self.duplex);
        let gt_kind = match (c.source.as_str(), expect) {
            ("network", _) => "network_call",
            (_, true) => "rf_repeat",
            _ => "rf_call",
        };
        self.windows.push(Window {
            key: c.key,
            expect,
            gt_kind,
            start: c.start,
            end: c.end,
            matched: false,
            mode: c.mode,
            slot: c.slot,
            from: c.from,
            to: c.to,
        });
        if self.windows.len() > MAX_WINDOWS {
            self.windows.remove(0);
        }
    }

    /// Feed an event RFWatch emitted: `rf_start`, `rf_end` and `call` are heard on air.
    pub fn observe(&mut self, e: &Event) {
        match e.event.as_str() {
            "rf_start" => self.heard_push(Heard {
                start: e.ts_unix,
                end: None,
                rf_kind: None,
                explained: false,
                judged: false,
            }),
            "rf_end" => {
                let start = e
                    .fields
                    .get("start")
                    .and_then(Value::as_str)
                    .and_then(parse_time)
                    .unwrap_or(e.ts_unix);
                let kind = e
                    .fields
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("carrier");
                // `start` is rounded to the millisecond in the event.
                match self
                    .heard
                    .iter_mut()
                    .rev()
                    .find(|h| h.end.is_none() && (h.start - start).abs() < 0.01)
                {
                    Some(h) => {
                        h.end = Some(e.ts_unix);
                        h.rf_kind = Some(kind.to_string());
                    }
                    None => self.heard_push(Heard {
                        start,
                        end: Some(e.ts_unix),
                        rf_kind: Some(kind.to_string()),
                        explained: false,
                        judged: false,
                    }),
                }
            }
            "call" => self.heard_push(Heard {
                start: e.ts_unix,
                end: Some(e.ts_unix),
                rf_kind: Some("call".into()),
                explained: false,
                judged: false,
            }),
            _ => return,
        }
        self.correlate();
    }

    fn heard_push(&mut self, h: Heard) {
        self.heard.push_back(h);
        while self.heard.len() > MAX_HEARD {
            self.heard.pop_front();
        }
    }

    /// Mark every window/heard pair that overlaps; count newly matched windows.
    fn correlate(&mut self) {
        let tol = self.tol;
        for w in &mut self.windows {
            let (w0, w1) = (w.start - tol, w.end.map_or(f64::INFINITY, |e| e + tol));
            for h in &mut self.heard {
                if overlaps(w0, w1, h.start, h.end.unwrap_or(f64::INFINITY)) {
                    h.explained = true;
                    if w.expect && !w.matched {
                        w.matched = true;
                        self.matched += 1;
                    }
                }
            }
        }
    }

    /// Judge what is due. `sdr_up_since`: when the SDR came up, `None` while it is down.
    pub fn tick(&mut self, now: f64, sdr_up_since: Option<f64>) -> Vec<Event> {
        let mut out = Vec::new();
        let tol = self.tol;
        let due = |end: f64| now >= end + tol + SETTLE_S;
        let mut keep = Vec::with_capacity(self.windows.len());
        for w in std::mem::take(&mut self.windows) {
            match w.end {
                Some(end) if due(end) => {
                    let watched = sdr_up_since.is_some_and(|s| s <= w.start - tol);
                    if w.expect && !w.matched && watched {
                        self.missing += 1;
                        out.push(self.missing_event(&w, end));
                    }
                }
                None if now - w.start > OPEN_MAX_S => {
                    tracing::debug!(key = %w.key, "ground-truth call without an end dropped");
                }
                _ => keep.push(w),
            }
        }
        self.windows = keep;
        let stream_since = self.up_since.filter(|_| self.up);
        let mut unexpected = Vec::new();
        for h in &mut self.heard {
            let Some(end) = h.end else { continue };
            if h.judged || !due(end) {
                continue;
            }
            h.judged = true;
            let kind = h.rf_kind.as_deref().unwrap_or("carrier");
            let judged_kind = matches!(kind, "call" | "carrier");
            let watched = stream_since.is_some_and(|s| s <= h.start - tol);
            if !h.explained && judged_kind && watched {
                unexpected.push((h.start, end, kind.to_string()));
            }
        }
        for (start, end, kind) in unexpected {
            self.unexpected += 1;
            out.push(
                Event::new(&self.labels, "gt_unexpected", end)
                    .with("gt_source", self.source.as_str())
                    .with("rf_kind", kind)
                    .with("start", rfc3339(start))
                    .with("dur", end - start)
                    .with("tolerance_s", tol),
            );
        }
        // A carrier still open is on the air for as long as the SDR has watched since it
        // began (the monitor ends it with `rf_end`), however long that is (#81): one
        // duplex DMR carrier can hold an hour of network calls. Only an SDR outage or
        // restart since its start orphans it, since its `rf_end` will never come.
        self.heard
            .retain(|h| h.end.is_some() || sdr_up_since.is_some_and(|s| s <= h.start));
        while self
            .heard
            .front()
            .is_some_and(|h| h.end.is_some_and(|e| h.judged && now - e > HEARD_KEEP_S))
        {
            self.heard.pop_front();
        }
        out
    }

    fn missing_event(&self, w: &Window, end: f64) -> Event {
        Event::new(&self.labels, "gt_missing", end)
            .with("gt_source", self.source.as_str())
            .with("gt_kind", w.gt_kind)
            .with("expected", rfc3339(w.start))
            .with("dur", end - w.start)
            .with("fs_mode", w.mode.clone())
            .with("slot", w.slot)
            .with("from", w.from.clone())
            .with("to", w.to.clone())
            .with("tolerance_s", self.tol)
    }

    #[must_use]
    pub fn up(&self) -> bool {
        self.up
    }

    /// (matched, missing, unexpected).
    #[must_use]
    pub fn counts(&self) -> (u64, u64, u64) {
        (self.matched, self.missing, self.unexpected)
    }

    #[must_use]
    pub fn clock_offset_s(&self) -> Option<f64> {
        self.clock_offset_s
    }

    /// The `groundtruth` object in `/api/v1/status`.
    #[must_use]
    pub fn status(&self, now: f64) -> Value {
        let round = |v: f64| (v * 1000.0).round() / 1000.0;
        json!({
            "source": self.source.as_str(),
            "url": self.url,
            "up": self.up,
            "up_since": self.up_since.filter(|_| self.up).map(rfc3339),
            "message": self.message,
            "broker_connected": self.broker,
            "duplex": self.duplex,
            "tolerance_s": self.tol,
            "clock_offset_s": self.clock_offset_s.map(round),
            "pending": self.windows.iter().filter(|w| w.expect && !w.matched).count(),
            "active": self.windows.iter().filter(|w| w.end.is_none() && w.expect).count(),
            "matched": self.matched,
            "missing": self.missing,
            "unexpected": self.unexpected,
            "bad_events": self.bad_events,
            "now": rfc3339(now),
        })
    }
}

#[cfg(test)]
mod tests;
