//! `rfwatch analyze` on the home test bed's overnight fixture and on synthetic
//! multi-day logs (MMDVM hotspot, D-Star repeater with in-band ID, a DMR
//! repeater that never identifies, one with an undecoded periodic burst).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::report::{ChannelReport, IdClass, analyze};
use super::*;
use crate::event::{Event, Labels};
use crate::record::{RecordConfig, Recorder};

/// 2026-12-20T06:00:00Z, the fixture's zero.
const NIGHT_T0: f64 = 1_797_746_400.0;
const OVERNIGHT: &str = include_str!("../testdata/id-gap-overnight.txt");
/// 2026-12-07T00:00:00Z, a Monday: the synthetic logs start here.
const WEEK_T0: f64 = 1_796_601_600.0;

fn labels(ch: &str, mode: &str) -> Labels {
    Labels {
        station: ch.into(),
        channel: Some(ch.into()),
        site: "t".into(),
        mode: mode.into(),
    }
}

#[allow(clippy::needless_pass_by_value)] // takes the builder chains directly
fn val(e: Event) -> Value {
    serde_json::from_str(&e.json_line()).unwrap()
}

fn rf_end(
    ch: &str,
    mode: &str,
    kind: &str,
    start: f64,
    end: f64,
    extra: &[(&str, Value)],
) -> Value {
    let mut e = Event::new(&labels(ch, mode), "rf_end", end)
        .with("kind", kind)
        .with("start", crate::timefmt::rfc3339(start))
        .with("dur", end - start)
        .with("snr_db", 30.0)
        .with("floor_dbfs", -50.0)
        .with("cfo_hz", 180.0);
    for (k, v) in extra {
        e.fields.insert((*k).to_string(), v.clone());
    }
    val(e)
}

fn cw_id(ch: &str, mode: &str, t: f64, text: &str, matched: bool) -> Value {
    val(Event::new(&labels(ch, mode), "cw_id", t)
        .with("text", text)
        .with("match", matched)
        .with("wpm", 20.0)
        .with("pitch_hz", 1000.0))
}

/// A record snapshot listing `channels`.
fn snapshot(t: f64, channels: &[&str], samples: u64, clipped: u64) -> Value {
    let stream = Labels {
        channel: None,
        ..labels("x", "dmr")
    };
    let mut per = Map::new();
    for c in channels {
        per.insert(
            (*c).to_string(),
            json!({ "decoder_up": true, "floor_dbfs": -50.0, "transmissions": 0 }),
        );
    }
    let mut e = Event::new(&stream, "stats", t)
        .with("record", true)
        .with("sdr_up", true)
        .with("samples", samples)
        .with("clipped", clipped)
        .with("stream_lag_s", 0.5)
        .with("ppm", 0_i64)
        .with("ppm_fine", 0.0);
    e.fields.insert("channels".into(), Value::Object(per));
    val(e)
}

fn snapshots(out: &mut Vec<Value>, from: f64, to: f64, channels: &[&str]) {
    let mut t = from;
    let mut n = 0u64;
    while t <= to {
        n += 1;
        out.push(snapshot(t, channels, n * 720_000_000, n * 10));
        t += 300.0;
    }
}

/// The fixture as events (decoded calls get a DMR ID; CW as decoded).
fn overnight(ch: &str, name: &str, mode: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in OVERNIGHT.lines().filter(|l| !l.starts_with('#')) {
        let col: Vec<&str> = line.split_whitespace().collect();
        if col[0] != ch {
            continue;
        }
        let num = |i: usize| NIGHT_T0 + col[i].parse::<f64>().unwrap();
        match col[1] {
            "rf" => {
                let extra: Vec<(&str, Value)> = if col[2] == "call" {
                    vec![("src_id", json!(3_100_001)), ("dst_id", json!(91))]
                } else {
                    vec![]
                };
                out.push(rf_end(name, mode, col[2], num(3), num(4), &extra));
            }
            "cw" => out.push(cw_id(
                name,
                mode,
                num(2),
                &col[4..].join(" "),
                col[3] == "1",
            )),
            "call" => out.push(val(
                Event::new(&labels(name, mode), "call", num(2)).with("src_id", 3_100_001_u64)
            )),
            _ => {}
        }
    }
    out.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    out
}

fn cfg(text: &str) -> Config {
    Config::from_parts(text, &BTreeMap::new()).unwrap()
}

