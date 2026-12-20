//! Durable event log (`[record]`, decision 39).
//!
//! The in-memory history (`/api/v1/history`) is lost on every restart, and
//! instances restart daily on `podman auto-update`. For `rfwatch analyze` to
//! characterise a channel over days or weeks, the monitor appends its events
//! to daily NDJSON files under `record.dir`:
//!
//! - `events-YYYY-MM-DD.ndjson` (UTC day of each event's `ts`), one event per
//!   line, the same object as on stdout. `rf_start` is left out (`rf_end`
//!   carries `start`), and the 10-minute `stats` is replaced by the
//!   recorder's own snapshot every `record.stats_interval_s`; `stats` with a
//!   `change` (SDR up/down) is kept.
//! - Writes are batched: lines collect in memory and go out every
//!   `record.flush_s` with one `write` and one `fdatasync`, cheap on an SD card.
//! - Bounded: files older than `record.retention_days` are deleted, then the
//!   oldest until the total is under `record.max_mb`. If today's file alone
//!   reaches the cap, writing stops until the next day.
//! - Not a hard dependency: an I/O error is logged once (warn), the batch is
//!   dropped, and the next flush tries again. Lines pending beyond
//!   [`MAX_PENDING`] are dropped and counted.
//! - Restarts append to the day's file; a partial last line (power cut mid-write)
//!   is ended with a newline first, and readers skip lines that don't parse.
//!
//! Clock-free like the monitor: every call takes the time.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use crate::event::Event;
use crate::timefmt::rfc3339;

/// Lines kept in memory between flushes; more are dropped (and counted).
pub const MAX_PENDING: usize = 20_000;
/// File name prefix and suffix: `events-2026-12-20.ndjson`.
pub const FILE_PREFIX: &str = "events-";
pub const FILE_SUFFIX: &str = ".ndjson";

/// Settings, from `[record]`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordConfig {
    pub dir: PathBuf,
    pub retention_days: u32,
    pub max_bytes: u64,
}

impl RecordConfig {
    #[must_use]
    pub fn from_config(r: &rfwatch_config::Record) -> Self {
        Self {
            dir: PathBuf::from(&r.dir),
            retention_days: r.retention_days,
            max_bytes: u64::from(r.max_mb) * 1_000_000,
        }
    }
}

/// Counters for logs and tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordStats {
    pub lines_written: u64,
    pub bytes_written: u64,
    /// Lines lost to I/O errors, the size cap or a full buffer.
    pub lines_dropped: u64,
    pub write_errors: u64,
    pub files_deleted: u64,
}

/// The open file of one day.
#[derive(Debug)]
struct Open {
    day: i64,
    file: File,
    size: u64,
}

#[derive(Debug)]
pub struct Recorder {
    cfg: RecordConfig,
    /// (UTC day, line with its newline)
    pending: Vec<(i64, String)>,
    open: Option<Open>,
    /// Bytes of the files other than the open one (from the last scan).
    others_bytes: u64,
    /// Day whose file hit the size cap: nothing more is written that day.
    full_day: Option<i64>,
    /// Last scan for retention, as a UTC day.
    pruned_day: Option<i64>,
    failing: bool,
    pub stats: RecordStats,
}

/// UTC day number (days since 1970-01-01) of a Unix time.
#[must_use]
pub fn day_of(t: f64) -> i64 {
    (t / 86_400.0).floor() as i64
}

/// `events-YYYY-MM-DD.ndjson` for a UTC day.
#[must_use]
pub fn file_name(day: i64) -> String {
    let date = rfc3339(day as f64 * 86_400.0);
    format!("{FILE_PREFIX}{}{FILE_SUFFIX}", &date[..10])
}

/// The UTC day of an `events-YYYY-MM-DD.ndjson` name.
#[must_use]
pub fn day_of_name(name: &str) -> Option<i64> {
    let date = name.strip_prefix(FILE_PREFIX)?.strip_suffix(FILE_SUFFIX)?;
    if date.len() != 10 {
        return None;
    }
    crate::query::parse_time(&format!("{date}T00:00:00Z")).map(day_of)
}

/// The log files in `dir`, oldest first: (day, path, size).
pub fn list_files(dir: &Path) -> io::Result<Vec<(i64, PathBuf, u64)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(day) = name.to_str().and_then(day_of_name) else {
            continue;
        };
        let size = entry.metadata().map_or(0, |m| m.len());
        out.push((day, entry.path(), size));
    }
    out.sort_by_key(|f| f.0);
    Ok(out)
}

