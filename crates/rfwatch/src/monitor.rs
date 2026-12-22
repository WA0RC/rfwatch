//! Monitor state: turns receiver and decoder output into events, keeps the
//! last-heard history, the ID learners and the counters behind the metrics.
//!
//! One [`Monitor`] per IQ stream, holding one channel state per configured
//! channel (`docs/multichannel.md`): carriers, decodes, ID learners, history
//! and RF samples are per channel; SDR health, clipping and the query log are
//! per stream. The API serves one channel per request (`?channel=`, default
//! the first; decision 30), and ground truth is correlated per channel.
//!
//! Everything here is synchronous and takes `now` as an argument, so the
//! behaviour is unit-tested without a clock or a radio.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;

use rfwatch_config::{Config, InbandId, Mode, base_callsign};
use rfwatch_dsp::{RxEvent, RxStats};
use rfwatch_learn::{Estimate, IdLearner, IdPattern, LearnerConfig};
use serde_json::{Value, json};

use crate::decoder::Decoded;
use crate::event::{Event, Labels};
use crate::groundtruth::{Correlator, GtMsg};
use crate::idgap::{GapReport, IdGap, IdGapConfig, disabled_summary};
use crate::query::{BadParam, EventLog, HistoryQuery, RF_KEEP, RfQuery, RfSample};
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
    /// Wall time of the last decode on this carrier (decision 42): a duplex hotspot keeps
    /// one carrier up across a run of network calls, each of which decodes.
    last_decode: Option<f64>,
    cw: Option<(String, bool)>,
}

/// SDR and receiver health, updated by the pipeline. `floor_dbfs`, `power_dbfs`,
/// `carrier` and `cfo_hz` are the first channel's; [`Monitor::status_for`] puts the
/// selected channel's readings in their place.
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

/// One channel's receiver readings (the latest `RxStats`).
#[derive(Debug, Clone, Default, serde::Serialize)]
struct ChannelRx {
    floor_dbfs: Option<f32>,
    power_dbfs: Option<f32>,
    carrier: bool,
    cfo_hz: Option<f32>,
}

/// Everything that belongs to one configured channel.
#[derive(Debug)]
struct Channel {
    /// Event labels: the stream's plus this channel's name and mode.
    labels: Labels,
    name: String,
    mode: Mode,
    freq_hz: u64,
    offset_hz: i64,
    /// Software mixer shift from `sdr.ppm_fine` at this channel, Hz (decision 33).
    fine_correction_hz: f64,
    callsign: String,
    decoder_enabled: bool,
    beacon: bool,
    learner_cfg: LearnerConfig,
    open: Option<Tx>,
    closing: Option<(Tx, f64)>,
    learners: BTreeMap<&'static str, IdLearner>,
    overdue: BTreeMap<&'static str, bool>,
    transmissions: BTreeMap<&'static str, u64>,
    ids: BTreeMap<&'static str, u64>,
    cw_unmatched: u64,
    airtime_s: f64,
    last_heard: Option<f64>,
    rx: ChannelRx,
    decoder_up: bool,
    decoder_message: Option<String>,
    /// Channel power and noise floor, one sample per second, last 5 minutes.
    signal: VecDeque<(f64, f32, f32)>,
    /// RF measurements of the last transmissions, for `/api/v1/rf`.
    rf: VecDeque<RfSample>,
    /// Last plausible CW decode: (time, text, wpm, pitch, matched).
    last_cw: Option<(f64, String, f32, f32, bool)>,
    /// Ground-truth correlator (FR-16) for this channel's station, when it has a
    /// feed (`[channel.groundtruth]`, or `[groundtruth]` for a single channel).
    gt: Option<Correlator>,
    /// "Transmitting without an ID" tracker (decision 37); `None` when off.
    idgap: Option<IdGap>,
    /// `id.inband_id` (decision 40): which decoded identity fields count as an ID.
    inband: InbandId,
    /// Last decoded transmission naming the station in-band: (time, field, value).
    last_inband: Option<(f64, &'static str, String)>,
}

/// Which channel(s) an API request is about (`?channel=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelSel {
    /// One channel, by index; the default is the first.
    One(usize),
    /// `channel=*`: every channel (heard, history, events only).
    All,
}

#[derive(Debug)]
pub struct Monitor {
    /// Stream labels (no `channel`), on `stats`, `sdr_up`/`sdr_down` and OTLP resources.
    labels: Labels,
    channels: Vec<Channel>,
    history_cap: usize,
    /// Last-heard rows (`rf_end`, `call`) of every channel, newest first.
    history: VecDeque<Event>,
    pub sdr: SdrStatus,
    started: f64,
    /// Bounded event history behind `/api/v1/history`.
    log: EventLog,
    ppm: i32,
    /// `sdr.ppm_fine`, applied in the mixers (decision 33).
    ppm_fine: f64,
    adc: AdcTotals,
}

/// ADC sample and clip counts over the process's life, behind the
/// `rfwatch_adc_*_total` counters. The receiver's own counts (`SdrStatus`
/// `samples`/`clipped`, the `rfwatch_adc_clip_ratio` gauge) restart with every
/// stream; these carry the finished streams' counts forward.
#[derive(Debug, Default)]
struct AdcTotals {
    /// `t0` of the stream the current counts belong to.
    stream: Option<f64>,
    /// Totals of the streams before it.
    base_samples: u64,
    base_clipped: u64,
}

/// The ID kinds `/api/v1/ids` reports.
const ID_KINDS: [&str; 3] = ["cw", "beacon", "inband"];

/// Seconds of signal history kept for the UI sparkline.
const SIGNAL_HISTORY_S: usize = 300;

/// The stream's `mode` label: the channels' mode when they share one, else `mixed`.
fn stream_mode(cfg: &Config) -> String {
    let first = cfg.channel().mode;
    if cfg.channels.iter().all(|c| c.mode == first) {
        first.as_str().to_string()
    } else {
        "mixed".to_string()
    }
}

impl Channel {
    fn new(cfg: &Config, i: usize, stream: &Labels) -> Self {
        let c = &cfg.channels[i];
        let id = cfg.channel_id(i);
        let learner_cfg = LearnerConfig {
            min_samples: id.min_samples as usize,
            grace_s: f64::from(id.grace_s),
            expected_interval_s: f64::from(id.expected_interval_s),
        };
        let mut learners = BTreeMap::new();
        if id.cw {
            learners.insert("cw", IdLearner::new(learner_cfg.clone()));
        }
        let inband = if cfg.decoder_on(i) {
            id.inband_id
        } else {
            InbandId::Off
        };
        if inband != InbandId::Off {
            learners.insert("inband", IdLearner::per_transmission(learner_cfg.clone()));
        }
        let beacon = id.beacon && c.mode == Mode::Dmr;
        let gap_beacon = id.id_gap_beacon && beacon;
        let gap_unmatched_cw = id.id_gap_unmatched_cw && id.cw;
        let id_kinds: Vec<&'static str> = [
            (id.cw, "cw"),
            (gap_unmatched_cw, "cw_unmatched"),
            (gap_beacon, "beacon"),
            (inband != InbandId::Off, "inband"),
        ]
        .into_iter()
        .filter_map(|(on, k)| on.then_some(k))
        .collect();
        // Off with 0, and when nothing could reset the clock (no CW, no beacon):
        // every busy run would be a gap.
        let idgap = (id.max_tx_without_id_s > 0 && !id_kinds.is_empty()).then(|| {
            IdGap::new(IdGapConfig {
                limit_s: f64::from(id.max_tx_without_id_s),
                idle_s: f64::from(id.id_gap_idle_s),
                id_kinds,
            })
        });
        Self {
            labels: Labels {
                channel: Some(c.name.clone()),
                mode: c.mode.as_str().to_string(),
                ..stream.clone()
            },
            name: c.name.clone(),
            mode: c.mode,
            freq_hz: c.freq_hz,
            offset_hz: c.freq_hz as i64 - cfg.sdr.center_hz as i64,
            fine_correction_hz: cfg.fine_correction_hz(c.freq_hz) + 0.0,
            callsign: cfg.channel_callsign(i),
            decoder_enabled: cfg.decoder_on(i),
            beacon,
            learner_cfg,
            open: None,
            closing: None,
            learners,
            overdue: BTreeMap::new(),
            transmissions: BTreeMap::new(),
            ids: BTreeMap::new(),
            cw_unmatched: 0,
            airtime_s: 0.0,
            last_heard: None,
            rx: ChannelRx::default(),
            decoder_up: false,
            decoder_message: None,
            signal: VecDeque::new(),
            rf: VecDeque::new(),
            last_cw: None,
            gt: None,
            idgap,
            inband,
            last_inband: None,
        }
    }

    /// The first identity field of `d` that names this channel's callsign under
    /// `id.inband_id` (base callsign: `WA0RC  B` is `WA0RC`), as (event field, value).
    fn inband_match(&self, d: &Decoded) -> Option<(&'static str, String)> {
        if self.callsign.is_empty() {
            return None;
        }
        let src_key = if self.mode == Mode::Dstar {
            "my"
        } else {
            "src"
        };
        self.inband
            .fields()
            .iter()
            .filter_map(|f| {
                let v = match *f {
                    "rpt1" => d.rpt1.as_ref(),
                    "rpt2" => d.rpt2.as_ref(),
                    "my" | "src" if *f == src_key => d.src.as_ref(),
                    "alias" => d.alias.as_ref(),
                    _ => None,
                }?;
                Some((*f, v))
            })
            .find(|(_, v)| base_callsign(v) == self.callsign)
            .map(|(f, v)| (f, v.clone()))
    }

    /// A decoded transmission from `start` to `end` that names the station
    /// in-band: an `inband` ID at its start (decision 40). Returns the matched
    /// field for the event and the tracker reports; `None` when it doesn't match.
    fn on_inband(
        &mut self,
        d: &Decoded,
        start: f64,
        end: f64,
        airtime_s: f64,
    ) -> Option<(&'static str, Vec<GapReport>)> {
        let (field, value) = self.inband_match(d)?;
        self.record_id("inband", start);
        self.last_inband = Some((start, field, value));
        let mut reports = Vec::new();
        if let Some(g) = self.idgap.as_mut() {
            // The ID rides on the transmission itself: it resets the clock at its
            // start, and the transmission then counts from there (as `analyze`).
            reports.extend(g.on_id(start, "inband"));
            reports.extend(g.on_tx(start, end, airtime_s));
        }
        Some((field, reports))
    }

    /// Tracker reports as this channel's events (`null` fields left out).
    fn gap_events(&self, reports: impl IntoIterator<Item = GapReport>) -> Vec<Event> {
        reports
            .into_iter()
            .map(|r| {
                let mut e = self.ev(r.name, r.t);
                e.fields
                    .extend(r.fields.into_iter().filter(|(_, v)| !v.is_null()));
                e
            })
            .collect()
    }

    fn ev(&self, name: &str, t: f64) -> Event {
        Event::new(&self.labels, name, t)
    }

    /// A carrier came up at `start` (`end` `None`) or dropped at `end`: the ID
    /// learners hold it while it is up (decision 41), and the `id_gap` clock
    /// counts it until it is reported (decision 45).
    fn set_on_air(&mut self, start: f64, end: Option<f64>) {
        for l in self.learners.values_mut() {
            l.set_on_air(end.is_none().then_some(start));
        }
        if let Some(g) = self.idgap.as_mut() {
            match end {
                None => g.carrier_start(start),
                Some(e) => g.carrier_end(e),
            }
        }
    }

    fn on_rx(&mut self, e: RxEvent, t0: f64, now: f64) -> Vec<Event> {
        let mut out = Vec::new();
        match e {
            RxEvent::CarrierStart { t_s, rssi_dbfs } => {
                // A start while another carrier is still waiting for its decode: report that one first.
                if let Some((tx, _)) = self.closing.take() {
                    out.extend(self.finalize(&tx));
                }
                let start = t0 + t_s;
                self.open = Some(Tx {
                    start,
                    rssi: rssi_dbfs,
                    ..Tx::default()
                });
                self.set_on_air(start, None);
                // It may be a beacon until it outlasts one (decision 43).
                self.beacon_pending(Some((start, now.max(start) + BEACON_DUR.end())));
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
                if matched
                    || self
                        .idgap
                        .as_ref()
                        .is_some_and(|g| g.counts("cw_unmatched"))
                {
                    let kind = if matched { "cw" } else { "cw_unmatched" };
                    let r = self.idgap.as_mut().and_then(|g| g.on_id(t, kind));
                    out.extend(self.gap_events(r));
                }
            }
            RxEvent::CwRejected {
                t_s,
                text,
                wpm,
                pitch_hz,
                reason,
            } => {
                // Not a CW ID (e.g. DMR/YSF 4FSK tripping the tone detector): no event, no kind.
                tracing::debug!(channel = %self.name, t = t0 + t_s, %text, wpm, pitch_hz, reason, "implausible CW decode ignored");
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
                self.set_on_air(tx.start, tx.end);
                tx.rssi = mean_dbfs;
                tx.peak = peak_dbfs;
                tx.floor = floor_dbfs;
                tx.cfo = cfo_hz;
                self.last_heard = tx.end;
                if self.decoder_enabled && tx.decoded.is_none() && tx.cw.is_none() {
                    self.beacon_pending_through_decode(&tx, now);
                    self.closing = Some((tx, now + DECODE_WAIT_S));
                } else {
                    out.extend(self.finalize(&tx));
                }
            }
        }
        out
    }

    fn decoded_events(&mut self, d: Decoded, now: f64) -> Vec<Event> {
        if let Some(tx) = &mut self.open {
            merge(&mut tx.decoded, d);
            tx.last_decode = Some(now);
            let start = tx.start;
            // A call, not a beacon (decision 43).
            self.beacon_pending(None);
            // A header naming the station is its ID at the carrier's start: the
            // id_gap clock takes it now, so the carrier counts from there while
            // it stays on the air (decision 45). The learner and `inband_field`
            // follow at its end, where the same ID is a no-op for the tracker.
            let named = self
                .open
                .as_ref()
                .and_then(|t| t.decoded.as_ref())
                .is_some_and(|d| self.inband_match(d).is_some());
            let r = match self.idgap.as_mut() {
                Some(g) if named => g.on_id(start, "inband"),
                _ => None,
            };
            return self.gap_events(r);
        }
        if let Some((mut tx, _)) = self.closing.take() {
            merge(&mut tx.decoded, d);
            return self.finalize(&tx);
        }
        if d.update {
            return Vec::new(); // a late revision of a call already reported
        }
        // A decode with no carrier we saw (weak signal under the squelch).
        let mut e = self.ev("call", now);
        e = decoded_fields(e, self.mode, &d);
        self.last_heard = Some(now);
        *self.transmissions.entry("call").or_default() += 1;
        for l in self.learners.values_mut() {
            l.record_activity(now, now);
        }
        let r = match self.on_inband(&d, now, now, 0.0) {
            Some((field, r)) => {
                e = e.with("inband_field", field);
                r
            }
            None => self
                .idgap
                .as_mut()
                .map_or_else(Vec::new, |g| g.on_tx(now, now, 0.0)),
        };
        let mut out = vec![e];
        out.extend(self.gap_events(r));
        out
    }

    fn tick(&mut self, now: f64) -> Vec<Event> {
        let mut out = Vec::new();
        if self
            .closing
            .as_ref()
            .is_some_and(|(_, deadline)| now >= *deadline)
            && let Some((tx, _)) = self.closing.take()
        {
            out.extend(self.finalize(&tx));
        }
        let r = self.idgap.as_mut().map_or_else(Vec::new, |g| g.tick(now));
        out.extend(self.gap_events(r));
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
                        .with("id_mode", format!("{:?}", est.mode).to_ascii_lowercase())
                        .with("pattern", est.pattern.map(IdPattern::as_str))
                        .with("after_traffic_s", est.after_traffic_s),
                );
            }
        }
        out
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

    /// A carrier that may still be a beacon holds the beacon's `overdue`
    /// (decision 43); `None` once it is told apart.
    fn beacon_pending(&mut self, pending: Option<(f64, f64)>) {
        if !self.beacon {
            return;
        }
        if let Some(l) = self.learners.get_mut("beacon") {
            l.set_pending(pending);
        }
    }

    /// A beacon-length carrier that ended undecoded stays a candidate through
    /// the decode wait (decision 43); a longer one never was one.
    fn beacon_pending_through_decode(&mut self, tx: &Tx, now: f64) {
        let dur = tx.end.unwrap_or(tx.start) - tx.start;
        let pending = BEACON_DUR
            .contains(&dur)
            .then_some((tx.start, now + DECODE_WAIT_S));
        self.beacon_pending(pending);
    }

    /// The `rf_end` of a finished transmission, followed by any `id_gap` /
    /// `id_gap_end` it causes.
    fn finalize(&mut self, tx: &Tx) -> Vec<Event> {
        self.beacon_pending(None);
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
                    l.record_activity(tx.start, end);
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
        // The carrier of a counted CW ID already reset the clock when the ID was decoded.
        let counts = |k| self.idgap.as_ref().is_some_and(|g| g.counts(k));
        let carried_id = tx
            .cw
            .as_ref()
            .is_some_and(|(_, m)| *m || counts("cw_unmatched"));
        let gap_beacon = kind == "beacon" && counts("beacon");
        let inband = match &tx.decoded {
            Some(d) if !carried_id => self.on_inband(d, tx.start, end, dur),
            _ => None,
        };
        let reports = match (inband, &mut self.idgap) {
            (Some((field, r)), _) => {
                e = e.with("inband_field", field);
                r
            }
            (None, Some(g)) if gap_beacon => g.on_id(end, "beacon").into_iter().collect(),
            (None, Some(g)) if !carried_id => g.on_tx(tx.start, end, dur),
            _ => Vec::new(),
        };
        let mut out = vec![e];
        out.extend(self.gap_events(reports));
        out
    }

    fn estimates(&self, now: f64) -> BTreeMap<&'static str, Estimate> {
        self.learners
            .iter()
            .map(|(k, l)| (*k, l.estimate(now)))
            .collect()
    }

    fn carrier_duration(&self, now: f64) -> f64 {
        self.open.as_ref().map_or(0.0, |t| (now - t.start).max(0.0))
    }

    /// Seconds of the current carrier since its last decode (or its start), 0 when idle.
    fn carrier_undecoded(&self, now: f64) -> f64 {
        self.open.as_ref().map_or(0.0, |t| {
            (now - t.last_decode.unwrap_or(t.start).max(t.start)).max(0.0)
        })
    }

    fn sample_signal(&mut self, now: f64) {
        let (Some(p), Some(f)) = (self.rx.power_dbfs, self.rx.floor_dbfs) else {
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

    /// `sdr_down` while the stream is down, `on_air` during a carrier, else `idle`.
    fn state(&self, sdr_up: bool) -> &'static str {
        if !sdr_up {
            "sdr_down"
        } else if self.open.is_some() {
            "on_air"
        } else {
            "idle"
        }
    }

    /// Compact per-channel snapshot for `status.channels` and `/api/v1/channels`.
    fn summary(&self, now: f64, sdr_up: bool) -> Value {
        json!({
            "name": self.name,
            "freq_hz": self.freq_hz,
            "offset_hz": self.offset_hz,
            "fine_correction_hz": round3(self.fine_correction_hz),
            "mode": self.mode.as_str(),
            "state": self.state(sdr_up),
            "carrier": self.rx.carrier,
            "floor_dbfs": self.rx.floor_dbfs,
            "power_dbfs": self.rx.power_dbfs,
            "cfo_hz": self.rx.cfo_hz,
            "decoder": { "enabled": self.decoder_enabled, "up": self.decoder_up },
            "last_heard": self.last_heard.map(rfc3339),
            "last_heard_ago_s": self.last_heard.map(|t| now - t),
            "transmissions": self.transmissions,
            "airtime_s": self.airtime_s,
            "groundtruth": self.gt.as_ref().map(|g| {
                let (matched, missing, unexpected) = g.counts();
                json!({ "up": g.up(), "matched": matched, "missing": missing, "unexpected": unexpected })
            }),
        })
    }
}

