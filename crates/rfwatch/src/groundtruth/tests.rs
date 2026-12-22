//! Correlation timing and edge cases, with synthetic FerroSpot payloads.

use super::ferrospot::tests::{SNAPSHOT, ev};
use super::*;

const T0: f64 = 1_797_736_000.0;

fn labels() -> Labels {
    Labels {
        station: "ferro-pi5".into(),
        channel: None,
        site: "home".into(),
        mode: "dmr".into(),
    }
}

fn cfg() -> GroundTruth {
    GroundTruth {
        source: GroundTruthSource::FerrospotSse,
        url: "https://pi5.example".into(),
        ..GroundTruth::default()
    }
}

/// A correlator with the stream up since T0 - 100 and the given duplex setting.
fn corr(duplex: bool) -> Correlator {
    let mut c = Correlator::new(labels(), &cfg());
    c.on_msg(GtMsg::Up, T0 - 100.0);
    c.on_update(FsUpdate::Duplex(duplex), T0 - 100.0);
    c
}

/// A FerroSpot `call` event's data, `started` at T0 + `start` s.
fn call_data(source: &str, start: f64, dur: Option<f64>, state: &str, from: &str) -> String {
    let started = rfc3339(T0 + start);
    let action = if dur.is_some() { "end" } else { "start" };
    let mut v = json!({"action": action, "call": {
        "mode": "DMR", "slot": 2, "source": source, "from": from, "to": "TG 313136",
        "started": started, "state": state }});
    if let Some(d) = dur {
        v["call"]["duration_s"] = json!(d);
    }
    v.to_string()
}

fn fs_call(c: &mut Correlator, source: &str, start: f64, dur: Option<f64>, now: f64) {
    let state = if dur.is_some() { "end" } else { "start" };
    let data = call_data(source, start, dur, state, "N0AAA");
    c.on_msg(GtMsg::Event(ev("call", &data)), T0 + now);
}

fn rf_start(c: &mut Correlator, start: f64) {
    c.observe(&Event::new(&labels(), "rf_start", T0 + start));
}

fn rf_end(c: &mut Correlator, start: f64, end: f64, kind: &str) {
    let e = Event::new(&labels(), "rf_end", T0 + end)
        .with("kind", kind)
        .with("start", rfc3339(T0 + start))
        .with("dur", end - start);
    c.observe(&e);
}

fn carrier(c: &mut Correlator, start: f64, end: f64, kind: &str) {
    rf_start(c, start);
    rf_end(c, start, end, kind);
}

/// Tick every 0.5 s from `from` to `to` (relative), SDR up since long before; all events.
fn run(c: &mut Correlator, from: f64, to: f64) -> Vec<Event> {
    let mut out = Vec::new();
    let mut t = from;
    while t <= to {
        out.extend(c.tick(T0 + t, Some(T0 - 1_000.0)));
        t += 0.5;
    }
    out
}

fn names(evs: &[Event]) -> Vec<&str> {
    evs.iter().map(|e| e.event.as_str()).collect()
}

/// No events.
fn quiet(evs: &[Event]) {
    assert_eq!(names(evs), Vec::<&str>::new());
}

#[test]
fn a_heard_network_call_matches() {
    let mut c = corr(false);
    fs_call(&mut c, "network", 10.0, None, 10.2);
    rf_start(&mut c, 10.4);
    assert_eq!(
        c.counts(),
        (1, 0, 0),
        "matched as soon as the carrier opens"
    );
    rf_end(&mut c, 10.4, 12.6, "call");
    fs_call(&mut c, "network", 10.0, Some(2.0), 12.1);
    quiet(&run(&mut c, 12.0, 30.0));
    assert_eq!(c.counts(), (1, 0, 0));
    assert_eq!(c.status(T0)["pending"], 0);
}

#[test]
fn an_unheard_network_call_is_missing_after_tolerance_and_settle() {
    let mut c = corr(false);
    fs_call(&mut c, "network", 10.0, None, 10.1);
    fs_call(&mut c, "network", 10.0, Some(4.0), 14.1);
    // end 14 + tolerance 3 + settle 1 = 18.
    quiet(&run(&mut c, 14.0, 17.9));
    let evs = c.tick(T0 + 18.0, Some(T0 - 1_000.0));
    assert_eq!(names(&evs), ["gt_missing"]);
    let e = &evs[0];
    assert_eq!(e.fields["gt_kind"], "network_call");
    assert_eq!(e.fields["gt_source"], "ferrospot-sse");
    assert_eq!(e.fields["expected"], rfc3339(T0 + 10.0));
    assert_eq!(e.fields["dur"], 4.0);
    assert_eq!(e.fields["from"], "N0AAA");
    assert_eq!(e.fields["slot"], 2);
    assert_eq!(e.fields["tolerance_s"], 3.0);
    assert!((e.ts_unix - (T0 + 14.0)).abs() < 1e-9);
    assert_eq!(c.counts(), (0, 1, 0));
    quiet(&run(&mut c, 18.5, 40.0)); // reported once
}

