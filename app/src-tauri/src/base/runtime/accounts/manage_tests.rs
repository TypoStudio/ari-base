//! The settings window's account commands (plan P4 §5.3) against a fake CLI that implements
//! `auth login`, `auth status --json` and `auth logout` the way Claude Code documents them. No real
//! sign-in, no real agent, no real configuration directory.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::manage::*;
use crate::runtime::runners::{self, Runner};
use crate::runtime::test_ctx::InMemoryRuntimeContext;
use crate::runtime::SharedRuntime;

/// The sign-in slot is one per process, as in the app; these tests take turns with it.
async fn one_at_a_time() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    TURN.lock().await
}

fn fake_claude(out: &Path) -> PathBuf {
    let script = out.join("fake-claude.sh");
    let o = out.display();
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
dir="$CLAUDE_CONFIG_DIR"
case "$1 $2" in
  "auth login")
    pwd > '{o}/login-cwd'
    echo "$dir" > '{o}/login-dir'
    [ -f '{o}/slow' ] && sleep 30
    printf 'Open \033[1mhttps://example.invalid/login\033[0m to sign in\n'
    echo "Paste code here" >&2
    echo signed > "$dir/.credentials.json"
    exit 0 ;;
  "auth status")
    if [ -f "$dir/.credentials.json" ]; then
      printf '{{"loggedIn":true,"authMethod":"claude.ai","configDirectory":"%s"}}\n' "$dir"; exit 0
    fi
    echo '{{"loggedIn":false,"authMethod":"none"}}'; exit 1 ;;
  "auth logout")
    rm -f "$dir/.credentials.json"; echo out > '{o}/logged-out'; exit 0 ;;
esac
echo 1.0
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

struct Fixture {
    ctx: SharedRuntime,
    out: tempfile::TempDir,
    script: PathBuf,
}

fn fixture() -> Fixture {
    let mem = InMemoryRuntimeContext::new();
    // The fake binary is not an install of the CLI, so each add is a native question.
    for _ in 0..4 {
        mem.ui_script()
            .push_decision(crate::runtime::NativeDecision::Approved);
    }
    let out = tempfile::tempdir().unwrap();
    let script = fake_claude(out.path());
    Fixture {
        ctx: Arc::new(mem),
        out,
        script,
    }
}

impl Fixture {
    async fn add(&self, credential: Option<&str>) -> Result<Runner, AccountError> {
        let script = self.script.display().to_string();
        add_with(
            &self.ctx,
            AddAccount {
                provider: "claude".into(),
                name: "Work".into(),
                endpoint: None,
                credential: credential.map(Into::into),
            },
            &|_| true,
            &move |_| Some(script.clone()),
        )
        .await
    }

    fn data(&self) -> PathBuf {
        crate::runtime::picked::app_data_dir(self.ctx.as_ref()).unwrap()
    }
}

fn dir_of(runner: &Runner) -> PathBuf {
    let Runner::Cli(cli) = runner else {
        panic!("a CLI account")
    };
    cli.account_dir
        .clone()
        .expect("a managed account has a directory")
}

/// The template ships with no provider's sign-in switched on (owner decision; plan §5.7), and the
/// gate holds at both doors: adding a subscription account, and signing one in.
#[tokio::test]
async fn the_shipped_build_offers_no_sign_in() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    for provider in ["claude", "codex", "gemini"] {
        assert!(!super::managed_login_offered(provider));
        let input = AddAccount {
            provider: provider.into(),
            name: "n".into(),
            endpoint: None,
            credential: None,
        };
        assert!(
            matches!(add(&f.ctx, input).await, Err(AccountError::LoginNotOffered)),
            "{provider}"
        );
    }
    let account = f.add(None).await.expect("added with the gate open");
    let mut events = Vec::new();
    let refused = sign_in(f.ctx.as_ref(), account.id(), &mut |e| events.push(e)).await;
    assert!(matches!(refused, Err(AccountError::LoginNotOffered)));
    assert!(events.is_empty());
    assert!(!f.out.path().join("login-cwd").exists(), "nothing was run");
}

