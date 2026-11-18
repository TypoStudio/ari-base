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
        mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
    }
    let out = tempfile::tempdir().unwrap();
    let script = fake_claude(out.path());
    Fixture { ctx: Arc::new(mem), out, script }
}

impl Fixture {
    async fn add(&self, credential: Option<&str>) -> Result<Runner, AccountError> {
        let script = self.script.display().to_string();
        add_with(
            &self.ctx,
            AddAccount { provider: "claude".into(), name: "Work".into(), endpoint: None, credential: credential.map(Into::into) },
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
    let Runner::Cli(cli) = runner else { panic!("a CLI account") };
    cli.account_dir.clone().expect("a managed account has a directory")
}

/// The template ships with no provider's sign-in switched on (owner decision; plan §5.7), and the
/// gate holds at both doors: adding a subscription account, and signing one in.
#[tokio::test]
async fn the_shipped_build_offers_no_sign_in() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    for provider in ["claude", "codex", "gemini"] {
        assert!(!super::managed_login_offered(provider));
        let input = AddAccount { provider: provider.into(), name: "n".into(), endpoint: None, credential: None };
        assert!(matches!(add(&f.ctx, input).await, Err(AccountError::LoginNotOffered)), "{provider}");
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
    let signed_in = sign_in_with(f.ctx.as_ref(), &id, &mut |e| events.push(e), &|_| true).await.unwrap();
    assert!(signed_in);

    // The CLI ran with the account's directory, in a scratch folder of the app's that is gone.
    let dir = dir_of(&account);
    let login_dir = std::fs::read_to_string(f.out.path().join("login-dir")).unwrap();
    assert_eq!(login_dir.trim(), dir.display().to_string());
    let cwd = PathBuf::from(std::fs::read_to_string(f.out.path().join("login-cwd")).unwrap().trim());
    assert!(cwd.starts_with(f.data().join("accounts-login")), "{}", cwd.display());
    assert!(!cwd.exists(), "the scratch folder is removed");
    assert!(dir.join(".credentials.json").exists(), "the login lives in the account's directory");

    // Its output reached the window as text, with no control characters, and the end says so.
    let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
    assert!(texts.iter().any(|t| t.contains("https://example.invalid/login")), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("Paste code here")), "{texts:?}");
    assert!(events.iter().all(|e| !e.text.contains('\u{1b}') && e.account_id == id));
    assert_eq!(events.last().unwrap().state, "done");

    assert_eq!(super::signed_in(&id), Some(true));
    let row = runners::masked(&runners::find(f.ctx.as_ref(), &id).await.unwrap());
    assert_eq!(row["signedIn"], true);

    // Status reads the CLI again: signed out on the CLI's side is signed out here.
    std::fs::remove_file(dir.join(".credentials.json")).unwrap();
    assert_eq!(status(f.ctx.as_ref(), &id).await.unwrap(), Some(false));
    assert_eq!(runners::masked(&runners::find(f.ctx.as_ref(), &id).await.unwrap())["signedIn"], false);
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
    assert!(!cancel_sign_in(second.id()), "only the running one is cancelled");

    // Removing the account being signed in stops the sign-in and removes nothing yet.
    let started = std::time::Instant::now();
    assert!(matches!(remove(f.ctx.as_ref(), first.id()).await, Err(AccountError::SignInBusy)));
    assert!(runners::find(f.ctx.as_ref(), first.id()).await.is_ok());
    let (answer, events) = tokio::time::timeout(std::time::Duration::from_secs(10), running).await.unwrap().unwrap();
    assert!(!answer.unwrap());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(events.last().unwrap().state, "failed");
    assert!(!dir_of(&first).join(".credentials.json").exists());
    // The slot is free again.
    std::fs::remove_file(f.out.path().join("slow")).unwrap();
    assert!(sign_in_with(f.ctx.as_ref(), second.id(), &mut |_| {}, &|_| true).await.unwrap());
}

#[tokio::test]
async fn removing_a_managed_account_signs_out_and_deletes_only_its_directory() {
    let _turn = one_at_a_time().await;
    let f = fixture();
    let gone = f.add(None).await.unwrap();
    let kept = f.add(None).await.unwrap();
    for account in [&gone, &kept] {
        assert!(sign_in_with(f.ctx.as_ref(), account.id(), &mut |_| {}, &|_| true).await.unwrap());
    }
    remove(f.ctx.as_ref(), gone.id()).await.unwrap();
    assert!(f.out.path().join("logged-out").exists(), "signed out with its CLI");
    assert!(!dir_of(&gone).exists());
    assert!(dir_of(&kept).join(".credentials.json").exists(), "the other account is untouched");
    assert!(matches!(runners::find(f.ctx.as_ref(), gone.id()).await, Err(runners::RunnerError::NotFound)));
    assert_eq!(super::signed_in(gone.id()), None);

    // The digest path replaced by a link to another folder: refused, the folder and the record kept.
    let victim = tempfile::tempdir().unwrap();
    std::fs::write(victim.path().join("keep.txt"), "x").unwrap();
    std::fs::remove_dir_all(dir_of(&kept)).unwrap();
    std::os::unix::fs::symlink(victim.path(), dir_of(&kept)).unwrap();
    assert!(matches!(remove(f.ctx.as_ref(), kept.id()).await, Err(AccountError::DirUnavailable(_))));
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
        AddAccount { provider: "claude".into(), name: "Key".into(), endpoint: None, credential: Some("sk-ant-acct".into()) },
        &|_| false,
        &move |_| Some(script.clone()),
    )
    .await
    .expect("an API-key account is not gated");
    let row = runners::masked(&account);
    assert_eq!((row["managed"].clone(), row["billing"].clone()), (true.into(), "metered".into()));
    assert_eq!(row["env"]["ANTHROPIC_API_KEY"], "");
    let file = std::fs::read_to_string(f.ctx.app_file(crate::runtime::context::AppFile::Runners)).unwrap();
    assert!(!file.contains("sk-ant-acct"));
    assert_eq!(status(f.ctx.as_ref(), account.id()).await.unwrap(), Some(true));

