//! Fitting a turn's requests into the model's context window.
//!
//! A local server runs a model at a fixed window (the built-in model at 16K–64K tokens) and refuses
//! a request over it — llama.cpp with "request (17225 tokens) exceeds the available context size
//! (16384 tokens)". An app that offers many tools and long instructions, and whose tools answer at
//! length, fills such a window in a few calls, and every later turn of the conversation would be
//! refused the same way. So the loop learns the window from the refusal (and how many tokens a byte
//! of the request came to), and from then on sends each request cut to fit: what the model read
//! earlier is shortened first, the newest results last. The kept history is never cut — only what
//! one request carries. Pictures a tool answered with are never in the messages: a request that
//! carries them counts each as fixed room ([`picture_bytes`]), and goes without them when the
//! messages do not fit beside them.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Map, Value};

use super::providers::{Message, ModelError, RawArguments, ToolResult};
use super::toolhost::ToolSpec;

/// What a server said when a request did not fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Overflow {
    /// Tokens the request came to.
    pub asked: u64,
    /// Tokens the window holds.
    pub window: u64,
}

/// The overflow `error` reports, in the words of llama.cpp, OpenAI-style servers (vLLM, LM Studio's
/// OpenAI mode) or Anthropic; `None` for any other error.
pub(crate) fn overflow(error: &ModelError) -> Option<Overflow> {
    let ModelError::Status { status: 400 | 413, message } = error else { return None };
    let m = message.to_ascii_lowercase();
    // llama.cpp: "request (17225 tokens) exceeds the available context size (16384 tokens)".
    if let (Some(asked), Some(window)) = (number_after(&m, "request ("), number_after(&m, "context size (")) {
        return Some(Overflow { asked, window });
    }
    // OpenAI: "maximum context length is 16384 tokens. However, your messages resulted in 17225
    // tokens" / "you requested 17225 tokens".
    if let Some(window) = number_after(&m, "maximum context length is ") {
        let asked = number_after(&m, "resulted in ").or_else(|| number_after(&m, "requested "))?;
        return Some(Overflow { asked, window });
    }
    // Anthropic: "prompt is too long: 210000 tokens > 200000 maximum".
    if let Some(asked) = number_after(&m, "prompt is too long: ") {
        let window = number_after(&m, " tokens > ")?;
        return Some(Overflow { asked, window });
    }
    None
}

/// `n` with a comma every three digits, as a person reads it.
pub(crate) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The whole number right after the first `marker` in `text`.
fn number_after(text: &str, marker: &str) -> Option<u64> {
    let rest = &text[text.find(marker)? + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == ',').filter(|c| *c != ',').collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// What the loop knows of a runner's model, learned this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    /// Tokens the window holds, once a server said so.
    pub tokens: Option<u64>,
    /// Tokens per 1000 bytes of request, as the server counted the last one.
    pub per_kb: u64,
}

/// Before any count: about 2.5 bytes a token — more than English text or Korean (3 bytes a
/// character, about a token each) come to, so a first guess cuts more, not less.
const GUESSED_PER_KB: u64 = 400;

impl Default for Window {
    fn default() -> Self {
        Window { tokens: None, per_kb: GUESSED_PER_KB }
    }
}

static WINDOWS: Mutex<Option<HashMap<String, Window>>> = Mutex::new(None);

/// What is known of `key` (a runner and a model).
pub(crate) fn known(key: &str) -> Window {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|w| w.get(key).copied()).unwrap_or_default()
}

fn remember(key: &str, window: Window) {
    let mut all = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    if all.len() >= 64 && !all.contains_key(key) {
        all.clear();
    }
    all.insert(key.to_string(), window);
}

/// A request of `bytes` was refused as `over`: the window, and the rate it shows.
pub(crate) fn learn_overflow(key: &str, over: Overflow, bytes: usize) {
    remember(key, Window { tokens: Some(over.window), per_kb: rate(over.asked, bytes) });
}

/// A request of `bytes` was read as `input` tokens: once the window is known, a higher rate than the
/// one held is taken (a lower one is not — a server may count only what it had not cached).
pub(crate) fn learn_count(key: &str, input: u64, bytes: usize) {
    let mut window = known(key);
    if input == 0 || bytes < 1000 || window.tokens.is_none() {
        return;
    }
    let seen = rate(input, bytes);
    if seen > window.per_kb {
        window.per_kb = seen;
        remember(key, window);
    }
}

/// Tokens per 1000 bytes, rounded up, with a twentieth more for what the template adds.
fn rate(tokens: u64, bytes: usize) -> u64 {
    let per = (tokens.saturating_mul(1000)).div_ceil(bytes.max(1) as u64);
    (per + per / 20).clamp(50, 2000)
}

