//! "Transmitting without an ID" detector (decision 37).
//!
//! Part 97.119(a) asks for an ID at the end of each communication and at least
//! every 10 minutes during it. The ID learners (`rfwatch-learn`) judge whether a
//! *periodic* ID came on time; they can't say that a station kept transmitting
//! 18 minutes after its last ID because its modem deferred the ID behind
//! network traffic. This tracker can:
//!
//! - A **run** (one communication) starts with the first transmission after an
//!   ID, or after `idle_s` without a transmission, and ends at the next ID or
//!   after `idle_s` of silence.
//! - Its **clock** starts at the last ID when the run began within `idle_s` of
//!   it (the communication continues), else at the run's first transmission (a
//!   new communication, whose ID is due at its end or 10 minutes in). Before the
//!   first ID since start-up the clock starts at the run's first transmission, a
//!   lower bound.
//! - A transmission that ends more than `limit_s` after the clock start makes
//!   the run an ID gap: one `id_gap` per run, then one `id_gap_end` when an ID
//!   comes (`reason = "id"`) or the run goes idle (`reason = "idle"`).
//!
//! - The **carrier on the air** counts too, with the current time as its end,
//!   once it has been up for [`ON_AIR_GRACE_S`] (longer than a CW ID or a
//!   beacon, which may still turn out to be the ID) and unless an ID was heard
//!   on it: one hour-long carrier reports its `id_gap` when it crosses the
//!   limit, not when it drops (decision 45, #80).
//!
//! What counts as an ID is the caller's choice (decoded CW that matches the
//! callsign; optionally unmatched plausible CW and DMR beacons). Pure and
//! clock-free like the rest of the monitor: every call takes the time.

use serde_json::{Map, Value, json};

use crate::timefmt::rfc3339;

/// Seconds a carrier must be on the air before it counts as a transmission
/// without an ID (decision 45): a CW ID or a DMR beacon is shorter, so the
/// carrier that turns out to be the ID never flags while it is told apart.
pub const ON_AIR_GRACE_S: f64 = 30.0;

/// The carrier on the air, not yet reported by [`IdGap::on_tx`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct OnAir {
    start: f64,
    /// Set once the carrier dropped (it may still wait for its decode).
    end: Option<f64>,
}

/// Settings of one channel's tracker (`[id]` / `[channel.id]`).
#[derive(Debug, Clone, PartialEq)]
pub struct IdGapConfig {
    /// `max_tx_without_id_s`.
    pub limit_s: f64,
    /// `id_gap_idle_s`.
    pub idle_s: f64,
    /// ID kinds that reset the clock, for the API (`cw`, `cw_unmatched`, `beacon`).
    pub id_kinds: Vec<&'static str>,
}

/// One communication since the last ID.
#[derive(Debug, Clone, PartialEq)]
struct Run {
    /// Start of its first transmission.
    start: f64,
    /// Where the clock started: the last ID or `start`.
    clock: f64,
    clock_from: &'static str,
    /// End of its latest transmission.
    last_end: f64,
    transmissions: u64,
    airtime_s: f64,
    /// Transmissions that ended past the limit.
    over: u64,
    /// Clock reading at the end of the latest transmission.
    since_s: f64,
    max_since_s: f64,
    /// An `id_gap` was reported for this run.
    flagged: bool,
}