#[tokio::test]
async fn a_sign_in_runs_the_vendors_cli_in_the_accounts_directory_and_reads_its_status() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    let account = f.add(None).await.unwrap();
    let id = account.id().to_string();
    assert_eq!(runners::masked(&account)["managed"], true);
    assert_eq!(runners::masked(&account)["billing"], "subscription");

    let mut events = Vec::new();
    let signed_in = sign_in_with(f.ctx.as_ref(), &id, &mut |e| events.push(e), &|_| true)
        .await
        .unwrap();
    assert!(signed_in);

    // The CLI ran with the account's directory, in a scratch folder of the app's that is gone.
    let dir = dir_of(&account);
    let login_dir = std::fs::read_to_string(f.out.path().join("login-dir")).unwrap();
    assert_eq!(login_dir.trim(), dir.display().to_string());
    let cwd = PathBuf::from(
        std::fs::read_to_string(f.out.path().join("login-cwd"))
            .unwrap()
            .trim(),
    );
    assert!(
        cwd.starts_with(f.data().join("accounts-login")),
        "{}",
        cwd.display()
    );
    assert!(!cwd.exists(), "the scratch folder is removed");
    assert!(
        dir.join(".credentials.json").exists(),
        "the login lives in the account's directory"
    );

    // Its output reached the window as text, with no control characters, and the end says so.
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("https://example.invalid/login")),
        "{texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("Paste code here")),
        "{texts:?}"
    );
    assert!(events
        .iter()
        .all(|e| !e.text.contains('\u{1b}') && e.account_id == id));
    assert_eq!(events.last().unwrap().state, "done");

    assert_eq!(super::signed_in(&id), Some(true));
    let row = runners::masked(&runners::find(f.ctx.as_ref(), &id).await.unwrap());
    assert_eq!(row["signedIn"], true);

    // Status reads the CLI again: signed out on the CLI's side is signed out here.
    std::fs::remove_file(dir.join(".credentials.json")).unwrap();
    assert_eq!(status(f.ctx.as_ref(), &id).await.unwrap(), Some(false));
    assert_eq!(
        runners::masked(&runners::find(f.ctx.as_ref(), &id).await.unwrap())["signedIn"],
        false
    );
}

