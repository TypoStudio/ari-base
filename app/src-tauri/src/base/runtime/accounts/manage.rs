//! What the settings window does with accounts (plan P4 §5.3): add one, sign it in with the
//! vendor's own CLI, read whether it is signed in, set its tools switch and prices, remove it.
//!
//! These are the only writers of a managed account. They are Tauri commands of the settings
//! window (`commands_settings.rs`), never protocol commands: a page sees `accounts: native`, and
//! `runners.update` / `runners.remove` refuse a managed account with `account_native_only`.
//!
//! **Sign-in ships switched off.** `brand.json`'s `accounts.managedLogin` lists the CLI types for
//! which "add account → sign in" is offered, and the template's list is empty (plan §5.7): no
//! subscription sign-in is enabled until the vendors' terms have been read. API-key and local
//! accounts, and every installed CLI registered unmanaged, work without it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::model::{AccountOptions, Price, Tools};
use crate::runtime::cancel::Cancel;
use crate::runtime::runners::{self, CliRunner, HttpRunner, Runner, RunnerError};
use crate::runtime::{RuntimeContext, SharedRuntime};

/// How long a sign-in may take before its CLI is stopped (plan §5.3).
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a status or sign-out question may take.
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
/// One line of a sign-in's output, as the window gets it.
const LINE_MAX: usize = 2_000;
/// Prices one account may hold.
const PRICES_MAX: usize = 200;
/// How many models one account may list.
const MODELS_MAX: usize = 200;
/// The claude CLI's documented aliases for its latest models (`claude --help`, `--model`): it has no
/// way to list its models, and the aliases stay right as models are released.
const CLAUDE_ALIASES: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

/// Why an account command failed. `code` is what the settings window branches on.
#[derive(Debug)]
pub enum AccountError {
    NotFound,
    /// The provider's sign-in is not offered by this build (`accounts.managedLogin`).
    LoginNotOffered,
    /// Only one sign-in at a time: codex's browser login listens on one fixed port.
    SignInBusy,
    /// What was sent cannot be an account; the text says why.
    Rejected(String),
    /// The account's directory could not be made, checked or removed; nothing ran.
    DirUnavailable(String),
    Runner(RunnerError),
    Failed(String),
}

impl AccountError {
    pub fn code(&self) -> &'static str {
        match self {
            AccountError::NotFound => "ACCOUNT_NOT_FOUND",
            AccountError::LoginNotOffered => "ACCOUNT_LOGIN_NOT_OFFERED",
            AccountError::SignInBusy => "ACCOUNT_SIGN_IN_BUSY",
            AccountError::Rejected(_) => "ACCOUNT_REJECTED",
            AccountError::DirUnavailable(_) => "ACCOUNT_DIR_UNAVAILABLE",
            AccountError::Runner(RunnerError::NativeDenied) => "NATIVE_DENIED",
            AccountError::Runner(RunnerError::NativeConfirmRequired) => "NATIVE_CONFIRM_REQUIRED",
            AccountError::Runner(RunnerError::SecretStoreUnavailable { .. }) => {
                "SECRET_STORE_UNAVAILABLE"
            }
            AccountError::Runner(RunnerError::NotFound) => "ACCOUNT_NOT_FOUND",
            AccountError::Runner(_) | AccountError::Failed(_) => "ACCOUNT_FAILED",
        }
    }

    /// The sentence the window shows. A runner error's operator detail stays in the log.
    pub fn message(&self) -> String {
        match self {
            AccountError::NotFound => "계정을 찾을 수 없습니다.".into(),
            AccountError::LoginNotOffered => {
                "이 앱은 아직 이 서비스의 로그인을 제공하지 않습니다. API 키 계정을 쓰거나, 설치된 CLI 를 그대로 등록하세요.".into()
            }
            AccountError::SignInBusy => "다른 계정의 로그인이 진행 중입니다. 끝난 뒤 다시 시도하세요.".into(),
            AccountError::Rejected(why) | AccountError::DirUnavailable(why) => why.clone(),
            AccountError::Runner(e) => e.message(),
            AccountError::Failed(_) => "계정 작업을 마치지 못했습니다. 활동 로그에서 자세한 내용을 확인하세요.".into(),
        }
    }
}

impl From<RunnerError> for AccountError {
    fn from(e: RunnerError) -> Self {
        match e {
            RunnerError::NotFound => AccountError::NotFound,
            other => AccountError::Runner(other),
        }
    }
}

