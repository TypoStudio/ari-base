//! The integration tests, as modules of one test binary: linked once instead of once per file. The
//! files are unchanged and still read as their own crates (`mod common;` in each one is its own
//! copy). `m3_gaps`, `runner_env_vet` and `trust_attach` are separate `[[test]]` targets in
//! `Cargo.toml`: they set `HOME` or the process-wide document-gone hook.
//!
//! A product's own test files go in `integration/local.rs`, not here: this list is upstream's, and
//! a fork that keeps its additions in the other file takes upstream's changes to it without a
//! conflict. A new `tests/*.rs` is not picked up by itself (`autotests = false`);
//! `every_test_file_is_built` fails until one of the two files, or a `[[test]]`, names it.

#[path = "accounts_on_one_origin.rs"]
mod accounts_on_one_origin;
#[path = "app_prompt.rs"]
mod app_prompt;
#[path = "app_schema.rs"]
mod app_schema;
#[path = "app_window.rs"]
mod app_window;
#[path = "attachment_routes.rs"]
mod attachment_routes;
#[path = "command_core.rs"]
mod command_core;
#[path = "crypto_negative.rs"]
mod crypto_negative;
#[path = "crypto_vectors.rs"]
mod crypto_vectors;
#[path = "headless_session.rs"]
mod headless_session;
#[path = "instructions.rs"]
mod instructions;
#[path = "lifecycle.rs"]
mod lifecycle;
#[path = "mcp_proxy.rs"]
mod mcp_proxy;
#[path = "metrics.rs"]
mod metrics;
#[path = "oneshot.rs"]
mod oneshot;
#[path = "p3_verify.rs"]
mod p3_verify;
#[path = "recovery.rs"]
mod recovery;
#[path = "remote_permissions.rs"]
mod remote_permissions;
#[path = "runners_routes.rs"]
mod runners_routes;
#[path = "security_local.rs"]
mod security_local;
#[path = "session_rule.rs"]
mod session_rule;
#[path = "standalone_lifecycle.rs"]
mod standalone_lifecycle;
#[path = "toolhost.rs"]
mod toolhost;
#[path = "transport_local.rs"]
mod transport_local;
#[path = "transport_routes.rs"]
mod transport_routes;
#[path = "workspaces.rs"]
mod workspaces;

/// The product's own test files.
#[path = "integration/local.rs"]
mod local;

/// Files named by `#[path = "…"]` in `source`, as stems: `"x.rs"` and `"../x.rs"` are both `x`.
fn named_files(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|l| l.trim().strip_prefix("#[path = \"")?.split('"').next())
        .filter_map(|p| p.rsplit('/').next()?.strip_suffix(".rs").map(str::to_owned))
        .collect()
}

#[test]
fn every_test_file_is_built() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read =
        |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"));
    let manifest = read("Cargo.toml");
    let mut built = named_files(&read("tests/integration.rs"));
    built.extend(named_files(&read("tests/integration/local.rs")));
    // The files a `[[test]]` target of their own builds.
    built.extend(manifest.lines().filter_map(|l| {
        Some(
            l.trim()
                .strip_prefix("path = \"tests/")?
                .strip_suffix(".rs\"")?
                .to_owned(),
        )
    }));
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(root.join("tests")).expect("tests dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let Some(stem) = name.strip_suffix(".rs") else {
            continue;
        };
        if !built.iter().any(|b| b == stem) {
            missing.push(name);
        }
    }
    assert!(
        missing.is_empty(),
        "no test target builds {missing:?}: add them to tests/integration/local.rs"
    );
}

/// The build settings that keep `target/` small (developer guide §5.6). They live in `Cargo.toml`,
/// which a product edits for its own dependencies: this says so when a merge left them out.
#[test]
fn the_build_settings_stay() {
    let manifest = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
    )
    .expect("Cargo.toml");
    let lines: Vec<&str> = manifest.lines().map(str::trim).collect();
    for (setting, why) in [
        ("crate-type = [\"rlib\"]", "`staticlib` and `cdylib` are for mobile and add a ~500 MB library to every desktop build"),
        ("autotests = false", "without it every tests/*.rs is linked again as a program of its own"),
        ("path = \"tests/integration.rs\"", "the one test binary the files in tests/ are built into"),
    ] {
        assert!(lines.contains(&setting), "app/src-tauri/Cargo.toml: `{setting}` is missing — {why}");
    }
}