fn one(events: &[Value], c: &Config) -> ChannelReport {
    let r = analyze(events, &settings(c, 0, Vec::new()), "test");
    assert_eq!(
        r.channels.len(),
        1,
        "{:?}",
        r.channels.iter().map(|c| &c.channel).collect::<Vec<_>>()
    );
    r.channels.into_iter().next().unwrap()
}

fn rec<'a>(c: &'a ChannelReport, key: &str) -> &'a report::Rec {
    c.config
        .iter()
        .find(|r| r.key == key)
        .unwrap_or_else(|| panic!("no {key} in {:?}", c.config))
}

fn mech<'a>(c: &'a ChannelReport, name: &str) -> &'a report::Mechanism {
    c.mechanisms.iter().find(|m| m.name == name).unwrap()
}

const HOTSPOT: &str = "[station]\nname = \"ferro-pi5\"\ncallsign = \"NZ0P\"\n[channel]\nfreq_hz = 438650000\nmode = \"dmr\"\n[decoder]\nenabled = true\n";

#[test]
fn overnight_fixture_flags_the_deferred_cw_and_the_runs_without_id() {
    // ferro-2w (YSF), CW only: the monitor's replay found five runs past 10 min.
    let ysf = cfg(
        "[station]\nname = \"ferro-2w\"\ncallsign = \"NZ0P\"\n[channel]\nfreq_hz = 438750000\nmode = \"ysf\"\n",
    );
    let c = one(&overnight("2w", "ferro-2w", "ysf"), &ysf);
    assert_eq!(c.coverage.basis, "assumed");
    assert_eq!(c.need_more_days, Some(7));
    let cw = mech(&c, "cw");
    assert_eq!(cw.count, 34);
    assert_eq!(c.compliance_live.runs_over_limit.len(), 5);
    assert_eq!(c.compliance_live.verdict, "runs_over_limit");
    assert_eq!(
        c.compliance_any.runs_over_limit.len(),
        5,
        "no in-band ID on these headers"
    );
    assert_eq!(
        c.compliance_live.runs_over_limit[0].run_start,
        "2026-12-20T06:23:42.813Z"
    );
    assert_eq!(
        c.anomalies
            .iter()
            .filter(|a| a.starts_with("transmitting without an ID"))
            .count(),
        5
    );
    assert!(c.anomalies[0].contains("record 7 more day(s)"));
    // Deferred-aware ID settings: idle period 600 s, a grace that covers the after-traffic delay.
    assert_eq!(cw.class, IdClass::Deferred, "{cw:?}");
    assert_eq!(rec(&c, "id.expected_interval_s").suggested, json!(600));
    assert_eq!(rec(&c, "id.id_gap_idle_s").suggested, json!(600));
    assert_eq!(rec(&c, "id.max_tx_without_id_s").suggested, json!(600));
    assert_eq!(rec(&c, "id.cw").suggested, json!(true));
    assert!(c.id_summary.contains("cw (deferred"), "{}", c.id_summary);
    let after = cw.after_traffic_s.p50.unwrap();
    assert!(
        (140.0..=170.0).contains(&after),
        "after-traffic delay p50 {after}"
    );
    assert_eq!(rec(&c, "id.expected_interval_s").confidence, "low");

    // ferro-pi5 (DMR): CW plus the 600 s beacons.
    let p = one(&overnight("pi5", "ferro-pi5", "dmr"), &cfg(HOTSPOT));
    assert_eq!(
        mech(&p, "cw").class,
        IdClass::Deferred,
        "{:?}",
        mech(&p, "cw")
    );
    assert!(mech(&p, "beacon").count > 20);
    assert_eq!(rec(&p, "id.beacon").suggested, json!(true));
    assert_ne!(p.compliance_live.runs_over_limit.len(), 0);
    // Deterministic: the same input renders the same report.
    let again = one(&overnight("pi5", "ferro-pi5", "dmr"), &cfg(HOTSPOT));
    assert_eq!(
        serde_json::to_string(&p).unwrap(),
        serde_json::to_string(&again).unwrap()
    );
    let text = render::text(&Report {
        generated_from: "fixture".into(),
        events: 1,
        channels: vec![p],
    });
    assert!(
        text.contains("\nexpected_interval_s = 600    # was 0"),
        "{text}"
    );
    assert!(text.contains("# (unchanged) cw = true"));
    assert!(text.contains("| RFWatchStuckCarrier"));
}

