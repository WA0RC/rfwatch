//! The human report: per channel, the findings, the anomalies and the
//! recommendations as a ready-to-paste TOML snippet and an alert values table.

use std::fmt::Write as _;

use serde_json::Value;

use super::report::{ChannelReport, Compliance, Dist, Mechanism, Rec, Report};

fn d(x: &Dist) -> String {
    if x.n == 0 {
        return "-".into();
    }
    let f = |v: Option<f64>| v.map_or_else(|| "-".into(), |v| format!("{v}"));
    format!(
        "n={} p50 {} p90 {} p99 {} max {}",
        x.n,
        f(x.p50),
        f(x.p90),
        f(x.p99),
        f(x.max)
    )
}

fn val(v: &Value) -> String {
    match v {
        Value::String(s) => format!("\"{s}\""),
        other => other.to_string(),
    }
}

#[must_use]
pub fn text(r: &Report) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "RFWatch analysis of {} ({} events, {} channel(s))",
        r.generated_from,
        r.events,
        r.channels.len()
    );
    for c in &r.channels {
        channel(&mut s, c);
    }
    s
}

fn mech_line(s: &mut String, m: &Mechanism) {
    let _ = writeln!(
        s,
        "  {:<14} {:>6}  {:<16} {}{}",
        m.name,
        m.count,
        m.class.as_str(),
        if m.accepted {
            "counts as ID"
        } else {
            "not an ID by itself"
        },
        m.per_day.map_or_else(String::new, |p| format!(", {p}/day")),
    );
    if m.count == 0 {
        return;
    }
    let _ = writeln!(s, "      gaps s:        {}", d(&m.gaps_s));
    if m.idle_gaps_s.n + m.busy_gaps_s.n > 0 {
        let _ = writeln!(s, "      idle gaps s:   {}", d(&m.idle_gaps_s));
        let _ = writeln!(s, "      busy gaps s:   {}", d(&m.busy_gaps_s));
        let _ = writeln!(s, "      after traffic: {}", d(&m.after_traffic_s));
    }
    if m.durations_s.n > 0 {
        let _ = writeln!(s, "      duration s:    {}", d(&m.durations_s));
    }
    if let Some(p) = m.learned_period_s {
        let _ = writeln!(
            s,
            "      learner: period {p} s{}, confidence {}",
            m.learned_after_traffic_s
                .map_or_else(String::new, |a| format!(", {a} s after traffic")),
            m.learner_confidence.unwrap_or(0.0)
        );
    }
    if let Value::Object(o) = &m.detail
        && !o.is_empty()
    {
        let _ = writeln!(s, "      {}", m.detail);
    }
    if !m.note.is_empty() {
        let _ = writeln!(s, "      note: {}", m.note);
    }
}

fn compliance_line(s: &mut String, label: &str, c: &Compliance) {
    let _ = writeln!(
        s,
        "  {label} [{}]: {} - {} communication(s) over 10 min, {} transmission end(s) over; since-ID {}",
        c.accepted.join("+"),
        c.verdict,
        c.runs_over_limit.len(),
        c.transmissions_over_limit,
        d(&c.tx_since_id_s)
    );
}