/// The bytes a request spends on what is not cut: the system text and the tools offered.
pub(crate) fn fixed_bytes(system: &str, tools: &[ToolSpec]) -> usize {
    system.len() + tools.iter().map(|t| t.name.as_str().len() + t.description.len() + t.input_schema.raw().to_string().len() + 40).sum::<usize>()
}

/// Tokens one tool picture is counted at: about what Claude reads a screen of 1568×1000 px as
/// (width × height / 750); a local vision model reads one in fewer.
const PICTURE_TOKENS: u64 = 2_000;

/// The bytes `count` pictures are counted as, at `window`'s rate — so a request that carries a
/// step's pictures (`ModelRequest::result_pictures`) leaves them room like fixed text.
pub(crate) fn picture_bytes(count: usize, window: Window) -> usize {
    (count as u64 * PICTURE_TOKENS * 1000 / window.per_kb.max(1)) as usize
}

/// The bytes `messages` come to as a request carries them, roughly.
pub(crate) fn message_bytes(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| match m {
            Message::User(text) => text.len() + 16,
            Message::Assistant { text, calls } => text.len() + 16 + calls.iter().map(|c| c.name.len() + arguments_bytes(&c.arguments) + 40).sum::<usize>(),
            Message::ToolResults(results) => results.iter().map(|r| r.text.len() + r.name.len() + 40).sum(),
        })
        .sum()
}

fn arguments_bytes(arguments: &RawArguments) -> usize {
    match arguments {
        RawArguments::Object(map) => Value::Object(map.clone()).to_string().len(),
        RawArguments::Text(text) => text.len(),
    }
}

/// How many bytes of messages a request may carry under `window`, after `fixed` bytes of system
/// text and tools and room for a reply of up to `max_output` tokens (at most a quarter of the
/// window), with a tenth to spare. `None` while the window is not known.
pub(crate) fn room(window: Window, fixed: usize, max_output: u32) -> Option<usize> {
    let tokens = window.tokens?;
    let reply = (max_output as u64).min(tokens / 4);
    let usable = tokens.saturating_sub(reply) * 9 / 10;
    let bytes = usable.saturating_mul(1000) / window.per_kb.max(1);
    Some((bytes as usize).saturating_sub(fixed))
}

/// What is said in place of what a request leaves out of a result or an argument.
const LEFT_OUT: &str = "[… shortened to fit the model's context; call the tool again if you need the rest]";

/// `messages` cut to at most `room` bytes, or `None` when even the turn's prompt and its newest
/// results, shortened, do not fit. In order, until it fits:
/// 1. results before this turn's newest step's, to 1,500 bytes each;
/// 2. long text in the arguments of calls before this turn's newest step's, to 300 bytes each;
/// 3. earlier turns, oldest first, whole — a call never parted from its result;
/// 4. earlier results and arguments of this turn, to 300 and 120 bytes;
/// 5. long text in the arguments of this turn's newest calls, to 1,000 bytes;
/// 6. the newest step's results, evenly, to what is left (no less than 1,000 bytes each).
///
/// The turn's prompt (the last [`Message::User`]) is never cut.
pub(crate) fn fit(messages: &[Message], room: usize) -> Option<Vec<Message>> {
    if message_bytes(messages) <= room {
        return Some(messages.to_vec());
    }
    let mut out = messages.to_vec();
    let prompt = out.iter().rposition(|m| matches!(m, Message::User(_)))?;
    // This turn's newest step, if it has one: an earlier turn's are shortened like the rest.
    let newest_results = out.iter().rposition(|m| matches!(m, Message::ToolResults(_))).filter(|i| *i > prompt);
    let newest_calls = out.iter().rposition(|m| matches!(m, Message::Assistant { calls, .. } if !calls.is_empty())).filter(|i| *i > prompt);
    let fits = |out: &Vec<Message>| message_bytes(out) <= room;

    let shorten = |out: &mut Vec<Message>, result_max: usize, argument_max: usize, from: usize| {
        for (i, m) in out.iter_mut().enumerate().skip(from) {
            match m {
                Message::ToolResults(results) if Some(i) != newest_results => {
                    for r in results.iter_mut() {
                        shorten_result(r, result_max);
                    }
                }
                Message::Assistant { calls, .. } if Some(i) != newest_calls => {
                    for c in calls.iter_mut() {
                        c.arguments = shorten_arguments(&c.arguments, argument_max);
                    }
                }
                _ => {}
            }
        }
    };
    shorten(&mut out, 1500, 300, 0);
    if fits(&out) {
        return Some(out);
    }
    // Earlier turns, oldest first: each starts at a user prompt.
    let mut prompt = prompt;
    let (mut newest_results, mut newest_calls) = (newest_results, newest_calls);
    while prompt > 0 && !fits(&out) {
        let next = out.iter().skip(1).position(|m| matches!(m, Message::User(_))).map_or(prompt, |p| p + 1);
        out.drain(..next);
        prompt -= next;
        newest_results = newest_results.map(|i| i - next);
        newest_calls = newest_calls.map(|i| i - next);
    }
    if fits(&out) {
        return Some(out);
    }
    let shorten_again = |out: &mut Vec<Message>| {
        for (i, m) in out.iter_mut().enumerate() {
            match m {
                Message::ToolResults(results) if Some(i) != newest_results => results.iter_mut().for_each(|r| shorten_result(r, 300)),
                Message::Assistant { calls, .. } if Some(i) != newest_calls => {
                    calls.iter_mut().for_each(|c| c.arguments = shorten_arguments(&c.arguments, 120))
                }
                _ => {}
            }
        }
    };
    shorten_again(&mut out);
    if fits(&out) {
        return Some(out);
    }
    if let Some(Message::Assistant { calls, .. }) = newest_calls.map(|i| &mut out[i]) {
        calls.iter_mut().for_each(|c| c.arguments = shorten_arguments(&c.arguments, 1000));
    }
    if fits(&out) {
        return Some(out);
    }
    let newest = newest_results?;
    let Message::ToolResults(results) = &out[newest] else { return None };
    let count = results.len().max(1);
    let others = message_bytes(&out) - message_bytes(&out[newest..=newest]);
    // Each result also carries its name, a line break and the vendor's framing: 200 bytes is ample.
    let each = (room.saturating_sub(others) / count).saturating_sub(200 + LEFT_OUT.len());
    if each < 1000 {
        return None;
    }
    if let Message::ToolResults(results) = &mut out[newest] {
        results.iter_mut().for_each(|r| shorten_result(r, each));
    }
    fits(&out).then_some(out)
}

