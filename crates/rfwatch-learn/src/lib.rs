//! Station-ID interval learner.
//!
//! Feeds on two event streams, both as Unix seconds:
//! - **IDs** (CW ID, DMR beacon, ...), and
//! - **activity** (any other transmission the station made).
//!
//! From the gaps between IDs it estimates the ID period (median of the regular
//! gaps, tolerance from their spread), and from where IDs fall relative to
//! activity it tells two ID styles apart:
//! - **periodic**: IDs keep coming during idle stretches (MMDVM hotspots, beacons);
//! - **activity-triggered**: IDs only follow traffic (a repeater that IDs every
//!   N minutes while in use, as US rules require).
//!
//! `estimate(now)` then gives the next expected ID and whether it is overdue.

use std::collections::VecDeque;

use serde::Serialize;

const KEEP: usize = 64;
/// IDs closer than this are one ID reported twice.
const MIN_GAP_S: f64 = 5.0;
/// Fraction of IDs with no activity in the window before them that makes the style periodic.
const PERIODIC_IDLE_SHARE: f64 = 0.3;
/// Confidence needed before `overdue` is raised.
pub const MIN_CONFIDENCE: f64 = 0.6;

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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Estimate {
    pub mode: IdMode,
    pub period_s: Option<f64>,
    pub tolerance_s: f64,
    /// 0..1: share of regular gaps, scaled down while samples are few.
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
}

#[derive(Debug, Clone)]
pub struct IdLearner {
    cfg: LearnerConfig,
    ids: VecDeque<f64>,
    activity: VecDeque<f64>,
}

impl IdLearner {
    #[must_use]
    pub fn new(cfg: LearnerConfig) -> Self {
        Self {
            cfg,
            ids: VecDeque::new(),
            activity: VecDeque::new(),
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

    pub fn record_activity(&mut self, t: f64) {
        self.activity.push_back(t);
        if self.activity.len() > 4 * KEEP {
            self.activity.pop_front();
        }
    }

    fn learned(&self) -> Option<(f64, f64, f64)> {
        let gaps: Vec<f64> = self
            .ids
            .iter()
            .zip(self.ids.iter().skip(1))
            .map(|(a, b)| b - a)
            .filter(|g| *g >= MIN_GAP_S)
            .collect();
        if gaps.len() < self.cfg.min_samples {
            return None;
        }
        let m = median(&gaps)?;
        let regular: Vec<f64> = gaps
            .iter()
            .copied()
            .filter(|g| (0.8 * m..=1.2 * m).contains(g))
            .collect();
        let period = median(&regular)?;
        let mad = median(
            &regular
                .iter()
                .map(|g| (g - period).abs())
                .collect::<Vec<_>>(),
        )
        .unwrap_or(0.0);
        let tol = (3.0 * mad).max(self.cfg.grace_s);
        let share = regular.len() as f64 / gaps.len() as f64;
        let ramp = (gaps.len() as f64 / (2.0 * self.cfg.min_samples as f64)).min(1.0);
        Some((period, tol, share * (0.5 + 0.5 * ramp)))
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
                    .any(|&a| a < t && a >= t - period * 1.05)
            })
            .count();
        idle as f64 / ids.len() as f64
    }

    #[must_use]
    pub fn estimate(&self, now: f64) -> Estimate {
        let last_id = self.ids.back().copied();
        let learned = self.learned();
        let samples = self.ids.len().saturating_sub(1);
        let (mode, period, tol, confidence) = if self.cfg.expected_interval_s > 0.0 {
            (
                IdMode::Configured,
                Some(self.cfg.expected_interval_s),
                self.cfg.grace_s,
                1.0,
            )
        } else if let Some((p, tol, c)) = learned {
            let mode = if self.idle_share(p) >= PERIODIC_IDLE_SHARE {
                IdMode::Periodic
            } else {
                IdMode::ActivityTriggered
            };
            (mode, Some(p), tol, c)
        } else {
            (IdMode::Learning, None, self.cfg.grace_s, 0.0)
        };

        let expected_next = match (period, last_id) {
            (Some(p), Some(l)) => {
                let activity_since = self.activity.iter().any(|&a| a > l);
                match mode {
                    IdMode::ActivityTriggered if !activity_since => None,
                    _ => Some(l + p),
                }
            }
            _ => None,
        };
        let deadline = expected_next.map(|e| e + tol);
        let overdue = confidence >= MIN_CONFIDENCE && deadline.is_some_and(|d| now > d);
        Estimate {
            mode,
            period_s: period,
            tolerance_s: tol,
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
            learned_period_s: learned.map(|l| l.0),
        }
    }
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
        for i in 5..10 {
            l.record_id(t0 + 600.0 * i as f64 + jitter(i));
        }
        let last = t0 + 5_400.0 + jitter(9);
        let e = l.estimate(last + 10.0);
        assert_eq!(e.mode, IdMode::Periodic);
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
            l.record_activity(t + 30.0);
            l.record_activity(t + 400.0);
            l.record_id(t + 600.0);
            t += 600.0;
        }
        let e = l.estimate(t + 10.0);
        assert_eq!(e.mode, IdMode::ActivityTriggered);
        assert!(e.expected_next.is_none(), "no traffic since the last ID");
        assert!(!l.estimate(t + 5_000.0).overdue);
        l.record_activity(t + 20.0);
        let e = l.estimate(t + 30.0);
        assert!((e.expected_next.unwrap() - (t + 600.0)).abs() < 1e-6);
        assert!(l.estimate(t + 700.0).overdue);
    }

    #[test]
    fn configured_interval_wins_but_learned_is_reported() {
        let mut l = learner(900.0);
        for i in 0..8 {
            l.record_id(600.0 * f64::from(i));
        }
        let e = l.estimate(4_300.0);
        assert_eq!(e.mode, IdMode::Configured);
        assert_eq!(e.period_s, Some(900.0));
        assert_eq!(e.learned_period_s, Some(600.0));
        assert_eq!(e.expected_next, Some(4_200.0 + 900.0));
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
