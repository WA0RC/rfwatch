//! The analysis itself: events in, one [`Report`] out. Pure and deterministic
//! (no clock, no I/O), so the same log always gives the same recommendations.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use rfwatch_learn::{IdLearner, IdPattern, LearnerConfig};
use serde::Serialize;
use serde_json::{Value, json};

use rfwatch_config::{InbandId, base_callsign};

use crate::idgap::{IdGap, IdGapConfig};
use crate::query::parse_time;
use crate::timefmt::rfc3339;

/// Days of coverage before recommendations count as well-founded (a full week
/// covers every weekday's traffic pattern).
pub const MIN_DAYS: f64 = 7.0;
/// ID gaps per mechanism before its timing is trusted.
pub const MIN_ID_GAPS: usize = 20;
/// Part 97.119(a): an ID at least every 10 minutes during a communication.
pub const ID_LIMIT_S: f64 = 600.0;
/// An undecoded carrier at most this long is "short" (beacon, CWID, kerchunk, courtesy tone).
pub const SHORT_CARRIER_S: f64 = 15.0;
/// A short carrier that starts within this of the previous transmission's end follows it.
pub const AFTER_ACTIVITY_S: f64 = 10.0;
/// Share of decoded transmissions naming the station that makes in-band ID "every transmission".
pub const INBAND_EVERY_SHARE: f64 = 0.9;

/// What `analyze` was told about the channels (from the config and the command line).
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Hours east of UTC for the hour-of-day and weekday profiles.
    pub utc_offset_h: i32,
    /// Per channel name: what the config in force says.
    pub channels: BTreeMap<String, ChannelSettings>,
    /// Defaults for a channel the config doesn't name.
    pub default_channel: ChannelSettings,
    /// Documented ID rules (`--rules`), e.g. from the station's maintainer.
    pub rules: Vec<IdRule>,
}

/// The config values the recommendations compare against.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChannelSettings {
    pub mode: String,
    pub callsign: String,
    pub cw: bool,
    pub beacon: bool,
    pub expected_interval_s: u32,
    pub grace_s: u32,
    pub max_tx_without_id_s: u32,
    pub id_gap_idle_s: u32,
    pub id_gap_beacon: bool,
    /// `id.inband_id` (decision 40).
    pub inband_id: InbandId,
    pub squelch_db: f32,
    pub min_samples: u32,
}

/// A documented ID behaviour (`--rules` file, `[[rule]]`): the hook for
/// station-provided timing such as gx1400/FerroSpot#400. Observed behaviour
/// is compared with it, and its period wins over a learned one.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IdRule {
    /// Channel name or `*`.
    #[serde(default = "star")]
    pub channel: String,
    /// `cw`, `inband` or `beacon`.
    pub mechanism: String,
    /// `fixed_interval`, `after_activity`, `deferred` or `per_transmission`.
    #[serde(default)]
    pub class: Option<String>,
    #[serde(default)]
    pub period_s: Option<f64>,
    #[serde(default)]
    pub after_traffic_s: Option<f64>,
    /// Where the rule comes from (free text, shown in the report).
    #[serde(default)]
    pub source: String,
}

fn star() -> String {
    "*".into()
}

/// p50/p90/p99/max of a series.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Dist {
    pub n: usize,
    pub min: Option<f64>,
    pub p50: Option<f64>,
    pub p90: Option<f64>,
    pub p99: Option<f64>,
    pub max: Option<f64>,
}

/// Rounded to 0.1, without `-0`.
fn r1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0 + 0.0
}

