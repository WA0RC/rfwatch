//! Query side of the event history: a bounded ring of events for
//! `/api/v1/history`, its query parameters, and the rolling RF summary behind
//! `/api/v1/rf`.
//!
//! Pure data structures; the HTTP layer only parses the query string and
//! serializes what these return.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};

use crate::event::Event;
use crate::timefmt::rfc3339;

/// Events that go into the query history.
pub const LOGGED: &[&str] = &[
    "rf_end",
    "cw_id",
    "call",
    "id_overdue",
    "id_ok",
    "gt_missing",
    "gt_unexpected",
    "id_gap",
    "id_gap_end",
];
/// Values accepted by `kind=`.
pub const KINDS: &[&str] = &[
    "call",
    "cw_id",
    "beacon",
    "carrier",
    "id",
    "gt_missing",
    "gt_unexpected",
    "id_gap",
];
/// Ground-truth mismatch events (FR-16): their own `kind=`, no RF measurements.
pub const GROUNDTRUTH_KINDS: &[&str] = &["gt_missing", "gt_unexpected"];
/// Default and maximum rows per `/api/v1/history` page.
pub const HISTORY_LIMIT_DEFAULT: usize = 500;
pub const HISTORY_LIMIT_MAX: usize = 5_000;
/// RF samples kept for `/api/v1/rf` and its `n=` bounds.
pub const RF_KEEP: usize = 500;
pub const RF_N_DEFAULT: usize = 20;

/// The query kind of a logged event: `rf_end` → its `kind`, `id_overdue`/`id_ok` → `id`,
/// `id_gap`/`id_gap_end` → `id_gap`, `cw_id` and `call` → themselves.
#[must_use]
pub fn kind_of(e: &Event) -> Option<&str> {
    match e.event.as_str() {
        "rf_end" => e.fields.get("kind").and_then(Value::as_str),
        "id_overdue" | "id_ok" => Some("id"),
        "id_gap_end" => Some("id_gap"),
        other => Some(other),
    }
}

/// Bounded, oldest-first event ring with monotonically increasing sequence numbers.
#[derive(Debug)]
pub struct EventLog {
    cap: usize,
    next_seq: u64,
    dropped: u64,
    rows: VecDeque<(u64, Event)>,
}

/// Parsed `/api/v1/history` query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistoryQuery {
    pub since: Option<f64>,
    pub until: Option<f64>,
    /// Empty = all kinds.
    pub kinds: Vec<String>,
    pub min_dur_s: Option<f64>,
    /// Cursor: only rows with `seq > after`.
    pub after: Option<u64>,
    pub limit: usize,
    /// Only this channel's events (plus stream events without a channel); `None` =
    /// every channel. `parse` leaves it `None`: the web layer resolves `channel=`
    /// against the configured names (default: the first channel).
    pub channel: Option<String>,
}

