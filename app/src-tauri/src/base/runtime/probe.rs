// Ported from desktop/src-tauri/src/probe.rs @ 1b877a8
// Runner environment detection + testing.
//
// probe: CLI uses `which` + `--version`, HTTP uses `GET {base}/v1/models`.
// test:  CLI makes a lightweight `--version` call, HTTP checks `/v1/models` (or a mini chat completion).
//
// HTTP probes fail fast with a 1-second timeout, CLI `--version` gets 10 seconds, tests 3 seconds.

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::timeout;

use super::runners::{Runner, CLI_PRESETS, HTTP_PRESETS};
use super::shellenv;

const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// `--version` of a CLI candidate. Node-based shims (pnpm/npm `.cmd` → cmd.exe → node) take ~2s on
/// slow PCs and VMs; this only runs when the settings window opens or detection is re-run.
const CLI_VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const TEST_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Candidate {
    Cli(CliCandidate),
    Http(HttpCandidate),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CliCandidate {
    pub r#type: String,
    pub display_name: String,
    pub binary_path: String,
    pub version_output: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct HttpCandidate {
    pub r#type: String,
    pub display_name: String,
    pub base_url: String,
    pub models: Vec<String>,
    /// The server answered, but only that it wants a key (401/403): found, with no models until an
    /// account holding its key is added.
    #[serde(default)]
    pub needs_key: bool,
}

pub async fn probe_all() -> Vec<Candidate> {
    let cli_futures = CLI_PRESETS.iter().map(|p| async move { probe_cli(p).await });
    // Detection reads this machine only: a preset on another host is never probed.
    let http_futures = HTTP_PRESETS
        .iter()
        .filter(|p| url::Url::parse(p.base_url).is_ok_and(|u| super::runners::is_loopback_url(&u)))
        .map(|p| async move { probe_http(p).await });

    let (cli_results, http_results) = futures::join!(
        join_all(cli_futures),
        join_all(http_futures),
    );

    cli_results
        .into_iter()
        .flatten()
        .map(Candidate::Cli)
        .chain(http_results.into_iter().flatten().map(Candidate::Http))
        .collect()
}

/// Resolves a binary name the way the user's shell would.
///
/// `which::which` searches this process's own PATH, and a macOS GUI app inherits a minimal
/// one from launchd — Homebrew, npm-global, ~/.local/bin and friends are all absent. Every
/// agent CLI lives in one of those, so detection found nothing at all when the app was
/// opened from Finder while working fine when it was started from a terminal. The spawn
/// paths already correct for this (`shellenv::apply`); detection has to as well.
pub(crate) fn locate(binary: &str) -> Vec<String> {
    let cwd = std::env::current_dir().ok();
    let on_path = match (shellenv::login_path(), cwd) {
        (Some(path), Some(cwd)) => which::which_in(binary, Some(path), cwd).ok(),
        _ => which::which(binary).ok(),
    };

    // Every candidate is returned rather than just the first: a name on PATH is not proof of the
    // right program. Claude Desktop puts its own `claude` there, so a hit has to be rejectable
    // without giving up on the installs further down the list.
    let mut found: Vec<String> = Vec::new();
    if let Some(path) = on_path {
        found.push(path.to_string_lossy().into_owned());
    }
    // Places installers use but do not always export.
    if let Some(path) = fallback_path(binary) {
        let path = path.to_string_lossy().into_owned();
        if !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

/// Installations that PATH may not cover.
///
/// Two cases show up in practice: Claude Desktop manages its own copy of the Claude Code binary
/// under the app's data directory, and package managers drop global CLIs into their own bin
/// directory, which is on PATH only after the shell (or the machine) has been restarted.
fn fallback_path(binary: &str) -> Option<std::path::PathBuf> {
    if binary == "claude" {
        if let Some(found) = claude_desktop_path() {
            return Some(found);
        }
    }
    package_manager_path(binary)
}

/// Global bin directories of the common package managers, plus the native installer's.
fn package_manager_path(binary: &str) -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home = std::path::Path::new(&home);
    let mut dirs: Vec<std::path::PathBuf> = vec![home.join(".local").join("bin")];

    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(std::path::Path::new(&local).join("pnpm"));
        }
        if let Some(roaming) = std::env::var_os("APPDATA") {
            dirs.push(std::path::Path::new(&roaming).join("npm"));
        }
        dirs.push(home.join("AppData").join("Local").join("Yarn").join("bin"));
    }
    #[cfg(not(target_os = "windows"))]
    {
        dirs.push(std::path::PathBuf::from("/usr/local/bin"));
        dirs.push(std::path::PathBuf::from("/opt/homebrew/bin"));
        dirs.push(home.join(".bun").join("bin"));
        // npm's global folder when the user moved it out of a root-owned prefix (npm's own advice),
        // where several agent CLIs install (qwen, cline, pi).
        dirs.push(home.join(".npm-global").join("bin"));
    }

    // On Windows the runnable file is usually the `.cmd` shim rather than a bare executable.
    let names: Vec<String> = if cfg!(target_os = "windows") {
        vec![format!("{binary}.cmd"), format!("{binary}.exe"), format!("{binary}.bat")]
    } else {
        vec![binary.to_string()]
    };

    dirs.into_iter()
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

/// The copy of Claude Code that Claude Desktop downloads and manages for itself, under the app's
/// data directory (`…/Claude/claude-code/<version>/…`). It is never added to PATH.
fn claude_desktop_path() -> Option<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();

    // Claude Desktop's user-data directory, per platform.
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(
            std::path::Path::new(&home)
                .join("Library/Application Support/Claude/claude-code"),
        );
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            roots.push(std::path::Path::new(&appdata).join("Claude").join("claude-code"));
        }
        // The Microsoft Store (MSIX) package, which is how Claude Desktop installs on Windows now:
        // its `%APPDATA%` is redirected into the package's own folder, so its copy is never in the
        // `%APPDATA%\Claude` above. The folder is the package family name, `Claude_<publisher id>`.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.extend(msix_claude_code_roots(&std::path::Path::new(&local).join("Packages")));
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(std::path::Path::new(&home).join(".config/Claude/claude-code"));
    }

    roots.into_iter().find_map(|root| newest_bundled_claude(&root))
}

