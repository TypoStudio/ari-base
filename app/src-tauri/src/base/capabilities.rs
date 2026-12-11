//! What this build of the app can do, with a version on it (RLY-1-6).
//!
//! One entry per capability group, which is the granularity a page actually branches on. [`Feature`]
//! serialises to the strings of `AgentFeature` in
//! `packages/agent-client/src/transport/AgentTransport.ts`, and [`Support`] to its
//! `AgentFeatureSupport` union, because the page reads this JSON into those types.
//!
//! The page's tests have a second copy of this table — the device double
//! (`packages/agent-client/src/relay/deviceDouble.ts`). So this file writes
//! `protocol/fixtures/capabilities/capabilities.json` and the TS test reads it: the double is checked
//! against what the app actually answers rather than against what somebody typed twice. It sits in a
//! **subdirectory** because the contract tests read every `*.json` directly under `fixtures/` as a
//! `{ outer, inner }` message, and this is not one. Regenerate with
//! `RELAY_REGEN_FIXTURES=1 cargo test capabilities`.
//!
//! Protocol v2 has fourteen rows. A module that is absent from a build has **no row** — a row comes
//! back with its module (`jobs`, `git`, design §12.2). Rows that are present but not offered are
//! `unsupported`. P4 added `tools` and `accounts` and flipped `instructions` to `direct`; the rows
//! were written with the contract (P4 lane S) and the behaviour behind them by the lanes after it.
//!
//! An app feature adds its own rows, keyed `<label>.<name>` (protocol/README.md §3.8), beside these —
//! [`answer`] puts them in. A build whose feature adds none answers exactly the base table.
//!
//! What this is **not**: a permission check. Answering `Direct` says the app implements the
//! capability, not that the asking page may use it. Authorisation is the transport's business.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A capability group, spelled as `AgentFeature` spells it.
///
/// Ordered as the TS union is ordered, which is also the order `BTreeMap` will serialise them in
/// (derived `Ord` on an enum is declaration order), so the JSON reads like the table it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Feature {
    /// Conversations: start, prompt, interrupt, stop, resume, transcript.
    Session,
    /// Forgetting a conversation and its transcript (`conversation.remove`).
    ///
    /// A separate question from whether a conversation can be *held*: the screen draws a delete
    /// button or it does not, and a button that throws is worse than one that is not there.
    SessionDelete,
    /// Listing, probing and testing runners.
    Runners,
    /// A runner's environment variables and stored secrets. The value never leaves this machine and
    /// the approval is a dialog here, never a page elsewhere.
    RunnerSecrets,
    /// Looking for the agent CLIs and local model servers installed on this computer
    /// (`runners.probe`). **`direct`, not `native`**: probing writes nothing, and what would make it
    /// a leak — the binary path — is dropped by `runners::masked_candidates`.
    RunnerDiscovery,
    /// Asking a runner one question and getting its answer back (`runners.ask`).
    RunnerAsk,
    /// Working folders registered under `(origin, key)` (`workspace.*`).
    Workspaces,
    /// App-wide session defaults: idle timeout, MCP connection, the default runner
    /// (`settings.get`/`settings.put`). App-wide, where workspaces are per origin — two answers.
    Settings,
    /// Choosing a folder. An OS picker is the only thing that can grant a path, and design §8
    /// forbids satisfying it remotely.
    FolderPick,
    /// Uploading, listing, previewing and removing attachments.
    Attachments,
    /// Choosing a file. Same reason as [`Feature::FolderPick`].
    FilePick,
    /// Applying `conversation.start.instructions` to the runner (P4, plan §4.4).
    Instructions,
    /// The app's tool host: a conversation calls the tools of the origin's host through the app's
    /// gate, on the MCP proxy and on the tool loop alike (P4, plan §1). Which conversation gets a
    /// host is the app's decision; no page names one.
    Tools,
    /// Account management — managed config directories, sign-in, usage (P4, plan §5). `native`:
    /// only the app's own settings window adds, signs in or removes a managed account.
    Accounts,
}

impl Feature {
    /// Every variant, in declaration order. The one place the list exists — [`capabilities`] and
    /// the test both read it, so a new variant cannot be forgotten by only one of them.
    pub const ALL: [Feature; 14] = [
        Feature::Session,
        Feature::SessionDelete,
        Feature::Runners,
        Feature::RunnerSecrets,
        Feature::RunnerDiscovery,
        Feature::RunnerAsk,
        Feature::Workspaces,
        Feature::Settings,
        Feature::FolderPick,
        Feature::Attachments,
        Feature::FilePick,
        Feature::Instructions,
        Feature::Tools,
        Feature::Accounts,
    ];
}

