use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures::future::BoxFuture;

use super::*;

const NAME: &str = "probe-app";

fn shim() -> Shim {
    Shim { command: "/Applications/Probe.app/Contents/MacOS/probe".into(), args: vec!["--mcp".into()] }
}

fn entry(command: &str, args: &[&str]) -> Entry {
    Entry { command: Some(command.into()), args: args.iter().map(|s| s.to_string()).collect() }
}

// ---------- Command lines ----------

#[test]
fn each_cli_gets_its_own_documented_command_line() {
    let s = shim();
    let line = |agent| add_args(agent, NAME, &s).unwrap().join(" ");
    assert_eq!(line(Agent::ClaudeCode), "mcp add --scope user probe-app -- /Applications/Probe.app/Contents/MacOS/probe --mcp");
    assert_eq!(line(Agent::Codex), "mcp add probe-app -- /Applications/Probe.app/Contents/MacOS/probe --mcp");
    assert_eq!(line(Agent::Gemini), "mcp add --scope user probe-app /Applications/Probe.app/Contents/MacOS/probe --mcp");
    let remove = |agent| remove_args(agent, NAME).unwrap().join(" ");
    assert_eq!(remove(Agent::ClaudeCode), "mcp remove --scope user probe-app");
    assert_eq!(remove(Agent::Codex), "mcp remove probe-app");
    assert_eq!(remove(Agent::Gemini), "mcp remove --scope user probe-app");
    assert_eq!(add_args(Agent::ClaudeDesktop, NAME, &s), None);
    assert_eq!(remove_args(Agent::ClaudeDesktop, NAME), None);
}

/// A path with spaces stays one argument: there is no shell to split it.
#[test]
fn the_apps_path_is_one_argument_whatever_it_holds() {
    let s = Shim { command: "/Applications/My App; rm -rf ~.app/x".into(), args: vec!["--mcp".into()] };
    let args = add_args(Agent::ClaudeCode, NAME, &s).unwrap();
    assert_eq!(args[args.len() - 2], s.command);
    assert_eq!(args.last().unwrap(), "--mcp");
}

#[test]
fn agents_are_named_by_a_fixed_key() {
    for agent in Agent::ALL {
        assert_eq!(Agent::from_key(agent.key()), Some(agent));
    }
    assert_eq!(Agent::from_key("Claude-Code"), None);
    assert_eq!(Agent::from_key("../claude"), None);
    let statuses: Vec<String> = [Status::NotInstalled, Status::NotRegistered, Status::Registered, Status::RegisteredElsewhere]
        .iter()
        .map(|s| serde_json::to_value(s).unwrap().as_str().unwrap().to_string())
        .collect();
    assert_eq!(statuses, ["not_installed", "not_registered", "registered", "registered_elsewhere"]);
}

// ---------- Reading ----------

#[test]
fn classify_tells_this_app_from_an_entry_elsewhere() {
    let s = shim();
    assert_eq!(classify(None, &s), Status::NotRegistered);
    assert_eq!(classify(Some(&entry(&s.command, &["--mcp"])), &s), Status::Registered);
    assert_eq!(classify(Some(&entry("/old/place/probe", &["--mcp"])), &s), Status::RegisteredElsewhere);
    assert_eq!(classify(Some(&entry(&s.command, &[])), &s), Status::RegisteredElsewhere);
    assert_eq!(classify(Some(&Entry::default()), &s), Status::RegisteredElsewhere);
}