/// `<packages>\\Claude_*\\LocalCache\\Roaming\\Claude\\claude-code`, for each Claude Desktop
/// package folder under `packages` that has one.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn msix_claude_code_roots(packages: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(packages) else { return Vec::new() };
    let mut roots: Vec<std::path::PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(is_claude_desktop_package))
        .map(|e| e.path().join("LocalCache").join("Roaming").join("Claude").join("claude-code"))
        .filter(|p| p.is_dir())
        .collect();
    roots.sort();
    roots
}

/// A package family name (`<name>_<publisher id>`) whose name is Claude's, with or without a
/// publisher prefix (`Claude_…`, `Anthropic.Claude_…`). Not `ClaudeX_…`, not `Microsoft.Copilot_…`.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn is_claude_desktop_package(family: &str) -> bool {
    family.split_once('_').is_some_and(|(name, _)| name == "Claude" || name.ends_with(".Claude"))
}

/// The executable inside the newest version directory under `root`.
///
/// Versions sit side by side (`2.1.227/`, `2.1.235/`, …) and the old ones are kept, so the
/// directory names are compared to pick the current one.
fn newest_bundled_claude(root: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut versions: Vec<std::path::PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    // Compared segment by segment as numbers: sorting the names as text would put 2.1.9 after
    // 2.1.10 and hand back a stale build.
    versions.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| {
                n.split('.')
                    .map(|part| part.parse::<u64>().unwrap_or(0))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });

    for dir in versions.into_iter().rev() {
        // macOS wraps it in an app bundle; the other platforms lay the binary out directly, and
        // the exact depth has changed between releases — so a few known shapes are tried.
        let candidates = [
            dir.join("claude.app/Contents/MacOS/claude"),
            dir.join(exe_name("claude")),
            dir.join("bin").join(exe_name("claude")),
            dir.join("claude").join(exe_name("claude")),
        ];
        if let Some(hit) = candidates.into_iter().find(|p| p.is_file()) {
            return Some(hit);
        }
    }
    None
}

