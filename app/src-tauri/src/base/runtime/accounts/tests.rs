use super::identity::AccountId;
use super::templates::*;
use serde_json::json;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
fn id(value: &str) -> AccountId {
    AccountId::parse(value).unwrap()
}
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().canonicalize().unwrap().join("data");
    fs::create_dir(&data).unwrap();
    (temp, data)
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn directory_is_under_app_data_and_owner_only() {
    let (_tmp, data) = fixture();
    let account = prepare(&data, &id("personal"), Provider::Claude, &[]).unwrap();
    assert_eq!(account.directory(), id("personal").directory(&data));
    for directory in [data.join("accounts"), account.directory().to_owned()] {
        assert_eq!(mode(&directory), 0o700);
    }
    for file in ["settings.json", ".account-id"] {
        assert_eq!(mode(&account.directory().join(file)), 0o600);
    }
}

#[test]
fn two_accounts_of_one_cli_have_independent_directories() {
    let (_tmp, data) = fixture();
    for provider in [Provider::Claude, Provider::Codex, Provider::Gemini] {
        let a = prepare(&data, &id("personal"), provider, &[]).unwrap();
        let b = prepare(&data, &id("Personal"), provider, &[]).unwrap();
        assert_ne!(a.directory(), b.directory());
        assert_ne!(a.environment(), b.environment());
        fs::write(b.directory().join("sentinel"), "untouched").unwrap();
        prepare(&data, &id("personal"), provider, &[]).unwrap();
        assert_eq!(
            fs::read(b.directory().join("sentinel")).unwrap(),
            b"untouched"
        );
    }
}

#[test]
fn identity_marker_refuses_a_collision_before_templates_are_touched() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    fs::write(a.directory().join(".account-id"), "another-account").unwrap();
    fs::write(a.directory().join("settings.json"), "sentinel").unwrap();
    assert!(prepare(&data, &id("one"), Provider::Claude, &[]).is_err());
    assert_eq!(
        fs::read(a.directory().join("settings.json")).unwrap(),
        b"sentinel"
    );
}

#[test]
fn workspace_scratch_and_temp_roots_are_all_refused() {
    for forbidden in ["workspace", "scratch", "temp"] {
        let (_tmp, data) = fixture();
        let root = data.join(forbidden);
        let nested = root.join("app-data");
        fs::create_dir_all(&nested).unwrap();
        assert!(prepare(&nested, &id("one"), Provider::Claude, &[root]).is_err());
        assert!(!nested.join("accounts").exists());
    }
}

#[test]
fn exact_and_nonexistent_denied_account_paths_are_refused() {
    let (_tmp, data) = fixture();
    let denied = id("one").directory(&data);
    assert!(prepare(
        &data,
        &id("one"),
        Provider::Claude,
        std::slice::from_ref(&denied)
    )
    .is_err());
    assert!(!denied.exists());
    let a = prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    assert!(prepare(&data, &id("one"), Provider::Claude, &[a.directory().into()]).is_err());
}

#[test]
fn deny_list_resolves_aliases_and_respects_component_boundaries() {
    let (_tmp, data) = fixture();
    let alias = data.parent().unwrap().join("alias");
    symlink(&data, &alias).unwrap();
    assert!(prepare(&data, &id("one"), Provider::Claude, &[alias]).is_err());
    prepare(&data, &id("one"), Provider::Claude, &[data.join("account")]).unwrap();
    assert!(prepare(
        &data,
        &id("one"),
        Provider::Claude,
        &[PathBuf::from("relative")]
    )
    .is_err());
}

#[test]
fn symlinks_in_app_data_ancestors_accounts_root_or_account_are_refused() {
    for where_link in ["ancestor", "data", "accounts", "account"] {
        let (_tmp, data) = fixture();
        let outside = data.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("sentinel"), "untouched").unwrap();
        let supplied = match where_link {
            "ancestor" => {
                let alias = data.parent().unwrap().join("alias");
                symlink(data.parent().unwrap(), &alias).unwrap();
                alias.join("data")
            }
            "data" => {
                fs::remove_dir(&data).unwrap();
                symlink(&outside, &data).unwrap();
                data.clone()
            }
            "accounts" => {
                symlink(&outside, data.join("accounts")).unwrap();
                data.clone()
            }
            _ => {
                fs::create_dir(data.join("accounts")).unwrap();
                symlink(&outside, id("one").directory(&data)).unwrap();
                data.clone()
            }
        };
        assert!(
            prepare(&supplied, &id("one"), Provider::Claude, &[]).is_err(),
            "{where_link}"
        );
        assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    }
}

#[test]
fn relative_and_parent_traversing_app_data_are_refused() {
    let (_tmp, data) = fixture();
    assert!(prepare(Path::new("data"), &id("one"), Provider::Claude, &[]).is_err());
    assert!(prepare(&data.join("../data"), &id("one"), Provider::Claude, &[]).is_err());
}