#[tokio::test]
async fn a_sign_in_can_be_cancelled_and_only_one_runs_at_a_time() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    let first = f.add(None).await.unwrap();
    let second = f.add(None).await.unwrap();
    std::fs::write(f.out.path().join("slow"), "").unwrap();

    let ctx = f.ctx.clone();
    let id = first.id().to_string();
    let running = tokio::spawn(async move {
        let mut events = Vec::new();
        let answer = sign_in_with(ctx.as_ref(), &id, &mut |e| events.push(e), &|_| true).await;
        (answer, events)
    });
    // Wait until the CLI is up.
    for _ in 0..200 {
        if f.out.path().join("login-cwd").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let busy = sign_in_with(f.ctx.as_ref(), second.id(), &mut |_| {}, &|_| true).await;
    assert!(matches!(busy, Err(AccountError::SignInBusy)));
    assert!(
        !cancel_sign_in(second.id()),
        "only the running one is cancelled"
    );

    // Removing the account being signed in stops the sign-in and removes nothing yet.
    let started = std::time::Instant::now();
    assert!(matches!(
        remove(f.ctx.as_ref(), first.id()).await,
        Err(AccountError::SignInBusy)
    ));
    assert!(runners::find(f.ctx.as_ref(), first.id()).await.is_ok());
    let (answer, events) = tokio::time::timeout(std::time::Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap();
    assert!(!answer.unwrap());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(events.last().unwrap().state, "failed");
    assert!(!dir_of(&first).join(".credentials.json").exists());
    // The slot is free again.
    std::fs::remove_file(f.out.path().join("slow")).unwrap();
    assert!(
        sign_in_with(f.ctx.as_ref(), second.id(), &mut |_| {}, &|_| true)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn removing_a_managed_account_signs_out_and_deletes_only_its_directory() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    let gone = f.add(None).await.unwrap();
    let kept = f.add(None).await.unwrap();
    for account in [&gone, &kept] {
        assert!(
            sign_in_with(f.ctx.as_ref(), account.id(), &mut |_| {}, &|_| true)
                .await
                .unwrap()
        );
    }
    remove(f.ctx.as_ref(), gone.id()).await.unwrap();
    assert!(
        f.out.path().join("logged-out").exists(),
        "signed out with its CLI"
    );
    assert!(!dir_of(&gone).exists());
    assert!(
        dir_of(&kept).join(".credentials.json").exists(),
        "the other account is untouched"
    );
    assert!(matches!(
        runners::find(f.ctx.as_ref(), gone.id()).await,
        Err(runners::RunnerError::NotFound)
    ));
    assert_eq!(super::signed_in(gone.id()), None);

    // The digest path replaced by a link to another folder: refused, the folder and the record kept.
    let victim = tempfile::tempdir().unwrap();
    std::fs::write(victim.path().join("keep.txt"), "x").unwrap();
    std::fs::remove_dir_all(dir_of(&kept)).unwrap();
    std::os::unix::fs::symlink(victim.path(), dir_of(&kept)).unwrap();
    assert!(matches!(
        remove(f.ctx.as_ref(), kept.id()).await,
        Err(AccountError::DirUnavailable(_))
    ));
    assert!(victim.path().join("keep.txt").exists());
    assert!(runners::find(f.ctx.as_ref(), kept.id()).await.is_ok());
}

/// An API-key account of a CLI needs no sign-in: it is managed, pay-per-use, and its key is
/// stored as a secret, not in `runners.json`.
#[tokio::test]
async fn an_api_key_account_needs_no_sign_in() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    let script = f.script.display().to_string();
    let account = add_with(
        &f.ctx,
        AddAccount {
            provider: "claude".into(),
            name: "Key".into(),
            endpoint: None,
            credential: Some("sk-ant-acct".into()),
        },
        &|_| false,
        &move |_| Some(script.clone()),
    )
    .await
    .expect("an API-key account is not gated");
    let row = runners::masked(&account);
    assert_eq!(
        (row["managed"].clone(), row["billing"].clone()),
        (true.into(), "metered".into())
    );
    assert_eq!(row["env"]["ANTHROPIC_API_KEY"], "");
    let file =
        std::fs::read_to_string(f.ctx.app_file(crate::runtime::context::AppFile::Runners)).unwrap();
    assert!(!file.contains("sk-ant-acct"));
    assert_eq!(
        status(f.ctx.as_ref(), account.id()).await.unwrap(),
        Some(true)
    );

    // An HTTP account: an ordinary runner holding the key.
    let http = add(
        &f.ctx,
        AddAccount {
            provider: "anthropic".into(),
            name: "API".into(),
            endpoint: None,
            credential: Some("sk-http".into()),
        },
    )
    .await
    .unwrap();
    let row = runners::masked(&http);
    assert_eq!(
        (
            row["kind"].clone(),
            row["billing"].clone(),
            row["managed"].clone()
        ),
        ("http".into(), "metered".into(), false.into())
    );

    // Neither an unknown provider nor a CLI the app does not manage.
    for provider in ["aider", "nonsense"] {
        let input = AddAccount {
            provider: provider.into(),
            name: "n".into(),
            endpoint: None,
            credential: Some("k".into()),
        };
        assert!(
            matches!(add(&f.ctx, input).await, Err(AccountError::Rejected(_))),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn the_tools_switch_and_prices_are_set_by_the_settings_window() {
    let f = fixture();
    let local = add(
        &f.ctx,
        AddAccount {
            provider: "vllm".into(),
            name: "GPU".into(),
            endpoint: None,
            credential: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(runners::masked(&local)["tools"], "none");
    let on = set_tools(f.ctx.as_ref(), local.id(), super::model::Tools::On)
        .await
        .unwrap();
    assert_eq!(runners::masked(&on)["tools"], "opt-in");

    let price = |i, o| super::model::Price {
        in_per_m_tok: i,
        out_per_m_tok: o,
    };
    for bad in [
        [("m".to_string(), price(-1.0, 1.0))].into(),
        [("m".to_string(), price(f64::NAN, 1.0))].into(),
        [("".to_string(), price(1.0, 1.0))].into(),
    ] {
        assert!(matches!(
            set_prices(f.ctx.as_ref(), local.id(), bad).await,
            Err(AccountError::Rejected(_))
        ));
    }
    set_prices(
        f.ctx.as_ref(),
        local.id(),
        [("qwen".to_string(), price(0.5, 1.5))].into(),
    )
    .await
    .unwrap();
    let stored = runners::find(f.ctx.as_ref(), local.id()).await.unwrap();
    assert_eq!(stored.account().unwrap().prices["qwen"], price(0.5, 1.5));
    assert_eq!(
        stored.account().unwrap().tools,
        Some(super::model::Tools::On)
    );
}

#[tokio::test]
async fn the_models_an_account_offers_are_chosen_in_the_settings_window() {
    let f = fixture();
    let local = add(
        &f.ctx,
        AddAccount {
            provider: "vllm".into(),
            name: "GPU".into(),
            endpoint: None,
            credential: None,
        },
    )
    .await
    .unwrap();
    for bad in [
        vec!["".to_string()],
        vec!["a\nb".to_string()],
        vec!["--yolo".to_string()],
        vec!["m".repeat(129)],
        (0..201).map(|i| format!("m{i}")).collect(),
    ] {
        assert!(matches!(
            set_models(f.ctx.as_ref(), local.id(), bad).await,
            Err(AccountError::Rejected(_))
        ));
    }
    // Trimmed, in the order given, each once.
    let chosen = vec![
        " qwen ".to_string(),
        "llama".to_string(),
        "qwen".to_string(),
    ];
    let row = set_models(f.ctx.as_ref(), local.id(), chosen)
        .await
        .unwrap();
    assert_eq!(
        runners::masked(&row)["models"],
        serde_json::json!(["qwen", "llama"])
    );
    let stored = runners::find(f.ctx.as_ref(), local.id()).await.unwrap();
    assert_eq!(
        runners::masked(&stored)["models"],
        serde_json::json!(["qwen", "llama"])
    );
    // An empty list is a choice too: the agent's own default.
    let cleared = set_models(f.ctx.as_ref(), local.id(), Vec::new())
        .await
        .unwrap();
    assert_eq!(runners::masked(&cleared)["models"], serde_json::json!([]));
    assert!(matches!(
        set_models(f.ctx.as_ref(), "rnr_missing", Vec::new()).await,
        Err(AccountError::NotFound)
    ));
    assert!(matches!(
        models(f.ctx.as_ref(), "rnr_missing").await,
        Err(AccountError::NotFound | AccountError::Runner(_))
    ));
    // Defaults are a CLI account's; an HTTP one has none to set.
    assert!(matches!(
        set_defaults(f.ctx.as_ref(), local.id(), Some("high".into()), None).await,
        Err(AccountError::Rejected(_))
    ));
}

#[tokio::test]
async fn a_cli_accounts_default_effort_and_mode_are_set_in_the_settings_window() {
    let f = fixture();
    let work = f.add(Some("sk-test")).await.unwrap();
    let row = set_defaults(
        f.ctx.as_ref(),
        work.id(),
        Some(" high ".into()),
        Some("plan".into()),
    )
    .await
    .unwrap();
    assert_eq!(runners::masked(&row)["defaultEffort"], "high");
    assert_eq!(runners::masked(&row)["defaultMode"], "plan");
    // What becomes the value of a CLI option is checked as a model's name is.
    for bad in ["--yolo", "a\nb"] {
        assert!(matches!(
            set_defaults(f.ctx.as_ref(), work.id(), Some(bad.into()), None).await,
            Err(AccountError::Rejected(_))
        ));
        assert!(matches!(
            set_defaults(f.ctx.as_ref(), work.id(), None, Some(bad.into())).await,
            Err(AccountError::Rejected(_))
        ));
    }
    // Blank is "leave it to the CLI", and the rest of the account is as it was.
    let cleared = set_defaults(f.ctx.as_ref(), work.id(), Some("".into()), None)
        .await
        .unwrap();
    assert!(runners::masked(&cleared)["defaultEffort"].is_null());
    assert!(runners::masked(&cleared)["defaultMode"].is_null());
    assert_eq!(dir_of(&cleared), dir_of(&work));
}

#[tokio::test]
async fn api_credential_rotation_preserves_defaults_models_and_other_accounts() {
    let f = fixture();
    let input = |name: &str| AddAccount { provider: "openai-compat".into(), name: name.into(), endpoint: Some("http://127.0.0.1:8317/v1".into()), credential: Some("fixture-old-key".into()) };
    let first = add(&f.ctx, input("First")).await.unwrap();
    let second = add(&f.ctx, input("Second")).await.unwrap();
    let cli = f.add(Some("fixture-cli-key")).await.unwrap();
    set_env(&f.ctx, cli.id(), vec![EnvEntry { name: "CLAUDE_CONFIG_DIR".into(), value: Some("relative/unchanged".into()) }, EnvEntry { name: "ANTHROPIC_API_KEY".into(), value: Some("fixture-cli-key".into()) }]).await.unwrap();
    let cli_before = serde_json::to_value(runners::find(f.ctx.as_ref(), cli.id()).await.unwrap()).unwrap();
    set_models(f.ctx.as_ref(), first.id(), vec!["fast".into(), "careful".into()]).await.unwrap();
    set_defaults_with_model(f.ctx.as_ref(), first.id(), None, Some("bypassPermissions".into()), Some("careful".into())).await.unwrap();
    let before = runners::find(f.ctx.as_ref(), first.id()).await.unwrap();
    let mut expected = serde_json::to_value(&before).unwrap();
    expected["apiKey"] = "fixture-new-key".into();
    let row = set_credential(f.ctx.as_ref(), first.id(), "fixture-new-key").await.unwrap();
    assert_eq!(serde_json::to_value(&row).unwrap(), expected);
    let restored = runners::find(f.ctx.as_ref(), first.id()).await.unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), expected);
    let Runner::Http(other) = runners::find(f.ctx.as_ref(), second.id()).await.unwrap() else { panic!("HTTP") };
    assert_eq!(other.api_key.as_deref(), Some("fixture-old-key"));
    assert_eq!(serde_json::to_value(runners::find(f.ctx.as_ref(), cli.id()).await.unwrap()).unwrap(), cli_before);
    assert!(!runners::masked(&restored).to_string().contains("fixture-new-key"));
    assert!(set_credential(f.ctx.as_ref(), first.id(), "  ").await.is_err());
    assert_eq!(serde_json::to_value(runners::find(f.ctx.as_ref(), first.id()).await.unwrap()).unwrap(), expected);
}

#[tokio::test]
async fn http_defaults_apply_to_new_conversations_and_explicit_choices_win() {
    use crate::runtime::commands::{BackendRequest, CommandBackend, RuntimeBackend};
    use crate::runtime::permissions::Elevation;
    use crate::runtime::origins::{ensure_origin, TrustKind, BUNDLED_ORIGIN};
    use crate::runtime::turns::{self, ConversationRow};
    let f = fixture();
    ensure_origin(f.ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "App").unwrap();
    let account = add(&f.ctx, AddAccount { provider: "ollama".into(), name: "Local fixture".into(), endpoint: None, credential: None }).await.unwrap();
    set_models(f.ctx.as_ref(), account.id(), vec!["fast".into(), "careful".into()]).await.unwrap();
    set_defaults_with_model(f.ctx.as_ref(), account.id(), None, Some("bypassPermissions".into()), Some("careful".into())).await.unwrap();
    let backend = RuntimeBackend::new(f.ctx.clone());
    for (conversation, asked_model, asked_mode) in [("conv_aaaaaaaaaaaaaaaaaaaaaa", "", ""), ("conv_bbbbbbbbbbbbbbbbbbbbbb", "fast", "default")] {
        turns::create(f.ctx.as_ref(), &ConversationRow { deployment_id: BUNDLED_ORIGIN.into(), conversation_id: conversation.into(), run_path: "oneshot".into(), revision: 0, generation: 1 }).unwrap();
        let command = serde_json::from_value(serde_json::json!({"type":"conversation.start","commandId":"cmd_httpDefaultsAAAAAA","clientRequestId":"req_httpDefaultsAAAAAA","conversationId":conversation,"generation":1,"issuedAtMs":1,"expectedRevision":0,"runnerId":account.id(),"model":asked_model,"mode":asked_mode})).unwrap();
        backend.run(BackendRequest { deployment_id: BUNDLED_ORIGIN.into(), command, browser_key_id: "brw_fixture".into(), local: true, elevation: Elevation::Bypass, feature: None, principal: None }).await.unwrap();
        let start = crate::runtime::conversations::load_start(f.ctx.as_ref(), BUNDLED_ORIGIN, conversation).unwrap();
        assert_eq!(start.model, if asked_model.is_empty() { "careful" } else { asked_model });
        assert_eq!(start.mode, if asked_mode.is_empty() { "bypassPermissions" } else { asked_mode });
    }
    set_defaults_with_model(f.ctx.as_ref(), account.id(), None, None, Some("fast".into())).await.unwrap();
    let previous = crate::runtime::conversations::load_start(f.ctx.as_ref(), BUNDLED_ORIGIN, "conv_aaaaaaaaaaaaaaaaaaaaaa").unwrap();
    assert_eq!((previous.model.as_str(), previous.mode.as_str()), ("careful", "bypassPermissions"));
    for unsupported in ["auto", "dontAsk", "manual"] {
        assert!(set_defaults(f.ctx.as_ref(), account.id(), None, Some(unsupported.into())).await.is_err());
    }
    // The modes the tool gate tells apart.
    for supported in ["plan", "acceptEdits", "default"] {
        set_defaults(f.ctx.as_ref(), account.id(), None, Some(supported.into())).await.expect(supported);
    }
}

/// An OpenAI-compatible server on this machine that answers nothing without its key (as an
/// OpenAI-style proxy on `127.0.0.1:8317` does: `/v1/models` says "Missing API key"), so detection
/// cannot list it and the settings window's "add by address and key" is the way in. Added with the
/// loopback address and a key it is an ordinary HTTP account: no native question (a loopback address
/// is as familiar as a preset's), the key sealed rather than in `runners.json`, and the account test
/// reaches the server with the key as a bearer and reads its models. Without the key the same server
/// refuses it.
#[tokio::test]
async fn a_loopback_openai_compatible_server_is_added_by_address_and_key() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let keyed = request.starts_with("get /v1/models ")
                    && request.contains("\r\nauthorization: bearer sk-local\r\n");
                let (status, body) = if keyed {
                    (
                        "200 OK",
                        r#"{"object":"list","data":[{"id":"local-coder","object":"model"}]}"#,
                    )
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"error":{"message":"Missing API key"}}"#,
                    )
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });

    // No native decision is queued for this add: a question would fail the test.
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    let endpoint = format!("http://127.0.0.1:{port}/v1");
    let added = add(
        &ctx,
        AddAccount {
            provider: "openai-compat".into(),
            name: "Local server".into(),
            endpoint: Some(endpoint.clone()),
            credential: Some("sk-local".into()),
        },
    )
    .await
    .expect("a loopback OpenAI-compatible server with a key is added");
    let row = runners::masked(&added);
    assert_eq!(
        (row["kind"].clone(), row["type"].clone()),
        ("http".into(), "openai-compat".into())
    );
    let file =
        std::fs::read_to_string(ctx.app_file(crate::runtime::context::AppFile::Runners)).unwrap();
    assert!(file.contains(&endpoint), "the address is kept");
    assert!(!file.contains("sk-local"), "the key is not in runners.json");

    let mut stored = runners::find(ctx.as_ref(), added.id())
        .await
        .expect("stored");
    assert!(
        matches!(runners::vet(&mut stored), Ok(runners::Vetted::Preset)),
        "no native question for loopback"
    );
    let tested = crate::runtime::probe::test_runner(&stored).await;
    assert!(
        tested.ok && tested.detail.contains("local-coder"),
        "{}",
        tested.detail
    );

    let Runner::Http(mut keyless) = stored else {
        panic!("an HTTP runner")
    };
    keyless.api_key = None;
    let refused = crate::runtime::probe::test_runner(&Runner::Http(keyless)).await;
    assert!(
        !refused.ok && refused.detail.contains("401"),
        "{}",
        refused.detail
    );
}