#[allow(clippy::too_many_lines)]
fn channel(s: &mut String, c: &ChannelReport) {
    let _ = writeln!(
        s,
        "\n== {} ({}, callsign {}) ==",
        c.channel,
        c.mode,
        if c.callsign.is_empty() {
            "unset"
        } else {
            &c.callsign
        }
    );
    let cov = &c.coverage;
    let _ = writeln!(
        s,
        "Coverage: {} to {}, {} of {} day(s) monitored ({}), {} outage(s)",
        cov.first.as_deref().unwrap_or("-"),
        cov.last.as_deref().unwrap_or("-"),
        cov.covered_days,
        cov.span_days,
        cov.basis,
        cov.outages.len()
    );
    if let Some(n) = c.need_more_days {
        let _ = writeln!(
            s,
            "  NEED {n} MORE DAY(S): recommendations are provisional until a week is covered"
        );
    }
    let t = &c.traffic;
    let _ = writeln!(
        s,
        "Traffic: {} transmissions ({}/day), {} s on air, duty {} %, busiest {}",
        t.transmissions,
        t.per_day.map_or_else(|| "-".into(), |v| v.to_string()),
        t.airtime_s,
        t.duty_pct.map_or_else(|| "-".into(), |v| v.to_string()),
        t.busiest_hour.as_deref().unwrap_or("-")
    );
    let row = |b: &[super::report::Bucket]| {
        b.iter()
            .filter(|x| x.covered_h > 0.0)
            .map(|x| {
                format!(
                    "{} {}tx/{}%",
                    x.label.split(' ').next().unwrap_or(""),
                    x.transmissions,
                    x.duty_pct.unwrap_or(0.0)
                )
            })
            .collect::<Vec<_>>()
            .join("  ")
    };
    let _ = writeln!(
        s,
        "  by hour ({}): {}",
        t.by_hour
            .first()
            .map_or("", |b| b.label.split_once(' ').map_or("", |x| x.1)),
        row(&t.by_hour)
    );
    let _ = writeln!(s, "  by weekday: {}", row(&t.by_weekday));
    let _ = writeln!(s, "Station ID: {}", c.id_summary);
    let _ = writeln!(s, "ID mechanisms (candidates):");
    for m in &c.mechanisms {
        mech_line(s, m);
    }
    let _ = writeln!(
        s,
        "Part 97.119(a) check (an ID within 10 min during a communication):"
    );
    compliance_line(s, "live id_gap view", &c.compliance_live);
    compliance_line(s, "any accepted ID ", &c.compliance_any);
    if c.id_gap_events > 0 {
        let _ = writeln!(
            s,
            "  id_gap events logged by the monitor: {}",
            c.id_gap_events
        );
    }
    let du = &c.durations;
    let _ = writeln!(s, "Transmissions s: traffic {}", d(&du.calls_s));
    let _ = writeln!(s, "  undecoded carriers {}", d(&du.undecoded_carriers_s));
    if let Some(l) = &du.longest_call {
        let _ = writeln!(s, "  longest {l}");
    }
    let rf = &c.rf;
    let _ = writeln!(s, "RF: floor dBFS {}", d(&rf.floor_dbfs));
    let _ = writeln!(s, "  SNR dB decoded {}", d(&rf.snr_db_decoded));
    let _ = writeln!(
        s,
        "  CFO Hz {} (sdr.ppm {}, ppm_fine {})",
        d(&rf.cfo_hz),
        rf.ppm.map_or_else(|| "?".into(), |v| v.to_string()),
        rf.ppm_fine.map_or_else(|| "?".into(), |v| v.to_string())
    );
    let _ = writeln!(s, "  ADC clip % per snapshot {}", d(&rf.clip_pct));
    let _ = writeln!(s, "  stream lag s {}", d(&rf.stream_lag_s));
    if let Some(u) = rf.decoder_up_pct {
        let _ = writeln!(
            s,
            "  decoder up {u} % of snapshots, {} down run(s)",
            rf.decoder_down_runs.len()
        );
    }
    let g = &c.ground_truth;
    if g.gt_missing + g.gt_unexpected > 0 {
        let _ = writeln!(
            s,
            "Ground truth: {} gt_missing, {} gt_unexpected, {} % of traffic confirmed",
            g.gt_missing,
            g.gt_unexpected,
            g.rf_confirmed_pct.unwrap_or(0.0)
        );
    }
    for r in &c.rules {
        let _ = writeln!(s, "Documented rule: {r}");
    }
    if !c.anomalies.is_empty() {
        let _ = writeln!(s, "Anomalies:");
        for a in &c.anomalies {
            let _ = writeln!(s, "  ! {a}");
        }
    }
    let _ = writeln!(s, "Recommended config ({}):", c.channel);
    s.push_str(&toml_snippet(c));
    let _ = writeln!(
        s,
        "Alert thresholds (deploy/observability/prometheus/rfwatch.rules.yml):"
    );
    s.push_str(&alert_table(&c.alerts));
}

/// Ready-to-paste TOML: `[id]` keys for a single channel, `[channel.id]` in the
/// named `[[channel]]` of a list; unchanged keys commented out.
#[must_use]
pub fn toml_snippet(c: &ChannelReport) -> String {
    let mut s = String::new();
    let line = |s: &mut String, r: &Rec, key: &str| {
        let mark = if r.changes() { "" } else { "# (unchanged) " };
        let _ = writeln!(
            s,
            "{mark}{key} = {}    # was {}; {} confidence: {}",
            val(&r.suggested),
            val(&r.current),
            r.confidence,
            r.basis
        );
    };
    let _ = writeln!(
        s,
        "# Single [channel]: [id] and [channel]. In a [[channel]] list: the channel named \"{}\", its [channel.id].",
        c.channel
    );
    let _ = writeln!(s, "[id]");
    for r in c.config.iter().filter(|r| r.key.starts_with("id.")) {
        line(&mut s, r, &r.key["id.".len()..]);
    }
    let _ = writeln!(s, "[channel]");
    for r in c.config.iter().filter(|r| r.key.starts_with("channel.")) {
        line(&mut s, r, &r.key["channel.".len()..]);
    }
    s
}

#[must_use]
pub fn alert_table(a: &[Rec]) -> String {
    let mut s = String::from(
        "| Alert | Current | Suggested | Confidence | Basis |\n|---|---|---|---|---|\n",
    );
    for r in a {
        let _ = writeln!(
            s,
            "| {} | {} | {}{} | {} | {} |",
            r.key,
            val(&r.current),
            val(&r.suggested),
            if r.changes() { " (change)" } else { "" },
            r.confidence,
            r.basis
        );
    }
    s
}
