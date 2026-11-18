//! What this build of the app can do, with a version on it (RLY-1-6).
//!
//! Design §3 requires a living table that records, for every command, whether it is available over
//! a transport (`직접`), needs a confirmation at this machine (`네이티브`), or is not offered at
//! all (`미지원`). That table is `docs/relay-command-map.md`, and this file is the machine-readable
//! summary of it: one entry per capability group, which is the granularity the browser actually
//! branches on.
//!
//! The names are not invented here. [`Feature`] serialises to exactly the eighteen strings of
//! `web/src/agent/transport/AgentTransport.ts`'s `AgentFeature` union, and [`Support`] to its
//! `AgentFeatureSupport` union, because the browser reads this JSON into those types. A rename on
//! either side has to happen on both, which is what the test at the bottom of this file enforces —
//! it hardcodes the strings rather than deriving them, so a rename here cannot quietly rewrite the
//! assertion along with the code.
//!
//! The browser has a **third** copy of this table — the relay device double its tests run against
//! (`web/src/agent/relay/deviceDouble.ts`) — and RLY-3-10 found it answering a different table from
//! this one, which is why `expect(supports('projects')).toBe('unsupported')` passed while the real
//! app said `direct` (defect D-2). So this file writes
//! `desktop/protocol/fixtures/capabilities/capabilities.json` and the web test reads it: the double is
//! checked against what the app actually answers rather than against what somebody typed twice. It
//! sits in a **subdirectory** for the reason `fixtures/devauth/` does — the contract tests over
//! `fixtures/` read every `*.json` directly beneath it as a `{ outer, inner }` message, and this is
//! not one. Regenerate with
//! `RELAY_REGEN_FIXTURES=1 cargo test -p simple-issue-tracker-relay capabilities` (in relay/ — the fixture is shared, regenerate it there).
//!
//! What this is **not**: a permission check. Answering `Direct` says the app implements the
//! capability, not that the asking browser may use it. Authorisation is the transport's business
//! (`transport::guard`, the enrolment, the per-deployment session), and a browser that is refused
//! there is refused whatever this says.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A capability group, spelled as `AgentFeature` spells it.
///
/// Ordered as the TS union is ordered, which is also the order `BTreeMap` will serialise them in
/// (derived `Ord` on an enum is declaration order), so the JSON reads like the table it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Feature {
    /// Conversations: start, prompt, interrupt, stop, resume, transcript (`## 대화 세션`).
    Session,
    /// Forgetting a conversation and its transcript (`remove_session`, RLY-3-11).
    ///
    /// A separate question from whether a conversation can be *held*, which is why the browser union
    /// has always had a separate key for it: the screen draws a delete button or it does not, and a
    /// button that throws is worse than one that is not there. `direct` since RLY-3-11 added
    /// `conversation.remove`; before that this app answered for no such key at all, which read as
    /// `unsupported` on the other side and was the truth at the time.
    SessionDelete,
    /// Listing, probing and testing runners (`## 러너`).
    Runners,
    /// A runner's environment variables and stored secrets. Design §2.1: 러너 비밀 값은 어느
    /// 서버에도 보내지 않는다 — so the value never leaves this machine and the approval is a
    /// dialog here, never a page elsewhere.
    RunnerSecrets,
    /// Looking for the agent CLIs and local model servers installed on the target computer
    /// (`runners.probe`, RLY-3-1). Separate from [`Feature::Runners`] because RLY-2-10 asked for
    /// it separately and because the two answer different questions: one is "may I choose a
    /// runner", the other is "may I ask what is installed over there".
    ///
    /// **`direct`, not `native`** — deliberately, and the reason is in the shape of the answer.
    /// Probing consents to nothing and writes nothing; it reads this machine. What would make it
    /// a leak is the binary path, and `runners::masked_candidates` drops it, so what crosses is
    /// "a `claude` exists and reports 1.2.3" — which is exactly what a settings page needs in
    /// order to offer it.
    RunnerDiscovery,
    /// Asking a runner one question and getting its answer back (`runners.ask`, RLY-5-106).
    ///
    /// Its own key because a target can hold conversations without answering this — an older app,
    /// or a road where a control command's result has nowhere to come back to.
    RunnerAsk,
    /// Project folder mappings (`## 프로젝트`).
    Projects,
    /// App-wide session defaults: idle timeout, MCP connection, the default runner
    /// (`settings.get`/`settings.put`, RLY-3-1). They used to be part of the `projects` bundle on
    /// the browser side, which made a target with no project mapping look as though it had no
    /// settings either. They are app-wide (D8) and the mappings are per server, so they are two
    /// answers, not one.
    Settings,
    /// Choosing a folder. An OS picker is the only thing that can grant a path, and design §8
    /// forbids satisfying it remotely.
    FolderPick,
    /// Git status and diffs of an approved workspace (`## Git 조회`).
    Git,
    /// The commit graph and worktree list of a workspace (`workspace.git-log`, IST-33).
    ///
    /// Its own key because an older app answers `git` without knowing this command, and refuses
    /// the frame with an opaque 403 — the browser has to know before it draws the button.
    GitGraph,
    /// The whole `## 작업` group: dispatch, list, get, log, cancel, plus the three guarded
    /// operations that ride with them — `workspace.run-task`, `workspace.create-branch` and
    /// `workspace.propose-file-change` (RLY-3-4).
    ///
    /// `direct` is truthful as of RLY-3-4: every one of those has a command and an arm. Applying a
    /// proposal is not among them and is not claimed by this flag — there is no apply command in
    /// v1 at all, so a browser cannot be told it has one.
    Jobs,
    /// Reading and writing issue attachments (`## 첨부`).
    Attachments,
    /// Choosing a file. Same reason as [`Feature::FolderPick`].
    FilePick,
    /// Prompt templates (`## 템플릿`).
    Templates,
    /// Holding a quick chat — the palette conversation (RLY-3-6).
    ///
    /// `direct` on the relay because the loop runs *in the app*: the model calls, the tracker tool
    /// calls and the proposals are all this machine's, and the browser drives them over the
    /// transport (`conversation.prompt`, `quick.approve`, `quick.start-issue-work`). A separate
    /// flag from [`Feature::Session`] because the two are different questions — one is "may I hold
    /// a conversation with a CLI", the other is "is there a quick chat here at all", and the
    /// server-model target answers yes to the second and no to the first.
    QuickChat,
    /// Personal trigger jobs this computer runs (`## 개인 트리거`).
    Triggers,
    /// The site widget's "open the agent here" entry point (`## 위젯`).
    Widget,
}