impl EventLog {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            next_seq: 1,
            dropped: 0,
            rows: VecDeque::new(),
        }
    }

    /// Keep `e` if it is one of the [`LOGGED`] events.
    pub fn record(&mut self, e: &Event) {
        if !LOGGED.contains(&e.event.as_str()) {
            return;
        }
        self.rows.push_back((self.next_seq, e.clone()));
        self.next_seq += 1;
        while self.rows.len() > self.cap {
            self.rows.pop_front();
            self.dropped += 1;
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// One page of matching rows, oldest first, with retention info.
    #[must_use]
    pub fn query(&self, q: &HistoryQuery) -> Value {
        let oldest = self.rows.front();
        let oldest_ts = oldest.map(|(_, e)| e.ts_unix);
        let first_seq = oldest.map_or(self.next_seq, |(s, _)| *s);
        // Truncated: rows the client asked for may have been evicted.
        let truncated = self.dropped > 0
            && match q.after {
                Some(a) => a + 1 < first_seq,
                None => q.since.is_none_or(|s| oldest_ts.is_none_or(|o| s < o)),
            };
        let mut matched = self.rows.iter().filter(|(seq, e)| {
            q.after.is_none_or(|a| *seq > a)
                && q.channel
                    .as_deref()
                    .is_none_or(|c| e.channel.as_deref().is_none_or(|ec| ec == c))
                && q.since.is_none_or(|s| e.ts_unix >= s)
                && q.until.is_none_or(|u| e.ts_unix < u)
                && (q.kinds.is_empty()
                    || kind_of(e).is_some_and(|k| q.kinds.iter().any(|x| x == k)))
                && q.min_dur_s.is_none_or(|m| {
                    e.fields
                        .get("dur")
                        .and_then(Value::as_f64)
                        .is_some_and(|d| d >= m)
                })
        });
        let page: Vec<&(u64, Event)> = matched.by_ref().take(q.limit).collect();
        let more = matched.next().is_some();
        let rows: Vec<Value> = page
            .iter()
            .map(|(seq, e)| {
                let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
                if let Value::Object(m) = &mut v {
                    m.insert("seq".into(), json!(seq));
                }
                v
            })
            .collect();
        let next = if more {
            page.last().map(|(s, _)| *s)
        } else {
            None
        };
        json!({
            "oldest": oldest_ts.map(rfc3339),
            "oldest_seq": oldest.map(|(s, _)| s),
            "retained": self.rows.len(),
            "capacity": self.cap,
            "dropped": self.dropped,
            "truncated": truncated,
            "count": rows.len(),
            "next": next,
            "rows": rows,
        })
    }
}

/// Parse a time as Unix seconds (`1798200000`, `1798200000.5`) or RFC 3339
/// (`2026-12-25T12:00:00Z`, `...T06:00:00.250-06:00`).
#[must_use]
pub fn parse_time(s: &str) -> Option<f64> {
    if let Ok(v) = s.parse::<f64>() {
        return v.is_finite().then_some(v);
    }
    let bytes = s.as_bytes();
    let seps = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if bytes.len() < 20
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || seps.iter().any(|(i, c)| bytes[*i] != *c)
    {
        return None;
    }
    let field = |from: usize, to: usize| s.get(from..to).and_then(num_str);
    let (year, month, day) = (field(0, 4)?, field(5, 7)?, field(8, 10)?);
    let (hour, minute, second) = (field(11, 13)?, field(14, 16)?, field(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = s.get(19..)?;
    let mut frac = 0.0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        frac = format!("0.{}", &after_dot[..digits]).parse().ok()?;
        rest = &after_dot[digits..];
    }
    let offset = utc_offset_s(rest)?;
    let days = days_from_civil(year, month, day);
    let unix = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    Some(unix as f64 + frac)
}

/// `Z` or `±HH:MM` → seconds east of UTC.
fn utc_offset_s(t: &str) -> Option<i64> {
    if t == "Z" || t == "z" {
        return Some(0);
    }
    let sign = match t.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    if t.len() != 6 || t.as_bytes()[3] != b':' {
        return None;
    }
    let hours = t.get(1..3).and_then(num_str)?;
    let minutes = t.get(4..6).and_then(num_str)?;
    (hours <= 23 && minutes <= 59).then_some(sign * (hours * 3600 + minutes * 60))
}

fn num_str(t: &str) -> Option<i64> {
    if t.is_empty() || !t.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse().ok()
}

/// Howard Hinnant's civil-to-days algorithm (inverse of `timefmt::civil_from_days`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A bad query parameter; becomes HTTP 400 with `{"error": ...}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadParam(pub String);

fn bad(msg: impl Into<String>) -> BadParam {
    BadParam(msg.into())
}

fn reject_unknown(params: &BTreeMap<String, String>, known: &[&str]) -> Result<(), BadParam> {
    match params.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(bad(format!(
            "unknown parameter '{k}' (accepted: {})",
            known.join(", ")
        ))),
        None => Ok(()),
    }
}

fn int_param(
    params: &BTreeMap<String, String>,
    key: &str,
    range: std::ops::RangeInclusive<usize>,
    default: usize,
) -> Result<usize, BadParam> {
    match params.get(key) {
        None => Ok(default),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if range.contains(&n) => Ok(n),
            _ => Err(bad(format!(
                "{key} must be an integer {}-{}",
                range.start(),
                range.end()
            ))),
        },
    }
}

