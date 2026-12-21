//! Station-ID interval learner.
//!
//! Feeds on two event streams, both as Unix seconds:
//! - **IDs** (CW ID, DMR beacon, ...), and
//! - **activity** (any other transmission the station made, start and end).
//!
//! From the gaps between IDs, and from where IDs fall relative to activity, it
//! tells three ID patterns apart (decision 38):
//! - **periodic**: IDs keep coming at a steady period, traffic or not (beacons);
//! - **activity**: IDs only follow traffic (a repeater that IDs every N minutes
//!   while in use, as US rules require);
//! - **deferred**: a period while idle, but the ID waits while the channel is
//!   busy and comes a steady delay after traffic ends (`MMDVMHost`'s CW ID:
//!   every 10 minutes when idle, else about 150 s after the last transmission).
//!
//! A fourth, **per-transmission**, is not learned but given
//! ([`IdLearner::per_transmission`]): an ID carried in-band in the header of the
//! transmission itself (a D-Star repeater's RPT1/RPT2, decision 40). No
//! transmission needs no ID, so such an ID is never due and never overdue.
//!
//! An ID that falls due while the channel is busy may also be sent back to
//! back with the traffic, so the receiver hears one carrier and no ID, and the
//! period restarts from there (`MMDVMHost`'s DMR beacon, decision 41). So an ID
//! is never judged missing at a due time with a carrier on the air: the due
//! time moves to that carrier's end plus the period, as often as it takes.
//! `hidden_gaps` counts the long gaps that this explains.
//!
//! An ID is often known only some time after it began: a beacon once its
//! carrier ends and the decoder had its say. A carrier that may still turn out
//! to be the ID ([`IdLearner::set_pending`]) and began before the deadline
//! holds `overdue` until it is told apart (decision 43), so an ID that starts in
//! time is never reported overdue for the seconds it takes to recognise it.
//!
//! `estimate(now)` then gives the next expected ID and whether it is overdue.
//! For a station with a steady after-traffic delay (deferred, or activity), the
//! ID is due at the later of `last ID + period` and `end of the last
//! transmission + delay`, so busy time is discounted: overdue means the channel
//! was idle long enough that an ID was due and none came. Transmitting a long
//! time without an ID is a different question (Part 97.119(a)); the monitor's
//! `id_gap` detector (decision 37) answers that one.

use std::collections::VecDeque;

use serde::Serialize;

const KEEP: usize = 64;
/// Activity spans kept: enough to cover the `KEEP` ID gaps of a busy channel.
const KEEP_ACTIVITY: usize = 16 * KEEP;
/// IDs closer than this are one ID reported twice.
const MIN_GAP_S: f64 = 5.0;
/// Fraction of IDs with no activity in the window before them that makes the style periodic.
const PERIODIC_IDLE_SHARE: f64 = 0.3;
/// Confidence needed before `overdue` is raised.
pub const MIN_CONFIDENCE: f64 = 0.6;
/// After-traffic delays needed before a steady delay is trusted.
const MIN_DELAYS: usize = 3;
/// Share of the after-traffic delays that must agree on one value.
const DELAY_SHARE: f64 = 0.6;
/// Confidence cap of a deferred station whose idle ceiling no two gaps agree on yet.
const UNCONFIRMED_CONFIDENCE: f64 = 0.5;
/// A carrier on the air within this many seconds of the due time may carry the
/// ID (decision 41): the receiver merges carriers a few seconds apart.
const HIDE_MARGIN_S: f64 = 10.0;

#[derive(Debug, Clone, PartialEq)]
pub struct LearnerConfig {
    /// Gaps needed before the estimate is trusted.
    pub min_samples: usize,
    /// Minimum tolerance in seconds.
    pub grace_s: f64,
    /// Known period (0 = learn).
    pub expected_interval_s: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdMode {
    /// Not enough IDs seen yet.
    Learning,
    Periodic,
    ActivityTriggered,
    /// Period taken from the configuration.
    Configured,
}

/// How the station's IDs relate to its traffic (decision 38), learned also
/// when a configured period is in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdPattern {
    /// A steady period, traffic or not.
    Periodic,
    /// IDs only follow traffic.
    Activity,
    /// A period while idle, deferred while busy and sent a steady delay after traffic.
    Deferred,
    /// Carried in-band by every transmission (decision 40): never due, never overdue.
    PerTransmission,
}

