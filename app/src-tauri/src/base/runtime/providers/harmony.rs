//! GPT-OSS Harmony channel markers in OpenAI-dialect text (plan §2.4: "keep being stripped, on
//! text only"). [`sanitize`] is `transports::openai_compat::sanitize_harmony` copied unchanged in
//! behaviour; P4 deletes the original with that transport. [`Stream`] is new: it lets deltas
//! through until a marker appears and then holds the rest back, so the reply's final text is the
//! sanitized whole and no marker or analysis channel is ever shown as a delta.

/// Strip `<|channel|>…<|message|>…<|return|>` markers and keep only the final message body.
/// Returns the input unchanged when it has no marker.
pub(super) fn sanitize(s: &str) -> String {
    if !s.contains("<|") {
        return s.to_string();
    }
    let mut sink = Sink::Drop;
    let mut acc = Acc::default();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seg_start = 0;
    while i < len {
        if bytes[i] == b'<' && i + 1 < len && bytes[i + 1] == b'|' {
            acc.flush(sink, &s[seg_start..i]);
            let mstart = i + 2;
            let mut j = mstart;
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            if j >= len {
                // Unterminated marker: flush the remainder to the previous sink and stop.
                seg_start = i;
                break;
            }
            let mut body = &s[mstart..j];
            if body.ends_with('|') {
                body = &body[..body.len() - 1];
            }
            sink = match body {
                "channel" => Sink::ChannelName,
                "message" => Sink::MessageBody,
                _ => Sink::Drop,
            };
            i = j + 1;
            seg_start = i;
        } else {
            i += 1;
        }
    }
    acc.flush(sink, &s[seg_start..len]);
    if acc.saw_final && !acc.final_body.trim().is_empty() {
        acc.final_body.trim().to_string()
    } else if !acc.any_body.trim().is_empty() {
        acc.any_body.trim().to_string()
    } else {
        strip_markers(s).trim().to_string()
    }
}

fn strip_markers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seg_start = 0;
    while i < len {
        if bytes[i] == b'<' && i + 1 < len && bytes[i + 1] == b'|' {
            out.push_str(&s[seg_start..i]);
            let mut j = i + 2;
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            i = if j < len { j + 1 } else { len };
            seg_start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[seg_start..]);
    out
}

#[derive(Default)]
struct Acc {
    channel: String,
    final_body: String,
    any_body: String,
    saw_final: bool,
}

impl Acc {
    fn flush(&mut self, sink: Sink, text: &str) {
        if text.is_empty() {
            return;
        }
        match sink {
            Sink::Drop => {}
            Sink::ChannelName => {
                self.channel.clear();
                self.channel.push_str(text.trim());
            }
            Sink::MessageBody => {
                if self.channel == "final" {
                    self.saw_final = true;
                    self.final_body.push_str(text);
                }
                self.any_body.push_str(text);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Sink {
    Drop,
    ChannelName,
    MessageBody,
}

/// Streamed text with markers held back.
#[derive(Debug, Default)]
pub(super) struct Stream {
    all: String,
    shown: usize,
    marked: bool,
}

impl Stream {
    /// What of this delta may be shown now.
    pub(super) fn push(&mut self, delta: &str) -> Option<String> {
        self.all.push_str(delta);
        // Everything before `shown` was searched already, and a `<` is never shown last.
        if self.marked || self.all[self.shown..].contains("<|") {
            self.marked = true;
            return None;
        }
        // A trailing `<` may be the start of a marker the next delta completes.
        let safe = if self.all.ends_with('<') { self.all.len() - 1 } else { self.all.len() };
        (safe > self.shown).then(|| {
            let out = self.all[self.shown..safe].to_owned();
            self.shown = safe;
            out
        })
    }

    /// The reply's text, and what of it was not shown yet — nothing when the sanitized text no
    /// longer begins with what was shown (the final text is then only in the reply).
    pub(super) fn finish(self) -> (String, Option<String>) {
        let shown = self.all[..self.shown].to_owned();
        let text = if self.marked { sanitize(&self.all) } else { self.all };
        let rest = text.strip_prefix(shown.as_str()).filter(|r| !r.is_empty()).map(str::to_owned);
        (text, rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_final_channel_is_kept_and_the_analysis_dropped() {
        let s = "<|channel|>analysis<|message|>thinking…<|end|><|start|>assistant<|channel|>final<|message|>Hello.<|return|>";
        assert_eq!(sanitize(s), "Hello.");
        assert_eq!(sanitize("<|channel>final<|message>Hi<|return>"), "Hi");
        assert_eq!(sanitize("plain <b>text</b>"), "plain <b>text</b>");
        // No message body at all: the markers are stripped and the rest kept, as before.
        assert_eq!(sanitize("<|channel|>analysis"), "analysis");
    }

    #[test]
    fn a_plain_stream_is_shown_as_it_comes_with_a_trailing_angle_held() {
        let mut stream = Stream::default();
        assert_eq!(stream.push("a <"), Some("a ".into()));
        assert_eq!(stream.push("b> c"), Some("<b> c".into()));
        assert_eq!(stream.finish(), ("a <b> c".into(), None));
    }

    #[test]
    fn a_marker_split_across_deltas_is_never_shown() {
        let mut stream = Stream::default();
        let mut shown = String::new();
        for delta in ["<", "|channel|>analysis<|mess", "age|>secret<|end|><|channel|>final<|message|>", "Answer", "<|return|>"] {
            shown.extend(stream.push(delta));
        }
        assert_eq!(shown, "");
        let (text, rest) = stream.finish();
        assert_eq!(text, "Answer");
        assert_eq!(rest, Some("Answer".into()));
    }
}