/// `result` cut to `max` bytes, with a line saying so.
fn shorten_result(result: &mut ToolResult, max: usize) {
    if result.text.len() > max + LEFT_OUT.len() {
        let (head, _) = super::toolhost::limits::clip(&result.text, max);
        result.text = format!("{head}\n{LEFT_OUT}");
    }
}

/// `arguments` with each string over `max` bytes cut, still one JSON object; text that is not one is
/// cut as text.
fn shorten_arguments(arguments: &RawArguments, max: usize) -> RawArguments {
    fn walk(value: &mut Value, max: usize) {
        match value {
            Value::String(s) if s.len() > max + 3 => {
                let (head, _) = super::toolhost::limits::clip(s, max);
                *s = format!("{head}[…]");
            }
            Value::Array(items) => items.iter_mut().for_each(|v| walk(v, max)),
            Value::Object(map) => map.values_mut().for_each(|v| walk(v, max)),
            _ => {}
        }
    }
    let shorten = |map: &Map<String, Value>| {
        let mut value = Value::Object(map.clone());
        walk(&mut value, max);
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    };
    match arguments {
        RawArguments::Object(map) => RawArguments::Object(shorten(map)),
        RawArguments::Text(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => RawArguments::Text(Value::Object(shorten(&map)).to_string()),
            _ if text.len() > max * 4 => RawArguments::Text(super::toolhost::limits::clip(text, max * 4).0),
            _ => arguments.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::providers::ToolCall;
    use super::*;

    fn status(message: &str) -> ModelError {
        ModelError::Status { status: 400, message: message.into() }
    }

    #[test]
    fn the_servers_words_for_an_overflow_are_read() {
        let llama = "request (17225 tokens) exceeds the available context size (16384 tokens), try increasing it";
        assert_eq!(overflow(&status(llama)), Some(Overflow { asked: 17225, window: 16384 }));
        let openai = "This model's maximum context length is 32,768 tokens. However, your messages resulted in 40,001 tokens.";
        assert_eq!(overflow(&status(openai)), Some(Overflow { asked: 40001, window: 32768 }));
        let anthropic = "prompt is too long: 210000 tokens > 200000 maximum";
        assert_eq!(overflow(&status(anthropic)), Some(Overflow { asked: 210000, window: 200000 }));
        assert_eq!(overflow(&status("model not found")), None);
        assert_eq!(overflow(&ModelError::Status { status: 500, message: llama.into() }), None);
        assert_eq!(overflow(&ModelError::Incomplete), None);
        assert_eq!((thousands(16384), thousands(999), thousands(1_000_000)), ("16,384".into(), "999".into(), "1,000,000".into()));
        assert!(status(llama).message().contains("16,384토큰"));
    }

    fn call(id: &str, body: &str) -> ToolCall {
        let mut map = Map::new();
        map.insert("path".into(), "screens/home.json".into());
        map.insert("text".into(), Value::String(body.into()));
        ToolCall { id: id.into(), name: "write_file".into(), arguments: RawArguments::Object(map) }
    }

    fn result(id: &str, text: &str) -> Message {
        Message::ToolResults(vec![ToolResult { call_id: id.into(), name: "write_file".into(), text: text.into(), is_error: false }])
    }

    fn turn(prompt: &str, steps: usize, size: usize) -> Vec<Message> {
        let mut out = vec![Message::User(prompt.into())];
        for i in 0..steps {
            let id = format!("{prompt}-{i}");
            out.push(Message::Assistant { text: String::new(), calls: vec![call(&id, &"가".repeat(size / 3))] });
            out.push(result(&id, &"x".repeat(size)));
        }
        out
    }

    #[test]
    fn what_fits_is_sent_as_it_is() {
        let messages = turn("hello", 2, 100);
        assert_eq!(fit(&messages, 100_000), Some(messages));
    }

    #[test]
    fn earlier_results_and_arguments_are_shortened_first_and_the_newest_kept() {
        let messages = turn("make an app", 6, 6000);
        let before = message_bytes(&messages);
        let fitted = fit(&messages, before / 3).expect("fits");
        assert!(message_bytes(&fitted) <= before / 3);
        assert_eq!(fitted.len(), messages.len(), "nothing of this turn is dropped");
        assert_eq!(fitted.last(), messages.last(), "the newest results are whole");
        assert_eq!(fitted[fitted.len() - 2], messages[messages.len() - 2], "and the call they answer");
        let Message::ToolResults(first) = &fitted[2] else { panic!() };
        assert!(first[0].text.ends_with(LEFT_OUT) && first[0].text.len() < 2000);
        let Message::Assistant { calls, .. } = &fitted[1] else { panic!() };
        let RawArguments::Object(args) = &calls[0].arguments else { panic!() };
        assert_eq!(args["path"], "screens/home.json", "short values stay");
        assert!(args["text"].as_str().unwrap().ends_with("[…]"));
    }

    #[test]
    fn earlier_turns_go_whole_oldest_first_and_the_prompt_stays() {
        let mut messages = turn("first", 3, 3000);
        messages.extend(turn("second", 3, 3000));
        messages.extend(turn("third", 1, 3000));
        let room = message_bytes(&turn("third", 1, 3000)) + 2000;
        let fitted = fit(&messages, room).expect("fits");
        assert!(message_bytes(&fitted) <= room);
        assert!(matches!(&fitted[0], Message::User(p) if p != "first"), "the oldest turn went first");
        assert!(fitted.iter().any(|m| matches!(m, Message::User(p) if p == "third")));
        for (i, m) in fitted.iter().enumerate() {
            if let Message::ToolResults(_) = m {
                assert!(matches!(&fitted[i - 1], Message::Assistant { calls, .. } if !calls.is_empty()), "never parted");
            }
        }
    }

    #[test]
    fn the_newest_results_are_cut_last_and_too_little_room_is_none() {
        let messages = turn("make", 1, 60_000);
        let fitted = fit(&messages, 20_000).expect("fits");
        let Message::ToolResults(newest) = fitted.last().unwrap() else { panic!() };
        assert!(newest[0].text.ends_with(LEFT_OUT));
        assert_eq!(fit(&messages, 1_500), None);
        assert_eq!(fit(&[Message::User("x".repeat(5000))], 1000), None, "the prompt is never cut");
    }

    #[test]
    fn room_leaves_the_reply_its_share_and_needs_a_known_window() {
        assert_eq!(room(Window::default(), 0, 8192), None);
        let w = Window { tokens: Some(16384), per_kb: 400 };
        // 16384 - 4096 = 12288; × 0.9 = 11059; ÷ 0.4 = 27647 bytes.
        assert_eq!(room(w, 0, 8192), Some(27647));
        assert_eq!(room(w, 30_000, 8192), Some(0));
        assert_eq!(room(w, 0, 1000), Some((16384 - 1000) * 9 / 10 * 1000 / 400));
    }

    #[test]
    fn a_server_count_sets_the_rate() {
        let key = "test-runner\u{1f}rate";
        learn_overflow(key, Overflow { asked: 17225, window: 16384 }, 50_000);
        let w = known(key);
        assert_eq!(w.tokens, Some(16384));
        assert_eq!(w.per_kb, 345 + 345 / 20);
        learn_count(key, 1000, 10_000);
        assert_eq!(known(key).per_kb, 362, "a lower count does not lower the rate");
        learn_count(key, 5000, 10_000);
        assert_eq!(known(key), Window { tokens: Some(16384), per_kb: 525 });
        learn_count("test-runner\u{1f}unknown", 5000, 10_000);
        assert_eq!(known("test-runner\u{1f}unknown"), Window::default(), "nothing to fit to yet");
    }
}