impl Feature {
    /// Every variant, in declaration order. The one place the list exists — [`capabilities`] and
    /// the test both read it, so a new variant cannot be forgotten by only one of them.
    pub const ALL: [Feature; 18] = [
        Feature::Session,
        Feature::SessionDelete,
        Feature::Runners,
        Feature::RunnerSecrets,
        Feature::RunnerDiscovery,
        Feature::RunnerAsk,
        Feature::Projects,
        Feature::Settings,
        Feature::FolderPick,
        Feature::Git,
        Feature::GitGraph,
        Feature::Jobs,
        Feature::Attachments,
        Feature::FilePick,
        Feature::Templates,
        Feature::QuickChat,
        Feature::Triggers,
        Feature::Widget,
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
    /// Relay protocol versions this build speaks. `0` — the legacy Tauri IPC of `desktop/` — is
    /// deliberately absent: this app has no such path.
    pub protocol_versions: Vec<u8>,
    /// This app's own version, so a browser can tell two relays of the same user apart and a bug
    /// report names a build.
    pub app_version: String,
    pub features: BTreeMap<Feature, Support>,
}

/// What this build answers today.
///
/// Every value is the `처리` column of `docs/relay-command-map.md` for that group, and the two are
/// checked against each other by RLY-3-10.
///
/// [`Feature::Widget`] is the one `unsupported` entry, and it is **not** a ticket that has not
/// landed. RLY-3-9 finished by deciding the relay gets no widget bridge at all: a third-party page
/// fills a draft through the `sitk://draft` deep link and the user sends it from the tracker's
/// own screen, so there is nothing for a capability to switch on (`docs/relay-command-map.md`, 위젯).
/// `unsupported` is the final answer rather than a placeholder — corrected here as defect D-4 of the
/// RLY-3-10 verification, which found this comment still promising a flip.
///
/// [`Feature::RunnerSecrets`] stays `native` even though RLY-3-1 routed `runners.add`/`update`:
/// the command can be *started* from a browser, and it finishes at a dialog on this computer —
/// which is exactly what `native` means (design §3). The browser is told to expect that.
///
/// They are listed rather than omitted on purpose. A missing key and an unsupported one look the
/// same to a browser that only checks for `direct`, but they are different facts, and design §3
/// asks for the second one to be shown ("미지원") rather than guessed at.
pub fn capabilities() -> Capabilities {
    let mut features = BTreeMap::new();
    for feature in Feature::ALL {
        let support = match feature {
            Feature::Session
            // RLY-3-11 — `conversation.remove` exists now, and the whole point of the split key is
            // that this can move without `session` moving.
            | Feature::SessionDelete
            | Feature::Runners
            | Feature::Projects
            // RLY-3-3. The six `workspace.git-*` reads take a `wks_` id and never a path, and
            // their answers are masked (`runtime::gitroutes`), so nothing about them needs a
            // dialog on this computer — which is what keeps this `direct` rather than `native`.
            | Feature::Git
            // IST-33. A read like the others in `runtime::gitroutes`, by `wks_` id only.
            | Feature::GitGraph
            | Feature::Jobs
            | Feature::Attachments
            // RLY-3-6. The coordinator is `runtime::quickchat`; nothing about a quick chat needs
            // a dialog on this computer, because every write it proposes is applied on the server
            // and the decision arrives as a signed command.
            | Feature::QuickChat
            | Feature::Templates => Support::Direct,
            // RLY-3-1. Discovery reads the target machine and the answer is masked
            // (`runners::masked_candidates` carries no binary path), so it is driven from the
            // browser like any other read. Settings are one app-wide file this app owns outright.
            Feature::RunnerDiscovery | Feature::Settings => Support::Direct,
            // RLY-5-106. The runner is one the user registered here, and what it is asked for is
            // text; nothing about it needs a dialog on this computer.
            Feature::RunnerAsk => Support::Direct,
            // The three that end at this machine: a secret that must not travel, and two pickers
            // only the OS can put up.
            Feature::RunnerSecrets | Feature::FolderPick | Feature::FilePick => Support::Native,
            // RLY-3-7 / IST-23. `direct` is about what the browser may *read* — the running and
            // skipped jobs (`trigger.list`). Jobs are claimed without a pre-approval step.
            Feature::Triggers => Support::Direct,
            Feature::Widget => Support::Unsupported,
        };
        features.insert(feature, support);
    }

    Capabilities {
        protocol_versions: vec![crate::crypto::PROTOCOL_VERSION],
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        features,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // `web/src/agent/transport/AgentTransport.ts` that this app answers for, in order.
        // Renaming a variant must fail here rather than silently changing what the browser is
        // told. `sessionDelete` joined the list in RLY-3-11, when `conversation.remove` gave it
        // something to be true about; before that this app answered for no such key, which the
        // browser read as `unsupported` — the true answer at the time.
        let expected = [
            "session",
            "sessionDelete",
            "runners",
            "runnerSecrets",
            "runnerDiscovery",
            "runnerAsk",
            "projects",
            "settings",
            "folderPick",
            "git",
            "gitGraph",
            "jobs",
            "attachments",
            "filePick",
            "templates",
            "quickChat",
            "triggers",
            "widget",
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
            Feature::Triggers,
            Feature::Git,
            Feature::GitGraph,
            Feature::Session,
            Feature::SessionDelete,
            Feature::Runners,
            Feature::RunnerDiscovery,
            Feature::Projects,
            Feature::Settings,
            Feature::Jobs,
            Feature::Attachments,
            Feature::Templates,
            Feature::QuickChat,
        ] {
            assert_eq!(level(direct), Support::Direct, "{direct:?}");
        }
        for native in [
            Feature::RunnerSecrets,
            Feature::FolderPick,
            Feature::FilePick,
        ] {
            assert_eq!(level(native), Support::Native, "{native:?}");
        }
        // Nothing flips this one. RLY-3-9 decided against a widget bridge on the relay, so
        // "미지원" is the settled answer and not a waiting room (D-4).
        for unsupported in [Feature::Widget] {
            assert_eq!(level(unsupported), Support::Unsupported, "{unsupported:?}");
        }
    }

    /// The one copy of the feature table the browser's tests can read (RLY-3-11, D-2).
    ///
    /// `web/src/agent/relay/deviceDouble.ts` used to answer a hand-written table, and RLY-3-10 found
    /// it disagreeing with this file on six keys — which is how `projects: direct` shipped with three
    /// web implementations that threw `unsupported`, with a passing test asserting the opposite. The
    /// fixture is written here and asserted in `LocalRelayTransport.test.ts`, so the two tables can
    /// no longer drift without a test failing on one side or the other.
    ///
    /// Not regenerated silently: a run without `RELAY_REGEN_FIXTURES=1` **compares** and fails, which
    /// is what makes a capability change deliberate. The fixture lives under `desktop/protocol/` rather
    /// than under `web/` because the app is the source of the answer, and in a subdirectory because
    /// `fixtures/*.json` is reserved for envelope messages (`fixtures/devauth/README.md`).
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
                "comment": "Written by desktop/src-tauri/src/capabilities.rs and read by web/src/agent/transport/LocalRelayTransport.test.ts. Regenerate with RELAY_REGEN_FIXTURES=1 cargo test -p simple-issue-tracker-relay capabilities.",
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