/// Eight days of an MMDVM hotspot: CW every 600 s when idle, deferred to 150 s
/// after traffic; traffic 07-09 and 18-21 local; a beacon every 600 s.
fn hotspot_week(days: u32) -> Vec<Value> {
    let mut out = Vec::new();
    let end = WEEK_T0 + f64::from(days) * 86_400.0;
    snapshots(&mut out, WEEK_T0, end, &["ferro-pi5"]);
    let mut traffic: Vec<(f64, f64)> = Vec::new();
    for d in 0..days {
        let day = WEEK_T0 + f64::from(d) * 86_400.0;
        for (h0, h1) in [(7.0, 9.0), (18.0, 21.0)] {
            let mut t = day + h0 * 3600.0;
            let mut i = 0u32;
            while t < day + h1 * 3600.0 {
                let dur = 5.0 + f64::from((i * 7 + d) % 40);
                traffic.push((t, t + dur));
                t += dur + 8.0 + f64::from((i * 13) % 30);
                i += 1;
            }
        }
    }
    for &(s, e) in &traffic {
        out.push(rf_end(
            "ferro-pi5",
            "dmr",
            "call",
            s,
            e,
            &[("src_id", json!(3_100_001))],
        ));
    }
    // CW IDs: 600 s after the last one while idle; deferred while busy.
    let busy = |t: f64| traffic.iter().any(|&(s, e)| t >= s && t < e + 150.0);
    let mut t = WEEK_T0 + 30.0;
    while t < end {
        if busy(t) {
            let last_end = traffic
                .iter()
                .filter(|&&(s, _)| s <= t)
                .map(|&(_, e)| e)
                .fold(0.0, f64::max);
            // Next quiet 150 s after traffic.
            let mut at = last_end + 150.0;
            while busy(at) {
                let le = traffic
                    .iter()
                    .filter(|&&(s, _)| s <= at)
                    .map(|&(_, e)| e)
                    .fold(0.0, f64::max);
                at = le + 150.0;
            }
            t = at;
        }
        out.push(cw_id("ferro-pi5", "dmr", t, "NZ0P", true));
        out.push(rf_end("ferro-pi5", "dmr", "cw_id", t - 3.6, t, &[]));
        t += 600.0;
    }
    let mut b = WEEK_T0 + 100.0;
    while b < end {
        if !busy(b) {
            out.push(rf_end("ferro-pi5", "dmr", "beacon", b, b + 3.1, &[]));
        }
        b += 600.0;
    }
    out.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    out
}

#[test]
fn a_week_of_hotspot_log_gives_confident_deferred_aware_settings() {
    let c = one(&hotspot_week(8), &cfg(HOTSPOT));
    assert_eq!(c.coverage.basis, "snapshots");
    assert!(
        (c.coverage.covered_days - 8.0).abs() < 0.01,
        "{:?}",
        c.coverage
    );
    assert_eq!(c.need_more_days, None);
    let cw = mech(&c, "cw");
    assert_eq!(cw.class, IdClass::Deferred);
    assert_eq!(cw.idle_gaps_s.p50, Some(600.0));
    assert_eq!(cw.after_traffic_s.p50, Some(150.0));
    let ei = rec(&c, "id.expected_interval_s");
    assert_eq!((ei.suggested.clone(), ei.confidence), (json!(600), "high"));
    assert_eq!(rec(&c, "id.grace_s").suggested, json!(60));
    assert_eq!(rec(&c, "id.beacon").suggested, json!(true));
    assert_eq!(
        c.compliance_live.verdict, "runs_over_limit",
        "deferred CW during 2-3 h of traffic"
    );
    // Profile: traffic only in the configured hours, every weekday covered.
    let h = &c.traffic.by_hour;
    assert_eq!(h[3].transmissions, 0);
    assert!(h[7].transmissions > 0 && h[19].transmissions > 0);
    assert!(h[19].duty_pct.unwrap() > 50.0);
    assert!(c.traffic.by_weekday.iter().all(|d| d.covered_h >= 24.0));
    // The clip ratio from the snapshot counters: 10 per 720 M samples.
    assert!(c.rf.clip_pct.p50.unwrap() < 0.001);
    assert_eq!(c.rf.decoder_up_pct, Some(100.0));
    // A local-time profile shifts the buckets.
    let r = analyze(
        &hotspot_week(8),
        &settings(&cfg(HOTSPOT), -6, Vec::new()),
        "t",
    );
    assert!(
        r.channels[0].traffic.by_hour[1].transmissions > 0,
        "07 UTC is 01 at UTC-6"
    );
    assert_eq!(r.channels[0].traffic.by_hour[1].label, "01h UTC-6");
}