/// What the tracker reports: an event name, its time and fields.
#[derive(Debug, Clone, PartialEq)]
pub struct GapReport {
    pub name: &'static str,
    pub t: f64,
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct IdGap {
    cfg: IdGapConfig,
    last_id: Option<(f64, &'static str)>,
    run: Option<Run>,
    on_air: Option<OnAir>,
    gaps: u64,
}

impl IdGap {
    #[must_use]
    pub fn new(cfg: IdGapConfig) -> Self {
        Self {
            cfg,
            last_id: None,
            run: None,
            on_air: None,
            gaps: 0,
        }
    }

    /// A carrier came up at `start`.
    pub fn carrier_start(&mut self, start: f64) {
        self.on_air = Some(OnAir { start, end: None });
    }

    /// The carrier on the air dropped at `end`; it counts up to `end` until
    /// [`Self::on_tx`] (or an ID) reports it.
    pub fn carrier_end(&mut self, end: f64) {
        if let Some(a) = &mut self.on_air {
            a.end = Some(end);
        }
    }

    /// Clock start and source for a transmission beginning at `s`.
    fn clock_for(&self, s: f64) -> (f64, &'static str) {
        match &self.run {
            Some(r) if s - r.last_end <= self.cfg.idle_s => (r.clock, r.clock_from),
            _ => match self.last_id {
                Some((l, _)) if s - l <= self.cfg.idle_s => (l, "id"),
                _ => (s, "run_start"),
            },
        }
    }

    /// The carrier on the air, if it counts now: (its start, reading time, clock, clock source).
    fn live(&self, now: f64) -> Option<(f64, f64, f64, &'static str)> {
        let a = self.on_air?;
        let t = a.end.map_or(now, |e| e.min(now));
        if t - a.start < ON_AIR_GRACE_S || self.last_id.is_some_and(|(l, _)| a.start < l) {
            return None;
        }
        let (clock, from) = self.clock_for(a.start);
        Some((a.start, t, clock, from))
    }

    /// `true` if an ID of `kind` (`cw`, `cw_unmatched`, `beacon`) resets the clock.
    #[must_use]
    pub fn counts(&self, kind: &str) -> bool {
        self.cfg.id_kinds.contains(&kind)
    }

    /// `id_gap` events reported so far (`rfwatch_id_gap_total`).
    #[must_use]
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// `rfwatch_tx_since_id_seconds`: clock reading at the end of the latest
    /// transmission of the open run, or at `now` while a carrier of it counts
    /// on the air (decision 45); 0 when no run is open.
    #[must_use]
    pub fn since_s(&self, now: f64) -> f64 {
        match self.live(now) {
            Some((_, t, clock, _)) => (t - clock).max(0.0),
            None => self.run.as_ref().map_or(0.0, |r| r.since_s),
        }
    }

    /// An ID of `kind` at `t`: ends the run.
    pub fn on_id(&mut self, t: f64, kind: &'static str) -> Option<GapReport> {
        if self.last_id.is_some_and(|(l, _)| t < l) {
            return None; // out of order; the newer ID already reset the clock
        }
        if self
            .last_id
            .is_some_and(|(l, k)| k == kind && (t - l).abs() < 1e-9)
        {
            return None; // the same ID again (an in-band ID seen on air, then at the carrier's end)
        }
        // An ID heard on the carrier after it came up: that carrier carried
        // the ID and doesn't extend the run (an in-band ID at its start does).
        if self.on_air.is_some_and(|a| a.start < t) {
            self.on_air = None;
        }
        let report = self.close(t, "id", Some(kind));
        self.last_id = Some((t, kind));
        report
    }

    /// A transmission from `start` to `end` (seconds of carrier `airtime_s`)
    /// that carried no ID.
    pub fn on_tx(&mut self, start: f64, end: f64, airtime_s: f64) -> Vec<GapReport> {
        let mut out = Vec::new();
        if self.on_air.is_some_and(|a| start >= a.start) {
            self.on_air = None; // reported now
        }
        if self.last_id.is_some_and(|(l, _)| end <= l) {
            return out; // ended before the ID that has already reset the clock
        }
        if self
            .run
            .as_ref()
            .is_some_and(|r| start - r.last_end > self.cfg.idle_s)
        {
            let at = self
                .run
                .as_ref()
                .map_or(start, |r| r.last_end + self.cfg.idle_s);
            out.extend(self.close(at, "idle", None));
        }
        let idle_s = self.cfg.idle_s;
        let last_id = self.last_id;
        let run = self.run.get_or_insert_with(|| {
            let (clock, clock_from) = match last_id {
                Some((l, _)) if start - l <= idle_s => (l, "id"),
                _ => (start, "run_start"),
            };
            Run {
                start,
                clock,
                clock_from,
                last_end: end,
                transmissions: 0,
                airtime_s: 0.0,
                over: 0,
                since_s: 0.0,
                max_since_s: 0.0,
                flagged: false,
            }
        });
        run.transmissions += 1;
        run.airtime_s += airtime_s.max(0.0);
        run.last_end = run.last_end.max(end);
        run.since_s = (end - run.clock).max(0.0);
        run.max_since_s = run.max_since_s.max(run.since_s);
        if run.since_s > self.cfg.limit_s {
            run.over += 1;
            if !run.flagged {
                run.flagged = true;
                self.gaps += 1;
                let mut f = Map::new();
                f.insert("since_id_s".into(), json!(round1(run.since_s)));
                f.insert("limit_s".into(), json!(self.cfg.limit_s));
                f.insert("last_id".into(), json!(last_id.map(|(l, _)| rfc3339(l))));
                f.insert("last_id_kind".into(), json!(last_id.map(|(_, k)| k)));
                f.insert("clock_start".into(), json!(rfc3339(run.clock)));
                f.insert("clock_from".into(), json!(run.clock_from));
                f.insert("run_start".into(), json!(rfc3339(run.start)));
                f.insert("tx_start".into(), json!(rfc3339(start)));
                f.insert("transmissions".into(), json!(run.transmissions));
                f.insert("airtime_s".into(), json!(round1(run.airtime_s)));
                f.insert("on_air".into(), json!(false));
                out.push(GapReport {
                    name: "id_gap",
                    t: end,
                    fields: f,
                });
            }
        }
        out
    }

    /// Periodic check: a run with no transmission for `idle_s` is over (not
    /// while a carrier that began within that time is still on the air), and
    /// a carrier on the air that crosses the limit makes the run an ID gap
    /// (decision 45).
    pub fn tick(&mut self, now: f64) -> Vec<GapReport> {
        let mut out = Vec::new();
        if let Some(r) = &self.run {
            let at = r.last_end + self.cfg.idle_s;
            let held = self
                .on_air
                .is_some_and(|a| a.start <= at && self.last_id.is_none_or(|(l, _)| a.start >= l));
            if now >= at && !held {
                out.extend(self.close(at, "idle", None));
            }
        }
        let Some((s, t, clock, clock_from)) = self.live(now) else {
            return out;
        };
        let limit = self.cfg.limit_s;
        let last_id = self.last_id;
        let run = self.run.get_or_insert(Run {
            start: s,
            clock,
            clock_from,
            last_end: s,
            transmissions: 0,
            airtime_s: 0.0,
            over: 0,
            since_s: 0.0,
            max_since_s: 0.0,
            flagged: false,
        });
        run.max_since_s = run.max_since_s.max(t - clock);
        if run.flagged || t - clock <= limit {
            return out;
        }
        // The first moment the carrier counted past the limit.
        let at = (clock + limit).max(s + ON_AIR_GRACE_S);
        run.flagged = true;
        self.gaps += 1;
        let mut f = Map::new();
        f.insert("since_id_s".into(), json!(round1(at - clock)));
        f.insert("limit_s".into(), json!(limit));
        f.insert("last_id".into(), json!(last_id.map(|(l, _)| rfc3339(l))));
        f.insert("last_id_kind".into(), json!(last_id.map(|(_, k)| k)));
        f.insert("clock_start".into(), json!(rfc3339(run.clock)));
        f.insert("clock_from".into(), json!(run.clock_from));
        f.insert("run_start".into(), json!(rfc3339(run.start)));
        f.insert("tx_start".into(), json!(rfc3339(s)));
        // The finished transmissions and the one on the air.
        f.insert("transmissions".into(), json!(run.transmissions + 1));
        f.insert(
            "airtime_s".into(),
            json!(round1(run.airtime_s + (at - s).max(0.0))),
        );
        f.insert("on_air".into(), json!(true));
        out.push(GapReport {
            name: "id_gap",
            t: at,
            fields: f,
        });
        out
    }

    /// End the open run at `t`; an `id_gap_end` if it was an ID gap.
    fn close(
        &mut self,
        t: f64,
        reason: &'static str,
        kind: Option<&'static str>,
    ) -> Option<GapReport> {
        let run = self.run.take()?;
        if !run.flagged {
            return None;
        }
        let mut f = Map::new();
        f.insert("reason".into(), json!(reason));
        f.insert("id_kind".into(), json!(kind));
        // The gap the ID closed; for an idle end, the worst reading (no ID came).
        let gap = if reason == "id" {
            t - run.clock
        } else {
            run.max_since_s
        };
        f.insert("since_id_s".into(), json!(round1(gap)));
        f.insert("max_since_id_s".into(), json!(round1(run.max_since_s)));
        f.insert("limit_s".into(), json!(self.cfg.limit_s));
        f.insert("clock_start".into(), json!(rfc3339(run.clock)));
        f.insert("clock_from".into(), json!(run.clock_from));
        f.insert("run_start".into(), json!(rfc3339(run.start)));
        f.insert("last_tx_end".into(), json!(rfc3339(run.last_end)));
        f.insert("transmissions".into(), json!(run.transmissions));
        f.insert("over_limit_transmissions".into(), json!(run.over));
        f.insert("airtime_s".into(), json!(round1(run.airtime_s)));
        Some(GapReport {
            name: "id_gap_end",
            t,
            fields: f,
        })
    }

    /// The `tx_since_id` block of `/api/v1/ids`.
    #[must_use]
    pub fn summary(&self, now: f64) -> Value {
        let live = self.live(now);
        // While a carrier of the run is on the air, the run can't go idle.
        let last_end = |r: &Run| live.map_or(r.last_end, |(_, t, _, _)| r.last_end.max(t));
        json!({
            "enabled": true,
            "limit_s": self.cfg.limit_s,
            "idle_s": self.cfg.idle_s,
            "id_kinds": self.cfg.id_kinds,
            "last_id": self.last_id.map(|(l, _)| rfc3339(l)),
            "last_id_kind": self.last_id.map(|(_, k)| k),
            "since_id_s": round1(self.since_s(now)),
            "over_limit": self.since_s(now) > self.cfg.limit_s,
            "on_air": live.is_some(),
            "gaps": self.gaps,
            "run": self.run.as_ref().map(|r| json!({
                "start": rfc3339(r.start),
                "clock_start": rfc3339(r.clock),
                "clock_from": r.clock_from,
                "last_tx_end": rfc3339(r.last_end),
                "transmissions": r.transmissions,
                "airtime_s": round1(r.airtime_s),
                "over_limit_transmissions": r.over,
                "max_since_id_s": round1(r.max_since_s),
                "flagged": r.flagged,
                "ends_in_s": round1((last_end(r) + self.cfg.idle_s - now).max(0.0)),
            })),
        })
    }
}

/// `tx_since_id` for a channel without the detector.
#[must_use]
pub fn disabled_summary() -> Value {
    json!({ "enabled": false })
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0 + 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracker() -> IdGap {
        IdGap::new(IdGapConfig {
            limit_s: 600.0,
            idle_s: 600.0,
            id_kinds: vec!["cw"],
        })
    }

    #[test]
    fn periodic_ids_in_quiet_traffic_never_flag() {
        let mut g = tracker();
        let mut out = Vec::new();
        for i in 0..20 {
            let t = 600.0 * f64::from(i);
            out.extend(g.on_id(t, "cw"));
            // A few calls between IDs, the last ending 590 s after the ID.
            for s in [30.0, 200.0, 560.0] {
                out.extend(g.on_tx(t + s, t + s + 30.0, 30.0));
            }
        }
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(g.gaps(), 0);
        assert!((g.since_s(11_400.0) - 590.0).abs() < 1e-9);
    }

    #[test]
    fn busy_run_flags_once_and_ends_at_the_next_id() {
        let mut g = tracker();
        assert!(g.on_id(100.0, "cw").is_none());
        let mut gaps = Vec::new();
        // 20 calls of 40 s with 10 s pauses, 105 s to 1095 s.
        for i in 0..20 {
            let s = 105.0 + 50.0 * f64::from(i);
            gaps.extend(g.on_tx(s, s + 40.0, 40.0));
        }
        assert_eq!(gaps.len(), 1);
        let e = &gaps[0];
        assert_eq!(e.name, "id_gap");
        // First TX ending past 700: 105 + 50*12 + 40 = 745.
        assert!((e.t - 745.0).abs() < 1e-9);
        assert_eq!(e.fields["since_id_s"], 645.0);
        assert_eq!(e.fields["transmissions"], 13);
        assert_eq!(e.fields["airtime_s"], 520.0);
        assert_eq!(e.fields["clock_from"], "id");
        assert_eq!(e.fields["run_start"], rfc3339(105.0));
        assert_eq!(g.gaps(), 1);
        assert!((g.since_s(1100.0) - 995.0).abs() < 1e-9);
        assert_eq!(g.summary(1110.0)["over_limit"], true);
        let end = g.on_id(1110.0, "cw").unwrap();
        assert_eq!(end.name, "id_gap_end");
        assert_eq!(end.fields["reason"], "id");
        assert_eq!(end.fields["since_id_s"], 1010.0);
        assert_eq!(end.fields["max_since_id_s"], 995.0);
        assert_eq!(end.fields["over_limit_transmissions"], 8);
        assert_eq!(g.since_s(2000.0), 0.0);
        assert_eq!(g.summary(1111.0)["run"], Value::Null);
    }

    #[test]
    fn idle_ends_the_run_and_a_new_communication_starts_its_own_clock() {
        let mut g = tracker();
        g.on_id(0.0, "cw");
        assert_eq!(g.on_tx(10.0, 650.0, 640.0).len(), 1, "one 640 s over");
        assert_eq!(g.tick(1249.0), Vec::<GapReport>::new());
        let end = g.tick(1300.0).pop().unwrap();
        assert_eq!(end.fields["reason"], "idle");
        assert!((end.t - 1250.0).abs() < 1e-9);
        assert_eq!(end.fields["since_id_s"], 650.0);
        assert_eq!(g.since_s(2000.0), 0.0);
        // 30 min after the ID: a new communication, clocked from its own start.
        assert_eq!(g.on_tx(1800.0, 1830.0, 30.0), Vec::<GapReport>::new());
        assert_eq!(g.summary(1830.0)["run"]["clock_from"], "run_start");
        assert!((g.since_s(1830.0) - 30.0).abs() < 1e-9);
        // Unflagged runs end silently.
        assert_eq!(g.tick(5000.0), Vec::<GapReport>::new());
    }

    #[test]
    fn idle_split_inside_on_tx_reports_the_old_run() {
        let mut g = tracker();
        g.on_id(0.0, "cw");
        assert_eq!(g.on_tx(5.0, 700.0, 695.0)[0].name, "id_gap");
        // Next TX 20 min later, no tick in between.
        let out = g.on_tx(1900.0, 1910.0, 10.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "id_gap_end");
        assert!((out[0].t - 1300.0).abs() < 1e-9);
    }

    #[test]
    fn no_id_yet_clocks_from_the_first_transmission() {
        let mut g = tracker();
        let mut out = Vec::new();
        for i in 0..15 {
            let s = 60.0 * f64::from(i);
            out.extend(g.on_tx(s, s + 50.0, 50.0));
        }
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].fields["last_id"], Value::Null);
        assert_eq!(out[0].fields["clock_from"], "run_start");
        assert!((out[0].t - 650.0).abs() < 1e-9);
    }