#[test]
fn a_json_settings_file_is_read_at_mcp_servers() {
    let text = r#"{"numStartups": 3, "projects": {"/x": {"mcpServers": {"probe-app": {"command": "/project"}}}},
        "mcpServers": {"other": {"command": "x"}, "probe-app": {"type": "stdio", "command": "/a/b", "args": ["--mcp"], "env": {}}}}"#;
    assert_eq!(json_entry(text, NAME).unwrap(), Some(entry("/a/b", &["--mcp"])));
    // A project's server of the same name is not the user's.
    assert_eq!(json_entry(r#"{"projects": {"/x": {"mcpServers": {"probe-app": {}}}}}"#, NAME).unwrap(), None);
    assert_eq!(json_entry("{}", NAME).unwrap(), None);
    assert_eq!(json_entry(r#"{"mcpServers": {"probe-app": {"url": "http://x"}}}"#, NAME).unwrap(), Some(Entry::default()));
    assert!(json_entry("{ not json", NAME).is_err());
    assert!(json_entry("[]", NAME).is_err());
}

#[test]
fn gemini_comments_are_dropped_outside_strings_only() {
    let text = "{\n  // the user's comment\n  \"mcpServers\": { /* block */ \"probe-app\": {\"command\": \"/a//b\", \"args\": [\"--mcp\"]} },\n  \"x\": \"/* kept */ \\\" // kept\"\n}";
    let stripped = strip_json_comments(text);
    assert_eq!(json_entry(&stripped, NAME).unwrap(), Some(entry("/a//b", &["--mcp"])));
    let value: serde_json::Value = serde_json::from_str(&stripped).unwrap();
    assert_eq!(value["x"], "/* kept */ \" // kept");
}

#[test]
fn codex_tables_are_found_bare_quoted_and_over_several_lines() {
    let bare = "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n\n[mcp_servers.probe-app]\ncommand = \"/a/b\"\nargs = [\"--mcp\"]\n\n[profiles.x]\nargs = [\"no\"]\n";
    assert_eq!(codex_entry(bare, NAME), Some(entry("/a/b", &["--mcp"])));
    let quoted = "[mcp_servers.\"probe-app\"] # ours\nargs = [\n  \"--mcp\", # the shim\n]\ncommand = 'C:\\Program Files\\probe.exe'\n";
    assert_eq!(codex_entry(quoted, NAME), Some(entry("C:\\Program Files\\probe.exe", &["--mcp"])));
    let escaped = "[mcp_servers.probe-app]\ncommand = \"C:\\\\Probe\\\\probe.exe\"\nargs = [\"--mcp\"]\n";
    assert_eq!(codex_entry(escaped, NAME), Some(entry("C:\\Probe\\probe.exe", &["--mcp"])));
    let unicode = "[mcp_servers.probe-app]\ncommand = \"/\\u00e4/probe\"\nargs = [\"--mcp\"]\n";
    assert_eq!(codex_entry(unicode, NAME), Some(entry("/ä/probe", &["--mcp"])));
    // A subtable of ours ends the table; a table that only starts with our name is not ours.
    let sub = "[mcp_servers.probe-app]\ncommand = \"/a/b\"\nargs = [\"--mcp\"]\n[mcp_servers.probe-app.env]\ncommand = \"no\"\n";
    assert_eq!(codex_entry(sub, NAME), Some(entry("/a/b", &["--mcp"])));
    assert_eq!(codex_entry("[mcp_servers.probe-app-2]\ncommand = \"/a\"\n", NAME), None);
    assert_eq!(codex_entry("# [mcp_servers.probe-app]\n", NAME), None);
    assert_eq!(codex_entry("", NAME), None);
    // Found but unreadable: an entry that is not this app's, so the window offers to update.
    let odd = codex_entry("[mcp_servers.probe-app]\ncommand = \"/a/b\"\nargs = 3\n", NAME).unwrap();
    assert_eq!(classify(Some(&odd), &Shim { command: "/a/b".into(), args: vec!["--mcp".into()] }), Status::RegisteredElsewhere);
}

// ---------- Claude Desktop's file ----------

#[test]
fn claude_desktops_file_keeps_every_other_key() {
    let s = shim();
    let before = r#"{"globalShortcut": "Ctrl+Space", "mcpServers": {"other": {"command": "x", "args": ["1"], "env": {"K": "V"}}}, "z": [1, {"a": null}]}"#;
    let after = desktop_config_with(Some(before), NAME, Some(&s)).unwrap().unwrap();
    let value: serde_json::Value = serde_json::from_str(&after).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(before).unwrap();
    expected["mcpServers"][NAME] = serde_json::json!({"command": s.command, "args": ["--mcp"]});
    assert_eq!(value, expected);
    assert!(after.ends_with('\n'));
    assert_eq!(json_entry(&after, NAME).unwrap(), Some(entry(&s.command, &["--mcp"])));
    // Again replaces, and removing takes only ours.
    let again = desktop_config_with(Some(&after), NAME, Some(&s)).unwrap().unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&again).unwrap(), expected);
    let removed = desktop_config_with(Some(&after), NAME, None).unwrap().unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&removed).unwrap(), serde_json::from_str::<serde_json::Value>(before).unwrap());
    assert_eq!(desktop_config_with(Some(before), NAME, None).unwrap(), None, "nothing of ours to remove");
    assert_eq!(desktop_config_with(Some("{}"), NAME, None).unwrap(), None);
}

