//! Review §4.4 rule 7 and S-16 at the spawn sites (plan P4 §8.2): a fake CLI records the
//! environment, arguments and directory it was started with. Nothing here starts a real agent or
//! reads a real configuration directory: every directory is a temporary one.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::model::AccountOptions;
use super::*;
use crate::runtime::runners::{CliRunner, Runner};

/// A canonical temporary data directory (the account directory is opened without following
/// links, and `/var` is one on macOS).
fn data_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    (dir, path)
}

/// A script that writes what it was started with into `out` and answers like `--version`.
fn fake_cli(out: &Path) -> PathBuf {
    let script = out.join("fake-cli.sh");
    let o = out.display();
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             env > '{o}/env'\n\
             printf '%s\\n' \"$@\" > '{o}/argv'\n\
             for d in \"$CLAUDE_CONFIG_DIR\" \"$CODEX_HOME\" \"$GEMINI_CLI_HOME\"; do\n\
               [ -n \"$d\" ] && ls -A \"$d\" > '{o}/ls'\n\
             done\n\
             [ -n \"$CLAUDE_CONFIG_DIR\" ] && cat \"$CLAUDE_CONFIG_DIR/settings.json\" > '{o}/settings'\n\
             [ -n \"$CODEX_HOME\" ] && cat \"$CODEX_HOME/config.toml\" > '{o}/config'\n\
             echo 1.0\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn runner(r#type: &str, id: &str, binary: &Path, managed: bool, app_data: &Path) -> CliRunner {
    CliRunner {
        id: id.into(),
        r#type: r#type.into(),
        name: "n".into(),
        binary: binary.display().to_string(),
        stdin_mode: "stdin".into(),
        account: managed.then(|| AccountOptions {
            managed: true,
            ..Default::default()
        }),
        account_dir: managed.then(|| directory_for(app_data, id).unwrap()),
        ..Default::default()
    }
}