/// The proxy's other endpoint: its Anthropic-format API at the root, added as an `anthropic` account
/// with the loopback address and the key. No native question, metered, tools only by opt-in (it is
/// not Anthropic's API) — and after the add its models are read with the key as `x-api-key`, sent
/// to that address only. An `openai-compat` account without an address is refused.
#[tokio::test]
async fn a_loopback_anthropic_format_server_is_added_and_its_models_listed() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                log.lock().unwrap().push(request.clone());
                let keyed = request.starts_with("get /v1/models ")
                    && request.contains("\r\nx-api-key: sk-local\r\n")
                    && request.contains("\r\nanthropic-version: ");
                let (status, body) = if keyed {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"proxy-sonnet","type":"model"}]}"#,
                    )
                } else {
                    ("401 Unauthorized", r#"{"error":"Missing API key"}"#)
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
            });
        }
    });

    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    let endpoint = format!("http://127.0.0.1:{port}");
    let input = |provider: &str, endpoint: Option<String>| AddAccount {
        provider: provider.into(),
        name: "Local proxy".into(),
        endpoint,
        credential: Some("sk-local".into()),
    };
    let added = add(&ctx, input("anthropic", Some(endpoint.clone())))
        .await
        .expect("added without a question");
    assert!(
        seen.lock().unwrap().is_empty(),
        "the add itself sends nothing"
    );
    let row = runners::masked(&added);
    assert_eq!(
        (
            row["type"].clone(),
            row["billing"].clone(),
            row["tools"].clone()
        ),
        ("anthropic".into(), "metered".into(), "none".into())
    );

    let filled = fill_models(ctx.as_ref(), added).await;
    assert_eq!(
        runners::masked(&filled)["models"],
        serde_json::json!(["proxy-sonnet"])
    );
    let stored = runners::find(ctx.as_ref(), filled.id())
        .await
        .expect("stored");
    assert_eq!(
        runners::masked(&stored)["models"],
        serde_json::json!(["proxy-sonnet"])
    );
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(!requests[0].contains("authorization"), "{}", requests[0]);
    let file =
        std::fs::read_to_string(ctx.app_file(crate::runtime::context::AppFile::Runners)).unwrap();
    assert!(!file.contains("sk-local"), "the key is not in runners.json");

    assert!(matches!(
        add(&ctx, input("openai-compat", None)).await,
        Err(AccountError::Rejected(_))
    ));
}

