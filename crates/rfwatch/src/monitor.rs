//! Monitor state: turns receiver and decoder output into events, keeps the
//! last-heard history, the ID learners and the counters behind the metrics.
//!
//! Everything here is synchronous and takes `now` as an argument, so the
//! behaviour is unit-tested without a clock or a radio.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;

use rfwatch_config::{Config, GroundTruthSource, Mode};
use rfwatch_dsp::RxEvent;
use rfwatch_learn::{Estimate, IdLearner, LearnerConfig};
use serde_json::{Value, json};

use crate::decoder::Decoded;
use crate::event::{Event, Labels};
use crate::groundtruth::{Correlator, GtMsg};
use crate::query::{EventLog, HistoryQuery, RF_KEEP, RfQuery, RfSample};
use crate::timefmt::rfc3339;

/// How long a finished carrier waits for the decoder's row before it is reported without one.
pub const DECODE_WAIT_S: f64 = 2.5;
/// Undecoded DMR carriers in this range count as roaming beacons.
const BEACON_DUR: std::ops::RangeInclusive<f64> = 0.3..=5.0;

#[derive(Debug, Clone, Default)]
struct Tx {
    start: f64,
    end: Option<f64>,
    rssi: f32,
    peak: f32,
    floor: f32,
    cfo: Option<f32>,
    decoded: Option<Decoded>,
    cw: Option<(String, bool)>,
}

/// SDR and receiver health, updated by the pipeline.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SdrStatus {
    pub up: bool,
    pub since: Option<f64>,
    pub last_data: Option<f64>,
    pub samples: u64,
    pub clipped: u64,
    pub floor_dbfs: Option<f32>,
    pub power_dbfs: Option<f32>,
    pub carrier: bool,
    pub cfo_hz: Option<f32>,
    /// Wall time minus stream time since the stream started (grows when samples are dropped).
    pub stream_lag_s: f64,
    pub message: Option<String>,
    /// Tuner named in the `rtl_tcp` greeting (`R820T`, `R828D`, `E4000`, ...), or the
    /// SoapySDR hardware key (`RSPdx`, `HackRF One`, ...); `None` before the first
    /// connection and for file sources.
    pub tuner: Option<String>,
    /// SoapySDR driver key (`sdrplay`, `hackrf`, ...); `None` for `rtl_tcp` and files.
    pub driver: Option<String>,
    /// SoapySDR RX antenna in use; `None` for `rtl_tcp` and files.
    pub antenna: Option<String>,
    /// IQ format the Soapy helper streams (`cs16`, ...); `None` for `rtl_tcp` and files.
    pub iq_format: Option<String>,
    /// `sdr.gain_db` as configured (`None` = AGC).
    pub gain_requested_db: Option<f32>,
    /// Gain sent to the tuner: the nearest step it supports (`None` = AGC or not connected).
    pub gain_db: Option<f32>,
    /// Bias tee switched on by RFWatch (only when `sdr.bias_tee` is set).
    pub bias_tee: bool,
}

/// One metric sample (shared by `/metrics` and OTLP).
#[derive(Debug, Clone, PartialEq)]
pub struct Metric {
    pub name: &'static str,
    pub help: &'static str,
    pub counter: bool,
    pub labels: Vec<(&'static str, String)>,
    pub value: f64,
}

#[derive(Debug)]
pub struct Monitor {
    labels: Labels,
    mode: Mode,
    freq_hz: u64,
    callsign: String,
    decoder_enabled: bool,
    beacon: bool,
    history_cap: usize,
    learner_cfg: LearnerConfig,
    open: Option<Tx>,
    closing: Option<(Tx, f64)>,
    history: VecDeque<Event>,
    learners: BTreeMap<&'static str, IdLearner>,
    overdue: BTreeMap<&'static str, bool>,
    transmissions: BTreeMap<&'static str, u64>,
    ids: BTreeMap<&'static str, u64>,
    cw_unmatched: u64,
    airtime_s: f64,
    last_heard: Option<f64>,
    pub sdr: SdrStatus,
    pub decoder_up: bool,
    pub decoder_message: Option<String>,
    started: f64,
    /// Channel power and noise floor, one sample per second, last 5 minutes.
    signal: VecDeque<(f64, f32, f32)>,
    /// Bounded event history behind `/api/v1/history`.
    log: EventLog,
    /// RF measurements of the last transmissions, for `/api/v1/rf`.
    rf: VecDeque<RfSample>,
    ppm: i32,
    /// Last plausible CW decode: (time, text, wpm, pitch, matched).
    last_cw: Option<(f64, String, f32, f32, bool)>,
    /// Ground-truth correlator (FR-16), when `groundtruth.source` is not `none`.
    gt: Option<Correlator>,
}

/// The ID kinds `/api/v1/ids` reports.
const ID_KINDS: [&str; 2] = ["cw", "beacon"];

/// Seconds of signal history kept for the UI sparkline.
const SIGNAL_HISTORY_S: usize = 300;

impl Monitor {
    #[must_use]
    pub fn new(cfg: &Config, now: f64) -> Self {
        let learner_cfg = LearnerConfig {
            min_samples: cfg.id.min_samples as usize,
            grace_s: f64::from(cfg.id.grace_s),
            expected_interval_s: f64::from(cfg.id.expected_interval_s),
        };
        let mut learners = BTreeMap::new();
        if cfg.id.cw {
            learners.insert("cw", IdLearner::new(learner_cfg.clone()));
        }
        let labels = Labels {
            station: cfg.station.name.clone(),
            site: cfg.station.site.clone(),
            mode: cfg.channel.mode.as_str().to_string(),
        };
        let gt = (cfg.groundtruth.source != GroundTruthSource::None)
            .then(|| Correlator::new(labels.clone(), &cfg.groundtruth));
        Self {
            labels,
            mode: cfg.channel.mode,
            freq_hz: cfg.channel.freq_hz,
            callsign: cfg.station.callsign.to_ascii_uppercase(),
            decoder_enabled: cfg.decoder.enabled && cfg.channel.mode != Mode::Fm,
            beacon: cfg.id.beacon && cfg.channel.mode == Mode::Dmr,
            history_cap: cfg.web.history,
            learner_cfg,
            open: None,
            closing: None,
            history: VecDeque::new(),
            learners,
            overdue: BTreeMap::new(),
            transmissions: BTreeMap::new(),
            ids: BTreeMap::new(),
            cw_unmatched: 0,
            airtime_s: 0.0,
            last_heard: None,
            sdr: SdrStatus::default(),
            decoder_up: false,
            decoder_message: None,
            started: now,
            signal: VecDeque::new(),
            log: EventLog::new(cfg.web.query_history),
            rf: VecDeque::new(),
            ppm: cfg.sdr.ppm,
            last_cw: None,
            gt,
        }
    }