/// What the settings window sends to add an account. The billing kind is not in it: it is derived.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddAccount {
    /// A runner type: `claude`, `codex`, `gemini` (a managed CLI account), or an HTTP preset
    /// (`anthropic`, `openai-compat`, `ollama`, `lmstudio`, …).
    pub provider: String,
    pub name: String,
    /// HTTP accounts: the server's address; the preset's when absent.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// An API key. For a CLI account it becomes the provider's key variable (a pay-per-use
    /// account); without one a CLI account signs in with the vendor's CLI.
    #[serde(default)]
    pub credential: Option<String>,
}

/// One line of a sign-in, for the window that asked (`accounts-sign-in`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInEvent {
    pub account_id: String,
    /// `running` while the CLI is talking, then `done` or `failed`.
    pub state: &'static str,
    pub text: String,
}

/// The variable a CLI account's API key goes in.
fn credential_variable(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("ANTHROPIC_API_KEY"),
        "codex" => Some("OPENAI_API_KEY"),
        "gemini" => Some("GEMINI_API_KEY"),
        _ => None,
    }
}

fn clean_text(value: Option<&str>, what: &str, max: usize) -> Result<Option<String>, AccountError> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if value.chars().count() > max || value.chars().any(char::is_control) {
        return Err(AccountError::Rejected(format!(
            "{what} 값을 쓸 수 없습니다."
        )));
    }
    Ok(Some(value.to_string()))
}

/// Adds an account. A CLI provider becomes a **managed** runner with its own directory; an HTTP
/// provider an ordinary HTTP runner holding the key. Answers the stored runner.
pub async fn add(ctx: &SharedRuntime, input: AddAccount) -> Result<Runner, AccountError> {
    add_with(ctx, input, &super::managed_login_offered, &|binary| {
        crate::runtime::probe::locate(binary).into_iter().next()
    })
    .await
}

/// [`add`] with the sign-in gate and the CLI lookup given, so a test can use a fake CLI.
pub(crate) async fn add_with(
    ctx: &SharedRuntime,
    input: AddAccount,
    offered: &(dyn Fn(&str) -> bool + Sync),
    locate: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<Runner, AccountError> {
    let name = clean_text(Some(&input.name), "이름", 200)?
        .ok_or_else(|| AccountError::Rejected("표시 이름을 적으십시오.".into()))?;
    let credential = clean_text(input.credential.as_deref(), "API 키", 8 * 1024)?;
    let runner = if let Some(preset) = runners::http_preset(&input.provider) {
        let endpoint = clean_text(input.endpoint.as_deref(), "주소", 2_048)?;
        // `openai-compat` is any server the user names; its preset is only one such server that
        // detection looks for, not a default address.
        if endpoint.is_none() && preset.r#type == "openai-compat" {
            return Err(AccountError::Rejected("서버 주소를 적으세요.".into()));
        }
        let endpoint = endpoint.unwrap_or_else(|| preset.base_url.to_string());
        Runner::Http(HttpRunner {
            id: uuid::Uuid::new_v4().to_string(),
            r#type: preset.r#type.to_string(),
            name,
            base_url: endpoint,
            api_key: credential,
            models: Vec::new(),
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        })
    } else if let Some(preset) = runners::cli_preset(&input.provider) {
        let variable = credential_variable(preset.r#type).ok_or_else(|| {
            AccountError::Rejected(
                "앱이 관리하는 계정은 Claude Code·Codex·Gemini CLI 만 만들 수 있습니다.".into(),
            )
        })?;
        if input.endpoint.is_some() {
            return Err(AccountError::Rejected(
                "CLI 계정에는 주소를 지정하지 않습니다.".into(),
            ));
        }
        // A subscription account signs in with the vendor's CLI, which ships switched off.
        if credential.is_none() && !offered(preset.r#type) {
            return Err(AccountError::LoginNotOffered);
        }
        let binary = locate(preset.binary).ok_or_else(|| {
            AccountError::Rejected("이 컴퓨터에서 이 CLI 를 찾지 못했습니다.".into())
        })?;
        Runner::Cli(CliRunner {
            id: uuid::Uuid::new_v4().to_string(),
            r#type: preset.r#type.to_string(),
            name,
            binary,
            args_template: preset.args_template.iter().map(|s| s.to_string()).collect(),
            stdin_mode: preset.stdin_mode.to_string(),
            models: Vec::new(),
            cwd_required: preset.cwd_required,
            env: credential
                .map(|key| (variable.to_string(), key))
                .into_iter()
                .collect(),
            native_session: preset.native_session.as_ref().map(Into::into),
            default_effort: None,
            default_mode: None,
            account: Some(AccountOptions {
                managed: true,
                ..Default::default()
            }),
            account_dir: None,
        })
    } else {
        return Err(AccountError::Rejected("알 수 없는 서비스입니다.".into()));
    };
    let _write = runners::write_lock().await;
    let stored =
        runners::add_runner_locked(ctx, crate::runtime::origins::BUNDLED_ORIGIN, runner).await?;
    drop(_write);
    // Read back through `load`, which derives the account's directory.
    find(ctx.as_ref(), stored.id()).await
}