const DSTAR: &str = "[station]\nname = \"WA0RC-B\"\nsite = \"wa0rc\"\ncallsign = \"WA0RC\"\n[channel]\nfreq_hz = 442525000\nmode = \"dstar\"\n[id]\ncw = false\n";

/// D-Star repeater traffic: `with_rpt` = headers carry RPT1/RPT2 naming the repeater.
fn dstar_week(days: u32, with_rpt: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let end = WEEK_T0 + f64::from(days) * 86_400.0;
    snapshots(&mut out, WEEK_T0, end, &["WA0RC-B"]);
    let users = ["K0ABC", "N0XYZ /ID51", "KD0JWD"];
    let mut t = WEEK_T0 + 600.0;
    let mut i = 0usize;
    while t < end {
        // A QSO: 12 overs 20 s apart, 25 s each, every 50 min.
        for k in 0..12 {
            let s = t + f64::from(k) * 45.0;
            let mut extra = vec![
                ("my", json!(users[(i + k as usize) % 3])),
                ("ur", json!("CQCQCQ")),
            ];
            if with_rpt {
                extra.push(("rpt1", json!("WA0RC  B")));
                extra.push(("rpt2", json!("WA0RC  G")));
            }
            out.push(rf_end("WA0RC-B", "dstar", "call", s, s + 25.0, &extra));
        }
        i += 1;
        t += 3_000.0;
    }
    out.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    out
}

#[test]
fn dstar_headers_naming_the_repeater_are_its_id() {
    let c = one(&dstar_week(8, true), &cfg(DSTAR));
    let ib = mech(&c, "inband");
    assert_eq!(ib.class, IdClass::PerTransmission);
    assert_eq!(ib.detail["share_pct"], 100.0);
    assert_eq!(ib.detail["rpt_share_pct"], 100.0);
    assert_eq!(ib.detail["matched_fields"]["rpt1=WA0RC  B"], ib.count);
    assert!(ib.note.contains("every transmission"), "{}", ib.note);
    assert_eq!(mech(&c, "cw").count, 0);
    assert_eq!(
        c.compliance_live.verdict, "no_id_seen",
        "inband_id is off in this config: the live detector counts only CW"
    );
    assert_eq!(c.compliance_any.verdict, "compliant");
    assert_eq!(rec(&c, "id.cw").suggested, json!(false));
    // The evidence: RPT1/RPT2 name the repeater in every header, so in-band ID goes on
    // and the 10-minute check stays at 600 (decision 40).
    let ib_rec = rec(&c, "id.inband_id");
    assert_eq!(ib_rec.current, json!("off"));
    assert_eq!(ib_rec.suggested, json!("dstar_rpt"), "{}", ib_rec.basis);
    assert!(ib_rec.basis.contains("RPT1/RPT2"));
    assert_eq!(ib_rec.confidence, "high");
    let lim = rec(&c, "id.max_tx_without_id_s");
    assert_eq!(lim.suggested, json!(600), "{}", lim.basis);
    assert!(
        lim.basis.contains("inband_id = \"dstar_rpt\""),
        "{}",
        lim.basis
    );
    assert!(
        c.id_summary.contains("inband (per_transmission"),
        "{}",
        c.id_summary
    );
    assert!(!c.anomalies.iter().any(|a| a.contains("NO STATION ID")));
}

#[test]
fn with_inband_id_on_the_live_check_agrees_with_the_report() {
    let on = format!("{DSTAR}inband_id = \"dstar_rpt\"\n[decoder]\nenabled = true\n");
    let c = one(&dstar_week(8, true), &cfg(&on));
    assert_eq!(c.compliance_live.verdict, "compliant");
    assert!(c.compliance_live.accepted.contains(&"inband"));
    assert_eq!(c.compliance_live.runs_over_limit.len(), 0);
    assert_eq!(c.compliance_any.verdict, "compliant");
    assert_eq!(
        mech(&c, "inband").detail["live_counted"],
        mech(&c, "inband").count
    );
    let r = rec(&c, "id.inband_id");
    assert!(!r.changes(), "{r:?}");
    // Headers that don't name the station, with in-band on: the advice is to turn it off.
    let c = one(&dstar_week(8, false), &cfg(&on));
    assert_eq!(c.compliance_live.verdict, "no_id_seen");
    assert_eq!(rec(&c, "id.inband_id").suggested, json!("off"));
}