    /// Record returned events in the query history and show them to the correlator.
    fn logged(&mut self, out: Vec<Event>) -> Vec<Event> {
        for e in &out {
            self.log.record(e);
            if let Some(gt) = &mut self.gt {
                gt.observe(e);
            }
        }
        out
    }

    /// A message from the ground-truth stream client.
    pub fn on_groundtruth(&mut self, msg: GtMsg, now: f64) {
        if let Some(gt) = &mut self.gt {
            gt.on_msg(msg, now);
        }
    }

    /// Record channel power and floor for the sparkline (at most once per second).
    pub fn sample_signal(&mut self, now: f64) {
        let (Some(p), Some(f)) = (self.sdr.power_dbfs, self.sdr.floor_dbfs) else {
            return;
        };
        if self.signal.back().is_some_and(|(t, _, _)| now - t < 1.0) {
            return;
        }
        self.signal.push_back((now, p, f));
        while self.signal.len() > SIGNAL_HISTORY_S {
            self.signal.pop_front();
        }
    }

    /// Sparkline history as `[[unix_s, power_dbfs, floor_dbfs], ...]`, oldest first.
    #[must_use]
    pub fn signal_history(&self) -> Value {
        Value::Array(
            self.signal
                .iter()
                .map(|(t, p, f)| json!([t, p, f]))
                .collect(),
        )
    }

    #[must_use]
    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    fn ev(&self, name: &str, t: f64) -> Event {
        Event::new(&self.labels, name, t)
    }

    /// A receiver event; `t0` maps stream seconds to Unix time.
    pub fn on_rx(&mut self, e: RxEvent, t0: f64, now: f64) -> Vec<Event> {
        let mut out = Vec::new();
        match e {
            RxEvent::CarrierStart { t_s, rssi_dbfs } => {
                // A start while another carrier is still waiting for its decode: report that one first.
                if let Some((tx, _)) = self.closing.take() {
                    out.push(self.finalize(&tx));
                }
                let start = t0 + t_s;
                self.open = Some(Tx {
                    start,
                    rssi: rssi_dbfs,
                    ..Tx::default()
                });
                self.last_heard = Some(start);
                out.push(
                    self.ev("rf_start", start)
                        .with("freq_hz", self.freq_hz)
                        .with("rssi_dbfs", rssi_dbfs),
                );
            }
            RxEvent::CwId {
                t_s,
                dur_s,
                text,
                wpm,
                pitch_hz,
            } => {
                let t = t0 + t_s;
                let matched = self.cw_matches(&text);
                self.last_cw = Some((t, text.clone(), wpm, pitch_hz, matched));
                if let Some(tx) = &mut self.open {
                    tx.cw = Some((text.clone(), matched));
                }
                if matched {
                    self.record_id("cw", t);
                } else {
                    self.cw_unmatched += 1;
                }
                out.push(
                    self.ev("cw_id", t)
                        .with("text", text)
                        .with("match", matched)
                        .with("wpm", wpm)
                        .with("pitch_hz", pitch_hz)
                        .with("dur", dur_s),
                );
            }
            RxEvent::CwRejected {
                t_s,
                text,
                wpm,
                pitch_hz,
                reason,
            } => {
                // Not a CW ID (e.g. DMR/YSF 4FSK tripping the tone detector): no event, no kind.
                tracing::debug!(t = t0 + t_s, %text, wpm, pitch_hz, reason, "implausible CW decode ignored");
            }
            RxEvent::CarrierEnd {
                t_start_s,
                t_end_s,
                peak_dbfs,
                mean_dbfs,
                floor_dbfs,
                cfo_hz,
            } => {
                let mut tx = self.open.take().unwrap_or(Tx {
                    start: t0 + t_start_s,
                    ..Tx::default()
                });
                tx.end = Some(t0 + t_end_s);
                tx.rssi = mean_dbfs;
                tx.peak = peak_dbfs;
                tx.floor = floor_dbfs;
                tx.cfo = cfo_hz;
                self.last_heard = tx.end;
                if self.decoder_enabled && tx.decoded.is_none() && tx.cw.is_none() {
                    self.closing = Some((tx, now + DECODE_WAIT_S));
                } else {
                    out.push(self.finalize(&tx));
                }
            }
        }
        self.logged(out)
    }