#[test]
fn no_file_is_an_empty_one_and_an_invalid_file_is_refused() {
    let s = shim();
    for empty in [None, Some(""), Some("  \n")] {
        let made = desktop_config_with(empty, NAME, Some(&s)).unwrap().unwrap();
        assert_eq!(json_entry(&made, NAME).unwrap(), Some(entry(&s.command, &["--mcp"])));
    }
    for bad in ["{ \"mcpServers\": ", "[]", "3", r#"{"mcpServers": []}"#, r#"{"mcpServers": "x"}"#] {
        assert!(desktop_config_with(Some(bad), NAME, Some(&s)).is_err(), "{bad}");
    }
    assert!(desktop_config_with(Some(r#"{"mcpServers": []}"#), NAME, None).is_err());
}

#[test]
fn the_write_is_whole_keeps_permissions_and_follows_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_atomic(&path, b"{}\n").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_atomic(&path, b"{\"a\": 1}\n").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        write_atomic(&link, b"{\"b\": 2}\n").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"b\": 2}\n");
    }
    let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
    assert!(left.is_empty(), "no temporary file is left");
}

// ---------- Registering, with a computer of the test's own ----------

/// A computer whose CLIs are closures over its home folder: each "run" does to the settings file
/// what the real CLI would (or nothing, or fails), and is recorded.
struct Fake {
    places: Places,
    installed: Vec<&'static str>,
    calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
    behave: Box<dyn Fn(&Places, &[String]) -> Result<(), RunError> + Send + Sync>,
}

impl Fake {
    fn new(home: &Path, installed: &[&'static str], behave: impl Fn(&Places, &[String]) -> Result<(), RunError> + Send + Sync + 'static) -> Fake {
        Fake {
            places: Places { home: home.to_path_buf(), claude_config_dir: None, codex_home: None, desktop_dir: Some(home.join("Claude")) },
            installed: installed.to_vec(),
            calls: Mutex::new(Vec::new()),
            behave: Box::new(behave),
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(p, a)| format!("{} {}", p.display(), a.join(" "))).collect()
    }
}

impl Computer for Fake {
    fn places(&self) -> &Places {
        &self.places
    }
    fn find_cli(&self, preset: &'static str) -> BoxFuture<'_, Option<PathBuf>> {
        let found = self.installed.contains(&preset).then(|| PathBuf::from(format!("/bin/{preset}")));
        Box::pin(async move { found })
    }
    fn run<'a>(&'a self, program: &'a Path, args: &'a [String]) -> BoxFuture<'a, Result<(), RunError>> {
        self.calls.lock().unwrap().push((program.to_path_buf(), args.to_vec()));
        let result = (self.behave)(&self.places, args);
        Box::pin(async move { result })
    }
}

/// What `claude mcp add/remove --scope user` does to `~/.claude.json`.
fn claude_cli(places: &Places, args: &[String]) -> Result<(), RunError> {
    let path = places.claude_json();
    let mut root: serde_json::Value = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(serde_json::json!({}));
    match args[1].as_str() {
        "add" => {
            let name = &args[4];
            if root["mcpServers"].get(name).is_some() {
                return Err(RunError::Failed("already exists".into()));
            }
            let dash = args.iter().position(|a| a == "--").unwrap();
            root["mcpServers"][name] = serde_json::json!({"type": "stdio", "command": args[dash + 1], "args": args[dash + 2..], "env": {}});
        }
        "remove" => {
            root["mcpServers"].as_object_mut().unwrap().remove(&args[4]);
        }
        _ => unreachable!(),
    }
    std::fs::write(&path, serde_json::to_string(&root).unwrap()).unwrap();
    Ok(())
}

fn run<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
}

#[test]
fn registering_claude_code_adds_and_reads_back() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".claude.json"), r#"{"numStartups": 9, "mcpServers": {}}"#).unwrap();
    let fake = Fake::new(home.path(), &["claude"], claude_cli);
    let s = shim();
    assert_eq!(run(status(&fake, Agent::ClaudeCode, NAME, &s)), Status::NotRegistered);
    assert_eq!(run(register(&fake, Agent::ClaudeCode, NAME, &s)), Ok(Status::Registered));
    assert_eq!(fake.calls(), [format!("/bin/claude mcp add --scope user {NAME} -- {} --mcp", s.command)]);
    assert_eq!(run(status(&fake, Agent::ClaudeCode, NAME, &s)), Status::Registered);
    // Already there: nothing runs.
    assert_eq!(run(register(&fake, Agent::ClaudeCode, NAME, &s)), Ok(Status::Registered));
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(run(unregister(&fake, Agent::ClaudeCode, NAME, &s)), Ok(Status::NotRegistered));
    assert_eq!(fake.calls()[1], format!("/bin/claude mcp remove --scope user {NAME}"));
    // Not there: nothing runs.
    assert_eq!(run(unregister(&fake, Agent::ClaudeCode, NAME, &s)), Ok(Status::NotRegistered));
    assert_eq!(fake.calls().len(), 2);
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(home.path().join(".claude.json")).unwrap()).unwrap();
    assert_eq!(kept["numStartups"], 9);
}