/// How a capability group is offered, spelled as `AgentFeatureSupport` spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Support {
    /// The browser drives it over the transport, local or relayed (`직접`).
    Direct,
    /// It can be started from the browser, but it finishes at a dialog on this machine
    /// (`네이티브`). The browser shows "대상 컴퓨터에서 확인이 필요합니다" and waits; it is never
    /// reported as a silent success or a silent failure (design §3).
    Native,
    /// This build does not offer it at all (`미지원`).
    Unsupported,
}

/// The whole answer: which protocol versions, which build, and what it can do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Envelope protocol versions this build speaks (protocol/README.md §7).
    pub protocol_versions: Vec<u8>,
    /// This app's own version, so a browser can tell two relays of the same user apart and a bug
    /// report names a build.
    pub app_version: String,
    pub features: BTreeMap<Feature, Support>,
}

/// What this build answers today.
///
/// [`Feature::RunnerSecrets`] is `native` even though `runners.add`/`update` are commands: they can
/// be *started* from a page, and they finish at a dialog on this computer — which is exactly what
/// `native` means. The page is told to expect that.
pub fn capabilities() -> Capabilities {
    let mut features = BTreeMap::new();
    for feature in Feature::ALL {
        let support = match feature {
            Feature::Session
            | Feature::SessionDelete
            | Feature::Runners
            | Feature::RunnerDiscovery
            | Feature::RunnerAsk
            | Feature::Workspaces
            | Feature::Settings
            | Feature::Attachments
            | Feature::Instructions
            | Feature::Tools => Support::Direct,
            // The four that end at this machine: a secret that must not travel, two pickers only
            // the OS can put up, and accounts, whose sign-in is the settings window's.
            Feature::RunnerSecrets
            | Feature::FolderPick
            | Feature::FilePick
            | Feature::Accounts => Support::Native,
        };
        features.insert(feature, support);
    }

    Capabilities {
        protocol_versions: vec![crate::crypto::PROTOCOL_VERSION],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        features,
    }
}