impl Recorder {
    /// Nothing touches the disk until the first [`Recorder::flush`].
    #[must_use]
    pub fn new(cfg: RecordConfig) -> Self {
        Self {
            cfg,
            pending: Vec::new(),
            open: None,
            others_bytes: 0,
            full_day: None,
            pruned_day: None,
            failing: false,
            stats: RecordStats::default(),
        }
    }

    /// Whether `e` goes into the log (see the module docs).
    #[must_use]
    pub fn keeps(e: &Event) -> bool {
        match e.event.as_str() {
            "rf_start" => false,
            "stats" => e.fields.contains_key("change"),
            _ => true,
        }
    }

    /// Queue an event the monitor emitted (filtered by [`Recorder::keeps`]).
    pub fn push(&mut self, e: &Event) {
        if Self::keeps(e) {
            self.push_line(e);
        }
    }

    /// Queue a `stats` snapshot (the recorder's own cadence).
    pub fn push_snapshot(&mut self, e: &Event) {
        self.push_line(e);
    }

    fn push_line(&mut self, e: &Event) {
        if self.pending.len() >= MAX_PENDING {
            self.stats.lines_dropped += 1;
            return;
        }
        let mut line = e.json_line();
        line.push('\n');
        self.pending.push((day_of(e.ts_unix), line));
    }

    #[cfg(test)]
    #[must_use]
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Write the queued lines (one write and one fdatasync per day touched) and
    /// apply retention once per day. Errors are logged and swallowed.
    pub fn flush(&mut self, now: f64) {
        let today = day_of(now);
        if self.pruned_day != Some(today) {
            match self.prune(today) {
                Ok(()) => self.pruned_day = Some(today),
                Err(e) => self.fail("retention scan", &e),
            }
        }
        let pending = std::mem::take(&mut self.pending);
        let mut i = 0;
        while i < pending.len() {
            let day = pending[i].0;
            let mut j = i;
            let mut batch = String::new();
            while j < pending.len() && pending[j].0 == day {
                batch.push_str(&pending[j].1);
                j += 1;
            }
            let n = (j - i) as u64;
            match self.write_day(day, &batch) {
                Ok(true) => {
                    self.stats.lines_written += n;
                    self.stats.bytes_written += batch.len() as u64;
                    if self.failing {
                        self.failing = false;
                        tracing::info!(dir = %self.cfg.dir.display(), "event log writable again");
                    }
                }
                Ok(false) => self.stats.lines_dropped += n,
                Err(e) => {
                    self.stats.lines_dropped += n;
                    self.stats.write_errors += 1;
                    self.open = None; // reopen next time
                    self.fail("write", &e);
                }
            }
            i = j;
        }
    }

    fn fail(&mut self, what: &str, e: &io::Error) {
        if !self.failing {
            self.failing = true;
            tracing::warn!(dir = %self.cfg.dir.display(), error = %e, "event log {what} failed; monitoring continues, events are not recorded");
        }
    }

    /// Append `batch` to `day`'s file. `Ok(false)` = dropped by the size cap.
    fn write_day(&mut self, day: i64, batch: &str) -> io::Result<bool> {
        if self.full_day == Some(day) {
            return Ok(false);
        }
        if self.open.as_ref().is_none_or(|o| o.day != day) {
            self.open_day(day)?;
        }
        let total = self.others_bytes + self.open.as_ref().map_or(0, |o| o.size);
        if total + batch.len() as u64 > self.cfg.max_bytes {
            // Make room: the oldest other files go first.
            self.prune_to(self.cfg.max_bytes.saturating_sub(batch.len() as u64), day)?;
            let total = self.others_bytes + self.open.as_ref().map_or(0, |o| o.size);
            if total + batch.len() as u64 > self.cfg.max_bytes {
                self.full_day = Some(day);
                tracing::warn!(dir = %self.cfg.dir.display(), max_mb = self.cfg.max_bytes / 1_000_000, "event log at record.max_mb; not recording until the next UTC day");
                return Ok(false);
            }
        }
        let Some(o) = self.open.as_mut() else {
            return Ok(false);
        };
        o.file.write_all(batch.as_bytes())?;
        o.file.sync_data()?;
        o.size += batch.len() as u64;
        Ok(true)
    }