fn kinds_param(params: &BTreeMap<String, String>) -> Result<Vec<String>, BadParam> {
    let Some(v) = params.get("kind") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for k in v.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        if !KINDS.contains(&k) {
            return Err(bad(format!(
                "unknown kind '{k}' (accepted: {})",
                KINDS.join(", ")
            )));
        }
        out.push(k.to_string());
    }
    if out.is_empty() {
        return Err(bad("kind is empty"));
    }
    Ok(out)
}

impl HistoryQuery {
    /// Validate `/api/v1/history` parameters.
    pub fn parse(params: &BTreeMap<String, String>) -> Result<Self, BadParam> {
        reject_unknown(
            params,
            &[
                "since",
                "until",
                "kind",
                "min_dur_s",
                "after",
                "limit",
                "channel",
            ],
        )?;
        let time = |key: &str| -> Result<Option<f64>, BadParam> {
            params
                .get(key)
                .map(|v| {
                    parse_time(v).ok_or_else(|| {
                        bad(format!("{key} must be RFC 3339 or Unix seconds, got '{v}'"))
                    })
                })
                .transpose()
        };
        let since = time("since")?;
        let until = time("until")?;
        if let (Some(s), Some(u)) = (since, until)
            && u < s
        {
            return Err(bad("until is before since"));
        }
        let min_dur_s = params
            .get("min_dur_s")
            .map(|v| match v.parse::<f64>() {
                Ok(d) if d.is_finite() && d >= 0.0 => Ok(d),
                _ => Err(bad("min_dur_s must be a number >= 0")),
            })
            .transpose()?;
        let after = params
            .get("after")
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| bad("after must be a sequence number (the previous page's next)"))
            })
            .transpose()?;
        Ok(Self {
            since,
            until,
            kinds: kinds_param(params)?,
            min_dur_s,
            after,
            limit: int_param(
                params,
                "limit",
                1..=HISTORY_LIMIT_MAX,
                HISTORY_LIMIT_DEFAULT,
            )?,
            channel: None,
        })
    }
}

/// Parsed `/api/v1/rf` query.
#[derive(Debug, Clone, PartialEq)]
pub struct RfQuery {
    pub n: usize,
    pub kinds: Vec<String>,
}

impl RfQuery {
    pub fn parse(params: &BTreeMap<String, String>) -> Result<Self, BadParam> {
        reject_unknown(params, &["n", "kind", "channel"])?;
        let kinds = kinds_param(params)?;
        if let Some(k) = kinds
            .iter()
            .find(|k| *k == "id" || *k == "id_gap" || GROUNDTRUTH_KINDS.contains(&k.as_str()))
        {
            return Err(bad(format!("kind={k} has no RF measurements")));
        }
        Ok(Self {
            n: int_param(params, "n", 1..=RF_KEEP, RF_N_DEFAULT)?,
            kinds,
        })
    }
}

/// RF measurements of one finished transmission.
#[derive(Debug, Clone, PartialEq)]
pub struct RfSample {
    pub ts: f64,
    pub kind: &'static str,
    pub cfo_hz: Option<f64>,
    pub rssi_dbfs: f64,
    pub snr_db: f64,
}

/// `{count, last, median, p95}` of a series (nearest-rank p95), values rounded to 0.1.
#[must_use]
pub fn summary(values: &[f64]) -> Value {
    let r = |v: f64| (v * 10.0).round() / 10.0;
    let Some(&last) = values.last() else {
        return json!({ "count": 0, "last": null, "median": null, "p95": null });
    };
    let mut s = values.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    let median = if n % 2 == 1 {
        s[n / 2]
    } else {
        f64::midpoint(s[n / 2 - 1], s[n / 2])
    };
    let rank = (0.95 * n as f64).ceil() as usize;
    let p95 = s[rank.clamp(1, n) - 1];
    json!({ "count": n, "last": r(last), "median": r(median), "p95": r(p95) })
}