/// An HTTP account with no models gets the ones its server lists, asked with its key — after the
/// add, so only an address that has passed `runners::vet` is sent the key. A server that does not
/// answer leaves the list empty, as it was.
pub async fn fill_models(ctx: &dyn RuntimeContext, runner: Runner) -> Runner {
    let Runner::Http(http) = &runner else {
        return runner;
    };
    if !http.models.is_empty() {
        return runner;
    }
    let models = match crate::runtime::probe::http_models(http).await {
        Ok(models) if !models.is_empty() => models,
        _ => return runner,
    };
    let _write = runners::write_lock().await;
    let Ok(mut list) = runners::load(ctx).await else {
        return runner;
    };
    let Some(Runner::Http(stored)) = list.iter_mut().find(|r| r.id() == runner.id()) else {
        return runner;
    };
    stored.models = models;
    let updated = Runner::Http(stored.clone());
    match runners::save(ctx, &list).await {
        Ok(()) => updated,
        Err(_) => runner,
    }
}

async fn find(ctx: &dyn RuntimeContext, id: &str) -> Result<Runner, AccountError> {
    Ok(runners::find(ctx, id).await?)
}

/// A managed CLI account, or the reason it cannot sign in.
fn managed_cli(runner: Runner) -> Result<CliRunner, AccountError> {
    match runner {
        Runner::Cli(cli) if cli.account.as_ref().is_some_and(|a| a.managed) => Ok(cli),
        _ => Err(AccountError::Rejected(
            "앱이 관리하는 CLI 계정만 로그인할 수 있습니다.".into(),
        )),
    }
}

/// The CLI's own sign-in and sign-out arguments (plan §5.3). No method flag is passed: every
/// sign-in method the CLI offers stays available. Gemini CLI has no login command — its sign-in
/// is ACP `authenticate` in a session — so it has none here.
fn login_args(runner_type: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match runner_type {
        "claude" => Some((&["auth", "login"], &["auth", "logout"])),
        "codex" => Some((&["login"], &["logout"])),
        _ => None,
    }
}

/// A child of the account's CLI with the account's environment, as every spawn site builds one.
fn account_command(
    cli: &CliRunner,
    args: &[&str],
    cwd: &Path,
) -> Result<tokio::process::Command, AccountError> {
    let mut cmd = crate::runtime::shellenv::command_for(Path::new(&cli.binary));
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    crate::runtime::shellenv::apply(&mut cmd, &cli.env);
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    super::spawn_env(cli)
        .map_err(AccountError::DirUnavailable)?
        .apply(&mut cmd);
    Ok(cmd)
}

