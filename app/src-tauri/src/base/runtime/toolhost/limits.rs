//! The tool loop's and the gate's limits (P4 plan §2.5), as numbers and as a state machine with
//! no clock of its own: every function that needs the time is handed an `Instant`.
//!
//! - [`TurnBudget`] — steps per turn, calls per step and per turn, invalid calls in a row, the
//!   same failure in a row.
//! - [`TurnClock`] — the 30-minute turn, with the time spent waiting for a person left out, and
//!   the 300-second model silence.
//! - [`check_arguments`] and [`clip`] — the argument and result sizes of gate steps 4 and 9.
//! - [`Refusal`] — every sentence the model reads when the loop or the gate does not run a call.
//!
//! Rate and concurrency per conversation (gate step 2, 60 a minute and 4 in flight on the proxy)
//! are counted where the calls are, and only their numbers are here.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::types::ToolOutcome;

pub(crate) const STEPS_PER_TURN: u32 = 12;
pub(crate) const CALLS_PER_STEP: u32 = 8;
pub(crate) const CALLS_PER_TURN: u32 = 24;
/// A turn in a conversation with a chosen work folder (the folder tools): coding is many small
/// looks — list, search, read a part — then an edit and a run of the checks, so it needs more
/// steps and calls than a turn over a feature's tools. The per-step cap stays.
pub(crate) const CODING_STEPS_PER_TURN: u32 = 40;
pub(crate) const CODING_CALLS_PER_STEP: u32 = 8;
pub(crate) const CODING_CALLS_PER_TURN: u32 = 100;
/// Unknown name, arguments that are not one JSON object, or arguments outside the schema.
pub(crate) const INVALID_IN_A_ROW: u32 = 3;
/// A tool that answered with the same failure — same tool, same text — this many times in a row: the
/// model is repeating a call that cannot work, so the turn closes instead of running to its twelve
/// steps.
pub(crate) const SAME_FAILURE_IN_A_ROW: u32 = 3;
/// Sub-agents (the loop's `run_subagent`) one turn may start; a call beyond them is refused.
pub(crate) const SUBAGENTS_PER_TURN: u32 = 6;

pub(crate) const ARGUMENT_BYTES: usize = 64 * 1024;
pub(crate) const ARGUMENT_DEPTH: usize = 32;
pub(crate) const TOOLS_OFFERED: usize = 64;
pub(crate) const DESCRIPTION_BYTES: usize = 2 * 1024;
pub(crate) const SCHEMA_BYTES: usize = 16 * 1024;
/// Text of one result as the model receives it.
pub(crate) const RESULT_BYTES: usize = 64 * 1024;
/// What `McpHttpHost` reads of a host's answer.
pub(crate) const HOST_RESPONSE_BYTES: usize = 1024 * 1024;
pub(crate) const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) const MODEL_SILENCE: Duration = Duration::from_secs(300);
pub(crate) const TURN_TIME: Duration = Duration::from_secs(30 * 60);
pub(crate) const STREAM_LINE_BYTES: usize = 1024 * 1024;
pub(crate) const REPLY_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8192;
/// A vendor's error message, as far as the turn's failure repeats it.
pub(crate) const VENDOR_MESSAGE_CHARS: usize = 400;

pub(crate) const PROXY_BODY_BYTES: usize = 1024 * 1024;
pub(crate) const PROXY_CALLS_PER_MINUTE: u32 = 60;
pub(crate) const PROXY_CALLS_IN_FLIGHT: u32 = 4;
pub(crate) const PROXY_OPEN_PROMPTS: u32 = 4;

pub(crate) const HISTORY_MESSAGES: usize = 400;
pub(crate) const HISTORY_BYTES: usize = 2 * 1024 * 1024;

/// What the loop sends as the last user-side text of a turn whose budget is spent, on the one
/// closing request that offers no tools. The plan asks for "a fixed closing line" without
/// wording it; this is the wording.
pub(crate) const CLOSING_LINE: &str = "No more tool calls can be made in this turn, and a tool call written as text is not run. \
     Answer the user now, in their language, with what you have: what you did, and what failed and why.";

/// Every sentence the model reads instead of a tool's answer. Plan §1.5 and §2.3–2.4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NoTools,
    TooManyCalls,
    /// The name, then the names that do exist.
    UnknownTool { name: String, known: Vec<String> },
    ArgumentsNotJson(String),
    ArgumentsShape,
    /// The validator's first error. `name` is a listed tool's.
    InvalidArguments { name: String, error: String },
    NotAllowed,
    /// A folder write in a conversation in plan mode, where the work folder is read-only.
    PlanMode,
    ConversationEnded,
    TimedOut,
    Cancelled,
    /// A call made after the turn's budget was spent; the loop still answers it so that every
    /// call has a result.
    BudgetSpent,
    /// A `run_subagent` call after the turn's [`SUBAGENTS_PER_TURN`].
    TooManySubagents,
}