/// Explicit environment values are editable here while general account payloads stay masked.
#[tokio::test]
async fn environment_editor_preserves_arbitrary_names_and_plaintext_values() {
    let f = fixture();
    let work = f.add(Some("sk-test")).await.unwrap();
    let entry = |name: &str, value: Option<&str>| EnvEntry {
        name: name.into(),
        value: value.map(Into::into),
    };
    let row = set_env(
        &f.ctx,
        work.id(),
        vec![
            entry(" lower case ", Some("old-value")),
            entry("NODE_OPTIONS", Some("line1\nline2")),
            entry("ANTHROPIC_API_KEY", Some("test-secret")),
        ],
    )
    .await
    .unwrap();
    let shown = runners::masked(&row).to_string();
    assert!(!shown.contains("test-secret"));
    set_env(
        &f.ctx,
        work.id(),
        vec![
            entry(" lower case ", Some("")),
            entry("ANTHROPIC_API_KEY", None),
        ],
    )
    .await
    .unwrap();
    let entries = env_names(f.ctx.as_ref(), work.id()).await.unwrap();
    assert_eq!(
        entries
            .iter()
            .find(|e| e.name == " lower case ")
            .unwrap()
            .value
            .as_deref(),
        Some("")
    );
    assert_eq!(
        entries
            .iter()
            .find(|e| e.name == "ANTHROPIC_API_KEY")
            .unwrap()
            .value
            .as_deref(),
        Some("test-secret")
    );
    for bad in [
        entry("", Some("x")),
        entry("A=B", Some("x")),
        entry("A\0B", Some("x")),
        entry("OK", Some("x\0y")),
    ] {
        assert!(matches!(
            set_env(&f.ctx, work.id(), vec![bad]).await,
            Err(AccountError::Rejected(_))
        ));
    }
    set_env(&f.ctx, work.id(), vec![entry(" lower case ", None)])
        .await
        .unwrap();
    let entries = env_names(f.ctx.as_ref(), work.id()).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].value.as_deref(), Some(""));
}