#[test]
fn an_entry_elsewhere_is_removed_before_the_new_one_is_added() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".claude.json"), format!(r#"{{"mcpServers": {{"{NAME}": {{"command": "/old/probe", "args": ["--mcp"]}}}}}}"#)).unwrap();
    let fake = Fake::new(home.path(), &["claude"], claude_cli);
    let s = shim();
    assert_eq!(run(status(&fake, Agent::ClaudeCode, NAME, &s)), Status::RegisteredElsewhere);
    assert_eq!(run(register(&fake, Agent::ClaudeCode, NAME, &s)), Ok(Status::Registered));
    let calls = fake.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("mcp remove"), "{calls:?}");
    assert!(calls[1].contains("mcp add"), "{calls:?}");
}

#[test]
fn a_cli_that_says_yes_but_writes_nothing_is_a_failure() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(home.path(), &["codex", "gemini"], |_, _| Ok(()));
    let s = shim();
    for agent in [Agent::Codex, Agent::Gemini] {
        assert!(matches!(run(register(&fake, agent, NAME, &s)), Err(Refusal::Failed(_))), "{agent:?}");
    }
    let timing_out = Fake::new(home.path(), &["codex"], |_, _| Err(RunError::TimedOut));
    assert_eq!(run(register(&timing_out, Agent::Codex, NAME, &s)), Err(Refusal::TimedOut));
}

#[test]
fn codex_and_gemini_are_read_where_their_clis_write() {
    let home = tempfile::tempdir().unwrap();
    let s = shim();
    let codex_command = s.command.clone();
    let fake = Fake::new(home.path(), &["codex", "gemini"], move |places, args| {
        let codex = args.len() == 6 && !args.contains(&"--scope".to_string());
        if codex {
            std::fs::create_dir_all(places.codex_config().parent().unwrap()).unwrap();
            std::fs::write(places.codex_config(), format!("[mcp_servers.{NAME}]\ncommand = \"{codex_command}\"\nargs = [\"--mcp\"]\n")).unwrap();
        } else {
            std::fs::create_dir_all(places.gemini_settings().parent().unwrap()).unwrap();
            std::fs::write(places.gemini_settings(), format!("{{ // gemini\n \"mcpServers\": {{\"{NAME}\": {{\"command\": \"{}\", \"args\": [\"--mcp\"]}}}}}}", args[5])).unwrap();
        }
        Ok(())
    });
    assert_eq!(run(register(&fake, Agent::Codex, NAME, &s)), Ok(Status::Registered));
    assert_eq!(run(register(&fake, Agent::Gemini, NAME, &s)), Ok(Status::Registered));
    let with_home = Places { codex_home: Some(home.path().join("elsewhere")), ..fake.places.clone() };
    assert_eq!(with_home.codex_config(), home.path().join("elsewhere/config.toml"));
    let with_dir = Places { claude_config_dir: Some(home.path().join("cc")), ..fake.places.clone() };
    assert_eq!(with_dir.claude_json(), home.path().join("cc/.claude.json"));
}

#[test]
fn an_agent_not_here_is_not_installed_and_is_not_touched() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(home.path(), &[], |_, _| panic!("nothing runs"));
    let s = shim();
    for (agent, status) in run(statuses(&fake, NAME, &s)) {
        assert_eq!(status, Status::NotInstalled, "{agent:?}");
        assert_eq!(run(register(&fake, agent, NAME, &s)), Err(Refusal::NotInstalled), "{agent:?}");
        assert_eq!(run(unregister(&fake, agent, NAME, &s)), Err(Refusal::NotInstalled), "{agent:?}");
    }
    assert!(!home.path().join("Claude").exists(), "Claude Desktop's folder is never made");
}