impl IdPattern {
    /// The name in events and the API.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Periodic => "periodic",
            Self::Activity => "activity",
            Self::Deferred => "deferred",
            Self::PerTransmission => "per_transmission",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Estimate {
    pub mode: IdMode,
    /// `None` while learning.
    pub pattern: Option<IdPattern>,
    pub period_s: Option<f64>,
    pub tolerance_s: f64,
    /// Learned delay from the end of traffic to the ID, when it is steady
    /// (always for `deferred`); `None` otherwise.
    pub after_traffic_s: Option<f64>,
    /// 0..1: share of gaps the pattern explains, scaled down while samples are few.
    pub confidence: f64,
    pub samples: usize,
    pub last_id: Option<f64>,
    /// `None` when no ID is due (e.g. an activity-triggered station with no traffic since its last ID).
    pub expected_next: Option<f64>,
    pub overdue: bool,
    /// Seconds past `expected_next + tolerance` (0 when not overdue).
    pub late_s: f64,
    /// Period learned from observation, also when a configured one is in force (for comparison).
    pub learned_period_s: Option<f64>,
    /// Long gaps explained by an ID sent inside the traffic on the air when it
    /// fell due, the period restarting at that traffic's end (decision 41).
    /// Counted for `periodic` and `activity` without a steady after-traffic
    /// delay; 0 otherwise.
    pub hidden_gaps: usize,
}

/// One gap between consecutive IDs.
#[derive(Debug, Clone, Copy)]
struct Gap {
    /// The ID that opened the gap.
    start: f64,
    len: f64,
    /// Seconds from the end of the gap's last transmission to the ID that closed
    /// it; `None` when the channel stayed idle. Negative when the ID came while
    /// that transmission was still on.
    delay: Option<f64>,
}

/// What the learner made of its history.
#[derive(Debug, Clone, Copy)]
struct Learned {
    pattern: IdPattern,
    period: f64,
    tol: f64,
    confidence: f64,
    after_traffic: Option<f64>,
    /// Tolerance of an ID due after traffic.
    after_tol: f64,
    /// Long gaps an ID sent inside traffic explains (decision 41).
    hidden: usize,
}

#[derive(Debug, Clone)]
pub struct IdLearner {
    cfg: LearnerConfig,
    ids: VecDeque<f64>,
    /// (start, end) of finished transmissions, in arrival order.
    activity: VecDeque<(f64, f64)>,
    /// End of the newest dropped span: gaps that began before it can't be judged.
    dropped_until: Option<f64>,
    /// Start of a transmission on the air now.
    on_air: Option<f64>,
    /// The IDs ride on the transmissions themselves (in-band header ID).
    per_tx: bool,
    /// (start, until) of a carrier that may still turn out to be an ID.
    pending: Option<(f64, f64)>,
}

impl IdLearner {
    #[must_use]
    pub fn new(cfg: LearnerConfig) -> Self {
        Self {
            cfg,
            ids: VecDeque::new(),
            activity: VecDeque::new(),
            dropped_until: None,
            on_air: None,
            per_tx: false,
            pending: None,
        }
    }

    /// A learner for an ID carried by every transmission (`inband`): it counts
    /// the IDs and reports the pattern `per_transmission`, with no period, nothing
    /// expected and never overdue.
    #[must_use]
    pub fn per_transmission(cfg: LearnerConfig) -> Self {
        Self {
            per_tx: true,
            ..Self::new(cfg)
        }
    }

    pub fn record_id(&mut self, t: f64) {
        if self.ids.back().is_some_and(|&l| t - l < MIN_GAP_S) {
            return;
        }
        self.ids.push_back(t);
        if self.ids.len() > KEEP {
            self.ids.pop_front();
        }
    }

    /// A finished transmission that wasn't an ID.
    pub fn record_activity(&mut self, start: f64, end: f64) {
        self.activity.push_back((start, end.max(start)));
        if self.activity.len() > KEEP_ACTIVITY
            && let Some((_, e)) = self.activity.pop_front()
        {
            self.dropped_until = Some(self.dropped_until.map_or(e, |d| d.max(e)));
        }
    }

    /// A carrier came up at `since` (`Some`) or went down (`None`). While one is
    /// on the air, a station with a steady after-traffic delay is not overdue.
    pub fn set_on_air(&mut self, since: Option<f64>) {
        self.on_air = since;
    }

    /// A carrier that began at `start` may still turn out to be an ID, until
    /// `until` (on the clock `estimate` gets) at the latest; `None` once it is
    /// told apart. While it lasts, an ID whose deadline is no earlier than
    /// `start` is not overdue (decision 43): the ID may have begun in time.
    pub fn set_pending(&mut self, pending: Option<(f64, f64)>) {
        self.pending = pending;
    }

    /// Gaps between consecutive IDs with the traffic in them, skipping gaps
    /// older than the activity kept.
    fn gaps(&self) -> Vec<Gap> {
        let ids: Vec<f64> = self.ids.iter().copied().collect();
        ids.windows(2)
            .filter(|w| w[1] - w[0] >= MIN_GAP_S)
            .filter(|w| self.dropped_until.is_none_or(|d| w[0] >= d))
            .map(|w| {
                let (a, b) = (w[0], w[1]);
                let last_end = latest(
                    self.activity
                        .iter()
                        .filter(|&&(s, e)| s < b && e > a)
                        .map(|&(_, e)| e),
                );
                Gap {
                    start: a,
                    len: b - a,
                    delay: last_end.map(|e| b - e),
                }
            })
            .collect()
    }