/// Nearest-rank percentile of a sorted, non-empty slice.
fn pct(sorted: &[f64], p: f64) -> f64 {
    let rank = (p * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

impl Dist {
    #[must_use]
    pub fn of(values: &[f64]) -> Self {
        let mut s: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
        s.sort_by(f64::total_cmp);
        if s.is_empty() {
            return Self {
                n: 0,
                min: None,
                p50: None,
                p90: None,
                p99: None,
                max: None,
            };
        }
        Self {
            n: s.len(),
            min: Some(r1(s[0])),
            p50: Some(r1(pct(&s, 0.5))),
            p90: Some(r1(pct(&s, 0.9))),
            p99: Some(r1(pct(&s, 0.99))),
            max: Some(r1(s[s.len() - 1])),
        }
    }
}

/// One transmission (`rf_end`) or carrier-less decode (`call`).
#[derive(Debug, Clone)]
struct Tx {
    start: f64,
    end: f64,
    kind: String,
    snr: Option<f64>,
    floor: Option<f64>,
    cfo: Option<f64>,
    /// Identity fields of a decoded header: (field, value).
    ids: Vec<(String, String)>,
    decoded: bool,
}

#[derive(Debug, Clone)]
struct Cw {
    t: f64,
    text: String,
    matched: bool,
    wpm: Option<f64>,
    pitch: Option<f64>,
}

/// One record `stats` snapshot, for one channel.
#[derive(Debug, Clone, Default)]
struct Snap {
    t: f64,
    record: bool,
    sdr_up: Option<bool>,
    decoder_up: Option<bool>,
    floor: Option<f64>,
    samples: Option<f64>,
    clipped: Option<f64>,
    clip_ppm: Option<f64>,
    lag: Option<f64>,
    ppm: Option<f64>,
    ppm_fine: Option<f64>,
}

#[derive(Debug, Default)]
struct ChannelData {
    mode: Option<String>,
    station: Option<String>,
    tx: Vec<Tx>,
    cw: Vec<Cw>,
    snaps: Vec<Snap>,
    id_gap_events: usize,
    gt_missing: usize,
    gt_unexpected: usize,
    first: Option<f64>,
    last: Option<f64>,
}

/// Identity fields a decoder may fill (D-Star header, YSF/M17 source and
/// destination, DMR talker alias). `rpt1`/`rpt2` come from a decoder with
/// RFWatch's DSD-neo patch (decision 40). Only the transmitting side's fields
/// ([`InbandId::Callsign`]) can identify the station; a destination naming it
/// is someone calling it.
const ID_FIELDS: &[&str] = &["rpt1", "rpt2", "my", "ur", "src", "dst", "alias"];

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

fn ts_of(v: &Value) -> Option<f64> {
    v.get("ts").and_then(Value::as_str).and_then(parse_time)
}

/// Sort events into channels. Stream `stats` go to every channel they list.
fn collect(events: &[Value]) -> BTreeMap<String, ChannelData> {
    let mut chans: BTreeMap<String, ChannelData> = BTreeMap::new();
    for v in events {
        let Some(t) = ts_of(v) else { continue };
        let name = v.get("event").and_then(Value::as_str).unwrap_or("");
        if name == "stats" {
            add_snapshot(&mut chans, v, t);
            continue;
        }
        let Some(ch) = v.get("channel").and_then(Value::as_str) else {
            continue;
        };
        let c = chans.entry(ch.to_string()).or_default();
        c.first = Some(c.first.map_or(t, |f: f64| f.min(t)));
        c.last = Some(c.last.map_or(t, |l: f64| l.max(t)));
        if c.mode.is_none() {
            c.mode = v.get("mode").and_then(Value::as_str).map(String::from);
            c.station = v.get("station").and_then(Value::as_str).map(String::from);
        }
        match name {
            "rf_end" | "call" => {
                let dur = num(v, "dur").unwrap_or(0.0);
                let start = v
                    .get("start")
                    .and_then(Value::as_str)
                    .and_then(parse_time)
                    .unwrap_or(t - dur);
                let kind = if name == "call" {
                    "call".to_string()
                } else {
                    v.get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("carrier")
                        .to_string()
                };
                let ids: Vec<(String, String)> = ID_FIELDS
                    .iter()
                    .filter_map(|k| {
                        v.get(*k)
                            .and_then(Value::as_str)
                            .map(|s| ((*k).to_string(), s.to_string()))
                    })
                    .collect();
                let decoded =
                    !ids.is_empty() || v.get("src_id").is_some() || v.get("dst_id").is_some();
                c.tx.push(Tx {
                    start,
                    end: if name == "call" { t.max(start) } else { t },
                    kind,
                    snr: num(v, "snr_db"),
                    floor: num(v, "floor_dbfs"),
                    cfo: num(v, "cfo_hz"),
                    ids,
                    decoded,
                });
            }
            "cw_id" => c.cw.push(Cw {
                t,
                text: v
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                matched: v.get("match").and_then(Value::as_bool).unwrap_or(false),
                wpm: num(v, "wpm"),
                pitch: num(v, "pitch_hz"),
            }),
            "id_gap" => c.id_gap_events += 1,
            "gt_missing" => c.gt_missing += 1,
            "gt_unexpected" => c.gt_unexpected += 1,
            _ => {}
        }
    }
    for c in chans.values_mut() {
        c.tx.sort_by(|a, b| a.end.total_cmp(&b.end));
        c.cw.sort_by(|a, b| a.t.total_cmp(&b.t));
        c.snaps.sort_by(|a, b| a.t.total_cmp(&b.t));
    }
    chans
}

fn add_snapshot(chans: &mut BTreeMap<String, ChannelData>, v: &Value, t: f64) {
    let base = Snap {
        t,
        record: v.get("record").and_then(Value::as_bool).unwrap_or(false),
        sdr_up: v.get("sdr_up").and_then(Value::as_bool),
        samples: num(v, "samples"),
        clipped: num(v, "clipped"),
        clip_ppm: num(v, "clip_ppm"),
        lag: num(v, "stream_lag_s"),
        ppm: num(v, "ppm"),
        ppm_fine: num(v, "ppm_fine"),
        ..Snap::default()
    };
    let Some(Value::Object(per)) = v.get("channels") else {
        return;
    };
    for (name, o) in per {
        let c = chans.entry(name.clone()).or_default();
        c.snaps.push(Snap {
            decoder_up: o.get("decoder_up").and_then(Value::as_bool),
            floor: num(o, "floor_dbfs"),
            ..base.clone()
        });
    }
}

/// Monitored time: between record snapshots no further apart than 2.5 of
/// their usual spacing; without snapshots, first to last event (assumed).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Coverage {
    pub first: Option<String>,
    pub last: Option<String>,
    pub span_days: f64,
    pub covered_days: f64,
    /// `snapshots` (from the record's `stats`) or `assumed` (first to last event).
    pub basis: &'static str,
    /// Outages longer than 2.5 snapshot intervals (restarts, host down): (from, to, seconds).
    pub outages: Vec<(String, String, f64)>,
    #[serde(skip)]
    intervals: Vec<(f64, f64)>,
}

fn coverage(c: &ChannelData) -> Coverage {
    let rec: Vec<f64> = c.snaps.iter().filter(|s| s.record).map(|s| s.t).collect();
    let first = c
        .first
        .into_iter()
        .chain(rec.first().copied())
        .reduce(f64::min);
    let last = c
        .last
        .into_iter()
        .chain(rec.last().copied())
        .reduce(f64::max);
    let span = match (first, last) {
        (Some(a), Some(b)) => b - a,
        _ => 0.0,
    };
    let (intervals, basis, outages) = if rec.len() >= 3 {
        let gaps: Vec<f64> = rec.windows(2).map(|w| w[1] - w[0]).collect();
        let step = Dist::of(&gaps).p50.unwrap_or(300.0).max(1.0);
        let mut iv = Vec::new();
        let mut out = Vec::new();
        for w in rec.windows(2) {
            if w[1] - w[0] <= 2.5 * step {
                iv.push((w[0], w[1]));
            } else {
                out.push((rfc3339(w[0]), rfc3339(w[1]), r1(w[1] - w[0])));
            }
        }
        (iv, "snapshots", out)
    } else {
        (
            first.zip(last).map_or_else(Vec::new, |(a, b)| vec![(a, b)]),
            "assumed",
            Vec::new(),
        )
    };
    let covered: f64 = intervals.iter().map(|(a, b)| b - a).sum();
    Coverage {
        first: first.map(rfc3339),
        last: last.map(rfc3339),
        span_days: r2(span / 86_400.0),
        covered_days: r2(covered / 86_400.0),
        basis,
        outages,
        intervals,
    }
}

fn r2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Seconds of `[a, b)` that are not covered.
fn uncovered_in(cov: &Coverage, a: f64, b: f64) -> f64 {
    let covered: f64 = cov
        .intervals
        .iter()
        .map(|(x, y)| (y.min(b) - x.max(a)).max(0.0))
        .sum();
    ((b - a) - covered).max(0.0)
}

/// One hour-of-day or weekday bucket.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bucket {
    pub label: String,
    pub transmissions: u64,
    pub airtime_s: f64,
    pub covered_h: f64,
    /// Airtime / covered time, percent.
    pub duty_pct: Option<f64>,
    pub per_hour: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Traffic {
    pub transmissions: u64,
    pub airtime_s: f64,
    pub per_day: Option<f64>,
    pub duty_pct: Option<f64>,
    pub by_hour: Vec<Bucket>,
    pub by_weekday: Vec<Bucket>,
    pub busiest_hour: Option<String>,
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// (hour of day, weekday 0 = Monday) of a Unix time shifted by `off` seconds.
fn hour_weekday(t: f64, off: f64) -> (usize, usize) {
    let s = (t + off).floor() as i64;
    let hour = s.rem_euclid(86_400) / 3600;
    // 1970-01-01 was a Thursday (3).
    let wd = (s.div_euclid(86_400) + 3).rem_euclid(7);
    (hour as usize, wd as usize)
}

fn traffic(c: &ChannelData, cov: &Coverage, off_h: i32) -> Traffic {
    let off = f64::from(off_h) * 3600.0;
    let mut hours = [(0u64, 0.0f64, 0.0f64); 24];
    let mut days = [(0u64, 0.0f64, 0.0f64); 7];
    let traffic_tx: Vec<&Tx> = c.tx.iter().filter(|t| is_traffic(t)).collect();
    for t in &traffic_tx {
        let (h, d) = hour_weekday(t.start, off);
        let air = (t.end - t.start).max(0.0);
        hours[h].0 += 1;
        hours[h].1 += air;
        days[d].0 += 1;
        days[d].1 += air;
    }
    // Covered seconds per bucket, walked in hour steps.
    for (a, b) in &cov.intervals {
        let mut t = *a;
        while t < *b {
            let next_hour = ((t + off) / 3600.0).floor() * 3600.0 + 3600.0 - off;
            let end = next_hour.min(*b);
            let (h, d) = hour_weekday(t, off);
            hours[h].2 += end - t;
            days[d].2 += end - t;
            t = end.max(t + 1e-6);
        }
    }
    let bucket = |label: String, (n, air, cov_s): (u64, f64, f64)| Bucket {
        label,
        transmissions: n,
        airtime_s: r1(air),
        covered_h: r1(cov_s / 3600.0),
        duty_pct: (cov_s > 0.0).then(|| r2(100.0 * air / cov_s)),
        per_hour: (cov_s > 0.0).then(|| r1(n as f64 * 3600.0 / cov_s)),
    };
    let tz = if off_h == 0 {
        "UTC".to_string()
    } else {
        format!("UTC{off_h:+}")
    };
    let by_hour: Vec<Bucket> = hours
        .iter()
        .enumerate()
        .map(|(h, v)| bucket(format!("{h:02}h {tz}"), *v))
        .collect();
    let by_weekday: Vec<Bucket> = days
        .iter()
        .enumerate()
        .map(|(d, v)| bucket(WEEKDAYS[d].to_string(), *v))
        .collect();
    let busiest_hour = by_hour
        .iter()
        .filter(|b| b.duty_pct.is_some())
        .max_by(|a, b| {
            a.duty_pct
                .unwrap_or(0.0)
                .total_cmp(&b.duty_pct.unwrap_or(0.0))
        })
        .filter(|b| b.transmissions > 0)
        .map(|b| b.label.clone());
    let airtime: f64 = traffic_tx.iter().map(|t| (t.end - t.start).max(0.0)).sum();
    let covered_s = cov.covered_days * 86_400.0;
    Traffic {
        transmissions: traffic_tx.len() as u64,
        airtime_s: r1(airtime),
        per_day: (covered_s > 0.0).then(|| r1(traffic_tx.len() as f64 * 86_400.0 / covered_s)),
        duty_pct: (covered_s > 0.0).then(|| r2(100.0 * airtime / covered_s)),
        by_hour,
        by_weekday,
        busiest_hour,
    }
}

/// Traffic = what isn't an ID or a short undecoded burst.
fn is_traffic(t: &Tx) -> bool {
    match t.kind.as_str() {
        "call" => true,
        "carrier" => t.end - t.start > SHORT_CARRIER_S,
        _ => false,
    }
}

/// The identity fields of `t` that name `call` under `fields`, as `field=value`.
fn naming(t: &Tx, call: &str, fields: &[&str]) -> Vec<String> {
    t.ids
        .iter()
        .filter(|(k, v)| {
            !call.is_empty() && fields.contains(&k.as_str()) && base_callsign(v) == call
        })
        .map(|(k, v)| format!("{k}={}", v.trim()))
        .collect()
}

/// Classification of an ID mechanism.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdClass {
    /// A steady period, traffic or not.
    FixedInterval,
    /// Only after traffic.
    AfterActivity,
    /// A period while idle, deferred while busy (MMDVM CW ID).
    Deferred,
    /// Carried in-band in (nearly) every transmission's header.
    PerTransmission,
    /// Seen, but no pattern yet (too few, or irregular).
    Irregular,
    /// Not seen at all.
    None,
}

impl IdClass {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FixedInterval => "fixed_interval",
            Self::AfterActivity => "after_activity",
            Self::Deferred => "deferred",
            Self::PerTransmission => "per_transmission",
            Self::Irregular => "irregular",
            Self::None => "none",
        }
    }
}

