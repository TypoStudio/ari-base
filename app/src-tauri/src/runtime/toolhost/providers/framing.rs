//! The two stream framings (plan §2.4): server-sent events (Anthropic, OpenAI-style servers) and
//! newline-delimited JSON (Ollama), read incrementally from arbitrary byte chunks.
//!
//! Both are bounded: a line over [`limits::STREAM_LINE_BYTES`] — measured while it is still
//! arriving, so an endless line is not buffered — or a reply over [`limits::REPLY_BYTES`] fails.
//! A line ends at LF, with a CR before it dropped. A bare CR, which the SSE grammar also allows
//! as a line end, is not one here: none of the three vendors' documented streams uses it, and
//! honouring it would make a chunk ending in CR ambiguous.

use super::ModelError;
use crate::runtime::toolhost::limits;

/// Complete lines out of byte chunks.
#[derive(Debug, Default)]
pub(super) struct Lines {
    pending: Vec<u8>,
    total: usize,
}

impl Lines {
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, ModelError> {
        self.total += bytes.len();
        if self.total > limits::REPLY_BYTES {
            return Err(ModelError::Framing("the reply is over 8 MiB".into()));
        }
        let mut lines = Vec::new();
        let mut rest = bytes;
        while let Some(at) = rest.iter().position(|&b| b == b'\n') {
            self.pending.extend_from_slice(&rest[..at]);
            rest = &rest[at + 1..];
            lines.push(self.take()?);
        }
        self.pending.extend_from_slice(rest);
        if self.pending.len() > limits::STREAM_LINE_BYTES {
            return Err(over_line());
        }
        Ok(lines)
    }

    /// The last line, if the stream ended without a newline after it.
    pub(super) fn finish(&mut self) -> Result<Option<String>, ModelError> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        self.take().map(Some)
    }

    fn take(&mut self) -> Result<String, ModelError> {
        let mut line = std::mem::take(&mut self.pending);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.len() > limits::STREAM_LINE_BYTES {
            return Err(over_line());
        }
        String::from_utf8(line).map_err(|_| ModelError::Framing("a stream line is not UTF-8".into()))
    }
}

fn over_line() -> ModelError {
    ModelError::Framing("a stream line is over 1 MiB".into())
}

/// One server-sent event: its `event:` name, if any, and its `data:` lines joined by LF.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Event {
    pub name: Option<String>,
    pub data: String,
}

/// Server-sent events (WHATWG HTML §9.2.6) out of byte chunks: `data` lines accumulate, a blank
/// line dispatches, `:` lines are comments, `id` and `retry` are ignored (no reconnection — a
/// dropped stream fails the turn rather than replaying a request that may have written).
#[derive(Debug, Default)]
pub(super) struct Sse {
    lines: Lines,
    name: Option<String>,
    data: Option<String>,
}

impl Sse {
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<Vec<Event>, ModelError> {
        let lines = self.lines.push(bytes)?;
        Ok(lines.into_iter().filter_map(|line| self.line(line)).collect())
    }

    /// The stream ended: an event without its blank line is still dispatched.
    pub(super) fn finish(&mut self) -> Result<Vec<Event>, ModelError> {
        let mut events: Vec<Event> = self.lines.finish()?.and_then(|line| self.line(line)).into_iter().collect();
        events.extend(self.dispatch());
        Ok(events)
    }

    fn line(&mut self, line: String) -> Option<Event> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field.to_owned(), value.strip_prefix(' ').unwrap_or(value).to_owned()),
            None => (line, String::new()),
        };
        match field.as_str() {
            "event" => self.name = Some(value),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(&value);
                }
                None => self.data = Some(value),
            },
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<Event> {
        let name = self.name.take();
        self.data.take().map(|data| Event { name, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_any_chunking() {
        let input = b"{\"a\":1}\r\n\n{\"b\":\"\xea\xb0\x80\"}\n{\"c\":3}";
        for size in 1..input.len() {
            let mut lines = Lines::default();
            let mut got = Vec::new();
            for chunk in input.chunks(size) {
                got.extend(lines.push(chunk).unwrap());
            }
            got.extend(lines.finish().unwrap());
            assert_eq!(got, ["{\"a\":1}", "", "{\"b\":\"가\"}", "{\"c\":3}"], "chunk size {size}");
        }
    }

    #[test]
    fn an_endless_line_fails_before_it_is_buffered_whole() {
        let mut lines = Lines::default();
        let chunk = vec![b'x'; 256 * 1024];
        for _ in 0..4 {
            lines.push(&chunk).unwrap();
        }
        assert_eq!(lines.push(b"x"), Err(over_line()));
    }

    #[test]
    fn a_line_of_exactly_one_mib_passes() {
        let mut lines = Lines::default();
        let mut line = vec![b'x'; limits::STREAM_LINE_BYTES];
        line.push(b'\n');
        assert_eq!(lines.push(&line).unwrap()[0].len(), limits::STREAM_LINE_BYTES);
    }

    #[test]
    fn a_reply_over_eight_mib_fails_even_in_short_lines() {
        let mut lines = Lines::default();
        let chunk = b"{}\n".repeat(1024 * 1024);
        lines.push(&chunk).unwrap();
        lines.push(&chunk).unwrap();
        assert!(matches!(lines.push(&chunk), Err(ModelError::Framing(m)) if m.contains("8 MiB")));
    }

    #[test]
    fn invalid_utf8_is_a_framing_error() {
        assert!(matches!(Lines::default().push(b"\xff\n"), Err(ModelError::Framing(_))));
    }

    #[test]
    fn sse_events_are_dispatched_at_blank_lines() {
        let input = ": keep-alive\nevent: ping\ndata: {\"type\": \"ping\"}\n\ndata: one\ndata:two\nid: 7\n\nevent: x\n\ndata: [DONE]";
        for size in [1, 3, 7, input.len()] {
            let mut sse = Sse::default();
            let mut got = Vec::new();
            for chunk in input.as_bytes().chunks(size) {
                got.extend(sse.push(chunk).unwrap());
            }
            got.extend(sse.finish().unwrap());
            assert_eq!(
                got,
                [
                    Event { name: Some("ping".into()), data: "{\"type\": \"ping\"}".into() },
                    Event { name: None, data: "one\ntwo".into() },
                    Event { name: None, data: "[DONE]".into() },
                ],
                "chunk size {size}"
            );
        }
    }
}
