//! The first-run setup against an in-memory runtime: what is offered, what one press registers and
//! makes the default, and the built-in model's runner made the default. No network, no program run.

use std::sync::Arc;

use super::*;
use crate::runtime::probe::{CliCandidate, HttpCandidate};
use crate::runtime::test_ctx::InMemoryRuntimeContext;

fn runtime() -> (Arc<InMemoryRuntimeContext>, SharedRuntime) {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    let shared: SharedRuntime = ctx.clone();
    (ctx, shared)
}

async fn default_runner(ctx: &dyn RuntimeContext) -> Option<String> {
    crate::runtime::sessions::load_settings(ctx).await.unwrap().default_runner_id
}

async fn http_runner(ctx: &dyn RuntimeContext, id: &str) -> HttpRunner {
    match runners::find(ctx, id).await.unwrap() {
        Runner::Http(h) => h,
        other => panic!("not an HTTP runner: {other:?}"),
    }
}

fn cli(kind: &str, version: Option<&str>) -> Candidate {
    Candidate::Cli(CliCandidate {
        r#type: kind.into(),
        display_name: format!("{kind} display"),
        binary_path: format!("/opt/{kind}"),
        version_output: version.map(str::to_string),
    })
}

fn server(kind: &str, base: &str, models: &[&str], needs_key: bool) -> Candidate {
    Candidate::Http(HttpCandidate {
        r#type: kind.into(),
        display_name: format!("{kind} display"),
        base_url: base.into(),
        models: models.iter().map(|m| m.to_string()).collect(),
        needs_key,
    })
}