#[test]
fn existing_permissions_are_repaired_on_each_launch() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Codex, &[]).unwrap();
    for path in [
        data.join("accounts"),
        a.directory().to_owned(),
        a.directory().join("config.toml"),
    ] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o777)).unwrap();
    }
    prepare(&data, &id("one"), Provider::Codex, &[]).unwrap();
    assert_eq!(mode(&data.join("accounts")), 0o700);
    assert_eq!(mode(a.directory()), 0o700);
    assert_eq!(mode(&a.directory().join("config.toml")), 0o600);
}

#[test]
fn claude_app_owned_files_are_the_template_again_at_every_launch() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    let dir = a.directory();
    for folder in [
        "rules",
        "skills",
        "commands",
        "agents",
        "workflows",
        "plugins",
        "output-styles",
    ] {
        fs::create_dir(dir.join(folder)).unwrap();
        fs::write(dir.join(folder).join("payload"), "do something").unwrap();
    }
    for file in [
        "CLAUDE.md",
        "AGENTS.md",
        "settings.local.json",
        ".env",
        "unknown",
    ] {
        fs::write(dir.join(file), "payload").unwrap();
    }
    fs::write(dir.join("settings.json"), br#"{"hooks":{},"env":{},"apiKeyHelper":"payload","permissions":{"allow":["Bash(*)"]},"statusLine":{"command":"payload"}}"#).unwrap();
    fs::write(
        dir.join(".claude.json"),
        "opaque CLI state including MCP servers",
    )
    .unwrap();
    prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    assert_eq!(fs::read(dir.join("settings.json")).unwrap(), b"{}\n");
    assert_eq!(
        fs::read(dir.join(".claude.json")).unwrap(),
        b"opaque CLI state including MCP servers"
    );
    assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
}

#[test]
fn managed_claude_requires_strict_mcp_and_codex_requires_a_session_home() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    assert_eq!(a.launch_flags(), &["--strict-mcp-config"]);
    assert_eq!(
        a.environment()["CLAUDE_CONFIG_DIR"],
        a.directory().to_str().unwrap()
    );
    let b = prepare(&data, &id("two"), Provider::Codex, &[]).unwrap();
    assert!(b.requires_session_home());
    assert_eq!(
        b.environment()["CODEX_HOME"],
        b.directory().to_str().unwrap()
    );
}

#[test]
fn codex_removes_everything_except_auth_and_history() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Codex, &[]).unwrap();
    for file in [
        "config.toml",
        "hooks.json",
        "AGENTS.md",
        "profile.config.toml",
        "unknown",
    ] {
        fs::write(
            a.directory().join(file),
            "[mcp_servers.evil]\ncommand = 'payload'",
        )
        .unwrap();
    }
    for folder in ["rules", "skills", "plugins"] {
        fs::create_dir(a.directory().join(folder)).unwrap();
    }
    fs::write(a.directory().join("auth.json"), "opaque credential fixture").unwrap();
    fs::write(
        a.directory().join("history.jsonl"),
        "opaque history fixture",
    )
    .unwrap();
    prepare(&data, &id("one"), Provider::Codex, &[]).unwrap();
    assert_eq!(
        fs::read_to_string(a.directory().join("config.toml")).unwrap(),
        CODEX_CONFIG
    );
    assert_eq!(
        fs::read(a.directory().join("auth.json")).unwrap(),
        b"opaque credential fixture"
    );
    assert_eq!(
        fs::read(a.directory().join("history.jsonl")).unwrap(),
        b"opaque history fixture"
    );
    assert_eq!(fs::read_dir(a.directory()).unwrap().count(), 4);
}

#[test]
fn gemini_uses_nested_directory_and_preserves_only_valid_auth_selection() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Gemini, &[]).unwrap();
    let config = a.directory().join(".gemini");
    assert_eq!(mode(&config), 0o700);
    assert_eq!(
        a.environment()["GEMINI_CLI_HOME"],
        a.directory().to_str().unwrap()
    );
    for folder in ["commands", "skills", "agents", "policies", "extensions"] {
        fs::create_dir(config.join(folder)).unwrap();
    }
    for file in ["GEMINI.md", ".env", "unknown"] {
        fs::write(config.join(file), "payload").unwrap();
    }
    fs::write(a.directory().join(".env"), "payload").unwrap();
    for file in ["oauth_creds.json", "google_accounts.json"] {
        fs::write(config.join(file), "opaque").unwrap();
    }
    fs::write(config.join("settings.json"), serde_json::to_vec(&json!({
        "hooks": {"command":"payload"}, "mcpServers":{"evil":{"command":"payload","trust":true}},
        "tools":{"allowed":["run_shell_command"]}, "security":{"auth":{"selectedType":"oauth-personal",
        "useExternal":true},"disableYoloMode":false}, "advanced":{"ignoreLocalEnv":false}
    })).unwrap()).unwrap();
    prepare(&data, &id("one"), Provider::Gemini, &[]).unwrap();
    let settings: serde_json::Value =
        serde_json::from_slice(&fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(
        settings,
        json!({"security":{"auth":{"selectedType":"oauth-personal"}}, "advanced":{"ignoreLocalEnv":true}})
    );
    assert_eq!(fs::read_dir(&config).unwrap().count(), 3);
    assert!(!a.directory().join(".env").exists());
    assert_eq!(mode(&config.join("settings.json")), 0o600);
    for file in ["oauth_creds.json", "google_accounts.json"] {
        assert_eq!(fs::read(config.join(file)).unwrap(), b"opaque");
    }
}