    /// A decoded call from DSD-neo.
    pub fn on_decoded(&mut self, d: Decoded, now: f64) -> Vec<Event> {
        let out = self.decoded_events(d, now);
        self.logged(out)
    }

    fn decoded_events(&mut self, d: Decoded, now: f64) -> Vec<Event> {
        if let Some(tx) = &mut self.open {
            merge(&mut tx.decoded, d);
            return Vec::new();
        }
        if let Some((mut tx, _)) = self.closing.take() {
            merge(&mut tx.decoded, d);
            return vec![self.finalize(&tx)];
        }
        if d.update {
            return Vec::new(); // a late revision of a call already reported
        }
        // A decode with no carrier we saw (weak signal under the squelch).
        let mut e = self.ev("call", now);
        e = decoded_fields(e, self.mode, &d);
        self.last_heard = Some(now);
        *self.transmissions.entry("call").or_default() += 1;
        self.push_history(e.clone());
        vec![e]
    }

    /// Periodic work: decode timeouts and ID overdue transitions.
    pub fn tick(&mut self, now: f64) -> Vec<Event> {
        let mut out = Vec::new();
        if self
            .closing
            .as_ref()
            .is_some_and(|(_, deadline)| now >= *deadline)
            && let Some((tx, _)) = self.closing.take()
        {
            out.push(self.finalize(&tx));
        }
        let kinds: Vec<&'static str> = self.learners.keys().copied().collect();
        for kind in kinds {
            let est = self.learners[kind].estimate(now);
            let was = self.overdue.get(kind).copied().unwrap_or(false);
            if est.overdue != was {
                self.overdue.insert(kind, est.overdue);
                let name = if est.overdue { "id_overdue" } else { "id_ok" };
                out.push(
                    self.ev(name, now)
                        .with("id_kind", kind)
                        .with("expected", est.expected_next.map(rfc3339))
                        .with("late_s", est.late_s)
                        .with("period_s", est.period_s)
                        .with("id_mode", format!("{:?}", est.mode).to_ascii_lowercase()),
                );
            }
        }
        if let Some(gt) = &mut self.gt {
            let sdr_since = self
                .sdr
                .up
                .then_some(self.sdr.since.unwrap_or(self.started));
            out.extend(gt.tick(now, sdr_since));
        }
        self.logged(out)
    }

    /// Heartbeat with health counters (logged every 10 minutes, like dstar-rf's `stats`).
    #[must_use]
    pub fn stats_event(&self, now: f64) -> Event {
        let clip = if self.sdr.samples > 0 {
            self.sdr.clipped as f64 / (2 * self.sdr.samples) as f64
        } else {
            0.0
        };
        self.ev("stats", now)
            .with("sdr_up", self.sdr.up)
            .with("decoder_up", self.decoder_up)
            .with("samples", self.sdr.samples)
            .with("clip_ppm", clip * 1e6)
            .with("floor_dbfs", self.sdr.floor_dbfs)
            .with("stream_lag_s", self.sdr.stream_lag_s)
            .with("transmissions", self.transmissions.values().sum::<u64>())
    }

    fn cw_matches(&self, text: &str) -> bool {
        let t = text.to_ascii_uppercase();
        if self.callsign.is_empty() {
            t.chars().filter(char::is_ascii_alphanumeric).count() >= 3 && !t.contains('*')
        } else {
            t.split([' ', '/']).any(|w| w == self.callsign)
        }
    }

    fn record_id(&mut self, kind: &'static str, t: f64) {
        let cfg = self.learner_cfg.clone();
        self.learners
            .entry(kind)
            .or_insert_with(|| IdLearner::new(cfg))
            .record_id(t);
        *self.ids.entry(kind).or_default() += 1;
    }

    fn finalize(&mut self, tx: &Tx) -> Event {
        let end = tx.end.unwrap_or(tx.start);
        let dur = (end - tx.start).max(0.0);
        let kind: &'static str = if tx.decoded.is_some() {
            "call"
        } else if tx.cw.is_some() {
            "cw_id"
        } else if self.beacon && BEACON_DUR.contains(&dur) {
            "beacon"
        } else {
            "carrier"
        };
        match kind {
            "beacon" => self.record_id("beacon", tx.start),
            "call" | "carrier" => {
                for l in self.learners.values_mut() {
                    l.record_activity(tx.start);
                }
            }
            _ => {}
        }
        *self.transmissions.entry(kind).or_default() += 1;
        self.airtime_s += dur;
        self.rf.push_back(RfSample {
            ts: end,
            kind,
            cfo_hz: tx.cfo.filter(|c| c.is_finite()).map(f64::from),
            rssi_dbfs: f64::from(tx.rssi),
            snr_db: f64::from(tx.peak - tx.floor),
        });
        while self.rf.len() > RF_KEEP {
            self.rf.pop_front();
        }
        let mut e = self
            .ev("rf_end", end)
            .with("kind", kind)
            .with("start", rfc3339(tx.start))
            .with("dur", dur)
            .with("freq_hz", self.freq_hz)
            .with("rssi_dbfs", tx.rssi)
            .with("peak_dbfs", tx.peak)
            .with("floor_dbfs", tx.floor)
            .with("snr_db", tx.peak - tx.floor)
            .with("cfo_hz", tx.cfo);
        if let Some(d) = &tx.decoded {
            e = decoded_fields(e, self.mode, d);
        }
        if let Some((text, matched)) = &tx.cw {
            e = e.with("cw_text", text.clone()).with("cw_match", *matched);
        }
        self.push_history(e.clone());
        e
    }