    /// The plain fit: median of the regular gaps, tolerance from their spread.
    fn median_fit(&self, gaps: &[f64]) -> Option<(f64, f64, f64)> {
        let m = median(gaps)?;
        let regular: Vec<f64> = gaps
            .iter()
            .copied()
            .filter(|g| (0.8 * m..=1.2 * m).contains(g))
            .collect();
        let period = median(&regular)?;
        let tol = (3.0 * mad(&regular, period)).max(self.cfg.grace_s);
        let share = regular.len() as f64 / gaps.len() as f64;
        Some((period, tol, share * self.ramp(gaps.len())))
    }

    fn ramp(&self, n: usize) -> f64 {
        0.5 + 0.5 * (n as f64 / (2.0 * self.cfg.min_samples as f64)).min(1.0)
    }

    fn learned(&self) -> Option<Learned> {
        let gaps = self.gaps();
        if gaps.len() < self.cfg.min_samples {
            return None;
        }
        let lens: Vec<f64> = gaps.iter().map(|g| g.len).collect();
        let (period, tol, confidence) = self.median_fit(&lens)?;
        let fit = |pattern| Learned {
            pattern,
            period,
            tol,
            confidence,
            after_traffic: None,
            after_tol: tol,
            hidden: 0,
        };
        // A steady delay from the end of traffic to the ID?
        let delays: Vec<f64> = gaps.iter().filter_map(|g| g.delay).collect();
        let after = (delays.len() >= MIN_DELAYS)
            .then(|| cluster(&delays, 0.1, 10.0))
            .flatten()
            .filter(|c| c.len() as f64 >= DELAY_SHARE * delays.len() as f64);
        let h = after.as_deref().and_then(median).filter(|h| *h > 0.0);
        // The window after traffic: the longest delay seen, up to twice the
        // usual one (the modem may stay busy with traffic we can't hear).
        let after_tol = |h: f64, tol: f64| {
            let longest = delays
                .iter()
                .copied()
                .filter(|d| *d <= 2.0 * h)
                .fold(h, f64::max);
            (longest - h).max(tol)
        };
        let (Some(after), Some(h)) = (after, h) else {
            let pattern = if self.idle_share(period) >= PERIODIC_IDLE_SHARE {
                IdPattern::Periodic
            } else {
                IdPattern::Activity
            };
            // Long gaps whose ID came no later than walking past the traffic on
            // the air at each due time allows: the ID hid in that traffic. (A
            // beacon on a busy channel has traffic before most IDs and is
            // classed `activity`; the walk applies to it all the same.)
            let hidden = gaps
                .iter()
                .filter(|g| g.len > 1.2 * period && g.len > period + tol)
                .filter(|g| {
                    let next = g.start + g.len;
                    next <= self.due_past_traffic(g.start, period, next, None) + tol
                })
                .count();
            let n = gaps.len();
            return Some(Learned {
                confidence: (confidence + hidden as f64 / n as f64 * self.ramp(n))
                    .min(self.ramp(n)),
                hidden,
                ..fit(pattern)
            });
        };
        let idle: Vec<f64> = gaps
            .iter()
            .filter(|g| g.delay.is_none())
            .map(|g| g.len)
            .collect();
        if idle.is_empty() {
            // Only ever IDs after traffic: activity-triggered, with a steady delay.
            return Some(Learned {
                after_traffic: Some(h),
                after_tol: after_tol(h, tol),
                ..fit(IdPattern::Activity)
            });
        }
        // The ceiling: the idle gaps that agree (traffic we missed only shortens
        // one, a missed ID doubles one). Until two agree, the longest idle gap,
        // with too little confidence to raise `overdue`.
        let (p, p_tol, confirmed) = match cluster(&idle, 0.02, 5.0) {
            Some(c) if c.len() >= 2 => {
                let p = median(&c).unwrap_or(period);
                (p, 3.0 * mad(&c, p), true)
            }
            _ => (idle.iter().copied().fold(period, f64::max), 0.0, false),
        };
        let tol = p_tol.max(3.0 * mad(&after, h)).max(self.cfg.grace_s);
        let explained = gaps
            .iter()
            .filter(|g| match g.delay {
                // An early ID while idle follows traffic we didn't hear.
                None => g.len <= p + tol,
                Some(d) => g.len <= p + tol || (d - h).abs() <= tol.max(0.2 * h),
            })
            .count();
        let confidence = explained as f64 / gaps.len() as f64 * self.ramp(gaps.len());
        Some(Learned {
            pattern: IdPattern::Deferred,
            period: p,
            tol,
            confidence: if confirmed {
                confidence
            } else {
                confidence.min(UNCONFIRMED_CONFIDENCE)
            },
            after_traffic: Some(h),
            after_tol: after_tol(h, tol),
            hidden: 0,
        })
    }

    /// When an ID last sent at `last` is due if one falling due in traffic is
    /// sent inside it (decision 41): from `last + period`, every carrier on the
    /// air at the due time (within [`HIDE_MARGIN_S`]) moves it to that
    /// carrier's end plus the period. Only carriers that start before `before`
    /// count; `on_air` is a carrier still on, with `now` as its end.
    fn due_past_traffic(
        &self,
        last: f64,
        period: f64,
        before: f64,
        on_air: Option<(f64, f64)>,
    ) -> f64 {
        let mut due = last + period;
        for _ in 0..=KEEP_ACTIVITY {
            let covering = latest(
                self.activity
                    .iter()
                    .copied()
                    .chain(on_air)
                    .filter(|&(s, e)| {
                        s < before
                            && e > last
                            && s <= due + HIDE_MARGIN_S
                            && e >= due - HIDE_MARGIN_S
                    })
                    .map(|(_, e)| e),
            );
            match covering {
                Some(e) if e + period > due => due = e + period,
                _ => break,
            }
        }
        due
    }