impl Monitor {
    #[must_use]
    pub fn new(cfg: &Config, now: f64) -> Self {
        let labels = Labels {
            station: cfg.station.name.clone(),
            channel: None,
            site: cfg.station.site.clone(),
            mode: stream_mode(cfg),
        };
        let channels: Vec<Channel> = (0..cfg.channels.len())
            .map(|i| {
                let mut c = Channel::new(cfg, i, &labels);
                c.gt = cfg
                    .channel_groundtruth(i)
                    .map(|g| Correlator::new(c.labels.clone(), g));
                c
            })
            .collect();
        Self {
            labels,
            channels,
            history_cap: cfg.web.history,
            history: VecDeque::new(),
            sdr: SdrStatus::default(),
            started: now,
            log: EventLog::new(cfg.web.query_history),
            ppm: cfg.sdr.ppm,
            ppm_fine: cfg.sdr.ppm_fine,
            adc: AdcTotals::default(),
        }
    }

    /// The receiver's sample and clip counts for the stream that started at
    /// `stream_t0` (both cumulative within that stream). A new `stream_t0` means
    /// the receiver restarted: the previous stream's last counts are carried into
    /// the lifetime totals, so `rfwatch_adc_*_total` never go backwards.
    pub fn set_adc_counts(&mut self, stream_t0: f64, samples: u64, clipped: u64) {
        if self
            .adc
            .stream
            .is_some_and(|t| t.to_bits() != stream_t0.to_bits())
        {
            self.adc.base_samples += self.sdr.samples;
            self.adc.base_clipped += self.sdr.clipped;
        }
        self.adc.stream = Some(stream_t0);
        self.sdr.samples = samples;
        self.sdr.clipped = clipped;
    }

    /// Lifetime `(samples, clipped components)`: see [`AdcTotals`].
    fn adc_totals(&self) -> (u64, u64) {
        (
            self.adc.base_samples + self.sdr.samples,
            self.adc.base_clipped + self.sdr.clipped,
        )
    }

    /// Record channel `ch`'s events in the query history and last-heard list, and
    /// show them to that channel's correlator.
    fn logged(&mut self, ch: usize, out: Vec<Event>) -> Vec<Event> {
        for e in &out {
            self.log.record(e);
            if matches!(e.event.as_str(), "rf_end" | "call") {
                self.history.push_front(e.clone());
                self.history.truncate(self.history_cap);
            }
            if let Some(gt) = self.channels.get_mut(ch).and_then(|c| c.gt.as_mut()) {
                gt.observe(e);
            }
        }
        out
    }

    /// A message from channel `ch`'s ground-truth stream client.
    pub fn on_groundtruth(&mut self, ch: usize, msg: GtMsg, now: f64) {
        if let Some(gt) = self.channels.get_mut(ch).and_then(|c| c.gt.as_mut()) {
            gt.on_msg(msg, now);
        }
    }

    /// Resolve a `?channel=` value: absent = the first channel; `*` = all (only
    /// where `allow_all`); anything else must be a configured name.
    pub fn resolve_channel(
        &self,
        raw: Option<&str>,
        allow_all: bool,
    ) -> Result<ChannelSel, BadParam> {
        match raw {
            None => Ok(ChannelSel::One(0)),
            Some("*") if allow_all => Ok(ChannelSel::All),
            Some("*") => Err(BadParam(
                "channel=* is only accepted by /api/v1/heard, /api/v1/history and /api/v1/events"
                    .into(),
            )),
            Some(name) => self
                .channels
                .iter()
                .position(|c| c.name == name)
                .map(ChannelSel::One)
                .ok_or_else(|| {
                    BadParam(format!(
                        "unknown channel '{name}' (channels: {})",
                        self.channel_names().join(", ")
                    ))
                }),
        }
    }

    /// Configured channel names, in config order.
    #[must_use]
    pub fn channel_names(&self) -> Vec<&str> {
        self.channels.iter().map(|c| c.name.as_str()).collect()
    }

    /// Name of channel `ch` (`None` = out of range).
    #[must_use]
    pub fn channel_name(&self, ch: usize) -> Option<&str> {
        self.channels.get(ch).map(|c| c.name.as_str())
    }

    /// `true` if event `e` belongs to `sel`. Events without a channel (stream
    /// events such as `sdr_up`) belong to every selection.
    #[must_use]
    pub fn selects(&self, sel: ChannelSel, e: &Event) -> bool {
        match (sel, e.channel.as_deref()) {
            (ChannelSel::All, _) | (_, None) => true,
            (ChannelSel::One(i), Some(name)) => self.channel_name(i) == Some(name),
        }
    }

    /// `/api/v1/channels`: every channel's summary, in config order.
    #[must_use]
    pub fn channels(&self, now: f64) -> Value {
        json!({
            "station": self.labels.station,
            "default": self.channels[0].name,
            "now": rfc3339(now),
            "channels": self.channels.iter().map(|c| c.summary(now, self.sdr.up)).collect::<Vec<_>>(),
        })
    }

    /// Channel `ch`'s receiver stats (power, floor, carrier, CFO). The first
    /// channel's also fill the single-channel fields of [`SdrStatus`].
    pub fn apply_rx_stats(&mut self, ch: usize, s: &RxStats) {
        let Some(c) = self.channels.get_mut(ch) else {
            return;
        };
        c.rx = ChannelRx {
            floor_dbfs: s.floor_dbfs,
            power_dbfs: Some(s.power_dbfs),
            carrier: s.carrier,
            cfo_hz: s.cfo_hz,
        };
        if ch == 0 {
            self.sdr.floor_dbfs = s.floor_dbfs;
            self.sdr.power_dbfs = Some(s.power_dbfs);
            self.sdr.carrier = s.carrier;
            self.sdr.cfo_hz = s.cfo_hz;
        }
    }

    /// Record channel power and floor for the sparkline (at most once per second).
    pub fn sample_signal(&mut self, now: f64) {
        for c in &mut self.channels {
            c.sample_signal(now);
        }
    }

    /// Sparkline history of channel `ch` as `[[unix_s, power_dbfs, floor_dbfs], ...]`, oldest first.
    #[must_use]
    pub fn signal_history(&self, ch: usize) -> Value {
        let Some(c) = self.channels.get(ch) else {
            return Value::Array(Vec::new());
        };
        Value::Array(c.signal.iter().map(|(t, p, f)| json!([t, p, f])).collect())
    }

    /// Stream labels (no `channel`).
    #[must_use]
    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    fn ev(&self, name: &str, t: f64) -> Event {
        Event::new(&self.labels, name, t)
    }

    /// A receiver event of channel `ch`; `t0` maps stream seconds to Unix time.
    pub fn on_rx(&mut self, ch: usize, e: RxEvent, t0: f64, now: f64) -> Vec<Event> {
        let Some(c) = self.channels.get_mut(ch) else {
            return Vec::new();
        };
        let out = c.on_rx(e, t0, now);
        self.logged(ch, out)
    }

    /// A decoded call from channel `ch`'s DSD-neo.
    pub fn on_decoded(&mut self, ch: usize, d: Decoded, now: f64) -> Vec<Event> {
        let Some(c) = self.channels.get_mut(ch) else {
            return Vec::new();
        };
        let out = c.decoded_events(d, now);
        self.logged(ch, out)
    }

    /// Channel `ch`'s decoder came up (`None`) or went down (`Some(reason)`).
    pub fn set_decoder(&mut self, ch: usize, down: Option<String>) {
        if let Some(c) = self.channels.get_mut(ch) {
            c.decoder_up = down.is_none();
            c.decoder_message = down;
        }
    }

    /// Periodic work: decode timeouts and ID overdue transitions.
    pub fn tick(&mut self, now: f64) -> Vec<Event> {
        let mut out = Vec::new();
        let sdr_since = self
            .sdr
            .up
            .then_some(self.sdr.since.unwrap_or(self.started));
        for ch in 0..self.channels.len() {
            let mut evs = self.channels[ch].tick(now);
            if let Some(gt) = &mut self.channels[ch].gt {
                evs.extend(gt.tick(now, sdr_since));
            }
            out.extend(self.logged(ch, evs));
        }
        out
    }

    /// Heartbeat with health counters (logged every 10 minutes, like dstar-rf's `stats`).
    /// Stream fields at the top level; per-channel ones under `channels` (keyed by
    /// name). A single-channel monitor also keeps `decoder_up`, `floor_dbfs` and
    /// `transmissions` at the top level, as before.
    #[must_use]
    pub fn stats_event(&self, now: f64) -> Event {
        let clip = if self.sdr.samples > 0 {
            self.sdr.clipped as f64 / (2 * self.sdr.samples) as f64
        } else {
            0.0
        };
        let mut e = self
            .ev("stats", now)
            .with("sdr_up", self.sdr.up)
            .with("samples", self.sdr.samples)
            .with("clip_ppm", clip * 1e6)
            .with("stream_lag_s", self.sdr.stream_lag_s);
        if let [c] = self.channels.as_slice() {
            e = e
                .with("decoder_up", c.decoder_up)
                .with("floor_dbfs", c.rx.floor_dbfs)
                .with("transmissions", c.transmissions.values().sum::<u64>());
        }
        let round1 = |v: Option<f32>| v.map(|x| (f64::from(x) * 10.0).round() / 10.0);
        let per: serde_json::Map<String, Value> = self
            .channels
            .iter()
            .map(|c| {
                (
                    c.name.clone(),
                    json!({
                        "decoder_up": c.decoder_up,
                        "floor_dbfs": round1(c.rx.floor_dbfs),
                        "transmissions": c.transmissions.values().sum::<u64>(),
                    }),
                )
            })
            .collect();
        e.fields.insert("channels".into(), Value::Object(per));
        e
    }