    fn push_history(&mut self, e: Event) {
        self.history.push_front(e);
        self.history.truncate(self.history_cap);
    }

    /// Newest first.
    pub fn history(&self, offset: usize, limit: usize) -> impl Iterator<Item = &Event> {
        self.history.iter().skip(offset).take(limit)
    }

    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    #[must_use]
    pub fn estimates(&self, now: f64) -> BTreeMap<&'static str, Estimate> {
        self.learners
            .iter()
            .map(|(k, l)| (*k, l.estimate(now)))
            .collect()
    }

    /// `/api/v1/history`: logged events matching `q`, oldest first.
    #[must_use]
    pub fn history_query(&self, q: &HistoryQuery, now: f64) -> Value {
        let mut v = self.log.query(q);
        v["now"] = json!(rfc3339(now));
        v
    }

    /// `/api/v1/rf`: CFO, level and SNR over the last transmissions.
    #[must_use]
    pub fn rf_summary(&self, q: &RfQuery, now: f64) -> Value {
        let mut v = crate::query::rf_summary(&self.rf, q, self.freq_hz, self.ppm);
        v["now"] = json!(rfc3339(now));
        v
    }

    /// Seconds the current carrier has been on, 0 when idle.
    #[must_use]
    pub fn carrier_duration(&self, now: f64) -> f64 {
        self.open.as_ref().map_or(0.0, |t| (now - t.start).max(0.0))
    }

    /// `/api/v1/ids`: one small, stable object per ID kind (`cw`, `beacon`).
    #[must_use]
    pub fn ids(&self, now: f64) -> Value {
        let mut out = serde_json::Map::new();
        for kind in ID_KINDS {
            let enabled = match kind {
                "cw" => self.learners.contains_key("cw"), // created up front iff id.cw
                _ => self.beacon,
            };
            let est = self.learners.get(kind).map_or_else(
                || IdLearner::new(self.learner_cfg.clone()).estimate(now),
                |l| l.estimate(now),
            );
            let configured = (self.learner_cfg.expected_interval_s > 0.0)
                .then_some(self.learner_cfg.expected_interval_s);
            let mut v = json!({
                "enabled": enabled,
                "count": self.ids.get(kind).copied().unwrap_or(0),
                "last": est.last_id.map(rfc3339),
                "last_ago_s": est.last_id.map(|t| now - t),
                "period_s": est.period_s,
                "learned_period_s": est.learned_period_s,
                "configured_period_s": configured,
                "id_mode": est.mode,
                "confidence": est.confidence,
                "expected_next": est.expected_next.map(rfc3339),
                "expected_in_s": est.expected_next.map(|x| x - now),
                "tolerance_s": est.tolerance_s,
                "overdue": est.overdue,
                "late_s": est.late_s,
            });
            if kind == "cw" {
                v["last_decode"] =
                    self.last_cw
                        .as_ref()
                        .map_or(Value::Null, |(t, text, wpm, pitch, m)| {
                            json!({
                                "ts": rfc3339(*t),
                                "text": text,
                                "wpm": (f64::from(*wpm) * 10.0).round() / 10.0,
                                "pitch_hz": (f64::from(*pitch) * 10.0).round() / 10.0,
                                "match": m,
                            })
                        });
            }
            out.insert(kind.to_string(), v);
        }
        json!({
            "station": self.labels.station,
            "callsign": self.callsign,
            "now": rfc3339(now),
            "ids": out,
        })
    }

    /// Snapshot for `/api/v1/status` and the SSE `status` message.
    #[must_use]
    pub fn status(&self, now: f64) -> Value {
        let on_air = self.open.as_ref().map(|t| {
            json!({
                "start": rfc3339(t.start),
                "dur": now - t.start,
                "rssi_dbfs": t.rssi,
                "decoded": t.decoded.as_ref().map(|d| decoded_json(self.mode, d)),
                "cw": t.cw.as_ref().map(|c| &c.0),
            })
        });
        let ids: BTreeMap<_, _> = self
            .estimates(now)
            .into_iter()
            .map(|(k, e)| {
                (
                    k,
                    json!({
                        "mode": e.mode,
                        "period_s": e.period_s,
                        "learned_period_s": e.learned_period_s,
                        "tolerance_s": e.tolerance_s,
                        "confidence": e.confidence,
                        "samples": e.samples,
                        "last": e.last_id.map(rfc3339),
                        "expected_next": e.expected_next.map(rfc3339),
                        "expected_in_s": e.expected_next.map(|x| x - now),
                        "overdue": e.overdue,
                        "late_s": e.late_s,
                        "count": self.ids.get(k).copied().unwrap_or(0),
                    }),
                )
            })
            .collect();
        json!({
            "station": self.labels.station,
            "site": self.labels.site,
            "mode": self.labels.mode,
            "freq_hz": self.freq_hz,
            "callsign": self.callsign,
            "now": rfc3339(now),
            "uptime_s": now - self.started,
            "sdr": self.sdr,
            "decoder": { "enabled": self.decoder_enabled, "up": self.decoder_up, "message": self.decoder_message },
            "on_air": on_air,
            "last_heard": self.last_heard.map(rfc3339),
            "last_heard_ago_s": self.last_heard.map(|t| now - t),
            "ids": ids,
            "transmissions": self.transmissions,
            "airtime_s": self.airtime_s,
            "cw_unmatched": self.cw_unmatched,
            "groundtruth": self.gt.as_ref().map(|g| g.status(now)),
        })
    }

    /// Current metric values.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one flat list of metrics
    pub fn metrics(&self, now: f64) -> Vec<Metric> {
        let g = |name, help, value: f64| Metric {
            name,
            help,
            counter: false,
            labels: Vec::new(),
            value,
        };
        let b = |v: bool| if v { 1.0 } else { 0.0 };
        let mut m = vec![
            g(
                "rfwatch_sdr_up",
                "1 while IQ samples arrive from the SDR",
                b(self.sdr.up),
            ),
            g(
                "rfwatch_decoder_up",
                "1 while the digital decoder runs",
                b(self.decoder_up),
            ),
            g(
                "rfwatch_carrier_active",
                "1 while a carrier is on the channel",
                b(self.sdr.carrier),
            ),
            g(
                "rfwatch_carrier_duration_seconds",
                "Seconds the current carrier has been on, 0 when idle",
                self.carrier_duration(now),
            ),
            g(
                "rfwatch_stream_lag_seconds",
                "Wall time minus stream time; rises when samples are dropped",
                self.sdr.stream_lag_s,
            ),
            g(
                "rfwatch_airtime_seconds",
                "Seconds of carrier heard",
                self.airtime_s,
            ),
        ];
        m.last_mut().expect("just pushed").counter = true;
        if let Some(db) = self.sdr.gain_db {
            m.push(g(
                "rfwatch_sdr_gain_db",
                "Tuner gain in use (nearest step the tuner supports; Soapy: driver-reported overall gain)",
                f64::from(db),
            ));
        }
        if let Some(f) = self.sdr.floor_dbfs {
            m.push(g(
                "rfwatch_noise_floor_dbfs",
                "Channel noise floor",
                f64::from(f),
            ));
        }
        if let Some(p) = self.sdr.power_dbfs {
            m.push(g(
                "rfwatch_channel_power_dbfs",
                "Channel power, last 10 ms",
                f64::from(p),
            ));
        }
        if let Some(c) = self.sdr.cfo_hz {
            m.push(g(
                "rfwatch_cfo_hz",
                "Frequency offset of the current carrier",
                f64::from(c),
            ));
        }
        if self.sdr.samples > 0 {
            m.push(g(
                "rfwatch_adc_clip_ratio",
                "Share of ADC samples at the rails (overload)",
                self.sdr.clipped as f64 / (2 * self.sdr.samples) as f64,
            ));
        }
        if let Some(t) = self.last_heard {
            m.push(g(
                "rfwatch_last_heard_timestamp_seconds",
                "Unix time of the last carrier",
                t,
            ));
        }
        for kind in ["call", "carrier", "cw_id", "beacon"] {
            m.push(Metric {
                name: "rfwatch_transmissions",
                help: "Transmissions heard, by kind",
                counter: true,
                labels: vec![("kind", kind.to_string())],
                value: self.transmissions.get(kind).copied().unwrap_or(0) as f64,
            });
        }
        if let Some(gt) = &self.gt {
            m.push(g(
                "rfwatch_groundtruth_up",
                "1 while the ground-truth stream is connected",
                b(gt.up()),
            ));
            let (matched, missing, unexpected) = gt.counts();
            for (result, n) in [
                ("matched", matched),
                ("missing", missing),
                ("unexpected", unexpected),
            ] {
                m.push(Metric {
                    name: "rfwatch_groundtruth_events",
                    help: "Station TX reports matched or missing on RF, and carriers no report explains",
                    counter: true,
                    labels: vec![("result", result.to_string())],
                    value: n as f64,
                });
            }
            if let Some(o) = gt.clock_offset_s() {
                m.push(g(
                    "rfwatch_groundtruth_clock_offset_seconds",
                    "Ground-truth server clock minus local clock, at the last heartbeat",
                    o,
                ));
            }
        }
        for (kind, e) in self.estimates(now) {
            let l = || vec![("id_kind", kind.to_string())];
            let mut push = |name, help, value: f64| {
                m.push(Metric {
                    name,
                    help,
                    counter: false,
                    labels: l(),
                    value,
                });
            };
            push(
                "rfwatch_id_overdue",
                "1 when the station ID is overdue",
                b(e.overdue),
            );
            push(
                "rfwatch_id_confidence",
                "Confidence in the learned ID period (0-1)",
                e.confidence,
            );
            if let Some(t) = e.last_id {
                push(
                    "rfwatch_id_last_timestamp_seconds",
                    "Unix time of the last ID",
                    t,
                );
            }
            if let Some(t) = e.expected_next {
                push(
                    "rfwatch_id_expected_next_timestamp_seconds",
                    "Unix time the next ID is due",
                    t,
                );
            }
            if let Some(p) = e.period_s {
                push(
                    "rfwatch_id_period_seconds",
                    "ID period in force (configured or learned)",
                    p,
                );
            }
        }
        m
    }

    /// Prometheus text exposition.
    #[must_use]
    pub fn prometheus(&self, now: f64) -> String {
        let mut out = String::new();
        let mut seen = std::collections::BTreeSet::new();
        let base = [
            ("station", self.labels.station.clone()),
            ("site", self.labels.site.clone()),
        ];
        for m in self.metrics(now) {
            let name = if m.counter {
                format!("{}_total", m.name)
            } else {
                m.name.to_string()
            };
            if seen.insert(name.clone()) {
                let ty = if m.counter { "counter" } else { "gauge" };
                let _ = write!(out, "# HELP {name} {}\n# TYPE {name} {ty}\n", m.help);
            }
            let labels: Vec<String> = base
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .chain(m.labels.iter().cloned())
                .map(|(k, v)| format!("{k}=\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")))
                .collect();
            let _ = writeln!(out, "{name}{{{}}} {}", labels.join(","), m.value);
        }
        out
    }
}

