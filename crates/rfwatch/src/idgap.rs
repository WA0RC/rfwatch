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
//! What counts as an ID is the caller's choice (decoded CW that matches the
//! callsign; optionally unmatched plausible CW and DMR beacons). Pure and
//! clock-free like the rest of the monitor: every call takes the time.

use serde_json::{Map, Value, json};

use crate::timefmt::rfc3339;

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
    gaps: u64,
}

impl IdGap {
    #[must_use]
    pub fn new(cfg: IdGapConfig) -> Self {
        Self {
            cfg,
            last_id: None,
            run: None,
            gaps: 0,
        }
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
    /// transmission of the open run, 0 when no run is open.
    #[must_use]
    pub fn since_s(&self) -> f64 {
        self.run.as_ref().map_or(0.0, |r| r.since_s)
    }

    /// An ID of `kind` at `t`: ends the run.
    pub fn on_id(&mut self, t: f64, kind: &'static str) -> Option<GapReport> {
        if self.last_id.is_some_and(|(l, _)| t < l) {
            return None; // out of order; the newer ID already reset the clock
        }
        let report = self.close(t, "id", Some(kind));
        self.last_id = Some((t, kind));
        report
    }

    /// A transmission from `start` to `end` (seconds of carrier `airtime_s`)
    /// that carried no ID.
    pub fn on_tx(&mut self, start: f64, end: f64, airtime_s: f64) -> Vec<GapReport> {
        let mut out = Vec::new();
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
                out.push(GapReport {
                    name: "id_gap",
                    t: end,
                    fields: f,
                });
            }
        }
        out
    }

    /// Periodic check: a run with no transmission for `idle_s` is over.
    pub fn tick(&mut self, now: f64) -> Option<GapReport> {
        let at = self.run.as_ref()?.last_end + self.cfg.idle_s;
        if now < at {
            return None;
        }
        self.close(at, "idle", None)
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
        json!({
            "enabled": true,
            "limit_s": self.cfg.limit_s,
            "idle_s": self.cfg.idle_s,
            "id_kinds": self.cfg.id_kinds,
            "last_id": self.last_id.map(|(l, _)| rfc3339(l)),
            "last_id_kind": self.last_id.map(|(_, k)| k),
            "since_id_s": round1(self.since_s()),
            "over_limit": self.since_s() > self.cfg.limit_s,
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
                "ends_in_s": round1((r.last_end + self.cfg.idle_s - now).max(0.0)),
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
        assert!((g.since_s() - 590.0).abs() < 1e-9);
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
        assert!((g.since_s() - 995.0).abs() < 1e-9);
        assert_eq!(g.summary(1110.0)["over_limit"], true);
        let end = g.on_id(1110.0, "cw").unwrap();
        assert_eq!(end.name, "id_gap_end");
        assert_eq!(end.fields["reason"], "id");
        assert_eq!(end.fields["since_id_s"], 1010.0);
        assert_eq!(end.fields["max_since_id_s"], 995.0);
        assert_eq!(end.fields["over_limit_transmissions"], 8);
        assert_eq!(g.since_s(), 0.0);
        assert_eq!(g.summary(1111.0)["run"], Value::Null);
    }

    #[test]
    fn idle_ends_the_run_and_a_new_communication_starts_its_own_clock() {
        let mut g = tracker();
        g.on_id(0.0, "cw");
        assert_eq!(g.on_tx(10.0, 650.0, 640.0).len(), 1, "one 640 s over");
        assert!(g.tick(1249.0).is_none());
        let end = g.tick(1300.0).unwrap();
        assert_eq!(end.fields["reason"], "idle");
        assert!((end.t - 1250.0).abs() < 1e-9);
        assert_eq!(end.fields["since_id_s"], 650.0);
        assert_eq!(g.since_s(), 0.0);
        // 30 min after the ID: a new communication, clocked from its own start.
        assert_eq!(g.on_tx(1800.0, 1830.0, 30.0), Vec::<GapReport>::new());
        assert_eq!(g.summary(1830.0)["run"]["clock_from"], "run_start");
        assert!((g.since_s() - 30.0).abs() < 1e-9);
        // Unflagged runs end silently.
        assert!(g.tick(5000.0).is_none());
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
        assert_eq!(g.since_s(), 0.0);
        assert!(g.on_id(900.0, "cw").is_none(), "older ID ignored");
        assert_eq!(g.summary(1000.0)["last_id_kind"], "beacon");
    }
}