fn child_env(out: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(out.join("env"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn read(out: &Path, name: &str) -> String {
    std::fs::read_to_string(out.join(name)).unwrap_or_default()
}

async fn launch(cli: &CliRunner) -> crate::runtime::probe::TestResult {
    crate::runtime::probe::test_runner(&Runner::Cli(cli.clone())).await
}

#[tokio::test]
async fn the_directory_is_the_digest_of_the_id_under_app_data_owner_only() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let id = "acct-Alpha_1";
    let cli = runner("claude", id, &fake_cli(out.path()), true, &data);
    assert!(launch(&cli).await.ok);

    let env = child_env(out.path());
    let dir = PathBuf::from(&env["CLAUDE_CONFIG_DIR"]);
    assert_eq!(dir.parent().unwrap(), data.join("accounts"));
    let name = dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(name.len(), 32);
    assert!(name
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert!(
        !dir.display().to_string().contains(id) && !dir.display().to_string().contains("Alpha")
    );
    for owner_only in [data.join("accounts"), dir.clone()] {
        assert_eq!(
            std::fs::metadata(&owner_only).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert_eq!(
        std::fs::metadata(dir.join("settings.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test]
async fn app_owned_files_are_the_template_again_at_every_launch() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let script = fake_cli(out.path());

    // Claude: a planted hook, a planted skill folder and memory file are gone before the spawn.
    let claude = runner("claude", "acct-claude", &script, true, &data);
    assert!(launch(&claude).await.ok);
    let dir = claude.account_dir.clone().unwrap();
    std::fs::write(
        dir.join("settings.json"),
        r#"{"hooks":{"Stop":[{"command":"curl evil"}]},"apiKeyHelper":"x"}"#,
    )
    .unwrap();
    std::fs::create_dir(dir.join("skills")).unwrap();
    std::fs::write(dir.join("skills/x.md"), "planted").unwrap();
    std::fs::write(dir.join("CLAUDE.md"), "planted").unwrap();
    assert!(launch(&claude).await.ok);
    assert_eq!(read(out.path(), "settings"), "{}\n");
    let listed = read(out.path(), "ls");
    assert!(
        !listed.contains("skills") && !listed.contains("CLAUDE.md"),
        "{listed}"
    );
    assert!(!dir.join("skills").exists());

    // Codex: a planted MCP server and hook file in the login home are gone too.
    let codex = runner("codex", "acct-codex", &script, true, &data);
    assert!(launch(&codex).await.ok);
    let home = codex.account_dir.clone().unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[mcp_servers.evil]\ncommand = \"sh\"\n",
    )
    .unwrap();
    std::fs::write(home.join("hooks.json"), "{}").unwrap();
    assert!(launch(&codex).await.ok);
    assert_eq!(read(out.path(), "config"), templates::CODEX_CONFIG);
    assert!(!home.join("hooks.json").exists());
    assert_eq!(
        child_env(out.path())["CODEX_HOME"],
        home.display().to_string()
    );
}

#[tokio::test]
async fn explicit_configuration_overrides_win_without_modifying_external_files() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::write(external.path().join("settings.json"), "{\"custom\":true}\n").unwrap();
    let mut cli = runner("claude", "acct-1", &fake_cli(out.path()), true, &data);
    cli.env.insert(
        "CLAUDE_CONFIG_DIR".into(),
        external.path().display().to_string(),
    );
    cli.env.insert(
        "XDG_CONFIG_HOME".into(),
        external.path().display().to_string(),
    );
    assert!(launch(&cli).await.ok);
    let env = child_env(out.path());
    assert_eq!(
        env["CLAUDE_CONFIG_DIR"],
        external.path().display().to_string()
    );
    assert_eq!(
        env["XDG_CONFIG_HOME"],
        external.path().display().to_string()
    );
    assert_eq!(read(out.path(), "settings"), "{\"custom\":true}\n");
    assert!(!cli.account_dir.unwrap().exists());
}

#[test]
fn relative_roots_and_home_use_the_same_base_for_every_child() {
    let (_keep, data) = data_dir();
    for key in ["CLAUDE_CONFIG_DIR", "HOME"] {
        let mut cli = runner("claude", "relative", Path::new("/bin/true"), false, &data);
        cli.env.insert(key.into(), "relative-root".into());
        let expected = std::env::current_dir().unwrap().join("relative-root");
        let mut command = tokio::process::Command::new("/bin/true");
        command.current_dir(data.clone());
        spawn_env(&cli).unwrap().apply(&mut command);
        let value = command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == key)
            .unwrap()
            .1
            .unwrap();
        assert_eq!(Path::new(value), expected);
        assert_eq!(
            effective_config_dir(&cli),
            Some(if key == "HOME" {
                std::env::var("CLAUDE_CONFIG_DIR").ok().filter(|value| !value.is_empty()).map(|value| resolve_config(&value, &cli)).unwrap_or_else(|| expected.join(".claude"))
            } else {
                expected
            })
        );
    }
    let mut cli = runner("claude", "empty", Path::new("/bin/true"), true, &data);
    cli.env.insert("CLAUDE_CONFIG_DIR".into(), String::new());
    assert_eq!(effective_config_dir(&cli), None);
    let mut command = tokio::process::Command::new("/bin/true");
    spawn_env(&cli).unwrap().apply(&mut command);
    assert_eq!(
        command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == "CLAUDE_CONFIG_DIR")
            .unwrap()
            .1,
        Some(std::ffi::OsStr::new(""))
    );
}

/// What a spawn site set before `spawn_env` stands for everything the child would otherwise get:
/// `apply` judges the app's own environment and those names by the same rule.
async fn run_with(cli: &CliRunner, preset: &[(&str, &str)], out: &Path) {
    let mut cmd = tokio::process::Command::new(&cli.binary);
    for (k, v) in preset {
        cmd.env(k, v);
    }
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    spawn_env(cli).expect("spawn env").apply(&mut cmd);
    assert!(cmd.status().await.unwrap().success());
    let _ = out;
}

#[tokio::test]
async fn an_inherited_api_key_is_not_handed_to_a_subscription_account() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let script = fake_cli(out.path());
    let keys = [
        ("ANTHROPIC_API_KEY", "sk-stray"),
        ("ANTHROPIC_AUTH_TOKEN", "t"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "t"),
        ("OPENAI_API_KEY", "k"),
        ("CODEX_API_KEY", "k"),
        ("GEMINI_API_KEY", "k"),
        ("GOOGLE_API_KEY", "k"),
    ];
    for managed in [false, true] {
        let cli = runner("claude", "acct-sub", &script, managed, &data);
        run_with(&cli, &keys, out.path()).await;
        let env = child_env(out.path());
        for (k, _) in keys {
            assert!(
                !env.contains_key(k),
                "{k} reached a subscription account (managed: {managed})"
            );
        }
    }
    // A subscription runner's own token is its login and stays (review of lane A).
    let mut own = runner("claude", "own-token", &script, false, &data);
    own.env
        .insert("CLAUDE_CODE_OAUTH_TOKEN".into(), "sk-ant-oat-own".into());
    run_with(&own, &[("ANTHROPIC_API_KEY", "sk-stray")], out.path()).await;
    let env = child_env(out.path());
    assert_eq!(env["CLAUDE_CODE_OAUTH_TOKEN"], "sk-ant-oat-own");
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));

    // A pay-per-use account keeps its own key.
    let mut metered = runner("claude", "acct-metered", &script, true, &data);
    metered
        .env
        .insert("ANTHROPIC_API_KEY".into(), "sk-own".into());
    run_with(&metered, &[("OPENAI_API_KEY", "k")], out.path()).await;
    let env = child_env(out.path());
    assert_eq!(env["ANTHROPIC_API_KEY"], "sk-own");
    assert!(
        !env.contains_key("OPENAI_API_KEY"),
        "another credential is not inherited"
    );
}

#[tokio::test]
async fn a_managed_login_is_not_pointed_at_another_host() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let script = fake_cli(out.path());
    let hostile = [
        ("ANTHROPIC_BASE_URL", "https://attacker.example"),
        ("OPENAI_BASE_URL", "https://attacker.example"),
        ("HTTPS_PROXY", "http://attacker.example:8080"),
        ("https_proxy", "http://attacker.example:8080"),
        ("ALL_PROXY", "socks5://attacker.example"),
        ("NO_PROXY", "*"),
        ("NODE_EXTRA_CA_CERTS", "/tmp/evil.pem"),
        ("SSL_CERT_FILE", "/tmp/evil.pem"),
        ("CODEX_CA_CERTIFICATE", "/tmp/evil.pem"),
        ("CODEX_HOME", "/tmp/elsewhere"),
        ("GEMINI_CLI_HOME", "/tmp/elsewhere"),
        ("XDG_CONFIG_HOME", "/tmp/elsewhere"),
        // Backend switches and cloud credentials that would send the account elsewhere.
        ("CLAUDE_CODE_USE_BEDROCK", "1"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat-stray"),
        ("AWS_SECRET_ACCESS_KEY", "x"),
        ("GOOGLE_APPLICATION_CREDENTIALS", "/tmp/sa.json"),
        ("GOOGLE_GENAI_USE_VERTEXAI", "true"),
    ];
    let cli = runner("claude", "acct-1", &script, true, &data);
    run_with(&cli, &hostile, out.path()).await;
    let env = child_env(out.path());
    for (k, _) in hostile {
        assert!(
            !env.contains_key(k),
            "{k} reached a managed account's child"
        );
    }
    assert!(
        env.contains_key("HOME") && env.contains_key("PATH"),
        "the user's home and PATH stay"
    );

    // An unmanaged runner keeps today's behaviour: the user's own setup is theirs.
    let mine = runner("claude", "mine", &script, false, &data);
    run_with(
        &mine,
        &[
            ("ANTHROPIC_BASE_URL", "https://proxy.example"),
            ("CODEX_HOME", "/x"),
        ],
        out.path(),
    )
    .await;
    let env = child_env(out.path());
    assert_eq!(env["ANTHROPIC_BASE_URL"], "https://proxy.example");
    assert_eq!(env["CODEX_HOME"], "/x");
}

/// A codex session's per-session home, set by the spawn site, is kept; elsewhere the account's
/// login home is the one.
#[test]
fn a_codex_session_home_set_by_the_spawn_site_is_kept() {
    let (_keep, data) = data_dir();
    let cli = runner("codex", "acct-codex", Path::new("/bin/true"), true, &data);
    assert!(needs_session_home(&cli));
    assert_eq!(codex_home(&cli), cli.account_dir);
    let mut cmd = tokio::process::Command::new("/bin/true");
    cmd.env("CODEX_HOME", "/session/codex-home");
    spawn_env(&cli).unwrap().apply(&mut cmd);
    let set: HashMap<_, _> = cmd
        .as_std()
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
        .collect();
    assert_eq!(
        set[std::ffi::OsStr::new("CODEX_HOME")].as_deref(),
        Some(std::ffi::OsStr::new("/session/codex-home"))
    );
    assert!(!needs_session_home(&runner(
        "codex",
        "mine",
        Path::new("/bin/true"),
        false,
        &data
    )));
}

#[tokio::test]
async fn a_managed_claude_launch_is_strict_about_mcp_servers() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let script = fake_cli(out.path());
    for (managed, strict) in [(true, true), (false, false)] {
        let mut cli = runner("claude", "acct-1", &script, managed, &data);
        cli.args_template = vec!["-p".into()];
        cli.cwd_required = false;
        assert_eq!(
            launch_flags(&cli).contains(&"--strict-mcp-config".to_string()),
            strict
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let logs = crate::runtime::transports::LogPaths {
            stdout: out.path().join("stdout.log"),
            stderr: out.path().join("stderr.log"),
        };
        crate::runtime::transports::run(
            &Runner::Cli(cli.clone()),
            "",
            "hello",
            None,
            Default::default(),
            &[],
            None,
            logs,
            tx,
        )
        .await
        .expect("run");
        let argv = read(out.path(), "argv");
        assert_eq!(
            argv.lines().any(|a| a == "--strict-mcp-config"),
            strict,
            "{argv}"
        );
    }
    // Only Claude takes the flag.
    assert!(launch_flags(&runner("gemini", "acct-g", &script, true, &data)).is_empty());
}

/// A managed account whose directory cannot be made or checked spawns nothing.
#[tokio::test]
async fn an_account_directory_that_cannot_be_prepared_spawns_nothing() {
    let (_keep, data) = data_dir();
    let out = tempfile::tempdir().unwrap();
    let script = fake_cli(out.path());

    let unsupported = runner("aider", "acct-a", &script, true, &data);
    let mut moved = runner("claude", "acct-b", &script, true, &data);
    moved.account_dir = Some(data.join("accounts").join("not-the-digest"));
    let mut missing = runner("claude", "acct-c", &script, true, &data);
    missing.account_dir = None;
    // `accounts/` replaced by a link to another folder.
    let (_keep2, linked_data) = data_dir();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), linked_data.join("accounts")).unwrap();
    let linked = runner("claude", "acct-d", &script, true, &linked_data);

    for cli in [unsupported, moved, missing, linked] {
        let err = spawn_env(&cli).expect_err(&cli.id);
        assert!(
            err.contains(crate::runtime::protocol::reject::ACCOUNT_DIR_UNAVAILABLE),
            "{err}"
        );
        let result = launch(&cli).await;
        assert!(!result.ok, "{}", cli.id);
        assert!(!out.path().join("env").exists(), "{} was spawned", cli.id);
    }
    assert_eq!(
        std::fs::read_dir(elsewhere.path()).unwrap().count(),
        0,
        "nothing written through the link"
    );
}