/// The body `capabilities.get` answers and `GET /v1/capabilities` seals (that route adds the two
/// fields only a session knows): [`capabilities`], `feature`'s rows added to `features`, and
/// `commands` — every command type this build decodes, the base's 33 in table order and then the
/// feature's. With no feature rows, `features` is the base table exactly.
pub fn answer(feature: Option<&dyn crate::runtime::feature_protocol::FeatureProtocol>) -> serde_json::Value {
    let mut body = serde_json::to_value(capabilities()).unwrap_or(serde_json::Value::Null);
    let mut commands: Vec<&str> = crate::runtime::protocol::InnerCommand::type_names().to_vec();
    if let Some(object) = body.as_object_mut() {
        if let (Some(feature), Some(features)) = (feature, object.get_mut("features").and_then(|f| f.as_object_mut())) {
            for (row, support) in feature.capabilities() {
                features.insert((*row).to_string(), serde_json::json!(support));
            }
            commands.extend(feature.commands().iter().map(|spec| spec.type_name));
        }
        object.insert("commands".into(), serde_json::json!(commands));
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.3.7 wire compatibility: a feature that adds nothing changes nothing. The app's own feature
    /// answers the base table, row for row the fixture's, and the base's 33 commands.
    #[test]
    fn a_feature_that_adds_nothing_answers_the_base_table() {
        let app = answer(crate::feature::app().protocol);
        let feature_adds_nothing = crate::feature::app()
            .protocol
            .is_none_or(|p| p.commands().is_empty() && p.capabilities().is_empty());
        if feature_adds_nothing {
            assert_eq!(app, answer(None));
        }
        let base = answer(None);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../protocol/fixtures/capabilities/capabilities.json");
        let fixture: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(base["features"], fixture["features"]);
        assert_eq!(base["commands"], serde_json::json!(crate::runtime::protocol::InnerCommand::type_names()));
        assert_eq!(base["commands"].as_array().unwrap().len(), 33);
    }

    /// A feature's rows and commands join the base's, under their own names.
    #[test]
    fn a_features_rows_and_commands_join_the_base_table() {
        use crate::runtime::feature_protocol::test_feature::{BOARD, LIST, MOVE};
        let body = answer(Some(&BOARD));
        let base = answer(None);
        let features = body["features"].as_object().unwrap();
        assert_eq!(features.len(), Feature::ALL.len() + 1);
        assert_eq!(features["board.cards"], "direct");
        for (key, value) in base["features"].as_object().unwrap() {
            assert_eq!(&features[key], value, "{key} is the base's");
        }
        let commands: Vec<&str> = body["commands"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
        assert_eq!(&commands[..33], crate::runtime::protocol::InnerCommand::type_names());
        assert_eq!(&commands[33..], &[MOVE, LIST]);
    }

    #[test]
    fn every_feature_has_an_entry_and_the_json_keys_match_the_browser_union() {
        let caps = capabilities();
        assert_eq!(caps.features.len(), Feature::ALL.len());
        for feature in Feature::ALL {
            assert!(
                caps.features.contains_key(&feature),
                "{feature:?} has no support level"
            );
        }

        // Hardcoded, not derived: these are the members of `AgentFeature` in
        // `packages/agent-client/src/transport/AgentTransport.ts` that this app answers for, in
        // order. Renaming a variant must fail here rather than silently changing what the page is
        // told.
        let expected = [
            "session",
            "sessionDelete",
            "runners",
            "runnerSecrets",
            "runnerDiscovery",
            "runnerAsk",
            "workspaces",
            "settings",
            "folderPick",
            "attachments",
            "filePick",
            "instructions",
            "tools",
            "accounts",
        ];
        let value = serde_json::to_value(&caps).expect("serialise");
        let keys: Vec<String> = value["features"]
            .as_object()
            .expect("features object")
            .keys()
            .cloned()
            .collect();
        let mut sorted_expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        sorted_expected.sort();
        // `serde_json`'s object preserves insertion order, and a `BTreeMap` inserts in key
        // order, so the comparison is against the sorted list rather than the union's own order.
        assert_eq!(keys, sorted_expected);

        // `AgentFeatureSupport`: the three strings, exactly.
        for key in &expected {
            let support = value["features"][key].as_str().expect(key);
            assert!(
                matches!(support, "direct" | "native" | "unsupported"),
                "{key} serialised as {support}"
            );
        }
    }

    #[test]
    fn the_support_levels_are_the_command_maps_processing_column() {
        let caps = capabilities();
        let level = |f: Feature| *caps.features.get(&f).expect("entry");

        for direct in [
            Feature::Session,
            Feature::SessionDelete,
            Feature::Runners,
            Feature::RunnerDiscovery,
            Feature::RunnerAsk,
            Feature::Workspaces,
            Feature::Settings,
            Feature::Attachments,
            Feature::Instructions,
            Feature::Tools,
        ] {
            assert_eq!(level(direct), Support::Direct, "{direct:?}");
        }
        for native in [
            Feature::RunnerSecrets,
            Feature::FolderPick,
            Feature::FilePick,
            Feature::Accounts,
        ] {
            assert_eq!(level(native), Support::Native, "{native:?}");
        }
    }

    /// The one copy of the feature table the page's tests can read.
    ///
    /// Not regenerated silently: a run without `RELAY_REGEN_FIXTURES=1` **compares** and fails, which
    /// is what makes a capability change deliberate. The fixture lives under `protocol/` because the
    /// app is the source of the answer, and in a subdirectory because `fixtures/*.json` is reserved
    /// for envelope messages.
    #[test]
    fn the_feature_table_matches_the_fixture_the_browser_tests_read() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../protocol/fixtures/capabilities/capabilities.json");
        let caps = capabilities();
        // Only the features: `appVersion` is this crate's version and `protocolVersions` is checked
        // by the test below, and pinning either into a fixture would make every release edit it.
        let table = serde_json::to_value(&caps.features).expect("serialise the feature table");
        let want = format!(
            "{}\n",
            serde_json::to_string_pretty(&serde_json::json!({
                "comment": "Written by app/src-tauri/src/base/capabilities.rs and read by packages/agent-client/src/transport/LocalRelayTransport.test.ts. Regenerate with RELAY_REGEN_FIXTURES=1 cargo test capabilities (in app/src-tauri).",
                "features": table,
            }))
            .expect("pretty")
        );

        if std::env::var("RELAY_REGEN_FIXTURES").is_ok() {
            std::fs::write(&path, &want).expect("write the capabilities fixture");
            return;
        }

        let found = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!("{path:?} is missing ({e}) — run with RELAY_REGEN_FIXTURES=1")
        });
        assert_eq!(
            found, want,
            "the capability fixture is out of date — run with RELAY_REGEN_FIXTURES=1"
        );
    }

    #[test]
    fn the_declared_protocol_version_is_the_one_the_transport_speaks() {
        let caps = capabilities();
        assert_eq!(caps.protocol_versions, vec![crate::crypto::PROTOCOL_VERSION]);
        assert_eq!(
            caps.protocol_versions,
            crate::transport::local::PROTOCOL_VERSIONS.to_vec(),
            "the loopback transport advertises a different set"
        );
        assert_eq!(caps.app_version, env!("CARGO_PKG_VERSION"));
        assert!(!caps.app_version.is_empty());
    }
}