    #[test]
    fn transmission_that_ended_before_the_id_is_ignored() {
        let mut g = tracker();
        g.on_id(1000.0, "beacon");
        assert_eq!(g.on_tx(990.0, 999.0, 9.0), Vec::<GapReport>::new());
        assert_eq!(g.since_s(2000.0), 0.0);
        assert!(g.on_id(900.0, "cw").is_none(), "older ID ignored");
        assert_eq!(g.summary(1000.0)["last_id_kind"], "beacon");
    }

    /// Ticks every second over `from..=to`, collecting the reports.
    fn ticks(g: &mut IdGap, from: u32, to: u32) -> Vec<GapReport> {
        (from..=to).flat_map(|s| g.tick(f64::from(s))).collect()
    }

    #[test]
    fn a_long_carrier_flags_on_the_air_when_it_crosses_the_limit() {
        // #80: one 4 112 s DMR carrier 88 s after a CW ID (ferro-pi5, 2026-12-22).
        let mut g = tracker();
        g.on_id(0.0, "cw");
        g.carrier_start(88.0);
        assert_eq!(ticks(&mut g, 88, 599), Vec::<GapReport>::new());
        assert!((g.since_s(599.0) - 599.0).abs() < 1e-9, "the gauge runs");
        let out = ticks(&mut g, 600, 601);
        assert_eq!(out.len(), 1, "{out:?}");
        let e = &out[0];
        assert_eq!(e.name, "id_gap");
        assert!((e.t - 600.0).abs() < 1e-9, "at the crossing, not the end");
        assert_eq!(e.fields["since_id_s"], 600.0);
        assert_eq!(e.fields["tx_start"], rfc3339(88.0));
        assert_eq!(e.fields["on_air"], true);
        assert_eq!(e.fields["transmissions"], 1);
        assert_eq!(e.fields["airtime_s"], 512.0);
        // Still on the air past the idle time: the run stays open and the gauge runs.
        assert_eq!(ticks(&mut g, 602, 4_200), Vec::<GapReport>::new());
        let s = g.summary(3_000.0);
        assert_eq!(s["since_id_s"], 3_000.0);
        assert_eq!(s["over_limit"], true);
        assert_eq!(s["on_air"], true);
        assert_eq!(s["run"]["flagged"], true);
        assert_eq!(s["run"]["ends_in_s"], 600.0);
        // The carrier drops: counted to its end, no second `id_gap`.
        g.carrier_end(4_200.0);
        assert!((g.since_s(4_201.0) - 4_200.0).abs() < 1e-9);
        assert_eq!(g.on_tx(88.0, 4_200.0, 4_112.0), Vec::<GapReport>::new());
        assert!((g.since_s(4_210.0) - 4_200.0).abs() < 1e-9);
        assert_eq!(g.gaps(), 1);
        let end = g.on_id(4_265.0, "cw").unwrap();
        assert_eq!(end.name, "id_gap_end");
        assert_eq!(end.fields["since_id_s"], 4_265.0);
        assert_eq!(end.fields["max_since_id_s"], 4_200.0);
        assert_eq!(end.fields["transmissions"], 1);
    }