    // An HTTP account: an ordinary runner holding the key.
    let http = add(&f.ctx, AddAccount { provider: "anthropic".into(), name: "API".into(), endpoint: None, credential: Some("sk-http".into()) })
        .await
        .unwrap();
    let row = runners::masked(&http);
    assert_eq!((row["kind"].clone(), row["billing"].clone(), row["managed"].clone()), ("http".into(), "metered".into(), false.into()));

    // Neither an unknown provider nor a CLI the app does not manage.
    for provider in ["aider", "nonsense"] {
        let input = AddAccount { provider: provider.into(), name: "n".into(), endpoint: None, credential: Some("k".into()) };
        assert!(matches!(add(&f.ctx, input).await, Err(AccountError::Rejected(_))), "{provider}");
    }
}

#[tokio::test]
async fn the_tools_switch_and_prices_are_set_by_the_settings_window() {
    let f = fixture();
    let local = add(&f.ctx, AddAccount { provider: "vllm".into(), name: "GPU".into(), endpoint: None, credential: None })
        .await
        .unwrap();
    assert_eq!(runners::masked(&local)["tools"], "none");
    let on = set_tools(f.ctx.as_ref(), local.id(), super::model::Tools::On).await.unwrap();
    assert_eq!(runners::masked(&on)["tools"], "opt-in");

    let price = |i, o| super::model::Price { in_per_m_tok: i, out_per_m_tok: o };
    for bad in [
        [("m".to_string(), price(-1.0, 1.0))].into(),
        [("m".to_string(), price(f64::NAN, 1.0))].into(),
        [("".to_string(), price(1.0, 1.0))].into(),
    ] {
        assert!(matches!(set_prices(f.ctx.as_ref(), local.id(), bad).await, Err(AccountError::Rejected(_))));
    }
    set_prices(f.ctx.as_ref(), local.id(), [("qwen".to_string(), price(0.5, 1.5))].into()).await.unwrap();
    let stored = runners::find(f.ctx.as_ref(), local.id()).await.unwrap();
    assert_eq!(stored.account().unwrap().prices["qwen"], price(0.5, 1.5));
    assert_eq!(stored.account().unwrap().tools, Some(super::model::Tools::On));
}