#[tokio::test]
async fn external_configuration_is_used_for_status_and_not_logged_out_or_deleted() {
    let f = fixture();
    let work = f.add(None).await.unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::write(external.path().join(".credentials.json"), "fake-login").unwrap();
    std::fs::write(external.path().join("settings.json"), "custom").unwrap();
    set_env(
        &f.ctx,
        work.id(),
        vec![EnvEntry {
            name: "CLAUDE_CONFIG_DIR".into(),
            value: Some(external.path().display().to_string()),
        }],
    )
    .await
    .unwrap();
    assert_eq!(status(f.ctx.as_ref(), work.id()).await.unwrap(), Some(true));
    remove(f.ctx.as_ref(), work.id()).await.unwrap();
    assert!(external.path().join(".credentials.json").exists());
    assert_eq!(
        std::fs::read_to_string(external.path().join("settings.json")).unwrap(),
        "custom"
    );
    assert!(!f.out.path().join("logged-out").exists());
}

/// An HTTP account has no program to start, so no environment.
#[tokio::test]
async fn an_http_account_has_no_environment_to_set() {
    let f = fixture();
    let local = add(
        &f.ctx,
        AddAccount {
            provider: "ollama".into(),
            name: "Local".into(),
            endpoint: None,
            credential: None,
        },
    )
    .await
    .unwrap();
    assert!(env_names(f.ctx.as_ref(), local.id())
        .await
        .unwrap()
        .is_empty());
    let entry = EnvEntry {
        name: "X_API_KEY".into(),
        value: Some("v".into()),
    };
    assert!(matches!(
        set_env(&f.ctx, local.id(), vec![entry]).await,
        Err(AccountError::Rejected(_))
    ));
}

#[tokio::test]
async fn duplicate_managed_cli_accounts_keep_distinct_directories_and_editable_labels() {
    let f = fixture();
    let first = f.add(None).await.unwrap();
    let second = f.add(None).await.unwrap();
    assert_ne!(first.id(), second.id());
    let (Runner::Cli(a), Runner::Cli(b)) = (&first, &second) else {
        panic!("CLI accounts");
    };
    assert_eq!(a.binary, b.binary);
    assert_ne!(a.account_dir, b.account_dir);
    let scope = super::quota::scope(a);
    let renamed = set_name(f.ctx.as_ref(), first.id(), "Independent label")
        .await
        .unwrap();
    let Runner::Cli(renamed) = renamed else {
        panic!("CLI account");
    };
    assert_eq!(renamed.name, "Independent label");
    assert_eq!(renamed.account_dir, a.account_dir);
    assert_eq!(super::quota::scope(&renamed), scope);
    let other = runners::find(f.ctx.as_ref(), second.id()).await.unwrap();
    assert_eq!(view(&other)["name"], "Work");
    for bad in ["", "  ", "bad\nlabel"] {
        assert!(set_name(f.ctx.as_ref(), first.id(), bad).await.is_err());
    }
}