    /// Event labels of channel `ch` (tests build events with them).
    #[cfg(test)]
    #[must_use]
    pub fn labels_of(&self, ch: usize) -> Labels {
        self.channels[ch].labels.clone()
    }

    /// The event log's `stats` snapshot (decision 39): [`Monitor::stats_event`]
    /// plus `record = true`, the ADC `clipped` count, the frequency correction
    /// and per channel `power_dbfs`, `carrier`, `cfo_hz` and `airtime_s`. Only
    /// the event log gets these; stdout and OTLP keep the 10-minute `stats` as it
    /// was, so nothing new ships over a metered link.
    pub fn record_snapshot(&self, now: f64) -> Event {
        let mut e = self
            .stats_event(now)
            .with("record", true)
            .with("clipped", self.sdr.clipped)
            .with("ppm", i64::from(self.ppm))
            .with("ppm_fine", self.ppm_fine);
        let round1 = |v: Option<f32>| v.map(|x| (f64::from(x) * 10.0).round() / 10.0);
        if let Some(Value::Object(per)) = e.fields.get_mut("channels") {
            for c in &self.channels {
                if let Some(Value::Object(o)) = per.get_mut(&c.name) {
                    o.insert("power_dbfs".into(), json!(round1(c.rx.power_dbfs)));
                    o.insert("carrier".into(), json!(c.rx.carrier));
                    o.insert("cfo_hz".into(), json!(round1(c.rx.cfo_hz)));
                    o.insert(
                        "airtime_s".into(),
                        json!((c.airtime_s * 10.0).round() / 10.0),
                    );
                }
            }
        }
        e
    }

    /// Last-heard rows of `sel`, newest first.
    pub fn history(
        &self,
        sel: ChannelSel,
        offset: usize,
        limit: usize,
    ) -> impl Iterator<Item = &Event> {
        self.history
            .iter()
            .filter(move |e| self.selects(sel, e))
            .skip(offset)
            .take(limit)
    }

    #[must_use]
    pub fn history_len(&self, sel: ChannelSel) -> usize {
        self.history.iter().filter(|e| self.selects(sel, e)).count()
    }

    /// The first channel's ID estimates.
    #[cfg(test)]
    #[must_use]
    pub fn estimates(&self, now: f64) -> BTreeMap<&'static str, Estimate> {
        self.channels[0].estimates(now)
    }

    /// `/api/v1/history`: logged events matching `q`, oldest first.
    #[must_use]
    pub fn history_query(&self, q: &HistoryQuery, now: f64) -> Value {
        let mut v = self.log.query(q);
        v["now"] = json!(rfc3339(now));
        v
    }

    /// `/api/v1/rf`: CFO, level and SNR over channel `ch`'s last transmissions.
    #[must_use]
    pub fn rf_summary(&self, ch: usize, q: &RfQuery, now: f64) -> Value {
        let c = &self.channels[ch.min(self.channels.len() - 1)];
        let mut v = crate::query::rf_summary(&c.rf, q, c.freq_hz, self.ppm);
        v["ppm_fine"] = json!(self.ppm_fine);
        v["fine_correction_hz"] = json!(round3(c.fine_correction_hz));
        v["channel"] = json!(c.name);
        v["now"] = json!(rfc3339(now));
        v
    }

    /// `/api/v1/ids`: one small, stable object per ID kind (`cw`, `beacon`) of channel `ch`.
    #[must_use]
    pub fn ids(&self, ch: usize, now: f64) -> Value {
        let c = &self.channels[ch.min(self.channels.len() - 1)];
        let mut out = serde_json::Map::new();
        for kind in ID_KINDS {
            let enabled = match kind {
                "cw" => c.learners.contains_key("cw"), // created up front iff id.cw
                "inband" => c.inband != InbandId::Off,
                _ => c.beacon,
            };
            let est = c.learners.get(kind).map_or_else(
                || IdLearner::new(c.learner_cfg.clone()).estimate(now),
                |l| l.estimate(now),
            );
            let configured = (c.learner_cfg.expected_interval_s > 0.0)
                .then_some(c.learner_cfg.expected_interval_s);
            let mut v = json!({
                "enabled": enabled,
                "count": c.ids.get(kind).copied().unwrap_or(0),
                "last": est.last_id.map(rfc3339),
                "last_ago_s": est.last_id.map(|t| now - t),
                "period_s": est.period_s,
                "learned_period_s": est.learned_period_s,
                "configured_period_s": configured,
                "id_mode": est.mode,
                "pattern": est.pattern,
                "after_traffic_s": est.after_traffic_s,
                "hidden_gaps": est.hidden_gaps,
                "confidence": est.confidence,
                "expected_next": est.expected_next.map(rfc3339),
                "expected_in_s": est.expected_next.map(|x| x - now),
                "tolerance_s": est.tolerance_s,
                "overdue": est.overdue,
                "late_s": est.late_s,
            });
            if kind == "inband" {
                v["inband_id"] = json!(c.inband.as_str());
                v["fields"] = json!(c.inband.fields());
                v["last_decode"] = c
                    .last_inband
                    .as_ref()
                    .map_or(Value::Null, |(t, field, value)| {
                        json!({ "ts": rfc3339(*t), "field": field, "value": value })
                    });
            }
            if kind == "cw" {
                v["last_decode"] =
                    c.last_cw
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
            "channel": c.name,
            "callsign": c.callsign,
            "now": rfc3339(now),
            "ids": out,
            "tx_since_id": c.idgap.as_ref().map_or_else(disabled_summary, |g| g.summary(now)),
        })
    }

    /// Snapshot for `/api/v1/status` and the SSE `status` message of the first
    /// channel (the single-channel shape), see [`Self::status_for`].
    #[cfg(test)]
    #[must_use]
    pub fn status(&self, now: f64) -> Value {
        self.status_for(0, now)
    }

    /// Channel `ch`'s snapshot: the single-channel shape for that channel (its
    /// `sdr.floor_dbfs`, `power_dbfs`, `carrier` and `cfo_hz`; the other `sdr`
    /// fields are the stream's), plus `channel` and a `channels` array with every
    /// channel's summary.
    #[must_use]
    pub fn status_for(&self, ch: usize, now: f64) -> Value {
        let c = &self.channels[ch.min(self.channels.len() - 1)];
        let mut sdr = serde_json::to_value(&self.sdr).unwrap_or(Value::Null);
        if let Value::Object(o) = &mut sdr {
            o.insert("floor_dbfs".into(), json!(c.rx.floor_dbfs));
            o.insert("power_dbfs".into(), json!(c.rx.power_dbfs));
            o.insert("carrier".into(), json!(c.rx.carrier));
            o.insert("cfo_hz".into(), json!(c.rx.cfo_hz));
            // Frequency correction in force (decision 33): whole ppm in the tuner,
            // the fine part in software, and that part's shift at this channel.
            o.insert("ppm".into(), json!(self.ppm));
            o.insert("ppm_fine".into(), json!(self.ppm_fine));
            o.insert(
                "fine_correction_hz".into(),
                json!(round3(c.fine_correction_hz)),
            );
        }
        let on_air = c.open.as_ref().map(|t| {
            json!({
                "start": rfc3339(t.start),
                "dur": now - t.start,
                "rssi_dbfs": t.rssi,
                "decoded": t.decoded.as_ref().map(|d| decoded_json(c.mode, d)),
                // Decision 42: when the carrier last decoded (null: nothing yet).
                "last_decode": t.last_decode.map(rfc3339),
                "undecoded_s": c.carrier_undecoded(now),
                "cw": t.cw.as_ref().map(|c| &c.0),
            })
        });
        let ids: BTreeMap<_, _> = c
            .estimates(now)
            .into_iter()
            .map(|(k, e)| {
                (
                    k,
                    json!({
                        "mode": e.mode,
                        "pattern": e.pattern,
                        "after_traffic_s": e.after_traffic_s,
                        "hidden_gaps": e.hidden_gaps,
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
                        "count": c.ids.get(k).copied().unwrap_or(0),
                    }),
                )
            })
            .collect();
        json!({
            "station": self.labels.station,
            "channel": c.name,
            "site": self.labels.site,
            "mode": c.labels.mode,
            "freq_hz": c.freq_hz,
            "callsign": c.callsign,
            "now": rfc3339(now),
            "uptime_s": now - self.started,
            "sdr": sdr,
            "decoder": { "enabled": c.decoder_enabled, "up": c.decoder_up, "message": c.decoder_message },
            "on_air": on_air,
            "last_heard": c.last_heard.map(rfc3339),
            "last_heard_ago_s": c.last_heard.map(|t| now - t),
            "ids": ids,
            "transmissions": c.transmissions,
            "airtime_s": c.airtime_s,
            "cw_unmatched": c.cw_unmatched,
            "groundtruth": c.gt.as_ref().map(|g| g.status(now)),
            "channels": self.channels.iter().map(|c| c.summary(now, self.sdr.up)).collect::<Vec<_>>(),
        })
    }

    /// Current metric values. Per-channel series, ground truth included, carry a
    /// `channel` label (docs/data-format.md); per-stream ones (`sdr_up`, clipping,
    /// lag, gain) don't.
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
                "rfwatch_stream_lag_seconds",
                "Wall time minus stream time; rises when samples are dropped",
                self.sdr.stream_lag_s,
            ),
        ];
        m.push(g(
            "rfwatch_sdr_ppm_correction",
            "Frequency correction in force, ppm: sdr.ppm (tuner) plus sdr.ppm_fine (software mixer)",
            f64::from(self.ppm) + self.ppm_fine,
        ));
        if let Some(db) = self.sdr.gain_db {
            m.push(g(
                "rfwatch_sdr_gain_db",
                "Tuner gain in use (nearest step the tuner supports; Soapy: driver-reported overall gain)",
                f64::from(db),
            ));
        }
        if self.sdr.samples > 0 {
            m.push(g(
                "rfwatch_adc_clip_ratio",
                "Share of ADC samples at the rails (overload)",
                self.sdr.clipped as f64 / (2 * self.sdr.samples) as f64,
            ));
        }
        // Counters for windowed clip ratios: rate(clipped) / (2 * rate(samples)).
        let (samples, clipped) = self.adc_totals();
        m.push(Metric {
            counter: true,
            ..g(
                "rfwatch_adc_samples",
                "Complex IQ samples received from the ADC",
                samples as f64,
            )
        });
        m.push(Metric {
            counter: true,
            ..g(
                "rfwatch_adc_clipped",
                "I and Q components received at the ADC rails (two per sample at most)",
                clipped as f64,
            )
        });
        for c in &self.channels {
            let lc = || vec![("channel", c.name.clone())];
            let cg = |name, help, value: f64| Metric {
                name,
                help,
                counter: false,
                labels: lc(),
                value,
            };
            m.push(Metric {
                labels: vec![
                    ("channel", c.name.clone()),
                    ("freq_hz", c.freq_hz.to_string()),
                    ("mode", c.mode.as_str().to_string()),
                ],
                ..g(
                    "rfwatch_channel_info",
                    "One series per configured channel (value 1)",
                    1.0,
                )
            });
            // Every channel: 1 where a DSD-neo child runs (digital mode, decoder on).
            // RFWatchDecoderDown joins on it instead of guessing from history.
            m.push(cg(
                "rfwatch_decoder_enabled",
                "1 when the channel runs a digital decoder (digital mode and decoder on)",
                b(c.decoder_enabled),
            ));
            // Only channels that run a decoder (docs/multichannel.md section 5), so an FM
            // channel next to a digital one never looks like a decoder that is down.
            if c.decoder_enabled {
                m.push(cg(
                    "rfwatch_decoder_up",
                    "1 while the digital decoder runs",
                    b(c.decoder_up),
                ));
            }
            m.push(cg(
                "rfwatch_carrier_active",
                "1 while a carrier is on the channel",
                b(c.rx.carrier),
            ));
            m.push(cg(
                "rfwatch_carrier_duration_seconds",
                "Seconds the current carrier has been on, 0 when idle",
                c.carrier_duration(now),
            ));
            // The stuck-carrier signal (decision 42, #64): on every channel, equal to the
            // duration where nothing decodes (FM, decoder off or down).
            m.push(cg(
                "rfwatch_carrier_undecoded_seconds",
                "Seconds the current carrier has been on since its last decode (or its start), 0 when idle",
                c.carrier_undecoded(now),
            ));
            m.push(Metric {
                counter: true,
                ..cg(
                    "rfwatch_airtime_seconds",
                    "Seconds of carrier heard",
                    c.airtime_s,
                )
            });
            if let Some(f) = c.rx.floor_dbfs {
                m.push(cg(
                    "rfwatch_noise_floor_dbfs",
                    "Channel noise floor",
                    f64::from(f),
                ));
            }
            if let Some(p) = c.rx.power_dbfs {
                m.push(cg(
                    "rfwatch_channel_power_dbfs",
                    "Channel power, last 10 ms",
                    f64::from(p),
                ));
            }
            if let Some(v) = c.rx.cfo_hz {
                m.push(cg(
                    "rfwatch_cfo_hz",
                    "Frequency offset of the current carrier",
                    f64::from(v),
                ));
            }
            if let Some(t) = c.last_heard {
                m.push(cg(
                    "rfwatch_last_heard_timestamp_seconds",
                    "Unix time of the last carrier",
                    t,
                ));
            }
            // Only where the detector is on (decision 37).
            if let Some(gap) = &c.idgap {
                m.push(cg(
                    "rfwatch_tx_since_id_seconds",
                    "Seconds from the last ID to the end of the latest transmission of the current communication (to now while a carrier of it is on the air), 0 when none is open",
                    gap.since_s(now),
                ));
                m.push(Metric {
                    counter: true,
                    ..cg(
                        "rfwatch_id_gap",
                        "Communications in which a transmission ended more than id.max_tx_without_id_s after the last ID",
                        gap.gaps() as f64,
                    )
                });
            }
            for kind in ["call", "carrier", "cw_id", "beacon"] {
                m.push(Metric {
                    name: "rfwatch_transmissions",
                    help: "Transmissions heard, by kind",
                    counter: true,
                    labels: vec![("channel", c.name.clone()), ("kind", kind.to_string())],
                    value: c.transmissions.get(kind).copied().unwrap_or(0) as f64,
                });
            }
            for (kind, e) in c.estimates(now) {
                let l = || vec![("channel", c.name.clone()), ("id_kind", kind.to_string())];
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
        }
        for c in &self.channels {
            let Some(gt) = &c.gt else { continue };
            let lc = || vec![("channel", c.name.clone())];
            m.push(Metric {
                labels: lc(),
                ..g(
                    "rfwatch_groundtruth_up",
                    "1 while the ground-truth stream is connected",
                    b(gt.up()),
                )
            });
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
                    labels: vec![("channel", c.name.clone()), ("result", result.to_string())],
                    value: n as f64,
                });
            }
            if let Some(o) = gt.clock_offset_s() {
                m.push(Metric {
                    labels: lc(),
                    ..g(
                        "rfwatch_groundtruth_clock_offset_seconds",
                        "Ground-truth server clock minus local clock, at the last heartbeat",
                        o,
                    )
                });
            }
        }
        m
    }

    /// Prometheus text exposition. Series of one metric are grouped under one
    /// `# HELP`/`# TYPE` header (several channels interleave them otherwise).
    #[must_use]
    pub fn prometheus(&self, now: f64) -> String {
        let mut out = String::new();
        let mut seen = std::collections::BTreeSet::new();
        let base = [
            ("station", self.labels.station.clone()),
            ("site", self.labels.site.clone()),
        ];
        let mut metrics = self.metrics(now);
        // Stable: keeps first-seen order of names and series order within a name.
        let mut order: Vec<&'static str> = Vec::new();
        for x in &metrics {
            if !order.contains(&x.name) {
                order.push(x.name);
            }
        }
        metrics.sort_by_key(|x| order.iter().position(|n| *n == x.name));
        for m in metrics {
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
            cur.rpt1 = d.rpt1.or(cur.rpt1.take());
            cur.rpt2 = d.rpt2.or(cur.rpt2.take());
            cur.alias = d.alias.or(cur.alias.take());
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
        "rpt1": d.rpt1,
        "rpt2": d.rpt2,
        "alias": d.alias,
    });
    v[src_key] = json!(d.src);
    v[dst_key] = json!(d.dst);
    v
}