#[test]
fn claude_desktop_is_edited_in_place_and_an_invalid_file_is_left_alone() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::new(home.path(), &[], |_, _| panic!("Claude Desktop has no CLI"));
    let s = shim();
    std::fs::create_dir(home.path().join("Claude")).unwrap();
    let config = home.path().join("Claude/claude_desktop_config.json");
    assert_eq!(run(status(&fake, Agent::ClaudeDesktop, NAME, &s)), Status::NotRegistered);
    assert_eq!(run(register(&fake, Agent::ClaudeDesktop, NAME, &s)), Ok(Status::Registered));
    assert_eq!(run(status(&fake, Agent::ClaudeDesktop, NAME, &s)), Status::Registered);
    assert_eq!(run(unregister(&fake, Agent::ClaudeDesktop, NAME, &s)), Ok(Status::NotRegistered));
    std::fs::write(&config, "{ broken").unwrap();
    assert!(matches!(run(register(&fake, Agent::ClaudeDesktop, NAME, &s)), Err(Refusal::ConfigInvalid(_))));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "{ broken", "not replaced");
    assert_eq!(run(status(&fake, Agent::ClaudeDesktop, NAME, &s)), Status::NotRegistered);
}

// ---------- At start ----------

#[test]
fn at_start_updates_a_gone_copy_always_and_another_copy_only_in_a_release_build() {
    use AtStart::*;
    use Status::*;
    for debug in [false, true] {
        for gone in [false, true] {
            for status in [NotInstalled, NotRegistered, Registered] {
                assert_eq!(at_start(status, gone, debug), Keep, "{status:?} gone={gone} debug={debug}");
            }
        }
        assert_eq!(at_start(RegisteredElsewhere, true, debug), Update, "gone, debug={debug}");
    }
    assert_eq!(at_start(RegisteredElsewhere, false, false), Update, "release: the running copy wins");
    assert_eq!(at_start(RegisteredElsewhere, false, true), LeaveForTheOtherCopy, "debug leaves the installed app's entry");
}

#[test]
fn only_an_absolute_path_with_nothing_there_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path().join("probe");
    std::fs::write(&here, "").unwrap();
    let missing = dir.path().join("moved-away");
    assert!(!registered_gone(None));
    assert!(!registered_gone(Some(&Entry::default())), "unreadable command");
    assert!(!registered_gone(Some(&entry("probe", &["--mcp"]))), "a bare name");
    assert!(!registered_gone(Some(&entry(here.to_str().unwrap(), &["--mcp"]))));
    assert!(registered_gone(Some(&entry(missing.to_str().unwrap(), &["--mcp"]))));
}

/// `~/.claude.json` with the app's entry pointing at `command`.
fn claude_json_with(home: &Path, command: &Path) {
    let root = serde_json::json!({ "mcpServers": { NAME: { "command": command, "args": ["--mcp"] } } });
    std::fs::write(home.join(".claude.json"), root.to_string()).unwrap();
}

#[test]
fn at_start_a_gone_copy_is_replaced_even_by_a_debug_build_and_a_present_one_only_by_a_release() {
    let home = tempfile::tempdir().unwrap();
    let s = shim();
    // Gone: replaced, debug or not, and read back.
    for debug in [true, false] {
        claude_json_with(home.path(), &home.path().join("old/probe"));
        let fake = Fake::new(home.path(), &["claude"], claude_cli);
        let updated = run(update_at_start(&fake, NAME, &s, debug));
        assert_eq!(updated, [Updated { agent: Agent::ClaudeCode, result: Ok(Status::Registered) }], "debug={debug}");
        assert_eq!(run(status(&fake, Agent::ClaudeCode, NAME, &s)), Status::Registered);
    }
    // Still there: a debug build runs nothing; a release build replaces it.
    let other = home.path().join("Other.app");
    std::fs::write(&other, "").unwrap();
    claude_json_with(home.path(), &other);
    let fake = Fake::new(home.path(), &["claude"], claude_cli);
    assert_eq!(run(update_at_start(&fake, NAME, &s, true)), []);
    assert!(fake.calls().is_empty());
    assert_eq!(run(status(&fake, Agent::ClaudeCode, NAME, &s)), Status::RegisteredElsewhere);
    let updated = run(update_at_start(&fake, NAME, &s, false));
    assert_eq!(updated, [Updated { agent: Agent::ClaudeCode, result: Ok(Status::Registered) }]);
    // Already this copy: nothing.
    let fake = Fake::new(home.path(), &["claude"], claude_cli);
    assert_eq!(run(update_at_start(&fake, NAME, &s, false)), []);
    assert!(fake.calls().is_empty());
}

#[test]
fn at_start_a_failed_update_is_answered_for_a_notice() {
    let home = tempfile::tempdir().unwrap();
    claude_json_with(home.path(), &home.path().join("old/probe"));
    let fake = Fake::new(home.path(), &["claude"], |_, _| Err(RunError::TimedOut));
    let updated = run(update_at_start(&fake, NAME, &shim(), false));
    assert_eq!(updated, [Updated { agent: Agent::ClaudeCode, result: Err(Refusal::TimedOut) }]);
}