fn exe_name(stem: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

/// Output of one `--version` run: `None` when it timed out or could not be started, otherwise the
/// exit status and trimmed stdout.
struct VersionRun {
    success: bool,
    stdout: String,
}

async fn run_version(binary_path: &str) -> Option<VersionRun> {
    let mut cmd = shellenv::command_for(std::path::Path::new(binary_path));
    cmd.arg("--version");
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    match timeout(CLI_VERSION_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => Some(VersionRun {
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        }),
        _ => None,
    }
}

/// What `binary --version` printed (trimmed), or `None` when it failed or did not answer in time.
pub async fn version_of(binary: &str) -> Option<String> {
    run_version(binary).await.filter(|r| r.success).map(|r| r.stdout)
}

/// Whether a `claude` candidate is known NOT to be the Claude Code CLI. Claude Desktop ships an
/// executable with the same name that instantly answers `--version` with its bare app version
/// (`1.32885.1`); the CLI tags its output (`2.1.227 (Claude Code)`). Only an actual answer without
/// that tag disqualifies — a timeout or launch failure says nothing about identity (slow pnpm/npm
/// `.cmd` shims on VMs can take seconds), so such candidates are kept.
fn is_not_claude_code(run: Option<&VersionRun>) -> bool {
    matches!(run, Some(r) if !r.stdout.is_empty() && !r.stdout.contains("Claude Code"))
}

/// The Claude Code CLI as [`probe_all`] finds it, without probing the rest.
pub async fn probe_claude_code() -> Option<CliCandidate> {
    probe_preset("claude").await
}

/// The CLI agent of preset type `type` as [`probe_all`] finds it, without probing the rest; `None`
/// for a type this build has no preset for.
pub async fn probe_preset(r#type: &str) -> Option<CliCandidate> {
    probe_cli(super::runners::cli_preset(r#type)?).await
}

async fn probe_cli(p: &super::runners::CliPreset) -> Option<CliCandidate> {
    // Names cannot tell Claude Code from Claude Desktop's `claude`, so each candidate is asked to
    // identify itself and the impostor is skipped over. The same `--version` run supplies the
    // displayed version, so each candidate is executed once.
    for binary_path in locate(p.binary) {
        let run = run_version(&binary_path).await;
        if p.binary == "claude" && is_not_claude_code(run.as_ref()) {
            continue;
        }
        // A failed or timed-out --version still counts as a candidate — passing `which` is enough.
        let version_output = run.filter(|r| r.success).map(|r| r.stdout);
        return Some(CliCandidate {
            r#type: p.r#type.to_string(),
            display_name: p.display_name.to_string(),
            binary_path,
            version_output,
        });
    }
    None
}

/// `GET {base}/models` with no credential and no redirect followed. A model list is a server found;
/// 401/403 is one found that needs a key; anything else is nothing there.
async fn probe_http(p: &super::runners::HttpPreset) -> Option<HttpCandidate> {
    let url = format!("{}/models", p.base_url.trim_end_matches('/'));
    let client = crate::http::builder()
        .timeout(PROBE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let res = client.get(&url).send().await.ok()?;
    let status = res.status();
    let needs_key = matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN);
    let models = if needs_key {
        Vec::new()
    } else if status.is_success() {
        parse_models(&res.json::<serde_json::Value>().await.ok()?)
    } else {
        return None;
    };
    Some(HttpCandidate {
        r#type: p.r#type.to_string(),
        display_name: p.display_name.to_string(),
        base_url: p.base_url.to_string(),
        models,
        needs_key,
    })
}

fn parse_models(v: &serde_json::Value) -> Vec<String> {
    // OpenAI standard: { data: [ { id }, ... ] }
    if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
        return arr
            .iter()
            .filter_map(|item| item.get("id").and_then(|s| s.as_str()).map(String::from))
            .collect();
    }
    // Ollama /api/tags fallback
    if let Some(arr) = v.get("models").and_then(|d| d.as_array()) {
        return arr
            .iter()
            .filter_map(|item| {
                item.get("name")
                    .or_else(|| item.get("id"))
                    .and_then(|s| s.as_str())
                    .map(String::from)
            })
            .collect();
    }
    vec![]
}

// ---------- Tests ----------

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TestResult {
    pub ok: bool,
    pub detail: String,
}

/// The Anthropic API version the account test names. Listing models is the same under every
/// version; the conversation path keeps its own constant.
const ANTHROPIC_VERSION: &str = "2023-06-01";

pub async fn test_runner(runner: &Runner) -> TestResult {
    match runner {
        Runner::Cli(r) => {
            let mut c = shellenv::command_for(std::path::Path::new(&r.binary));
            c.arg("--version");
            #[cfg(target_os = "windows")]
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            // Same PATH correction the real spawn applies, in the same order — a runner
            // registered by bare name is unreachable otherwise, and the test would report
            // a broken runner that in fact runs fine.
            shellenv::apply(&mut c, &r.env);
            for (k, v) in &r.env {
                c.env(k, v);
            }
            // After the runner's own: the account model's values win (plan P4 §5.2).
            match super::accounts::spawn_env(r) {
                Ok(account) => account.apply(&mut c),
                Err(detail) => return TestResult { ok: false, detail },
            }
            let cmd = timeout(TEST_TIMEOUT, c.output()).await;
            match cmd {
                Ok(Ok(out)) => {
                    if out.status.success() {
                        TestResult {
                            ok: true,
                            detail: String::from_utf8_lossy(&out.stdout).trim().to_string(),
                        }
                    } else {
                        TestResult {
                            ok: false,
                            detail: format!(
                                "exit {:?}: {}",
                                out.status.code(),
                                String::from_utf8_lossy(&out.stderr).trim()
                            ),
                        }
                    }
                }
                Ok(Err(e)) => TestResult {
                    ok: false,
                    detail: format!("spawn 실패 ({}): {e}", r.binary),
                },
                Err(_) => TestResult {
                    ok: false,
                    detail: format!("타임아웃 ({}s) — binary 경로 또는 PATH 확인", TEST_TIMEOUT.as_secs()),
                },
            }
        }
        Runner::Http(r) => match http_models(r).await {
            Ok(models) => {
                // A proxy in front of several vendors answers with dozens of names, and the whole
                // list belongs in the model editor, not in a one-line result. The count is the part
                // that says the endpoint works.
                const SHOWN: usize = 5;
                let sample = models.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
                let detail = if models.len() > SHOWN {
                    format!("모델 {}개 확인: {} 외 {}개", models.len(), sample, models.len() - SHOWN)
                } else {
                    format!("모델 {}개 확인: {}", models.len(), sample)
                };
                TestResult { ok: true, detail }
            }
            Err(detail) => TestResult { ok: false, detail },
        },
    }
}

/// The models an HTTP runner's server lists, asked with the runner's key as its dialect sends it.
///
/// Anthropic's format lists models at `/v1/models` and takes its key as `x-api-key` with a version
/// header, not as a bearer (plan P4 §5.3) — whatever the base URL, Anthropic's own or a proxy's.
/// No redirect is followed: the key goes to the runner's address only, and `x-api-key` is not a
/// header the HTTP client drops when a redirect changes host.
pub async fn http_models(r: &super::runners::HttpRunner) -> Result<Vec<String>, String> {
    // A server the app runs is started for the record's first model.
    let live = super::managed_http::live(r, r.models.first().map_or("", String::as_str)).await?;
    let r: &super::runners::HttpRunner = &live;
    let anthropic = r.r#type == "anthropic";
    let base = r.base_url.trim_end_matches('/');
    let url = if r.r#type == "ollama" {
        format!("{}/api/tags", base.trim_end_matches("/v1"))
    } else if anthropic {
        format!("{}/v1/models", base.trim_end_matches("/v1"))
    } else {
        format!("{base}/models")
    };
    let client = crate::http::over_socket(
        crate::http::builder().timeout(TEST_TIMEOUT).redirect(reqwest::redirect::Policy::none()),
        r.socket.as_deref(),
    )
    .build()
    .map_err(|e| format!("client build: {e}"))?;
    let mut req = client.get(&url);
    if anthropic {
        req = req.header("anthropic-version", ANTHROPIC_VERSION);
    }
    if let Some(key) = &r.api_key {
        req = if anthropic { req.header("x-api-key", key) } else { req.bearer_auth(key) };
    }
    let res = req.send().await.map_err(|e| format!("연결 실패: {e}"))?;
    let status = res.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let body: serde_json::Value = res.json().await.unwrap_or_default();
    Ok(parse_models(&body))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn run(stdout: &str) -> VersionRun {
        VersionRun { success: true, stdout: stdout.to_string() }
    }

    /// One request to a local fake: what it was sent, and a model list back.
    async fn fake_models_server() -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
            }
            let body = r#"{"data":[{"id":"claude-test-1"},{"id":"claude-test-2"}]}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&seen).into_owned()
        });
        (base, served)
    }

    fn http_runner(r#type: &str, base_url: String) -> Runner {
        Runner::Http(crate::runtime::runners::HttpRunner {
            id: "r".into(),
            r#type: r#type.into(),
            name: "n".into(),
            base_url,
            api_key: Some("sk-ant-test-key".into()),
            models: vec![],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        })
    }

    /// Plan P4 §5.3: an Anthropic account is tested at `/v1/models` with `x-api-key` and the
    /// version header — never with the key as a bearer.
    #[tokio::test]
    async fn the_anthropic_account_test_sends_its_key_as_anthropic_asks() {
        for suffix in ["", "/v1", "/"] {
            let (base, served) = fake_models_server().await;
            let result = test_runner(&http_runner("anthropic", format!("{base}{suffix}"))).await;
            let request = served.await.unwrap().to_ascii_lowercase();
            assert!(result.ok, "{}", result.detail);
            assert!(result.detail.contains("2"), "{}", result.detail);
            assert!(request.starts_with("get /v1/models "), "{request}");
            assert!(request.contains("x-api-key: sk-ant-test-key"), "{request}");
            assert!(request.contains("anthropic-version: 2023-06-01"), "{request}");
            assert!(!request.contains("authorization"), "{request}");
        }
        // Every other HTTP runner keeps the OpenAI-style test.
        let (base, served) = fake_models_server().await;
        assert!(test_runner(&http_runner("openai-compat", format!("{base}/v1"))).await.ok);
        let request = served.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get /v1/models "), "{request}");
        assert!(request.contains("authorization: bearer sk-ant-test-key"), "{request}");
    }

    #[tokio::test]
    async fn ollama_models_use_native_tags_with_or_without_v1() {
        for suffix in ["", "/v1", "/v1/"] {
            let (base, served) = fake_models_server().await;
            let Runner::Http(runner) = http_runner("ollama", format!("{base}{suffix}")) else { unreachable!() };
            assert_eq!(http_models(&runner).await.unwrap().len(), 2);
            assert!(served.await.unwrap().starts_with("GET /api/tags "));
        }
        assert_eq!(parse_models(&serde_json::json!({"models": [{"name": "llama3:latest"}]})), vec!["llama3:latest"]);
    }

    /// A local API proxy that answers nothing without its key: `401 {"error":"Missing API key"}`,
    /// and a model list at `/v1/models` to the key `sk-local` sent as a bearer or as Anthropic's
    /// `x-api-key` with `anthropic-version`. Hands back every request head it was sent.
    async fn keyed_proxy() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let log = std::sync::Arc::clone(&log);
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 4096];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&head).to_ascii_lowercase();
                    log.lock().unwrap().push(request.clone());
                    let models = request.starts_with("get /v1/models ");
                    let bearer = request.contains("\r\nauthorization: bearer sk-local\r\n");
                    let anthropic = request.contains("\r\nx-api-key: sk-local\r\n")
                        && request.contains("\r\nanthropic-version: ");
                    let (status, body) = if models && (bearer || anthropic) {
                        ("200 OK", r#"{"object":"list","data":[{"id":"proxy-model","object":"model"}]}"#)
                    } else {
                        ("401 Unauthorized", r#"{"error":"Missing API key"}"#)
                    };
                    let reply = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        (base, seen)
    }

    fn keyed(r#type: &str, base_url: String, key: Option<&str>) -> crate::runtime::runners::HttpRunner {
        crate::runtime::runners::HttpRunner {
            id: "r".into(),
            r#type: r#type.into(),
            name: "n".into(),
            base_url,
            api_key: key.map(Into::into),
            models: vec![],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        }
    }

    /// Detection finds a loopback server that wants a key — found, needing one, no models — and
    /// sends it no credential of any kind.
    #[tokio::test]
    async fn a_loopback_server_that_wants_a_key_is_found_needing_one() {
        let (base, seen) = keyed_proxy().await;
        let base_url: &'static str = Box::leak(format!("{base}/v1").into_boxed_str());
        let preset = crate::runtime::runners::HttpPreset { r#type: "openai-compat", display_name: "Local API proxy", base_url };
        let found = probe_http(&preset).await.expect("found");
        assert!(found.needs_key);
        assert!(found.models.is_empty());
        assert_eq!(found.base_url, base_url);
        let masked = crate::runtime::runners::masked_candidates(&[Candidate::Http(found)]);
        assert_eq!(masked["candidates"][0]["needsKey"], true);
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("get /v1/models "), "{}", requests[0]);
        for header in ["authorization", "x-api-key", "cookie"] {
            assert!(!requests[0].contains(header), "{header} sent: {}", requests[0]);
        }
        // A server answering a model list is found without that state.
        let (open, _) = fake_models_server().await;
        let base_url: &'static str = Box::leak(format!("{open}/v1").into_boxed_str());
        let preset = crate::runtime::runners::HttpPreset { r#type: "ollama", display_name: "Ollama", base_url };
        let found = probe_http(&preset).await.expect("found");
        assert!(!found.needs_key);
        assert_eq!(found.models.len(), 2);
    }

    /// The proxy's two endpoints with its key: the OpenAI-compatible one at `{root}/v1` with the key
    /// as a bearer, the Anthropic-format one at the root with `x-api-key` — both list its models.
    #[tokio::test]
    async fn the_proxy_lists_its_models_on_both_endpoints_with_the_key() {
        let (base, seen) = keyed_proxy().await;
        for (r#type, base_url) in [("openai-compat", format!("{base}/v1")), ("anthropic", base.clone())] {
            let runner = keyed(r#type, base_url.clone(), Some("sk-local"));
            assert_eq!(http_models(&runner).await, Ok(vec!["proxy-model".to_string()]), "{}", r#type);
            let tested = test_runner(&Runner::Http(runner)).await;
            assert!(tested.ok && tested.detail.contains("proxy-model"), "{}", tested.detail);
            let refused = test_runner(&Runner::Http(keyed(r#type, base_url, None))).await;
            assert!(!refused.ok && refused.detail.contains("401"), "{}", refused.detail);
        }
        let requests = seen.lock().unwrap().clone();
        assert!(requests.iter().all(|r| r.starts_with("get /v1/models ")), "{requests:?}");
        // The Anthropic-format requests carried the key only as `x-api-key`.
        let anthropic: Vec<_> = requests.iter().filter(|r| r.contains("anthropic-version")).collect();
        assert_eq!(anthropic.len(), 3, "{requests:?}");
        assert!(anthropic.iter().all(|r| !r.contains("authorization")), "{anthropic:?}");
    }

    /// An Anthropic runner at a loopback base sends its key there and nowhere else: a redirect to
    /// another server is not followed, so that server is sent nothing.
    #[tokio::test]
    async fn an_anthropic_runner_at_a_loopback_base_sends_its_key_only_there() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (elsewhere, elsewhere_seen) = keyed_proxy().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 4096];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..n]);
            }
            let reply = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nlocation: {elsewhere}/v1/models\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&head).to_ascii_lowercase()
        });
        let tested = test_runner(&Runner::Http(keyed("anthropic", base, Some("sk-local")))).await;
        let request = served.await.unwrap();
        assert!(request.starts_with("get /v1/models "), "{request}");
        assert!(request.contains("x-api-key: sk-local"), "{request}");
        assert!(!tested.ok, "{}", tested.detail);
        assert!(elsewhere_seen.lock().unwrap().is_empty(), "the key followed the redirect");
    }

    #[test]
    fn claude_desktops_store_package_is_searched_for_its_copy_of_claude_code() {
        let packages = tempfile::tempdir().unwrap();
        let root = |name: &str| packages.path().join(name).join("LocalCache/Roaming/Claude/claude-code");
        std::fs::create_dir_all(root("Claude_pzs8sxrjxfjjc")).unwrap();
        std::fs::create_dir_all(packages.path().join("Claude_nocode/LocalCache/Roaming/Claude")).unwrap();
        std::fs::create_dir_all(root("Microsoft.Copilot_8wekyb3d8bbwe")).unwrap();
        assert_eq!(msix_claude_code_roots(packages.path()), vec![root("Claude_pzs8sxrjxfjjc")]);
        assert!(msix_claude_code_roots(&packages.path().join("missing")).is_empty());
        assert!(is_claude_desktop_package("Anthropic.Claude_abc"));
        assert!(!is_claude_desktop_package("ClaudeHelper_abc"));
        assert!(!is_claude_desktop_package("Claude"));
    }

    #[test]
    fn desktop_answer_is_rejected() {
        assert!(is_not_claude_code(Some(&run("1.32885.1"))));
    }

    #[test]
    fn claude_code_answer_is_kept() {
        assert!(!is_not_claude_code(Some(&run("2.1.118 (Claude Code)"))));
    }

    #[test]
    fn timeout_or_launch_failure_is_kept() {
        assert!(!is_not_claude_code(None));
        assert!(!is_not_claude_code(Some(&run(""))));
    }
}