impl Refusal {
    pub(crate) fn text(&self) -> String {
        match self {
            Refusal::NoTools => "No tools are available.".into(),
            Refusal::TooManyCalls => "Too many tool calls.".into(),
            Refusal::UnknownTool { name, known } => {
                let known = if known.is_empty() { "none".into() } else { known.join(", ") };
                format!("Unknown tool: {}. The tools are: {known}.", clip(name, 128).0)
            }
            Refusal::ArgumentsNotJson(error) => {
                format!("Arguments were not valid JSON: {}", clip(error, VENDOR_MESSAGE_CHARS).0)
            }
            Refusal::ArgumentsShape => "Arguments must be one JSON object under 64 KiB.".into(),
            // `server/base/mcp.js`'s own wording, so the model reads one sentence whichever side refused.
            Refusal::InvalidArguments { name, error } => {
                format!("Invalid arguments: {error}. Call {name} again with arguments that match its inputSchema.")
            }
            Refusal::NotAllowed => "The user did not allow this call.".into(),
            Refusal::PlanMode => {
                "Plan mode: the work folder is read-only. Describe the change instead; the person can switch the mode.".into()
            }
            Refusal::ConversationEnded => "The conversation ended.".into(),
            Refusal::TimedOut => "The tool did not answer in time.".into(),
            Refusal::Cancelled => "Cancelled.".into(),
            Refusal::BudgetSpent => "Not run: this turn has no tool calls left.".into(),
            Refusal::TooManySubagents => {
                format!("Not run: this turn has started {SUBAGENTS_PER_TURN} sub-agents, the most it may. Do the rest of the work yourself.")
            }
        }
    }

    /// Whether this refusal counts toward [`INVALID_IN_A_ROW`].
    pub(crate) fn is_invalid_call(&self) -> bool {
        matches!(
            self,
            Refusal::UnknownTool { .. } | Refusal::ArgumentsNotJson(_) | Refusal::ArgumentsShape | Refusal::InvalidArguments { .. }
        )
    }

    pub(crate) fn outcome(&self) -> ToolOutcome {
        ToolOutcome { ok: false, text: self.text(), truncated: false, pictures: Vec::new() }
    }
}

/// Gate step 4: one JSON object, at most 64 KiB serialised, nested at most 32 deep.
pub(crate) fn check_arguments(args: &Value) -> Result<(), Refusal> {
    if !args.is_object() || depth(args) > ARGUMENT_DEPTH || args.to_string().len() > ARGUMENT_BYTES {
        return Err(Refusal::ArgumentsShape);
    }
    Ok(())
}

/// Nesting depth: a scalar is 0, `{}` and `[]` are 1. Iterative, so no input can exhaust the stack.
fn depth(v: &Value) -> usize {
    let mut deepest = 0;
    let mut stack = vec![(v, 0usize)];
    while let Some((v, d)) = stack.pop() {
        let children: Box<dyn Iterator<Item = &Value>> = match v {
            Value::Array(a) => Box::new(a.iter()),
            Value::Object(o) => Box::new(o.values()),
            _ => continue,
        };
        deepest = deepest.max(d + 1);
        stack.extend(children.map(|c| (c, d + 1)));
    }
    deepest
}