/// One candidate ID mechanism with its evidence.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mechanism {
    /// `cw`, `cw_unmatched`, `inband`, `beacon`, `short_carrier`, `courtesy`.
    pub name: &'static str,
    pub count: usize,
    pub per_day: Option<f64>,
    pub class: IdClass,
    /// Counts as a station ID (Part 97.119) for the compliance check.
    pub accepted: bool,
    /// Gaps between consecutive occurrences, s (outages excluded).
    pub gaps_s: Dist,
    /// Gaps with no traffic in them / with traffic.
    pub idle_gaps_s: Dist,
    pub busy_gaps_s: Dist,
    /// End of the last traffic to the occurrence, for gaps with traffic.
    pub after_traffic_s: Dist,
    pub durations_s: Dist,
    /// The period: the idle ceiling of a deferred ID, the usual gap of a fixed-interval one.
    pub period_s: Option<f64>,
    /// Learner view (decision 38), when it has enough gaps.
    pub learned_period_s: Option<f64>,
    pub learned_after_traffic_s: Option<f64>,
    pub learner_confidence: Option<f64>,
    /// Mechanism-specific evidence (decoded texts, matched header fields, pitch, wpm).
    pub detail: Value,
    pub note: String,
}

/// Time of each ID kept apart from duplicates (< 5 s), with gaps and their traffic.
struct Timing {
    gaps: Vec<f64>,
    idle: Vec<f64>,
    busy: Vec<f64>,
    after: Vec<f64>,
    learner: Option<rfwatch_learn::Estimate>,
}

fn timing(times: &[f64], traffic: &[(f64, f64)], cov: &Coverage, min_samples: usize) -> Timing {
    let mut ids: Vec<f64> = Vec::new();
    for &t in times {
        if ids.last().is_none_or(|l| t - l >= 5.0) {
            ids.push(t);
        }
    }
    let (mut gaps, mut idle, mut busy, mut after) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for w in ids.windows(2) {
        let (a, b) = (w[0], w[1]);
        if uncovered_in(cov, a, b) > 60.0 {
            continue; // the monitor wasn't listening for part of it
        }
        gaps.push(b - a);
        let last_end = traffic
            .iter()
            .filter(|(s, e)| *s < b && *e > a)
            .map(|(_, e)| *e)
            .reduce(f64::max);
        match last_end {
            Some(e) => {
                busy.push(b - a);
                after.push(b - e);
            }
            None => idle.push(b - a),
        }
    }
    let learner = (gaps.len() >= min_samples).then(|| {
        let mut l = IdLearner::new(LearnerConfig {
            min_samples,
            grace_s: 0.0,
            expected_interval_s: 0.0,
        });
        // Interleave in time order so the learner keeps the newest window.
        let mut evs: Vec<(f64, Option<f64>)> = ids.iter().map(|&t| (t, None)).collect();
        evs.extend(traffic.iter().map(|&(s, e)| (e, Some(s))));
        evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (t, s) in evs {
            match s {
                None => l.record_id(t),
                Some(s) => l.record_activity(s, t),
            }
        }
        l.estimate(ids.last().copied().unwrap_or(0.0))
    });
    Timing {
        gaps,
        idle,
        busy,
        after,
        learner,
    }
}

/// Share of `v` within `rel` (relative) or `abs_s` of its median, and the median.
fn steady(v: &[f64], rel: f64, abs_s: f64) -> Option<(f64, f64)> {
    let m = Dist::of(v).p50?;
    let tol = (rel * m.abs()).max(abs_s);
    let n = v.iter().filter(|x| (*x - m).abs() <= tol).count();
    Some((n as f64 / v.len() as f64, m))
}

/// The period of a deferred ID: the longest idle gaps, when at least two agree
/// (traffic we didn't hear only shortens an idle gap; decision 38).
fn idle_ceiling(idle: &[f64]) -> Option<f64> {
    let max = idle.iter().copied().reduce(f64::max)?;
    let near: Vec<f64> = idle
        .iter()
        .copied()
        .filter(|g| max - g <= (0.02 * max).max(5.0))
        .collect();
    (near.len() >= 2).then(|| Dist::of(&near).p50.unwrap_or(max))
}

/// Classify over the whole window (the learner keeps only its last 64 IDs):
/// a steady delay after traffic makes it deferred (with idle gaps) or
/// after-activity (without); else steady gaps make it fixed-interval; else
/// the learner's pattern, if it has one.
fn class_of(t: &Timing, count: usize) -> IdClass {
    if count == 0 {
        return IdClass::None;
    }
    if t.gaps.len() < 3 {
        return IdClass::Irregular;
    }
    let after_steady = t.after.len() >= 3
        && steady(&t.after, 0.1, 10.0).is_some_and(|(share, m)| share >= 0.6 && m > 0.0);
    if after_steady {
        return if idle_ceiling(&t.idle).is_some() {
            IdClass::Deferred
        } else if t.idle.is_empty() {
            IdClass::AfterActivity
        } else {
            IdClass::Irregular
        };
    }
    if steady(&t.gaps, 0.05, 5.0).is_some_and(|(s, _)| s >= 0.8) {
        return IdClass::FixedInterval;
    }
    match t.learner.as_ref().and_then(|e| e.pattern) {
        Some(IdPattern::Periodic) => IdClass::FixedInterval,
        Some(IdPattern::Activity) => IdClass::AfterActivity,
        Some(IdPattern::Deferred) => IdClass::Deferred,
        Some(IdPattern::PerTransmission) => IdClass::PerTransmission,
        None => IdClass::Irregular,
    }
}

