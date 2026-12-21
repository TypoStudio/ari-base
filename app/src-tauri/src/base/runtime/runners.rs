// Ported from desktop/src-tauri/src/runners.rs @ 1b877a8
// Runner catalog — types, store (runners.json), and default presets.
// Detection/test logic is separated into `probe.rs`.
//
// Changes from the original, all of them forced by the relay having no window:
//   - `AppHandle` → `&dyn RuntimeContext`. `config::runners_path(app)` is
//     `ctx.app_file(AppFile::Runners)`.
//   - `vault::{get,put,delete}(kind::RUNNER, …)` → `ctx.secrets()` under `SecretScope::App`.
//     App-wide on purpose (D8, design §2.1: "러너 비밀 값은 어느 서버에도 보내지 않는다") — this
//     is the one ported store that does *not* take a `deployment_id`.
//   - **The plaintext fallback is gone.** `store_secrets` used to leave a secret in `runners.json`
//     when the keychain refused (`runners.rs:371,378`); it now returns
//     [`RunnerError::SecretStoreUnavailable`] and writes nothing. This is a deliberate behaviour
//     change, required by RLY-1-2 / design §7.2 and flagged in `docs/relay-port-inventory.md`
//     §2(c) as the only one in the whole port.
//   - The native approval dialog that `commands.rs::approve_runner` used to put up with `rfd` is
//     `ctx.ui().confirm(..)`. `vet()` is untouched: it still decides *whether* to ask and composes
//     the exact text shown.
//   - `tauri::Url` → `url::Url`, and origin comparison goes through
//     [`origins::canonical_origin`], which is where `servers::origin_of` went.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

use crate::storage::secrets::{SecretError, SecretScope};

use super::config;
use super::context::{AppFile, RuntimeContext};
use super::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
use super::origins::canonical_origin;
use super::SharedRuntime;

/// Why a runner could not be stored.
///
/// A plain string everywhere else, because that is what every call site does with it. The one
/// distinction that has to survive is the credential store refusing: the desktop app answered that
/// by writing the secret into an owner-only file, and the relay answers it by refusing, so the
/// caller — and the test that proves no file holds the secret — needs to be able to tell that case
/// from an ordinary failure.
#[derive(Debug)]
pub enum RunnerError {
    /// The OS credential store could not take the secret. Nothing was written. Design §7.2:
    /// "보호된 키 저장소를 사용할 수 없으면 평문 비밀 저장으로 대체하지 않고 해당 기능을 중단한다".
    SecretStoreUnavailable {
        account: String,
        reason: String,
    },
    /// No dialog could be put up on this computer, so the approval this runner needs has not been
    /// asked for. Not a denial (RLY-3-1, design §8) — the caller says "대상 컴퓨터에서 확인 필요".
    NativeConfirmRequired,
    /// The dialog was shown and the person at this computer said no.
    NativeDenied,
    /// No runner with that id. Runners are app-wide (D8), so there is no per-server variant.
    NotFound,
    /// A refusal about **what the caller just sent** — a vetting failure: an empty binary, an
    /// environment variable that redirects execution, a base URL that is not a URL.
    ///
    /// Separate from [`RunnerError::Failed`] because its text is safe to answer with: it describes
    /// the submitted spec, which the page composing it already has. `Failed` is the opposite case —
    /// a filesystem or store error whose text names this machine — and is answered generically.
    Rejected(String),
    Failed(String),
    /// A managed account changed or removed from a page (plan P4 §5.3). Only this computer's
    /// settings window writes one: a removal signs its login out and deletes its directory, and an
    /// update could repoint it.
    NativeOnly,
}

impl RunnerError {
    /// The `command.rejected.code` this error travels as (§3.3).
    ///
    /// The three that a browser has to be able to tell apart are the two halves of the native
    /// confirmation — nobody to ask vs. asked and refused — and the credential store refusing,
    /// which is the one case where retrying changes nothing until the keychain is unlocked.
    pub fn code(&self) -> &'static str {
        match self {
            RunnerError::SecretStoreUnavailable { .. } => {
                super::protocol::reject::SECRET_STORE_UNAVAILABLE
            }
            RunnerError::NativeConfirmRequired => super::protocol::reject::NATIVE_CONFIRM_REQUIRED,
            RunnerError::NativeDenied => super::protocol::reject::NATIVE_DENIED,
            RunnerError::NotFound => super::protocol::reject::RUNNER_NOT_FOUND,
            RunnerError::Rejected(_) | RunnerError::Failed(_) => super::protocol::reject::RUNTIME,
            RunnerError::NativeOnly => super::protocol::reject::ACCOUNT_NATIVE_ONLY,
        }
    }

    /// What the **browser** is told. Not [`Display`], which is what the app's own log gets.
    ///
    /// The two are different on purpose, and the difference is design §5. `Display` interpolates
    /// the detail an operator needs — the credential-store account (`app/runner/<id>/<envKey>`),
    /// a tempfile path, the reason the keychain gave — and every one of those names something only
    /// this machine knows. The account is the sharp case: it ends in the *name of an environment
    /// variable*, which README §3.2 keeps off the wire even though the value is what is secret.
    ///
    /// So a sealed rejection carries a fixed sentence, except for [`RunnerError::Rejected`], whose
    /// text is about the spec the caller just sent and therefore discloses nothing new.
    pub fn message(&self) -> String {
        match self {
            RunnerError::SecretStoreUnavailable { .. } => {
                "대상 컴퓨터의 보호 저장소를 사용할 수 없어 아무것도 저장하지 않았습니다. 그 컴퓨터에서 키체인 잠금을 푼 뒤 다시 시도하세요."
                    .to_string()
            }
            RunnerError::NativeConfirmRequired
            | RunnerError::NativeDenied
            | RunnerError::NotFound
            | RunnerError::NativeOnly
            | RunnerError::Rejected(_) => self.to_string(),
            RunnerError::Failed(_) => {
                "에이전트를 저장하지 못했습니다. 대상 컴퓨터의 앱에서 자세한 내용을 확인하세요.".to_string()
            }
        }
    }
}

impl std::fmt::Display for RunnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunnerError::SecretStoreUnavailable { account, reason } => write!(
                f,
                "보호 저장소를 사용할 수 없어 에이전트 비밀 값을 저장하지 않았습니다 ({account}): {reason}"
            ),
            RunnerError::NativeConfirmRequired => write!(
                f,
                "이 에이전트는 대상 컴퓨터에서 확인해야 등록할 수 있습니다. 릴레이 앱이 실행 중인 컴퓨터에서 확인 창을 확인하세요."
            ),
            RunnerError::NativeDenied => write!(f, "대상 컴퓨터에서 등록을 거부했습니다."),
            RunnerError::NotFound => write!(f, "에이전트를 찾을 수 없습니다."),
            RunnerError::NativeOnly => write!(
                f,
                "이 계정은 앱이 관리하는 계정이라 이 컴퓨터의 설정 창에서만 변경하거나 삭제할 수 있습니다."
            ),
            RunnerError::Rejected(msg) | RunnerError::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for RunnerError {}

impl From<String> for RunnerError {
    fn from(msg: String) -> Self {
        RunnerError::Failed(msg)
    }
}

impl From<SecretError> for RunnerError {
    fn from(e: SecretError) -> Self {
        RunnerError::SecretStoreUnavailable {
            account: e.account,
            reason: e.reason,
        }
    }
}

impl From<RunnerError> for String {
    fn from(e: RunnerError) -> String {
        e.to_string()
    }
}

// ---------- Types ----------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Runner {
    Cli(CliRunner),
    Http(HttpRunner),
}

impl Runner {
    pub fn id(&self) -> &str {
        match self {
            Runner::Cli(r) => &r.id,
            Runner::Http(r) => &r.id,
        }
    }

    pub fn ensure_id(&mut self) {
        let id_empty = match self {
            Runner::Cli(r) => r.id.is_empty(),
            Runner::Http(r) => r.id.is_empty(),
        };
        if id_empty {
            let new_id = Uuid::new_v4().to_string();
            match self {
                Runner::Cli(r) => r.id = new_id,
                Runner::Http(r) => r.id = new_id,
            }
        }
    }
    /// The account fields of plan P4 §5.1, if any were stored.
    pub fn account(&self) -> Option<&super::accounts::model::AccountOptions> {
        match self {
            Runner::Cli(r) => r.account.as_ref(),
            Runner::Http(r) => r.account.as_ref(),
        }
    }

    pub(crate) fn account_mut(&mut self) -> &mut Option<super::accounts::model::AccountOptions> {
        match self {
            Runner::Cli(r) => &mut r.account,
            Runner::Http(r) => &mut r.account,
        }
    }

    /// An account the app made and keeps (plan P4 §5.3): only this computer's settings window
    /// changes or removes it.
    pub fn is_managed(&self) -> bool {
        self.account().is_some_and(|a| a.managed)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct NativeSessionSpec {
    /// Extra args appended after args_template on the first call (e.g. ["--output-format", "json"])
    #[serde(default)]
    pub init_args: Vec<String>,
    /// Used instead of args_template on resume calls (e.g. ["--resume", "{{sessionId}}", "-p", "--output-format", "json"])
    #[serde(default)]
    pub resume_args: Vec<String>,
    /// Key to extract session_id from the response JSON (1-level). None means session is not collected.
    #[serde(default)]
    pub session_id_json_path: Option<String>,
    /// Key to extract result text from the response JSON (1-level). None means the entire stdout is used as-is.
    #[serde(default)]
    pub result_json_path: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct CliRunner {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type")]
    pub r#type: String, // a `CLI_PRESETS` type, or "custom"
    pub name: String,
    pub binary: String,
    #[serde(default)]
    pub args_template: Vec<String>, // tokens: {{prompt}}, {{prompt_file}}, {{cwd}}, {{model}}
    #[serde(default = "default_stdin_mode")]
    pub stdin_mode: String, // "arg" | "stdin"
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default = "default_true")]
    pub cwd_required: bool,
    /// Passed as environment variables to the child process at runtime. PATH is inherited automatically.
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,
    /// Native session spec — when set, continues conversation via `--resume <id>` instead of re-sending the transcript.
    #[serde(default)]
    pub native_session: Option<NativeSessionSpec>,
    /// Thinking effort a conversation on this runner starts at (IST-111). A project's own default
    /// wins over it; None is the CLI's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Permission mode a new conversation on this runner starts in when the caller names none
    /// (IST-111). None is the CLI's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    /// The account fields of plan P4 §5.1 — managed, tools, output ceiling, prices. Absent is an
    /// unmanaged runner, which is what every runner stored before P4 is. Lane A reads and writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<super::accounts::model::AccountOptions>,
    /// A managed account's configuration directory, derived by `runners::load` from the id (plan
    /// §5.2) so that `accounts::spawn_env` needs no context at the spawn sites. Never stored. Lane A
    /// fills it; `None` until then.
    #[serde(skip)]
    pub account_dir: Option<std::path::PathBuf>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct HttpRunner {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type")]
    pub r#type: String, // "ollama" | "lmstudio" | "llamacpp" | "jan" | "localai" | "vllm" | "llamafile" | "koboldcpp" | "mlx-lm" | "oobabooga" | "openai-compat"
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    /// The account fields of plan P4 §5.1, as on [`CliRunner::account`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<super::accounts::model::AccountOptions>,
    /// The Unix socket a server the app runs answers on, set by `managed_http::live` for one call
    /// and nowhere else: never read from a page, never stored, never projected.
    #[serde(skip)]
    pub socket: Option<std::path::PathBuf>,
    /// The name every request gives the model, set by `managed_http::live` the same way: a server
    /// the app runs that knows its one model by another name than the record's.
    #[serde(skip)]
    pub served_model: Option<String>,
    /// Top-level fields every request carries, set by `managed_http::live` the same way: what a
    /// server the app runs needs to serve the model named (llama.cpp's `lora`, say).
    #[serde(skip)]
    pub served_body: Option<serde_json::Map<String, serde_json::Value>>,
}

fn default_stdin_mode() -> String {
    "stdin".to_string()
}
fn default_true() -> bool {
    true
}

// ---------- Presets (used for detection + default registration) ----------

/// The `native_session` half of a preset, in a form a `const` can hold.
#[derive(Clone, Debug)]
pub struct NativeSessionPreset {
    pub init_args: &'static [&'static str],
    pub resume_args: &'static [&'static str],
    pub session_id_json_path: Option<&'static str>,
    pub result_json_path: Option<&'static str>,
}