    #[test]
    fn an_id_carrier_near_the_limit_is_not_a_gap() {
        // Calls to 580 s, then the CW ID carrier from 595 s (decoded 598 s, up 12 s).
        let mut g = tracker();
        g.on_id(0.0, "cw");
        assert_eq!(g.on_tx(100.0, 580.0, 480.0), Vec::<GapReport>::new());
        g.carrier_start(595.0);
        assert_eq!(ticks(&mut g, 595, 597), Vec::<GapReport>::new());
        assert!(g.on_id(598.0, "cw").is_none());
        assert_eq!(ticks(&mut g, 598, 607), Vec::<GapReport>::new());
        g.carrier_end(607.0);
        assert_eq!(ticks(&mut g, 608, 2_000), Vec::<GapReport>::new());
        assert_eq!(g.gaps(), 0);
        assert_eq!(g.since_s(2_000.0), 0.0);
        // A long carrier that carried the ID never counts on the air either.
        g.carrier_start(2_100.0);
        assert!(g.on_id(2_105.0, "cw").is_none());
        assert_eq!(ticks(&mut g, 2_106, 3_500), Vec::<GapReport>::new());
        assert_eq!(g.gaps(), 0);
    }

    #[test]
    fn a_carrier_counts_only_after_the_grace() {
        // The run's clock passes the limit 5 s into a carrier: it counts from 30 s.
        let mut g = tracker();
        g.on_id(0.0, "cw");
        assert_eq!(g.on_tx(10.0, 590.0, 580.0), Vec::<GapReport>::new());
        g.carrier_start(595.0);
        assert_eq!(ticks(&mut g, 595, 624), Vec::<GapReport>::new());
        assert!((g.since_s(624.0) - 590.0).abs() < 1e-9, "not yet");
        let out = ticks(&mut g, 625, 625);
        assert_eq!(out.len(), 1);
        assert!((out[0].t - 625.0).abs() < 1e-9);
        assert_eq!(out[0].fields["since_id_s"], 625.0);
        assert_eq!(out[0].fields["transmissions"], 2);
        assert_eq!(out[0].fields["airtime_s"], 610.0);
    }

    #[test]
    fn an_inband_id_at_the_carrier_start_clocks_it_from_there() {
        let mut g = IdGap::new(IdGapConfig {
            limit_s: 600.0,
            idle_s: 600.0,
            id_kinds: vec!["inband"],
        });
        assert_eq!(g.on_tx(0.0, 30.0, 30.0), Vec::<GapReport>::new());
        g.carrier_start(500.0);
        assert!(
            g.on_id(500.0, "inband").is_none(),
            "header decoded on the air"
        );
        assert_eq!(ticks(&mut g, 500, 1_100), Vec::<GapReport>::new());
        let out = ticks(&mut g, 1_101, 1_101);
        assert_eq!(out.len(), 1);
        assert!((out[0].t - 1_100.0).abs() < 1e-9);
        assert_eq!(out[0].fields["clock_from"], "id");
        // The same ID again at the carrier's end changes nothing.
        assert!(g.on_id(500.0, "inband").is_none());
        assert_eq!(g.on_tx(500.0, 1_200.0, 700.0), Vec::<GapReport>::new());
        assert_eq!(g.gaps(), 1);
        assert!((g.since_s(1_300.0) - 700.0).abs() < 1e-9);
    }
}