#[test]
fn tolerance_edges() {
    // Carrier ends 2.9 s before the call starts: inside ±3 s.
    let mut c = corr(false);
    fs_call(&mut c, "network", 10.0, Some(1.0), 11.1);
    carrier(&mut c, 5.0, 7.1, "carrier");
    quiet(&run(&mut c, 11.0, 30.0));
    assert_eq!(c.counts(), (1, 0, 0));
    // Carrier starts 3.1 s after the call ends: outside; both sides report.
    let mut c = corr(false);
    fs_call(&mut c, "network", 10.0, Some(1.0), 11.1);
    carrier(&mut c, 14.1, 16.0, "carrier");
    let evs = run(&mut c, 11.0, 30.0);
    assert_eq!(names(&evs), ["gt_missing", "gt_unexpected"]);
    assert_eq!(c.counts(), (0, 1, 1));
}

#[test]
fn hotspot_clock_ahead_within_tolerance_still_matches() {
    // FerroSpot's clock 2.5 s ahead: it reports the call at 12.5 for a TX at 10.
    let mut c = corr(false);
    carrier(&mut c, 10.0, 11.0, "call");
    fs_call(&mut c, "network", 12.5, Some(1.0), 13.6);
    quiet(&run(&mut c, 13.0, 30.0));
    assert_eq!(c.counts(), (1, 0, 0));
}

#[test]
fn unexplained_carrier_is_unexpected_but_ids_are_not() {
    let mut c = corr(false);
    carrier(&mut c, 10.0, 12.0, "carrier");
    carrier(&mut c, 20.0, 21.0, "cw_id");
    carrier(&mut c, 30.0, 30.5, "beacon");
    let evs = run(&mut c, 12.0, 40.0);
    assert_eq!(names(&evs), ["gt_unexpected"]);
    let e = &evs[0];
    assert_eq!(e.fields["rf_kind"], "carrier");
    assert_eq!(e.fields["start"], rfc3339(T0 + 10.0));
    assert_eq!(e.fields["dur"], 2.0);
    // Judged at end + tolerance + settle (16), not before.
    let mut c = corr(false);
    carrier(&mut c, 10.0, 12.0, "call");
    quiet(&c.tick(T0 + 15.9, Some(T0 - 1_000.0)));
    assert_eq!(
        names(&c.tick(T0 + 16.0, Some(T0 - 1_000.0))),
        ["gt_unexpected"]
    );
}

#[test]
fn rf_calls_explain_carriers_and_are_expected_only_in_duplex() {
    // Simplex: an RF call is the user's radio; RFWatch hearing it is not unexpected,
    // not hearing it is not missing.
    let mut c = corr(false);
    fs_call(&mut c, "rf", 10.0, Some(2.0), 12.1);
    carrier(&mut c, 10.1, 12.0, "call");
    fs_call(&mut c, "rf", 40.0, Some(2.0), 42.1);
    quiet(&run(&mut c, 12.0, 60.0));
    assert_eq!(c.counts(), (0, 0, 0));
    // Duplex: the hotspot repeats it.
    let mut c = corr(true);
    fs_call(&mut c, "rf", 10.0, Some(2.0), 12.1);
    carrier(&mut c, 10.3, 12.2, "call");
    fs_call(&mut c, "rf", 40.0, Some(2.0), 42.1);
    let evs = run(&mut c, 12.0, 60.0);
    assert_eq!(names(&evs), ["gt_missing"]);
    assert_eq!(evs[0].fields["gt_kind"], "rf_repeat");
    assert_eq!(c.counts(), (1, 1, 0));
}

#[test]
fn rejected_calls_are_not_expected() {
    let mut c = corr(false);
    let data = call_data("network", 10.0, None, "start", "N0AAA");
    c.on_msg(GtMsg::Event(ev("call", &data)), T0 + 10.1);
    let data = call_data("network", 10.0, Some(0.2), "rejected", "N0AAA");
    c.on_msg(GtMsg::Event(ev("call", &data)), T0 + 10.3);
    quiet(&run(&mut c, 10.0, 30.0));
    assert_eq!(c.counts(), (0, 0, 0));
}

