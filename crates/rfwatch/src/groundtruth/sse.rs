//! Incremental Server-Sent Events parser (the WHATWG `text/event-stream` format).
//!
//! Bytes go in as they arrive; whole events come out. Lines end in `\n` or
//! `\r\n` (a lone `\r` is not treated as a line end; axum never sends one).

/// One dispatched event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// `event:` field, `message` when absent.
    pub event: String,
    /// `data:` lines joined with `\n`.
    pub data: String,
    /// The last event id in force when this event was dispatched.
    pub id: Option<String>,
}

/// Longest line accepted (FerroSpot's `snapshot` with the `history` topic is
/// the largest event; without it, about 12 KB).
pub const MAX_LINE: usize = 1 << 20;
/// Most data accepted for one event.
pub const MAX_EVENT: usize = 4 << 20;

#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: String,
    data: String,
    has_data: bool,
    last_id: Option<String>,
}

impl SseParser {
    /// The id to send back as `Last-Event-ID` on reconnect.
    #[must_use]
    pub fn last_id(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    /// Drop a half-received event (a new connection starts clean; the id stays).
    pub fn reset(&mut self) {
        self.buf.clear();
        self.event.clear();
        self.data.clear();
        self.has_data = false;
    }

    /// Feed bytes; returns the events they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>, String> {
        let mut out = Vec::new();
        self.buf.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(i) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let end = start + i;
            let line = self.buf[start..end]
                .strip_suffix(b"\r")
                .unwrap_or(&self.buf[start..end]);
            let line = String::from_utf8_lossy(line).into_owned();
            start = end + 1;
            if let Some(e) = self.line(&line)? {
                out.push(e);
            }
        }
        self.buf.drain(..start);
        if self.buf.len() > MAX_LINE {
            return Err(format!("SSE line longer than {MAX_LINE} bytes"));
        }
        Ok(out)
    }

    fn line(&mut self, line: &str) -> Result<Option<SseEvent>, String> {
        if line.is_empty() {
            return Ok(self.dispatch());
        }
        if line.starts_with(':') {
            return Ok(None); // comment / keep-alive
        }
        let (field, value) = line
            .split_once(':')
            .map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "event" => value.clone_into(&mut self.event),
            "data" => {
                if self.data.len() + value.len() > MAX_EVENT {
                    return Err(format!("SSE event larger than {MAX_EVENT} bytes"));
                }
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.last_id = Some(value.to_string()),
            _ => {} // retry and unknown fields
        }
        Ok(None)
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = std::mem::take(&mut self.event);
        if !self.has_data {
            return None;
        }
        self.has_data = false;
        Some(SseEvent {
            event: if event.is_empty() {
                "message".into()
            } else {
                event
            },
            data: std::mem::take(&mut self.data),
            id: self.last_id.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_split_across_chunks() {
        let mut p = SseParser::default();
        let wire = "id: ab-1\nevent: call\ndata: {\"a\":1}\n\n: keep-alive\n\nevent: heartbeat\r\ndata: {}\r\n\r\n";
        let mut got = Vec::new();
        for chunk in wire.as_bytes().chunks(3) {
            got.extend(p.feed(chunk).unwrap());
        }
        assert_eq!(
            got,
            [
                SseEvent {
                    event: "call".into(),
                    data: "{\"a\":1}".into(),
                    id: Some("ab-1".into())
                },
                SseEvent {
                    event: "heartbeat".into(),
                    data: "{}".into(),
                    id: Some("ab-1".into())
                },
            ]
        );
        assert_eq!(p.last_id(), Some("ab-1"));
    }

    #[test]
    fn multi_line_data_default_name_and_no_data() {
        let mut p = SseParser::default();
        let got = p
            .feed(b"data: one\ndata:two\n\nevent: x\n\nretry: 5\ndata\n\n")
            .unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].event, "message");
        assert_eq!(got[0].data, "one\ntwo");
        // `event: x` without data dispatches nothing; a bare `data` is an empty line of data.
        assert_eq!(got[1].event, "message");
        assert_eq!(got[1].data, "");
    }

    #[test]
    fn reset_drops_a_partial_event_and_long_lines_fail() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed(b"id: 7\n\nevent: call\ndata: {\"hal").unwrap(),
            Vec::<SseEvent>::new()
        );
        p.reset();
        let got = p.feed(b"event: heartbeat\ndata: {}\n\n").unwrap();
        assert_eq!(got[0].event, "heartbeat");
        assert_eq!(got[0].id.as_deref(), Some("7"));
        let mut p = SseParser::default();
        assert!(p.feed(&vec![b'x'; MAX_LINE + 1]).is_err());
    }
}