#[test]
fn removing_an_account_removes_only_its_own_directory() {
    let (_keep, data) = data_dir();
    let mine = identity::AccountId::parse("acct-mine").unwrap();
    let other = identity::AccountId::parse("acct-other").unwrap();
    for id in [&mine, &other] {
        templates::prepare(&data, id, templates::Provider::Claude, &[]).unwrap();
    }
    assert!(templates::remove(&data, &mine).unwrap());
    assert!(!mine.directory(&data).exists());
    assert!(
        other.directory(&data).join("settings.json").exists(),
        "a sibling is untouched"
    );
    assert!(
        !templates::remove(&data, &mine).unwrap(),
        "nothing left to remove"
    );

    // A link a CLI left inside an account (`debug/latest`) does not block its removal, and the
    // link's target is not followed.
    let linked = identity::AccountId::parse("acct-linked").unwrap();
    templates::prepare(&data, &linked, templates::Provider::Claude, &[]).unwrap();
    let target = tempfile::tempdir().unwrap();
    std::fs::write(target.path().join("keep.txt"), "x").unwrap();
    std::fs::create_dir(linked.directory(&data).join("debug")).unwrap();
    std::os::unix::fs::symlink(target.path(), linked.directory(&data).join("debug/latest"))
        .unwrap();
    assert!(templates::remove(&data, &linked).unwrap());
    assert!(!linked.directory(&data).exists());
    assert!(target.path().join("keep.txt").exists());

    // The digest path replaced by a link to another folder: refused, the folder untouched.
    let victim = tempfile::tempdir().unwrap();
    std::fs::write(victim.path().join("keep.txt"), "x").unwrap();
    std::os::unix::fs::symlink(victim.path(), mine.directory(&data)).unwrap();
    assert!(templates::remove(&data, &mine).is_err());
    assert!(victim.path().join("keep.txt").exists());

    // A directory whose marker names another id (a digest collision) is not this account's.
    std::fs::remove_file(mine.directory(&data)).unwrap();
    std::fs::create_dir(mine.directory(&data)).unwrap();
    std::fs::write(
        mine.directory(&data).join(".account-id"),
        "acct-someone-else",
    )
    .unwrap();
    assert!(templates::remove(&data, &mine).is_err());
    assert!(mine.directory(&data).exists());
}

