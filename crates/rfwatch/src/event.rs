//! The event record shared by stdout JSON, OTLP logs, SSE and the history.
//!
//! Field names follow the station's existing `dstar-rf` parser where they
//! overlap (`my`, `ur`, `rpt1`, `rpt2`, `dur`, `frames`), so `LogQL` written for
//! it can include RFWatch events.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::timefmt::rfc3339;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[allow(clippy::struct_field_names)] // `event` is the field name the station's queries use
pub struct Event {
    /// RFC 3339 UTC.
    pub ts: String,
    #[serde(skip)]
    pub ts_unix: f64,
    pub event: String,
    pub app: &'static str,
    pub station: String,
    /// The configured channel name on per-channel events (`rf_start`, `rf_end`,
    /// `call`, `cw_id`, `id_overdue`, `id_ok`); absent on stream events (`stats`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub site: String,
    pub mode: String,
    pub source: &'static str,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// Labels stamped on every event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labels {
    pub station: String,
    /// `Some` for a channel's events, `None` for the stream's.
    pub channel: Option<String>,
    pub site: String,
    pub mode: String,
}

impl Event {
    #[must_use]
    pub fn new(labels: &Labels, event: &str, ts_unix: f64) -> Self {
        Self {
            ts: rfc3339(ts_unix),
            ts_unix,
            event: event.to_string(),
            app: "rfwatch",
            station: labels.station.clone(),
            channel: labels.channel.clone(),
            site: labels.site.clone(),
            mode: labels.mode.clone(),
            source: "rf-monitor",
            fields: Map::new(),
        }
    }

    /// Add a field; `None` values are skipped, floats are rounded to 0.1.
    #[must_use]
    pub fn with(mut self, key: &str, value: impl Into<Field>) -> Self {
        if let Some(v) = value.into().0 {
            self.fields.insert(key.to_string(), v);
        }
        self
    }

    #[must_use]
    pub fn json_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| String::from("{}"))
    }
}

/// Field value wrapper so `with` accepts numbers, strings, bools and options.
#[derive(Debug)]
pub struct Field(Option<Value>);

fn round1(v: f64) -> Value {
    serde_json::Number::from_f64((v * 10.0).round() / 10.0).map_or(Value::Null, Value::Number)
}

impl From<&str> for Field {
    fn from(v: &str) -> Self {
        Field(Some(Value::String(v.to_string())))
    }
}
impl From<String> for Field {
    fn from(v: String) -> Self {
        Field(Some(Value::String(v)))
    }
}
impl From<bool> for Field {
    fn from(v: bool) -> Self {
        Field(Some(Value::Bool(v)))
    }
}
impl From<u64> for Field {
    fn from(v: u64) -> Self {
        Field(Some(Value::from(v)))
    }
}
impl From<i64> for Field {
    fn from(v: i64) -> Self {
        Field(Some(Value::from(v)))
    }
}
impl From<u32> for Field {
    fn from(v: u32) -> Self {
        Field(Some(Value::from(v)))
    }
}
impl From<f64> for Field {
    fn from(v: f64) -> Self {
        Field(v.is_finite().then(|| round1(v)))
    }
}
impl From<f32> for Field {
    fn from(v: f32) -> Self {
        Field::from(f64::from(v))
    }
}
impl<T: Into<Field>> From<Option<T>> for Field {
    fn from(v: Option<T>) -> Self {
        v.map_or(Field(None), Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_flat_with_labels() {
        let l = Labels {
            station: "ferro-pi5".into(),
            channel: Some("ferro-pi5".into()),
            site: "home".into(),
            mode: "dmr".into(),
        };
        let e = Event::new(&l, "rf_end", 0.0)
            .with("dur", 2.345_f64)
            .with("src_id", Some(3_192_577_u64))
            .with("my", None::<String>)
            .with("cfo_hz", f32::NAN);
        let v: Value = serde_json::from_str(&e.json_line()).unwrap();
        assert_eq!(v["event"], "rf_end");
        assert_eq!(v["station"], "ferro-pi5");
        assert_eq!(v["channel"], "ferro-pi5");
        let stream = Labels {
            channel: None,
            ..l.clone()
        };
        let s: Value =
            serde_json::from_str(&Event::new(&stream, "stats", 0.0).json_line()).unwrap();
        assert!(s.get("channel").is_none());
        assert_eq!(v["ts"], "1970-01-01T00:00:00.000Z");
        assert_eq!(v["dur"], 2.3);
        assert_eq!(v["src_id"], 3_192_577);
        assert!(v.get("my").is_none() && v.get("cfo_hz").is_none() && v.get("ts_unix").is_none());
    }
}
