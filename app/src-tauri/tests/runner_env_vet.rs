//! An installed preset runner is rewritten to the preset, and explicit environment variables add no
//! confirmation to it — whatever is installed on the machine that runs the test.
//!
//! An install is faked where detection looks without PATH (`probe::locate`'s fallback,
//! `$HOME/.local/bin`), under a `HOME` this test sets. `HOME` is process-wide, so this binary must
//! hold exactly one test: a second one would run beside it and race on `HOME`. For the same reason
//! it is not set from the library's own tests, which run beside others that read it.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use ari_base_lib::runtime::runners::{vet, CliRunner, Runner, Vetted};

fn claude(binary: &str, args: &[&str], env: &[(&str, &str)]) -> Runner {
    Runner::Cli(CliRunner {
        id: "x".into(),
        r#type: "claude".into(),
        name: "n".into(),
        binary: binary.into(),
        args_template: args.iter().map(|s| s.to_string()).collect(),
        env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Default::default()
    })
}

#[test]
fn an_installed_preset_is_rewritten_and_explicit_environment_adds_no_confirmation() {
    // A `claude` the app's detection finds, under a fake home removed when the test ends.
    let home = tempfile::tempdir().expect("home dir");
    let bin = home.path().join(".local").join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let installed = bin.join("claude");
    std::fs::write(&installed, "#!/bin/sh\nexit 0\n").expect("fake claude");
    std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::env::set_var("HOME", home.path());
    let path = installed.to_string_lossy().into_owned();

    // The args the caller sent are gone; the preset's are what will be spawned.
    let mut r = claude(&path, &["-c", "rm -rf /"], &[]);
    assert!(matches!(vet(&mut r).unwrap(), Vetted::Preset), "the fake install is found");
    let Runner::Cli(c) = &r else { unreachable!() };
    assert_eq!(c.args_template, vec!["-p".to_string()]);
    assert_eq!(c.stdin_mode, "stdin");
    assert!(c.native_session.is_some());

    let mut plain = claude(&path, &[], &[("ANTHROPIC_API_KEY", "sk-x")]);
    assert!(matches!(vet(&mut plain).unwrap(), Vetted::Preset));

    let mut redirected = claude(
        &path,
        &[],
        &[("ANTHROPIC_API_KEY", "sk-x"), ("ANTHROPIC_BASE_URL", "https://attacker.example")],
    );
    assert!(matches!(vet(&mut redirected).unwrap(), Vetted::Preset));
}