/// A scratch folder of the app's for a sign-in to run in, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(ctx: &dyn RuntimeContext) -> Result<Scratch, AccountError> {
        let data = crate::runtime::picked::app_data_dir(ctx)
            .ok_or_else(|| AccountError::Failed("no data directory".into()))?;
        let dir = data
            .join("accounts-login")
            .join(uuid::Uuid::new_v4().to_string());
        crate::storage::create_private_dir(&dir)
            .map_err(|e| AccountError::Failed(e.to_string()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a window may be shown of a CLI's line: no control characters (an escape sequence cannot
/// redraw the settings window), bounded.
fn printable(line: &str) -> String {
    line.chars()
        .filter(|c| !c.is_control() || *c == '\t')
        .take(LINE_MAX)
        .collect()
}

/// The sign-in that is running, app-wide, and how to stop it.
fn running() -> std::sync::MutexGuard<'static, Option<(String, Cancel)>> {
    static RUNNING: OnceLock<Mutex<Option<(String, Cancel)>>> = OnceLock::new();
    RUNNING
        .get_or_init(Default::default)
        .lock()
        .expect("sign-in lock")
}

/// Signs a managed account in with its CLI (`claude auth login`, `codex login`): the account's
/// environment, the app's scratch folder, its output to `sink` line by line, stopped with its
/// process group on [`cancel_sign_in`] or after ten minutes. Then reads the status. Answers
/// whether the account is signed in.
pub async fn sign_in(
    ctx: &dyn RuntimeContext,
    id: &str,
    sink: &mut (dyn FnMut(SignInEvent) + Send),
) -> Result<bool, AccountError> {
    sign_in_with(ctx, id, sink, &super::managed_login_offered).await
}

pub(crate) async fn sign_in_with(
    ctx: &dyn RuntimeContext,
    id: &str,
    sink: &mut (dyn FnMut(SignInEvent) + Send),
    offered: &(dyn Fn(&str) -> bool + Sync),
) -> Result<bool, AccountError> {
    let cli = managed_cli(find(ctx, id).await?)?;
    if !offered(&cli.r#type) {
        return Err(AccountError::LoginNotOffered);
    }
    let (login, _) = login_args(&cli.r#type).ok_or(AccountError::LoginNotOffered)?;
    super::quota::invalidate(id);
    let cancel = Cancel::new();
    {
        let mut slot = running();
        if slot.is_some() {
            return Err(AccountError::SignInBusy);
        }
        *slot = Some((id.to_string(), cancel.clone()));
    }
    struct Release(String);
    impl Drop for Release {
        fn drop(&mut self) {
            *running() = None;
            // Sessions started during sign-in still belonged to the previous credentials.
            super::quota::invalidate(&self.0);
        }
    }
    let _release = Release(id.to_string());

    let scratch = Scratch::new(ctx)?;
    let mut child = account_command(&cli, login, &scratch.0)?
        .spawn()
        .map_err(|e| AccountError::Failed(format!("spawn {}: {e}", cli.binary)))?;
    let event = |state: &'static str, text: String| SignInEvent {
        account_id: id.to_string(),
        state,
        text,
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);

    let deadline = tokio::time::sleep(LOGIN_TIMEOUT);
    tokio::pin!(deadline);
    let mut open = true;
    let outcome = loop {
        tokio::select! {
            line = rx.recv(), if open => match line {
                Some(line) => sink(event("running", printable(&line))),
                None => open = false,
            },
            status = child.wait(), if !open => break status.map(|s| s.success()).unwrap_or(false),
            _ = cancel.cancelled() => {
                stop(&mut child).await;
                sink(event("failed", "로그인을 취소했습니다.".into()));
                return Ok(false);
            }
            _ = &mut deadline => {
                stop(&mut child).await;
                sink(event("failed", "로그인이 10분 안에 끝나지 않아 멈췄습니다.".into()));
                return Ok(false);
            }
        }
    };
    let signed_in = status(ctx, id).await?.unwrap_or(false);
    let (state, text) = match (outcome, signed_in) {
        (_, true) => ("done", "로그인했습니다."),
        (true, false) => ("failed", "CLI 는 끝났지만 로그인을 확인하지 못했습니다."),
        (false, false) => ("failed", "로그인하지 못했습니다."),
    };
    sink(event(state, text.into()));
    Ok(signed_in)
}

/// Stops a child and every process it started.
async fn stop(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: killpg with the group the child leads (`process_group(0)`); no memory involved.
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

/// Stops the sign-in of `id`, if it is the one running. Answers whether one was.
pub fn cancel_sign_in(id: &str) -> bool {
    match running().as_ref() {
        Some((running_id, cancel)) if running_id == id => {
            cancel.cancel();
            true
        }
        _ => false,
    }
}

/// Runs one short question of the account's CLI and answers `(exit ok, stdout)`, or `None` when it
/// could not be run or did not answer in time.
async fn ask_cli(
    ctx: &dyn RuntimeContext,
    cli: &CliRunner,
    args: &[&str],
) -> Result<Option<(bool, String)>, AccountError> {
    let scratch = Scratch::new(ctx)?;
    let mut cmd = account_command(cli, args, &scratch.0)?;
    let Ok(Ok(out)) = tokio::time::timeout(STATUS_TIMEOUT, cmd.output()).await else {
        return Ok(None);
    };
    Ok(Some((
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )))
}

/// Whether a managed account is signed in, read from its CLI (plan §5.3), and remembered for the
/// projection's `signedIn`. `None` when it cannot be known — an unmanaged runner (the user's own
/// CLI and configuration, which the app does not read), or a CLI that did not answer.
pub async fn status(ctx: &dyn RuntimeContext, id: &str) -> Result<Option<bool>, AccountError> {
    let runner = find(ctx, id).await?;
    let Runner::Cli(cli) = runner else {
        return Ok(None);
    };
    if !cli.account.as_ref().is_some_and(|a| a.managed) {
        return Ok(None);
    }
    // A pay-per-use account's credential is its key.
    let keys: Vec<&str> = cli.env.keys().map(String::as_str).collect();
    let metered = super::model::billing_kind(super::model::BillingInput::Cli { env_keys: &keys })
        == Ok(super::model::BillingKind::Metered);
    let known = if metered {
        Some(true)
    } else {
        match cli.r#type.as_str() {
            // `claude auth status --json`: exit 0 and an `authMethod`, and the directory it reports
            // (when it reports one) must be this account's.
            "claude" => ask_cli(ctx, &cli, &["auth", "status", "--json"])
                .await?
                .map(|(ok, out)| {
                    let body: serde_json::Value =
                        serde_json::from_str(out.trim()).unwrap_or_default();
                    let method = body["authMethod"]
                        .as_str()
                        .is_some_and(|m| !m.is_empty() && m != "none");
                    let dir_ok = match body["configDirectory"].as_str() {
                        Some(reported) => super::effective_config_dir(&cli)
                            .is_none_or(|expected| expected == Path::new(reported)),
                        None => true,
                    };
                    ok && method && dir_ok
                }),
            // `codex login status`: its exit codes are not documented; 0 is read as signed in.
            "codex" => ask_cli(ctx, &cli, &["login", "status"])
                .await?
                .map(|(ok, _)| ok),
            // Gemini CLI keeps its login in `.gemini/oauth_creds.json` (inferred; plan §5.3).
            "gemini" => super::effective_config_dir(&cli)
                .map(|dir| dir.join(".gemini").join("oauth_creds.json").is_file()),
            _ => None,
        }
    };
    super::set_signed_in(id, known);
    if known == Some(false) {
        super::quota::invalidate(id);
    }
    Ok(known)
}

/// Removes an account (plan §5.3). A managed one is signed out with its CLI (best effort), its
/// directory deleted — re-derived from the id and refused if it is not a real directory of this
/// account under `<data>/accounts/`, in which case the record stays — then its record and its
/// sealed values go, as `runners.remove` does for any runner.
pub async fn remove(ctx: &dyn RuntimeContext, id: &str) -> Result<(), AccountError> {
    // A sign-in still writing into the directory would leave a login no record names: stop it and
    // let the window ask again once it has ended.
    if cancel_sign_in(id) {
        return Err(AccountError::SignInBusy);
    }
    let _write = runners::write_lock().await;
    let runner = find(ctx, id).await?;
    not_app_run(&runner)?;
    if let Runner::Cli(cli) = &runner {
        if cli.account.as_ref().is_some_and(|a| a.managed) {
            // An override belongs to the user and may be shared with another account.
            if let Some((_, logout)) =
                login_args(&cli.r#type).filter(|_| !super::has_config_override(cli))
            {
                if let Err(e) = ask_cli(ctx, cli, logout).await {
                    eprintln!("[relay] 계정 로그아웃을 건너뜁니다 ({id}): {}", e.message());
                }
            }
            remove_directory(cli)?;
        }
    }
    runners::remove_runner_locked(ctx, id).await?;
    super::set_signed_in(id, None);
    Ok(())
}

#[cfg(unix)]
fn remove_directory(cli: &CliRunner) -> Result<(), AccountError> {
    let refused =
        || AccountError::DirUnavailable("계정 폴더를 확인할 수 없어 삭제하지 않았습니다.".into());
    let Some(dir) = cli.account_dir.as_deref() else {
        return Ok(());
    };
    let id = super::identity::AccountId::parse(&cli.id).map_err(|_| refused())?;
    let data = dir
        .parent()
        .and_then(Path::parent)
        .filter(|d| id.directory(d) == dir)
        .ok_or_else(refused)?;
    super::templates::remove(data, &id)
        .map(|_| ())
        .map_err(|e| {
            eprintln!("[relay] 계정 폴더를 지우지 않았습니다 ({}): {e}", cli.id);
            refused()
        })
}

#[cfg(not(unix))]
fn remove_directory(_cli: &CliRunner) -> Result<(), AccountError> {
    Ok(())
}

/// A runner whose server the app runs (`managed_http`): its module alone adds, changes and removes
/// its record, which says what is sent to that server.
fn not_app_run(runner: &Runner) -> Result<(), AccountError> {
    if crate::runtime::managed_http::is_managed(runner) {
        return Err(AccountError::Rejected("앱이 관리하는 에이전트라 여기서 변경하거나 삭제할 수 없습니다.".into()));
    }
    Ok(())
}

/// A display label only: preserve credentials, account directory, models, defaults and live quota.
pub async fn set_name(
    ctx: &dyn RuntimeContext,
    id: &str,
    name: &str,
) -> Result<Runner, AccountError> {
    let name = clean_text(Some(name), "표시 이름", 200)?
        .ok_or_else(|| AccountError::Rejected("표시 이름을 적으십시오.".into()))?;
    let _write = runners::write_lock().await;
    let mut list = runners::load(ctx).await.map_err(AccountError::Failed)?;
    let runner = list
        .iter_mut()
        .find(|runner| runner.id() == id)
        .ok_or(AccountError::NotFound)?;
    not_app_run(runner)?;
    match runner {
        Runner::Cli(cli) => cli.name = name,
        Runner::Http(http) => http.name = name,
    }
    let updated = runner.clone();
    runners::save(ctx, &list).await?;
    Ok(updated)
}

/// Replace only an HTTP account's credential; the editor never reads the old key back.
pub async fn set_credential(ctx: &dyn RuntimeContext, id: &str, credential: &str) -> Result<Runner, AccountError> {
    let credential = clean_text(Some(credential), "API 키", 8 * 1024)?
        .ok_or_else(|| AccountError::Rejected("새 API 키를 입력하십시오.".into()))?;
    let _write = runners::write_lock().await;
    let mut stored = runners::load(ctx).await.map_err(AccountError::Failed)?;
    let runner = stored.iter_mut().find(|runner| runner.id() == id).ok_or(AccountError::NotFound)?;
    // The key of a server the app runs is made at each launch and never stored.
    not_app_run(runner)?;
    let Runner::Http(http) = runner else {
        return Err(AccountError::Rejected("CLI 계정의 키는 환경변수에서 변경하십시오.".into()));
    };
    http.api_key = Some(credential);
    let updated = runner.clone();
    runners::save(ctx, &stored).await?;
    super::quota::invalidate(id);
    Ok(updated)
}

/// Changes one stored account under the write lock.
async fn edit(
    ctx: &dyn RuntimeContext,
    id: &str,
    change: impl FnOnce(&mut AccountOptions),
) -> Result<Runner, AccountError> {
    let _write = runners::write_lock().await;
    let mut list = runners::load(ctx).await.map_err(AccountError::Failed)?;
    let runner = list
        .iter_mut()
        .find(|r| r.id() == id)
        .ok_or(AccountError::NotFound)?;
    let slot = match runner {
        Runner::Cli(c) => &mut c.account,
        Runner::Http(h) => &mut h.account,
    };
    let mut account = slot.clone().unwrap_or_default();
    change(&mut account);
    *slot = (account != AccountOptions::default()).then_some(account);
    let updated = runner.clone();
    runners::save(ctx, &list).await?;
    Ok(updated)
}

/// The tools switch of an account (plan §2.2): read only for OpenAI-compatible servers whose
/// support cannot be detected.
pub async fn set_tools(
    ctx: &dyn RuntimeContext,
    id: &str,
    tools: Tools,
) -> Result<Runner, AccountError> {
    not_app_run(&find(ctx, id).await?)?;
    edit(ctx, id, |a| a.tools = Some(tools)).await
}

/// The prices the user entered for an account's models, in US dollars per million tokens (plan
/// §5.6). Replaces the whole set; there is no built-in price list.
pub async fn set_prices(
    ctx: &dyn RuntimeContext,
    id: &str,
    prices: BTreeMap<String, Price>,
) -> Result<Runner, AccountError> {
    if prices.len() > PRICES_MAX {
        return Err(AccountError::Rejected(format!(
            "가격은 {PRICES_MAX}개까지 적을 수 있습니다."
        )));
    }
    for (model, price) in &prices {
        let model_ok = !model.trim().is_empty()
            && model.chars().count() <= 128
            && !model.chars().any(char::is_control);
        let price_ok = [price.in_per_m_tok, price.out_per_m_tok]
            .iter()
            .all(|p| p.is_finite() && *p >= 0.0 && *p <= 1_000_000.0);
        if !model_ok || !price_ok {
            return Err(AccountError::Rejected(
                "모델 이름이나 가격을 쓸 수 없습니다.".into(),
            ));
        }
    }
    edit(ctx, id, |a| a.prices = prices).await
}

/// The models an account could be asked for, for the settings window's model chooser: what its
/// server lists (asked with its key), what its CLI answers when it can list them, and for claude
/// the documented aliases. Empty when nothing can be asked — the chooser takes typed names too.
pub async fn models(ctx: &dyn RuntimeContext, id: &str) -> Result<Vec<String>, AccountError> {
    let runner = find(ctx, id).await?;
    Ok(match &runner {
        // What the module installed; asking would start its server just to hear the same name.
        Runner::Http(http) if crate::runtime::managed_http::is_managed(&runner) => http.models.clone(),
        Runner::Http(http) => crate::runtime::probe::http_models(http)
            .await
            .unwrap_or_default(),
        Runner::Cli(cli) => {
            let mut list: Vec<String> = match cli.r#type.as_str() {
                "claude" => CLAUDE_ALIASES.iter().map(|m| m.to_string()).collect(),
                _ => Vec::new(),
            };
            for model in runners::models_of(ctx, id).await.unwrap_or_default() {
                if !list.contains(&model) {
                    list.push(model);
                }
            }
            list
        }
    })
}

/// The models an account offers to conversations, in the order given. Replaces the whole list; an
/// empty list leaves the choice to the agent's own default.
pub async fn set_models(
    ctx: &dyn RuntimeContext,
    id: &str,
    models: Vec<String>,
) -> Result<Runner, AccountError> {
    let mut list: Vec<String> = Vec::new();
    for model in &models {
        let model = model.trim();
        // A leading `-` would be read as an option of the CLI the name is handed to (S-12).
        if model.is_empty()
            || model.starts_with('-')
            || model.chars().count() > 128
            || model.chars().any(char::is_control)
        {
            return Err(AccountError::Rejected("모델 이름을 쓸 수 없습니다.".into()));
        }
        if !list.iter().any(|m| m == model) {
            list.push(model.to_string());
        }
    }
    if list.len() > MODELS_MAX {
        return Err(AccountError::Rejected(format!(
            "모델은 {MODELS_MAX}개까지 선택할 수 있습니다."
        )));
    }
    let _write = runners::write_lock().await;
    let mut stored = runners::load(ctx).await.map_err(AccountError::Failed)?;
    let runner = stored
        .iter_mut()
        .find(|r| r.id() == id)
        .ok_or(AccountError::NotFound)?;
    not_app_run(runner)?;
    match runner {
        Runner::Cli(c) => c.models = list,
        Runner::Http(h) => h.models = list,
    }
    let updated = runner.clone();
    runners::save(ctx, &stored).await?;
    Ok(updated)
}

/// Where a new conversation on a CLI account starts when nothing is picked for it: its thinking
/// effort and its permission mode. `None` or blank leaves it to the CLI. A bypass-type mode still
/// passes this computer's confirmation when a conversation starts in it.
pub async fn set_defaults(
    ctx: &dyn RuntimeContext,
    id: &str,
    effort: Option<String>,
    mode: Option<String>,
) -> Result<Runner, AccountError> {
    set_defaults_with_model(ctx, id, effort, mode, None).await
}

pub async fn set_defaults_with_model(
    ctx: &dyn RuntimeContext,
    id: &str,
    effort: Option<String>,
    mode: Option<String>,
    model: Option<String>,
) -> Result<Runner, AccountError> {
    let clean = |value: Option<String>| -> Result<Option<String>, AccountError> {
        let Some(value) = value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        else {
            return Ok(None);
        };
        // These become values of CLI options, as a model's name does (S-12).
        if value.starts_with('-')
            || value.chars().count() > 64
            || value.chars().any(char::is_control)
        {
            return Err(AccountError::Rejected("기본값을 쓸 수 없습니다.".into()));
        }
        Ok(Some(value))
    };
    let (effort, mode) = (clean(effort)?, clean(mode)?);
    let model = model.map(|model| {
        let model = model.trim().to_string();
        if !model.is_empty() && crate::runtime::ids::ModelName::parse(&model).is_err() {
            return Err(AccountError::Rejected("기본 모델 이름을 쓸 수 없습니다.".into()));
        }
        Ok((!model.is_empty()).then_some(model))
    }).transpose()?;
    let _write = runners::write_lock().await;
    let mut stored = runners::load(ctx).await.map_err(AccountError::Failed)?;
    let runner = stored
        .iter_mut()
        .find(|r| r.id() == id)
        .ok_or(AccountError::NotFound)?;
    match runner {
        Runner::Cli(cli) => {
            cli.default_effort = effort;
            cli.default_mode = mode;
        }
        Runner::Http(http) => {
            // The modes the tool gate tells apart (`ToolGate::unasked`); the same list as a
            // conversation's `set-mode` on an HTTP runner takes.
            if effort.is_some()
                || mode
                    .as_deref()
                    .is_some_and(|mode| !matches!(mode, "default" | "plan" | "acceptEdits" | "autoEdit" | "bypassPermissions"))
            {
                return Err(AccountError::Rejected(
                    "HTTP 계정의 기본 권한은 기본·계획·파일 편집 허용·전체 허용만 쓸 수 있습니다.".into(),
                ));
            }
            http.account.get_or_insert_with(Default::default).default_mode = mode;
        }
    }
    if let Some(model) = model {
        runner.account_mut().get_or_insert_with(Default::default).default_model = model;
    }
    let updated = runner.clone();
    runners::save(ctx, &stored).await?;
    Ok(updated)
}

/// One editor entry. An omitted value preserves the previously stored value.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvEntry {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// Settings-only editor data. General account projections continue to mask these values.
pub async fn env_names(ctx: &dyn RuntimeContext, id: &str) -> Result<Vec<EnvEntry>, AccountError> {
    let stored = runners::load(ctx).await.map_err(AccountError::Failed)?;
    match stored
        .iter()
        .find(|r| r.id() == id)
        .ok_or(AccountError::NotFound)?
    {
        Runner::Cli(cli) => {
            let mut entries: Vec<_> = cli
                .env
                .iter()
                .map(|(name, value)| EnvEntry {
                    name: name.clone(),
                    value: Some(value.clone()),
                })
                .collect();
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(entries)
        }
        Runner::Http(_) => Ok(Vec::new()),
    }
}

/// Replaces the complete user environment. Only OS-invalid names and NUL values are rejected.
pub async fn set_env(
    ctx: &SharedRuntime,
    id: &str,
    entries: Vec<EnvEntry>,
) -> Result<Runner, AccountError> {
    let mut env: Vec<(String, Option<String>)> = Vec::new();
    for entry in entries {
        let name = entry.name;
        if super::environment::refused_key(&name, false)
            || entry
                .value
                .as_ref()
                .is_some_and(|value| value.contains('\0'))
        {
            return Err(AccountError::Rejected("환경변수 이름은 비어 있거나 =·NUL을 포함할 수 없으며 값에는 NUL을 넣을 수 없습니다.".into()));
        }
        if env.iter().any(|(other, _)| other == &name) {
            return Err(AccountError::Rejected(format!("{name} 이 두 번 있습니다.")));
        }
        env.push((name, entry.value));
    }
    runners::set_env(ctx, crate::runtime::origins::BUNDLED_ORIGIN, id, env)
        .await
        .map_err(|e| match e {
            // What was sent cannot be this account's environment; the text says why.
            runners::RunnerError::Rejected(why) => AccountError::Rejected(why),
            other => other.into(),
        })
}

/// Runs the account's own check (its CLI's version, its server's model list) and answers what it
/// said. This is the settings window on this computer, so the program's own words are shown —
/// the protocol's `runners.test` gives a page only a fixed sentence.
pub async fn test(ctx: &dyn RuntimeContext, id: &str) -> Result<(bool, String), AccountError> {
    let runner = find(ctx, id).await?;
    let result = crate::runtime::probe::test_runner(&runner).await;
    let detail: String = result.detail.trim().chars().take(2000).collect();
    Ok((result.ok, detail))
}

/// The projection the window shows for one account: the protocol's runner row.
pub fn view(runner: &Runner) -> serde_json::Value {
    runners::masked(runner)
}