#[test]
fn a_destination_naming_the_station_is_not_its_id() {
    // UR = WA0RC is someone calling the repeater, not the repeater identifying.
    let mut ev = dstar_week(3, false);
    for v in &mut ev {
        if v["event"] == "rf_end" {
            v["ur"] = json!("WA0RC  B");
        }
    }
    let c = one(&ev, &cfg(DSTAR));
    assert_eq!(mech(&c, "inband").count, 0);
    assert_eq!(rec(&c, "id.inband_id").suggested, json!("off"));
}

#[test]
fn dstar_without_rpt_fields_says_the_id_cannot_be_seen() {
    let c = one(&dstar_week(8, false), &cfg(DSTAR));
    let ib = mech(&c, "inband");
    // KD0JWD is a user here, not the repeater: no header names WA0RC.
    assert_eq!(ib.count, 0);
    assert!(ib.note.contains("RPT1/RPT2"), "{}", ib.note);
    assert!(ib.note.contains("patches/dsd-neo"), "{}", ib.note);
    assert!(
        c.anomalies
            .iter()
            .any(|a| a.starts_with("NO STATION ID SEEN")),
        "{:?}",
        c.anomalies
    );
    // With CW detection off, the first thing to try is turning it on.
    assert_eq!(rec(&c, "id.cw").suggested, json!(true));
    assert_eq!(rec(&c, "id.inband_id").suggested, json!("off"));
    assert_eq!(rec(&c, "id.max_tx_without_id_s").suggested, json!(600));
    assert_eq!(c.compliance_any.verdict, "no_id_seen");
}

const XPR: &str = "[station]\nname = \"KD0JWD\"\nsite = \"wa0rc\"\ncallsign = \"KD0JWD\"\n[channel]\nfreq_hz = 145230000\nmode = \"dmr\"\n[id]\nbeacon = false\ncw = false\n";

/// A DMR repeater: traffic every 20 min; optionally an undecoded 6 s burst every 15 min.
fn xpr_week(days: u32, burst: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let end = WEEK_T0 + f64::from(days) * 86_400.0;
    snapshots(&mut out, WEEK_T0, end, &["KD0JWD"]);
    let mut t = WEEK_T0 + 300.0;
    while t < end {
        out.push(rf_end(
            "KD0JWD",
            "dmr",
            "call",
            t,
            t + 30.0,
            &[("src_id", json!(3_100_002))],
        ));
        t += 1_200.0;
    }
    if burst {
        let mut b = WEEK_T0 + 50.0;
        while b < end {
            out.push(rf_end("KD0JWD", "dmr", "carrier", b, b + 6.0, &[]));
            b += 900.0;
        }
    }
    out.sort_by(|a, b| a["ts"].as_str().cmp(&b["ts"].as_str()));
    out
}

#[test]
fn a_repeater_that_never_identifies_is_reported_loudly() {
    let c = one(&xpr_week(8, false), &cfg(XPR));
    assert!(c.id_summary.starts_with("no station ID seen"));
    let a = c
        .anomalies
        .iter()
        .find(|a| a.starts_with("NO STATION ID SEEN"))
        .unwrap();
    assert!(a.contains("KD0JWD"));
    assert_eq!(
        rec(&c, "id.cw").suggested,
        json!(true),
        "turn CW detection on to find out"
    );
    assert_eq!(rec(&c, "id.beacon").suggested, json!(false));
    assert_eq!(mech(&c, "short_carrier").count, 0);
}

#[test]
fn a_periodic_undecoded_burst_is_a_candidate_id() {
    let c = one(&xpr_week(8, true), &cfg(XPR));
    let sc = mech(&c, "short_carrier");
    assert!(sc.count > 700);
    assert_eq!(sc.class, IdClass::FixedInterval, "{sc:?}");
    assert_eq!(sc.gaps_s.p50, Some(900.0));
    assert!(sc.note.contains("CWID"), "{}", sc.note);
    assert!(!sc.accepted, "an undecoded burst is a lead, not an ID");
    assert!(
        c.anomalies
            .iter()
            .any(|a| a.starts_with("NO STATION ID SEEN"))
    );
}