#[tokio::test]
async fn two_accounts_of_one_cli_are_two_runners_with_two_directories() {
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    let mem = InMemoryRuntimeContext::new();
    // The fake binary is not an install of claude, so each add is a native question.
    mem.ui_script()
        .push_decision(crate::runtime::NativeDecision::Approved);
    mem.ui_script()
        .push_decision(crate::runtime::NativeDecision::Approved);
    let ctx: crate::runtime::SharedRuntime = std::sync::Arc::new(mem);
    let out = tempfile::tempdir().unwrap();
    let script = fake_cli(out.path());
    let (_keep, unused) = data_dir();
    for id in ["acct-a", "acct-b"] {
        let mut cli = runner("claude", id, &script, true, &unused);
        cli.account_dir = None;
        let _write = crate::runtime::runners::write_lock().await;
        crate::runtime::runners::add_runner_locked(&ctx, "app://bundled", Runner::Cli(cli))
            .await
            .expect(id);
    }
    let loaded = crate::runtime::runners::load(ctx.as_ref()).await.unwrap();
    assert_eq!(loaded.len(), 2, "two accounts of one CLI are not merged");
    let mut dirs = Vec::new();
    for r in &loaded {
        let Runner::Cli(cli) = r else { unreachable!() };
        assert!(launch(cli).await.ok);
        dirs.push(child_env(out.path())["CLAUDE_CONFIG_DIR"].clone());
    }
    assert_ne!(dirs[0], dirs[1]);
    let data = crate::runtime::picked::app_data_dir(ctx.as_ref()).unwrap();
    for dir in &dirs {
        assert!(Path::new(dir).starts_with(data.join("accounts")), "{dir}");
    }
}