fn merge(slot: &mut Option<Decoded>, d: Decoded) {
    match slot {
        None => *slot = Some(d),
        Some(cur) => {
            cur.src = d.src.or(cur.src.take());
            cur.dst = d.dst.or(cur.dst.take());
            cur.src_id = d.src_id.or(cur.src_id);
            cur.dst_id = d.dst_id.or(cur.dst_id);
            cur.slot = d.slot.or(cur.slot);
            cur.cc = d.cc.or(cur.cc);
            cur.protocol = d.protocol.or(cur.protocol.take());
            cur.crc_err |= d.crc_err;
        }
    }
}

/// D-Star callsigns use the dstar-rf names (`my`, `ur`); other modes `src`/`dst`.
fn decoded_fields(mut e: Event, mode: Mode, d: &Decoded) -> Event {
    if let Value::Object(map) = decoded_json(mode, d) {
        for (k, v) in map {
            if !v.is_null() {
                e.fields.insert(k, v);
            }
        }
    }
    e
}

fn decoded_json(mode: Mode, d: &Decoded) -> Value {
    let (src_key, dst_key) = if mode == Mode::Dstar {
        ("my", "ur")
    } else {
        ("src", "dst")
    };
    let mut v = json!({
        "src_id": d.src_id,
        "dst_id": d.dst_id,
        "slot": d.slot,
        "cc": d.cc,
        "protocol": d.protocol,
        "crc_err": d.crc_err,
    });
    v[src_key] = json!(d.src);
    v[dst_key] = json!(d.dst);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap as Map;

    fn cfg(mode: &str, decoder: bool) -> Config {
        let text = format!(
            "[station]\nname = \"t\"\ncallsign = \"NZ0P\"\n[channel]\nfreq_hz = 433650000\nmode = \"{mode}\"\n[decoder]\nenabled = {decoder}\n"
        );
        Config::from_parts(&text, &Map::new()).unwrap()
    }

    fn start(t: f64) -> RxEvent {
        RxEvent::CarrierStart {
            t_s: t,
            rssi_dbfs: -40.0,
        }
    }
    fn end(t0: f64, t1: f64) -> RxEvent {
        RxEvent::CarrierEnd {
            t_start_s: t0,
            t_end_s: t1,
            peak_dbfs: -35.0,
            mean_dbfs: -40.0,
            floor_dbfs: -70.0,
            cfo_hz: Some(120.0),
        }
    }
    fn names(v: &[Event]) -> Vec<&str> {
        v.iter().map(|e| e.event.as_str()).collect()
    }

    #[test]
    fn groundtruth_mismatches_become_events_metrics_and_history() {
        let off = Monitor::new(&cfg("dmr", false), 0.0);
        assert!(off.status(0.0)["groundtruth"].is_null());
        assert!(!off.prometheus(0.0).contains("groundtruth"));

        let text = "[station]\nname = \"t\"\nsite = \"home\"\n[channel]\nfreq_hz = 438650000\nmode = \"dmr\"\n\
                    [decoder]\nenabled = false\n[groundtruth]\nsource = \"ferrospot-sse\"\nurl = \"https://pi5.example\"\n";
        let mut m = Monitor::new(&Config::from_parts(text, &Map::new()).unwrap(), 0.0);
        assert!(
            m.prometheus(0.0)
                .contains("rfwatch_groundtruth_up{station=\"t\",site=\"home\"} 0")
        );
        m.on_groundtruth(GtMsg::Up, 1000.0);
        m.on_rx(start(10.0), 1000.0, 1010.0);
        // 7 s: a carrier, not a beacon.
        assert_eq!(names(&m.on_rx(end(10.0, 17.0), 1000.0, 1017.0)), ["rf_end"]);
        assert_eq!(m.tick(1020.9), Vec::<Event>::new());
        let out = m.tick(1021.0);
        assert_eq!(names(&out), ["gt_unexpected"]);
        let h = m.history_query(
            &HistoryQuery {
                kinds: vec!["gt_unexpected".into()],
                limit: 10,
                ..HistoryQuery::default()
            },
            1022.0,
        );
        assert_eq!(h["count"], 1);
        assert_eq!(h["rows"][0]["rf_kind"], "carrier");
        let p = m.prometheus(1022.0);
        assert!(
            p.contains("rfwatch_groundtruth_up{station=\"t\",site=\"home\"} 1"),
            "{p}"
        );
        assert!(p.contains(
            "rfwatch_groundtruth_events_total{station=\"t\",site=\"home\",result=\"unexpected\"} 1"
        ));
        assert!(p.contains("result=\"missing\"} 0"));
        assert_eq!(m.status(1020.0)["groundtruth"]["unexpected"], 1);
    }

    #[test]
    fn carrier_with_decode_during_it() {
        let mut m = Monitor::new(&cfg("dmr", true), 0.0);
        assert_eq!(names(&m.on_rx(start(10.0), 1000.0, 1010.0)), ["rf_start"]);
        let d = Decoded {
            src_id: Some(3_192_577),
            dst_id: Some(9990),
            slot: Some(1),
            cc: Some(1),
            ..Decoded::default()
        };
        assert_eq!(m.on_decoded(d, 1011.0), Vec::<Event>::new());
        let out = m.on_rx(end(10.0, 14.0), 1000.0, 1014.0);
        assert_eq!(names(&out), ["rf_end"]);
        let f = &out[0].fields;
        assert_eq!(f["kind"], "call");
        assert_eq!(f["src_id"], 3_192_577);
        assert_eq!(f["dur"], 4.0);
        assert_eq!(f["snr_db"], 35.0);
        assert_eq!(m.history_len(), 1);
    }

    #[test]
    fn late_decode_is_merged_or_times_out() {
        let mut m = Monitor::new(&cfg("dstar", true), 0.0);
        m.on_rx(start(0.0), 0.0, 0.0);
        assert_eq!(
            m.on_rx(end(0.0, 3.0), 0.0, 3.0),
            Vec::<Event>::new(),
            "waits for the decoder"
        );
        let d = Decoded {
            src: Some("K1ORY /ID52".into()),
            dst: Some("CQCQCQ".into()),
            ..Decoded::default()
        };
        let out = m.on_decoded(d, 3.5);
        assert_eq!(out[0].fields["my"], "K1ORY /ID52");
        assert_eq!(out[0].fields["ur"], "CQCQCQ");

        m.on_rx(start(10.0), 0.0, 10.0);
        assert_eq!(m.on_rx(end(10.0, 11.0), 0.0, 11.0), Vec::<Event>::new());
        assert_eq!(m.tick(12.0), Vec::<Event>::new());
        let out = m.tick(11.0 + DECODE_WAIT_S);
        assert_eq!(out[0].fields["kind"], "carrier");
    }

    #[test]
    fn dmr_beacons_and_cw_ids_feed_learners() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        for i in 0..8 {
            let t = 600.0 * f64::from(i);
            m.on_rx(start(t), 0.0, t);
            let out = m.on_rx(end(t, t + 3.0), 0.0, t + 3.0);
            assert_eq!(out[0].fields["kind"], "beacon");
            m.on_rx(start(t + 100.0), 0.0, t + 100.0);
            let cw = m.on_rx(
                RxEvent::CwId {
                    t_s: t + 100.3,
                    dur_s: 2.0,
                    text: "NZ0P".into(),
                    wpm: 20.0,
                    pitch_hz: 800.0,
                },
                0.0,
                t + 103.0,
            );
            assert_eq!(cw[0].fields["match"], true);
            let out = m.on_rx(end(t + 100.0, t + 103.0), 0.0, t + 103.0);
            assert_eq!(out[0].fields["kind"], "cw_id");
        }
        let est = m.estimates(4_300.0);
        assert!((est["beacon"].period_s.unwrap() - 600.0).abs() < 1e-6);
        assert!((est["cw"].period_s.unwrap() - 600.0).abs() < 1e-6);
        assert_eq!(m.tick(4_300.0), Vec::<Event>::new());
        let late = m.tick(4_300.0 + 700.0);
        assert_eq!(names(&late), ["id_overdue", "id_overdue"]);
        let status = m.status(5_000.0);
        assert_eq!(status["ids"]["cw"]["overdue"], true);
        let prom = m.prometheus(5_000.0);
        assert!(
            prom.contains("rfwatch_id_overdue{station=\"t\",site=\"default\",id_kind=\"cw\"} 1"),
            "{prom}"
        );
        assert!(prom.contains(
            "rfwatch_transmissions_total{station=\"t\",site=\"default\",kind=\"beacon\"} 8"
        ));
        assert_eq!(
            prom.matches("# TYPE rfwatch_transmissions_total counter")
                .count(),
            1
        );
    }

    #[test]
    fn unmatched_cw_does_not_count_as_id() {
        let mut m = Monitor::new(&cfg("fm", false), 0.0);
        let out = m.on_rx(
            RxEvent::CwId {
                t_s: 1.0,
                dur_s: 2.0,
                text: "TTEE".into(),
                wpm: 20.0,
                pitch_hz: 800.0,
            },
            0.0,
            3.0,
        );
        assert_eq!(out[0].fields["match"], false);
        assert_eq!(m.estimates(3.0)["cw"].last_id, None);
        assert!(m.cw_matches("DE NZ0P") && m.cw_matches("NZ0P/R") && !m.cw_matches("NZ0PX"));
        // Plausible but unmatched CW on a carrier keeps kind cw_id, flagged cw_match=false.
        m.on_rx(start(10.0), 0.0, 10.0);
        m.on_rx(
            RxEvent::CwId {
                t_s: 10.3,
                dur_s: 2.0,
                text: "W1AW".into(),
                wpm: 20.0,
                pitch_hz: 800.0,
            },
            0.0,
            12.3,
        );
        let out = m.on_rx(end(10.0, 12.6), 0.0, 12.6);
        assert_eq!(out[0].fields["kind"], "cw_id");
        assert_eq!(out[0].fields["cw_match"], false);
    }

    #[test]
    fn rejected_cw_is_neither_event_nor_kind() {
        // The real-RF DMR case: 33 s of voice, decoded as "E E" at 120 wpm.
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        m.on_rx(start(0.0), 0.0, 0.0);
        let out = m.on_rx(
            RxEvent::CwRejected {
                t_s: 20.0,
                text: "E E".into(),
                wpm: 120.0,
                pitch_hz: 400.0,
                reason: "speed",
            },
            0.0,
            21.0,
        );
        assert!(out.is_empty(), "{out:?}");
        let out = m.on_rx(end(0.0, 33.2), 0.0, 33.2);
        assert_eq!(out[0].fields["kind"], "carrier");
        assert!(!out[0].fields.contains_key("cw_text"), "{:?}", out[0]);
        assert_eq!(m.status(34.0)["cw_unmatched"], 0);
    }

    #[test]
    fn signal_history_is_sampled_once_per_second() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        m.sample_signal(0.0); // no data yet
        m.sdr.power_dbfs = Some(-60.0);
        m.sdr.floor_dbfs = Some(-62.0);
        for i in 0..1000 {
            m.sample_signal(f64::from(i) * 0.5);
        }
        let h = m.signal_history();
        let a = h.as_array().unwrap();
        assert_eq!(a.len(), SIGNAL_HISTORY_S);
        assert_eq!(a[0][1], -60.0);
    }

    fn gauge(m: &Monitor, now: f64) -> f64 {
        m.metrics(now)
            .iter()
            .find(|x| x.name == "rfwatch_carrier_duration_seconds")
            .map(|x| x.value)
            .unwrap()
    }

    #[test]
    fn carrier_duration_gauge_rises_and_resets() {
        let mut m = Monitor::new(&cfg("fm", false), 0.0);
        assert_eq!(gauge(&m, 5.0), 0.0);
        m.on_rx(start(10.0), 0.0, 10.0);
        assert_eq!(gauge(&m, 70.0), 60.0);
        assert_eq!(gauge(&m, 200.0), 190.0);
        assert!(
            m.prometheus(200.0)
                .contains("rfwatch_carrier_duration_seconds{station=\"t\",site=\"default\"} 190")
        );
        m.on_rx(end(10.0, 200.0), 0.0, 200.0);
        assert_eq!(gauge(&m, 201.0), 0.0);
        // Stuck carrier shows up in history as a long undecoded carrier.
        let q = HistoryQuery::parse(
            &[("kind", "carrier"), ("min_dur_s", "180")]
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
        .unwrap();
        let h = m.history_query(&q, 201.0);
        assert_eq!(h["count"], 1);
        assert_eq!(h["rows"][0]["dur"], 190.0);
    }

    #[test]
    fn ids_and_rf_shapes() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        let empty = m.ids(1.0);
        assert_eq!(empty["ids"]["beacon"]["count"], 0);
        assert_eq!(empty["ids"]["beacon"]["enabled"], true);
        assert_eq!(empty["ids"]["cw"]["last_decode"], Value::Null);
        assert!(empty["ids"]["beacon"].get("last_decode").is_none());
        for i in 0..3 {
            let t = 600.0 * f64::from(i);
            m.on_rx(start(t), 0.0, t);
            m.on_rx(end(t, t + 3.0), 0.0, t + 3.0);
        }
        m.on_rx(start(1300.0), 0.0, 1300.0);
        m.on_rx(
            RxEvent::CwId {
                t_s: 1300.5,
                dur_s: 2.0,
                text: "DE NZ0P".into(),
                wpm: 18.04,
                pitch_hz: 812.0,
            },
            0.0,
            1302.5,
        );
        m.on_rx(end(1300.0, 1303.0), 0.0, 1303.0);
        let v = m.ids(1310.0);
        let b = &v["ids"]["beacon"];
        assert_eq!(b["count"], 3);
        assert_eq!(b["last"], rfc3339(1200.0));
        assert_eq!(b["last_ago_s"], 110.0);
        assert_eq!(b["overdue"], false);
        let cw = &v["ids"]["cw"];
        assert_eq!(cw["count"], 1);
        assert_eq!(cw["last_decode"]["text"], "DE NZ0P");
        assert_eq!(cw["last_decode"]["wpm"], 18.0);
        assert_eq!(cw["last_decode"]["match"], true);
        // History: 3 beacons, the cw_id event and its rf_end; rf_start is not kept.
        let all = m.history_query(
            &HistoryQuery {
                limit: 100,
                ..HistoryQuery::default()
            },
            1310.0,
        );
        assert_eq!(all["count"], 5);
        assert_eq!(all["rows"][3]["event"], "cw_id");
        let rf = m.rf_summary(
            &RfQuery {
                n: 10,
                kinds: vec!["beacon".into()],
            },
            1310.0,
        );
        assert_eq!(rf["count"], 3);
        assert_eq!(rf["cfo_hz"]["median"], 120.0);
        assert_eq!(rf["snr_db"]["last"], 35.0);
        assert_eq!(rf["freq_hz"], 433_650_000);
    }

    #[test]
    fn decode_without_carrier_is_a_call() {
        let mut m = Monitor::new(&cfg("ysf", true), 0.0);
        let out = m.on_decoded(
            Decoded {
                src: Some("NZ0P".into()),
                ..Decoded::default()
            },
            5.0,
        );
        assert_eq!(names(&out), ["call"]);
        assert_eq!(out[0].fields["src"], "NZ0P");
        let upd = m.on_decoded(
            Decoded {
                src: Some("NZ0P".into()),
                update: true,
                ..Decoded::default()
            },
            6.0,
        );
        assert_eq!(upd, Vec::<Event>::new());
    }
}