    /// Share of IDs (after the first) with no activity in the period before them.
    fn idle_share(&self, period: f64) -> f64 {
        let ids: Vec<f64> = self.ids.iter().skip(1).copied().collect();
        if ids.is_empty() {
            return 0.0;
        }
        let idle = ids
            .iter()
            .filter(|&&t| {
                !self
                    .activity
                    .iter()
                    .any(|&(a, _)| a < t && a >= t - period * 1.05)
            })
            .count();
        idle as f64 / ids.len() as f64
    }

    /// End of the latest transmission after `t` (`now` while one is on the air).
    fn traffic_end_since(&self, t: f64, now: f64) -> Option<f64> {
        if self.on_air.is_some() {
            return Some(now);
        }
        latest(
            self.activity
                .iter()
                .filter(|&&(_, e)| e > t)
                .map(|&(_, e)| e),
        )
    }

    #[must_use]
    pub fn estimate(&self, now: f64) -> Estimate {
        let last_id = self.ids.back().copied();
        if self.per_tx {
            let samples = self.ids.len().saturating_sub(1);
            let n = self.cfg.min_samples.max(1) as f64;
            return Estimate {
                mode: IdMode::ActivityTriggered,
                pattern: last_id.map(|_| IdPattern::PerTransmission),
                period_s: None,
                tolerance_s: self.cfg.grace_s,
                after_traffic_s: None,
                confidence: (samples as f64 / n).min(1.0),
                samples,
                last_id,
                expected_next: None,
                overdue: false,
                late_s: 0.0,
                learned_period_s: None,
                hidden_gaps: 0,
            };
        }
        let learned = self.learned();
        let samples = self.ids.len().saturating_sub(1);
        let pattern = learned.map(|l| l.pattern);
        let after = learned.and_then(|l| l.after_traffic);
        let (mode, period, tol, confidence) = if self.cfg.expected_interval_s > 0.0 {
            // The configured period is the ceiling (FR-9).
            (
                IdMode::Configured,
                Some(self.cfg.expected_interval_s),
                self.cfg.grace_s,
                1.0,
            )
        } else if let Some(l) = learned {
            let mode = match l.pattern {
                IdPattern::Activity | IdPattern::PerTransmission => IdMode::ActivityTriggered,
                IdPattern::Periodic | IdPattern::Deferred => IdMode::Periodic,
            };
            (mode, Some(l.period), l.tol, l.confidence)
        } else {
            (IdMode::Learning, None, self.cfg.grace_s, 0.0)
        };

        // (expected, tolerance in force)
        let due = match (period, last_id) {
            (Some(p), Some(l)) => match (pattern, after, self.traffic_end_since(l, now)) {
                (Some(IdPattern::Activity), _, None) => None,
                // Deferred while busy: due a steady delay after the traffic,
                // never before the period runs out.
                (_, Some(h), Some(end)) if end + h > l + p => {
                    let at = learned.map_or(tol, |x| x.after_tol).max(tol);
                    Some((end + h, at))
                }
                // Never missing at a due time with a carrier on the air: the
                // ID may have been sent inside it (decision 41).
                _ => {
                    let on_air = self.on_air.map(|s| (s, now.max(s)));
                    Some((self.due_past_traffic(l, p, f64::INFINITY, on_air), tol))
                }
            },
            _ => None,
        };
        let expected_next = due.map(|d| d.0);
        let tol = due.map_or(tol, |d| d.1);
        let deadline = due.map(|(e, t)| e + t);
        // A carrier that began in time and may be the ID holds it (decision 43).
        let held = |d: f64| {
            self.pending
                .is_some_and(|(s, until)| now <= until && s <= d && last_id.is_none_or(|l| s > l))
        };
        let overdue = confidence >= MIN_CONFIDENCE && deadline.is_some_and(|d| now > d && !held(d));
        Estimate {
            mode,
            pattern,
            period_s: period,
            tolerance_s: tol,
            after_traffic_s: after,
            confidence,
            samples,
            last_id,
            expected_next,
            overdue,
            late_s: if overdue {
                deadline.map_or(0.0, |d| now - d)
            } else {
                0.0
            },
            learned_period_s: learned.map(|l| l.period),
            hidden_gaps: learned.map_or(0, |l| l.hidden),
        }
    }
}

fn latest(it: impl Iterator<Item = f64>) -> Option<f64> {
    it.fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))))
}

fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    Some(if n % 2 == 1 {
        s[n / 2]
    } else {
        f64::midpoint(s[n / 2 - 1], s[n / 2])
    })
}

/// Median absolute deviation from `centre` (0 when empty).
fn mad(v: &[f64], centre: f64) -> f64 {
    median(&v.iter().map(|x| (x - centre).abs()).collect::<Vec<_>>()).unwrap_or(0.0)
}