#[test]
fn rules_file_is_compared_with_what_was_seen() {
    let rules: Vec<IdRule> = toml::from_str::<toml::Table>(
        "[[rule]]\nmechanism = \"cw\"\nclass = \"deferred\"\nperiod_s = 600\nafter_traffic_s = 150\nsource = \"gx1400/FerroSpot#400\"\n",
    )
    .unwrap()["rule"]
        .clone()
        .try_into()
        .unwrap();
    let r = analyze(&hotspot_week(8), &settings(&cfg(HOTSPOT), 0, rules), "t");
    let row = &r.channels[0].rules[0];
    assert_eq!(row["class_agrees"], true);
    assert_eq!(row["observed_after_traffic_s"], 150.0);
    assert_eq!(row["rule"]["source"], "gx1400/FerroSpot#400");
}

#[test]
fn record_log_round_trip_across_a_restart_and_an_outage() {
    let dir = std::env::temp_dir().join(format!("rfwatch-analyze-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let rc = RecordConfig {
        dir: dir.clone(),
        retention_days: 30,
        max_bytes: 100_000_000,
    };
    let events = hotspot_week(3);
    let to_event = |v: &Value| -> Event {
        let mut fields: Map<String, Value> = v.as_object().unwrap().clone();
        let ts = crate::query::parse_time(fields["ts"].as_str().unwrap()).unwrap();
        let chan = fields
            .remove("channel")
            .and_then(|c| c.as_str().map(String::from));
        let name = fields.remove("event").unwrap();
        for k in ["ts", "app", "station", "site", "mode", "source"] {
            fields.remove(k);
        }
        let mut e = Event::new(
            &Labels {
                channel: chan,
                ..labels("ferro-pi5", "dmr")
            },
            name.as_str().unwrap(),
            ts,
        );
        e.fields = fields;
        e
    };
    // Day 2 12:00-14:00 the monitor was down (no events, no snapshots); it
    // restarted with a new recorder.
    let down = (WEEK_T0 + 86_400.0 * 1.5, WEEK_T0 + 86_400.0 * 1.5 + 7_200.0);
    let mut r = Recorder::new(rc.clone());
    let mut restarted = false;
    let mut last_flush = WEEK_T0;
    for v in &events {
        let e = to_event(v);
        if e.ts_unix >= down.0 && e.ts_unix < down.1 {
            continue;
        }
        if e.ts_unix >= down.1 && !restarted {
            r.flush(down.0);
            r = Recorder::new(rc.clone());
            restarted = true;
        }
        if e.event == "stats" {
            r.push_snapshot(&e);
        } else {
            r.push(&e);
        }
        if e.ts_unix - last_flush >= 60.0 {
            r.flush(e.ts_unix);
            last_flush = e.ts_unix;
        }
    }
    r.flush(WEEK_T0 + 3.0 * 86_400.0);
    assert_eq!(
        crate::record::list_files(&dir).unwrap().len(),
        4,
        "three days and the closing snapshot's"
    );
    let (back, bad) = read_dir(&dir, None, None).unwrap();
    assert_eq!(bad, 0);
    let c = one(&back, &cfg(HOTSPOT));
    assert_eq!(c.coverage.outages.len(), 1, "{:?}", c.coverage.outages);
    assert!(
        (c.coverage.covered_days - (3.0 - 7_200.0 / 86_400.0)).abs() < 0.01,
        "{:?}",
        c.coverage
    );
    assert!(c.anomalies.iter().any(|a| a.contains("monitor outage")));
    // The gap spanning the outage is not an (idle) ID gap.
    assert!(
        mech(&c, "cw").idle_gaps_s.max.unwrap() <= 610.0,
        "{:?}",
        mech(&c, "cw").idle_gaps_s
    );
    // A window by day reads only those files.
    let (part, _) = read_dir(
        &dir,
        Some(WEEK_T0 + 86_400.0),
        Some(WEEK_T0 + 2.0 * 86_400.0),
    )
    .unwrap();
    assert!(
        part.iter()
            .all(|v| v["ts"].as_str().unwrap().starts_with("2026-12-08"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}