#[test]
fn nothing_is_judged_while_a_side_is_blind() {
    // SDR came up after the call started: no gt_missing.
    let mut c = corr(false);
    fs_call(&mut c, "network", 10.0, Some(1.0), 11.1);
    for t in 0..40 {
        quiet(&c.tick(T0 + 11.0 + f64::from(t) * 0.5, Some(T0 + 9.0)));
    }
    // SDR down at judging time: no gt_missing either.
    fs_call(&mut c, "network", 50.0, Some(1.0), 51.1);
    for t in 0..40 {
        quiet(&c.tick(T0 + 51.0 + f64::from(t) * 0.5, None));
    }
    // Stream down: carriers are not unexpected; it came up mid-carrier: neither.
    let mut c = corr(false);
    c.on_msg(GtMsg::Down("HTTP 503".into()), T0);
    carrier(&mut c, 10.0, 11.0, "carrier");
    quiet(&run(&mut c, 11.0, 20.0));
    rf_start(&mut c, 30.0);
    c.on_msg(GtMsg::Up, T0 + 30.5);
    rf_end(&mut c, 30.0, 31.0, "carrier");
    quiet(&run(&mut c, 31.0, 40.0));
    assert_eq!(c.status(T0)["message"], Value::Null);
    assert_eq!(c.counts(), (0, 0, 0));
    // Up for longer than the tolerance before the carrier: judged.
    carrier(&mut c, 50.0, 51.0, "carrier");
    assert_eq!(names(&run(&mut c, 51.0, 60.0)), ["gt_unexpected"]);
}

#[test]
fn a_call_replayed_after_a_gap_matches_the_carrier_heard_meanwhile() {
    let mut c = corr(false);
    c.on_msg(GtMsg::Down("no data for 20s".into()), T0);
    carrier(&mut c, 10.0, 12.0, "call");
    quiet(&run(&mut c, 12.0, 30.0));
    // Reconnected with Last-Event-ID: the missed start/end come in late.
    c.on_msg(GtMsg::Up, T0 + 31.0);
    fs_call(&mut c, "network", 9.8, None, 31.1);
    fs_call(&mut c, "network", 9.8, Some(2.1), 31.2);
    quiet(&run(&mut c, 31.0, 40.0));
    assert_eq!(c.counts(), (1, 0, 0));
}

#[test]
fn one_carrier_can_cover_several_calls() {
    // DMR: three short network calls a few seconds apart under one long carrier (hang time).
    let mut c = corr(false);
    let mut now = 0.0;
    for (i, start) in [10.0, 14.0, 18.0].into_iter().enumerate() {
        let from = format!("N0A{i}");
        for (dur, state) in [(None, "start"), (Some(0.8), "end")] {
            now = start + dur.unwrap_or(0.0) + 0.1;
            let data = call_data("network", start, dur, state, &from);
            c.on_msg(GtMsg::Event(ev("call", &data)), T0 + now);
        }
    }
    carrier(&mut c, 9.9, 22.0, "call");
    quiet(&run(&mut c, now, 40.0));
    assert_eq!(c.counts(), (3, 0, 0));
}

#[test]
fn snapshot_opens_active_calls_and_closes_known_ones() {
    let mut c = corr(false);
    let start = parse_time("2026-12-20T03:09:40.000Z").unwrap();
    c.on_msg(GtMsg::Event(ev("snapshot", SNAPSHOT)), start + 1.0);
    // The ended call in the snapshot predates us: no window; the active one opens.
    let st = c.status(start);
    assert_eq!(st["active"], 1);
    assert_eq!(st["duplex"], true);
    assert_eq!(st["broker_connected"], true);
    // A later snapshot shows it ended after 2 s, unheard.
    let later = SNAPSHOT.replace(
        r#""started":"2026-12-20T03:09:40.000Z","state":"start""#,
        r#""started":"2026-12-20T03:09:40.000Z","state":"end","duration_s":2.0"#,
    );
    c.on_msg(GtMsg::Event(ev("snapshot", &later)), start + 3.0);
    let evs = c.tick(start + 6.0, Some(start - 100.0));
    assert_eq!(names(&evs), ["gt_missing"]);
    assert_eq!(evs[0].fields["from"], "N0BBB");
}

#[test]
fn open_windows_and_old_heard_are_bounded() {
    let mut c = corr(false);
    fs_call(&mut c, "network", 10.0, None, 10.1);
    rf_start(&mut c, 500.0);
    assert_eq!(c.status(T0)["active"], 1);
    assert_eq!(
        c.status(T0)["pending"],
        0,
        "matched windows are not pending"
    );
    quiet(&run(&mut c, 900.0, 912.0)); // dropped silently
    assert_eq!(c.windows.len(), 0);
    // The carrier is still open and the SDR has watched since before it: kept (#81).
    c.tick(T0 + 2_000.0, Some(T0));
    assert_eq!(c.heard.len(), 1);
    // Ended and judged: dropped HEARD_KEEP_S after its end.
    rf_end(&mut c, 500.0, 2_010.0, "call");
    c.tick(T0 + 2_020.0, Some(T0));
    assert_eq!(c.heard.len(), 1);
    c.tick(T0 + 2_011.0 + HEARD_KEEP_S, Some(T0));
    assert_eq!(c.heard.len(), 0);
}