    /// Open (create or append to) `day`'s file, ending a partial last line.
    fn open_day(&mut self, day: i64) -> io::Result<()> {
        fs::create_dir_all(&self.cfg.dir)?;
        if let Some(o) = self.open.take() {
            self.others_bytes += o.size;
        }
        let path = self.cfg.dir.join(file_name(day));
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        let mut size = file.metadata()?.len();
        if size > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::Start(size - 1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
                size += 1;
            }
        }
        // `others_bytes` must not count this file.
        self.others_bytes = list_files(&self.cfg.dir)?
            .iter()
            .filter(|f| f.0 != day)
            .map(|f| f.2)
            .sum();
        self.open = Some(Open { day, file, size });
        Ok(())
    }

    /// Delete files older than the retention, then the oldest while over the cap.
    fn prune(&mut self, today: i64) -> io::Result<()> {
        if !self.cfg.dir.exists() {
            return Ok(());
        }
        let keep_from = today - i64::from(self.cfg.retention_days) + 1;
        for (day, path, _) in list_files(&self.cfg.dir)? {
            if day < keep_from && self.open.as_ref().is_none_or(|o| o.day != day) {
                fs::remove_file(&path)?;
                self.stats.files_deleted += 1;
            }
        }
        self.prune_to(self.cfg.max_bytes, today)
    }

    /// Delete the oldest files (never `keep_day`'s or the open one) until the
    /// total is at most `target` bytes.
    fn prune_to(&mut self, target: u64, keep_day: i64) -> io::Result<()> {
        if !self.cfg.dir.exists() {
            return Ok(());
        }
        let files = list_files(&self.cfg.dir)?;
        let open_day = self.open.as_ref().map(|o| o.day);
        let size_of = |f: &(i64, PathBuf, u64)| {
            if Some(f.0) == open_day {
                self.open.as_ref().map_or(f.2, |o| o.size)
            } else {
                f.2
            }
        };
        let mut total: u64 = files.iter().map(size_of).sum();
        for f in &files {
            if total <= target {
                break;
            }
            if f.0 == keep_day || Some(f.0) == open_day {
                continue;
            }
            fs::remove_file(&f.1)?;
            self.stats.files_deleted += 1;
            total -= f.2;
        }
        let open_size = self.open.as_ref().map_or(0, |o| o.size);
        self.others_bytes = total.saturating_sub(open_size);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Labels;
    use serde_json::Value;

    const DAY: f64 = 86_400.0;
    /// 2026-12-20T00:00:00Z
    const T0: f64 = 1_797_724_800.0;

    fn labels() -> Labels {
        Labels {
            station: "t".into(),
            channel: Some("t".into()),
            site: "s".into(),
            mode: "dmr".into(),
        }
    }
    fn ev(name: &str, t: f64) -> Event {
        Event::new(&labels(), name, t)
            .with("kind", "call")
            .with("dur", 2.0)
    }
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rfwatch-record-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }
    fn cfg(dir: &Path, retention_days: u32, max_bytes: u64) -> RecordConfig {
        RecordConfig {
            dir: dir.to_path_buf(),
            retention_days,
            max_bytes,
        }
    }
    fn lines(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
    fn names(dir: &Path) -> Vec<String> {
        list_files(dir)
            .unwrap()
            .iter()
            .map(|f| f.1.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn file_names_round_trip() {
        assert_eq!(file_name(day_of(T0)), "events-2026-12-20.ndjson");
        assert_eq!(day_of_name("events-2026-12-20.ndjson"), Some(day_of(T0)));
        assert_eq!(day_of(T0 - 0.001), day_of(T0) - 1);
        for bad in [
            "events-2026-12-20.json",
            "x-2026-12-20.ndjson",
            "events-20261220.ndjson",
        ] {
            assert_eq!(day_of_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn filters_batches_and_rotates_by_event_day() {
        let dir = tmp("rotate");
        let mut r = Recorder::new(cfg(&dir, 30, 10_000_000));
        r.push(&ev("rf_start", T0 + 10.0));
        r.push(&ev("rf_end", T0 + 12.0));
        r.push(&Event::new(&labels(), "stats", T0 + 13.0)); // the 10-min stdout one
        r.push(&Event::new(&labels(), "stats", T0 + 14.0).with("change", "sdr_down"));
        r.push_snapshot(&Event::new(&labels(), "stats", T0 + 15.0));
        assert_eq!(r.pending(), 3);
        assert!(!dir.exists(), "nothing written before a flush");
        r.flush(T0 + 60.0);
        let day1 = dir.join("events-2026-12-20.ndjson");
        let got: Vec<String> = lines(&day1)
            .iter()
            .map(|v| v["event"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(got, ["rf_end", "stats", "stats"]);
        // Around midnight: each line goes to its own day's file.
        r.push(&ev("rf_end", T0 + DAY - 1.0));
        r.push(&ev("cw_id", T0 + DAY + 1.0));
        r.flush(T0 + DAY + 30.0);
        assert_eq!(lines(&day1).len(), 4);
        assert_eq!(lines(&dir.join("events-2026-12-21.ndjson")).len(), 1);
        assert_eq!(r.stats.lines_written, 5);
        assert_eq!(r.stats.lines_dropped, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_appends_and_repairs_a_partial_line() {
        let dir = tmp("restart");
        let mut r = Recorder::new(cfg(&dir, 30, 10_000_000));
        r.push(&ev("rf_end", T0 + 1.0));
        r.flush(T0 + 2.0);
        drop(r);
        // A power cut mid-write left half a line.
        let path = dir.join("events-2026-12-20.ndjson");
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"{\"ts\":\"2026-12-20T00:00:0").unwrap();
        drop(f);
        let mut r = Recorder::new(cfg(&dir, 30, 10_000_000));
        r.push(&ev("cw_id", T0 + 100.0));
        r.flush(T0 + 101.0);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3);
        let parsed = lines(&path);
        assert_eq!(
            parsed.len(),
            2,
            "the partial line is skipped, both events kept"
        );
        assert_eq!(parsed[1]["event"], "cw_id");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_deletes_old_days() {
        let dir = tmp("retention");
        fs::create_dir_all(&dir).unwrap();
        for d in 0..10 {
            fs::write(dir.join(file_name(day_of(T0) - d)), "{}\n").unwrap();
        }
        fs::write(dir.join("notes.txt"), "kept").unwrap();
        let mut r = Recorder::new(cfg(&dir, 3, 10_000_000));
        r.push(&ev("rf_end", T0 + 5.0));
        r.flush(T0 + 6.0);
        assert_eq!(
            names(&dir),
            [
                "events-2026-12-18.ndjson",
                "events-2026-12-19.ndjson",
                "events-2026-12-20.ndjson"
            ]
        );
        assert!(dir.join("notes.txt").exists(), "other files are left alone");
        assert_eq!(r.stats.files_deleted, 7);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn size_cap_drops_oldest_files_then_stops_for_the_day() {
        let dir = tmp("cap");
        fs::create_dir_all(&dir).unwrap();
        let old = "x".repeat(3_000) + "\n";
        for d in 1..=3 {
            fs::write(dir.join(file_name(day_of(T0) - d)), &old).unwrap();
        }
        let line_len = ev("rf_end", T0).json_line().len() as u64 + 1;
        let cap = 7_000 + 3 * line_len;
        let mut r = Recorder::new(cfg(&dir, 30, cap));
        for i in 0..3 {
            r.push(&ev("rf_end", T0 + f64::from(i)));
        }
        r.flush(T0 + 10.0);
        // 9 kB of old files + today's 3 lines > cap: the oldest day went.
        assert_eq!(names(&dir).len(), 3);
        assert!(!dir.join("events-2026-12-17.ndjson").exists());
        assert_eq!(r.stats.lines_written, 3);
        // Fill today until it alone exceeds what is left: older days go, then it stops.
        for i in 0..200 {
            r.push(&ev("rf_end", T0 + 100.0 + f64::from(i)));
            r.flush(T0 + 100.0 + f64::from(i));
        }
        let total: u64 = list_files(&dir).unwrap().iter().map(|f| f.2).sum();
        assert!(total <= cap, "{total} > {cap}");
        assert_eq!(names(&dir), ["events-2026-12-20.ndjson"]);
        assert!(r.stats.lines_dropped > 0);
        let written = r.stats.lines_written;
        // The next day writes again.
        r.push(&ev("rf_end", T0 + DAY + 1.0));
        r.flush(T0 + DAY + 2.0);
        assert_eq!(r.stats.lines_written, written + 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn io_failure_warns_drops_and_recovers() {
        let base = tmp("fail");
        fs::create_dir_all(&base).unwrap();
        // `dir` is a regular file: create_dir_all and open fail.
        let dir = base.join("events");
        fs::write(&dir, "not a directory").unwrap();
        let mut r = Recorder::new(cfg(&dir, 30, 10_000_000));
        r.push(&ev("rf_end", T0 + 1.0));
        r.flush(T0 + 2.0);
        assert_eq!(r.stats.write_errors, 1);
        assert_eq!(r.stats.lines_dropped, 1);
        assert!(r.failing);
        // Fixed: the next flush writes.
        fs::remove_file(&dir).unwrap();
        r.pruned_day = None;
        r.push(&ev("rf_end", T0 + 3.0));
        r.flush(T0 + 4.0);
        assert_eq!(r.stats.lines_written, 1);
        assert!(!r.failing);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pending_is_bounded() {
        let mut r = Recorder::new(cfg(Path::new("/nonexistent/never"), 30, 1));
        for i in 0..(MAX_PENDING + 5) {
            r.push(&ev("rf_end", T0 + i as f64));
        }
        assert_eq!(r.pending(), MAX_PENDING);
        assert_eq!(r.stats.lines_dropped, 5);
    }
}