/// `text` cut to at most `bytes` bytes on a character boundary, and whether it was cut.
pub(crate) fn clip(text: &str, bytes: usize) -> (String, bool) {
    if text.len() <= bytes {
        return (text.to_owned(), false);
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// Gate step 9: what the model receives of a host's answer.
pub(crate) fn bound_result(ok: bool, text: &str) -> ToolOutcome {
    let (text, truncated) = clip(text, RESULT_BYTES);
    ToolOutcome { ok, text, truncated, pictures: Vec::new() }
}

/// Why a turn's budget is spent. Once it is, the loop makes one closing request without tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spent {
    Steps,
    Calls,
    InvalidCalls,
    SameFailure,
}

/// The counts of one turn. The loop asks it before each step and each call, and tells it how
/// each call went.
#[derive(Debug)]
pub(crate) struct TurnBudget {
    steps: u32,
    calls_in_step: u32,
    calls: u32,
    invalid_in_a_row: u32,
    /// The last failure a tool answered — its name and text — and how many times in a row.
    last_failure: Option<(String, String)>,
    same_failure_in_a_row: u32,
    spent: Option<Spent>,
    /// The caps: steps a turn, calls a step, calls a turn.
    max_steps: u32,
    max_calls_in_step: u32,
    max_calls: u32,
}

impl TurnBudget {
    pub(crate) fn new() -> Self {
        Self::with_caps(STEPS_PER_TURN, CALLS_PER_STEP, CALLS_PER_TURN)
    }

    /// The budget of a coding turn (`CODING_*`).
    pub(crate) fn coding() -> Self {
        Self::with_caps(CODING_STEPS_PER_TURN, CODING_CALLS_PER_STEP, CODING_CALLS_PER_TURN)
    }

    fn with_caps(max_steps: u32, max_calls_in_step: u32, max_calls: u32) -> Self {
        Self {
            steps: 0,
            calls_in_step: 0,
            calls: 0,
            invalid_in_a_row: 0,
            last_failure: None,
            same_failure_in_a_row: 0,
            spent: None,
            max_steps,
            max_calls_in_step,
            max_calls,
        }
    }

    /// Before a model request that may offer tools. `Err` means: make the closing request instead.
    pub(crate) fn begin_step(&mut self) -> Result<u32, Spent> {
        if let Some(spent) = self.spent {
            return Err(spent);
        }
        if self.steps == self.max_steps {
            self.spent = Some(Spent::Steps);
            return Err(Spent::Steps);
        }
        self.steps += 1;
        self.calls_in_step = 0;
        Ok(self.steps)
    }

    /// Before handing one of the model's calls to the gate. `Err` is the result the loop gives
    /// that call instead — never a silent drop, so every call still has a result.
    pub(crate) fn admit_call(&mut self) -> Result<(), Refusal> {
        if self.spent.is_some() || self.calls_in_step == self.max_calls_in_step || self.calls == self.max_calls {
            if self.calls == self.max_calls {
                self.spent.get_or_insert(Spent::Calls);
            }
            return Err(Refusal::BudgetSpent);
        }
        self.calls_in_step += 1;
        self.calls += 1;
        Ok(())
    }

    /// After the gate answered an admitted call. Three invalid calls in a row spend the budget.
    pub(crate) fn record(&mut self, refusal: Option<&Refusal>) {
        if refusal.is_some_and(Refusal::is_invalid_call) {
            self.invalid_in_a_row += 1;
            if self.invalid_in_a_row == INVALID_IN_A_ROW {
                self.spent.get_or_insert(Spent::InvalidCalls);
            }
        } else {
            self.invalid_in_a_row = 0;
        }
    }

    /// After a tool answered an admitted call. [`SAME_FAILURE_IN_A_ROW`] answers that fail with
    /// the same text from the same tool spend the budget; any other answer starts the count again.
    pub(crate) fn record_answer(&mut self, name: &str, ok: bool, text: &str) {
        if ok {
            self.last_failure = None;
            self.same_failure_in_a_row = 0;
            return;
        }
        if self.last_failure.as_ref().is_some_and(|(n, t)| n == name && t == text) {
            self.same_failure_in_a_row += 1;
        } else {
            self.last_failure = Some((name.to_string(), text.to_string()));
            self.same_failure_in_a_row = 1;
        }
        if self.same_failure_in_a_row == SAME_FAILURE_IN_A_ROW {
            self.spent.get_or_insert(Spent::SameFailure);
        }
    }

    pub(crate) fn spent(&self) -> Option<Spent> {
        self.spent
    }
}

/// Why a turn ran out of time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutOfTime {
    Turn,
    ModelSilent,
}

/// The turn's clock. Waiting for a person (an approval) stops it; the model's silence is
/// measured only while a model request is open.
#[derive(Debug)]
pub(crate) struct TurnClock {
    used: Duration,
    running_since: Option<Instant>,
    last_byte: Option<Instant>,
}

impl TurnClock {
    pub(crate) fn start(now: Instant) -> Self {
        Self { used: Duration::ZERO, running_since: Some(now), last_byte: None }
    }

    /// A clock that has already counted `used` — a sub-agent's, which spends the time its turn has
    /// left, and the turn's own again once the sub-agent is done.
    pub(crate) fn continued(now: Instant, used: Duration) -> Self {
        Self { used, running_since: Some(now), last_byte: None }
    }

    /// A prompt was raised: the time until [`TurnClock::resume`] does not count.
    pub(crate) fn pause(&mut self, now: Instant) {
        if let Some(since) = self.running_since.take() {
            self.used += now.saturating_duration_since(since);
        }
    }