/// The largest group of values within `max(rel * x, abs)` of one value `x`
/// (ties go to the larger `x`), sorted.
fn cluster(v: &[f64], rel: f64, abs: f64) -> Option<Vec<f64>> {
    let width = |x: f64| (rel * x.abs()).max(abs);
    let mut best: Option<(usize, f64)> = None;
    for &x in v {
        let n = v.iter().filter(|y| (*y - x).abs() <= width(x)).count();
        if best.is_none_or(|(bn, bx)| n > bn || (n == bn && x > bx)) {
            best = Some((n, x));
        }
    }
    let (_, x) = best?;
    let mut c: Vec<f64> = v
        .iter()
        .copied()
        .filter(|y| (y - x).abs() <= width(x))
        .collect();
    c.sort_by(f64::total_cmp);
    Some(c)
}

#[cfg(test)]
mod per_tx_tests {
    use super::*;

    #[test]
    fn per_transmission_ids_are_never_due() {
        let mut l = IdLearner::per_transmission(LearnerConfig {
            min_samples: 4,
            grace_s: 60.0,
            expected_interval_s: 0.0,
        });
        let e = l.estimate(0.0);
        assert_eq!((e.pattern, e.last_id, e.confidence), (None, None, 0.0));
        // Irregular transmissions, each carrying the ID, then a long silence.
        for t in [100.0, 130.0, 900.0, 4_000.0, 4_020.0, 9_000.0] {
            l.record_activity(t, t + 20.0);
            l.record_id(t);
        }
        let e = l.estimate(90_000.0);
        assert_eq!(e.pattern, Some(IdPattern::PerTransmission));
        assert_eq!(e.pattern.map(IdPattern::as_str), Some("per_transmission"));
        assert_eq!(e.mode, IdMode::ActivityTriggered);
        assert_eq!((e.period_s, e.expected_next), (None, None));
        assert!(!e.overdue);
        assert_eq!(e.last_id, Some(9_000.0));
        assert_eq!(e.samples, 5);
        assert!((e.confidence - 1.0).abs() < 1e-9);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn learner(expected: f64) -> IdLearner {
        IdLearner::new(LearnerConfig {
            min_samples: 6,
            grace_s: 60.0,
            expected_interval_s: expected,
        })
    }

    /// Deterministic jitter in -2..2 s.
    fn jitter(i: usize) -> f64 {
        ((i * 7919) % 41) as f64 / 10.0 - 2.0
    }

    #[test]
    fn learns_a_600_second_periodic_id() {
        let mut l = learner(0.0);
        let t0 = 1_800_000_000.0;
        for i in 0..5 {
            l.record_id(t0 + 600.0 * i as f64 + jitter(i));
        }
        assert_eq!(l.estimate(t0 + 3_000.0).mode, IdMode::Learning);
        assert_eq!(l.estimate(t0 + 3_000.0).pattern, None);
        for i in 5..10 {
            l.record_id(t0 + 600.0 * i as f64 + jitter(i));
        }
        let last = t0 + 5_400.0 + jitter(9);
        let e = l.estimate(last + 10.0);
        assert_eq!(e.mode, IdMode::Periodic);
        assert_eq!(e.pattern, Some(IdPattern::Periodic));
        assert_eq!(e.after_traffic_s, None);
        let p = e.period_s.unwrap();
        assert!((p - 600.0).abs() < 5.0, "{p}");
        assert!((e.expected_next.unwrap() - (last + p)).abs() < 1e-6);
        assert!(e.confidence >= MIN_CONFIDENCE, "{}", e.confidence);
        assert!(!e.overdue);
        assert!(!l.estimate(last + p + 55.0).overdue);
        let late = l.estimate(last + p + 90.0);
        assert!(late.overdue);
        assert!(late.late_s > 20.0 && late.late_s < 31.0, "{}", late.late_s);
    }

    #[test]
    fn periodic_ids_with_unrelated_traffic_stay_periodic() {
        // A beacon every 600 s, traffic at arbitrary moments in every third gap:
        // no steady delay after traffic, so busy time is not discounted, only
        // a carrier on the air at the due time (decision 41).
        let mut l = learner(0.0);
        for i in 0..12_usize {
            let t = 600.0 * i as f64;
            l.record_id(t);
            if i % 3 == 0 {
                let s = t + 37.0 + ((i * 131) % 480) as f64;
                l.record_activity(s, s + 20.0);
            }
        }
        let e = l.estimate(6_610.0);
        assert_eq!(e.pattern, Some(IdPattern::Periodic));
        assert_eq!(e.mode, IdMode::Periodic);
        assert!((e.period_s.unwrap() - 600.0).abs() < 1e-6);
        assert_eq!(e.hidden_gaps, 0);
        // Traffic that ended before the due time, or began after it: due as ever.
        l.record_activity(7_000.0, 7_100.0);
        assert!(!l.estimate(7_259.0).overdue);
        assert!(l.estimate(7_261.0).overdue);
        l.set_on_air(Some(7_230.0));
        assert!(
            l.estimate(7_261.0).overdue,
            "on the air since after the due time"
        );
        // On the air at the due time: not missing while it lasts, then due a
        // period after its end.
        l.set_on_air(Some(7_150.0));
        assert!(!l.estimate(7_400.0).overdue);
        l.set_on_air(None);
        l.record_activity(7_150.0, 7_400.0);
        assert_eq!(l.estimate(7_401.0).expected_next, Some(8_000.0));
    }

    #[test]
    fn a_carrier_that_began_in_time_and_may_be_the_id_holds_overdue() {
        // Decision 43 (#71): a beacon is known only once its carrier ends and
        // the decode wait is over. One that began before the deadline isn't
        // overdue meanwhile; one that turns out not to be it, or that began
        // after the deadline, doesn't hold anything.
        let mut l = learner(0.0);
        let t = beacon_hiding_in_calls(&mut l, 0);
        assert!(!l.estimate(t + 659.0).overdue);
        l.set_pending(Some((t + 659.2, t + 659.2 + 5.0)));
        assert!(!l.estimate(t + 661.0).overdue, "began in time, may be it");
        assert!(!l.estimate(t + 664.2).overdue);
        // Still undecided past its `until`: it outlasted an ID.
        assert!(l.estimate(t + 664.3).overdue);
        // Told apart: it was one (the ID counts from the carrier's start).
        l.set_pending(None);
        l.record_id(t + 659.2);
        assert!(!l.estimate(t + 665.0).overdue);
        // Told apart: it wasn't.
        let mut l = learner(0.0);
        let t = beacon_hiding_in_calls(&mut l, 0);
        l.set_pending(Some((t + 659.2, t + 670.0)));
        assert!(!l.estimate(t + 662.0).overdue);
        l.set_pending(None);
        assert!(l.estimate(t + 662.0).overdue);
        // Began after the deadline: idle at it, overdue as ever.
        l.set_pending(Some((t + 661.2, t + 670.0)));
        assert!(l.estimate(t + 662.0).overdue);
        // A carrier that began before the last ID is no candidate.
        l.set_pending(Some((t - 1.0, t + 670.0)));
        assert!(l.estimate(t + 662.0).overdue);
    }

    /// A 600 s beacon that, when it falls due during a call, is sent back to
    /// back with it (one carrier, no beacon heard) and re-phases from the
    /// call's end (decision 41). `hide` gaps of that kind among 12 plain ones.
    /// Returns the last beacon.
    fn beacon_hiding_in_calls(l: &mut IdLearner, hide: usize) -> f64 {
        let mut t = 0.0;
        l.record_id(t);
        for i in 0..12 {
            if i % 4 == 1 && i / 4 < hide {
                // A call from 500 to 820 s: the beacon due at 600 rides on its end.
                l.record_activity(t + 500.0, t + 820.0);
                t += 820.0 + 600.0;
            } else {
                // Idle, or short traffic at no steady delay before the due
                // time: the beacon comes on time.
                if i % 2 == 1 {
                    let s = 100.0 + 30.0 * i as f64;
                    l.record_activity(t + s, t + s + 20.0);
                }
                t += 600.0;
            }
            l.record_id(t);
        }
        t
    }

    #[test]
    fn a_periodic_id_due_in_traffic_restarts_after_it() {
        let mut l = learner(0.0);
        let t = beacon_hiding_in_calls(&mut l, 3);
        let e = l.estimate(t + 1.0);
        assert_eq!(e.pattern, Some(IdPattern::Periodic));
        assert_eq!(e.hidden_gaps, 3, "{e:?}");
        assert!((e.period_s.unwrap() - 600.0).abs() < 1e-6);
        assert!(e.confidence >= 0.9, "{}", e.confidence);
        // Idle at the due time: overdue one tolerance after it, as before.
        assert_eq!(e.expected_next, Some(t + 600.0));
        assert!(!l.estimate(t + 659.0).overdue);
        assert!(l.estimate(t + 661.0).overdue);
        // On the air at the due time: not overdue while it lasts.
        l.set_on_air(Some(t + 550.0));
        assert!(!l.estimate(t + 900.0).overdue);
        l.set_on_air(None);
        // It ended at 950: due 600 s later, overdue one tolerance after that.
        l.record_activity(t + 550.0, t + 950.0);
        let e = l.estimate(t + 1_000.0);
        assert_eq!(e.expected_next, Some(t + 1_550.0));
        assert!(!l.estimate(t + 1_609.0).overdue);
        assert!(l.estimate(t + 1_611.0).overdue);
        // Busy again at that due time (a gap of 8 s between carriers counts as
        // one): the walk goes on.
        l.record_activity(t + 1_500.0, t + 1_542.0);
        l.record_activity(t + 1_550.0, t + 1_700.0);
        assert_eq!(l.estimate(t + 1_710.0).expected_next, Some(t + 2_300.0));
        // Traffic that starts after the due time doesn't move it.
        let mut l = learner(0.0);
        let t = beacon_hiding_in_calls(&mut l, 3);
        l.record_activity(t + 615.0, t + 700.0);
        assert_eq!(l.estimate(t + 701.0).expected_next, Some(t + 600.0));
        assert!(l.estimate(t + 701.0).overdue);
        // The configured period walks the same way.
        let mut l = learner(600.0);
        let t = beacon_hiding_in_calls(&mut l, 3);
        l.record_activity(t + 550.0, t + 950.0);
        let e = l.estimate(t + 1_000.0);
        assert_eq!(e.mode, IdMode::Configured);
        assert_eq!(e.expected_next, Some(t + 1_550.0));
    }

    #[test]
    fn a_busy_due_time_is_walked_before_any_hidden_id_was_seen() {
        // No gap explained that way yet: the due time still moves past a
        // carrier on the air (the ID can't be judged missing there).
        let mut l = learner(0.0);
        let t = beacon_hiding_in_calls(&mut l, 0);
        let e = l.estimate(t + 1.0);
        assert_eq!((e.pattern, e.hidden_gaps), (Some(IdPattern::Periodic), 0));
        l.record_activity(t + 550.0, t + 950.0);
        assert_eq!(l.estimate(t + 1_000.0).expected_next, Some(t + 1_550.0));
        // Nothing learned, configured period: the same.
        let mut l = learner(600.0);
        l.record_id(0.0);
        l.record_activity(590.0, 700.0);
        let e = l.estimate(800.0);
        assert_eq!((e.mode, e.pattern), (IdMode::Configured, None));
        assert_eq!(e.expected_next, Some(1_300.0));
        assert!(!e.overdue);
        assert!(l.estimate(1_361.0).overdue);
    }

    #[test]
    fn a_missed_id_does_not_skew_the_period() {
        let mut l = learner(0.0);
        let t0 = 0.0;
        for i in [0, 1, 2, 3, 5, 6, 7, 8, 9] {
            l.record_id(t0 + 600.0 * f64::from(i));
        }
        let e = l.estimate(5_500.0);
        assert!((e.period_s.unwrap() - 600.0).abs() < 1e-6);
        assert!(e.confidence < 1.0 && e.confidence >= MIN_CONFIDENCE);
    }

    #[test]
    fn activity_triggered_ids_are_only_expected_after_traffic() {
        let mut l = learner(0.0);
        // Station IDs 600 s after traffic begins, only while used.
        let mut t = 0.0;
        for _ in 0..8 {
            l.record_activity(t + 30.0, t + 30.0);
            l.record_activity(t + 400.0, t + 400.0);
            l.record_id(t + 600.0);
            t += 600.0;
        }
        let e = l.estimate(t + 10.0);
        assert_eq!(e.mode, IdMode::ActivityTriggered);
        assert_eq!(e.pattern, Some(IdPattern::Activity));
        assert!(e.expected_next.is_none(), "no traffic since the last ID");
        assert!(!l.estimate(t + 5_000.0).overdue);
        l.record_activity(t + 20.0, t + 20.0);
        let e = l.estimate(t + 30.0);
        assert!((e.expected_next.unwrap() - (t + 600.0)).abs() < 1e-6);
        assert!(l.estimate(t + 700.0).overdue);
    }

    /// `MMDVMHost`-style: an ID every 600 s while idle, else 150 s after the
    /// last transmission, however long the traffic ran. Returns the last ID.
    fn deferred_station(l: &mut IdLearner) -> f64 {
        let mut t = 0.0;
        for i in 0..14 {
            match i % 3 {
                0 => t += 600.0,
                1 => {
                    // Short traffic early on: the ID follows it.
                    l.record_activity(t + 100.0, t + 110.0);
                    t += 260.0;
                }
                _ => {
                    // Traffic through the period: the ID waits.
                    l.record_activity(t + 200.0, t + 1_100.0);
                    t += 1_250.0;
                }
            }
            l.record_id(t);
        }
        t
    }

    #[test]
    fn deferred_ids_are_due_after_traffic_ends() {
        let mut l = learner(0.0);
        let t = deferred_station(&mut l);
        let e = l.estimate(t + 1.0);
        assert_eq!(e.pattern, Some(IdPattern::Deferred));
        assert_eq!(e.mode, IdMode::Periodic);
        assert!((e.period_s.unwrap() - 600.0).abs() < 1e-6, "{e:?}");
        assert!((e.after_traffic_s.unwrap() - 150.0).abs() < 1e-6);
        assert!(e.confidence >= 0.9, "{}", e.confidence);
        // Busy past the period: not overdue on the air, nor until 150 s after.
        l.set_on_air(Some(t + 300.0));
        assert!(!l.estimate(t + 900.0).overdue);
        l.set_on_air(None);
        l.record_activity(t + 300.0, t + 1_000.0);
        let e = l.estimate(t + 1_100.0);
        assert_eq!(e.expected_next, Some(t + 1_150.0));
        assert!(!e.overdue);
        assert!(!l.estimate(t + 1_150.0 + 59.0).overdue);
        // Idle long enough that the ID was due: overdue, promptly.
        let late = l.estimate(t + 1_150.0 + 61.0);
        assert!(late.overdue);
        assert!((late.late_s - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_window_after_traffic_stretches_to_the_longest_delay_seen() {
        let mut l = learner(0.0);
        let t = deferred_station(&mut l);
        // One ID came 240 s after traffic (busy with traffic we didn't hear),
        // one 900 s after (another mechanism, ignored past twice the usual).
        l.record_activity(t + 100.0, t + 110.0);
        l.record_id(t + 350.0);
        l.record_activity(t + 400.0, t + 410.0);
        l.record_id(t + 950.0 + 360.0);
        let t = t + 1_310.0;
        // While idle, the ceiling keeps its own tolerance.
        assert!((l.estimate(t + 10.0).tolerance_s - 60.0).abs() < 1e-6);
        l.record_activity(t + 300.0, t + 1_000.0);
        let e = l.estimate(t + 1_150.0 + 89.0);
        assert_eq!(e.pattern, Some(IdPattern::Deferred));
        assert_eq!(e.expected_next, Some(t + 1_150.0));
        assert!((e.tolerance_s - 90.0).abs() < 1e-6, "{}", e.tolerance_s);
        assert!(!e.overdue);
        assert!(l.estimate(t + 1_150.0 + 91.0).overdue);
    }

    #[test]
    fn a_deferred_ceiling_needs_two_idle_gaps_that_agree() {
        // Every gap but one has traffic: the one idle gap can't set the ceiling.
        let mut l = learner(0.0);
        let mut t = 0.0;
        for i in 0..10 {
            if i == 4 {
                t += 300.0; // an early idle ID (traffic we didn't hear)
            } else {
                l.record_activity(t + 100.0, t + 110.0);
                t += 260.0;
            }
            l.record_id(t);
        }
        let e = l.estimate(t + 5_000.0);
        assert_eq!(e.pattern, Some(IdPattern::Deferred));
        assert!(e.confidence < MIN_CONFIDENCE);
        assert!(!e.overdue);
    }

    #[test]
    fn deferred_station_that_stops_iding_while_idle_goes_overdue() {
        let mut l = learner(0.0);
        let t = deferred_station(&mut l);
        assert!(!l.estimate(t + 659.0).overdue);
        let e = l.estimate(t + 661.0);
        assert!(e.overdue, "{e:?}");
        assert_eq!(e.expected_next, Some(t + 600.0));
        // Same with the configured ceiling.
        let mut l = learner(600.0);
        let t = deferred_station(&mut l);
        let e = l.estimate(t + 661.0);
        assert_eq!(
            (e.mode, e.pattern),
            (IdMode::Configured, Some(IdPattern::Deferred))
        );
        assert!(e.overdue);
        // Short traffic early in the period doesn't move the ceiling.
        let mut l = learner(600.0);
        let t = deferred_station(&mut l);
        l.record_activity(t + 10.0, t + 20.0);
        assert_eq!(l.estimate(t + 30.0).expected_next, Some(t + 600.0));
    }

    #[test]
    fn configured_interval_wins_but_learned_is_reported() {
        let mut l = learner(900.0);
        for i in 0..8 {
            l.record_id(600.0 * f64::from(i));
        }
        let e = l.estimate(4_300.0);
        assert_eq!(e.mode, IdMode::Configured);
        assert_eq!(e.pattern, Some(IdPattern::Periodic));
        assert_eq!(e.period_s, Some(900.0));
        assert_eq!(e.learned_period_s, Some(600.0));
        assert_eq!(e.expected_next, Some(4_200.0 + 900.0));
    }

    #[test]
    fn old_gaps_without_activity_history_are_skipped() {
        let mut l = learner(0.0);
        l.record_id(0.0);
        l.record_id(600.0);
        for i in 0..=KEEP_ACTIVITY {
            let s = 700.0 + i as f64;
            l.record_activity(s, s + 0.5);
        }
        assert_eq!(l.gaps().len(), 0);
        l.record_id(2_000.0);
        assert_eq!(l.gaps().len(), 0, "the gap began before the dropped span");
        l.record_id(2_600.0);
        assert_eq!(l.gaps().len(), 1);
    }

    #[test]
    fn cluster_prefers_the_largest_group_then_the_larger_value() {
        assert_eq!(
            cluster(&[600.0, 274.0, 600.1, 223.0, 599.9], 0.02, 5.0),
            Some(vec![599.9, 600.0, 600.1])
        );
        assert_eq!(cluster(&[300.0, 500.0], 0.02, 5.0), Some(vec![500.0]));
        assert_eq!(cluster(&[], 0.02, 5.0), None);
    }

    #[test]
    fn duplicate_reports_collapse() {
        let mut l = learner(0.0);
        l.record_id(100.0);
        l.record_id(101.0);
        assert_eq!(l.estimate(102.0).samples, 0);
    }

    #[test]
    fn no_ids_no_expectation() {
        let e = learner(0.0).estimate(1.0);
        assert_eq!(
            (e.mode, e.expected_next, e.overdue),
            (IdMode::Learning, None, false)
        );
        let e = learner(600.0).estimate(1.0);
        assert_eq!((e.expected_next, e.overdue), (None, false));
    }
}