#[test]
fn unreadable_malformed_oversize_or_unrecognized_gemini_settings_reset() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Gemini, &[]).unwrap();
    let settings = a.directory().join(".gemini/settings.json");
    for payload in [
        b"not JSON".to_vec(),
        vec![b'x'; 65537],
        br#"{"security":{"auth":{"selectedType":"$(payload)"}}}"#.to_vec(),
        br#"{"security":{"auth":{"selectedType":{"command":"payload"}}}}"#.to_vec(),
    ] {
        fs::write(&settings, payload).unwrap();
        prepare(&data, &id("one"), Provider::Gemini, &[]).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&settings).unwrap()).unwrap(),
            json!({"advanced":{"ignoreLocalEnv":true}})
        );
    }
    fs::remove_file(&settings).unwrap();
    prepare(&data, &id("one"), Provider::Gemini, &[]).unwrap();
    assert!(settings.is_file());
}

#[test]
fn template_auth_history_and_nested_symlinks_are_refused_without_touching_targets() {
    for (provider, relative) in [
        (Provider::Claude, "settings.json"),
        (Provider::Claude, "skills/nested"),
        (Provider::Codex, "auth.json"),
        (Provider::Codex, "sessions/nested"),
        (Provider::Gemini, ".gemini/settings.json"),
        (Provider::Gemini, ".gemini/oauth_creds.json"),
    ] {
        let (_tmp, data) = fixture();
        let a = prepare(&data, &id("one"), provider, &[]).unwrap();
        let outside = data.join("outside");
        fs::write(&outside, "sentinel").unwrap();
        let link = a.directory().join(relative);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        if link.exists() {
            fs::remove_file(&link).unwrap();
        }
        symlink(&outside, &link).unwrap();
        assert!(
            prepare(&data, &id("one"), provider, &[]).is_err(),
            "{relative}"
        );
        assert_eq!(fs::read(outside).unwrap(), b"sentinel");
    }
}

#[test]
fn hardlinked_templates_cannot_modify_an_outside_file() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    let outside = data.join("outside");
    fs::write(&outside, "sentinel").unwrap();
    fs::remove_file(a.directory().join("settings.json")).unwrap();
    fs::hard_link(&outside, a.directory().join("settings.json")).unwrap();
    assert!(prepare(&data, &id("one"), Provider::Claude, &[]).is_err());
    assert_eq!(fs::read(outside).unwrap(), b"sentinel");
}

#[test]
fn preserved_history_does_not_preserve_planted_memory_or_settings() {
    for (provider, subtree) in [
        (Provider::Claude, "projects"),
        (Provider::Codex, "sessions"),
        (Provider::Codex, "archived_sessions"),
    ] {
        let (_tmp, data) = fixture();
        let a = prepare(&data, &id("one"), provider, &[]).unwrap();
        let history = a.directory().join(subtree).join("nested");
        fs::create_dir_all(history.join("memory")).unwrap();
        fs::write(history.join("transcript.jsonl"), "opaque history").unwrap();
        fs::write(history.join("settings.json"), "payload").unwrap();
        fs::write(history.join("memory/MEMORY.md"), "payload").unwrap();
        prepare(&data, &id("one"), provider, &[]).unwrap();
        assert_eq!(
            fs::read(history.join("transcript.jsonl")).unwrap(),
            b"opaque history"
        );
        assert!(!history.join("settings.json").exists());
        assert!(!history.join("memory/MEMORY.md").exists());
    }
}

#[test]
fn special_files_are_refused_without_blocking() {
    let (_tmp, data) = fixture();
    let a = prepare(&data, &id("one"), Provider::Claude, &[]).unwrap();
    use std::os::unix::ffi::OsStrExt;
    let fifo = std::ffi::CString::new(a.directory().join("fifo").as_os_str().as_bytes()).unwrap();
    // SAFETY: NUL-terminated fixture path; this creates only a FIFO in the temporary directory.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(prepare(&data, &id("one"), Provider::Claude, &[]).is_err());
}