#[test]
fn offers_list_what_was_used_before_then_servers_then_clis() {
    let found = [
        cli("codex", Some("codex-cli 0.1.0")),
        cli("claude", Some("2.1.0 (Claude Code) /Users/x/.local/bin/claude")),
        server("ollama", "http://localhost:11434/v1", &["llama3"], false),
        server("llamacpp", "http://localhost:8080/v1", &["m"], false),
        // The same address under another preset: offered once.
        server("localai", "http://localhost:8080/v1", &["m"], false),
        // A server with no model has nothing to talk to yet.
        server("lmstudio", "http://localhost:1234/v1", &[], false),
        server("openai-compat", "http://127.0.0.1:8317/v1", &[], true),
    ];
    let stored = [Runner::Cli(CliRunner { id: "r".into(), r#type: "codex".into(), ..Default::default() })];
    let list = offers(&found, &stored);
    let keys: Vec<&str> = list.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["cli:codex", "server:ollama", "server:llamacpp", "server:openai-compat", "cli:claude"]);
    assert!(list[0].used_before);
    assert_eq!(list[0].version.as_deref(), Some("codex-cli 0.1.0"));
    // A version that names a path is not passed on.
    assert_eq!(list[4].version, None);
    assert!(list[3].needs_key);
    assert_eq!(list[1].models, 1);
    // No address, no path in what the window gets.
    let json = serde_json::to_string(&list).unwrap();
    assert!(!json.contains("localhost") && !json.contains("/opt/"), "{json}");
    assert!(json.contains("\"modelNames\"") && json.contains("\"usedBefore\""), "camelCase: {json}");
}

#[test]
fn only_plain_model_names_are_shown() {
    assert_eq!(shown_name("qwen3:8b").as_deref(), Some("qwen3:8b"));
    assert_eq!(shown_name("org/model-7B.Q4_K_M@main+x").as_deref(), Some("org/model-7B.Q4_K_M@main+x"));
    assert_eq!(shown_name(""), None);
    assert_eq!(shown_name("a b"), None);
    assert_eq!(shown_name("bad\u{202e}name"), None);
    assert_eq!(shown_name("모델"), None);
    assert_eq!(shown_name(&"x".repeat(NAME_MAX + 1)), None);
    let many: Vec<String> = (0..20).map(|i| format!("m{i}")).collect();
    let mut names: Vec<&str> = many.iter().map(String::as_str).collect();
    names.insert(0, "hidden\nline");
    let list = offers(&[server("ollama", "http://127.0.0.1:11434/v1", &names, false)], &[]);
    assert_eq!(list[0].models, 21);
    assert_eq!(list[0].model_names.len(), OFFER_NAMES);
    assert_eq!(list[0].model_names[0], "m0", "a name that may not be shown is left out, not cut");
}

#[tokio::test]
async fn using_a_found_server_registers_it_picks_a_model_and_makes_it_the_default() {
    let (ctx, shared) = runtime();
    let base = "http://127.0.0.1:11434/v1";
    let found = [server("ollama", base, &["llama3:latest", "qwen3:8b"], false)];
    let id = use_found(&shared, "server:ollama", &found).await.unwrap();
    let runner = http_runner(shared.as_ref(), &id).await;
    assert_eq!(runner.base_url, base);
    assert_eq!(runner.models.len(), 2);
    // The first the server lists.
    assert_eq!(runner.account.and_then(|a| a.default_model).as_deref(), Some("llama3:latest"));
    assert_eq!(default_runner(shared.as_ref()).await.as_deref(), Some(id.as_str()));
    assert!(ctx.ui_script().requests().is_empty(), "a loopback server is registered without a question");
    // Again: the same runner, not a second one.
    assert_eq!(use_found(&shared, "server:ollama", &found).await.unwrap(), id);
    assert_eq!(runners::load(shared.as_ref()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_server_that_wants_a_key_or_something_not_found_is_not_used() {
    let (_ctx, shared) = runtime();
    let found = [server("openai-compat", "http://127.0.0.1:8317/v1", &[], true)];
    assert_eq!(use_found(&shared, "server:openai-compat", &found).await.unwrap_err().code, codes::NEEDS_KEY);
    assert_eq!(use_found(&shared, "cli:claude", &found).await.unwrap_err().code, codes::NOT_FOUND);
    assert!(runners::load(shared.as_ref()).await.unwrap().is_empty());
    assert_eq!(default_runner(shared.as_ref()).await, None);
}

/// A CLI is registered by `runners::vet`'s rule: a path detection does not return is asked about
/// on this computer, and never stored without the answer.
#[tokio::test]
async fn a_cli_keeps_the_vetting_rule() {
    let (ctx, shared) = runtime();
    let found = [cli("claude", Some("2.1.0 (Claude Code)"))];
    let refused = use_found(&shared, "cli:claude", &found).await.unwrap_err();
    assert_eq!(refused.code, codes::FAILED);
    assert!(runners::load(shared.as_ref()).await.unwrap().is_empty());
    ctx.ui_script().push_decision(crate::runtime::native::NativeDecision::Approved);
    let id = use_found(&shared, "cli:claude", &found).await.unwrap();
    assert_eq!(default_runner(shared.as_ref()).await.as_deref(), Some(id.as_str()));
    let Runner::Cli(stored) = runners::find(shared.as_ref(), &id).await.unwrap() else { panic!() };
    assert_eq!(stored.binary, "/opt/claude");
    assert!(stored.account.and_then(|a| a.default_model).is_none(), "the CLI's own default model");
}

/// The built-in model's card: once the module has written its record, one press makes it the
/// default for conversations (the role choices cleared, as "use by default" does); before, nothing.
#[tokio::test]
async fn the_built_in_models_runner_becomes_the_default() {
    let (_ctx, shared) = runtime();
    assert_eq!(use_built_in(shared.as_ref()).await.unwrap_err().code, codes::NOT_FOUND);
    let other = runners::add_runner(
        &shared,
        crate::runtime::origins::BUNDLED_ORIGIN,
        Runner::Http(HttpRunner { r#type: "ollama".into(), name: "Ollama".into(), base_url: "http://127.0.0.1:11434/v1".into(), ..Default::default() }),
    )
    .await
    .unwrap();
    make_default(shared.as_ref(), other.id()).await.unwrap();
    assert_eq!(use_built_in(shared.as_ref()).await.unwrap_err().code, codes::NOT_FOUND, "another HTTP runner is not it");
    let mut list = runners::load(shared.as_ref()).await.unwrap();
    let mut ours = Runner::Http(HttpRunner {
        r#type: crate::localmodel::RUNNER_TYPE.into(),
        name: "Built-in".into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        models: vec!["m".into()],
        ..Default::default()
    });
    ours.ensure_id();
    list.push(ours.clone());
    runners::save(shared.as_ref(), &list).await.unwrap();
    // Counted as usable by the guide's rule, and made the default by one press.
    assert!(crate::shell::runner_guide::any_usable(&[ours.clone()], &[]));
    assert_eq!(use_built_in(shared.as_ref()).await.unwrap(), ours.id());
    let settings = crate::runtime::sessions::load_settings(shared.as_ref()).await.unwrap();
    assert_eq!(settings.default_runner_id.as_deref(), Some(ours.id()));
    assert!(settings.roles.is_none());
}