/// Millihertz rounding for the correction fields (no `-0`).
fn round3(x: f64) -> f64 {
    (x * 1e3).round() / 1e3 + 0.0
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
                .contains("rfwatch_groundtruth_up{station=\"t\",site=\"home\",channel=\"t\"} 0")
        );
        m.on_groundtruth(0, GtMsg::Up, 1000.0);
        m.on_rx(0, start(10.0), 1000.0, 1010.0);
        // 7 s: a carrier, not a beacon.
        assert_eq!(
            names(&m.on_rx(0, end(10.0, 17.0), 1000.0, 1017.0)),
            ["rf_end"]
        );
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
            p.contains("rfwatch_groundtruth_up{station=\"t\",site=\"home\",channel=\"t\"} 1"),
            "{p}"
        );
        assert!(p.contains(
            "rfwatch_groundtruth_events_total{station=\"t\",site=\"home\",channel=\"t\",result=\"unexpected\"} 1"
        ));
        assert!(p.contains("result=\"missing\"} 0"));
        assert_eq!(m.status(1020.0)["groundtruth"]["unexpected"], 1);
    }

    #[test]
    fn carrier_with_decode_during_it() {
        let mut m = Monitor::new(&cfg("dmr", true), 0.0);
        assert_eq!(
            names(&m.on_rx(0, start(10.0), 1000.0, 1010.0)),
            ["rf_start"]
        );
        let d = Decoded {
            src_id: Some(3_192_577),
            dst_id: Some(9990),
            slot: Some(1),
            cc: Some(1),
            ..Decoded::default()
        };
        assert_eq!(m.on_decoded(0, d, 1011.0), Vec::<Event>::new());
        let out = m.on_rx(0, end(10.0, 14.0), 1000.0, 1014.0);
        assert_eq!(names(&out), ["rf_end"]);
        let f = &out[0].fields;
        assert_eq!(f["kind"], "call");
        assert_eq!(f["src_id"], 3_192_577);
        assert_eq!(f["dur"], 4.0);
        assert_eq!(f["snr_db"], 35.0);
        assert_eq!(m.history_len(ChannelSel::All), 1);
    }

    #[test]
    fn late_decode_is_merged_or_times_out() {
        let mut m = Monitor::new(&cfg("dstar", true), 0.0);
        m.on_rx(0, start(0.0), 0.0, 0.0);
        assert_eq!(
            m.on_rx(0, end(0.0, 3.0), 0.0, 3.0),
            Vec::<Event>::new(),
            "waits for the decoder"
        );
        let d = Decoded {
            src: Some("K1ORY /ID52".into()),
            dst: Some("CQCQCQ".into()),
            ..Decoded::default()
        };
        let out = m.on_decoded(0, d, 3.5);
        assert_eq!(out[0].fields["my"], "K1ORY /ID52");
        assert_eq!(out[0].fields["ur"], "CQCQCQ");

        m.on_rx(0, start(10.0), 0.0, 10.0);
        assert_eq!(m.on_rx(0, end(10.0, 11.0), 0.0, 11.0), Vec::<Event>::new());
        assert_eq!(m.tick(12.0), Vec::<Event>::new());
        let out = m.tick(11.0 + DECODE_WAIT_S);
        assert_eq!(out[0].fields["kind"], "carrier");
    }

    #[test]
    fn dmr_beacons_and_cw_ids_feed_learners() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        for i in 0..8 {
            let t = 600.0 * f64::from(i);
            m.on_rx(0, start(t), 0.0, t);
            let out = m.on_rx(0, end(t, t + 3.0), 0.0, t + 3.0);
            assert_eq!(out[0].fields["kind"], "beacon");
            m.on_rx(0, start(t + 100.0), 0.0, t + 100.0);
            let cw = m.on_rx(
                0,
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
            let out = m.on_rx(0, end(t + 100.0, t + 103.0), 0.0, t + 103.0);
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
            prom.contains(
                "rfwatch_id_overdue{station=\"t\",site=\"default\",channel=\"t\",id_kind=\"cw\"} 1"
            ),
            "{prom}"
        );
        assert!(prom.contains(
            "rfwatch_transmissions_total{station=\"t\",site=\"default\",channel=\"t\",kind=\"beacon\"} 8"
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
            0,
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
        let c = &m.channels[0];
        assert!(c.cw_matches("DE NZ0P") && c.cw_matches("NZ0P/R") && !c.cw_matches("NZ0PX"));
        // Plausible but unmatched CW on a carrier keeps kind cw_id, flagged cw_match=false.
        m.on_rx(0, start(10.0), 0.0, 10.0);
        m.on_rx(
            0,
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
        let out = m.on_rx(0, end(10.0, 12.6), 0.0, 12.6);
        assert_eq!(out[0].fields["kind"], "cw_id");
        assert_eq!(out[0].fields["cw_match"], false);
    }

    #[test]
    fn rejected_cw_is_neither_event_nor_kind() {
        // The real-RF DMR case: 33 s of voice, decoded as "E E" at 120 wpm.
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        m.on_rx(0, start(0.0), 0.0, 0.0);
        let out = m.on_rx(
            0,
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
        let out = m.on_rx(0, end(0.0, 33.2), 0.0, 33.2);
        assert_eq!(out[0].fields["kind"], "carrier");
        assert!(!out[0].fields.contains_key("cw_text"), "{:?}", out[0]);
        assert_eq!(m.status(34.0)["cw_unmatched"], 0);
    }

    #[test]
    fn signal_history_is_sampled_once_per_second() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        m.sample_signal(0.0); // no data yet
        m.apply_rx_stats(
            0,
            &RxStats {
                power_dbfs: -60.0,
                floor_dbfs: Some(-62.0),
                ..RxStats::default()
            },
        );
        for i in 0..1000 {
            m.sample_signal(f64::from(i) * 0.5);
        }
        let h = m.signal_history(0);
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
        m.on_rx(0, start(10.0), 0.0, 10.0);
        assert_eq!(gauge(&m, 70.0), 60.0);
        assert_eq!(gauge(&m, 200.0), 190.0);
        assert!(m.prometheus(200.0).contains(
            "rfwatch_carrier_duration_seconds{station=\"t\",site=\"default\",channel=\"t\"} 190"
        ));
        m.on_rx(0, end(10.0, 200.0), 0.0, 200.0);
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

    fn metric(m: &Monitor, name: &str, now: f64) -> f64 {
        m.metrics(now)
            .iter()
            .find(|x| x.name == name)
            .map(|x| x.value)
            .unwrap()
    }

    #[test]
    fn undecoded_gauge_restarts_at_each_decode_on_a_duplex_carrier() {
        // #64: a duplex DMR hotspot keyed for 5 min through a busy talkgroup is one carrier,
        // but each network call decodes, so it is not stuck.
        let u = "rfwatch_carrier_undecoded_seconds";
        let mut m = Monitor::new(&cfg("dmr", true), 0.0);
        assert_eq!(metric(&m, u, 5.0), 0.0);
        m.on_rx(0, start(10.0), 0.0, 10.0);
        assert_eq!(metric(&m, u, 40.0), 30.0);
        for k in 0..30 {
            m.on_decoded(0, Decoded::default(), 20.0 + 10.0 * f64::from(k));
        }
        // Last decode at 310 s.
        assert_eq!(metric(&m, u, 320.0), 10.0);
        assert_eq!(gauge(&m, 320.0), 310.0);
        assert!(m.prometheus(320.0).contains(
            "rfwatch_carrier_undecoded_seconds{station=\"t\",site=\"default\",channel=\"t\"} 10"
        ));
        // Traffic stops, the carrier stays up: undecoded time grows again from the last call.
        assert_eq!(metric(&m, u, 600.0), 290.0);
        m.on_rx(0, end(10.0, 600.0), 0.0, 600.0);
        assert_eq!(metric(&m, u, 601.0), 0.0);
        // Without a decoder the gauge is the carrier duration.
        let mut fm = Monitor::new(&cfg("fm", false), 0.0);
        fm.on_rx(0, start(10.0), 0.0, 10.0);
        assert_eq!(metric(&fm, u, 200.0), 190.0);
        assert_eq!(gauge(&fm, 200.0), 190.0);
    }

    #[test]
    fn ids_and_rf_shapes() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        let empty = m.ids(0, 1.0);
        assert_eq!(empty["ids"]["beacon"]["count"], 0);
        assert_eq!(empty["ids"]["beacon"]["enabled"], true);
        assert_eq!(empty["ids"]["cw"]["last_decode"], Value::Null);
        assert!(empty["ids"]["beacon"].get("last_decode").is_none());
        for i in 0..3 {
            let t = 600.0 * f64::from(i);
            m.on_rx(0, start(t), 0.0, t);
            m.on_rx(0, end(t, t + 3.0), 0.0, t + 3.0);
        }
        m.on_rx(0, start(1300.0), 0.0, 1300.0);
        m.on_rx(
            0,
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
        m.on_rx(0, end(1300.0, 1303.0), 0.0, 1303.0);
        let v = m.ids(0, 1310.0);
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
        // Beacons aren't IDs for id_gap (decision 37), so the second, ending 603 s
        // into the run, adds an id_gap, and the CW ID its id_gap_end.
        let all = m.history_query(
            &HistoryQuery {
                limit: 100,
                ..HistoryQuery::default()
            },
            1310.0,
        );
        assert_eq!(all["count"], 7);
        assert_eq!(all["rows"][1]["event"], "rf_end");
        assert_eq!(all["rows"][2]["event"], "id_gap");
        assert_eq!(all["rows"][4]["event"], "cw_id");
        assert_eq!(all["rows"][5]["event"], "id_gap_end");
        let rf = m.rf_summary(
            0,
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
            0,
            Decoded {
                src: Some("NZ0P".into()),
                ..Decoded::default()
            },
            5.0,
        );
        assert_eq!(names(&out), ["call"]);
        assert_eq!(out[0].fields["src"], "NZ0P");
        let upd = m.on_decoded(
            0,
            Decoded {
                src: Some("NZ0P".into()),
                update: true,
                ..Decoded::default()
            },
            6.0,
        );
        assert_eq!(upd, Vec::<Event>::new());
    }

    /// The test bed's night of 2026-12-19/20 (decision 37): seconds after this.
    const NIGHT_T0: f64 = 1_797_746_400.0; // 2026-12-20T06:00:00Z
    const OVERNIGHT: &str = include_str!("testdata/id-gap-overnight.txt");

    fn cfg_with(mode: &str, id: &str) -> Config {
        let text = format!(
            "[station]\nname = \"t\"\ncallsign = \"NZ0P\"\n[channel]\nfreq_hz = 438650000\nmode = \"{mode}\"\n\
             [decoder]\nenabled = true\n[id]\n{id}\n"
        );
        Config::from_parts(&text, &Map::new()).unwrap()
    }

    /// Replay one hotspot's night through the monitor as receiver and decoder
    /// events, ticking once a second; returns every event it emitted.
    fn replay_night(mon: &mut Monitor, channel: &str) -> Vec<Event> {
        replay(mon, OVERNIGHT, NIGHT_T0, channel)
    }

    /// The same for any fixture in that format, with its times after `t0`.
    fn replay(mon: &mut Monitor, fixture: &str, t0: f64, channel: &str) -> Vec<Event> {
        // (time, order within the line, action)
        enum Act {
            Start,
            Decode,
            End(f64),
            Cw(String),
            Call,
        }
        let mut acts: Vec<(f64, usize, Act)> = Vec::new();
        for line in fixture.lines().filter(|l| !l.starts_with('#')) {
            let col: Vec<&str> = line.split_whitespace().collect();
            if col[0] != channel {
                continue;
            }
            let num = |i: usize| col[i].parse::<f64>().unwrap();
            let seq = 3 * acts.len();
            match col[1] {
                "rf" => {
                    let (t_on, t_off) = (num(3), num(4));
                    acts.push((t_on, seq, Act::Start));
                    if col[2] == "call" {
                        acts.push(((t_on + 0.1).min(t_off), seq + 1, Act::Decode));
                    }
                    acts.push((t_off, seq + 2, Act::End(t_on)));
                }
                "cw" => acts.push((num(2), seq, Act::Cw(col[4..].join(" ")))),
                "call" => acts.push((num(2), seq, Act::Call)),
                other => panic!("bad fixture line {other}"),
            }
        }
        acts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let decode = || Decoded {
            src_id: Some(1),
            dst_id: Some(9),
            ..Decoded::default()
        };
        let mut out = Vec::new();
        let mut next_tick = 0.0;
        let last = acts.last().map_or(0.0, |a| a.0) + 1_500.0;
        for (t, _, act) in acts.into_iter().chain([(last, usize::MAX, Act::Call)]) {
            while next_tick <= t {
                out.extend(mon.tick(t0 + next_tick));
                next_tick += 1.0;
            }
            if t >= last {
                break;
            }
            let now = t0 + t;
            out.extend(match act {
                Act::Start => mon.on_rx(0, start(t), t0, now),
                Act::Decode | Act::Call => mon.on_decoded(0, decode(), now),
                Act::End(t_on) => mon.on_rx(0, end(t_on, t), t0, now),
                Act::Cw(text) => mon.on_rx(0, cw(t, &text), t0, now),
            });
        }
        out
    }

    fn gaps(out: &[Event], name: &str) -> Vec<Event> {
        out.iter().filter(|e| e.event == name).cloned().collect()
    }

    #[test]
    fn overnight_replay_reports_each_busy_run_once() {
        // ferro-2w (YSF): CW is its only ID. Five runs past 10 min, 41 transmissions over.
        let mut m = Monitor::new(&cfg_with("ysf", ""), NIGHT_T0);
        let out = replay_night(&mut m, "2w");
        let ids = out.iter().filter(|e| e.event == "cw_id").count();
        assert_eq!(ids, 34);
        let g = gaps(&out, "id_gap");
        let ts: Vec<&str> = g.iter().map(|e| e.ts.as_str()).collect();
        assert_eq!(
            ts,
            [
                "2026-12-20T06:32:50.373Z",
                "2026-12-20T06:56:07.293Z",
                // Decision 45: these two crossed the limit on the air (carriers
                // 6540.4-6578.0 s, 30 s in; 9963.3-10072.1 s, at the limit), not
                // at their ends 07:49:37.973 / 08:47:52.143.
                "2026-12-20T07:49:30.353Z",
                "2026-12-20T08:46:34.333Z",
                "2026-12-20T09:17:43.003Z",
            ]
        );
        let on_air: Vec<bool> = g.iter().map(|e| e.fields["on_air"] == true).collect();
        assert_eq!(on_air, [false, false, true, true, false]);
        let first = &g[0].fields;
        assert_eq!(first["since_id_s"], 604.5);
        assert_eq!(first["transmissions"], 14);
        assert_eq!(first["airtime_s"], 331.3);
        assert_eq!(first["run_start"], "2026-12-20T06:23:42.813Z");
        assert_eq!(first["clock_from"], "id");
        assert_eq!(first["last_id_kind"], "cw");
        assert_eq!(g[0].channel.as_deref(), Some("t"));
        let e = gaps(&out, "id_gap_end");
        assert_eq!(e.len(), 5);
        assert!(e.iter().all(|x| x.fields["reason"] == "id"));
        assert_eq!(e[0].ts, "2026-12-20T06:45:48.693Z");
        assert_eq!(e[0].fields["since_id_s"], 1382.8);
        assert_eq!(e[0].fields["max_since_id_s"], 1230.0);
        let over: u64 = e
            .iter()
            .map(|x| x.fields["over_limit_transmissions"].as_u64().unwrap())
            .sum();
        assert_eq!(over, 41);
        let now = NIGHT_T0 + 20_000.0;
        assert!(
            m.prometheus(now)
                .contains("rfwatch_id_gap_total{station=\"t\",site=\"default\",channel=\"t\"} 5")
        );
        // Every run closed by the end: the gauge is back to 0.
        assert!(m.prometheus(now).contains(
            "rfwatch_tx_since_id_seconds{station=\"t\",site=\"default\",channel=\"t\"} 0\n"
        ));
        let hist = m.history_query(
            &HistoryQuery::parse(
                &[("kind", "id_gap")]
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect(),
            )
            .unwrap(),
            now,
        );
        assert_eq!(hist["count"], 10, "kind=id_gap returns both edges");
        // export.otlp_events accepts them (decision 35).
        assert!(
            ["id_gap", "id_gap_end"]
                .iter()
                .all(|n| rfwatch_config::EVENT_NAMES.contains(n))
        );
        assert_eq!(hist["rows"][0]["event"], "id_gap");
        assert_eq!(hist["rows"][1]["event"], "id_gap_end");
    }

    /// `id_overdue` times of one ID kind.
    fn overdue_ts(out: &[Event], kind: &str) -> Vec<String> {
        out.iter()
            .filter(|e| e.event == "id_overdue" && e.fields["id_kind"] == kind)
            .map(|e| e.ts.clone())
            .collect()
    }

    /// Seconds from each `id_overdue` of one ID kind to its `id_ok` (`None`
    /// while still overdue at the end). Within one UTC day.
    fn overdue_spans(out: &[Event], kind: &str) -> Vec<Option<f64>> {
        let secs = |e: &Event| {
            let hms = &e.ts[11..e.ts.len() - 1];
            hms.split(':')
                .map(|x| x.parse::<f64>().unwrap())
                .fold(0.0, |acc, x| acc * 60.0 + x)
        };
        let ev: Vec<&Event> = out
            .iter()
            .filter(|e| e.fields.get("id_kind").is_some_and(|k| k == kind))
            .collect();
        ev.iter()
            .enumerate()
            .filter(|(_, e)| e.event == "id_overdue")
            .map(|(i, e)| {
                ev[i + 1..]
                    .iter()
                    .find(|o| o.event == "id_ok")
                    .map(|o| secs(o) - secs(e))
            })
            .collect()
    }

    #[test]
    fn overnight_replay_cw_overdue_only_on_genuine_long_gaps() {
        // Decision 38. Both hotspots ID every 600 s while idle, else ~150 s after
        // traffic. Before, with the rigs' `expected_interval_s = 600`, every gap
        // over 660 s went overdue: 5 per rig in the window. Now the ID is due
        // after traffic, and what is left is start-up (nothing learned yet), one
        // first-of-its-kind late ID on pi5, and the replay's last 1 500 s, where
        // the IDs really stop while the channel is idle. (Decision 41: each
        // rig's first start-up one, 2w 06:33:46 and pi5 06:25:54, fell due in
        // a run of calls and is gone: an ID is never judged missing with a
        // carrier on the air.)
        let cases = [
            (
                "2w",
                "ysf",
                "expected_interval_s = 600",
                vec!["06:56:49", "11:10:36"],
            ),
            ("2w", "ysf", "", vec!["11:10:36"]),
            (
                "pi5",
                "dmr",
                "expected_interval_s = 600",
                vec!["06:56:53", "07:55:38", "11:11:10"],
            ),
            ("pi5", "dmr", "", vec!["11:11:10"]),
        ];
        for (ch, mode, id, want) in cases {
            let mut m = Monitor::new(&cfg_with(mode, id), NIGHT_T0);
            let out = replay_night(&mut m, ch);
            let want: Vec<String> = want
                .iter()
                .map(|t| format!("2026-12-20T{t}.000Z"))
                .collect();
            assert_eq!(overdue_ts(&out, "cw"), want, "{ch} [{id}]");
            let ok = out
                .iter()
                .filter(|e| e.event == "id_ok" && e.fields["id_kind"] == "cw")
                .count();
            assert!(ok + 1 >= want.len() && ok <= want.len(), "{ch}: {ok} id_ok");
            let last = out
                .iter()
                .rfind(|e| e.event == "id_overdue" && e.fields["id_kind"] == "cw")
                .unwrap();
            assert_eq!(last.fields["pattern"], "deferred");
            // The API: pattern, after-traffic delay, learned ceiling ~600 s.
            let ids = m.ids(0, NIGHT_T0 + 18_000.0);
            let cw = &ids["ids"]["cw"];
            assert_eq!(cw["pattern"], "deferred", "{ch}");
            let after = cw["after_traffic_s"].as_f64().unwrap();
            assert!((after - 151.5).abs() < 2.0, "{ch}: {after}");
            let learned = cw["learned_period_s"].as_f64().unwrap();
            assert!((learned - 600.0).abs() < 1.0, "{ch}: {learned}");
            let status = m.status(NIGHT_T0 + 18_000.0);
            assert_eq!(status["ids"]["cw"]["pattern"], "deferred");
        }
    }

    /// ferro-pi5's event log of 2026-12-21 06:13-16:23 UTC (#61): seconds after this.
    const DAY_T0: f64 = 1_797_832_800.0; // 2026-12-21T06:00:00Z
    const BUSY_DAY: &str = include_str!("testdata/beacon-busy-day.txt");

    #[test]
    fn beacons_due_in_traffic_are_not_overdue() {
        // #61, decision 41. ferro-pi5's DMR beacon comes every 600 s; when it
        // falls due during a call, MMDVMHost sends it straight after the call,
        // RFWatch hears one carrier, and the next beacon is 600 s after that
        // carrier's end. Before, each such gap raised `id_overdue`: beacon
        // `id_overdue` overnight 2 (learned) and 4 (`expected_interval_s =
        // 600`, as on the rig), on the busy day 7 and 9 (the rig's live log
        // has the same 9, each within a second). Then (decision 41) 1, 1, 4
        // and 5, and since decision 43 (#71) 1, 1, 3 and 4. All of them were
        // idle at the deadline, with no ID begun by then:
        // - both: the replay's silent tail, where the beacons really stop
        //   (due 600 s after the last one, overdue one tolerance later);
        // - busy day: beacons that began past the deadline while idle (09:35,
        //   1.2 s past it after a CW ID: 7 s overdue; 07:33, 10 s past it
        //   during learning, configured only: 16 s), and one gap the walk
        //   doesn't explain (12:27, idle at the re-phased due time; on main
        //   before decision 41 it went overdue 10 min earlier, at 12:17).
        // Gone with decision 43: 08:34:11, a beacon that began 0.8 s before
        // the deadline and counted only once its carrier ended and the decode
        // wait was over, so `id_overdue` and `id_ok` 5 s apart (live
        // 08:34:10.3 / 08:34:15.3).
        let day = |t: &str| format!("2026-12-21T{t}.000Z");
        let tail = vec!["2026-12-20T11:17:03.000Z".to_string()];
        let cases = [
            (OVERNIGHT, NIGHT_T0, "", tail.clone(), vec![None], 3),
            (
                OVERNIGHT,
                NIGHT_T0,
                "expected_interval_s = 600",
                tail,
                vec![None],
                3,
            ),
            (
                BUSY_DAY,
                DAY_T0,
                "",
                ["09:35:10", "12:27:28", "16:30:17"].map(day).to_vec(),
                vec![Some(7.0), Some(381.0), None],
                4,
            ),
            (
                BUSY_DAY,
                DAY_T0,
                "expected_interval_s = 600",
                ["07:33:00", "09:35:10", "12:27:28", "16:30:17"]
                    .map(day)
                    .to_vec(),
                vec![Some(16.0), Some(7.0), Some(381.0), None],
                4,
            ),
        ];
        let mut got = Vec::new();
        let mut want_all = Vec::new();
        for (fixture, t0, id, want, spans, hidden) in cases {
            let mut m = Monitor::new(&cfg_with("dmr", id), t0);
            let out = replay(&mut m, fixture, t0, "pi5");
            // `hidden_gaps`: the long gaps the walk explains, in the API.
            let b = &m.ids(0, t0 + 40_000.0)["ids"]["beacon"];
            let s = &m.status(t0 + 40_000.0)["ids"]["beacon"];
            got.push((
                overdue_ts(&out, "beacon"),
                overdue_spans(&out, "beacon"),
                b["hidden_gaps"].clone(),
                s["hidden_gaps"].clone(),
            ));
            want_all.push((want, spans, json!(hidden), json!(hidden)));
        }
        assert_eq!(got, want_all);
    }

    #[test]
    fn a_beacon_that_begins_in_time_is_not_overdue_while_it_is_told_apart() {
        // Decision 43 (#71). Beacons every 600 s (the rig's config), the last
        // at 1 800 s: due 2 400, deadline 2 460. `extra` runs on the channel
        // around the deadline; returns the beacon `id_overdue` times.
        let run = |extra: &dyn Fn(&mut Monitor, u32) -> Vec<Event>| {
            let mut m = Monitor::new(&cfg_with("dmr", "expected_interval_s = 600"), 0.0);
            let mut out = Vec::new();
            let mut now = 0.0;
            for k in 0..4 {
                let s = 600.0 * f64::from(k);
                out.extend(m.on_rx(0, start(s), 0.0, s));
                out.extend(m.on_rx(0, end(s, s + 3.1), 0.0, s + 3.1));
                now = s + 10.0;
                out.extend(m.tick(now));
            }
            for sec in 2_411..=2_480 {
                now = f64::from(sec);
                out.extend(extra(&mut m, sec));
                out.extend(m.tick(now));
            }
            assert!(m.status(now)["ids"]["beacon"]["samples"].as_u64() >= Some(3));
            overdue_ts(&out, "beacon")
        };
        let at = |t: f64| vec![rfc3339(t)];
        // Idle: overdue on the first tick past the deadline, as ever.
        assert_eq!(run(&|_, _| Vec::new()), at(2_461.0));
        // A beacon that began 0.8 s before the deadline and counts only 2.5 s
        // after its end (2 464.8): never overdue (without the hold,
        // `id_overdue` at 2 461 and `id_ok` at 2 465).
        let beacon = |m: &mut Monitor, sec: u32| match sec {
            2_460 => m.on_rx(0, start(2_459.2), 0.0, 2_459.2),
            2_463 => m.on_rx(0, end(2_459.2, 2_462.3), 0.0, 2_462.3),
            _ => Vec::new(),
        };
        assert_eq!(run(&beacon), Vec::<String>::new());
        // Longer than a beacon can be: overdue once it outlasts one (5 s).
        let long = |m: &mut Monitor, sec: u32| match sec {
            2_460 => m.on_rx(0, start(2_459.2), 0.0, 2_459.2),
            2_470 => m.on_rx(0, end(2_459.2, 2_469.2), 0.0, 2_469.2),
            _ => Vec::new(),
        };
        assert_eq!(run(&long), at(2_465.0));
        // Decoded: a call, not a beacon, so it holds nothing.
        let call = |m: &mut Monitor, sec: u32| match sec {
            2_460 => {
                let mut o = m.on_rx(0, start(2_459.2), 0.0, 2_459.2);
                o.extend(m.on_decoded(0, Decoded::default(), 2_459.5));
                o
            }
            2_463 => m.on_rx(0, end(2_459.2, 2_462.3), 0.0, 2_462.3),
            _ => Vec::new(),
        };
        assert_eq!(run(&call), at(2_461.0));
        // Began after the deadline, idle at it: overdue, then ok once it counts.
        let late = |m: &mut Monitor, sec: u32| match sec {
            2_462 => m.on_rx(0, start(2_461.2), 0.0, 2_461.2),
            2_465 => m.on_rx(0, end(2_461.2, 2_464.3), 0.0, 2_464.3),
            _ => Vec::new(),
        };
        assert_eq!(run(&late), at(2_461.0));
    }

    #[test]
    fn overnight_replay_with_and_without_beacons_as_ids() {
        // ferro-pi5 (DMR). Beacons don't count (default): 5 gaps, the worst 1859 s
        // between CW IDs. The first run starts with the window (no ID seen yet) and
        // only an unmatched "NZ0" falls inside it.
        let mut m = Monitor::new(&cfg_with("dmr", ""), NIGHT_T0);
        let out = replay_night(&mut m, "pi5");
        assert_eq!(
            out.iter()
                .filter(|e| e.event == "rf_end" && e.fields["kind"] == "beacon")
                .count(),
            28
        );
        let g = gaps(&out, "id_gap");
        assert_eq!(g.len(), 5);
        assert_eq!(g[0].ts, "2026-12-20T06:12:22.935Z");
        assert_eq!(g[0].fields["clock_from"], "run_start");
        assert!(!g[0].fields.contains_key("last_id"), "no ID seen yet");
        assert_eq!(g[1].ts, "2026-12-20T06:25:06.675Z");
        assert_eq!(g[1].fields["since_id_s"], 613.4);
        let e = gaps(&out, "id_gap_end");
        let worst = e
            .iter()
            .map(|x| x.fields["since_id_s"].as_f64().unwrap())
            .fold(0.0, f64::max);
        assert!((worst - 1859.1).abs() < 1e-9, "{worst}");
        let over: u64 = e
            .iter()
            .map(|x| x.fields["over_limit_transmissions"].as_u64().unwrap())
            .sum();
        assert_eq!(over, 34);

        // Unmatched plausible CW counts too: the first run's "NZ0" resets the clock.
        let mut m = Monitor::new(&cfg_with("dmr", "id_gap_unmatched_cw = true"), NIGHT_T0);
        let g = gaps(&replay_night(&mut m, "pi5"), "id_gap");
        assert_eq!(g.len(), 4);
        assert_eq!(g[0].ts, "2026-12-20T06:25:06.675Z");

        // Beacons as IDs: only the two runs where even the beacon was 11+ min late,
        // 4 transmissions over (the vault note's count). Both crossed the limit on
        // the air, inside long carriers (2404.0-2602.0 s, 9788.2-10075.0 s), and
        // report then, not at those carriers' ends 06:43:21.995 / 08:47:55.025
        // (decision 45).
        let mut m = Monitor::new(&cfg_with("dmr", "id_gap_beacon = true"), NIGHT_T0);
        let out = replay_night(&mut m, "pi5");
        let g = gaps(&out, "id_gap");
        let ts: Vec<&str> = g.iter().map(|e| e.ts.as_str()).collect();
        assert_eq!(ts, ["2026-12-20T06:42:22.965Z", "2026-12-20T08:46:36.125Z"]);
        assert!(g.iter().all(|e| e.fields["on_air"] == true));
        let e = gaps(&out, "id_gap_end");
        assert_eq!(e[1].fields["id_kind"], "beacon");
        let over: u64 = e
            .iter()
            .map(|x| x.fields["over_limit_transmissions"].as_u64().unwrap())
            .sum();
        assert_eq!(over, 4);
        assert_eq!(
            m.ids(0, NIGHT_T0 + 20_000.0)["tx_since_id"]["id_kinds"],
            json!(["cw", "beacon"])
        );

        // Off: no events, no series.
        let mut m = Monitor::new(&cfg_with("dmr", "max_tx_without_id_s = 0"), NIGHT_T0);
        let out = replay_night(&mut m, "pi5");
        assert_eq!(gaps(&out, "id_gap"), Vec::<Event>::new());
        assert!(
            !m.prometheus(NIGHT_T0)
                .contains("rfwatch_tx_since_id_seconds")
        );
        assert_eq!(
            m.ids(0, NIGHT_T0)["tx_since_id"],
            json!({ "enabled": false })
        );
    }

    #[test]
    fn quiet_hours_with_periodic_ids_give_no_id_gap() {
        // Three hours: a CW ID every 10 min, a beacon every 10 min, a few short calls.
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        let mut out = Vec::new();
        for i in 0..18 {
            let t = 600.0 * f64::from(i);
            out.extend(m.on_rx(0, start(t), 0.0, t));
            out.extend(m.on_rx(0, cw(t, "NZ0P"), 0.0, t + 3.0));
            out.extend(m.on_rx(0, end(t, t + 3.5), 0.0, t + 3.5));
            out.extend(m.on_rx(0, start(t + 300.0), 0.0, t + 300.0));
            out.extend(m.on_rx(0, end(t + 300.0, t + 303.0), 0.0, t + 303.0)); // beacon
            for s in [60.0, 400.0, 560.0] {
                out.extend(m.on_rx(0, start(t + s), 0.0, t + s));
                out.extend(m.on_rx(0, end(t + s, t + s + 35.0), 0.0, t + s + 35.0));
                out.extend(m.tick(t + s + 36.0));
            }
        }
        assert!(gaps(&out, "id_gap").is_empty(), "{out:?}");
        assert_eq!(gaps(&out, "id_gap_end"), Vec::<Event>::new());

        // Latest call ended 595 s after the last ID: under the limit, the run still open.
        let v = m.ids(0, 10_800.0);
        let b = &v["tx_since_id"];
        assert_eq!(b["enabled"], true);
        assert_eq!(b["limit_s"], 600.0);
        assert_eq!(b["id_kinds"], json!(["cw"]));
        assert_eq!(b["since_id_s"], 595.0);
        assert_eq!(b["over_limit"], false);
        assert_eq!(b["gaps"], 0);
        assert_eq!(b["last_id"], rfc3339(10_200.0));
        assert_eq!(
            b["run"]["transmissions"], 4,
            "the beacon is a transmission too"
        );
        assert_eq!(b["run"]["clock_from"], "id");
        assert!(m.prometheus(10_800.0).contains(
            "rfwatch_tx_since_id_seconds{station=\"t\",site=\"default\",channel=\"t\"} 595\n"
        ));
        // 10 min of silence closes the run.
        m.tick(10_795.0 + 600.0);
        assert_eq!(m.ids(0, 11_400.0)["tx_since_id"]["run"], Value::Null);
        assert_eq!(m.ids(0, 11_400.0)["tx_since_id"]["since_id_s"], 0.0);
    }

    #[test]
    fn carrierless_call_and_tick_drive_the_id_gap() {
        let mut m = Monitor::new(&cfg("ysf", true), 0.0);
        m.on_rx(0, start(0.0), 0.0, 0.0);
        m.on_rx(0, cw(0.5, "NZ0P"), 0.0, 3.0);
        m.on_rx(0, end(0.0, 3.6), 0.0, 3.6);
        // Weak calls under the squelch, decoded but no carrier, for 11 minutes.
        let mut out = Vec::new();
        for i in 1..=11 {
            out.extend(m.on_decoded(0, Decoded::default(), 60.0 * f64::from(i)));
        }
        let g = gaps(&out, "id_gap");
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].ts, rfc3339(660.0));
        assert_eq!(g[0].fields["since_id_s"], 659.5);
        // No ID: the run goes idle 600 s after the last call.
        assert_eq!(m.tick(1259.0), Vec::<Event>::new());
        let end = m.tick(1260.0);
        assert_eq!(names(&end), ["id_gap_end"]);
        assert_eq!(end[0].fields["reason"], "idle");
        assert!(!end[0].fields.contains_key("id_kind"));
    }

    fn bed() -> Config {
        let text = "[station]\nname = \"ferro-bed\"\ncallsign = \"NZ0P\"\n[sdr]\ncenter_hz = 438_550_000\nsample_rate = 2_400_000\n\
                    [[channel]]\nname = \"ferro-pi5\"\nfreq_hz = 438_650_000\nmode = \"dmr\"\n\
                    [[channel]]\nname = \"ferro-2w\"\nfreq_hz = 438_750_000\nmode = \"ysf\"\ncallsign = \"N0CALL\"\n[channel.id]\nexpected_interval_s = 900\n";
        Config::from_parts(text, &Map::new()).unwrap()
    }

    fn cw(t: f64, text: &str) -> RxEvent {
        RxEvent::CwId {
            t_s: t,
            dur_s: 2.0,
            text: text.into(),
            wpm: 20.0,
            pitch_hz: 800.0,
        }
    }

    #[test]
    fn single_channel_events_carry_the_station_name() {
        let mut m = Monitor::new(&cfg("dmr", false), 0.0);
        let out = m.on_rx(0, start(1.0), 0.0, 1.0);
        assert_eq!(out[0].channel.as_deref(), Some("t"));
        let v: Value = serde_json::from_str(&out[0].json_line()).unwrap();
        assert_eq!(v["channel"], "t");
        assert_eq!(v["mode"], "dmr");
        let st: Value = serde_json::from_str(&m.stats_event(2.0).json_line()).unwrap();
        assert!(st.get("channel").is_none(), "stats is per stream");
        assert_eq!(
            st["transmissions"], 0,
            "single channel keeps the top-level fields"
        );
        assert_eq!(st["channels"]["t"]["transmissions"], 0);
        assert!(st.get("ppm").is_none(), "stdout stats keep their field set");
        let snap = m.record_snapshot(2.0);
        assert_eq!(snap.event, "stats");
        assert_eq!(snap.fields["record"], true);
        assert!(snap.fields["channels"]["t"]["carrier"].is_boolean());
        assert_eq!(snap.fields["channels"]["t"]["airtime_s"], 0.0);
        assert_eq!(snap.fields["channels"]["t"]["transmissions"], 0);
        assert_eq!(
            (&snap.fields["ppm"], &snap.fields["ppm_fine"]),
            (&json!(0), &json!(0.0))
        );
        assert_eq!(m.status(2.0)["channel"], "t");
        assert_eq!(m.status(2.0)["channels"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn channels_keep_their_own_carriers_decodes_and_ids() {
        let mut m = Monitor::new(&bed(), 0.0);
        // Both on air at once; a decode on ferro-2w must not land on ferro-pi5's carrier.
        assert_eq!(names(&m.on_rx(0, start(10.0), 0.0, 10.0)), ["rf_start"]);
        assert_eq!(names(&m.on_rx(1, start(10.5), 0.0, 10.5)), ["rf_start"]);
        let d = Decoded {
            src: Some("NZ0P".into()),
            ..Decoded::default()
        };
        assert_eq!(m.on_decoded(1, d, 11.0), Vec::<Event>::new());
        // ferro-pi5's 7 s carrier waits for its own decoder, ferro-2w's is a call at once.
        assert_eq!(m.on_rx(0, end(10.0, 17.0), 0.0, 14.0), Vec::<Event>::new());
        let out = m.on_rx(1, end(10.5, 14.0), 0.0, 14.0);
        assert_eq!(out[0].channel.as_deref(), Some("ferro-2w"));
        assert_eq!(out[0].mode, "ysf");
        assert_eq!(out[0].fields["kind"], "call");
        assert_eq!(out[0].fields["freq_hz"], 438_750_000);
        let out = m.tick(14.0 + DECODE_WAIT_S);
        assert_eq!(names(&out), ["rf_end"], "{out:?}");
        assert_eq!(out[0].channel.as_deref(), Some("ferro-pi5"));
        assert_eq!(out[0].fields["kind"], "carrier");
        assert_eq!(m.history_len(ChannelSel::All), 2);
        // Per-channel callsigns: NZ0P matches ferro-pi5 only, N0CALL ferro-2w only.
        assert_eq!(
            m.on_rx(0, cw(20.0, "NZ0P"), 0.0, 22.0)[0].fields["match"],
            true
        );
        assert_eq!(
            m.on_rx(1, cw(20.0, "NZ0P"), 0.0, 22.0)[0].fields["match"],
            false
        );
        let out = m.on_rx(1, cw(30.0, "N0CALL"), 0.0, 32.0);
        assert_eq!(
            (out[0].event.as_str(), out[0].channel.as_deref()),
            ("cw_id", Some("ferro-2w"))
        );
        assert_eq!(out[0].fields["match"], true);
        // Learners are per channel; ferro-2w has its own configured interval.
        let e0 = m.channels[0].estimates(40.0);
        let e1 = m.channels[1].estimates(40.0);
        assert_eq!(e0["cw"].last_id, Some(20.0));
        assert_eq!(e1["cw"].last_id, Some(30.0));
        assert_eq!(e1["cw"].period_s, Some(900.0));
        let late = m.tick(30.0 + 900.0 + 10_000.0);
        assert!(names(&late).contains(&"id_overdue"));
        assert!(
            late.iter()
                .filter(|e| e.event == "id_overdue")
                .any(|e| e.channel.as_deref() == Some("ferro-2w"))
        );
        // Stats: per-stream at the top, per-channel under `channels`.
        let st: Value = serde_json::from_str(&m.stats_event(50.0).json_line()).unwrap();
        assert!(st.get("transmissions").is_none() && st.get("channel").is_none());
        assert_eq!(st["mode"], "mixed");
        assert_eq!(st["channels"]["ferro-pi5"]["transmissions"], 1);
        assert_eq!(st["channels"]["ferro-2w"]["transmissions"], 1);
        let status = m.status(50.0);
        assert_eq!(status["channel"], "ferro-pi5");
        assert_eq!(status["channels"][1]["name"], "ferro-2w");
        assert_eq!(status["channels"][1]["offset_hz"], 200_000);
    }

    #[test]
    fn adc_counters_survive_receiver_restarts() {
        let mut m = Monitor::new(&cfg("dmr", true), 0.0);
        let p = m.prometheus(0.0);
        // Present from the start (rate() needs the 0), the ratio gauge only once samples arrive.
        assert!(
            p.contains("rfwatch_adc_samples_total{station=\"t\",site=\"default\"} 0"),
            "{p}"
        );
        assert!(p.contains("# TYPE rfwatch_adc_clipped_total counter"));
        assert!(!p.contains("rfwatch_adc_clip_ratio"));
        m.set_adc_counts(100.0, 1_000, 10);
        m.set_adc_counts(100.0, 3_000, 30);
        // The SDR reconnects: a new stream starts from zero.
        m.set_adc_counts(200.0, 500, 1);
        m.set_adc_counts(200.0, 1_000, 2);
        let p = m.prometheus(0.0);
        assert!(
            p.contains("rfwatch_adc_samples_total{station=\"t\",site=\"default\"} 4000"),
            "{p}"
        );
        assert!(
            p.contains("rfwatch_adc_clipped_total{station=\"t\",site=\"default\"} 32"),
            "{p}"
        );
        // The gauge keeps its meaning: since this stream started.
        assert!(
            p.contains("rfwatch_adc_clip_ratio{station=\"t\",site=\"default\"} 0.001"),
            "{p}"
        );
        let st: Value = serde_json::from_str(&m.stats_event(0.0).json_line()).unwrap();
        assert_eq!(st["samples"], 1_000);
    }

    #[test]
    fn per_channel_metrics_carry_a_channel_label() {
        let mut m = Monitor::new(&bed(), 0.0);
        m.sdr.samples = 1000;
        for ch in 0..2 {
            m.apply_rx_stats(
                ch,
                &RxStats {
                    power_dbfs: -60.0 - ch as f32,
                    floor_dbfs: Some(-70.0),
                    ..RxStats::default()
                },
            );
        }
        m.on_rx(1, cw(5.0, "N0CALL"), 0.0, 7.0);
        let p = m.prometheus(10.0);
        for line in [
            "rfwatch_sdr_up{station=\"ferro-bed\",site=\"default\"} 0",
            "rfwatch_adc_clip_ratio{station=\"ferro-bed\",site=\"default\"} 0",
            "rfwatch_channel_info{station=\"ferro-bed\",site=\"default\",channel=\"ferro-2w\",freq_hz=\"438750000\",mode=\"ysf\"} 1",
            "rfwatch_channel_power_dbfs{station=\"ferro-bed\",site=\"default\",channel=\"ferro-pi5\"} -60",
            "rfwatch_channel_power_dbfs{station=\"ferro-bed\",site=\"default\",channel=\"ferro-2w\"} -61",
            "rfwatch_decoder_up{station=\"ferro-bed\",site=\"default\",channel=\"ferro-pi5\"} 0",
            "rfwatch_decoder_up{station=\"ferro-bed\",site=\"default\",channel=\"ferro-2w\"} 0",
            "rfwatch_decoder_enabled{station=\"ferro-bed\",site=\"default\",channel=\"ferro-pi5\"} 1",
            "rfwatch_decoder_enabled{station=\"ferro-bed\",site=\"default\",channel=\"ferro-2w\"} 1",
            "rfwatch_adc_samples_total{station=\"ferro-bed\",site=\"default\"} 1000",
            "rfwatch_adc_clipped_total{station=\"ferro-bed\",site=\"default\"} 0",
            "rfwatch_transmissions_total{station=\"ferro-bed\",site=\"default\",channel=\"ferro-2w\",kind=\"cw_id\"} 0",
            "rfwatch_id_last_timestamp_seconds{station=\"ferro-bed\",site=\"default\",channel=\"ferro-2w\",id_kind=\"cw\"} 5",
            "rfwatch_airtime_seconds_total{station=\"ferro-bed\",site=\"default\",channel=\"ferro-pi5\"} 0",
        ] {
            assert!(p.contains(line), "missing {line}\n{p}");
        }
        // Each metric's series sit together under one HELP/TYPE header.
        let mut names_in_order: Vec<&str> = Vec::new();
        for l in p.lines().filter(|l| !l.starts_with('#')) {
            let n = l.split('{').next().unwrap();
            if names_in_order.last() != Some(&n) {
                assert!(!names_in_order.contains(&n), "{n} is split\n{p}");
                names_in_order.push(n);
            }
        }
        assert_eq!(
            p.matches("# TYPE rfwatch_channel_power_dbfs gauge").count(),
            1
        );
        // A channel without a decoder has no decoder_up series, and says so in
        // rfwatch_decoder_enabled (every channel has one).
        let fm = Monitor::new(&cfg("fm", true), 0.0);
        let fm_p = fm.prometheus(0.0);
        assert!(!fm_p.contains("rfwatch_decoder_up"));
        assert!(
            fm_p.contains(
                "rfwatch_decoder_enabled{station=\"t\",site=\"default\",channel=\"t\"} 0"
            )
        );
        let dmr = Monitor::new(&cfg("dmr", true), 0.0);
        let dmr_p = dmr.prometheus(0.0);
        assert!(
            dmr_p.contains("rfwatch_decoder_up{station=\"t\",site=\"default\",channel=\"t\"} 0")
        );
        assert!(
            dmr_p.contains(
                "rfwatch_decoder_enabled{station=\"t\",site=\"default\",channel=\"t\"} 1"
            )
        );
        // A digital mode with decoder.enabled = false: no decoder_up, enabled 0.
        let off = Monitor::new(&cfg("dmr", false), 0.0).prometheus(0.0);
        assert!(!off.contains("rfwatch_decoder_up"));
        assert!(
            off.contains("rfwatch_decoder_enabled{station=\"t\",site=\"default\",channel=\"t\"} 0")
        );
        // Stream metrics have no channel label.
        assert!(
            p.lines()
                .filter(|l| l.starts_with("rfwatch_sdr_up") || l.starts_with("rfwatch_stream_lag"))
                .all(|l| !l.contains("channel="))
        );
    }
    fn bed_gt() -> Config {
        let text = "[station]\nname = \"ferro-bed\"\nsite = \"home\"\n[sdr]\ncenter_hz = 438_550_000\nsample_rate = 2_400_000\n\
                    [decoder]\nenabled = false\n\
                    [[channel]]\nname = \"ferro-pi5\"\nfreq_hz = 438_650_000\nmode = \"dmr\"\n\
                    [channel.groundtruth]\nsource = \"ferrospot-sse\"\nurl = \"https://pi5.example\"\n\
                    [[channel]]\nname = \"ferro-2w\"\nfreq_hz = 438_750_000\nmode = \"ysf\"\n\
                    [channel.groundtruth]\nsource = \"ferrospot-sse\"\nurl = \"https://2w.example\"\ntolerance_ms = 2000\n\
                    [[channel]]\nname = \"m17-a\"\nfreq_hz = 438_700_000\nmode = \"m17\"\n";
        Config::from_parts(text, &Map::new()).unwrap()
    }

    const T0: f64 = 1_797_736_000.0;

    /// A FerroSpot network call `[T0 + start, T0 + start + dur]`, ended.
    fn fs_network_call(m: &mut Monitor, ch: usize, start: f64, dur: f64) {
        let data = json!({"action": "end", "call": {
            "mode": "YSF", "source": "network", "from": "W0CES", "to": "ALL",
            "started": rfc3339(T0 + start), "state": "end", "duration_s": dur }});
        let e = crate::groundtruth::ferrospot::tests::ev("call", &data.to_string());
        m.on_groundtruth(ch, GtMsg::Event(e), T0 + start + dur);
    }

    fn gt_world() -> Monitor {
        let mut m = Monitor::new(&bed_gt(), T0 - 1000.0);
        m.sdr.up = true;
        m.sdr.since = Some(T0 - 1000.0);
        m.on_groundtruth(0, GtMsg::Up, T0 - 100.0);
        m.on_groundtruth(1, GtMsg::Up, T0 - 100.0);
        m
    }

    fn run_ticks(m: &mut Monitor, from: f64, to: f64) -> Vec<Event> {
        let mut out = Vec::new();
        let mut t = from;
        while t <= to {
            out.extend(m.tick(T0 + t));
            t += 0.5;
        }
        out
    }

    #[test]
    fn groundtruth_is_judged_per_channel() {
        let m = gt_world();
        assert!(m.channels[2].gt.is_none(), "m17-a has no feed");
        assert_eq!(m.status_for(1, T0)["groundtruth"]["tolerance_s"], 2.0);
        assert!(m.status_for(2, T0)["groundtruth"].is_null());

        // ferro-2w's FerroSpot sends a call, and RFWatch hears it on ferro-2w: matched there only.
        let mut m = gt_world();
        m.on_rx(1, start(10.2), T0, T0 + 10.2);
        m.on_rx(1, end(10.2, 14.1), T0, T0 + 14.1);
        fs_network_call(&mut m, 1, 10.0, 4.0);
        let out = run_ticks(&mut m, 14.0, 30.0);
        assert!(out.iter().all(|e| !e.event.starts_with("gt_")), "{out:?}");
        assert_eq!(m.channels[1].gt.as_ref().unwrap().counts(), (1, 0, 0));
        assert_eq!(m.channels[0].gt.as_ref().unwrap().counts(), (0, 0, 0));

        // The same report, but the carrier is on ferro-pi5: ferro-2w's call is missing and
        // ferro-pi5's carrier is unexpected (its own FerroSpot reported nothing). With one
        // correlator for the first channel, the carrier would have "matched" ferro-2w's call.
        let mut m = gt_world();
        m.on_rx(0, start(10.2), T0, T0 + 10.2);
        m.on_rx(0, end(10.2, 17.0), T0, T0 + 17.0);
        fs_network_call(&mut m, 1, 10.0, 4.0);
        let out = run_ticks(&mut m, 14.0, 30.0);
        let gt: Vec<(&str, Option<&str>)> = out
            .iter()
            .filter(|e| e.event.starts_with("gt_"))
            .map(|e| (e.event.as_str(), e.channel.as_deref()))
            .collect();
        assert_eq!(
            gt,
            [
                ("gt_missing", Some("ferro-2w")),
                ("gt_unexpected", Some("ferro-pi5"))
            ]
        );
        // Both land in the history of their own channel.
        let q = |c: &str| HistoryQuery {
            kinds: vec!["gt_missing".into(), "gt_unexpected".into()],
            limit: 10,
            channel: Some(c.into()),
            ..HistoryQuery::default()
        };
        assert_eq!(
            m.history_query(&q("ferro-2w"), T0 + 31.0)["rows"][0]["event"],
            "gt_missing"
        );
        assert_eq!(
            m.history_query(&q("ferro-pi5"), T0 + 31.0)["rows"][0]["event"],
            "gt_unexpected"
        );
        assert_eq!(m.history_query(&q("m17-a"), T0 + 31.0)["count"], 0);
        // Metrics: one series set per channel with a feed, `channel` label as in decision 28.
        let p = m.prometheus(T0 + 31.0);
        for line in [
            "rfwatch_groundtruth_up{station=\"ferro-bed\",site=\"home\",channel=\"ferro-pi5\"} 1",
            "rfwatch_groundtruth_up{station=\"ferro-bed\",site=\"home\",channel=\"ferro-2w\"} 1",
            "rfwatch_groundtruth_events_total{station=\"ferro-bed\",site=\"home\",channel=\"ferro-2w\",result=\"missing\"} 1",
            "rfwatch_groundtruth_events_total{station=\"ferro-bed\",site=\"home\",channel=\"ferro-pi5\",result=\"unexpected\"} 1",
            "rfwatch_groundtruth_events_total{station=\"ferro-bed\",site=\"home\",channel=\"ferro-pi5\",result=\"missing\"} 0",
        ] {
            assert!(p.contains(line), "missing {line}\n{p}");
        }
        assert!(!p.contains("channel=\"m17-a\",result"), "{p}");
        assert_eq!(
            p.matches("# TYPE rfwatch_groundtruth_events_total counter")
                .count(),
            1
        );
        // Status: each channel's own correlator; the summary carries its counts.
        assert_eq!(m.status_for(1, T0 + 31.0)["groundtruth"]["missing"], 1);
        assert_eq!(m.status(T0 + 31.0)["groundtruth"]["unexpected"], 1);
        let ch = m.channels(T0 + 31.0);
        assert_eq!(ch["channels"][1]["groundtruth"]["missing"], 1);
        assert!(ch["channels"][2]["groundtruth"].is_null());
    }

    #[test]
    fn api_views_follow_the_selected_channel() {
        let mut m = Monitor::new(&bed(), 0.0);
        m.sdr.up = true;
        for ch in 0..2 {
            m.apply_rx_stats(
                ch,
                &RxStats {
                    power_dbfs: -50.0 - 10.0 * ch as f32,
                    floor_dbfs: Some(-70.0 - ch as f32),
                    ..RxStats::default()
                },
            );
        }
        m.sample_signal(1.0);
        m.on_rx(1, start(2.0), 0.0, 2.0);
        m.on_rx(0, start(3.0), 0.0, 3.0);
        m.on_rx(0, end(3.0, 4.0), 0.0, 4.0);
        m.tick(4.0 + DECODE_WAIT_S);
        m.on_rx(1, cw(5.0, "N0CALL"), 0.0, 7.0);

        assert_eq!(m.resolve_channel(None, false), Ok(ChannelSel::One(0)));
        assert_eq!(
            m.resolve_channel(Some("ferro-2w"), false),
            Ok(ChannelSel::One(1))
        );
        assert_eq!(m.resolve_channel(Some("*"), true), Ok(ChannelSel::All));
        assert!(
            m.resolve_channel(Some("*"), false)
                .unwrap_err()
                .0
                .contains("only accepted")
        );
        let e = m.resolve_channel(Some("FERRO-2W"), true).unwrap_err().0;
        assert_eq!(
            e,
            "unknown channel 'FERRO-2W' (channels: ferro-pi5, ferro-2w)"
        );

        let s1 = m.status_for(1, 8.0);
        assert_eq!(s1["channel"], "ferro-2w");
        assert_eq!(s1["freq_hz"], 438_750_000);
        assert_eq!(s1["mode"], "ysf");
        assert_eq!(s1["callsign"], "N0CALL");
        assert_eq!(s1["sdr"]["power_dbfs"], -60.0);
        assert_eq!(s1["sdr"]["floor_dbfs"], -71.0);
        assert!(s1["on_air"].is_object(), "ferro-2w is on air");
        assert_eq!(s1["ids"]["cw"]["count"], 1);
        let s0 = m.status(8.0);
        assert_eq!(s0["channel"], "ferro-pi5");
        assert_eq!(s0["sdr"]["power_dbfs"], -50.0);
        assert!(s0["on_air"].is_null());
        assert_eq!(s0["transmissions"]["beacon"], 1, "1 s undecoded DMR");
        assert_eq!(s0["sdr"]["up"], true, "stream fields are shared");

        assert_eq!(m.ids(1, 8.0)["channel"], "ferro-2w");
        assert_eq!(m.ids(1, 8.0)["ids"]["cw"]["count"], 1);
        assert_eq!(m.ids(0, 8.0)["ids"]["cw"]["count"], 0);
        let rf = |ch| {
            m.rf_summary(
                ch,
                &RfQuery {
                    n: 10,
                    kinds: vec![],
                },
                8.0,
            )
        };
        assert_eq!(
            (rf(0)["count"].clone(), rf(0)["channel"].clone()),
            (json!(1), json!("ferro-pi5"))
        );
        assert_eq!(rf(1)["count"], 0);
        assert_eq!(m.signal_history(1)[0][1], -60.0);
        assert_eq!(m.signal_history(0)[0][1], -50.0);
        assert_eq!(m.history_len(ChannelSel::One(0)), 1);
        assert_eq!(m.history_len(ChannelSel::One(1)), 0);
        assert_eq!(m.history_len(ChannelSel::All), 1);

        let c = m.channels(8.0);
        assert_eq!(c["default"], "ferro-pi5");
        let names: Vec<&str> = c["channels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["ferro-pi5", "ferro-2w"]);
        assert_eq!(c["channels"][0]["state"], "idle");
        assert_eq!(c["channels"][1]["state"], "on_air");
        assert_eq!(c["channels"][1]["mode"], "ysf");
        assert_eq!(c["channels"][1]["decoder"]["enabled"], true);
        m.sdr.up = false;
        assert_eq!(m.channels(9.0)["channels"][1]["state"], "sdr_down");
    }

    #[test]
    fn fine_ppm_reaches_status_rf_and_metrics() {
        let toml = "[sdr]\ncenter_hz = 438500000\nppm = 1\nppm_fine = -0.37\n\
                    [[channel]]\nname = \"a\"\nfreq_hz = 438650000\n\
                    [[channel]]\nname = \"b\"\nfreq_hz = 438750000\n";
        let cfg = Config::from_parts(toml, &Map::new()).unwrap();
        let m = Monitor::new(&cfg, 0.0);
        let st = m.status_for(1, 1.0);
        assert_eq!(st["sdr"]["ppm"], 1);
        assert_eq!(st["sdr"]["ppm_fine"], -0.37);
        // -(-0.37) × 438.75 MHz / 10⁶
        assert_eq!(st["sdr"]["fine_correction_hz"], 162.338);
        assert_eq!(st["channels"][0]["fine_correction_hz"], 162.301);
        let q = RfQuery {
            n: 20,
            kinds: Vec::new(),
        };
        let rf = m.rf_summary(0, &q, 1.0);
        assert_eq!((&rf["ppm"], &rf["ppm_fine"]), (&json!(1), &json!(-0.37)));
        assert_eq!(rf["fine_correction_hz"], 162.301);
        let g = m
            .metrics(1.0)
            .into_iter()
            .find(|x| x.name == "rfwatch_sdr_ppm_correction")
            .expect("correction gauge");
        assert!((g.value - 0.63).abs() < 1e-12 && g.labels.is_empty() && !g.counter);

        // Off: zeros, and the gauge is the whole-ppm value.
        let cfg = Config::from_parts(
            "[sdr]\ncenter_hz = 438500000\n[channel]\nfreq_hz = 438650000\n",
            &Map::new(),
        )
        .unwrap();
        let m = Monitor::new(&cfg, 0.0);
        let st = m.status(1.0);
        assert_eq!(st["sdr"]["ppm_fine"], 0.0);
        assert_eq!(st["sdr"]["fine_correction_hz"], 0.0);
        assert!(
            !st["sdr"]["fine_correction_hz"]
                .as_f64()
                .unwrap()
                .is_sign_negative()
        );
    }

    const WA0RC: &str = "[station]\nname = \"WA0RC-B\"\ncallsign = \"WA0RC\"\n[channel]\nfreq_hz = 442525000\nmode = \"dstar\"\n\
                         [decoder]\nenabled = true\n";

    fn wa0rc(id: &str) -> Monitor {
        let text = format!("{WA0RC}[id]\ncw = false\n{id}\n");
        Monitor::new(&Config::from_parts(&text, &Map::new()).unwrap(), 0.0)
    }

    /// A D-Star header as DSD-neo (with RFWatch's patch) reports it.
    fn dstar(my: &str, rpt1: &str, rpt2: &str) -> Decoded {
        Decoded {
            protocol: Some("DSTAR".into()),
            src: Some(my.into()),
            dst: Some("CQCQCQ".into()),
            rpt1: Some(rpt1.into()),
            rpt2: Some(rpt2.into()),
            ..Decoded::default()
        }
    }

    /// A 15-minute QSO through the repeater: 30 overs of 25 s, 5 s apart, each
    /// with its header; returns every event.
    fn qso(m: &mut Monitor, header: impl Fn(usize) -> Decoded) -> Vec<Event> {
        let mut out = Vec::new();
        for k in 0..30usize {
            let s = 100.0 + 30.0 * k as f64;
            out.extend(m.on_rx(0, start(s), 0.0, s));
            out.extend(m.on_decoded(0, header(k), s + 0.2));
            out.extend(m.on_rx(0, end(s, s + 25.0), 0.0, s + 25.0));
            out.extend(m.tick(s + 26.0));
        }
        out
    }

    #[test]
    fn dstar_rpt_header_naming_the_repeater_is_its_id() {
        let mut m = wa0rc("inband_id = \"dstar_rpt\"");
        let out = qso(&mut m, |k| {
            dstar(["K0ABC", "N0XYZ /ID51"][k % 2], "WA0RC  B", "WA0RC  G")
        });
        assert!(gaps(&out, "id_gap").is_empty(), "{:?}", names(&out));
        let ends = gaps(&out, "rf_end");
        assert_eq!(ends.len(), 30);
        assert!(ends.iter().all(|e| e.fields["kind"] == "call"
            && e.fields["rpt1"] == "WA0RC  B"
            && e.fields["rpt2"] == "WA0RC  G"
            && e.fields["inband_field"] == "rpt1"));
        let ids = m.ids(0, 1_000.0);
        let ib = &ids["ids"]["inband"];
        assert_eq!(ib["enabled"], true);
        assert_eq!(ib["count"], 30);
        assert_eq!(ib["pattern"], "per_transmission");
        assert_eq!(ib["overdue"], false);
        assert_eq!(ib["expected_next"], Value::Null);
        assert_eq!(ib["inband_id"], "dstar_rpt");
        assert_eq!(ib["last_decode"]["field"], "rpt1");
        assert_eq!(ib["last_decode"]["value"], "WA0RC  B");
        assert_eq!(ib["last_decode"]["ts"], rfc3339(100.0 + 30.0 * 29.0));
        let gap = &ids["tx_since_id"];
        assert_eq!(gap["enabled"], true);
        assert_eq!(gap["id_kinds"], json!(["inband"]));
        assert_eq!(gap["last_id_kind"], "inband");
        assert_eq!(
            gap["since_id_s"], 25.0,
            "each over counts from its own header"
        );
        assert_eq!(ids["ids"]["cw"]["enabled"], false);
        // The learner and the metrics know the kind; it is never overdue.
        assert!(
            m.prometheus(1_000.0)
                .contains("rfwatch_id_overdue{station=\"WA0RC-B\",site=\"default\",channel=\"WA0RC-B\",id_kind=\"inband\"} 0")
        );
        assert!(m.tick(90_000.0).iter().all(|e| e.event != "id_overdue"));
    }

    #[test]
    fn headers_without_the_station_rpt_leave_the_clock_running() {
        // Another repeater's callsign in RPT1/RPT2 (or a simplex station): no ID.
        let mut m = wa0rc("inband_id = \"dstar_rpt\"");
        let out = qso(&mut m, |_| dstar("K0ABC", "W0XYZ  B", "W0XYZ  G"));
        let g = gaps(&out, "id_gap");
        assert_eq!(g.len(), 1, "{:?}", names(&out));
        // Clocked from the first over (no ID since start-up); the first to end past 600 s.
        assert_eq!(g[0].fields["clock_from"], "run_start");
        assert_eq!(g[0].ts, rfc3339(100.0 + 30.0 * 20.0 + 25.0));
        assert!(
            gaps(&out, "rf_end")
                .iter()
                .all(|e| !e.fields.contains_key("inband_field"))
        );
        assert_eq!(m.ids(0, 1_000.0)["ids"]["inband"]["count"], 0);
        // The station's own header then ends the gap.
        let mut m2 = m;
        let s = 1_100.0;
        m2.on_rx(0, start(s), 0.0, s);
        // At the header's decode, while the carrier is still up (decision 45).
        let out = m2.on_decoded(0, dstar("KD0JWD", "WA0RC  B", "WA0RC  G"), s + 0.2);
        assert_eq!(names(&out), ["id_gap_end"]);
        assert_eq!(out[0].ts, rfc3339(s));
        assert_eq!(out[0].fields["reason"], "id");
        assert_eq!(out[0].fields["id_kind"], "inband");
        let out = m2.on_rx(0, end(s, s + 10.0), 0.0, s + 10.0);
        assert_eq!(names(&out), ["rf_end"]);
        assert_eq!(out[0].fields["inband_field"], "rpt1");
        assert_eq!(m2.ids(0, s + 11.0)["ids"]["inband"]["count"], 1);
    }

    #[test]
    fn inband_off_by_default_and_callsign_mode_reads_my() {
        // Off (the default): RPT naming the repeater changes nothing, and with CW
        // off nothing can reset the clock, so the detector is off too.
        let mut m = wa0rc("");
        let out = qso(&mut m, |_| dstar("K0ABC", "WA0RC  B", "WA0RC  G"));
        assert_eq!(gaps(&out, "id_gap").len(), 0);
        assert_eq!(
            gaps(&out, "rf_end")[0].fields["rpt1"],
            "WA0RC  B",
            "fields pass through"
        );
        let ids = m.ids(0, 1_000.0);
        assert_eq!(ids["ids"]["inband"]["enabled"], false);
        assert_eq!(ids["ids"]["inband"]["count"], 0);
        assert_eq!(ids["tx_since_id"]["enabled"], false);
        assert!(
            !m.status(1_000.0)["ids"]
                .as_object()
                .unwrap()
                .contains_key("inband")
        );
        // "callsign": the trustee's own MY counts, a user's doesn't; RPT1 too.
        let mut m = wa0rc("inband_id = \"callsign\"");
        let out = qso(&mut m, |k| {
            if k < 25 {
                dstar("K0ABC", "", "")
            } else {
                dstar("WA0RC  /ID51", "", "")
            }
        });
        let ends = gaps(&out, "rf_end");
        assert_eq!(ends[25].fields["inband_field"], "my");
        assert!(!ends[24].fields.contains_key("inband_field"));
        assert_eq!(
            gaps(&out, "id_gap").len(),
            1,
            "25 overs without an ID: 745 s"
        );
        assert_eq!(gaps(&out, "id_gap_end").len(), 1);
        assert_eq!(m.ids(0, 1_000.0)["ids"]["inband"]["count"], 5);
    }

    #[test]
    fn carrierless_dstar_call_with_the_rpt_is_an_id() {
        let mut m = wa0rc("inband_id = \"dstar_rpt\"");
        let out = m.on_decoded(0, dstar("K0ABC", "WA0RC  B", "WA0RC  G"), 50.0);
        assert_eq!(names(&out), ["call"]);
        assert_eq!(out[0].fields["inband_field"], "rpt1");
        assert_eq!(out[0].fields["my"], "K0ABC");
        assert_eq!(m.ids(0, 60.0)["tx_since_id"]["last_id_kind"], "inband");
    }

    #[test]
    fn one_long_carrier_reports_its_id_gap_while_on_the_air() {
        // #80 (decision 45): ferro-pi5, 2026-12-22. CW ID 12:08:59.6Z, one DMR
        // carrier 12:10:27.1-13:18:59.3Z (decoding all along), next ID 13:20:04.6Z.
        const T0: f64 = 1_797_941_280.0; // 2026-12-22T12:08:00Z
        let mut m = Monitor::new(&cfg_with("dmr", ""), T0);
        let mut out = Vec::new();
        let tick_to = |m: &mut Monitor, out: &mut Vec<Event>, from: u32, to: u32| {
            for s in from..=to {
                out.extend(m.tick(T0 + f64::from(s)));
            }
        };
        out.extend(m.on_rx(0, start(55.0), T0, T0 + 55.0));
        out.extend(m.on_rx(0, cw(59.6, "NZ0P"), T0, T0 + 62.0));
        out.extend(m.on_rx(0, end(55.0, 63.0), T0, T0 + 63.0));
        tick_to(&mut m, &mut out, 63, 147);
        out.extend(m.on_rx(0, start(147.1), T0, T0 + 147.1));
        let d = Decoded {
            src_id: Some(1),
            dst_id: Some(9),
            ..Decoded::default()
        };
        out.extend(m.on_decoded(0, d.clone(), T0 + 148.0));
        tick_to(&mut m, &mut out, 148, 659);
        assert_eq!(gaps(&out, "id_gap"), Vec::<Event>::new());
        tick_to(&mut m, &mut out, 660, 2_000);
        let g = gaps(&out, "id_gap");
        assert_eq!(g.len(), 1, "{:?}", names(&out));
        assert_eq!(
            g[0].ts,
            rfc3339(T0 + 659.6),
            "12:18:59.6Z, 10 min after the ID"
        );
        assert_eq!(g[0].fields["since_id_s"], 600.0);
        assert_eq!(g[0].fields["on_air"], true);
        assert_eq!(g[0].fields["tx_start"], rfc3339(T0 + 147.1));
        assert_eq!(g[0].fields["clock_from"], "id");
        // The gauge the alert reads runs while the carrier is up.
        let ids = m.ids(0, T0 + 2_000.0);
        assert_eq!(ids["tx_since_id"]["since_id_s"], 1_940.4);
        assert_eq!(ids["tx_since_id"]["over_limit"], true);
        assert_eq!(ids["tx_since_id"]["on_air"], true);
        assert!(
            m.prometheus(T0 + 2_000.0)
                .contains("rfwatch_id_gap_total{station=\"t\",site=\"default\",channel=\"t\"} 1\n")
        );
        let gauge = m
            .metrics(T0 + 2_000.0)
            .into_iter()
            .find(|x| x.name == "rfwatch_tx_since_id_seconds")
            .unwrap();
        assert!((gauge.value - 1_940.4).abs() < 1e-6);
        // More decodes, the carrier drops, the next ID: no second id_gap.
        out.extend(m.on_decoded(0, d, T0 + 3_000.0));
        tick_to(&mut m, &mut out, 2_001, 4_259);
        out.extend(m.on_rx(0, end(147.1, 4_259.3), T0, T0 + 4_259.3));
        tick_to(&mut m, &mut out, 4_260, 4_320);
        out.extend(m.on_rx(0, start(4_320.0), T0, T0 + 4_320.0));
        out.extend(m.on_rx(0, cw(4_324.6, "NZ0P"), T0, T0 + 4_327.0));
        out.extend(m.on_rx(0, end(4_320.0, 4_328.0), T0, T0 + 4_328.0));
        assert_eq!(gaps(&out, "id_gap").len(), 1);
        let e = gaps(&out, "id_gap_end");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].ts, rfc3339(T0 + 4_324.6));
        assert_eq!(e[0].fields["reason"], "id");
        assert_eq!(e[0].fields["since_id_s"], 4_265.0);
        assert_eq!(e[0].fields["max_since_id_s"], 4_199.7);
        assert_eq!(e[0].fields["transmissions"], 1);
        assert_eq!(m.ids(0, T0 + 4_330.0)["tx_since_id"]["since_id_s"], 0.0);
    }
}
