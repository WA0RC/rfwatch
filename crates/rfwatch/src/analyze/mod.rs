//! `rfwatch analyze` (decision 39): characterise a channel from days or weeks
//! of events and recommend `[id]`, squelch and alert settings.
//!
//! Input: the durable event log (`[record]`), or a running instance's
//! `/api/v1/history` (`--url`, what the in-memory ring still holds), or an
//! instance's own analysis of its log (`--url ... --remote`, a few kB: the
//! way to look at a site on a metered link without pulling its events).

mod http;
mod render;
pub mod report;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::io::BufRead as _;
use std::path::Path;

use rfwatch_config::Config;
use serde_json::Value;

pub use report::{ChannelSettings, IdRule, Report, Settings, analyze};

use crate::record::{day_of, list_files};

/// Command-line options of `rfwatch analyze`.
#[derive(Debug, Clone, Default)]
pub struct Opts {
    /// Log directory (default `record.dir`).
    pub dir: Option<String>,
    /// A running instance (`http://host:port`).
    pub url: Option<String>,
    /// With `--url`: fetch the instance's own analysis of its log.
    pub remote: bool,
    pub since: Option<f64>,
    pub until: Option<f64>,
    /// The last N days (instead of `since`).
    pub days: Option<f64>,
    pub utc_offset_h: i32,
    pub rules: Option<String>,
    pub json: bool,
    /// Also write the report (JSON) here, e.g. `/data/analysis.json`.
    pub out: Option<String>,
}

/// The settings the recommendations compare against, from the config.
#[must_use]
pub fn settings(cfg: &Config, utc_offset_h: i32, rules: Vec<IdRule>) -> Settings {
    let one = |i: usize| {
        let id = cfg.channel_id(i);
        let c = &cfg.channels[i];
        ChannelSettings {
            mode: c.mode.as_str().to_string(),
            callsign: cfg.channel_callsign(i),
            cw: id.cw,
            beacon: id.beacon,
            expected_interval_s: id.expected_interval_s,
            grace_s: id.grace_s,
            max_tx_without_id_s: id.max_tx_without_id_s,
            id_gap_idle_s: id.id_gap_idle_s,
            id_gap_beacon: id.id_gap_beacon,
            inband_id: id.inband_id,
            squelch_db: c.squelch_db,
            min_samples: id.min_samples,
        }
    };
    Settings {
        utc_offset_h,
        channels: (0..cfg.channels.len())
            .map(|i| (cfg.channels[i].name.clone(), one(i)))
            .collect(),
        default_channel: one(0),
        rules,
    }
}

/// `[[rule]]` tables from a `--rules` file.
pub fn load_rules(path: &str) -> anyhow::Result<Vec<IdRule>> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        #[serde(default)]
        rule: Vec<IdRule>,
    }
    let text = std::fs::read_to_string(path)?;
    let f: File = toml::from_str(&text).map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
    Ok(f.rule)
}

/// Events from the log files in `dir` between `since` and `until`. Lines that
/// don't parse (a write cut short) are skipped and counted.
pub fn read_dir(
    dir: &Path,
    since: Option<f64>,
    until: Option<f64>,
) -> anyhow::Result<(Vec<Value>, usize)> {
    let files = list_files(dir).map_err(|e| anyhow::anyhow!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    let mut bad = 0;
    for (day, path, _) in files {
        if since.is_some_and(|s| day < day_of(s)) || until.is_some_and(|u| day > day_of(u)) {
            continue;
        }
        let f = std::fs::File::open(&path)?;
        for line in std::io::BufReader::new(f).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                bad += 1;
                continue;
            };
            if in_range(&v, since, until) {
                out.push(v);
            }
        }
    }
    Ok((out, bad))
}

fn in_range(v: &Value, since: Option<f64>, until: Option<f64>) -> bool {
    let Some(t) = v
        .get("ts")
        .and_then(Value::as_str)
        .and_then(crate::query::parse_time)
    else {
        return false;
    };
    since.is_none_or(|s| t >= s) && until.is_none_or(|u| t < u)
}

/// The window to analyse: `--since`/`--until`, or the last `--days`.
fn window(o: &Opts, now: f64) -> (Option<f64>, Option<f64>) {
    let since = o.since.or_else(|| o.days.map(|d| now - d * 86_400.0));
    (since, o.until)
}

/// Run the analysis on the log of this instance (the web endpoint).
pub fn local_report(cfg: &Config, days: Option<f64>, now: f64) -> anyhow::Result<Report> {
    let since = days.map(|d| now - d * 86_400.0);
    let (events, _) = read_dir(Path::new(&cfg.record.dir), since, None)?;
    Ok(analyze(
        &events,
        &settings(cfg, 0, Vec::new()),
        &format!("{} (record)", cfg.record.dir),
    ))
}

/// `rfwatch analyze`.
pub fn run(cfg: &Config, o: &Opts) -> anyhow::Result<()> {
    let now = crate::timefmt::now_unix();
    let (since, until) = window(o, now);
    if let (Some(url), true) = (&o.url, o.remote) {
        let mut path = "/api/v1/analysis".to_string();
        if let Some(d) = o.days {
            let _ = write!(path, "?days={d}");
        }
        let body = http::get(url, &path)?;
        let v: Value = serde_json::from_str(&body)?;
        if o.json {
            println!("{}", serde_json::to_string_pretty(&v["report"])?);
        } else {
            print!("{}", v["text"].as_str().unwrap_or(""));
        }
        return Ok(());
    }
    let rules = o
        .rules
        .as_deref()
        .map(load_rules)
        .transpose()?
        .unwrap_or_default();
    let s = settings(cfg, o.utc_offset_h, rules);
    let (events, source) = if let Some(url) = &o.url {
        let ev = http::history(url, since, until)?;
        (ev, format!("{url}/api/v1/history"))
    } else {
        let dir = o.dir.clone().unwrap_or_else(|| cfg.record.dir.clone());
        let (ev, bad) = read_dir(Path::new(&dir), since, until)?;
        if bad > 0 {
            eprintln!("{bad} unreadable line(s) skipped");
        }
        (ev, dir)
    };
    if events.is_empty() {
        anyhow::bail!("no events in {source} for that window");
    }
    let report = analyze(&events, &s, &source);
    if let Some(out) = &o.out {
        std::fs::write(out, serde_json::to_string_pretty(&report)?)?;
    }
    if o.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render::text(&report));
    }
    Ok(())
}

pub use render::text as render_text;