impl From<&NativeSessionPreset> for NativeSessionSpec {
    fn from(p: &NativeSessionPreset) -> Self {
        NativeSessionSpec {
            init_args: p.init_args.iter().map(|s| s.to_string()).collect(),
            resume_args: p.resume_args.iter().map(|s| s.to_string()).collect(),
            session_id_json_path: p.session_id_json_path.map(|s| s.to_string()),
            result_json_path: p.result_json_path.map(|s| s.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CliPreset {
    pub r#type: &'static str,
    pub display_name: &'static str,
    pub binary: &'static str,
    pub stdin_mode: &'static str,
    pub args_template: &'static [&'static str],
    pub cwd_required: bool,
    /// Set for the CLIs that can continue a conversation by id rather than by replaying it.
    pub native_session: Option<NativeSessionPreset>,
}

pub const CLI_PRESETS: &[CliPreset] = &[
    CliPreset {
        r#type: "claude",
        display_name: "Claude Code",
        binary: "claude",
        stdin_mode: "stdin",
        args_template: &["-p"],
        cwd_required: true,
        // `claude --output-format json` answers with { result, session_id, ... }, and the id it
        // hands back is what `--resume` takes, so a follow-up turn costs one flag instead of a
        // replay of the whole transcript. Previously supplied by the settings page; it belongs
        // here, with the rest of the command line the shell decides.
        native_session: Some(NativeSessionPreset {
            init_args: &["--output-format", "json"],
            resume_args: &["--resume", "{{sessionId}}", "-p", "--output-format", "json"],
            session_id_json_path: Some("session_id"),
            result_json_path: Some("result"),
        }),
    },
    CliPreset {
        r#type: "codex",
        display_name: "OpenAI Codex CLI",
        binary: "codex",
        // S-36 (plan P4 §3.4): `codex exec` reads the prompt from stdin when no PROMPT is given
        // (`--help`, 0.160.0), so it never stands in argv where another local user's `ps` reads it.
        stdin_mode: "stdin",
        args_template: &["exec", "--cd", "{{cwd}}"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "gemini",
        display_name: "Gemini CLI",
        binary: "gemini",
        stdin_mode: "stdin",
        args_template: &["-p"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // Google's agent CLI, which ships as `agy` rather than under the Gemini name (RLY-5-98).
        // Added beside `gemini` rather than replacing it: the Gemini CLI is still its own binary
        // and still installed, so a runner registered against it must keep working.
        //
        // S-36 (plan P4 §3.4): the prompt on stdin, never in argv. `--input-format stream-json`
        // (agy 1.1.15 and later; "Headless mode", antigravity.google/docs/cli/headless) reads one
        // `{"event":"user","message":{"content":…}}` line per turn from stdin, needs
        // `--output-format stream-json` (which `agy_stream::stream_args` makes of `json`), and ends
        // the session when stdin closes; `transports::cli` writes the line. Run against agy 1.5.13:
        // the answer's `result` event carries `{ conversation_id, response }`, and
        // `--conversation <id>` with the next line continues it (`num_turns` 2, the earlier word
        // quoted back). The plain-text stdin form is not documented: `-p` with the prompt on stdin
        // printed the help (1.1.25).
        r#type: "antigravity",
        display_name: "Antigravity (agy)",
        binary: "agy",
        stdin_mode: "stdin",
        args_template: &["--input-format", "stream-json"],
        cwd_required: true,
        native_session: Some(NativeSessionPreset {
            init_args: &["--output-format", "json"],
            resume_args: &[
                "--conversation",
                "{{sessionId}}",
                "--input-format",
                "stream-json",
                "--output-format",
                "json",
            ],
            session_id_json_path: Some("conversation_id"),
            result_json_path: Some("response"),
        }),
    },
    CliPreset {
        // S-36: the prompt stays in argv, where another local user's `ps` reads it — Cursor's own
        // docs (cursor.com/docs/cli/reference/parameters, …/cli/headless) name only the positional
        // `prompt`, with no stdin or file form, and the CLI is closed source. So the runner says so:
        // `promptInArgv` on its row (the settings window's badge), the confirm window's sentence,
        // and `instructions_unsupported` (`sessions::prompt_only_in_argv`).
        r#type: "cursor-agent",
        display_name: "Cursor Agent",
        binary: "cursor-agent",
        stdin_mode: "arg",
        args_template: &["{{prompt}}"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "aider",
        display_name: "Aider",
        binary: "aider",
        stdin_mode: "arg",
        // S-36 (plan P4 §3.4): the prompt by file — `{{prompt_file}}` is an owner-only file in the
        // turn's own folder (`transports::cli`), never the prompt itself in argv.
        args_template: &["--message-file", "{{prompt_file}}", "--yes"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "q",
        display_name: "Amazon Q Developer",
        binary: "q",
        // S-36: `q chat --no-interactive` with no INPUT reads the prompt from stdin when stdin is
        // not a terminal (`ChatArgs::execute`, crates/chat-cli/src/cli/chat/mod.rs, aws/amazon-q-
        // developer-cli v1.19.7 — the last release; the CLI continues as the closed Kiro CLI).
        // `--no-interactive` also prints the one answer and exits, and refuses a tool that would ask.
        stdin_mode: "stdin",
        args_template: &["chat", "--no-interactive"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "goose",
        display_name: "Goose (Block)",
        binary: "goose",
        stdin_mode: "stdin",
        args_template: &["run"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "plandex",
        display_name: "Plandex",
        binary: "plandex",
        // S-36: the prompt by file. `plandex tell --file <path>` reads it from the file
        // (`getTellPrompt`, app/cli/cmd/tell.go; `-f/--file` in plan_exec_helpers.go, plandex-ai/
        // plandex cli/v2.2.1). The earlier `new <prompt>` never ran: `new` takes no arguments
        // (`cobra.ExactArgs(0)`, app/cli/cmd/new.go). `tell` works on the folder's current plan, so
        // the folder needs one (`plandex new`) first; without one plandex says so and exits.
        stdin_mode: "arg",
        args_template: &["tell", "--file", "{{prompt_file}}"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "openhands",
        display_name: "OpenHands",
        binary: "openhands",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "gptme",
        display_name: "gptme",
        binary: "gptme",
        // S-36: the prompt on stdin. gptme reads stdin when it is not a terminal and, with no prompt
        // argument, makes it the first user message (`main` / `_read_stdin` / `inject_stdin`,
        // gptme/cli/main.py, gptme/gptme@1de7c7c; "Automation", gptme.org/docs/automation.html).
        // `--non-interactive` answers once and exits, as the argv form did on its own.
        stdin_mode: "stdin",
        args_template: &["--non-interactive"],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        r#type: "continue",
        display_name: "Continue",
        binary: "continue",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    // The agents below are the ones `ollama launch` offers (Ollama 0.40.21). Each but Pi runs
    // resident over ACP: its launch words are `sessions::ACP_LAUNCH`, so the template here is never
    // used and the prompt never stands in argv (S-36).
    CliPreset {
        // `opencode acp` (opencode.ai/docs/acp).
        r#type: "opencode",
        display_name: "OpenCode",
        binary: "opencode",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `qwen --acp` (the ACP child `qwen serve` runs, qwenlm.github.io/qwen-code-docs).
        r#type: "qwen",
        display_name: "Qwen Code",
        binary: "qwen",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `cline --acp` (docs.cline.bot/cli/acp-editor-integrations); auto-approve is off in ACP mode.
        r#type: "cline",
        display_name: "Cline",
        binary: "cline",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `copilot --acp --stdio` (docs.github.com, copilot-cli-reference/acp-server; public preview).
        r#type: "copilot",
        display_name: "GitHub Copilot CLI",
        binary: "copilot",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `hermes acp` (hermes-agent.nousresearch.com/docs/user-guide/features/acp). Hermes Desktop is the same `hermes`.
        r#type: "hermes",
        display_name: "Hermes Agent",
        binary: "hermes",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `droid exec --output-format acp`, as Zed's registry launches it; Factory's own docs name only stream-jsonrpc.
        r#type: "droid",
        display_name: "Droid (Factory)",
        binary: "droid",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `omp acp` (the `acp` command of @oh-my-pi/pi-coding-agent).
        r#type: "omp",
        display_name: "Oh My Pi",
        binary: "omp",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `pool acp` (docs.poolside.ai/cli/agent-client-protocol).
        r#type: "pool",
        display_name: "Poolside",
        binary: "pool",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `dsh --profile acp` (developer preview; the profile from package listings, not DeepSeek's docs).
        r#type: "dsh",
        display_name: "DeepSeek Harness",
        binary: "dsh",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // `openclaw acp` (docs.openclaw.ai/cli/acp): a bridge to the OpenClaw Gateway, which has to be running. It refuses per-session MCP servers, so it gets no app tools.
        r#type: "openclaw",
        display_name: "OpenClaw",
        binary: "openclaw",
        stdin_mode: "stdin",
        args_template: &[],
        cwd_required: true,
        native_session: None,
    },
    CliPreset {
        // S-36: the prompt on stdin. Pi has no ACP of its own; print mode (`-p`) reads piped stdin
        // as the prompt, answers once and exits (pi-coding-agent README, "Print mode").
        r#type: "pi",
        display_name: "Pi",
        binary: "pi",
        stdin_mode: "stdin",
        args_template: &["-p"],
        cwd_required: true,
        native_session: None,
    },
];

/// How a CLI runner with no resident session is launched (plan P4 §3.3, S-11, review rule 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OneshotPolicy {
    /// An argv fixed by the app that leaves the CLI no tool that writes or executes. Starts at any
    /// elevation.
    Restricted { args: &'static [&'static str] },
    /// The preset's own argv, which acts without asking. A conversation on it needs this computer's
    /// `Elevation::Bypass`, checked before **every** spawn, and it is never used for `runners.ask`.
    Unrestricted,
}

/// Every CLI preset without a session protocol, and its form (plan §3.3). An allow-list: a
/// restricted form is listed only once its flags were run against that CLI, and a type that is not
/// here — `custom`, anything unknown — is [`OneshotPolicy::Unrestricted`]. A preset with no row
/// fails `every_cli_preset_without_a_session_has_a_policy`.
pub const ONESHOT_POLICIES: &[(&str, OneshotPolicy)] = &[
    // `--mode plan` is listed by `agy --help` 1.5.10; what it forbids was not checked.
    ("antigravity", OneshotPolicy::Unrestricted),
    // Cursor's docs: print mode "writes to files in your workspace even without `--force`".
    ("cursor-agent", OneshotPolicy::Unrestricted),
    // Restricted once [`AIDER_RESTRICTED`] has been run (lane L); until then its `--yes` form.
    ("aider", OneshotPolicy::Unrestricted),
    ("q", OneshotPolicy::Unrestricted),
    // `GOOSE_MODE=chat` was seen in a search excerpt only.
    ("goose", OneshotPolicy::Unrestricted),
    ("plandex", OneshotPolicy::Unrestricted),
    ("openhands", OneshotPolicy::Unrestricted),
    ("gptme", OneshotPolicy::Unrestricted),
    ("continue", OneshotPolicy::Unrestricted),
    // Print mode runs its tools without asking; no read-only form was run.
    ("pi", OneshotPolicy::Unrestricted),
];

/// aider's candidate restricted form (plan §3.3): ask mode never edits, nothing is committed, run,
/// linted or tested, and the prompt comes by file. From aider's docs and `--help` 0.86.2; not yet
/// run, so not yet in [`ONESHOT_POLICIES`].
pub const AIDER_RESTRICTED: &[&str] = &[
    "--chat-mode",
    "ask",
    "--dry-run",
    "--no-auto-commits",
    "--no-suggest-shell-commands",
    "--no-auto-lint",
    "--no-auto-test",
    "--message-file",
    "{{prompt_file}}",
];

/// The form a one-shot CLI runner of this type is launched in. Read again before every spawn.
pub fn oneshot_policy(runner_type: &str) -> OneshotPolicy {
    ONESHOT_POLICIES
        .iter()
        .find(|(t, _)| *t == runner_type)
        .map(|(_, policy)| *policy)
        .unwrap_or(OneshotPolicy::Unrestricted)
}

#[derive(Clone, Debug)]
pub struct HttpPreset {
    pub r#type: &'static str,
    pub display_name: &'static str,
    pub base_url: &'static str,
}

pub const HTTP_PRESETS: &[HttpPreset] = &[
    HttpPreset {
        r#type: "ollama",
        display_name: "Ollama",
        base_url: "http://localhost:11434/v1",
    },
    HttpPreset {
        r#type: "lmstudio",
        display_name: "LM Studio",
        base_url: "http://localhost:1234/v1",
    },
    HttpPreset {
        r#type: "llamacpp",
        display_name: "llama.cpp (llama-server)",
        base_url: "http://localhost:8080/v1",
    },
    HttpPreset {
        r#type: "jan",
        display_name: "Jan",
        base_url: "http://localhost:1337/v1",
    },
    HttpPreset {
        r#type: "localai",
        display_name: "LocalAI",
        base_url: "http://localhost:8080/v1",
    },
    HttpPreset {
        r#type: "vllm",
        display_name: "vLLM",
        base_url: "http://localhost:8000/v1",
    },
    HttpPreset {
        r#type: "llamafile",
        display_name: "llamafile",
        base_url: "http://localhost:8080/v1",
    },
    HttpPreset {
        r#type: "koboldcpp",
        display_name: "KoboldCpp",
        base_url: "http://localhost:5001/v1",
    },
    HttpPreset {
        r#type: "mlx-lm",
        display_name: "MLX-LM",
        base_url: "http://localhost:8080/v1",
    },
    HttpPreset {
        r#type: "oobabooga",
        display_name: "text-generation-webui",
        base_url: "http://localhost:5000/v1",
    },
    // An API proxy on this machine that answers only with its key: detection reports it as found,
    // needing a key (`probe::HttpCandidate::needs_key`). Its OpenAI-compatible endpoint; the same
    // proxy's Anthropic-format endpoint is an `anthropic` account at `http://127.0.0.1:8317`.
    HttpPreset {
        r#type: "openai-compat",
        display_name: "Local API proxy (127.0.0.1:8317)",
        base_url: "http://127.0.0.1:8317/v1",
    },
    // Anthropic cloud — apiKey required, prompt caching enabled.
    // Skipped by probe (probe.rs only tries localhost base_urls, not remote endpoints).
    HttpPreset {
        r#type: "anthropic",
        display_name: "Anthropic API",
        base_url: "https://api.anthropic.com",
    },
];

// ---------- Store ----------

/// `runners.json`'s format. 2 adds the `account` field (plan P4 §5.1). A file a newer build wrote
/// is read but never rewritten: saving it would drop the fields this build does not know.
const SCHEMA_VERSION: u32 = 2;

/// One writer at a time around load-modify-save (plan P4 §5.1): `add`, `update`, `remove` and the
/// settings window's account commands. Two of them interleaved used to write whichever finished
/// last, losing the other's change. Held across the native question an `add` may ask, so a second
/// write waits for the answer rather than racing it.
pub(crate) async fn write_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(Default::default).lock().await
}

#[derive(Serialize, Deserialize, Default)]
struct RunnersFile {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub runners: Vec<Runner>,
}

pub async fn load(ctx: &dyn RuntimeContext) -> Result<Vec<Runner>, String> {
    let path = ctx.app_file(AppFile::Runners);
    if let Some(dir) = path.parent() {
        config::ensure_dir(dir)?;
    }
    if !path.exists() {
        return Ok(vec![]);
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("read {path:?}: {e}"))?;
    let file: RunnersFile =
        serde_json::from_str(&text).map_err(|e| format!("parse {path:?}: {e}"))?;
    if file.schema_version > SCHEMA_VERSION {
        eprintln!(
            "[relay] runners.json 은 이 앱보다 새 버전이 썼습니다(형식 {}). 읽기만 합니다.",
            file.schema_version
        );
    }
    let mut runners = file.runners;
    // Canonical, because the account directory is opened component by component without
    // following links (`accounts::templates`).
    let app_data = super::picked::app_data_dir(ctx);
    for r in runners.iter_mut() {
        drop_refused_env(r);
        load_secrets(ctx, r).await;
        // A managed account's directory (plan P4 §5.2), derived from the id so that no spawn site
        // needs a context. A non-managed runner has none.
        if let Runner::Cli(c) = r {
            c.account_dir = c
                .account
                .as_ref()
                .filter(|a| a.managed)
                .and(app_data.as_deref())
                .and_then(|data| super::accounts::directory_for(data, &c.id));
        }
    }
    Ok(runners)
}

/// Discard only OS-invalid names from older records; valid user names remain unchanged.
fn drop_refused_env(runner: &mut Runner) {
    let Runner::Cli(c) = runner else { return };
    let managed = c.account.as_ref().is_some_and(|a| a.managed);
    let id = c.id.clone();
    c.env.retain(|key, _| {
        let keep = !matches!(classify_env_key(key, managed), EnvVerdict::Refused);
        if !keep {
            eprintln!("[relay] 에이전트 {id} 의 환경변수 {key} 는 허용되지 않아 쓰지 않습니다.");
        }
        keep
    });
}

/// Where a runner's secret is filed in the OS credential store.
///
/// The desktop app's account was `runner:{id}|{field}` under one flat service name. D8 splits the
/// namespace instead — [`SecretScope::App`] prefixes this with `app/`, so a runner secret cannot
/// collide with a per-server one and is never filed under a server.
fn vault_key(id: &str, field: &str) -> String {
    format!("runner/{id}/{field}")
}

/// The field name used for an HTTP runner's API key.
const API_KEY_FIELD: &str = "apiKey";

/// A secret the credential store holds rather than this file. Distinguishable from a real value:
/// empty environment values are represented by an empty entry in the store as well.
fn in_vault(value: &str) -> bool {
    value.is_empty()
}

/// Reads one runner secret. A store that refuses is indistinguishable from a missing entry here,
/// and both mean "leave the pointer alone" — see the comment in the HTTP arm below.
async fn secret_get(ctx: &dyn RuntimeContext, key: &str) -> Option<String> {
    match ctx.secrets().get(SecretScope::App, key) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("[relay] 에이전트 비밀 값을 읽지 못했습니다: {e}");
            None
        }
    }
}

/// Fill in the secrets the file left to the credential store.
async fn load_secrets(ctx: &dyn RuntimeContext, runner: &mut Runner) {
    match runner {
        Runner::Cli(c) => {
            let id = c.id.clone();
            for (key, value) in c.env.iter_mut() {
                if in_vault(value) {
                    if let Some(secret) = secret_get(ctx, &vault_key(&id, key)).await {
                        *value = secret;
                    }
                }
            }
        }
        Runner::Http(h) => {
            if h.api_key.as_deref().is_some_and(in_vault) {
                // Only overwrite on success. Replacing the empty marker with `None` because the
                // keychain was locked for a moment would make the next save write `null`, and
                // from then on nothing would look in the store again — the key would still be
                // there, orphaned, and gone from the product. The CLI arm above keeps the
                // pointer for the same reason.
                if let Some(secret) = secret_get(ctx, &vault_key(&h.id, API_KEY_FIELD)).await {
                    h.api_key = Some(secret);
                }
            }
        }
    }
}

/// Drop credential-store entries for env keys this runner no longer has.
///
/// Removing a key from the settings screen used to leave its secret in the keychain with
/// nothing naming it — unreachable, and never cleaned up.
pub async fn forget_removed_secrets(
    ctx: &dyn RuntimeContext,
    incoming: &Runner,
    existing: Option<&Runner>,
) {
    let (Runner::Cli(new), Some(Runner::Cli(old))) = (incoming, existing) else {
        return;
    };
    for key in old.env.keys() {
        if !new.env.contains_key(key) {
            secret_delete(ctx, &vault_key(&old.id, key)).await;
        }
    }
}

/// Removes one entry, reporting a store that refused rather than pretending it is gone.
async fn secret_delete(ctx: &dyn RuntimeContext, key: &str) {
    if let Err(e) = ctx.secrets().delete(SecretScope::App, key) {
        eprintln!("[relay] 에이전트 비밀 값을 지우지 못했습니다: {e}");
    }
}

/// Move a runner's secrets into the credential store, blanking each one it accepted.
///
/// **Where the desktop app fell back, this refuses.** There, a keychain that would not take the
/// value left it in `runners.json`; here the whole save is abandoned with
/// [`RunnerError::SecretStoreUnavailable`] and nothing is written — not the secret, not the rest
/// of the catalogue. Design §7.2, and the reason `SecretStore::put` returns a `Result` at all.
async fn store_secrets(ctx: &dyn RuntimeContext, runner: &mut Runner) -> Result<(), RunnerError> {
    match runner {
        Runner::Cli(c) => {
            let id = c.id.clone();
            for (key, value) in c.env.iter_mut() {
                if value.is_empty() {
                    continue;
                }
                ctx.secrets()
                    .put(SecretScope::App, &vault_key(&id, key), value)?;
                value.clear();
            }
        }
        Runner::Http(h) => {
            let Some(secret) = h.api_key.clone().filter(|k| !k.is_empty()) else {
                return Ok(());
            };
            ctx.secrets()
                .put(SecretScope::App, &vault_key(&h.id, API_KEY_FIELD), &secret)?;
            h.api_key = Some(String::new());
        }
    }
    Ok(())
}

/// Drop every secret belonging to a runner that is being removed.
pub async fn forget_secrets(ctx: &dyn RuntimeContext, runner: &Runner) {
    match runner {
        Runner::Cli(c) => {
            for key in c.env.keys() {
                secret_delete(ctx, &vault_key(&c.id, key)).await;
            }
        }
        Runner::Http(h) => {
            secret_delete(ctx, &vault_key(&h.id, API_KEY_FIELD)).await;
        }
    }
}

pub async fn save(ctx: &dyn RuntimeContext, runners: &[Runner]) -> Result<(), RunnerError> {
    let path = ctx.app_file(AppFile::Runners);
    if let Some(dir) = path.parent() {
        config::ensure_dir(dir)?;
    }
    let mut runners = runners.to_vec();
    // Every secret first, and the file only if every one of them landed. A partial write here
    // would be the fallback by another name: half the catalogue stored with a cleared `env`
    // value whose secret is nowhere.
    for r in runners.iter_mut() {
        store_secrets(ctx, r).await?;
    }
    // A newer build's file is left as it is (see `SCHEMA_VERSION`).
    if let Ok(text) = tokio::fs::read_to_string(&path).await {
        let stored = serde_json::from_str::<RunnersFile>(&text).map(|f| f.schema_version);
        if stored.is_ok_and(|v| v > SCHEMA_VERSION) {
            return Err(RunnerError::Rejected(
                "이 앱보다 새 버전이 쓴 에이전트 목록이라 바꾸지 않습니다. 앱을 업데이트하세요."
                    .to_string(),
            ));
        }
    }
    let file = RunnersFile {
        schema_version: SCHEMA_VERSION,
        runners,
    };
    let text = serde_json::to_string_pretty(&file)
        .map_err(|e| RunnerError::Failed(format!("serialize runners: {e}")))?;
    // Owner-only even though the secrets are in the credential store now: the file still names
    // every runner, its binary and its argument list, which is the map of what this app will run.
    Ok(write_atomic(&path, text.as_bytes()).await?)
}

/// A copy with secrets blanked, for handing back to the settings page.
///
/// `list_runners` returned the stored struct whole, `api_key` and `env` values included, to a
/// page served by the connected server. The page needs to know a secret is *set* — so it can
/// show the field as filled — not what it is.
pub fn redacted(runners: &[Runner]) -> Vec<Runner> {
    runners
        .iter()
        .cloned()
        .map(|mut r| {
            match &mut r {
                Runner::Cli(c) => {
                    for value in c.env.values_mut() {
                        *value = REDACTED.to_string();
                    }
                }
                Runner::Http(h) => {
                    if h.api_key.is_some() {
                        h.api_key = Some(REDACTED.to_string());
                    }
                }
            }
            r
        })
        .collect()
}

/// What a redacted secret reads as. Sent back unchanged on save, which is how an edit that does
/// not touch the secret keeps it.
pub const REDACTED: &str = "••••••••";

/// Put back the secrets the page was never shown.
///
/// A save carries whatever `list_runners` handed out, so every untouched secret arrives as
/// `REDACTED`. Storing that would wipe the real one on any unrelated edit.
pub fn restore_secrets(incoming: &mut Runner, existing: Option<&Runner>) {
    match (incoming, existing) {
        (Runner::Cli(new), Some(Runner::Cli(old))) => {
            for (key, value) in new.env.iter_mut() {
                if value == REDACTED {
                    if let Some(kept) = old.env.get(key) {
                        *value = kept.clone();
                    }
                }
            }
            // A renamed key has no old value to take, so it would otherwise keep the literal
            // placeholder — stored, sent to the keychain, and handed to the child process.
            new.env.retain(|_, v| v != REDACTED);
        }
        (Runner::Http(new), Some(Runner::Http(old))) => {
            if new.api_key.as_deref() != Some(REDACTED) {
                return;
            }
            // The key belongs to the endpoint it was issued for. An edit that moves the
            // endpoint has to be an edit that re-enters the credential, or "change the URL,
            // keep the secret" is a way to send it somewhere new.
            if base_origin(&new.base_url) == base_origin(&old.base_url) {
                new.api_key = old.api_key.clone();
            } else {
                new.api_key = None;
            }
        }
        // A new runner, or one whose kind changed: nothing to carry over, and a literal
        // `REDACTED` is not a usable secret.
        (Runner::Cli(new), _) => new.env.retain(|_, v| v != REDACTED),
        (Runner::Http(new), _) => {
            if new.api_key.as_deref() == Some(REDACTED) {
                new.api_key = None;
            }
        }
    }
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, bytes)
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    // Before the rename — permissions follow the inode, and a failed rename must not leave an
    // unprotected copy behind.
    super::vault::restrict(&tmp).await;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))?;
    Ok(())
}

// ---------- Vetting ----------
//
// A runner is a command line this app will spawn as the user. The settings screen that fills one
// in is served by the connected server, which means the page composing `binary`, `args_template`
// and `env` is remote — and until this check existed, whatever it composed was stored and then
// executed. Registering `/bin/sh -c {{prompt}}` and dispatching a job was arbitrary local code
// execution from a web origin.
//
// So the shell decides the command line, not the page:
//   - A preset type is rewritten from the table above. The page picks *which* agent, never how
//     it is invoked, and cannot smuggle arguments through a type it does not own.
//   - Anything outside the presets — a custom binary, an unknown type, an http runner pointed
//     somewhere unusual — is only stored after the user approves it in a native dialog that
//     shows the actual command.
//   - Environment variable names and values are the user's choice (S-16, reopened 2026-11-21);
//     only an empty name, a name with `=` or NUL, and a value with NUL are refused.

/// What has to happen before this runner may be stored.
#[derive(Debug)]
pub enum Vetted {
    /// Matches a shipped preset. Already rewritten to it.
    Preset,
    /// Outside the presets. Show the user `detail`, and store it only if they agree.
    ///
    /// `kind` is the only addition to the original, which carried the text alone. The desktop app
    /// had one dialog and one title; [`NativeUi`](super::native::NativeUi) asks *which*
    /// confirmation this is, because that — not the wording — is what a caller branches on and
    /// what an audit line records. Still one dialog with the same text: splitting the command line
    /// and the environment into two prompts would be a behaviour change, not a port.
    NeedsApproval {
        kind: NativeConfirmKind,
        detail: String,
    },
}

/// Credential detection is for storage/masking and billing, never an environment allow-list.
fn plain_credential_key(k: &str) -> bool {
    k.ends_with("_API_KEY") || k.ends_with("_AUTH_TOKEN") || k.ends_with("_API_TOKEN")
}

#[derive(Debug)]
enum EnvVerdict {
    Allowed,
    Refused,
}
fn classify_env_key(key: &str, managed: bool) -> EnvVerdict {
    if super::accounts::environment::refused_key(key, managed) {
        EnvVerdict::Refused
    } else {
        EnvVerdict::Allowed
    }
}

fn check_env(
    env: &std::collections::HashMap<String, String>,
    managed: bool,
) -> Result<(), String> {
    if env.iter().any(|(key, value)| {
        super::accounts::environment::refused_key(key, managed) || value.contains('\0')
    }) {
        return Err(
            "환경변수 이름은 비어 있거나 =·NUL을 포함할 수 없으며 값에는 NUL을 넣을 수 없습니다."
                .into(),
        );
    }
    Ok(())
}

/// Loopback, where a local model server lives. Anything else over plain http is either the LAN
/// or a cloud metadata endpoint, neither of which this app should reach on a page's say-so.
pub(crate) fn is_loopback_url(url: &url::Url) -> bool {
    matches!(
        url.host_str(),
        Some("localhost") | Some("127.0.0.1") | Some("::1") | Some("[::1]")
    )
}

/// The origin part of a base URL, for comparing one endpoint with another.
///
/// The same normalisation the deployment ids use, and for the same reason: `https://api.x/v1` and
/// `https://API.x:443` have to be one endpoint, or "keep the stored key when the origin did not
/// move" (see `restore_secrets`) is decided by how the URL was typed.
pub fn base_origin(raw: &str) -> Option<String> {
    canonical_origin(raw)
}

pub fn cli_preset(r#type: &str) -> Option<&'static CliPreset> {
    CLI_PRESETS.iter().find(|p| p.r#type == r#type)
}

pub fn http_preset(r#type: &str) -> Option<&'static HttpPreset> {
    HTTP_PRESETS.iter().find(|p| p.r#type == r#type)
}

/// An `anthropic` runner whose base URL is Anthropic's own API — not a server elsewhere (a proxy
/// on this machine, say) that speaks the same format.
pub(crate) fn anthropic_vendor(runner: &HttpRunner) -> bool {
    runner.r#type == "anthropic"
        && base_origin(&runner.base_url).is_some_and(|origin| {
            http_preset("anthropic")
                .and_then(|p| base_origin(p.base_url))
                .as_deref()
                == Some(origin.as_str())
        })
}

/// Rewrite `runner` to what this app is willing to run, and say whether that still needs the
/// user's word for it.
pub fn vet(runner: &mut Runner) -> Result<Vetted, String> {
    // A managed type's record is written by the module that runs its server, never from a page.
    let kind = match runner {
        Runner::Cli(r) => &r.r#type,
        Runner::Http(r) => &r.r#type,
    };
    if super::managed_http::source(kind).is_some() {
        return Err(format!("{kind} 에이전트는 앱이 직접 관리합니다"));
    }
    match runner {
        Runner::Cli(r) => {
            let managed = r.account.as_ref().is_some_and(|a| a.managed);
            check_env(&r.env, managed)?;
            check_output_ceiling(r.account.as_ref())?;
            if r.binary.trim().is_empty() {
                return Err("실행 파일 경로가 비어 있습니다".to_string());
            }
            let Some(preset) = cli_preset(&r.r#type) else {
                // `custom`, or a type this build does not ship.
                return Ok(needs_exec_approval(r));
            };
            // The binary still has to be a real install of that CLI, found the same way detection
            // finds it. A preset type carrying a hand-written path is not a preset runner — that
            // is the shape the review's attack takes: type "claude", binary "/bin/sh".
            let found = super::probe::locate(preset.binary);
            let resolved = if found.iter().any(|c| c == &r.binary) {
                // One of the installs detection offered. Several can exist and the user may have
                // chosen the second, so the stored choice is kept rather than re-picked.
                r.binary.clone()
            } else if r.binary == preset.binary {
                // A bare name, from a registration made before paths were resolved here.
                match found.into_iter().next() {
                    Some(path) => path,
                    None => return Ok(needs_exec_approval(r)),
                }
            } else {
                return Ok(needs_exec_approval(r));
            };
            r.binary = resolved;
            r.args_template = preset.args_template.iter().map(|s| s.to_string()).collect();
            r.stdin_mode = preset.stdin_mode.to_string();
            r.cwd_required = preset.cwd_required;
            r.native_session = preset.native_session.as_ref().map(NativeSessionSpec::from);
            Ok(Vetted::Preset)
        }
        Runner::Http(r) => {
            check_output_ceiling(r.account.as_ref())?;
            let raw = r.base_url.trim();
            if raw.is_empty() {
                return Err("base URL이 비어 있습니다".to_string());
            }
            let parsed =
                url::Url::parse(raw).map_err(|e| format!("base URL을 해석할 수 없습니다: {e}"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(format!("http 또는 https만 사용할 수 있습니다: {raw}"));
            }
            // Same origin as the shipped preset, or a server on this machine. `https` on its
            // own is *not* enough: the stored API key is sent to whatever this names — by
            // `test_runner`, and by every completion afterwards — so "any https host" was a
            // two-call credential exfiltration for a page that could already read the runner list.
            let preset_origin = http_preset(&r.r#type).and_then(|p| base_origin(p.base_url));
            let this_origin = parsed.origin().ascii_serialization();
            let familiar =
                preset_origin.as_deref() == Some(this_origin.as_str()) || is_loopback_url(&parsed);
            if familiar {
                Ok(Vetted::Preset)
            } else {
                Ok(Vetted::NeedsApproval {
                    // An HTTP runner executes nothing locally, but it is the same question this
                    // variant names: a runner definition this app has not seen approved before.
                    kind: NativeConfirmKind::RunnerExecCommand,
                    detail: format!(
                        "HTTP 에이전트 등록\n\n이름: {}\n주소: {}\n\n이 앱이 이 주소로 요청을 보내고, \
                         이 에이전트에 저장된 API 키를 함께 보냅니다.",
                        r.name, raw
                    ),
                })
            }
        }
    }
}

/// `maxOutputTokens` is a number of tokens a model may write in one reply: at least one.
fn check_output_ceiling(
    account: Option<&super::accounts::model::AccountOptions>,
) -> Result<(), String> {
    match account.and_then(|a| a.max_output_tokens) {
        Some(n) if !(1..=MAX_OUTPUT_TOKENS_CEILING).contains(&n) => Err(format!(
            "출력 상한은 1 이상 {MAX_OUTPUT_TOKENS_CEILING} 이하여야 합니다: {n}"
        )),
        _ => Ok(()),
    }
}

/// The largest `maxOutputTokens` a runner may store. Far above any vendor's current limit; it only
/// keeps a typo from becoming a request no server answers.
const MAX_OUTPUT_TOKENS_CEILING: u32 = 1_000_000;

/// The command line this app would run is what is being approved.
fn needs_exec_approval(r: &CliRunner) -> Vetted {
    Vetted::NeedsApproval {
        kind: NativeConfirmKind::RunnerExecCommand,
        detail: describe_cli(r),
    }
}

/// The command line, spelled out, for the approval dialog. A user cannot consent to something
/// they are not shown.
fn describe_cli(r: &CliRunner) -> String {
    let args = if r.args_template.is_empty() {
        "(없음)".to_string()
    } else {
        r.args_template.join(" ")
    };
    // Names only: a value may be a secret, and the command line is what the dialog asks about.
    // `vet` has already refused any name or value it would not run with.
    let mut rows: Vec<String> = r
        .env
        .keys()
        .map(|k| format!("  {k}=(설정된 값)"))
        .collect();
    rows.sort();
    let env = if rows.is_empty() {
        String::new()
    } else {
        format!("\n환경변수:\n{}", rows.join("\n"))
    };
    // S-36: a template that spells `{{prompt}}` puts every question in argv, where any user of this
    // computer reads it with `ps`. Said here, with the two forms that do not.
    let argv = if r.args_template.iter().any(|a| a.contains("{{prompt}}")) {
        "\n\n주의: 인자의 {{prompt}} 자리에 질문이 그대로 들어가, 이 컴퓨터의 다른 사용자도 실행 중인 명령(ps)에서 질문을 볼 수 있습니다. \
         CLI 가 질문을 파일로 받으면 {{prompt}} 대신 {{prompt_file}}(본인만 읽는 파일의 경로)을, 표준 입력으로 받으면 {{prompt}} 를 빼십시오 \
         — 그러면 질문은 표준 입력으로 갑니다."
    } else {
        ""
    };
    format!(
        "이 프로그램을 사용자 권한으로 실행합니다.\n\n이름: {}\n실행 파일: {}\n인자: {}{}{argv}\n\n\
         등록하면 이 앱이 에이전트 작업을 시작할 때마다 위 명령을 실행합니다.",
        r.name, r.binary, args, env
    )
}

// ---------- Entry points ----------
//
// These are what `desktop/src-tauri/src/commands.rs` wrapped in `#[tauri::command]`, with the same
// names and the same argument shapes. `AppHandle` and `WebviewWindow` are gone: the context
// replaces the first, and the second only ever carried two things — the caller's server origin,
// now an explicit `deployment_id`, and a parent for the approval dialog, now `ctx.ui()`.
// RLY-2-7 routes `/v1/…` to these.

/// The catalogue, with every secret blanked.
///
/// The caller is a browser attached to some deployment server, and it needs to know that an API
/// key is *set* — so it can show the field as filled — not what it is. `update_runner` puts the
/// real value back.
pub async fn list_runners(ctx: &dyn RuntimeContext) -> Result<Vec<Runner>, String> {
    Ok(redacted(&load(ctx).await?))
}

/// Put the runner through [`vet`], asking the user on this machine when it falls outside the
/// shipped presets.
///
/// The dialog is the consent step no allow-list can express: a browser is allowed to *call* this,
/// but it is not allowed to decide, on its own, what this app executes. Design §8 — a native
/// confirmation is never satisfied remotely, so a request that arrives with nobody at the machine
/// to ask is refused rather than approved or silently dropped.
async fn approve_runner(
    ctx: &SharedRuntime,
    deployment_id: &str,
    runner: &mut Runner,
) -> Result<(), RunnerError> {
    // `vet` refuses what the caller sent — an empty binary, invalid OS env syntax, a base URL that will not
    // parse. That reason is worth answering with, so it is `Rejected` rather than the generic
    // `Failed` the `?` conversion would have produced.
    let vetted = vet(runner).map_err(RunnerError::Rejected)?;
    let (kind, detail) = match vetted {
        Vetted::Preset => return Ok(()),
        Vetted::NeedsApproval { kind, detail } => (kind, detail),
    };
    let request = NativeConfirm {
        kind,
        deployment_id: deployment_id.to_string(),
        summary: "에이전트 등록 확인".to_string(),
        detail,
    };
    // `NativeUi::confirm` blocks until the dialog is answered and must not run on the main
    // thread, so it goes to a blocking worker — which is why this takes the shared context
    // rather than a borrow.
    let ctx = Arc::clone(ctx);
    let decision = tokio::task::spawn_blocking(move || ctx.ui().confirm(request))
        .await
        .map_err(|e| RunnerError::Failed(format!("승인 창을 띄우지 못했습니다: {e}")))?;
    match decision {
        NativeDecision::Approved => Ok(()),
        NativeDecision::Denied => Err(RunnerError::NativeDenied),
        // Not a denial, and the caller has to be able to say so — see `NativeDecision`.
        NativeDecision::Unavailable => Err(RunnerError::NativeConfirmRequired),
    }
}

pub async fn add_runner(
    ctx: &SharedRuntime,
    deployment_id: &str,
    runner: Runner,
) -> Result<Runner, RunnerError> {
    let _write = write_lock().await;
    add_runner_locked(ctx, deployment_id, runner).await
}

/// [`add_runner`] for a caller that already holds [`write_lock`].
pub(crate) async fn add_runner_locked(
    ctx: &SharedRuntime,
    deployment_id: &str,
    runner: Runner,
) -> Result<Runner, RunnerError> {
    let mut list = load(ctx.as_ref()).await?;
    let mut new_runner = runner;
    new_runner.ensure_id();
    // Nothing to carry over on an add; this drops a literal placeholder rather than storing it.
    restore_secrets(&mut new_runner, None);
    // An explicit add always creates an independent account, even before its label or environment
    // differs. The UI may configure those after adding; never silently return another account.
    // guard against duplicate id
    if list.iter().any(|r| r.id() == new_runner.id()) {
        return Err(RunnerError::Failed(format!(
            "이미 등록된 runner id: {}",
            new_runner.id()
        )));
    }
    approve_runner(ctx, deployment_id, &mut new_runner).await?;
    list.push(new_runner.clone());
    save(ctx.as_ref(), &list).await?;
    Ok(new_runner)
}

/// Whether an edit changes the executable or environment, requiring native approval. Labels and
/// model preferences do not change what runs. This comparison never deduplicates explicit adds.
fn same_command(a: &Runner, b: &Runner) -> bool {
    if a.is_managed() != b.is_managed() || (a.is_managed() && a.id() != b.id()) {
        return false;
    }
    match (a, b) {
        (Runner::Cli(a), Runner::Cli(b)) => {
            a.r#type == b.r#type
                && a.binary == b.binary
                && a.args_template == b.args_template
                && a.stdin_mode == b.stdin_mode
                && a.env == b.env
        }
        (Runner::Http(a), Runner::Http(b)) => a.r#type == b.r#type && a.base_url == b.base_url,
        _ => false,
    }
}

pub async fn update_runner(
    ctx: &SharedRuntime,
    deployment_id: &str,
    id: String,
    runner: Runner,
) -> Result<Runner, RunnerError> {
    let _write = write_lock().await;
    let mut list = load(ctx.as_ref()).await?;
    let idx = list
        .iter()
        .position(|r| r.id() == id)
        .ok_or(RunnerError::NotFound)?;
    // A page cannot change a managed account (plan P4 §5.3); the settings window does that. Nor
    // a runner whose server the app runs (`managed_http`): only its module writes that record.
    if list[idx].is_managed() || super::managed_http::is_managed(&list[idx]) {
        return Err(RunnerError::NativeOnly);
    }
    let mut updated = runner;
    // id from path param takes precedence
    match &mut updated {
        Runner::Cli(r) => r.id = id,
        Runner::Http(r) => r.id = id,
    }
    // The caller was handed redacted secrets, so it sends them back redacted.
    restore_secrets(&mut updated, list.get(idx));
    restore_account(&mut updated, list.get(idx));
    forget_removed_secrets(ctx.as_ref(), &updated, list.get(idx)).await;
    // Editing is the same decision as adding: an approved runner can be turned into any other
    // command line, so the check cannot be skipped just because the id already exists.
    //
    // But only when the command line or its environment is what changed (IST-111). Saving the
    // models or the default effort of a runner the user already approved asked again every time —
    // one dialog per save, stacking up — for a decision that had not moved. `vet` still runs, so a
    // stored runner that is no longer acceptable is refused rather than waved through.
    let unchanged = list
        .get(idx)
        .is_some_and(|prev| same_command(prev, &updated));
    if unchanged {
        vet(&mut updated).map_err(RunnerError::Rejected)?;
    } else {
        approve_runner(ctx, deployment_id, &mut updated).await?;
    }
    list[idx] = updated.clone();
    save(ctx.as_ref(), &list).await?;
    if !unchanged {
        super::accounts::quota::invalidate(updated.id());
    }
    Ok(updated)
}

/// Replaces the complete settings-editor environment. Omitted values preserve stored values.
/// User names and values are unrestricted except for OS-invalid environment syntax. Removed
/// variables are forgotten from the credential store after saving the account.
pub async fn set_env(
    ctx: &SharedRuntime,
    deployment_id: &str,
    id: &str,
    entries: Vec<(String, Option<String>)>,
) -> Result<Runner, RunnerError> {
    let _write = write_lock().await;
    let mut list = load(ctx.as_ref()).await?;
    let idx = list
        .iter()
        .position(|r| r.id() == id)
        .ok_or(RunnerError::NotFound)?;
    let before = list[idx].clone();
    let mut updated = before.clone();
    let Runner::Cli(cli) = &mut updated else {
        return Err(RunnerError::Rejected(
            "이 에이전트에는 환경변수가 없습니다.".to_string(),
        ));
    };
    let mut env = std::collections::HashMap::new();
    let mut explicit_empty = Vec::new();
    for (name, value) in entries {
        let value = match value {
            Some(value) => {
                if value.is_empty() {
                    explicit_empty.push(name.clone());
                }
                value
            }
            None => cli
                .env
                .get(&name)
                .cloned()
                .ok_or_else(|| RunnerError::Rejected(format!("{name} 의 값을 적으세요.")))?,
        };
        env.insert(name, value);
    }
    cli.env = env;
    approve_runner(ctx, deployment_id, &mut updated).await?;
    // Empty strings in the file are vault pointers. Explicitly clearing an editor value
    // must replace the old vault value rather than retaining it through that pointer.
    for name in explicit_empty {
        ctx.secrets()
            .put(SecretScope::App, &vault_key(id, &name), "")?;
    }
    list[idx] = updated.clone();
    save(ctx.as_ref(), &list).await?;
    forget_removed_secrets(ctx.as_ref(), &updated, Some(&before)).await;
    super::accounts::quota::invalidate(id);
    Ok(updated)
}

pub async fn remove_runner(ctx: &dyn RuntimeContext, id: String) -> Result<(), RunnerError> {
    let _write = write_lock().await;
    // A page cannot remove a managed account (plan P4 §5.3): that signs a login out and deletes
    // its directory, which the settings window's `accounts_remove` does. Nor a runner whose server
    // the app runs (`managed_http`): its module removes that record, with the files behind it.
    let found = find(ctx, &id).await?;
    if found.is_managed() || super::managed_http::is_managed(&found) {
        return Err(RunnerError::NativeOnly);
    }
    remove_runner_locked(ctx, &id).await.map(|_| ())
}

/// Removes the record, its secrets and a default that named it, for a caller holding
/// [`write_lock`]. Answers what was removed.
pub(crate) async fn remove_runner_locked(
    ctx: &dyn RuntimeContext,
    id: &str,
) -> Result<Runner, RunnerError> {
    let mut list = load(ctx).await?;
    let Some(idx) = list.iter().position(|r| r.id() == id) else {
        return Err(RunnerError::NotFound);
    };
    let removed = list.remove(idx);
    save(ctx, &list).await?;
    super::accounts::quota::invalidate(id);
    // After the file: a credential left in the store with no runner naming it is unreachable
    // and would never be cleaned up.
    forget_secrets(ctx, &removed).await;
    // A default that named this runner is a default of nothing (RLY-5-102). Left in place it is
    // what a `conversation.start` with no runner of its own resolves to — and the user's settings
    // file held exactly that: `defaultRunnerId` pointing at a codex row deleted hours earlier.
    if let Ok(mut settings) = super::sessions::load_settings(ctx).await {
        let mut changed = false;
        if settings.default_runner_id.as_deref() == Some(removed.id()) {
            settings.default_runner_id = None;
            changed = true;
        }
        // The same for a role default (plan P4 §5.1).
        if let Some(roles) = settings.roles.as_mut() {
            for role in [&mut roles.chat, &mut roles.work, &mut roles.screen] {
                if role
                    .as_ref()
                    .is_some_and(|c| c.runner_id.as_str() == removed.id())
                {
                    *role = None;
                    changed = true;
                }
            }
            if *roles == Default::default() {
                settings.roles = None;
            }
        }
        if changed {
            super::sessions::save_settings(ctx, settings).await?;
        }
    }
    Ok(removed)
}

/// Put back the account fields a page cannot set (plan P4 §5.1). `managed` and `prices` are
/// always the stored ones; `tools` and `maxOutputTokens` are the page's when it sent them and the
/// stored ones when it did not ("absent keeps what is stored").
pub fn restore_account(incoming: &mut Runner, existing: Option<&Runner>) {
    let stored = existing
        .and_then(Runner::account)
        .cloned()
        .unwrap_or_default();
    let sent = incoming.account().cloned().unwrap_or_default();
    let merged = super::accounts::model::AccountOptions {
        managed: stored.managed,
        default_model: stored.default_model,
        default_mode: stored.default_mode,
        tools: sent.tools.or(stored.tools),
        max_output_tokens: sent.max_output_tokens.or(stored.max_output_tokens),
        prices: stored.prices,
    };
    *incoming.account_mut() =
        (merged != super::accounts::model::AccountOptions::default()).then_some(merged);
}

// ---------- Protocol projections (RLY-3-1) ----------
//
// `redacted` above is for the *app's own* settings window: it keeps every field and replaces the
// secret with a placeholder, because that window legitimately shows a binary path and an
// environment key list. The protocol is the other audience, and design §5 draws the line
// differently — a page on a server has no business learning this machine's paths or its base
// URLs. So the wire projection is built here, once, and every `runners.*` answer goes through it.
//
// The environment is the one exception: a CLI runner's env is a setting the browser page edits,
// and an editor that cannot see what is stored replaces it with nothing on every save — adding a
// second variable, or saving the model list, used to wipe the first. So every **name** travels,
// with its value — except a credential-shaped one, whose value is an empty string (plan P4 §5.3:
// a connected page used to read a stored `ANTHROPIC_API_KEY` here). An empty value sent back on
// `runners.update` means "keep what is stored" (`from_spec`, `restore_secrets`), so the round trip
// still works.

/// One runner as §3.2 puts it on the wire: identity, kind, name, models, the resident-session
/// protocol it speaks, a flag that says a credential is set, and (for a CLI runner) its
/// environment as stored.
///
/// `protocol` is `null` for a runner that cannot hold a live conversation, and RLY-3-11 added it
/// because its absence was a **silent** failure rather than a missing feature: the browser's
/// `supportsStreaming()` read an empty list as "no runner can stream" and quietly demoted every
/// issue-work request to a one-shot job. The value is derived from the runner's type by
/// [`sessions::session_protocol`](super::sessions::session_protocol) — the same allowlist the
/// launcher uses — so the answer cannot drift from what a session would actually speak.
pub fn masked(runner: &Runner) -> serde_json::Value {
    let protocol = super::sessions::session_protocol(runner);
    let mut row = match runner {
        Runner::Cli(cli) => serde_json::json!({
            "runnerId": cli.id,
            "kind": "cli",
            "type": cli.r#type,
            "name": cli.name,
            "models": cli.models,
            "defaultEffort": cli.default_effort,
            "defaultMode": cli.default_mode,
            "protocol": protocol,
            // A CLI runner's credential lives in its environment; whether one is set is the fact
            // the settings form needs in order to draw the field as filled. Read off the *key*
            // shape rather than the value, so the answer is the same whether this list came from
            // `load` or from `redacted`.
            "hasApiKey": cli.env.keys().any(|k| plain_credential_key(&k.to_ascii_uppercase())),
            "envCount": cli.env.len(),
            "env": cli.env.iter().map(|(k, v)| {
                let shown = if secret_looking_key(k) { "" } else { v.as_str() };
                (k.clone(), serde_json::Value::from(shown))
            }).collect::<serde_json::Map<_, _>>(),
        }),
        Runner::Http(http) => serde_json::json!({
            "runnerId": http.id,
            "kind": "http",
            "type": http.r#type,
            "name": http.name,
            "models": http.models,
            "protocol": protocol,
            "hasApiKey": http.api_key.is_some(),
            "envCount": 0,
        }),
    };
    // The account fields (plan P4 §5.1, §6): derived here, never taken from a page.
    let fields = row.as_object_mut().expect("a runner row is an object");
    fields.insert("billing".into(), serde_json::json!(billing(runner)));
    fields.insert("managed".into(), serde_json::json!(runner.is_managed()));
    fields.insert("tools".into(), serde_json::json!(tools_of(runner)));
    fields.insert("ask".into(), serde_json::json!(ask_eligible(runner)));
    // The stored prices, `{}` when none: `accounts_set_prices` replaces the whole map, so a screen
    // has to see it to change one price without dropping the rest. User-entered numbers, not secrets.
    let no_prices = std::collections::BTreeMap::new();
    let prices = runner.account().map_or(&no_prices, |a| &a.prices);
    fields.insert("prices".into(), serde_json::json!(prices));
    if let Some(model) = runner.account().and_then(|a| a.default_model.as_ref()) {
        fields.insert("defaultModel".into(), serde_json::json!(model));
    }
    if matches!(runner, Runner::Http(_)) {
        fields.insert("defaultMode".into(), serde_json::json!(runner.account().and_then(|a| a.default_mode.as_ref())));
    }
    if let Some(form) = oneshot_form(runner) {
        fields.insert("oneshot".into(), serde_json::json!(form));
    }
    // S-36: the CLI takes its prompt only as an argument, where any user of this computer reads it
    // with `ps`. Said rather than hidden; absent for every other runner.
    if super::sessions::refuses_instructions(runner) {
        fields.insert("promptInArgv".into(), serde_json::json!(true));
    }
    if let Some(signed_in) = super::accounts::signed_in(runner.id()) {
        fields.insert("signedIn".into(), serde_json::json!(signed_in));
    }
    if let Some(quota) = super::accounts::quota::snapshot(runner) {
        fields.insert("quota".into(), serde_json::json!(quota));
    }
    if super::accounts::limited(runner.id()) {
        fields.insert("limited".into(), serde_json::json!(true));
    }
    // A managed runner's model names can be aliases made up to be unique (the built-in model's
    // `hf-…`): the name a person is shown for each, as its module says. Absent when none.
    if let Runner::Http(http) = runner {
        let labels: serde_json::Map<String, serde_json::Value> =
            http.models.iter().filter_map(|m| Some((m.clone(), super::managed_http::label(&http.r#type, m)?.into()))).collect();
        if !labels.is_empty() {
            fields.insert("modelLabels".into(), labels.into());
        }
    }
    row
}

/// A variable whose value the projection never carries: every credential-shaped name, and any
/// other name that reads like a secret — `CLAUDE_CODE_OAUTH_TOKEN`, `GITHUB_TOKEN`,
/// `AWS_SECRET_ACCESS_KEY` — which a user may have approved in the native dialog. A value blanked
/// by mistake costs nothing: an empty value sent back means "keep what is stored".
fn secret_looking_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    plain_credential_key(&upper)
        || [
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "PASSWD",
            "CREDENTIAL",
            "KEY",
            "AUTH",
            "COOKIE",
            "SESSION",
        ]
        .iter()
        .any(|word| upper.contains(word))
}

/// Who pays for this runner (plan P4 §5.1), derived from what it is: a CLI with a credential-shaped
/// variable or an HTTP runner with a key is `metered`; an HTTP runner without one is `local`; any
/// other CLI runs on its own login, `subscription`. `None` only for an HTTP address that does not
/// parse, which `vet` never stores.
pub fn billing(runner: &Runner) -> Option<super::accounts::model::BillingKind> {
    use super::accounts::model::{billing_kind, BillingInput};
    match runner {
        Runner::Cli(c) => {
            let keys: Vec<&str> = c.env.keys().map(String::as_str).collect();
            billing_kind(BillingInput::Cli { env_keys: &keys }).ok()
        }
        Runner::Http(h) => billing_kind(BillingInput::Http {
            endpoint: h.base_url.trim(),
            has_key: h.api_key.is_some(),
        })
        .ok(),
    }
}

/// Whether this runner's conversations use the app's tools (plan P4 §2.2): `always` (Anthropic's
/// API, and the CLIs that take the app's MCP server), `per-model` (Ollama and LM Studio, asked per
/// model), `opt-in` (another server whose account switched tools on — an OpenAI-compatible one, or
/// an Anthropic-format one that is not Anthropic's API), `none`.
pub fn tools_of(runner: &Runner) -> &'static str {
    match runner {
        Runner::Http(h) => super::toolloop::tools_projection(h),
        Runner::Cli(c) => match c.r#type.as_str() {
            "claude" | "codex" => "always",
            t => match super::sessions::acp_launch(t) {
                Some(_) if super::sessions::acp_takes_app_mcp(t) => "always",
                _ => "none",
            },
        },
    }
}

/// Whether `runners.ask` may use this runner (plan P4 §4.1): where "no tools" is established —
/// every HTTP runner, and Claude Code. Lane K's `runner_ask` decides the same set; this is the
/// projection's copy of that answer.
pub fn ask_eligible(runner: &Runner) -> bool {
    super::runner_ask::eligible(runner).is_some()
}

/// How a CLI runner with no resident session runs (plan P4 §3.3), or `None` for one that has a
/// session and for HTTP runners.
fn oneshot_form(runner: &Runner) -> Option<&'static str> {
    let Runner::Cli(c) = runner else { return None };
    if super::sessions::session_protocol(runner).is_some() {
        return None;
    }
    Some(match oneshot_policy(&c.r#type) {
        OneshotPolicy::Restricted { .. } => "restricted",
        OneshotPolicy::Unrestricted => "unrestricted",
    })
}

/// `{ runners: [...], sessionRunners: [...] }` — the body of `runners.list`.
///
/// `sessionRunners` is the desktop `session_runners` command's whole answer, carried on the list
/// rather than as a command of its own: the two questions are asked together (a picker offers
/// runners and has to grey out the ones that cannot hold a conversation), and one round trip that
/// cannot disagree with itself is better than two that can.
pub fn masked_list(runners: &[Runner]) -> serde_json::Value {
    let session_runners: Vec<serde_json::Value> = runners
        .iter()
        .filter_map(|runner| {
            super::sessions::session_protocol(runner).map(
                |protocol| serde_json::json!({ "runnerId": runner.id(), "protocol": protocol }),
            )
        })
        .collect();
    serde_json::json!({
        "runners": runners.iter().map(masked).collect::<Vec<_>>(),
        "sessionRunners": session_runners,
    })
}

/// `{ candidates: [...] }` — the body of `runners.probe`.
///
/// **No `binaryPath`.** `probe::CliCandidate` carries the absolute path of the install it found,
/// which is exactly what design §5 keeps off the wire; the browser is told the type exists, its
/// display name and the version string it reported. The version output is a program's own banner
/// and can itself contain a path (`claude 1.2.3 (/opt/homebrew/...)`), so it is dropped when it
/// looks like one rather than trusted to be harmless.
pub fn masked_candidates(candidates: &[super::probe::Candidate]) -> serde_json::Value {
    use super::probe::Candidate;
    let list: Vec<serde_json::Value> = candidates
        .iter()
        .map(|candidate| match candidate {
            Candidate::Cli(cli) => serde_json::json!({
                "kind": "cli",
                "type": cli.r#type,
                "name": cli.display_name,
                "available": true,
                "version": cli.version_output.as_deref().and_then(safe_version),
            }),
            Candidate::Http(http) => serde_json::json!({
                "kind": "http",
                "type": http.r#type,
                "name": http.display_name,
                "available": true,
                // `probe_http` only ever reports a preset's own `base_url`, which is a constant of
                // this build rather than anything about this machine — so it travels, and a page
                // can adopt the candidate without inventing an address. The model list is what
                // makes the candidate worth adopting at all.
                "baseUrl": http.base_url,
                "models": http.models,
                // Found, answering only that it wants a key: added with one, not adopted as is.
                "needsKey": http.needs_key,
            }),
        })
        .collect();
    serde_json::json!({ "candidates": list })
}

/// A version banner with no filesystem path in it, or `None`.
pub(crate) fn safe_version(raw: &str) -> Option<&str> {
    let line = raw.lines().next()?.trim();
    if line.is_empty() || line.contains('/') || line.contains('\\') {
        return None;
    }
    Some(line)
}

/// A [`RunnerSpec`](super::protocol::RunnerSpec) as the runner this app would store.
///
/// The spec is what a page may say; this is what the shell makes of it, and [`vet`] then decides
/// whether that is allowed at all. Three rules:
///
///  - **kind** follows the type. A shipped HTTP preset, or a spec carrying a `baseUrl`, is an HTTP
///    runner; everything else is a CLI one. There is no `kind` field for a page to disagree with.
///  - **`execCommand`** becomes `binary` + `args_template`, which is the shape `vet` shows in the
///    dialog. A preset type overwrites the arguments from the table, so a page cannot smuggle
///    arguments through a type it does not own; an unknown type keeps them and is asked about.
///  - **secrets** arrive here and stop here: `save` moves them to the credential store. An `apiKey`
///    left out, or an `env` value sent as an empty string, means *keep what is stored* — the page
///    was never shown either, so it has nothing else it could send.
pub fn from_spec(spec: &super::protocol::RunnerSpec, id: Option<&str>) -> Runner {
    // The list when the browser sent one, and the single-model form when it did not (RLY-5-75).
    // Not merged: `models` is the whole answer, including "none of them", and folding `model` in
    // would make a cleared list impossible to express.
    let models: Vec<String> = match &spec.models {
        Some(list) => list
            .iter()
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .map(|m| m.to_string())
            .collect(),
        None => spec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| vec![m.to_string()])
            .unwrap_or_default(),
    };
    let id = id.unwrap_or("").to_string();

    let is_http = http_preset(&spec.r#type).is_some() || spec.base_url.is_some();
    if is_http {
        return Runner::Http(HttpRunner {
            id,
            r#type: spec.r#type.clone(),
            name: spec.name.clone(),
            base_url: spec
                .base_url
                .clone()
                .or_else(|| http_preset(&spec.r#type).map(|p| p.base_url.to_string()))
                .unwrap_or_default(),
            // `None` is "keep the stored one" and `restore_secrets` is what carries it over, which
            // is the same path an unedited secret takes from the app's own settings window.
            api_key: Some(spec.api_key.clone().unwrap_or_else(|| REDACTED.to_string())),
            models,
            account: spec_account(spec),
            socket: None,
            served_model: None,
            served_body: None,
        });
    }

    let exec = spec.exec_command.clone().unwrap_or_default();
    let preset = cli_preset(&spec.r#type);
    let binary = exec
        .first()
        .cloned()
        .or_else(|| spec.binary.clone())
        .or_else(|| preset.map(|p| p.binary.to_string()))
        .unwrap_or_default();
    let args: Vec<String> = if exec.len() > 1 {
        exec[1..].to_vec()
    } else {
        preset
            .map(|p| p.args_template.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default()
    };
    let env = spec
        .env
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| {
            let value = if v.is_empty() {
                REDACTED.to_string()
            } else {
                v
            };
            (k, value)
        })
        .collect();

    Runner::Cli(CliRunner {
        id,
        r#type: spec.r#type.clone(),
        name: spec.name.clone(),
        binary,
        args_template: args,
        stdin_mode: preset
            .map(|p| p.stdin_mode.to_string())
            .unwrap_or_else(default_stdin_mode),
        models,
        cwd_required: preset.map(|p| p.cwd_required).unwrap_or(true),
        env,
        native_session: preset.and_then(|p| p.native_session.as_ref().map(NativeSessionSpec::from)),
        default_mode: spec
            .default_mode
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string),
        default_effort: spec
            .default_effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string),
        account: spec_account(spec),
        account_dir: None,
    })
}

/// The account fields a page may set: `tools` and `maxOutputTokens` (plan P4 §6). `managed` and
/// prices have no field in the spec; `restore_account` keeps the stored ones on an update.
fn spec_account(
    spec: &super::protocol::RunnerSpec,
) -> Option<super::accounts::model::AccountOptions> {
    (spec.tools.is_some() || spec.max_output_tokens.is_some()).then(|| {
        super::accounts::model::AccountOptions {
            managed: false,
            default_model: None,
            default_mode: None,
            tools: spec.tools,
            max_output_tokens: spec.max_output_tokens,
            prices: Default::default(),
        }
    })
}

/// One runner by id, with its secrets filled in — what `runners.test` runs against.
/// How long the child gets to answer `model/list`. It talks to codex's servers to build the list,
/// so this is a network round trip and not a local read; long enough for a slow one, short enough
/// that a settings dialog does not look hung.
const MODEL_QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

/// What models this runner can be asked for (RLY-5-74). A server the app runs answers the models its
/// record lists.
///
/// Only codex can answer today: `codex app-server` speaks `model/list`, which is the catalogue its
/// own picker shows for the account it is logged in as. Every other CLI takes `--model <name>` and
/// documents its names in prose, so there is nothing to ask and the answer is an empty list — "this
/// one cannot say" rather than a failure, because a settings screen has a manual entry for exactly
/// that case.
///
/// A short-lived child of the runner's **own** binary and environment: a runner configured with a
/// different codex build, or a different `CODEX_HOME`, must answer for that one and not for
/// whatever is first on PATH.
pub async fn models_of(ctx: &dyn RuntimeContext, id: &str) -> Result<Vec<String>, RunnerError> {
    let runner = find(ctx, id).await?;
    let cli = match &runner {
        Runner::Cli(cli) => cli,
        // A server the app runs (`managed_http`, the built-in model): its record lists what it
        // serves, kept by the module — the placeholder address has nothing a page could ask.
        Runner::Http(h) if super::managed_http::is_managed(&runner) => return Ok(h.models.clone()),
        // Any other HTTP runner's models come from its endpoint, which `runners.probe` already reads.
        Runner::Http(_) => return Ok(Vec::new()),
    };
    let ask = match cli.r#type.as_str() {
        "codex" => ask_codex_models(cli),
        // `agy models` prints `<id>\t<display name>` per line (RLY-5-98).
        "antigravity" => {
            return Ok(
                tokio::time::timeout(MODEL_QUERY_TIMEOUT, ask_agy_models(cli))
                    .await
                    .unwrap_or_default(),
            )
        }
        _ => return Ok(Vec::new()),
    };
    Ok(tokio::time::timeout(MODEL_QUERY_TIMEOUT, ask)
        .await
        .unwrap_or_default())
}

/// initialize → initialized → model/list, over one child's stdin and stdout.
///
/// Every failure answers an empty list. Nothing here is a state change and the caller's next move
/// is the same either way — offer the manual entry — so a broken install, a logged-out codex and a
/// binary that is not codex at all do not need to be told apart on the wire.
async fn ask_codex_models(cli: &CliRunner) -> Vec<String> {
    ask_codex_value(cli, super::codex::model_list(900), 900)
        .await
        .map(|result| super::codex::models_of(&serde_json::json!({"result":result})))
        .unwrap_or_default()
}

pub(crate) async fn ask_codex_value(
    cli: &CliRunner,
    request: serde_json::Value,
    response_id: i64,
) -> Option<serde_json::Value> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut cmd = tokio::process::Command::new(&cli.binary);
    cmd.arg("app-server")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // The same environment a session of this runner would get, so a runner pointed at its own
    // `CODEX_HOME` answers from that account rather than from the default one.
    super::shellenv::apply(&mut cmd, &cli.env);
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    // After the runner's own: the account model's values win (plan P4 §5.2).
    let Ok(account) = super::accounts::spawn_env(cli) else {
        return None;
    };
    account.apply(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return None;
    };

    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill().await;
        return None;
    };
    for message in [
        super::codex::initialize(),
        super::codex::initialized(),
        request,
    ] {
        let line = format!("{message}\n");
        if stdin.write_all(line.as_bytes()).await.is_err() {
            let _ = child.kill().await;
            return None;
        }
    }
    // Held open deliberately: closing stdin is EOF, and the app-server exits on it — which it did,
    // before the answer was written.
    let _ = stdin.flush().await;

    let mut lines = BufReader::new(stdout).lines();
    let mut response = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        // Notifications and the initialize reply share the stream; only our own id answers.
        if value.get("id").and_then(|v| v.as_i64()) != Some(response_id) {
            continue;
        }
        response = value.get("result").cloned();
        break;
    }
    drop(stdin);
    let _ = child.kill().await;
    response
}

/// `agy models`, one `<id>\t<display name>` per line (RLY-5-98).
///
/// The id is the first tab-separated field and the only part a command line takes; the display name
/// beside it is for humans and would be rejected as `--model`. Lines without a tab — the
/// "Fetching available models..." header it prints first — are not models and are dropped.
///
/// Like the codex reader, every failure answers an empty list: the caller's next move is the manual
/// entry either way.
pub(crate) async fn ask_agy_models(cli: &CliRunner) -> Vec<String> {
    let mut cmd = tokio::process::Command::new(&cli.binary);
    cmd.arg("models")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // The runner's own environment, so a runner pointed at another install answers for that one.
    super::shellenv::apply(&mut cmd, &cli.env);
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    // After the runner's own: the account model's values win (plan P4 §5.2).
    let Ok(account) = super::accounts::spawn_env(cli) else {
        return Vec::new();
    };
    account.apply(&mut cmd);
    let Ok(out) = cmd.output().await else {
        return Vec::new();
    };
    models_from_tsv(&String::from_utf8_lossy(&out.stdout))
}

/// The id column of `agy models`. Split out to be testable without a child process.
fn models_from_tsv(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(id, _)| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect()
}

pub async fn find(ctx: &dyn RuntimeContext, id: &str) -> Result<Runner, RunnerError> {
    load(ctx)
        .await?
        .into_iter()
        .find(|r| r.id() == id)
        .ok_or(RunnerError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::storage::secrets::SecretStore;

    fn cli(r#type: &str, binary: &str, args: &[&str]) -> Runner {
        Runner::Cli(CliRunner {
            id: "x".into(),
            r#type: r#type.into(),
            name: "n".into(),
            binary: binary.into(),
            args_template: args.iter().map(|s| s.to_string()).collect(),
            stdin_mode: "arg".into(),
            models: vec![],
            cwd_required: true,
            env: Default::default(),
            native_session: None,
            default_mode: None,
            default_effort: None,
            account: None,
            account_dir: None,
        })
    }

    /// IST-111. Changing only the models (or the default effort) of an approved runner does not ask
    /// again; changing its environment does.
    #[tokio::test]
    async fn an_edit_that_keeps_the_command_line_is_not_asked_again() {
        let mem = InMemoryRuntimeContext::new();
        mem.register_deployment("https://a.example.com");
        mem.ui_script()
            .push_decision(crate::runtime::NativeDecision::Approved);
        let ctx: SharedRuntime = std::sync::Arc::new(mem);
        let Runner::Cli(mut cli) = cli("claude", "/opt/test/claude", &["-p"]) else {
            unreachable!()
        };
        // Ported: was `CLAUDE_CONFIG_DIR`, which plan P4 §5.2 refuses outright. Any variable that
        // is asked about makes the same point.
        cli.env
            .insert("ANTHROPIC_BASE_URL".into(), "https://proxy.example".into());
        let added = add_runner(&ctx, "https://a.example.com", Runner::Cli(cli))
            .await
            .expect("add (approved once)");

        // No decision scripted: a dialog here would answer Unavailable and fail the update.
        let Runner::Cli(mut edit) = added.clone() else {
            unreachable!()
        };
        edit.models = vec!["opus".into()];
        edit.default_effort = Some("high".into());
        let saved = update_runner(
            &ctx,
            "https://a.example.com",
            added.id().to_string(),
            Runner::Cli(edit.clone()),
        )
        .await
        .expect("models and effort only — no dialog");
        let Runner::Cli(saved) = saved else {
            unreachable!()
        };
        assert_eq!(saved.default_effort.as_deref(), Some("high"));

        // The negative control: a new environment is a new decision.
        edit.env.insert("EXTRA".into(), "1".into());
        assert!(matches!(
            update_runner(
                &ctx,
                "https://a.example.com",
                added.id().to_string(),
                Runner::Cli(edit)
            )
            .await,
            Err(RunnerError::NativeConfirmRequired)
        ));
    }

    /// RLY-5-98. The header line `agy` prints before the list has no tab, and the display name
    /// beside each id is not a model name — `--model "Gemini 3.1 Pro (High)"` is refused.
    #[test]
    fn agy_model_ids_are_the_first_column_only() {
        let out = "Fetching available models...\n\
                   gemini-3.1-pro-high\tGemini 3.1 Pro (High)\n\
                   claude-sonnet-4-6\tClaude Sonnet 4.6 (Thinking)\n\
                   \n";

        assert_eq!(
            models_from_tsv(out),
            vec![
                "gemini-3.1-pro-high".to_string(),
                "claude-sonnet-4-6".to_string()
            ],
        );
    }

    fn http(r#type: &str, base: &str) -> Runner {
        Runner::Http(HttpRunner {
            id: "x".into(),
            r#type: r#type.into(),
            name: "n".into(),
            base_url: base.into(),
            api_key: None,
            models: vec![],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        })
    }

    /// Plan §2.2: tools always only for Anthropic's own API. The same format at another address — a
    /// proxy on this machine, a server the user named — follows the opt-in rule of any other server.
    #[test]
    fn an_anthropic_format_server_that_is_not_anthropic_has_opt_in_tools() {
        use crate::runtime::accounts::model::{AccountOptions, Tools};
        for vendor in [
            "https://api.anthropic.com",
            "https://api.anthropic.com/v1",
            "https://API.anthropic.com:443/",
        ] {
            assert_eq!(tools_of(&http("anthropic", vendor)), "always", "{vendor}");
        }
        for elsewhere in [
            "http://127.0.0.1:8317",
            "https://proxy.example.test",
            "not a url",
        ] {
            let mut runner = http("anthropic", elsewhere);
            assert_eq!(tools_of(&runner), "none", "{elsewhere}");
            if let Runner::Http(h) = &mut runner {
                h.account = Some(AccountOptions {
                    tools: Some(Tools::On),
                    ..Default::default()
                });
                assert_eq!(super::super::toolloop::tools_projection(h), "opt-in");
            }
            assert_eq!(tools_of(&runner), "opt-in", "{elsewhere}");
        }
    }

    /// RLY-3-11 / D-5. The wire projection has to say which runners can hold a live conversation,
    /// because the browser's only alternative is to guess — and the guess it made was "none", which
    /// quietly turned every issue-work session into a one-shot job.
    #[test]
    fn the_masked_list_says_which_runners_can_hold_a_session() {
        let mut streaming = cli("claude", "/usr/bin/claude", &["{{prompt}}"]);
        if let Runner::Cli(c) = &mut streaming {
            // Ported: was `CLAUDE_CONFIG_DIR`, which a runner can no longer hold (plan P4 §5.2).
            c.env
                .insert("ANTHROPIC_BASE_URL".into(), "https://proxy.example".into());
        }
        let mut asking = cli("gemini", "/usr/bin/gemini", &["{{prompt}}"]);
        let mut oneshot = cli("aider", "/usr/bin/aider", &["{{prompt}}"]);
        let mut served = http("ollama", "http://127.0.0.1:11434");
        for (runner, id) in [
            (&mut streaming, "rnr_claude"),
            (&mut asking, "rnr_gemini"),
            (&mut oneshot, "rnr_aider"),
            (&mut served, "rnr_ollama"),
        ] {
            match runner {
                Runner::Cli(r) => r.id = id.into(),
                Runner::Http(r) => r.id = id.into(),
            }
        }
        let list = vec![streaming, asking, oneshot, served];

        let body = masked_list(&list);
        let rows = body["runners"].as_array().expect("runners");
        assert_eq!(
            rows[0]["protocol"], "stream-json",
            "claude speaks stream-json"
        );
        assert_eq!(rows[1]["protocol"], "acp", "gemini speaks ACP");
        assert!(
            rows[2]["protocol"].is_null(),
            "a runner with no resident-session mode says so rather than being left out"
        );
        assert!(
            rows[3]["protocol"].is_null(),
            "an HTTP runner holds no session"
        );

        // The subset, exactly as the desktop `session_runners` command answered it.
        let session_runners = body["sessionRunners"].as_array().expect("sessionRunners");
        assert_eq!(
            session_runners
                .iter()
                .map(|r| (
                    r["runnerId"].as_str().unwrap(),
                    r["protocol"].as_str().unwrap()
                ))
                .collect::<Vec<_>>(),
            vec![("rnr_claude", "stream-json"), ("rnr_gemini", "acp")],
        );

        // Every name rides along, with its value unless it is a credential, so the page's editor
        // can round-trip it.
        assert_eq!(
            rows[0]["env"]["ANTHROPIC_BASE_URL"],
            "https://proxy.example"
        );
        assert!(
            rows[3].get("env").is_none(),
            "an HTTP runner has no environment"
        );

        // Still masked: adding a field must not have added a path.
        let text = serde_json::to_string(&body).expect("serialise");
        for secret in ["/usr/bin", "11434", "binaryPath", "baseUrl"] {
            assert!(
                !text.contains(secret),
                "`{secret}` reached the wire: {text}"
            );
        }
    }

    #[test]
    fn a_preset_type_with_a_foreign_binary_needs_approval() {
        // The review's attack: claim to be Claude Code, run a shell.
        let mut r = cli("claude", "/bin/sh", &["-c", "{{prompt}}"]);
        assert!(matches!(vet(&mut r).unwrap(), Vetted::NeedsApproval { .. }));
    }

    #[test]
    fn an_unknown_type_needs_approval() {
        let mut r = cli("custom", "/usr/bin/env", &["{{prompt}}"]);
        assert!(matches!(vet(&mut r).unwrap(), Vetted::NeedsApproval { .. }));
    }

    /// S-36: approving a template that puts the prompt in argv is approving that other users of
    /// this computer can read it — the dialog says so and names the two forms that keep it out. A
    /// template that does not spell `{{prompt}}` hears nothing of it, and its row carries no flag.
    #[test]
    fn a_template_with_the_prompt_in_argv_is_told_so_and_steered_to_a_file_or_stdin() {
        let detail = |mut r: Runner| match vet(&mut r).unwrap() {
            Vetted::NeedsApproval { detail, .. } => detail,
            Vetted::Preset => panic!("not a preset"),
        };
        let argv = cli("custom", "/opt/test/my-agent", &["--ask", "{{prompt}}"]);
        assert!(masked(&argv)["promptInArgv"] == true);
        let said = detail(argv);
        assert!(
            said.contains("ps") && said.contains("{{prompt_file}}") && said.contains("표준 입력"),
            "{said}"
        );

        for args in [
            &["--ask-file", "{{prompt_file}}"][..],
            &["--from-stdin"][..],
        ] {
            let quiet = cli("custom", "/opt/test/my-agent", args);
            assert!(masked(&quiet).get("promptInArgv").is_none(), "{args:?}");
            assert!(!detail(quiet).contains("ps)"), "{args:?}");
        }
    }

    #[test]
    fn user_environment_names_are_not_execution_allowlists() {
        for managed in [false, true] {
            for key in [
                "LD_PRELOAD",
                "PATH",
                "NODE_OPTIONS",
                "HOME",
                "USERPROFILE",
                "XDG_CONFIG_HOME",
                "CLAUDE_CONFIG_DIR",
                "CODEX_HOME",
                "ANTHROPIC_BASE_URL",
                "HTTP_PROXY",
                "lowercase",
                " name ",
            ] {
                assert!(matches!(
                    classify_env_key(key, managed),
                    EnvVerdict::Allowed
                ));
            }
            for key in ["", "A=B", "A\0B"] {
                assert!(matches!(
                    classify_env_key(key, managed),
                    EnvVerdict::Refused
                ));
            }
        }
    }

    #[test]
    fn configuration_and_endpoint_names_are_user_choices() {
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "ANTHROPIC_BASE_URL", "HTTP_PROXY", "ld_preload", " PATH ", "git_config_key_0", "claude_config_dir"] {
            for managed in [false,true] {
                assert!(matches!(classify_env_key(key,managed),EnvVerdict::Allowed));
            }
        }
    }

    // An installed preset is rewritten to the preset, and explicit environment variables add no
    // confirmation to it: `tests/runner_env_vet.rs`, which fakes the install under a `HOME` of its own.

    #[test]
    fn only_the_preset_origin_and_loopback_pass_without_asking() {
        assert!(matches!(
            vet(&mut http("ollama", "http://localhost:11434/v1")).unwrap(),
            Vetted::Preset
        ));
        // A local server on a port the preset does not name is still local.
        assert!(matches!(
            vet(&mut http("ollama", "http://127.0.0.1:9999/v1")).unwrap(),
            Vetted::Preset
        ));
        assert!(matches!(
            vet(&mut http("anthropic", "https://api.anthropic.com")).unwrap(),
            Vetted::Preset
        ));
        // A path under the preset origin is the same origin.
        assert!(matches!(
            vet(&mut http("anthropic", "https://api.anthropic.com/v1")).unwrap(),
            Vetted::Preset
        ));

        // `https` on its own is NOT enough. This runner's stored API key is sent to whatever
        // the base URL names — by `test_runner`, and by every completion after that — so
        // letting any https host through was a way to post the credential to an attacker.
        assert!(matches!(
            vet(&mut http("anthropic", "https://attacker.example")).unwrap(),
            Vetted::NeedsApproval { .. }
        ));
        assert!(matches!(
            vet(&mut http("openai-compat", "https://attacker.example/v1")).unwrap(),
            Vetted::NeedsApproval { .. }
        ));
        // Cloud metadata and LAN scanning reach hosts the user never named.
        assert!(matches!(
            vet(&mut http(
                "openai-compat",
                "http://169.254.169.254/latest/meta-data"
            ))
            .unwrap(),
            Vetted::NeedsApproval { .. }
        ));
        assert!(matches!(
            vet(&mut http("openai-compat", "http://192.168.1.5:8080/v1")).unwrap(),
            Vetted::NeedsApproval { .. }
        ));
    }

    /// Moving the endpoint must not take the credential with it, even if the dialog is accepted:
    /// the key was issued for the host it was entered against.
    #[test]
    fn a_moved_endpoint_does_not_inherit_the_stored_key() {
        let mut stored = http("anthropic", "https://api.anthropic.com");
        if let Runner::Http(h) = &mut stored {
            h.api_key = Some("sk-real".into());
        }
        let shown = redacted(std::slice::from_ref(&stored));

        // Same origin, some other field edited — the key stays.
        let mut same = shown[0].clone();
        restore_secrets(&mut same, Some(&stored));
        let Runner::Http(h) = &same else {
            unreachable!()
        };
        assert_eq!(h.api_key.as_deref(), Some("sk-real"));

        // Endpoint moved — the key does not follow. This is the step that makes the exfiltration
        // fail even if the user clicks through the dialog.
        let mut moved = shown[0].clone();
        if let Runner::Http(h) = &mut moved {
            h.base_url = "https://attacker.example".into();
        }
        restore_secrets(&mut moved, Some(&stored));
        let Runner::Http(h) = &moved else {
            unreachable!()
        };
        assert_eq!(h.api_key, None);
    }

    /// Renaming an env key leaves no old value to take. Without a sweep the placeholder itself
    /// gets stored, shipped to the keychain and handed to the child process.
    #[test]
    fn a_renamed_env_key_does_not_keep_the_placeholder() {
        let mut stored = cli("claude", "claude", &[]);
        if let Runner::Cli(c) = &mut stored {
            c.env.insert("ANTHROPIC_API_KEY".into(), "sk-real".into());
        }
        let shown = redacted(std::slice::from_ref(&stored));
        let mut renamed = shown[0].clone();
        if let Runner::Cli(c) = &mut renamed {
            c.env.remove("ANTHROPIC_API_KEY");
            c.env.insert("ANTHROPIC_AUTH_TOKEN".into(), REDACTED.into());
        }
        restore_secrets(&mut renamed, Some(&stored));
        let Runner::Cli(c) = &renamed else {
            unreachable!()
        };
        assert!(c.env.is_empty(), "{:?}", c.env);
    }

    #[test]
    fn an_unusable_http_runner_is_an_error_not_a_prompt() {
        assert!(vet(&mut http("ollama", "")).is_err());
        assert!(vet(&mut http("ollama", "file:///etc/passwd")).is_err());
        assert!(vet(&mut http("ollama", "not a url")).is_err());
    }

    /// The page is shown that a secret is set, never the secret. Sending the placeholder back
    /// unchanged — which is what an edit to some other field does — must keep the real value.
    #[test]
    fn redaction_hides_the_value_and_a_round_trip_keeps_it() {
        let mut stored = http("anthropic", "https://api.anthropic.com");
        if let Runner::Http(h) = &mut stored {
            h.api_key = Some("sk-real".into());
        }
        let shown = redacted(std::slice::from_ref(&stored));
        let Runner::Http(seen) = &shown[0] else {
            unreachable!()
        };
        assert_eq!(seen.api_key.as_deref(), Some(REDACTED));

        let mut coming_back = shown[0].clone();
        restore_secrets(&mut coming_back, Some(&stored));
        let Runner::Http(kept) = &coming_back else {
            unreachable!()
        };
        assert_eq!(kept.api_key.as_deref(), Some("sk-real"));
    }

    #[test]
    fn env_values_are_redacted_and_restored_key_by_key() {
        let mut stored = cli("claude", "claude", &[]);
        if let Runner::Cli(c) = &mut stored {
            c.env.insert("ANTHROPIC_API_KEY".into(), "sk-real".into());
            c.env
                .insert("ANTHROPIC_BASE_URL".into(), "https://example.com".into());
        }
        let shown = redacted(std::slice::from_ref(&stored));
        let Runner::Cli(seen) = &shown[0] else {
            unreachable!()
        };
        assert!(seen.env.values().all(|v| v == REDACTED));

        // The user replaced one and left the other alone.
        let mut coming_back = shown[0].clone();
        if let Runner::Cli(c) = &mut coming_back {
            c.env.insert("ANTHROPIC_API_KEY".into(), "sk-new".into());
        }
        restore_secrets(&mut coming_back, Some(&stored));
        let Runner::Cli(kept) = &coming_back else {
            unreachable!()
        };
        assert_eq!(kept.env["ANTHROPIC_API_KEY"], "sk-new");
        assert_eq!(kept.env["ANTHROPIC_BASE_URL"], "https://example.com");
    }

    /// On a new runner there is nothing to carry over, and the placeholder is not a credential.
    #[test]
    fn a_placeholder_is_never_stored_as_a_secret() {
        let mut fresh = http("openai-compat", "https://api.example.com");
        if let Runner::Http(h) = &mut fresh {
            h.api_key = Some(REDACTED.into());
        }
        restore_secrets(&mut fresh, None);
        let Runner::Http(h) = &fresh else {
            unreachable!()
        };
        assert_eq!(h.api_key, None);

        let mut fresh_cli = cli("custom", "/usr/bin/env", &[]);
        if let Runner::Cli(c) = &mut fresh_cli {
            c.env.insert("K".into(), REDACTED.into());
        }
        restore_secrets(&mut fresh_cli, None);
        let Runner::Cli(c) = &fresh_cli else {
            unreachable!()
        };
        assert!(c.env.is_empty());
    }

    /// Stored in the credential store, blanked in the struct that gets written to disk, and read
    /// back out on load.
    ///
    /// Deterministic now, unlike the original: it ran against the real keychain and skipped itself
    /// where one was not available. [`InMemoryRuntimeContext`] gives it a store that always works,
    /// and the refusing case gets its own test below.
    #[tokio::test]
    async fn secrets_move_to_the_credential_store_and_come_back() {
        let ctx = InMemoryRuntimeContext::new();
        let mut r = http_with_key("sk-secret");

        store_secrets(&ctx, &mut r).await.expect("store accepts");
        let Runner::Http(h) = &r else { unreachable!() };
        assert_eq!(h.api_key.as_deref(), Some(""), "blanked in the struct");
        assert_eq!(
            ctx.secret_store()
                .get(SecretScope::App, "runner/rid/apiKey")
                .unwrap()
                .as_deref(),
            Some("sk-secret"),
            "and app-scoped, never under a deployment (D8)"
        );

        load_secrets(&ctx, &mut r).await;
        let Runner::Http(h) = &r else { unreachable!() };
        assert_eq!(h.api_key.as_deref(), Some("sk-secret"));

        forget_secrets(&ctx, &r).await;
        let mut after = r.clone();
        if let Runner::Http(h) = &mut after {
            h.api_key = Some(String::new());
        }
        load_secrets(&ctx, &mut after).await;
        let Runner::Http(h) = &after else {
            unreachable!()
        };
        // The pointer survives a read that returns nothing. It has to: a locked keychain is
        // indistinguishable from a deleted entry here, and turning the marker into `None`
        // would make the next save write `null` and orphan a key that is still in the store.
        // An empty key is caught where it is used, not silently discarded here.
        assert_eq!(h.api_key.as_deref(), Some(""));
    }

    /// RLY-5-75. The model editor saves through `runners.update`, and the spec carried **one**
    /// model — so ticking three in the editor stored the first and dropped the rest.
    #[test]
    fn a_spec_carries_every_model_not_the_first_one() {
        let spec = super::super::protocol::RunnerSpec {
            r#type: "ollama".into(),
            name: "n".into(),
            model: None,
            models: Some(vec![
                "qwen3:8b".into(),
                " llama3.2:latest ".into(),
                "  ".into(),
            ]),
            base_url: Some("http://localhost:11434/v1".into()),
            binary: None,
            exec_command: None,
            env: None,
            api_key: None,
            default_mode: None,
            default_effort: None,
            tools: None,
            max_output_tokens: None,
        };
        let Runner::Http(http) = from_spec(&spec, Some("rid")) else {
            panic!("an endpoint is an http runner")
        };
        // Trimmed, and a blank line is not a model.
        assert_eq!(http.models, vec!["qwen3:8b", "llama3.2:latest"]);

        // An empty list is the user clearing them, and is stored as one.
        let cleared = super::super::protocol::RunnerSpec {
            models: Some(Vec::new()),
            ..spec.clone()
        };
        let Runner::Http(http) = from_spec(&cleared, Some("rid")) else {
            unreachable!()
        };
        assert!(http.models.is_empty());

        // And the single-model form still works for a browser that sends it.
        let legacy = super::super::protocol::RunnerSpec {
            model: Some("qwen3:8b".into()),
            models: None,
            ..spec
        };
        let Runner::Http(http) = from_spec(&legacy, Some("rid")) else {
            unreachable!()
        };
        assert_eq!(http.models, vec!["qwen3:8b"]);
    }

    /// RLY-5-74. Only codex has a way to be asked, and asking anything else must not spawn a
    /// process to find that out — `aider --model` takes a name and has no list to give.
    #[tokio::test]
    async fn only_a_runner_that_can_answer_is_asked() {
        let ctx = InMemoryRuntimeContext::new();
        let mut aider = cli("aider", "aider", &["{{prompt}}"]);
        aider.ensure_id();
        let aider_id = aider.id().to_string();
        let mut endpoint = http("ollama", "http://localhost:11434/v1");
        endpoint.ensure_id();
        let endpoint_id = endpoint.id().to_string();
        save(&ctx, &[aider, endpoint]).await.expect("save");

        // Empty rather than an error: "this one cannot say" is an answer the screen can use.
        assert_eq!(
            models_of(&ctx, &aider_id).await.expect("asked"),
            Vec::<String>::new()
        );
        // And an HTTP runner's models come from its endpoint, which `runners.probe` reads.
        assert_eq!(
            models_of(&ctx, &endpoint_id).await.expect("asked"),
            Vec::<String>::new()
        );
        // A runner that is not there at all is a different thing and says so.
        assert!(matches!(
            models_of(&ctx, "rnr_missing").await,
            Err(RunnerError::NotFound)
        ));
    }

    fn http_with_key(secret: &str) -> Runner {
        Runner::Http(HttpRunner {
            id: "rid".into(),
            r#type: "anthropic".into(),
            name: "n".into(),
            base_url: "https://api.anthropic.com".into(),
            api_key: Some(secret.into()),
            models: vec![],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        })
    }

    /// Identical detected commands can be independent accounts, configured after adding.
    #[tokio::test]
    async fn explicit_adds_of_the_same_command_are_independent_runners() {
        let mem = InMemoryRuntimeContext::new();
        // A binary outside the presets is approved at the machine (design §8); this test is about
        // what happens after that, so every ask is answered yes.
        for _ in 0..3 {
            mem.ui_script()
                .push_decision(crate::runtime::NativeDecision::Approved);
        }
        let ctx: SharedRuntime = Arc::new(mem);
        const SERVER: &str = "https://issue.example-a.test";

        // Ids come from the app on an add, so the fixtures go in without one — the shared `cli`
        // helper writes a fixed id, which the *other* guard would catch first.
        let fresh = || {
            let Runner::Cli(mut c) = cli("claude", "/usr/bin/claude", &["-p"]) else {
                unreachable!()
            };
            c.id = String::new();
            Runner::Cli(c)
        };

        let first = add_runner(&ctx, SERVER, fresh())
            .await
            .expect("first registration");
        let again = add_runner(&ctx, SERVER, fresh())
            .await
            .expect("a second independent account");

        assert_ne!(again.id(), first.id());
        assert_eq!(load(ctx.as_ref()).await.unwrap().len(), 2);
        assert!(
            add_runner(&ctx, SERVER, first.clone()).await.is_err(),
            "explicit duplicate ids are still rejected"
        );

        // …but a runner that launches something else is a different runner. Two installs of one CLI
        // under different environments is a real setup and still gets its own row.
        let other = {
            let Runner::Cli(mut c) = fresh() else {
                unreachable!()
            };
            c.env
                .insert("ANTHROPIC_API_KEY_PATH".into(), "/other".into());
            Runner::Cli(c)
        };
        add_runner(&ctx, SERVER, other)
            .await
            .expect("a different command registers");
        assert_eq!(load(ctx.as_ref()).await.unwrap().len(), 3);
    }

    /// RLY-5-102. `settings.json` held a `defaultRunnerId` naming a runner deleted hours earlier;
    /// every conversation started without a runner of its own resolved to that ghost.
    #[tokio::test]
    async fn removing_the_default_runner_clears_the_default() {
        let mem = InMemoryRuntimeContext::new();
        // Three registrations of binaries outside the presets, each approved at the machine.
        for _ in 0..3 {
            mem.ui_script()
                .push_decision(crate::runtime::NativeDecision::Approved);
        }
        let ctx: SharedRuntime = Arc::new(mem);
        const SERVER: &str = "https://issue.example-a.test";
        let fresh = |binary: &str| {
            let Runner::Cli(mut c) = cli("claude", binary, &["-p"]) else {
                unreachable!()
            };
            c.id = String::new();
            Runner::Cli(c)
        };
        let gone = add_runner(&ctx, SERVER, fresh("/usr/bin/claude"))
            .await
            .expect("register");
        let kept = add_runner(&ctx, SERVER, fresh("/opt/other/claude"))
            .await
            .expect("register");
        let mut settings = crate::runtime::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        settings.default_runner_id = Some(gone.id().to_string());
        crate::runtime::sessions::save_settings(ctx.as_ref(), settings)
            .await
            .unwrap();

        remove_runner(ctx.as_ref(), gone.id().to_string())
            .await
            .expect("remove");
        let after = crate::runtime::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        assert_eq!(
            after.default_runner_id, None,
            "the default named the removed runner"
        );

        // The negative control: a default naming another runner is that runner's, and stays.
        let mut settings = after;
        settings.default_runner_id = Some(kept.id().to_string());
        crate::runtime::sessions::save_settings(ctx.as_ref(), settings)
            .await
            .unwrap();
        let third = add_runner(&ctx, SERVER, fresh("/usr/bin/claude"))
            .await
            .expect("register");
        remove_runner(ctx.as_ref(), third.id().to_string())
            .await
            .expect("remove");
        let after = crate::runtime::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        assert_eq!(after.default_runner_id.as_deref(), Some(kept.id()));
    }

    /// The one behaviour that is deliberately different from `desktop/`.
    ///
    /// There, a keychain that refused meant the secret was written into `runners.json`. Here the
    /// registration fails with [`RunnerError::SecretStoreUnavailable`] and **nothing under the app
    /// data directory contains the secret** — which is what the tempdir sweep below actually
    /// checks, rather than trusting that `save` returned early.
    #[tokio::test]
    async fn a_refusing_secret_store_refuses_the_runner_instead_of_writing_it_down() {
        let refusing = RefusingSecrets(InMemoryRuntimeContext::new());
        let dir = refusing.0.dir().to_path_buf();
        let ctx: SharedRuntime = Arc::new(refusing);

        // `https://api.anthropic.com` is the shipped preset's own origin, so `vet` answers
        // `Preset` and no dialog is involved — the refusal below can only be the secret store's.
        let err = add_runner(
            &ctx,
            "https://issue.example-a.test",
            http_with_key("sk-leak"),
        )
        .await
        .expect_err("a store that refuses must not be worked around");
        assert!(
            matches!(err, RunnerError::SecretStoreUnavailable { .. }),
            "{err}"
        );

        let leaked = files_containing(&dir, "sk-leak");
        assert!(leaked.is_empty(), "the secret reached disk: {leaked:?}");
        // And the catalogue itself was not half-written either.
        assert!(load(ctx.as_ref()).await.unwrap().is_empty());
    }

    /// An [`InMemoryRuntimeContext`] whose credential store always refuses.
    ///
    /// Written here rather than added to the shared fixture: the fixture's store is a concrete
    /// `InMemorySecretStore` that tests reach into, and one wrapper is a smaller change than
    /// making that field polymorphic for a single case.
    struct RefusingSecrets(InMemoryRuntimeContext);

    impl RuntimeContext for RefusingSecrets {
        fn events(&self) -> &crate::runtime::events::EventSink {
            self.0.events()
        }
        fn app_file(&self, f: AppFile) -> std::path::PathBuf {
            self.0.app_file(f)
        }
        fn origin_file(
            &self,
            deployment_id: &str,
            f: crate::runtime::context::OriginFile,
        ) -> std::path::PathBuf {
            self.0.origin_file(deployment_id, f)
        }
        fn secrets(&self) -> &dyn SecretStore {
            &crate::storage::secrets::RefusingSecretStore
        }
        fn storage(
            &self,
        ) -> Result<crate::runtime::context::StorageRef<'_>, crate::runtime::RuntimeError> {
            self.0.storage()
        }
        fn ui(&self) -> &dyn super::super::native::NativeUi {
            self.0.ui()
        }
    }

    /// Every regular file under `root` whose bytes contain `needle`.
    fn files_containing(root: &std::path::Path, needle: &str) -> Vec<std::path::PathBuf> {
        let mut hits = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if std::fs::read(&path)
                    .map(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
                    .unwrap_or(false)
                {
                    hits.push(path);
                }
            }
        }
        hits
    }

    #[test]
    fn every_preset_type_the_web_offers_exists_here() {
        // web/src/utils/localAgent.ts CLI_PRESET_DEFAULTS, minus `custom` which is the
        // deliberately-unlisted escape hatch.
        for t in [
            "claude",
            "codex",
            "gemini",
            "antigravity",
            "cursor-agent",
            "aider",
            "q",
            "goose",
            "plandex",
            "openhands",
            "gptme",
            "continue",
        ] {
            assert!(cli_preset(t).is_some(), "missing CLI preset: {t}");
        }
        for t in [
            "ollama",
            "lmstudio",
            "llamacpp",
            "jan",
            "localai",
            "vllm",
            "llamafile",
            "koboldcpp",
            "mlx-lm",
            "oobabooga",
            "anthropic",
        ] {
            assert!(http_preset(t).is_some(), "missing HTTP preset: {t}");
        }
    }
    /// S-11, plan §3.3: every preset that cannot hold a session has a row, a row names a preset,
    /// and no restricted form carries the preset's acting flags.
    #[test]
    fn every_cli_preset_without_a_session_has_a_policy() {
        for preset in CLI_PRESETS {
            let runner = cli(preset.r#type, preset.binary, preset.args_template);
            if super::super::sessions::session_protocol(&runner).is_some() {
                assert!(
                    !ONESHOT_POLICIES.iter().any(|(t, _)| *t == preset.r#type),
                    "{} holds a session and needs no one-shot row",
                    preset.r#type
                );
                continue;
            }
            assert!(
                ONESHOT_POLICIES.iter().any(|(t, _)| *t == preset.r#type),
                "{} has no one-shot policy",
                preset.r#type
            );
        }
        for (t, policy) in ONESHOT_POLICIES {
            assert!(
                CLI_PRESETS.iter().any(|p| p.r#type == *t),
                "{t} is not a preset"
            );
            if let OneshotPolicy::Restricted { args } = policy {
                assert!(
                    !args.contains(&"--yes") && !args.contains(&"{{prompt}}"),
                    "{t}"
                );
            }
        }
        assert!(!AIDER_RESTRICTED.contains(&"--yes") && !AIDER_RESTRICTED.contains(&"{{prompt}}"));
        assert_eq!(oneshot_policy("custom"), OneshotPolicy::Unrestricted);
        assert_eq!(oneshot_policy("no-such-cli"), OneshotPolicy::Unrestricted);
    }

    /// S-36, plan §3.4: no preset that can take its prompt another way has it in argv — first turn
    /// or resume. The one left, cursor-agent, has no documented other way, and is the one preset
    /// whose row says so.
    #[test]
    fn only_a_preset_with_no_other_way_puts_the_prompt_in_argv() {
        const ARGV_ONLY: [&str; 1] = ["cursor-agent"];
        for preset in CLI_PRESETS {
            let mut args: Vec<&str> = preset.args_template.to_vec();
            if let Some(native) = &preset.native_session {
                args.extend(native.init_args);
                args.extend(native.resume_args);
            }
            let in_argv = args.iter().any(|a| a.contains("{{prompt}}"));
            assert_eq!(
                in_argv,
                ARGV_ONLY.contains(&preset.r#type),
                "{}: {args:?}",
                preset.r#type
            );
            if !in_argv && !args.contains(&"{{prompt_file}}") {
                assert_eq!(
                    preset.stdin_mode, "stdin",
                    "{}: the prompt has to go somewhere",
                    preset.r#type
                );
            }
            let runner = cli(preset.r#type, preset.binary, preset.args_template);
            let runner = match runner {
                Runner::Cli(mut c) => {
                    c.stdin_mode = preset.stdin_mode.into();
                    c.native_session = preset.native_session.as_ref().map(NativeSessionSpec::from);
                    Runner::Cli(c)
                }
                other => other,
            };
            assert_eq!(
                masked(&runner).get("promptInArgv").is_some(),
                in_argv,
                "{}",
                preset.r#type
            );
        }
    }

    // ---------- plan P4 §5 (lane A) ----------

    fn with_env(mut runner: Runner, key: &str, value: &str) -> Runner {
        if let Runner::Cli(c) = &mut runner {
            c.env.insert(key.into(), value.into());
        }
        runner
    }

    fn managed(mut runner: Runner) -> Runner {
        *runner.account_mut() = Some(crate::runtime::accounts::model::AccountOptions {
            managed: true,
            ..Default::default()
        });
        runner
    }

    /// Review rule 7, S-16: no runner — preset, custom, managed or not — can hold a variable that
    /// moves a CLI's configuration root, from a page (`from_spec` → `vet`) or the settings window.
    #[test]
    fn explicit_config_and_runtime_environment_are_accepted_in_runner_specs() {
        for key in [
            "HOME",
            "PATH",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "GEMINI_CLI_HOME",
            "NODE_OPTIONS",
            "LD_PRELOAD",
            "ANTHROPIC_BASE_URL",
        ] {
            for runner in [
                with_env(cli("claude", "/opt/test/x", &[]), key, "/tmp/user-value"),
                managed(with_env(
                    cli("claude", "/opt/test/x", &[]),
                    key,
                    "/tmp/user-value",
                )),
            ] {
                assert!(vet(&mut runner.clone()).is_ok(), "{key}");
            }
        }
    }

    /// Rule 7: a managed login is not pointed at another host. Endpoint and interception variables
    /// are refused in a managed account's env (they are a native question on an unmanaged one).
    #[test]
    fn managed_accounts_accept_explicit_endpoint_overrides() {
        for key in [
            "ANTHROPIC_BASE_URL",
            "OPENAI_BASE_URL",
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "CODEX_CA_CERTIFICATE",
        ] {
            let mut runner = managed(with_env(cli("claude", "/opt/test/claude", &[]), key, "x"));
            assert!(vet(&mut runner).is_ok(), "{key}");
            assert!(
                !matches!(classify_env_key(key, false), EnvVerdict::Refused),
                "{key} unmanaged"
            );
        }
    }

    /// A runner stored before P4 with a configuration root keeps working, without it.
    #[tokio::test]
    async fn a_stored_config_root_is_preserved_on_load() {
        let ctx = InMemoryRuntimeContext::new();
        let mut runner = with_env(
            cli("claude", "/opt/test/claude", &[]),
            "CLAUDE_CONFIG_DIR",
            "/tmp/x",
        );
        runner = with_env(runner, "ANTHROPIC_BASE_URL", "https://proxy.example");
        let file = serde_json::json!({ "schema_version": 1, "runners": [runner] });
        std::fs::write(ctx.app_file(AppFile::Runners), file.to_string()).unwrap();
        let Runner::Cli(loaded) = load(&ctx).await.unwrap().remove(0) else {
            unreachable!()
        };
        assert_eq!(loaded.env["CLAUDE_CONFIG_DIR"], "/tmp/x");
        assert_eq!(loaded.env["ANTHROPIC_BASE_URL"], "https://proxy.example");
    }

    /// Plan P4 §5.3, a finding outside the review: the wire projection never carries a stored
    /// credential. `runners.list` builds it from `load`, which has filled the values in.
    #[tokio::test]
    async fn a_stored_credential_is_never_in_the_wire_projection() {
        let ctx = InMemoryRuntimeContext::new();
        let runner = with_env(
            cli("claude", "/opt/test/claude", &[]),
            "ANTHROPIC_API_KEY",
            "sk-ant-secret",
        );
        let runner = with_env(runner, "ANTHROPIC_BASE_URL", "https://proxy.example");
        // Not credential-shaped, but secrets all the same (review of lane A).
        let runner = with_env(runner, "CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat-secret");
        let runner = with_env(runner, "GITHUB_TOKEN", "ghp-secret");
        let runner = with_env(runner, "AWS_SECRET_ACCESS_KEY", "aws-secret");
        save(
            &ctx,
            &[
                runner,
                Runner::Http(HttpRunner {
                    api_key: Some("sk-http-secret".into()),
                    ..match http("anthropic", "https://api.anthropic.com") {
                        Runner::Http(h) => h,
                        _ => unreachable!(),
                    }
                }),
            ],
        )
        .await
        .unwrap();
        let loaded = load(&ctx).await.unwrap();
        let Runner::Cli(c) = &loaded[0] else {
            unreachable!()
        };
        assert_eq!(
            c.env["ANTHROPIC_API_KEY"], "sk-ant-secret",
            "load fills the value in"
        );

        let body = masked_list(&loaded);
        let text = body.to_string();
        for secret in [
            "sk-ant-secret",
            "sk-http-secret",
            "sk-ant-oat-secret",
            "ghp-secret",
            "aws-secret",
        ] {
            assert!(!text.contains(secret), "{secret}: {text}");
        }
        assert_eq!(body["runners"][0]["env"]["CLAUDE_CODE_OAUTH_TOKEN"], "");
        assert_eq!(body["runners"][0]["env"]["ANTHROPIC_API_KEY"], "");
        assert_eq!(
            body["runners"][0]["env"]["ANTHROPIC_BASE_URL"],
            "https://proxy.example"
        );
        assert_eq!(body["runners"][0]["hasApiKey"], true);
        assert_eq!(body["runners"][1]["hasApiKey"], true);
    }

    /// Plan P4 §6: the projection's account fields, derived from the record.
    #[test]
    fn the_projection_carries_the_derived_account_fields() {
        let subscription = cli("claude", "/opt/test/claude", &[]);
        let metered = managed(with_env(
            cli("codex", "/opt/test/codex", &[]),
            "CODEX_API_KEY",
            "k",
        ));
        let oneshot = cli("aider", "/opt/test/aider", &[]);
        let local = http("ollama", "http://localhost:11434/v1");
        let lan = http("openai-compat", "http://192.168.1.20:8000/v1");
        let mut opted = http("vllm", "http://localhost:8000/v1");
        *opted.account_mut() = Some(crate::runtime::accounts::model::AccountOptions {
            tools: Some(crate::runtime::accounts::model::Tools::On),
            ..Default::default()
        });
        let keyed = Runner::Http(HttpRunner {
            api_key: Some("k".into()),
            ..match http("anthropic", "https://api.anthropic.com") {
                Runner::Http(h) => h,
                _ => unreachable!(),
            }
        });

        let rows: Vec<serde_json::Value> = [
            &subscription,
            &metered,
            &oneshot,
            &local,
            &lan,
            &opted,
            &keyed,
        ]
        .iter()
        .map(|r| masked(r))
        .collect();
        let field = |i: usize, k: &str| rows[i][k].clone();
        let billing: Vec<_> = (0..7).map(|i| field(i, "billing")).collect();
        assert_eq!(
            billing,
            [
                "subscription",
                "metered",
                "subscription",
                "local",
                "local",
                "local",
                "metered"
            ]
        );
        let tools: Vec<_> = (0..7).map(|i| field(i, "tools")).collect();
        assert_eq!(
            tools,
            [
                "always",
                "always",
                "none",
                "per-model",
                "none",
                "opt-in",
                "always"
            ]
        );
        let ask: Vec<_> = (0..7).map(|i| field(i, "ask")).collect();
        assert_eq!(ask, [true, false, false, true, true, true, true]);
        assert_eq!(field(1, "managed"), true);
        assert_eq!(field(0, "managed"), false);
        assert_eq!(field(2, "oneshot"), "unrestricted");
        assert!(rows[0].get("oneshot").is_none() && rows[3].get("oneshot").is_none());
        assert!(rows[0].get("signedIn").is_none(), "not known is left out");
    }

    /// The fixture `variants/command.completed.runners-list.json` is what `masked_list` writes for
    /// the runners it describes: a keyed CLI (its credential shown as `""`), a managed account that
    /// is signed in and limited, a CLI with no resident session whose prompt is an argument, and a keyless HTTP runner off the
    /// loopback — `local` all the same.
    #[test]
    fn the_runner_projection_fixture_is_what_masked_list_writes() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../protocol/fixtures/variants/command.completed.runners-list.json");
        let fixture: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("read fixture"))
                .expect("json");
        let named = |mut runner: Runner, id: &str, name: &str, models: &[&str]| {
            let models = models.iter().map(|m| m.to_string()).collect();
            match &mut runner {
                Runner::Cli(c) => (c.id, c.name, c.models) = (id.into(), name.into(), models),
                Runner::Http(h) => (h.id, h.name, h.models) = (id.into(), name.into(), models),
            }
            runner
        };
        let mut keyed = with_env(
            cli("claude", "/opt/test/claude", &[]),
            "ANTHROPIC_API_KEY",
            "sk-ant-fixture",
        );
        keyed = with_env(keyed, "ANTHROPIC_BASE_URL", "https://proxy.example.test");
        if let Runner::Cli(c) = &mut keyed {
            (c.default_effort, c.default_mode) = (Some("high".into()), Some("plan".into()));
        }
        let keyed = named(
            keyed,
            "rnr_8_YKxGubwT9Py97i4qTakQ",
            "Claude Code (API)",
            &["claude-opus-5"],
        );
        let mut account = named(
            managed(cli("claude", "/opt/test/claude", &[])),
            "rnr_Fx3vJq7KLm2Np9Rs4Tu6Ww",
            "Claude Code (회사)",
            &["claude-opus-5"],
        );
        if let Some(options) = account.account_mut().as_mut() {
            let price = crate::runtime::accounts::model::Price {
                in_per_m_tok: 15.0,
                out_per_m_tok: 75.0,
            };
            options.prices = [("claude-opus-5".to_string(), price)].into();
        }
        // Process-wide state, keyed by an id no other test uses.
        crate::runtime::accounts::set_signed_in("rnr_Fx3vJq7KLm2Np9Rs4Tu6Ww", Some(true));
        crate::runtime::accounts::record_limit("rnr_Fx3vJq7KLm2Np9Rs4Tu6Ww", 1789000100000);
        // The preset that can take its prompt only in argv (S-36): its row says so.
        let oneshot = named(
            cli("cursor-agent", "/opt/test/cursor-agent", &["{{prompt}}"]),
            "rnr_Ad3rQ9wE2rT5yU8iO1pA4s",
            "Cursor Agent",
            &[],
        );
        let lan = named(
            http("openai-compat", "http://192.168.1.20:8000/v1"),
            "rnr_Ln7kP2mQ5sV8xZ1cB4nM6q",
            "LAN vLLM",
            &["qwen3-coder"],
        );

        let body = masked_list(&[keyed, account, oneshot, lan]);
        assert!(!body.to_string().contains("sk-ant-fixture"));
        assert_eq!(body, fixture["inner"]["result"], "{body:#}");
    }

    /// The stored prices are on every row, `{}` when there are none: `accounts_set_prices` replaces the
    /// whole map, so a screen that cannot see the stored map can only save one price by deleting the
    /// others. Prices are not secrets.
    #[test]
    fn every_masked_row_carries_the_stored_prices() {
        use crate::runtime::accounts::model::{AccountOptions, Price};
        let mut priced = http("vllm", "http://localhost:8000/v1");
        *priced.account_mut() = Some(AccountOptions {
            prices: [
                (
                    "m1".to_string(),
                    Price {
                        in_per_m_tok: 1.0,
                        out_per_m_tok: 2.5,
                    },
                ),
                (
                    "m2".to_string(),
                    Price {
                        in_per_m_tok: 0.0,
                        out_per_m_tok: 0.5,
                    },
                ),
            ]
            .into(),
            ..Default::default()
        });
        assert_eq!(
            masked(&priced)["prices"],
            serde_json::json!({ "m1": { "inPerMTok": 1.0, "outPerMTok": 2.5 }, "m2": { "inPerMTok": 0.0, "outPerMTok": 0.5 } })
        );
        assert_eq!(
            masked(&cli("claude", "/opt/test/claude", &[]))["prices"],
            serde_json::json!({}),
            "no account at all"
        );
        assert_eq!(
            masked(&managed(cli("claude", "/opt/test/claude", &[])))["prices"],
            serde_json::json!({}),
            "an account without prices"
        );
    }

    /// The account fields a page may not set survive its update; the ones it may set are taken.
    #[test]
    fn a_page_update_keeps_the_stored_managed_flag_and_prices() {
        use crate::runtime::accounts::model::{AccountOptions, Price, Tools};
        let mut stored = http("vllm", "http://localhost:8000/v1");
        *stored.account_mut() = Some(AccountOptions {
            managed: false,
            default_model: None,
            default_mode: None,
            tools: Some(Tools::Off),
            max_output_tokens: Some(4096),
            prices: [(
                "m".to_string(),
                Price {
                    in_per_m_tok: 1.0,
                    out_per_m_tok: 2.0,
                },
            )]
            .into(),
        });
        let spec: crate::runtime::protocol::RunnerSpec =
            serde_json::from_value(serde_json::json!({"type": "vllm", "name": "n", "tools": "on"}))
                .unwrap();
        let mut incoming = from_spec(&spec, Some("x"));
        restore_account(&mut incoming, Some(&stored));
        let account = incoming.account().unwrap();
        assert_eq!(account.tools, Some(Tools::On));
        assert_eq!(account.max_output_tokens, Some(4096));
        assert_eq!(account.prices.len(), 1);
        // A spec has no field for `managed` or prices.
        for forged in [
            serde_json::json!({"type": "vllm", "name": "n", "managed": true}),
            serde_json::json!({"type": "vllm", "name": "n", "prices": {}}),
        ] {
            assert!(
                serde_json::from_value::<crate::runtime::protocol::RunnerSpec>(forged).is_err()
            );
        }
        assert!(vet(&mut {
            let mut r = http("vllm", "http://localhost:8000/v1");
            *r.account_mut() = Some(AccountOptions {
                max_output_tokens: Some(0),
                ..Default::default()
            });
            r
        })
        .is_err());
    }

    /// Plan P4 §5.3: a page cannot change or remove a managed account; the record is untouched.
    #[tokio::test]
    async fn a_page_cannot_change_or_remove_a_managed_account() {
        let mem = InMemoryRuntimeContext::new();
        let ctx: SharedRuntime = std::sync::Arc::new(mem);
        let mut account = managed(cli("claude", "/opt/test/claude", &[]));
        if let Runner::Cli(c) = &mut account {
            c.id = "acct-1".into();
        }
        save(ctx.as_ref(), std::slice::from_ref(&account))
            .await
            .unwrap();
        let before = std::fs::read(ctx.app_file(AppFile::Runners)).unwrap();

        let edit = with_env(account.clone(), "ANTHROPIC_API_KEY", "sk");
        assert!(matches!(
            update_runner(&ctx, "https://a.test", "acct-1".into(), edit).await,
            Err(RunnerError::NativeOnly)
        ));
        assert!(matches!(
            remove_runner(ctx.as_ref(), "acct-1".into()).await,
            Err(RunnerError::NativeOnly)
        ));
        assert_eq!(
            RunnerError::NativeOnly.code(),
            crate::runtime::protocol::reject::ACCOUNT_NATIVE_ONLY
        );
        assert_eq!(
            std::fs::read(ctx.app_file(AppFile::Runners)).unwrap(),
            before
        );
    }

    /// Two managed accounts of one CLI are two runners, never merged as "the same command".
    #[test]
    fn two_managed_accounts_of_one_cli_are_never_the_same_command() {
        let mut a = managed(cli("claude", "/opt/test/claude", &["-p"]));
        let mut b = a.clone();
        if let (Runner::Cli(a), Runner::Cli(b)) = (&mut a, &mut b) {
            a.id = "acct-a".into();
            b.id = "acct-b".into();
        }
        assert!(!same_command(&a, &b));
        assert!(!same_command(
            &a,
            &cli("claude", "/opt/test/claude", &["-p"])
        ));
        assert!(same_command(&a, &a.clone()));
    }

    /// A file a newer build wrote is read, and never rewritten with its unknown fields dropped.
    #[tokio::test]
    async fn a_newer_runners_file_is_read_but_not_rewritten() {
        let ctx = InMemoryRuntimeContext::new();
        let file = serde_json::json!({ "schema_version": 3, "runners": [cli("claude", "/opt/test/claude", &[])], "future": 1 });
        std::fs::write(ctx.app_file(AppFile::Runners), file.to_string()).unwrap();
        assert_eq!(load(&ctx).await.unwrap().len(), 1);
        assert!(save(&ctx, &[]).await.is_err());
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(ctx.app_file(AppFile::Runners)).unwrap())
                .unwrap();
        assert_eq!(after, file);
        // And this build writes version 2.
        std::fs::remove_file(ctx.app_file(AppFile::Runners)).unwrap();
        save(&ctx, &[]).await.unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(ctx.app_file(AppFile::Runners)).unwrap())
                .unwrap();
        assert_eq!(written["schema_version"], 2);
    }

    /// One writer at a time: two adds at once both land.
    #[tokio::test]
    async fn concurrent_writes_do_not_lose_each_other() {
        let mem = InMemoryRuntimeContext::new();
        let ctx: SharedRuntime = std::sync::Arc::new(mem);
        let adds = (0..8).map(|i| {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                let mut r = http("ollama", "http://localhost:11434/v1");
                if let Runner::Http(h) = &mut r {
                    h.id = format!("r{i}");
                    h.base_url = format!("http://localhost:{}/v1", 20000 + i);
                }
                add_runner(&ctx, "https://a.test", r).await
            })
        });
        for add in adds.collect::<Vec<_>>() {
            add.await.unwrap().expect("add");
        }
        assert_eq!(load(ctx.as_ref()).await.unwrap().len(), 8);
    }
}