/// The `/api/v1/rf` body for the newest `q.n` matching samples.
#[must_use]
pub fn rf_summary(samples: &VecDeque<RfSample>, q: &RfQuery, freq_hz: u64, ppm: i32) -> Value {
    let mut picked: Vec<&RfSample> = samples
        .iter()
        .rev()
        .filter(|s| q.kinds.is_empty() || q.kinds.iter().any(|k| k == s.kind))
        .take(q.n)
        .collect();
    picked.reverse(); // oldest first, so `last` is the newest
    let cfo: Vec<f64> = picked.iter().filter_map(|s| s.cfo_hz).collect();
    let rssi: Vec<f64> = picked.iter().map(|s| s.rssi_dbfs).collect();
    let snr: Vec<f64> = picked.iter().map(|s| s.snr_db).collect();
    json!({
        "freq_hz": freq_hz,
        "ppm": ppm,
        "n": q.n,
        "count": picked.len(),
        "first": picked.first().map(|s| rfc3339(s.ts)),
        "last": picked.last().map(|s| rfc3339(s.ts)),
        "cfo_hz": summary(&cfo),
        "rssi_dbfs": summary(&rssi),
        "snr_db": summary(&snr),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Labels;

    fn labels() -> Labels {
        Labels {
            station: "t".into(),
            channel: None,
            site: "s".into(),
            mode: "dmr".into(),
        }
    }
    fn rf_end(t: f64, kind: &str, dur: f64) -> Event {
        Event::new(&labels(), "rf_end", t)
            .with("kind", kind)
            .with("dur", dur)
    }
    fn params(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }
    fn q(kv: &[(&str, &str)]) -> HistoryQuery {
        HistoryQuery::parse(&params(kv)).unwrap()
    }
    fn seqs(v: &Value) -> Vec<u64> {
        v["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["seq"].as_u64().unwrap())
            .collect()
    }

    fn sample_log() -> EventLog {
        let mut l = EventLog::new(100);
        l.record(&rf_end(100.0, "carrier", 200.0)); // 1
        l.record(&Event::new(&labels(), "cw_id", 110.0).with("text", "NZ0P")); // 2
        l.record(&rf_end(112.0, "cw_id", 3.0)); // 3
        l.record(&Event::new(&labels(), "rf_start", 115.0)); // not logged
        l.record(&rf_end(120.0, "beacon", 3.0)); // 4
        l.record(&Event::new(&labels(), "id_overdue", 130.0).with("id_kind", "cw")); // 5
        l.record(&Event::new(&labels(), "call", 140.0)); // 6
        l.record(&rf_end(150.0, "carrier", 5.0)); // 7
        l
    }

    #[test]
    fn filters_by_time_kind_and_duration() {
        let l = sample_log();
        assert_eq!(l.len(), 7);
        assert_eq!(seqs(&l.query(&q(&[]))), [1, 2, 3, 4, 5, 6, 7]);
        // since inclusive, until exclusive
        assert_eq!(
            seqs(&l.query(&q(&[("since", "112"), ("until", "140")]))),
            [3, 4, 5]
        );
        assert_eq!(seqs(&l.query(&q(&[("kind", "cw_id")]))), [2, 3]);
        assert_eq!(seqs(&l.query(&q(&[("kind", "beacon,id")]))), [4, 5]);
        assert_eq!(seqs(&l.query(&q(&[("kind", "call")]))), [6]);
        assert_eq!(
            seqs(&l.query(&q(&[("kind", "carrier"), ("min_dur_s", "180")]))),
            [1]
        );
        let v = l.query(&q(&[("kind", "beacon")]));
        assert_eq!(v["rows"][0]["event"], "rf_end");
        assert_eq!(v["rows"][0]["station"], "t");
        assert_eq!(v["oldest"], "1970-01-01T00:01:40.000Z");
        assert_eq!(v["truncated"], false);
    }

    #[test]
    fn groundtruth_events_are_kept_and_filtered_by_their_name() {
        let mut l = sample_log();
        l.record(&Event::new(&labels(), "gt_missing", 160.0).with("gt_kind", "network_call")); // 8
        l.record(&Event::new(&labels(), "gt_unexpected", 170.0).with("rf_kind", "carrier")); // 9
        assert_eq!(seqs(&l.query(&q(&[("kind", "gt_missing")]))), [8]);
        assert_eq!(
            seqs(&l.query(&q(&[("kind", "gt_missing,gt_unexpected")]))),
            [8, 9]
        );
        assert_eq!(seqs(&l.query(&q(&[("kind", "carrier")]))), [1, 7]);
        assert!(RfQuery::parse(&params(&[("kind", "gt_missing")])).is_err());
    }

    #[test]
    fn filters_by_channel_keeping_stream_events() {
        let lab = |c: Option<&str>| Labels {
            channel: c.map(str::to_string),
            ..labels()
        };
        let mut l = EventLog::new(100);
        l.record(&Event::new(&lab(Some("a")), "rf_end", 1.0).with("kind", "carrier")); // 1
        l.record(&Event::new(&lab(Some("b")), "rf_end", 2.0).with("kind", "carrier")); // 2
        l.record(&Event::new(&lab(None), "call", 3.0)); // 3, no channel
        l.record(&Event::new(&lab(Some("b")), "gt_missing", 4.0)); // 4
        let on = |c: Option<&str>| HistoryQuery {
            channel: c.map(str::to_string),
            ..q(&[])
        };
        assert_eq!(seqs(&l.query(&on(None))), [1, 2, 3, 4]);
        assert_eq!(seqs(&l.query(&on(Some("a")))), [1, 3]);
        assert_eq!(seqs(&l.query(&on(Some("b")))), [2, 3, 4]);
        // The cursor stays the global sequence number.
        let p = l.query(&HistoryQuery {
            limit: 1,
            ..on(Some("b"))
        });
        assert_eq!((seqs(&p), p["next"].as_u64()), (vec![2], Some(2)));
        assert_eq!(
            q(&[("channel", "b")]).channel,
            None,
            "resolved by the web layer"
        );
    }

    #[test]
    fn paginates_with_cursor() {
        let l = sample_log();
        let p1 = l.query(&q(&[("limit", "3")]));
        assert_eq!(seqs(&p1), [1, 2, 3]);
        assert_eq!(p1["next"], 3);
        let p2 = l.query(&q(&[("limit", "3"), ("after", "3")]));
        assert_eq!(seqs(&p2), [4, 5, 6]);
        let p3 = l.query(&q(&[("limit", "3"), ("after", "6")]));
        assert_eq!(seqs(&p3), [7]);
        assert_eq!(p3["next"], Value::Null);
        // Exactly a full page: no next.
        assert_eq!(l.query(&q(&[("limit", "7")]))["next"], Value::Null);
        // Cursor with a filter skips non-matching rows.
        let k = l.query(&q(&[("kind", "carrier"), ("limit", "1")]));
        assert_eq!((seqs(&k), k["next"].as_u64()), (vec![1], Some(1)));
        let k = l.query(&q(&[("kind", "carrier"), ("limit", "1"), ("after", "1")]));
        assert_eq!(seqs(&k), [7]);
    }

    #[test]
    fn reports_truncation_when_ring_is_full() {
        let mut l = EventLog::new(3);
        for i in 0..5 {
            l.record(&rf_end(f64::from(i) * 10.0, "carrier", 1.0));
        }
        let v = l.query(&q(&[]));
        assert_eq!(seqs(&v), [3, 4, 5]);
        assert_eq!(v["oldest"], rfc3339(20.0));
        assert_eq!(v["dropped"], 2);
        assert_eq!(v["truncated"], true);
        // A window that starts inside retention is complete.
        assert_eq!(l.query(&q(&[("since", "20")]))["truncated"], false);
        assert_eq!(l.query(&q(&[("since", "5")]))["truncated"], true);
        // A cursor whose next row was evicted is truncated; one still in range is not.
        assert_eq!(l.query(&q(&[("after", "1")]))["truncated"], true);
        assert_eq!(l.query(&q(&[("after", "2")]))["truncated"], false);
        assert_eq!(v["capacity"], 3);
    }

    #[test]
    fn parses_times() {
        assert_eq!(parse_time("1798200000.5"), Some(1_798_200_000.5));
        assert_eq!(
            parse_time("2026-12-25T12:00:00.500Z"),
            Some(1_798_200_000.5)
        );
        assert_eq!(
            parse_time("2026-12-25T06:00:00-06:00"),
            Some(1_798_200_000.0)
        );
        assert_eq!(parse_time("2000-02-29T00:00:00Z"), Some(951_782_400.0));
        for t in [
            "",
            "yesterday",
            "2026-12-25",
            "2026-12-25T12:00:00",
            "2026-13-01T00:00:00Z",
            "2026-12-25T12:00:00+0600",
            "NaN",
            "inf",
        ] {
            assert_eq!(parse_time(t), None, "{t}");
        }
        // Round trip with the formatter.
        assert_eq!(
            parse_time(&rfc3339(1_798_212_345.678)),
            Some(1_798_212_345.678)
        );
    }

    #[test]
    fn validates_params() {
        let e = |kv: &[(&str, &str)]| HistoryQuery::parse(&params(kv)).unwrap_err().0;
        assert!(e(&[("kind", "dmr_beacon")]).contains("unknown kind"));
        assert!(e(&[("kind", ",")]).contains("empty"));
        assert!(e(&[("limit", "0")]).contains("limit"));
        assert!(e(&[("limit", "5001")]).contains("limit"));
        assert!(e(&[("limit", "x")]).contains("limit"));
        assert!(e(&[("since", "soon")]).contains("since"));
        assert!(e(&[("since", "20"), ("until", "10")]).contains("before"));
        assert!(e(&[("min_dur_s", "-1")]).contains("min_dur_s"));
        assert!(e(&[("after", "-1")]).contains("after"));
        assert!(e(&[("offset", "1")]).contains("unknown parameter"));
        assert_eq!(q(&[]).limit, HISTORY_LIMIT_DEFAULT);
        assert_eq!(
            q(&[("kind", " beacon , cw_id ")]).kinds,
            ["beacon", "cw_id"]
        );
        assert!(RfQuery::parse(&params(&[("n", "501")])).is_err());
        assert!(RfQuery::parse(&params(&[("kind", "id")])).is_err());
        assert_eq!(RfQuery::parse(&params(&[])).unwrap().n, RF_N_DEFAULT);
    }

    #[test]
    fn rf_summary_stats() {
        let mut s = VecDeque::new();
        for i in 0..20 {
            s.push_back(RfSample {
                ts: f64::from(i),
                kind: if i % 2 == 0 { "beacon" } else { "call" },
                cfo_hz: (i != 19).then_some(f64::from(i) * 10.0),
                rssi_dbfs: -40.0 - f64::from(i),
                snr_db: 30.0,
            });
        }
        let all = rf_summary(
            &s,
            &RfQuery {
                n: 20,
                kinds: vec![],
            },
            438_650_000,
            -2,
        );
        assert_eq!(all["count"], 20);
        assert_eq!(all["ppm"], -2);
        assert_eq!(all["cfo_hz"]["count"], 19);
        assert_eq!(all["cfo_hz"]["last"], 180.0);
        assert_eq!(all["cfo_hz"]["median"], 90.0);
        assert_eq!(all["cfo_hz"]["p95"], 180.0);
        assert_eq!(all["rssi_dbfs"]["last"], -59.0);
        assert_eq!(all["rssi_dbfs"]["p95"], -41.0);
        assert_eq!(all["snr_db"]["median"], 30.0);
        let b = rf_summary(
            &s,
            &RfQuery {
                n: 3,
                kinds: vec!["beacon".into()],
            },
            0,
            0,
        );
        assert_eq!(b["count"], 3);
        assert_eq!(b["first"], rfc3339(14.0));
        assert_eq!(b["cfo_hz"]["median"], 160.0);
        let none = rf_summary(
            &VecDeque::new(),
            &RfQuery {
                n: 5,
                kinds: vec![],
            },
            0,
            0,
        );
        assert_eq!(none["cfo_hz"]["last"], Value::Null);
    }
}
