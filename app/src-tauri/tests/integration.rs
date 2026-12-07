//! Every integration test file but three, as modules of one test binary: linked once instead of
//! once per file. The files are unchanged and still read as their own crates (`mod common;` in each
//! one is its own copy). `m3_gaps`, `runner_env_vet` and `trust_attach` are separate `[[test]]`
//! targets in `Cargo.toml`: they set `HOME` or the process-wide document-gone hook.
//!
//! A new `tests/*.rs` file is not picked up by itself (`autotests = false`): add it below or as its
//! own `[[test]]`. `every_test_file_is_built` fails until it is.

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

/// The files above.
const MERGED: &[&str] = &[
    "app_schema",
    "app_window",
    "attachment_routes",
    "command_core",
    "crypto_negative",
    "crypto_vectors",
    "headless_session",
    "instructions",
    "lifecycle",
    "mcp_proxy",
    "metrics",
    "oneshot",
    "p3_verify",
    "recovery",
    "remote_permissions",
    "runners_routes",
    "security_local",
    "standalone_lifecycle",
    "toolhost",
    "transport_local",
    "transport_routes",
    "workspaces",
];

#[test]
fn every_test_file_is_built() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    // The files a `[[test]]` target of their own builds.
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml");
    let apart: Vec<&str> = manifest
        .lines()
        .filter_map(|l| {
            l.trim()
                .strip_prefix("path = \"tests/")?
                .strip_suffix(".rs\"")
        })
        .collect();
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
        if !MERGED.contains(&stem) && !apart.contains(&stem) {
            missing.push(name);
        }
    }
    assert!(
        missing.is_empty(),
        "no test target builds {missing:?}: add them to tests/integration.rs"
    );
}