#[test]
fn an_open_carrier_is_dropped_once_the_sdr_was_not_watching() {
    // The SDR restarts while a carrier is open: its rf_end never comes, so it must
    // not explain later calls.
    let mut c = corr(true);
    rf_start(&mut c, 100.0);
    c.tick(T0 + 200.0, Some(T0));
    assert_eq!(c.heard.len(), 1);
    c.tick(T0 + 201.0, None); // SDR down
    assert_eq!(c.heard.len(), 0);
    let mut c = corr(true);
    rf_start(&mut c, 100.0);
    c.tick(T0 + 300.0, Some(T0 + 250.0)); // came back up after the carrier began
    assert_eq!(c.heard.len(), 0);
    fs_call(&mut c, "network", 310.0, Some(1.0), 311.1);
    let evs = c.tick(T0 + 316.0, Some(T0 + 250.0));
    assert_eq!(names(&evs), ["gt_missing"]);
}

/// The #81 window: one DMR carrier of 4112 s on ferro-pi5 with 3807 short
/// network calls inside it that the live instance scored as missing.
#[test]
fn calls_inside_one_long_duplex_carrier_match() {
    const FIXTURE: &str = include_str!("../testdata/gt-long-carrier.txt");
    let base = parse_time("2026-12-22T12:00:00Z").expect("base");
    let mut rf = Vec::new();
    let mut gt = Vec::new();
    for line in FIXTURE.lines().filter(|l| !l.starts_with('#')) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let num = |s: &str| base + s.parse::<f64>().expect("number");
        match f[0] {
            "rf" => rf.push((num(f[2]), num(f[3]), f[1].to_string())),
            "gt" => gt.push((num(f[1]), num(f[2]))),
            other => panic!("unknown fixture line {other}"),
        }
    }
    assert_eq!((rf.len(), gt.len()), (1, 3807));
    let mut c = Correlator::new(labels(), &cfg());
    let sdr = Some(base);
    c.on_msg(GtMsg::Up, base);
    c.on_update(FsUpdate::Duplex(true), base);
    let (rf_s, rf_e, kind) = rf[0].clone();
    let mut gts = gt.iter().peekable();
    let mut evs = Vec::new();
    let mut started = false;
    let mut ended = false;
    // A FerroSpot call arrives at its end; tick every 0.5 s as the monitor does.
    let mut now = rf_s - 30.0;
    while now <= rf_e + 60.0 {
        if !started && now >= rf_s {
            c.observe(&Event::new(&labels(), "rf_start", rf_s));
            started = true;
        }
        while let Some(&&(s, e)) = gts.peek() {
            if e > now {
                break;
            }
            let data = json!({"action": "end", "call": {
                "mode": "DMR", "slot": 2, "source": "network", "from": "N0AAA",
                "to": "TG 313136", "started": rfc3339(s), "state": "end",
                "duration_s": e - s }});
            c.on_msg(GtMsg::Event(ev("call", &data.to_string())), now);
            gts.next();
        }
        if !ended && now >= rf_e {
            let end = Event::new(&labels(), "rf_end", rf_e)
                .with("kind", kind.as_str())
                .with("start", rfc3339(rf_s))
                .with("dur", rf_e - rf_s);
            c.observe(&end);
            ended = true;
        }
        evs.extend(c.tick(now, sdr));
        now += 0.5;
    }
    assert!(gts.next().is_none(), "every call fed");
    assert_eq!(
        names(&evs).iter().filter(|n| **n == "gt_missing").count(),
        0,
        "no call inside the carrier is missing"
    );
    assert_eq!(c.counts(), (3807, 0, 0));
}

#[test]
fn heartbeat_gives_the_clock_offset_and_bad_events_are_counted() {
    let mut c = corr(false);
    let hb = format!(
        "{{\"interval_ms\":5000,\"server_ms\":{}}}",
        (T0 + 1.25) * 1000.0
    );
    c.on_msg(GtMsg::Event(ev("heartbeat", &hb)), T0);
    assert!((c.clock_offset_s().unwrap() - 1.25).abs() < 1e-6);
    c.on_msg(GtMsg::Event(ev("call", "{")), T0);
    assert_eq!(c.status(T0)["bad_events"], 1);
    assert_eq!(c.status(T0)["clock_offset_s"], 1.25);
}
