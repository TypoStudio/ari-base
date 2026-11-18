//! One prompt through the real tool loop against a model endpoint (plan P4 §9) — for a person with
//! a model to point it at, or against a fake. Run by `app/scripts/live-toolloop.sh`; nothing in the
//! test suite runs it, and it starts no window.
//!
//! Everything but the model and the person is the app's own, over a throw-away in-memory context:
//! the command core, the one-shot coordinator, the runner type's dialect, the loop, the sealed
//! history, the gate, and this repository's `server/` started under `node` as the tool host (its
//! `add_note` writes a row into the server's own database). The conversation belongs to the
//! bundled screen (`app://bundled`), whose own button approves an ordinary tool: the prompt the gate
//! raises is answered `allow` by a scripted `permission.respond`, as the page would.
//!
//! What it checks: the model answers with a **native** tool call the loop reads, the call is held
//! for approval, then reaches the server, the result goes back in the vendor's own form, the turn
//! ends with an answer, and the note is in the server's database.
//!
//!   live_toolloop --runner ollama|lmstudio|anthropic|openai-compat --model <name> [--base-url <url>]
//!
//! An API key, when the runner needs one, is read from the first line of stdin — never from argv.
//! `node` (22.13 or later) must be on PATH, and `server/` needs its `node_modules`.

use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use simple_issue_tracker_relay_lib::runtime::commands::{CommandBackend, CommandCore, CommandMeta, InMemoryScope, RuntimeBackend, ScopeCheck};
use simple_issue_tracker_relay_lib::runtime::oneshot::{ModelRunner, Oneshot, RuntimeModelRunner};
use simple_issue_tracker_relay_lib::runtime::origins::{self, TrustKind};
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::permissions::PermissionTable;
use simple_issue_tracker_relay_lib::runtime::protocol::InnerCommand;
use simple_issue_tracker_relay_lib::runtime::runners::{self, HttpRunner, Runner};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::RuntimeContext;
use simple_issue_tracker_relay_lib::standalone::{self, server::{ServerSpec, Supervisor}};

const ORIGIN: &str = "app://bundled";
const CONV: &str = "conv_livetoolloopXXXXXXXXX";
const BROWSER: &str = "bk_live";
const PROMPT: &str = "Add a note titled \"live tool loop\" using the add_note tool, then tell me you did.";

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn fail(message: &str) -> ! {
    println!("FAIL: {message}");
    std::process::exit(1);
}