#[allow(clippy::too_many_arguments)]
fn mechanism(
    name: &'static str,
    times: &[f64],
    durations: &[f64],
    traffic: &[(f64, f64)],
    cov: &Coverage,
    min_samples: usize,
    accepted: bool,
    detail: Value,
) -> Mechanism {
    let t = timing(times, traffic, cov, min_samples);
    let class = class_of(&t, times.len());
    let est = t.learner.as_ref();
    let period_s = match class {
        IdClass::Deferred => idle_ceiling(&t.idle).map(r1),
        IdClass::FixedInterval => Dist::of(&t.gaps).p50,
        _ => None,
    };
    Mechanism {
        name,
        count: times.len(),
        per_day: (cov.covered_days > 0.0).then(|| r1(times.len() as f64 / cov.covered_days)),
        class,
        accepted,
        gaps_s: Dist::of(&t.gaps),
        idle_gaps_s: Dist::of(&t.idle),
        busy_gaps_s: Dist::of(&t.busy),
        after_traffic_s: Dist::of(&t.after),
        durations_s: Dist::of(durations),
        period_s,
        learned_period_s: est.and_then(|e| e.learned_period_s).map(r1),
        learned_after_traffic_s: est.and_then(|e| e.after_traffic_s).map(r1),
        learner_confidence: est.map(|e| r2(e.confidence)),
        detail,
        note: String::new(),
    }
}

/// Most common values, up to `n`, as `{value: count}`.
fn top(values: impl Iterator<Item = String>, n: usize) -> Value {
    let mut m: BTreeMap<String, usize> = BTreeMap::new();
    for v in values {
        *m.entry(v).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = m.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Value::Object(v.into_iter().take(n).map(|(k, c)| (k, json!(c))).collect())
}

/// One communication that ran past the 10-minute limit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GapRun {
    pub clock_start: String,
    pub clock_from: String,
    pub run_start: String,
    pub worst_since_id_s: f64,
    pub transmissions: u64,
    pub over_limit_transmissions: u64,
    pub airtime_s: f64,
    pub ended_by: String,
}

/// Part 97.119(a) check with a given set of accepted ID mechanisms.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Compliance {
    /// The mechanisms that counted as an ID.
    pub accepted: Vec<&'static str>,
    pub limit_s: f64,
    /// Clock reading at the end of each traffic transmission.
    pub tx_since_id_s: Dist,
    pub transmissions_over_limit: u64,
    pub runs_over_limit: Vec<GapRun>,
    /// `compliant`, `runs_over_limit`, `no_id_seen` or `no_traffic`.
    pub verdict: &'static str,
}