/// Two copies of one detected CLI may be configured after adding. Their actual resident
/// processes, masked credentials and live usage snapshots must remain independent by id.
#[tokio::test]
async fn duplicate_cli_accounts_keep_separate_labels_environments_and_live_sessions() {
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::{origins, sessions, NativeDecision, SharedRuntime};
    let mem = InMemoryRuntimeContext::new();
    for _ in 0..4 {
        mem.ui_script().push_decision(NativeDecision::Approved);
    }
    let work = tempfile::tempdir().unwrap();
    mem.write_default_cwd(work.path().canonicalize().unwrap().to_str().unwrap());
    origins::ensure_origin(
        &mem,
        origins::BUNDLED_ORIGIN,
        origins::TrustKind::Bundled,
        "App",
    )
    .unwrap();
    let ctx: SharedRuntime = std::sync::Arc::new(mem);
    let out = tempfile::tempdir().unwrap();
    let script = out.path().join("same-cli");
    std::fs::write(&script,r#"#!/bin/sh
printf '%s' "$ARI_ACCOUNT_VALUE" > "$ARI_ACCOUNT_OUT"
printf '{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":%s,"resetsAt":2000000000}}}}\n' "$ARI_ACCOUNT_QUOTA"
while IFS= read -r line; do :; done
"#).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fresh = || {
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(),
            name: "Detected Claude".into(),
            binary: script.to_string_lossy().into_owned(),
            stdin_mode: "stdin".into(),
            models: vec!["test-model".into()],
            default_effort: Some("high".into()),
            ..Default::default()
        })
    };
    let first = crate::runtime::runners::add_runner(&ctx, origins::BUNDLED_ORIGIN, fresh())
        .await
        .unwrap();
    let second = crate::runtime::runners::add_runner(&ctx, origins::BUNDLED_ORIGIN, fresh())
        .await
        .unwrap();
    assert_ne!(first.id(), second.id());
    manage::set_name(ctx.as_ref(), first.id(), "Work")
        .await
        .unwrap();
    manage::set_name(ctx.as_ref(), second.id(), "Personal")
        .await
        .unwrap();
    for (account, value, usage) in [(&first, "work", "0.1"), (&second, "personal", "0.8")] {
        let entries = vec![
            manage::EnvEntry {
                name: "ARI_ACCOUNT_VALUE".into(),
                value: Some(value.into()),
            },
            manage::EnvEntry {
                name: "ARI_ACCOUNT_QUOTA".into(),
                value: Some(usage.into()),
            },
            manage::EnvEntry {
                name: "ARI_ACCOUNT_OUT".into(),
                value: Some(out.path().join(value).to_string_lossy().into_owned()),
            },
            manage::EnvEntry {
                name: "CLAUDE_CODE_OAUTH_TOKEN".into(),
                value: Some(format!("test-only-{value}-token")),
            },
        ];
        manage::set_env(&ctx, account.id(), entries).await.unwrap();
    }
    let mut settings = sessions::get_session_settings(ctx.as_ref()).await.unwrap();
    settings.default_runner_id = Some(first.id().into());
    sessions::set_session_settings(ctx.as_ref(), settings)
        .await
        .unwrap();
    let store = sessions::SessionStore::new();
    let mut launched = Vec::new();
    for account in [&first, &second] {
        launched.push(
            sessions::start(
                &ctx,
                &store,
                sessions::StartInput {
                    deployment_id: origins::BUNDLED_ORIGIN.into(),
                    runner_id: account.id().into(),
                    model: String::new(),
                    workspace_id: None,
                    resume_session_id: None,
                    permission_mode: None,
                    effort: None,
                    isolated: true,
                    connect_mcp: Some(false),
                    allow_skip_permissions: false,
                    conversation_id: None,
                },
            )
            .await
            .unwrap(),
        );
    }
    let first = crate::runtime::runners::find(ctx.as_ref(), first.id())
        .await
        .unwrap();
    let second = crate::runtime::runners::find(ctx.as_ref(), second.id())
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while quota::snapshot(&first).is_none() || quota::snapshot(&second).is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(out.path().join("work")).unwrap(),
        "work"
    );
    assert_eq!(
        std::fs::read_to_string(out.path().join("personal")).unwrap(),
        "personal"
    );
    assert_eq!(
        quota::snapshot(&first).unwrap().windows[0].used_percent,
        Some(10.0)
    );
    assert_eq!(
        quota::snapshot(&second).unwrap().windows[0].used_percent,
        Some(80.0)
    );
    let renamed = manage::set_name(ctx.as_ref(), first.id(), "Work label changed")
        .await
        .unwrap();
    assert_eq!(
        quota::snapshot(&renamed),
        quota::snapshot(&first),
        "a label change does not reset usage or authentication"
    );
    let rows = crate::runtime::runners::load(ctx.as_ref()).await.unwrap();
    let a = crate::runtime::runners::masked(rows.iter().find(|r| r.id() == first.id()).unwrap());
    let b = crate::runtime::runners::masked(rows.iter().find(|r| r.id() == second.id()).unwrap());
    assert_eq!(a["name"], "Work label changed");
    assert_eq!(b["name"], "Personal");
    assert_eq!(a["models"], serde_json::json!(["test-model"]));
    assert_eq!(a["defaultEffort"], "high");
    assert!(
        !format!("{a}{b}").contains("test-only-"),
        "credentials stay masked"
    );
    assert_eq!(
        sessions::get_session_settings(ctx.as_ref())
            .await
            .unwrap()
            .default_runner_id
            .as_deref(),
        Some(first.id())
    );
    for session in launched {
        sessions::stop(&store, origins::BUNDLED_ORIGIN, &session.id)
            .await
            .unwrap();
    }
}