    pub(crate) fn resume(&mut self, now: Instant) {
        self.running_since.get_or_insert(now);
    }

    /// A model request was sent, or bytes of its answer arrived.
    pub(crate) fn heard_model(&mut self, now: Instant) {
        self.last_byte = Some(now);
    }

    /// The model's answer is complete; silence is no longer measured.
    pub(crate) fn model_done(&mut self) {
        self.last_byte = None;
    }

    pub(crate) fn used(&self, now: Instant) -> Duration {
        self.used + self.running_since.map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    pub(crate) fn check(&self, now: Instant) -> Result<(), OutOfTime> {
        if self.used(now) > TURN_TIME {
            return Err(OutOfTime::Turn);
        }
        if self.last_byte.is_some_and(|at| now.saturating_duration_since(at) > MODEL_SILENCE) {
            return Err(OutOfTime::ModelSilent);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_turn_has_twelve_steps() {
        let mut budget = TurnBudget::new();
        for step in 1..=12 {
            assert_eq!(budget.begin_step(), Ok(step));
        }
        assert_eq!(budget.begin_step(), Err(Spent::Steps));
        assert_eq!(budget.spent(), Some(Spent::Steps));
    }

    #[test]
    fn the_ninth_call_of_a_step_and_the_twenty_fifth_of_a_turn_are_answered_not_run() {
        let mut budget = TurnBudget::new();
        budget.begin_step().unwrap();
        for _ in 0..8 {
            assert_eq!(budget.admit_call(), Ok(()));
            budget.record(None);
        }
        assert_eq!(budget.admit_call(), Err(Refusal::BudgetSpent));
        assert_eq!(budget.spent(), None, "a full step is not a spent turn");
        for _ in 0..2 {
            budget.begin_step().unwrap();
            for _ in 0..8 {
                assert_eq!(budget.admit_call(), Ok(()));
            }
        }
        budget.begin_step().unwrap();
        assert_eq!(budget.admit_call(), Err(Refusal::BudgetSpent));
        assert_eq!(budget.spent(), Some(Spent::Calls));
        assert_eq!(budget.begin_step(), Err(Spent::Calls));
    }

    #[test]
    fn the_same_failure_three_times_in_a_row_spends_the_turn_and_anything_else_resets_the_count() {
        let mut budget = TurnBudget::new();
        budget.record_answer("ui_ask", false, "needs options");
        budget.record_answer("ui_ask", false, "needs options");
        budget.record_answer("ui_ask", true, "answered");
        budget.record_answer("ui_ask", false, "needs options");
        budget.record_answer("ui_ask", false, "needs an action");
        budget.record_answer("other", false, "needs an action");
        budget.record_answer("ui_ask", false, "needs an action");
        assert_eq!(budget.spent(), None, "a success, another text or another tool starts again");
        budget.record_answer("ui_ask", false, "needs an action");
        budget.record_answer("ui_ask", false, "needs an action");
        assert_eq!(budget.spent(), Some(Spent::SameFailure));
        assert_eq!(budget.begin_step(), Err(Spent::SameFailure));
    }

    #[test]
    fn a_coding_turn_has_forty_steps_and_a_hundred_calls() {
        let mut budget = TurnBudget::coding();
        for step in 1..=CODING_STEPS_PER_TURN {
            assert_eq!(budget.begin_step(), Ok(step));
            for _ in 0..(if step <= 12 { CODING_CALLS_PER_STEP } else { 0 }) {
                assert_eq!(budget.admit_call(), Ok(()), "step {step}");
                budget.record(None);
            }
            if step <= 12 {
                assert_eq!(budget.admit_call(), Err(Refusal::BudgetSpent), "eight a step");
            }
        }
        // 12 × 8 = 96 calls so far: four more, then the turn's are spent.
        assert_eq!(budget.begin_step(), Err(Spent::Steps));
        let mut budget = TurnBudget::coding();
        for _ in 0..13 {
            budget.begin_step().unwrap();
            for _ in 0..CODING_CALLS_PER_STEP {
                let _ = budget.admit_call();
            }
        }
        assert_eq!(budget.spent(), Some(Spent::Calls), "a hundred calls in all");
    }

    #[test]
    fn three_invalid_calls_in_a_row_spend_the_turn_and_a_good_one_resets_the_count() {
        let mut budget = TurnBudget::new();
        budget.begin_step().unwrap();
        let unknown = Refusal::UnknownTool { name: "x".into(), known: vec![] };
        let bad_json = Refusal::ArgumentsNotJson("EOF".into());
        for refusal in [Some(&unknown), Some(&bad_json), None, Some(&unknown), Some(&bad_json)] {
            budget.admit_call().unwrap();
            budget.record(refusal);
        }
        assert_eq!(budget.spent(), None);
        // A refusal that is not the model's mistake does not count.
        budget.record(Some(&Refusal::NotAllowed));
        budget.record(Some(&bad_json));
        budget.record(Some(&Refusal::ArgumentsShape));
        assert_eq!(budget.spent(), None);
        budget.record(Some(&Refusal::InvalidArguments { name: "t".into(), error: "e".into() }));
        assert_eq!(budget.spent(), Some(Spent::InvalidCalls));
        assert_eq!(budget.admit_call(), Err(Refusal::BudgetSpent));
        assert_eq!(budget.begin_step(), Err(Spent::InvalidCalls));
    }

    #[test]
    fn arguments_are_one_object_under_64_kib_and_32_deep() {
        assert_eq!(check_arguments(&json!({ "title": "x" })), Ok(()));
        for bad in [json!([]), json!("{}"), json!(null), json!(1)] {
            assert_eq!(check_arguments(&bad), Err(Refusal::ArgumentsShape), "{bad}");
        }
        assert_eq!(check_arguments(&json!({ "a": "x".repeat(ARGUMENT_BYTES) })), Err(Refusal::ArgumentsShape));
        assert_eq!(check_arguments(&json!({ "a": "x".repeat(ARGUMENT_BYTES - 16) })), Ok(()));
        let nest = |n: usize| (1..n).fold(json!({}), |inner, _| json!({ "a": inner }));
        assert_eq!(check_arguments(&nest(32)), Ok(()));
        assert_eq!(check_arguments(&nest(33)), Err(Refusal::ArgumentsShape));
        let deep_list = (0..40).fold(json!(1), |inner, _| json!([inner]));
        assert_eq!(check_arguments(&json!({ "a": deep_list })), Err(Refusal::ArgumentsShape));
    }

    #[test]
    fn a_result_is_cut_to_64_kib_on_a_character_boundary() {
        let small = bound_result(true, "ok");
        assert_eq!(small, ToolOutcome { ok: true, text: "ok".into(), truncated: false, pictures: Vec::new() });
        let big = bound_result(true, &"가".repeat(40_000)); // 120,000 bytes
        assert!(big.truncated && big.text.len() <= RESULT_BYTES && big.text.len() > RESULT_BYTES - 3);
        assert!(big.text.chars().all(|c| c == '가'));
    }

    #[test]
    fn refusals_read_as_the_plan_and_the_server_word_them() {
        assert_eq!(
            Refusal::InvalidArguments { name: "add_item".into(), error: "arguments.title is required".into() }.text(),
            "Invalid arguments: arguments.title is required. Call add_item again with arguments that match its inputSchema."
        );
        assert_eq!(
            Refusal::UnknownTool { name: "rm".into(), known: vec!["add_item".into(), "list_items".into()] }.text(),
            "Unknown tool: rm. The tools are: add_item, list_items."
        );
        let long = Refusal::ArgumentsNotJson("e".repeat(5000)).text();
        assert!(long.len() < 500);
        assert!(!Refusal::NotAllowed.outcome().ok);
    }

    #[test]
    fn approval_time_is_not_turn_time() {
        let t0 = Instant::now();
        let mut clock = TurnClock::start(t0);
        clock.pause(t0 + Duration::from_secs(60));
        // An hour waiting for a person.
        clock.resume(t0 + Duration::from_secs(3660));
        assert_eq!(clock.used(t0 + Duration::from_secs(3720)), Duration::from_secs(120));
        assert_eq!(clock.check(t0 + Duration::from_secs(3720)), Ok(()));
        assert_eq!(clock.check(t0 + Duration::from_secs(3600 + 30 * 60 + 1)), Err(OutOfTime::Turn));
    }

    #[test]
    fn a_silent_model_is_out_of_time_only_while_its_request_is_open() {
        let t0 = Instant::now();
        let mut clock = TurnClock::start(t0);
        clock.heard_model(t0);
        assert_eq!(clock.check(t0 + Duration::from_secs(300)), Ok(()));
        assert_eq!(clock.check(t0 + Duration::from_secs(301)), Err(OutOfTime::ModelSilent));
        clock.heard_model(t0 + Duration::from_secs(290));
        assert_eq!(clock.check(t0 + Duration::from_secs(400)), Ok(()));
        clock.model_done();
        assert_eq!(clock.check(t0 + Duration::from_secs(1000)), Ok(()));
    }
}