fn compliance(
    traffic: &[&Tx],
    ids: &[(f64, &'static str)],
    accepted: Vec<&'static str>,
    idle_s: f64,
) -> Compliance {
    // (time, order: IDs before a transmission ending at the same instant, action)
    enum Act<'a> {
        Id(&'static str),
        Tx(&'a Tx),
    }
    let mut tracker = IdGap::new(IdGapConfig {
        limit_s: ID_LIMIT_S,
        idle_s,
        id_kinds: accepted.clone(),
    });
    let mut acts: Vec<(f64, u8, Act)> = ids.iter().map(|&(t, k)| (t, 0, Act::Id(k))).collect();
    acts.extend(traffic.iter().map(|t| (t.end, 1, Act::Tx(t))));
    acts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut reports = Vec::new();
    let mut since = Vec::new();
    let mut over = 0u64;
    for (t, _, a) in &acts {
        match a {
            Act::Id(k) => reports.extend(tracker.on_id(*t, k)),
            Act::Tx(t) => {
                reports.extend(tracker.on_tx(t.start, t.end, t.end - t.start));
                // Finished transmissions only (no carrier on the air offline).
                let s = tracker.since_s(t.end);
                since.push(s);
                if s > ID_LIMIT_S {
                    over += 1;
                }
            }
        }
    }
    if let Some(last) = acts.last() {
        reports.extend(tracker.tick(last.0 + idle_s + 1.0));
    }
    let runs: Vec<GapRun> = reports
        .iter()
        .filter(|r| r.name == "id_gap_end")
        .map(|r| {
            let fields = &r.fields;
            let text = |k: &str| {
                fields
                    .get(k)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let number = |k: &str| fields.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            GapRun {
                clock_start: text("clock_start"),
                clock_from: text("clock_from"),
                run_start: text("run_start"),
                worst_since_id_s: number("max_since_id_s"),
                transmissions: number("transmissions") as u64,
                over_limit_transmissions: number("over_limit_transmissions") as u64,
                airtime_s: number("airtime_s"),
                ended_by: match fields.get("id_kind").and_then(Value::as_str) {
                    Some(k) => format!("id ({k})"),
                    None => text("reason"),
                },
            }
        })
        .collect();
    let verdict = if traffic.is_empty() {
        "no_traffic"
    } else if ids.is_empty() {
        "no_id_seen"
    } else if runs.is_empty() {
        "compliant"
    } else {
        "runs_over_limit"
    };
    Compliance {
        accepted,
        limit_s: ID_LIMIT_S,
        tx_since_id_s: Dist::of(&since),
        transmissions_over_limit: over,
        runs_over_limit: runs,
        verdict,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Durations {
    /// Traffic (decoded calls and long carriers).
    pub calls_s: Dist,
    pub undecoded_carriers_s: Dist,
    pub longest_call: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rf {
    pub floor_dbfs: Dist,
    pub snr_db_decoded: Dist,
    pub snr_db_short_carriers: Dist,
    pub cfo_hz: Dist,
    /// `sdr.ppm` / `sdr.ppm_fine` seen in the snapshots (`None` without record snapshots).
    pub ppm: Option<f64>,
    pub ppm_fine: Option<f64>,
    /// Clipped share per snapshot interval, percent.
    pub clip_pct: Dist,
    pub stream_lag_s: Dist,
    /// Share of snapshots with the decoder up, percent.
    pub decoder_up_pct: Option<f64>,
    /// Snapshots where the decoder was down, in runs: (from, snapshots).
    pub decoder_down_runs: Vec<(String, usize)>,
    pub sdr_up_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroundTruth {
    pub gt_missing: usize,
    pub gt_unexpected: usize,
    /// Share of traffic transmissions the station's own reports confirmed, percent.
    pub rf_confirmed_pct: Option<f64>,
}

/// One recommended setting with the data behind it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rec {
    /// TOML key (`id.cw`, `channel.squelch_db`) or alert (`RFWatchStuckCarrier`).
    pub key: String,
    pub current: Value,
    pub suggested: Value,
    pub basis: String,
    /// `high`, `medium` or `low`.
    pub confidence: &'static str,
}

impl Rec {
    #[must_use]
    pub fn changes(&self) -> bool {
        self.current != self.suggested
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChannelReport {
    pub channel: String,
    pub station: Option<String>,
    pub mode: String,
    pub callsign: String,
    pub coverage: Coverage,
    /// `None` when enough data; else how many more days to record.
    pub need_more_days: Option<u32>,
    pub traffic: Traffic,
    pub mechanisms: Vec<Mechanism>,
    /// The station's ID behaviour in one line.
    pub id_summary: String,
    /// As the live `id_gap` detector counts IDs (matched CW, plus beacons with `id.id_gap_beacon`).
    pub compliance_live: Compliance,
    /// With every accepted mechanism, in-band header ID included.
    pub compliance_any: Compliance,
    pub id_gap_events: usize,
    pub durations: Durations,
    pub rf: Rf,
    pub ground_truth: GroundTruth,
    pub rules: Vec<Value>,
    pub anomalies: Vec<String>,
    pub config: Vec<Rec>,
    pub alerts: Vec<Rec>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub generated_from: String,
    pub events: usize,
    pub channels: Vec<ChannelReport>,
}

/// Analyse `events` (event objects as on stdout or in the record).
#[must_use]
pub fn analyze(events: &[Value], s: &Settings, source: &str) -> Report {
    let chans = collect(events);
    let channels = chans
        .iter()
        .filter(|(_, c)| !c.tx.is_empty() || !c.cw.is_empty() || c.first.is_some())
        .map(|(name, c)| {
            let cs = s.channels.get(name).unwrap_or(&s.default_channel);
            channel_report(name, c, cs, s)
        })
        .collect();
    Report {
        generated_from: source.to_string(),
        events: events.len(),
        channels,
    }
}

fn confidence(days: f64, samples: usize, need: usize) -> &'static str {
    if days >= MIN_DAYS && samples >= need {
        "high"
    } else if days >= 2.0 && samples >= need / 2 {
        "medium"
    } else {
        "low"
    }
}

fn ceil_to(v: f64, step: f64) -> f64 {
    (v / step).ceil() * step
}

#[allow(clippy::too_many_lines)] // one channel's report, in reading order
fn channel_report(
    name: &str,
    c: &ChannelData,
    cs: &ChannelSettings,
    s: &Settings,
) -> ChannelReport {
    let mode = c.mode.clone().unwrap_or_else(|| cs.mode.clone());
    let call = cs.callsign.to_ascii_uppercase();
    let cov = coverage(c);
    let days = cov.covered_days;
    let traffic_tx: Vec<&Tx> = c.tx.iter().filter(|t| is_traffic(t)).collect();
    let spans: Vec<(f64, f64)> = traffic_tx.iter().map(|t| (t.start, t.end)).collect();
    let min_samples = cs.min_samples.max(3) as usize;

    // --- Candidate ID mechanisms ---------------------------------------------------------------------
    let mut mechs = Vec::new();
    let cw_ok: Vec<&Cw> = c.cw.iter().filter(|x| x.matched).collect();
    // Without `cw_id` events (an older history), fall back to the CW transmissions.
    let cw_times: Vec<f64> = if c.cw.is_empty() {
        c.tx.iter()
            .filter(|t| t.kind == "cw_id")
            .map(|t| t.end)
            .collect()
    } else {
        cw_ok.iter().map(|x| x.t).collect()
    };
    let cw_durs: Vec<f64> =
        c.tx.iter()
            .filter(|t| t.kind == "cw_id")
            .map(|t| t.end - t.start)
            .collect();
    let med = |v: Vec<f64>| Dist::of(&v).p50;
    mechs.push(mechanism(
        "cw",
        &cw_times,
        &cw_durs,
        &spans,
        &cov,
        min_samples,
        true,
        json!({
            "texts": top(cw_ok.iter().map(|x| x.text.clone()), 5),
            "wpm": med(cw_ok.iter().filter_map(|x| x.wpm).collect()),
            "pitch_hz": med(cw_ok.iter().filter_map(|x| x.pitch).collect()),
            "cw_detection_on": cs.cw,
        }),
    ));
    let cw_other: Vec<&Cw> = c.cw.iter().filter(|x| !x.matched).collect();
    mechs.push(mechanism(
        "cw_unmatched",
        &cw_other.iter().map(|x| x.t).collect::<Vec<_>>(),
        &[],
        &spans,
        &cov,
        min_samples,
        false,
        json!({ "texts": top(cw_other.iter().map(|x| x.text.clone()), 5) }),
    ));
    // In-band: a decoded header naming the station's own callsign.
    let decoded: Vec<&Tx> = c.tx.iter().filter(|t| t.decoded).collect();
    let fields_present: Vec<String> = {
        let mut f: Vec<String> = decoded
            .iter()
            .flat_map(|t| t.ids.iter().map(|(k, _)| k.clone()))
            .collect();
        f.sort();
        f.dedup();
        f
    };
    let inband: Vec<(&Tx, Vec<String>)> = decoded
        .iter()
        .filter_map(|t| {
            let hit = naming(t, &call, InbandId::Callsign.fields());
            (!hit.is_empty()).then_some((*t, hit))
        })
        .collect();
    let inband_share = (!decoded.is_empty()).then(|| inband.len() as f64 / decoded.len() as f64);
    // The same with only RPT1/RPT2 (`inband_id = "dstar_rpt"`).
    let rpt_n = inband
        .iter()
        .filter(|(_, h)| h.iter().any(|f| f.starts_with("rpt")))
        .count();
    let rpt_share = (!decoded.is_empty()).then(|| rpt_n as f64 / decoded.len() as f64);
    // What the live monitor counts with the configured `id.inband_id`.
    let live_inband: Vec<&Tx> = decoded
        .iter()
        .copied()
        .filter(|t| !naming(t, &call, cs.inband_id.fields()).is_empty())
        .collect();
    let mut m = mechanism(
        "inband",
        &inband.iter().map(|(t, _)| t.end).collect::<Vec<_>>(),
        &[],
        &spans,
        &cov,
        min_samples,
        true,
        json!({
            "decoded_transmissions": decoded.len(),
            "share_pct": inband_share.map(|x| r1(100.0 * x)),
            "matched_fields": top(inband.iter().flat_map(|(_, h)| h.iter().cloned()), 6),
            "identity_fields_seen": fields_present,
            "rpt_fields_seen": fields_present.iter().any(|f| f.starts_with("rpt")),
            "rpt_share_pct": rpt_share.map(|x| r1(100.0 * x)),
            "inband_id": cs.inband_id.as_str(),
            "live_counted": live_inband.len(),
        }),
    );
    if inband_share.is_some_and(|x| x >= INBAND_EVERY_SHARE) {
        m.class = IdClass::PerTransmission;
    }
    if mode == "dstar"
        && !decoded.is_empty()
        && !fields_present.iter().any(|f| f.starts_with("rpt"))
    {
        m.note = "no RPT1/RPT2 in the decoded D-Star events, only MY/UR: the repeater's own callsign can't be seen. \
                  The decoder needs RFWatch's DSD-neo patch (patches/dsd-neo, decision 40); check the image"
            .into();
    } else if rpt_share.is_some_and(|x| x >= INBAND_EVERY_SHARE) {
        m.note = format!(
            "RPT1/RPT2 name {call} in {:.0} % of the decoded headers: the repeater identifies in every transmission",
            100.0 * rpt_share.unwrap_or(0.0)
        );
    }
    mechs.push(m);
    // DMR roaming beacons (the monitor's heuristic) and short undecoded carriers.
    let beacons: Vec<&Tx> = c.tx.iter().filter(|t| t.kind == "beacon").collect();
    mechs.push(mechanism(
        "beacon",
        &beacons.iter().map(|t| t.end).collect::<Vec<_>>(),
        &beacons.iter().map(|t| t.end - t.start).collect::<Vec<_>>(),
        &spans,
        &cov,
        min_samples,
        false,
        json!({ "beacon_heuristic_on": cs.beacon && mode == "dmr" }),
    ));
    let mut after_act = Vec::new();
    let mut isolated = Vec::new();
    let mut prev_end: Option<f64> = None;
    for t in &c.tx {
        if t.kind == "carrier" && !is_traffic(t) {
            if prev_end.is_some_and(|e| t.start - e <= AFTER_ACTIVITY_S && t.start >= e - 1.0) {
                after_act.push(t);
            } else {
                isolated.push(t);
            }
        }
        if is_traffic(t) {
            prev_end = Some(prev_end.map_or(t.end, |p: f64| p.max(t.end)));
        }
    }
    let mut sc = mechanism(
        "short_carrier",
        &isolated.iter().map(|t| t.end).collect::<Vec<_>>(),
        &isolated.iter().map(|t| t.end - t.start).collect::<Vec<_>>(),
        &spans,
        &cov,
        min_samples,
        false,
        json!({ "max_s": SHORT_CARRIER_S }),
    );
    if sc.class == IdClass::Irregular || sc.class == IdClass::AfterActivity {
        sc.note =
            "isolated short carriers without a steady period: kerchunks or interference".into();
    } else if sc.count > 0 {
        sc.note = "a steady period: possibly a beacon or a CW ID the monitor doesn't decode (MOTOTRBO mixed-mode CWID?); \
                   check with id.cw = true and listen"
            .into();
    }
    mechs.push(sc);
    let mut cour = mechanism(
        "courtesy",
        &after_act.iter().map(|t| t.end).collect::<Vec<_>>(),
        &after_act
            .iter()
            .map(|t| t.end - t.start)
            .collect::<Vec<_>>(),
        &spans,
        &cov,
        min_samples,
        false,
        json!({ "within_s_of_traffic": AFTER_ACTIVITY_S }),
    );
    if cour.count > 0 {
        cour.class = IdClass::AfterActivity;
        cour.note = "short carriers right after traffic: courtesy tones or repeater tails".into();
    }
    mechs.push(cour);

    // --- Compliance ----------------------------------------------------------------------------------
    let mut live_ids: Vec<(f64, &'static str)> = cw_times.iter().map(|&t| (t, "cw")).collect();
    let mut live_kinds = vec!["cw"];
    if cs.id_gap_beacon {
        live_ids.extend(beacons.iter().map(|t| (t.end, "beacon")));
        live_kinds.push("beacon");
    }
    // In-band, as the monitor counts it with the configured `id.inband_id`: at
    // the transmission's start (see below).
    if cs.inband_id != InbandId::Off {
        live_ids.extend(
            live_inband
                .iter()
                .filter(|t| is_traffic(t))
                .map(|t| (t.start, "inband")),
        );
        live_ids.sort_by(|a, b| a.0.total_cmp(&b.0));
        live_kinds.push("inband");
    }
    let idle_s = f64::from(cs.id_gap_idle_s);
    let compliance_live = compliance(&traffic_tx, &live_ids, live_kinds, idle_s);
    // An in-band ID rides on the transmission itself: it resets the clock at
    // that transmission's start, so it never counts against itself.
    let mut any_ids: Vec<(f64, &'static str)> = live_ids;
    any_ids.extend(
        inband
            .iter()
            .filter(|(t, _)| is_traffic(t))
            .map(|(t, _)| (t.start, "inband")),
    );
    any_ids.sort_by(|a, b| a.0.total_cmp(&b.0));
    any_ids.dedup();
    let mut any_kinds = compliance_live.accepted.clone();
    if !any_kinds.contains(&"inband") {
        any_kinds.push("inband");
    }
    let compliance_any = compliance(&traffic_tx, &any_ids, any_kinds, idle_s);

    // --- Durations, RF, ground truth -------------------------------------------------------------------
    let call_durs: Vec<f64> = traffic_tx.iter().map(|t| t.end - t.start).collect();
    let longest = traffic_tx
        .iter()
        .max_by(|a, b| (a.end - a.start).total_cmp(&(b.end - b.start)));
    let durations = Durations {
        calls_s: Dist::of(&call_durs),
        undecoded_carriers_s: Dist::of(
            &c.tx
                .iter()
                .filter(|t| t.kind == "carrier")
                .map(|t| t.end - t.start)
                .collect::<Vec<_>>(),
        ),
        longest_call: longest.map(|t| format!("{} ({:.0} s)", rfc3339(t.start), t.end - t.start)),
    };
    let rf = rf_summary(c, &decoded, &isolated);
    let gt_seen = c.gt_missing + c.gt_unexpected > 0;
    let ground_truth = GroundTruth {
        gt_missing: c.gt_missing,
        gt_unexpected: c.gt_unexpected,
        rf_confirmed_pct: (gt_seen && !traffic_tx.is_empty())
            .then(|| r1(100.0 * (1.0 - c.gt_unexpected as f64 / traffic_tx.len() as f64).max(0.0))),
    };

    // --- Rules (documented behaviour) -----------------------------------------------------------------
    let rules: Vec<&IdRule> = s
        .rules
        .iter()
        .filter(|r| r.channel == "*" || r.channel == name)
        .collect();
    let rule_rows: Vec<Value> = rules
        .iter()
        .map(|r| {
            let seen = mechs.iter().find(|m| m.name == r.mechanism);
            json!({
                "rule": r,
                "observed_class": seen.map(|m| m.class.as_str()),
                "observed_period_s": seen.and_then(|m| m.period_s),
                "observed_after_traffic_s": seen.and_then(|m| m.after_traffic_s.p50),
                "class_agrees": match (seen, &r.class) {
                    (Some(m), Some(c)) => Some(m.class.as_str() == c),
                    _ => None,
                },
            })
        })
        .collect();

    // --- Summary, anomalies, recommendations -----------------------------------------------------------
    let need_more_days = (days < MIN_DAYS).then(|| (MIN_DAYS - days).ceil() as u32);
    let id_summary = summarise(&mechs, &mode);
    let mut anomalies = Vec::new();
    if let Some(n) = need_more_days {
        anomalies.push(format!(
            "only {days:.1} day(s) covered: record {n} more day(s) before trusting the recommendations"
        ));
    }
    if !mechs.iter().any(|m| m.accepted && m.count > 0) && !traffic_tx.is_empty() {
        anomalies.push(format!(
            "NO STATION ID SEEN: {} transmissions and no CW ID matching {} and no decoded header naming it. \
             Check id.cw is on, station.callsign is right, and listen to the channel",
            traffic_tx.len(),
            if call.is_empty() { "(station.callsign unset)" } else { &call },
        ));
    }
    for r in &compliance_any.runs_over_limit {
        anomalies.push(format!(
            "transmitting without an ID: communication from {} ran {:.0} s past the last ID ({} transmissions, {:.0} s on air, ended by {})",
            r.run_start, r.worst_since_id_s, r.transmissions, r.airtime_s, r.ended_by
        ));
    }
    for (a, b, sec) in &cov.outages {
        if *sec > 3600.0 {
            anomalies.push(format!("monitor outage {a} to {b} ({:.1} h)", sec / 3600.0));
        }
    }
    if let (Some(p99), Some(max)) = (durations.calls_s.p99, durations.calls_s.max)
        && max > 180.0
        && max > 2.0 * p99
    {
        anomalies.push(format!(
            "one transmission of {max:.0} s against a p99 of {p99:.0} s: stuck TX? ({})",
            durations.longest_call.clone().unwrap_or_default()
        ));
    }
    let config = config_recs(
        cs,
        &mechs,
        &compliance_any,
        &rf,
        &rules,
        &mode,
        days,
        &isolated,
    );
    let alerts = alert_recs(&durations, &rf, days);
    let traffic = traffic(c, &cov, s.utc_offset_h);
    ChannelReport {
        channel: name.to_string(),
        station: c.station.clone(),
        mode,
        callsign: call,
        coverage: cov,
        need_more_days,
        traffic,
        mechanisms: mechs,
        id_summary,
        compliance_live,
        compliance_any,
        id_gap_events: c.id_gap_events,
        durations,
        rf,
        ground_truth,
        rules: rule_rows,
        anomalies,
        config,
        alerts,
    }
}

fn summarise(mechs: &[Mechanism], mode: &str) -> String {
    let seen: Vec<String> = mechs
        .iter()
        .filter(|m| m.accepted && m.count > 0)
        .map(|m| {
            let period = m
                .period_s
                .map_or_else(String::new, |p| format!(", period {p:.0} s"));
            let after = m
                .after_traffic_s
                .p50
                .filter(|_| matches!(m.class, IdClass::Deferred | IdClass::AfterActivity))
                .map_or_else(String::new, |p| format!(", {p:.0} s after traffic"));
            format!(
                "{} ({}, {}x{period}{after})",
                m.name,
                m.class.as_str(),
                m.count
            )
        })
        .collect();
    if seen.is_empty() {
        format!("no station ID seen on this {mode} channel")
    } else {
        format!("identifies by {}", seen.join(" and "))
    }
}

fn rf_summary(c: &ChannelData, decoded: &[&Tx], short: &[&Tx]) -> Rf {
    let mut floors: Vec<f64> = c.tx.iter().filter_map(|t| t.floor).collect();
    floors.extend(c.snaps.iter().filter_map(|s| s.floor));
    let rec: Vec<&Snap> = c.snaps.iter().filter(|s| s.record).collect();
    let mut clip = Vec::new();
    for w in rec.windows(2) {
        if let (Some(s0), Some(s1), Some(c0), Some(c1)) =
            (w[0].samples, w[1].samples, w[0].clipped, w[1].clipped)
            && s1 > s0
            && c1 >= c0
        {
            clip.push(100.0 * (c1 - c0) / (2.0 * (s1 - s0)));
        }
    }
    if clip.is_empty() {
        clip = c
            .snaps
            .iter()
            .filter_map(|s| s.clip_ppm)
            .map(|p| p / 1e4)
            .collect();
    }
    let dec: Vec<bool> = c.snaps.iter().filter_map(|s| s.decoder_up).collect();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < c.snaps.len() {
        if c.snaps[i].decoder_up == Some(false) {
            let from = c.snaps[i].t;
            let mut n = 0;
            while i < c.snaps.len() && c.snaps[i].decoder_up == Some(false) {
                n += 1;
                i += 1;
            }
            runs.push((rfc3339(from), n));
        } else {
            i += 1;
        }
    }
    let sdr: Vec<bool> = c.snaps.iter().filter_map(|s| s.sdr_up).collect();
    let share = |v: &[bool]| {
        (!v.is_empty())
            .then(|| r1(100.0 * v.iter().filter(|x| **x).count() as f64 / v.len() as f64))
    };
    Rf {
        floor_dbfs: Dist::of(&floors),
        snr_db_decoded: Dist::of(&decoded.iter().filter_map(|t| t.snr).collect::<Vec<_>>()),
        snr_db_short_carriers: Dist::of(&short.iter().filter_map(|t| t.snr).collect::<Vec<_>>()),
        cfo_hz: Dist::of(&c.tx.iter().filter_map(|t| t.cfo).collect::<Vec<_>>()),
        ppm: rec.last().and_then(|s| s.ppm),
        ppm_fine: rec.last().and_then(|s| s.ppm_fine),
        clip_pct: dist3(&clip),
        stream_lag_s: Dist::of(&rec.iter().filter_map(|s| s.lag).collect::<Vec<_>>()),
        decoder_up_pct: share(&dec),
        decoder_down_runs: runs,
        sdr_up_pct: share(&sdr),
    }
}

/// [`Dist`] with three decimals (clip percentages are small).
fn dist3(v: &[f64]) -> Dist {
    let mut d = Dist::of(v);
    if d.n > 0 {
        d.min = Some(r3(pct_sorted(v, 0.0)));
        d.p50 = Some(r3(pct_sorted(v, 0.5)));
        d.p90 = Some(r3(pct_sorted(v, 0.9)));
        d.p99 = Some(r3(pct_sorted(v, 0.99)));
        d.max = Some(r3(pct_sorted(v, 1.0)));
    }
    d
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn pct_sorted(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    if p <= 0.0 {
        return s[0];
    }
    pct(&s, p)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn config_recs(
    cs: &ChannelSettings,
    mechs: &[Mechanism],
    any: &Compliance,
    rf: &Rf,
    rules: &[&IdRule],
    mode: &str,
    days: f64,
    isolated: &[&Tx],
) -> Vec<Rec> {
    let get = |n: &str| mechs.iter().find(|m| m.name == n);
    let cw = get("cw");
    let inband = get("inband");
    let beacon = get("beacon");
    let cw_n = cw.map_or(0, |m| m.count);
    let cw_gaps = cw.map_or(0, |m| m.gaps_s.n);
    let conf_cw = confidence(days, cw_gaps, MIN_ID_GAPS);
    let inband_every = inband.is_some_and(|m| m.class == IdClass::PerTransmission);
    let mut out = Vec::new();
    let mut push =
        |key: &str, current: Value, suggested: Value, basis: String, confidence: &'static str| {
            out.push(Rec {
                key: key.to_string(),
                current,
                suggested,
                basis,
                confidence,
            });
        };
    // id.cw
    let (cw_suggested, basis) = if cw_n >= 3 {
        (true, format!("{cw_n} CW IDs matching the callsign decoded"))
    } else if inband_every {
        (
            false,
            "no CW ID; the callsign is in (nearly) every decoded header, so in-band ID is the mechanism".into(),
        )
    } else if !cs.cw {
        (
            true,
            "no ID mechanism seen with CW detection off: turn it on to find out whether the station sends CW".into(),
        )
    } else {
        (cs.cw, "no CW ID seen yet; keep listening".into())
    };
    push("id.cw", json!(cs.cw), json!(cw_suggested), basis, conf_cw);
    // Period and grace from the CW timing, or a documented rule.
    let rule_cw = rules.iter().find(|r| r.mechanism == "cw");
    if let Some(m) = cw.filter(|m| m.count >= 3) {
        let period = rule_cw.and_then(|r| r.period_s).or(m.period_s);
        if let Some(p) = period.filter(|_| m.class != IdClass::AfterActivity) {
            let p_r = (p / 10.0).round() * 10.0;
            let src = if rule_cw.and_then(|r| r.period_s).is_some() {
                "documented rule".to_string()
            } else {
                format!(
                    "{} gaps, {} of them idle (longest idle {:.0} s)",
                    m.gaps_s.n,
                    m.idle_gaps_s.n,
                    m.idle_gaps_s.max.unwrap_or(p)
                )
            };
            push(
                "id.expected_interval_s",
                json!(cs.expected_interval_s),
                json!(p_r as u32),
                format!("{} ID, period {p:.0} s ({src})", m.class.as_str()),
                conf_cw,
            );
            // Grace: the spread of idle gaps around the period, and of the after-traffic delay.
            let idle_spread = m.idle_gaps_s.p99.map_or(0.0, |x| (x - p).max(0.0));
            let after_spread = match (m.after_traffic_s.p99, m.after_traffic_s.p50) {
                (Some(a), Some(b)) => a - b,
                _ => 0.0,
            };
            let grace = ceil_to(
                idle_spread
                    .max(after_spread)
                    .max(f64::from(cs.grace_s.min(60))),
                10.0,
            )
            .max(30.0);
            push(
                "id.grace_s",
                json!(cs.grace_s),
                json!(grace as u32),
                format!(
                    "idle gaps p99 {:.0} s vs period {p:.0} s; after-traffic delay p50 {:.0} s, p99 {:.0} s",
                    m.idle_gaps_s.p99.unwrap_or(p),
                    m.after_traffic_s.p50.unwrap_or(0.0),
                    m.after_traffic_s.p99.unwrap_or(0.0)
                ),
                conf_cw,
            );
            let idle = (p_r as u32).clamp(60, 7_200);
            push(
                "id.id_gap_idle_s",
                json!(cs.id_gap_idle_s),
                json!(idle),
                "a channel idle for one ID period ends a communication".into(),
                conf_cw,
            );
        } else if m.class == IdClass::AfterActivity {
            push(
                "id.expected_interval_s",
                json!(cs.expected_interval_s),
                json!(0),
                format!(
                    "IDs only after traffic ({:.0} s after it, p50): let the learner handle it",
                    m.after_traffic_s.p50.unwrap_or(0.0)
                ),
                conf_cw,
            );
        }
    }
    // id.inband_id (decision 40): on when (nearly) every decoded header names the station.
    let share = |k: &str| {
        inband
            .and_then(|m| m.detail.get(k))
            .and_then(Value::as_f64)
            .map(|p| p / 100.0)
    };
    let decoded_n = inband
        .and_then(|m| m.detail.get("decoded_transmissions"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let rpt_every = share("rpt_share_pct").is_some_and(|x| x >= INBAND_EVERY_SHARE);
    let (ib, basis) = if rpt_every && mode == "dstar" {
        (
            InbandId::DstarRpt,
            format!(
                "RPT1/RPT2 name the station in {:.0} % of {decoded_n} decoded headers: the repeater's own ID, in every transmission",
                100.0 * share("rpt_share_pct").unwrap_or(0.0)
            ),
        )
    } else if inband_every {
        (
            InbandId::Callsign,
            format!(
                "decoded identity fields name the station in {:.0} % of {decoded_n} decoded transmissions{}",
                100.0 * share("share_pct").unwrap_or(0.0),
                if mode == "dmr" {
                    " (talker alias: check that it is the station's own callsign, not a user's)"
                } else {
                    ""
                }
            ),
        )
    } else if cs.inband_id != InbandId::Off
        && decoded_n >= 20
        && share("share_pct").unwrap_or(0.0) < 0.5
    {
        (
            InbandId::Off,
            format!(
                "on, but only {:.0} % of {decoded_n} decoded transmissions name the station: it doesn't identify in-band",
                100.0 * share("share_pct").unwrap_or(0.0)
            ),
        )
    } else {
        (
            cs.inband_id,
            format!(
                "{} of {decoded_n} decoded transmissions name the station in-band: not every one",
                inband.map_or(0, |m| m.count)
            ),
        )
    };
    push(
        "id.inband_id",
        json!(cs.inband_id.as_str()),
        json!(ib.as_str()),
        basis,
        confidence(
            days,
            usize::try_from(decoded_n).unwrap_or(usize::MAX),
            MIN_ID_GAPS,
        ),
    );
    // max_tx_without_id_s: the rule's 10 min. An in-band-only station keeps it too:
    // with the recommended inband_id the live detector counts its ID (decision 40).
    let (lim, basis) = if inband_every && cw_n < 3 {
        (
            600,
            format!(
                "Part 97.119(a), with id.inband_id = \"{}\" counting the in-band ID: {} of {} traffic transmissions \
                 ended more than 600 s after an ID, in {} communication(s)",
                ib.as_str(),
                any.transmissions_over_limit,
                any.tx_since_id_s.n,
                any.runs_over_limit.len()
            ),
        )
    } else {
        (
            600,
            format!(
                "Part 97.119(a); {} of {} traffic transmissions ended more than 600 s after an ID, in {} communication(s)",
                any.transmissions_over_limit,
                any.tx_since_id_s.n,
                any.runs_over_limit.len()
            ),
        )
    };
    push(
        "id.max_tx_without_id_s",
        json!(cs.max_tx_without_id_s),
        json!(lim),
        basis,
        confidence(days, 1, 1),
    );
    // Beacons (DMR only).
    if mode == "dmr" {
        let b = beacon.map_or(0, |m| m.count);
        let per_day = beacon.and_then(|m| m.per_day).unwrap_or(0.0);
        let regular =
            beacon.is_some_and(|m| matches!(m.class, IdClass::FixedInterval | IdClass::Deferred));
        let (on, basis) = if regular {
            (
                true,
                format!("{b} beacons with a steady period ({per_day:.1}/day)"),
            )
        } else if b == 0 && days >= 1.0 {
            (false, "no beacon-like bursts in a day or more: the heuristic can only mislabel short carriers".into())
        } else {
            (
                cs.beacon,
                format!("{b} beacon-like bursts without a steady period"),
            )
        };
        push(
            "id.beacon",
            json!(cs.beacon),
            json!(on),
            basis,
            confidence(days, b, MIN_ID_GAPS),
        );
    }
    // Squelch.
    let isolated_per_day = if days > 0.0 {
        isolated.len() as f64 / days
    } else {
        0.0
    };
    let short_snr = rf.snr_db_short_carriers.p50;
    let dec_p1 = rf.snr_db_decoded.min;
    let cur = f64::from(cs.squelch_db);
    let (sq, basis) = match (short_snr, dec_p1) {
        (Some(ss), dec) if isolated_per_day > 20.0 && ss < cur + 4.0 => {
            let up = (cur + 3.0).min(dec.map_or(40.0, |d| d - 6.0)).max(cur);
            (
                up,
                format!(
                    "{isolated_per_day:.0} isolated short carriers a day at {ss:.1} dB SNR (p50): likely falsing"
                ),
            )
        }
        (_, Some(d)) if d < cur + 3.0 => (
            (d - 3.0).max(3.0).min(cur),
            format!("the weakest decoded call was {d:.1} dB over the floor, close to the squelch"),
        ),
        (_, d) => (
            cur,
            format!(
                "decoded calls from {} dB SNR; {isolated_per_day:.1} isolated short carriers a day",
                d.map_or_else(|| "?".to_string(), |x| format!("{x:.1}"))
            ),
        ),
    };
    push(
        "channel.squelch_db",
        json!(cur),
        json!((sq * 2.0).round() / 2.0),
        basis,
        confidence(days, rf.snr_db_decoded.n, 50),
    );
    out
}

fn alert_recs(d: &Durations, rf: &Rf, days: f64) -> Vec<Rec> {
    let mut out = Vec::new();
    // Stuck carrier: above the longest legitimate transmission, never below 180 s.
    let longest = d.calls_s.p99.unwrap_or(0.0);
    let stuck = ceil_to((longest * 1.25).max(180.0), 30.0);
    out.push(Rec {
        key: "RFWatchStuckCarrier (rfwatch_carrier_undecoded_seconds >)".into(),
        current: json!(180),
        suggested: json!(stuck as u32),
        basis: format!(
            "traffic p99 {:.0} s, max {:.0} s (the max may itself be a stuck TX)",
            longest,
            d.calls_s.max.unwrap_or(0.0)
        ),
        confidence: confidence(days, d.calls_s.n, 200),
    });
    // Frequency offset: warn above the usual spread, but an off-centre median is a calibration job.
    if let (Some(p50), Some(p99), Some(min)) = (rf.cfo_hz.p50, rf.cfo_hz.p99, rf.cfo_hz.min) {
        let spread = (p99 - p50).abs().max((p50 - min).abs());
        let warn = ceil_to((p50.abs() + spread + 500.0).max(1_000.0), 100.0).min(3_000.0);
        let mut basis = format!("carrier offset p50 {p50:.0} Hz, spread to {spread:.0} Hz");
        if p50.abs() > 300.0 && rf.ppm_fine.is_none_or(|f| f == 0.0) {
            let _ = write!(
                basis,
                "; the median is {p50:.0} Hz off with no sdr.ppm_fine: run `rfwatch calibrate` first (ppm {})",
                rf.ppm
                    .map_or_else(|| "?".to_string(), |p| format!("{p:.0}"))
            );
        }
        out.push(Rec {
            key: "RFWatchFrequencyOffset warning (abs median cfo >, Hz)".into(),
            current: json!(1500),
            suggested: json!(warn as u32),
            basis,
            confidence: confidence(days, rf.cfo_hz.n, 200),
        });
    }
    // Clipping: the threshold stays; sustained clipping is a gain problem.
    if let Some(p99) = rf.clip_pct.p99 {
        let basis = if p99 > 0.1 {
            format!(
                "clipping p99 {p99:.3} % per snapshot: lower sdr.gain_db rather than the threshold"
            )
        } else {
            format!("clipping p99 {p99:.3} %, well under 0.1 %")
        };
        out.push(Rec {
            key: "RFWatchADCClipping (clipped share >, %)".into(),
            current: json!(0.1),
            suggested: json!(0.1),
            basis,
            confidence: confidence(days, rf.clip_pct.n, 500),
        });
    }
    // Decoder down: blips shorter than `for:` are restarts.
    if rf.decoder_up_pct.is_some() {
        let short_runs = rf.decoder_down_runs.iter().filter(|r| r.1 <= 1).count();
        out.push(Rec {
            key: "RFWatchDecoderDown for:".into(),
            current: json!("5m"),
            suggested: json!("5m"),
            basis: format!(
                "decoder up {:.1} % of snapshots; {} down run(s), {short_runs} of a single snapshot",
                rf.decoder_up_pct.unwrap_or(0.0),
                rf.decoder_down_runs.len()
            ),
            confidence: confidence(days, 1, 1),
        });
    }
    if let Some(p99) = rf.stream_lag_s.p99 {
        out.push(Rec {
            key: "RFWatchStreamLagGrowing for:".into(),
            current: json!("15m"),
            suggested: json!("15m"),
            basis: format!(
                "stream lag p99 {p99:.1} s, max {:.1} s",
                rf.stream_lag_s.max.unwrap_or(0.0)
            ),
            confidence: confidence(days, rf.stream_lag_s.n, 500),
        });
    }
    out
}