/// One command of the bundled screen, through the core as the loopback would hand it over.
async fn send(core: &CommandCore, n: &mut u32, kind: &str, extra: serde_json::Value) -> Result<serde_json::Value, String> {
    *n += 1;
    let mut command = serde_json::json!({
        "type": kind, "commandId": format!("cmd_live{n:0>8}"), "clientRequestId": format!("req_live{n:0>8}"),
        "conversationId": CONV, "generation": 1, "issuedAtMs": 1_789_000_000_000u64,
    });
    for (k, v) in extra.as_object().expect("object") {
        command[k] = v.clone();
    }
    let inner: InnerCommand = serde_json::from_value(command).map_err(|e| e.to_string())?;
    let outcome = core.handle(ORIGIN, inner, CommandMeta { browser_key_id: BROWSER.into(), device_id: "dev_live".into(), local: true }).await;
    match outcome.rejected_code() {
        Some(code) => Err(code.to_string()),
        None => Ok(serde_json::to_value(&outcome.response).unwrap_or_default()),
    }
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

    // The tool host: this repository's server under node, on a fresh data folder.
    let node = std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join("node")).find(|p| p.is_file()))
        .unwrap_or_else(|| fail("node is not on PATH"));
    let data = tempfile::tempdir().expect("data folder");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/start.js");
    let supervisor = Arc::new(Supervisor::new());
    let ready = match supervisor
        .start(ServerSpec { node, script: script.canonicalize().expect("server/start.js"), data_dir: data.path().to_path_buf(), port: None })
        .await
    {
        Ok(ready) => ready,
        Err(e) => fail(&format!("server/ did not start: {e:?}")),
    };
    let host = standalone::tool_host_of(&supervisor, &ready.origin).unwrap_or_else(|| fail("no tool host for the live server"));

    let ctx = Arc::new(InMemoryRuntimeContext::new());
    origins::ensure_origin(ctx.as_ref(), ORIGIN, TrustKind::Bundled, "Ari").expect("bundled origin");
    ctx.set_tool_host(ORIGIN, Some(host));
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

    // The app's own wiring, as `lib.rs` does it: one backend, its one-shot coordinator, the core,
    // and the core's gate reached by the loop through the session store.
    let shared: Arc<dyn RuntimeContext> = ctx.clone();
    let backend = Arc::new(RuntimeBackend::new(Arc::clone(&shared)));
    let oneshot = Arc::new(Oneshot::new(
        Arc::clone(&shared),
        Arc::new(RuntimeModelRunner::new(Arc::clone(&shared), backend.sessions().clone())) as Arc<dyn ModelRunner>,
    ));
    backend.set_oneshot(Arc::clone(&oneshot));
    let scope = Arc::new(InMemoryScope::new());
    scope.approve_browser(ORIGIN, BROWSER);
    let core = CommandCore::new(Arc::clone(&shared), scope as Arc<dyn ScopeCheck>, Arc::clone(&backend) as Arc<dyn CommandBackend>);
    backend.sessions().set_tool_gate(Arc::clone(core.tool_gate()));

    let mut n = 0;
    if let Err(code) = send(&core, &mut n, "conversation.start", serde_json::json!({ "runnerId": "rnr_live", "model": model, "mode": "" })).await {
        fail(&format!("conversation.start refused: {code}"));
    }
    if let Err(code) = send(&core, &mut n, "conversation.prompt", serde_json::json!({ "text": PROMPT })).await {
        fail(&format!("conversation.prompt refused: {code}"));
    }

    // The person: every prompt the gate raises is answered `allow`, once.
    let permissions = PermissionTable::new(Arc::clone(&shared));
    let mut answered = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(600);
    while !oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_millis(200)).await {
        if Instant::now() > deadline {
            fail("the turn did not end in 10 minutes");
        }
        for record in permissions.pending_records(ORIGIN, CONV).unwrap_or_default() {
            if answered.contains(&record.permission_id) {
                continue;
            }
            println!("approval    {} {}", record.tool_name, record.summary);
            let respond = serde_json::json!({
                "permissionId": record.permission_id, "turnId": record.turn_id, "requestHash": record.request_hash,
                "decision": "allow", "optionId": "allow",
            });
            if let Err(code) = send(&core, &mut n, "permission.respond", respond).await {
                fail(&format!("permission.respond refused: {code}"));
            }
            answered.push(record.permission_id);
        }
    }

    let events = EventLog::new(shared).events_after(ORIGIN, CONV, 1, CURSOR_START).expect("events");
    let mut answer = String::new();
    for event in &events {
        match event.kind.as_str() {
            "conversation.delta" if event.payload["channel"] == "assistant" => answer.push_str(event.payload["textDelta"].as_str().unwrap_or("")),
            "conversation.tool-call" => println!("tool-call   {} {}", event.payload["name"], event.payload["input"]),
            "conversation.tool-result" => println!("tool-result ok={} {}", event.payload["ok"], event.payload["text"]),
            "runtime.error" => println!("error       {} {}", event.payload["code"], event.payload["message"]),
            "turn.ended" => println!("turn.ended  {} usage={}", event.payload["outcome"], event.payload["usage"]),
            _ => {}
        }
    }
    println!("answer      {answer}");
    let notes: Vec<String> = rusqlite::Connection::open(data.path().join("app.db"))
        .and_then(|conn| {
            let mut statement = conn.prepare("SELECT title FROM notes ORDER BY id")?;
            let titles = statement.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>();
            titles
        })
        .unwrap_or_default();
    println!("notes       {notes:?}");
    supervisor.stop().await;
    let completed = events.iter().any(|e| e.kind == "turn.ended" && e.payload["outcome"] == "completed");
    if !answered.is_empty() && completed && notes.iter().any(|t| !t.trim().is_empty()) {
        println!("PASS: a native add_note call was approved, reached server/, and the turn completed");
    } else {
        fail(&format!("approvals {}, completed {completed}, notes {notes:?}", answered.len()));
    }
}
