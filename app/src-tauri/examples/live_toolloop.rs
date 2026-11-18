//! One prompt through the real tool loop against a real model endpoint (plan P4 §9) — for a person
//! with a model to point it at. Run by `app/scripts/live-toolloop.sh`; nothing in the test suite
//! runs it, and it starts no window.
//!
//! The model side is the app's own: `oneshot::RuntimeModelRunner`, the runner type's dialect, the
//! loop, the sealed history, all over a throw-away in-memory context. The tool side is, until the
//! joint step of P4 puts the real gate and the standalone server's MCP host behind it, a scripted
//! host with one `add_note` tool reached through the test gate: what this checks is that the model
//! answers with a **native** tool call the loop reads, that the result goes back in the vendor's own
//! form, and that the turn ends with an answer.
//!
//!   live_toolloop --runner ollama|lmstudio|anthropic|openai-compat --model <name> [--base-url <url>]
//!
//! An API key, when the runner needs one, is read from the first line of stdin — never from argv.

use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

use simple_issue_tracker_relay_lib::runtime::conversations::{save_start, StartMeta};
use simple_issue_tracker_relay_lib::runtime::oneshot::{ModelRunner, Oneshot, PromptInput, RuntimeModelRunner};
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::runners::{self, HttpRunner, Runner};
use simple_issue_tracker_relay_lib::runtime::sessions::SessionStore;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::toolhost::gate::UncheckedGate;
use simple_issue_tracker_relay_lib::runtime::toolhost::{FakeToolHost, ToolHost};
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::RuntimeContext;

const ORIGIN: &str = "app://bundled";
const CONV: &str = "conv_livetoolloopXXXXXXXXX";
const PROMPT: &str = "Add a note titled \"live tool loop\" using the add_note tool, then tell me you did.";

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(kind), Some(model)) = (arg(&args, "--runner"), arg(&args, "--model")) else {
        eprintln!("usage: live_toolloop --runner ollama|lmstudio|anthropic|openai-compat --model <name> [--base-url <url>]");
        std::process::exit(2);
    };
    let base_url = arg(&args, "--base-url").unwrap_or_else(|| match kind.as_str() {
        "ollama" => "http://localhost:11434/v1".into(),
        "lmstudio" => "http://localhost:1234/v1".into(),
        "anthropic" => "https://api.anthropic.com".into(),
        _ => "http://localhost:8080/v1".into(),
    });
    let api_key = if kind == "anthropic" || args.iter().any(|a| a == "--key-on-stdin") {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).expect("read the key from stdin");
        Some(line.trim().to_string()).filter(|k| !k.is_empty())
    } else {
        None
    };

    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(ORIGIN);
    turns::create(
        ctx.as_ref(),
        &ConversationRow { deployment_id: ORIGIN.into(), conversation_id: CONV.into(), run_path: "oneshot".into(), revision: 1, generation: 1 },
    )
    .expect("conversation");
    let account = (kind != "anthropic" && kind != "ollama" && kind != "lmstudio").then(|| {
        simple_issue_tracker_relay_lib::runtime::accounts::model::AccountOptions {
            managed: false,
            tools: Some(simple_issue_tracker_relay_lib::runtime::accounts::model::Tools::On),
            max_output_tokens: None,
            prices: Default::default(),
        }
    });
    runners::save(
        ctx.as_ref(),
        &[Runner::Http(HttpRunner { id: "rnr_live".into(), r#type: kind.clone(), name: "live".into(), base_url, api_key, models: vec![], account })],
    )
    .await
    .expect("runner");
    save_start(ctx.as_ref(), ORIGIN, CONV, &StartMeta { runner_id: "rnr_live".into(), model: model.clone(), ..Default::default() })
        .expect("start");

    let schema = serde_json::json!({ "type": "object", "additionalProperties": false, "required": ["title"],
        "properties": { "title": { "type": "string", "minLength": 1 } } });
    let host = FakeToolHost::new(vec![FakeToolHost::tool("add_note", true, schema)]);
    ctx.set_tool_host(ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));

    let shared: Arc<dyn RuntimeContext> = ctx.clone();
    let runner = RuntimeModelRunner::new(Arc::clone(&shared), SessionStore::new())
        .with_tool_access(Arc::new(UncheckedGate::new(Arc::clone(&shared))));
    let oneshot = Arc::new(Oneshot::new(Arc::clone(&shared), Arc::new(runner) as Arc<dyn ModelRunner>));
    oneshot
        .prompt(ORIGIN, CONV, PromptInput { command_id: "cmd_live".into(), text: PROMPT.into(), unrestricted_allowed: false, stop_epoch: 0 })
        .expect("accepted");
    if !oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_secs(600)).await {
        eprintln!("FAIL: the turn did not end in 10 minutes");
        std::process::exit(1);
    }

    let events = EventLog::new(shared).events_after(ORIGIN, CONV, 1, CURSOR_START).expect("events");
    let mut answer = String::new();
    for event in &events {
        match event.kind.as_str() {
            "conversation.delta" => answer.push_str(event.payload["textDelta"].as_str().unwrap_or("")),
            "conversation.tool-call" => println!("tool-call   {} {}", event.payload["name"], event.payload["input"]),
            "conversation.tool-result" => println!("tool-result ok={} {}", event.payload["ok"], event.payload["text"]),
            "runtime.error" => println!("error       {} {}", event.payload["code"], event.payload["message"]),
            "turn.ended" => println!("turn.ended  {} usage={}", event.payload["outcome"], event.payload["usage"]),
            _ => {}
        }
    }
    println!("answer      {answer}");
    let calls = host.calls();
    let ok = calls.iter().any(|c| c.name == "add_note" && c.args.get("title").and_then(|t| t.as_str()).is_some_and(|t| !t.is_empty()))
        && events.iter().any(|e| e.kind == "turn.ended" && e.payload["outcome"] == "completed");
    if ok {
        println!("PASS: the model made a native add_note call and the turn completed");
    } else {
        println!("FAIL: host calls {calls:?}");
        std::process::exit(1);
    }
}
