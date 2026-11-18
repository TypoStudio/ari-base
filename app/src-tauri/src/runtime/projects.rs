// Ported from desktop/src-tauri/src/projects.rs @ 1b877a8
//
// Project mappings — local source path, default runner/model, and extraPrompt per project prefix.
// Stored at `<data>/deployments/<id>/projects.json`. No server sync (depends on local machine
// environment).
//
// Two changes, both forced:
//
//  - **D8 (inventory §4).** The desktop identified a mapping by `(org_id, prefix)` and its own
//    comment already knew half the problem — two organizations can each have a `DEV` project. One
//    server further out, two *servers* can each issue the same `org_id`, because an organization
//    id is a value a server makes up and servers do not coordinate. So the key is
//    `(deployment_id, org_id, prefix)`, the file is per server, and `deployment_id` is required
//    rather than `Option`: this is a new app, so there is no pre-D8 row to migrate.
//    `source_path` stays a plain local path and is deliberately *not* scoped — see
//    [`super::sandbox`], which unions every server's roots for exactly that reason.
//  - **The native picker moved in.** `commands::pick_folder` used to open the `rfd` dialog and
//    call `picked::remember`; there is no `commands.rs` here, so [`register_source_folder`] does
//    both through `ctx.ui()`. A picker that cannot be shown is reported as
//    [`ProjectsError::NeedsTargetComputer`] rather than as a cancellation — inventory §2(d),
//    "원격 브라우저에는 `대상 컴퓨터에서 폴더 선택 필요`", and design §3's 조용히 실패시키지 않는다.

use serde::{Deserialize, Serialize};
use std::path::Path;

use super::context::{DeploymentFile, RuntimeContext};
use super::picked;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMapping {
    /// The deployment server this mapping belongs to (D8).
    ///
    /// Required, unlike `org_id`. An org id is a value the *server* issues, so two servers can
    /// hand out the same one; without this, server B's `org-1/DEV` would overwrite server A's.
    pub deployment_id: String,
    pub prefix: String,
    /// Organization the prefix belongs to, recorded when the mapping is saved.
    ///
    /// A prefix alone is ambiguous: two organizations can each have a DEV project, and the
    /// settings screen lists mappings from every org this machine has ever used, so without
    /// this there is no way to tell which one a row refers to. Still optional because a server
    /// may have no organization layer at all.
    #[serde(default)]
    pub org_id: Option<String>,
    /// Kept alongside the id so the label survives switching away from that org, where the
    /// name could no longer be looked up.
    #[serde(default)]
    pub org_name: Option<String>,
    pub source_path: String,
    #[serde(default)]
    pub default_runner_id: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub extra_prompt: Option<String>,
    /// See [`super::workspaces::Workspace::default_effort`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

/// Why a mapping could not be written.
#[derive(Debug)]
pub enum ProjectsError {
    /// Plain rejection with a reason the caller can show as-is.
    Rejected(String),
    /// No folder picker could be put up on this machine — a tray app with nobody at the screen,
    /// a locked session, a remote request. **Not** a denial: design §8 forbids satisfying this
    /// remotely, so the answer is "go and do it on the target computer", and the caller must be
    /// able to say which of the two happened.
    NeedsTargetComputer,
}

impl ProjectsError {
    pub fn message(&self) -> String {
        match self {
            ProjectsError::Rejected(m) => m.clone(),
            ProjectsError::NeedsTargetComputer => {
                "대상 컴퓨터에서 폴더를 선택해야 합니다. 릴레이 앱이 실행 중인 컴퓨터에서 폴더 선택 창을 확인하세요."
                    .to_string()
            }
        }
    }
}

impl std::fmt::Display for ProjectsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for ProjectsError {}

impl From<String> for ProjectsError {
    fn from(m: String) -> Self {
        ProjectsError::Rejected(m)
    }
}

impl From<ProjectsError> for String {
    fn from(e: ProjectsError) -> String {
        e.message()
    }
}

#[derive(Serialize, Deserialize, Default)]
struct ProjectsFile {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub mappings: Vec<ProjectMapping>,
}

/// One server's mappings.
pub async fn load(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<Vec<ProjectMapping>, String> {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Projects);
    if !path.exists() {
        return Ok(vec![]);
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("read {path:?}: {e}"))?;
    let file: ProjectsFile =
        serde_json::from_str(&text).map_err(|e| format!("parse {path:?}: {e}"))?;
    // A row filed under another server cannot appear in this server's file, but the field is
    // rewritten on load anyway so a hand-edited file cannot smuggle one in.
    Ok(file
        .mappings
        .into_iter()
        .filter(|m| m.deployment_id == deployment_id)
        .collect())
}

/// Every server's mappings, which is what a machine-wide question needs.
///
/// The one caller is `sandbox::ensure_allowed_cwd` (inventory §4): a folder the user registered is
/// a folder on this disk, and filtering it by server would mean the same checkout is allowed from
/// one server's conversation and refused from another's.
pub async fn load_all(ctx: &dyn RuntimeContext) -> Vec<ProjectMapping> {
    let mut out = Vec::new();
    for id in deployment_ids(ctx) {
        out.extend(load(ctx, &id).await.unwrap_or_default());
    }
    out
}

/// Every server this app knows about, from the `deployments` table (RLY-1-2).
fn deployment_ids(ctx: &dyn RuntimeContext) -> Vec<String> {
    let Ok(storage) = ctx.storage() else {
        return Vec::new();
    };
    let Ok(mut stmt) = storage
        .conn()
        .prepare("SELECT deployment_id FROM deployments")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

pub async fn save(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    mappings: &[ProjectMapping],
) -> Result<(), String> {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Projects);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create {parent:?}: {e}"))?;
    }
    let file = ProjectsFile {
        schema_version: 1,
        mappings: mappings.to_vec(),
    };
    let text =
        serde_json::to_string_pretty(&file).map_err(|e| format!("serialize projects: {e}"))?;
    write_atomic(&path, text.as_bytes()).await
}

/// Which row `upsert` would replace. Same match as `upsert` uses, so the caller checking whether
/// the source path changed is asking about the row that is actually about to be overwritten.
///
/// The deployment is already settled by the file the list came out of; what is left to compare is
/// the org and the prefix. The desktop's "a row with no org matches on prefix alone" fallback is
/// gone with the legacy rows it existed for — it is a widening rule, and keeping it would let a
/// mapping saved without an org be silently overwritten by one from a different org.
fn position_of(list: &[ProjectMapping], prefix: &str, org_id: Option<&str>) -> Option<usize> {
    list.iter()
        .position(|m| m.prefix == prefix && m.org_id.as_deref() == org_id)
}

/// The mapping of `prefix` in `org_id`, by the same match as [`position_of`]. A prefix alone is
/// ambiguous: two organizations can each have a `DEV` project, with different checkouts.
pub fn find<'a>(
    list: &'a [ProjectMapping],
    prefix: &str,
    org_id: Option<&str>,
) -> Option<&'a ProjectMapping> {
    position_of(list, prefix, org_id).map(|i| &list[i])
}

/// The source path currently stored for this mapping, if it has one.
///
/// Used to tell an edit that keeps the folder from one that moves it: only a move needs a fresh
/// trip through the native picker (see [`picked`]).
pub async fn source_path_of(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    prefix: &str,
    org_id: Option<&str>,
) -> Option<String> {
    let list = load(ctx, deployment_id).await.ok()?;
    position_of(&list, prefix, org_id).map(|i| list[i].source_path.clone())
}

pub async fn upsert(
    ctx: &dyn RuntimeContext,
    mapping: ProjectMapping,
) -> Result<ProjectMapping, String> {
    if mapping.deployment_id.trim().is_empty() {
        return Err("deployment_id는 필수입니다".to_string());
    }
    if mapping.prefix.trim().is_empty() {
        return Err("prefix는 필수입니다".to_string());
    }
    if mapping.source_path.trim().is_empty() {
        return Err("source_path는 필수입니다".to_string());
    }
    let deployment_id = mapping.deployment_id.clone();
    let mut list = load(ctx, &deployment_id).await?;
    // Matched on (org, prefix) within this server's file, so the same prefix in two
    // organizations — or on two servers — stays separate mappings.
    let existing = position_of(&list, &mapping.prefix, mapping.org_id.as_deref());
    match existing {
        Some(idx) => list[idx] = mapping.clone(),
        None => list.push(mapping.clone()),
    }
    save(ctx, &deployment_id, &list).await?;
    Ok(mapping)
}

/// Registers or moves a mapping's source folder, through the native picker.
///
/// The whole point of the picker is that the path cannot come from the requester: the trust model
/// (§"접근할 경로") says a project source is only ever a directory the folder-selection dialog on
/// this machine returned. So the argument list has no path in it — the dialog supplies one, or
/// there is no registration.
///
/// An unchanged folder is still allowed without a fresh pick (`accept_root`'s `previous`), which
/// is what keeps editing a mapping's runner or model from re-prompting.
pub async fn register_source_folder(
    ctx: &dyn RuntimeContext,
    mapping: ProjectMapping,
) -> Result<ProjectMapping, ProjectsError> {
    let previous = source_path_of(
        ctx,
        &mapping.deployment_id,
        &mapping.prefix,
        mapping.org_id.as_deref(),
    )
    .await;

    let title = format!("{} 프로젝트의 로컬 소스 폴더 선택", mapping.prefix);
    // `None` covers both "the user cancelled" and "no dialog could be put up". They are reported
    // the same way on purpose: a remote caller must not be able to tell a refusal from an absent
    // user, and either way the answer is that the choice has to be made at the machine.
    let Some(chosen) = ctx.ui().pick_folder(&title) else {
        return Err(ProjectsError::NeedsTargetComputer);
    };
    let chosen = chosen.to_string_lossy().into_owned();
    picked::remember(&chosen);

    // Unchanged from the picker's own answer, and still subject to every rule in `picked`:
    // too-broad roots are refused even though the user selected them.
    let resolved = picked::accept_root(&chosen, previous.as_deref()).map_err(ProjectsError::Rejected)?;

    let stored = ProjectMapping {
        source_path: resolved.display().to_string(),
        ..mapping
    };
    upsert(ctx, stored).await.map_err(ProjectsError::Rejected)
}

/// Removes one mapping. `org_id` distinguishes rows that share a prefix across organizations.
pub async fn remove(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    prefix: &str,
    org_id: Option<&str>,
) -> Result<(), String> {
    let mut list = load(ctx, deployment_id).await?;
    let before = list.len();
    list.retain(|m| !(m.prefix == prefix && m.org_id.as_deref() == org_id));
    if list.len() == before {
        return Err(format!("mapping not found: {prefix}"));
    }
    save(ctx, deployment_id, &list).await
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, bytes)
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    fn mapping(deployment: &str, org: Option<&str>, prefix: &str, path: &str) -> ProjectMapping {
        ProjectMapping {
            deployment_id: deployment.into(),
            prefix: prefix.into(),
            org_id: org.map(str::to_string),
            org_name: None,
            source_path: path.into(),
            default_runner_id: None,
            default_model: None,
            extra_prompt: None,
            default_effort: None,
        }
    }

    fn ctx_with_servers() -> InMemoryRuntimeContext {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        ctx
    }

    /// The D8 case the inventory names: an org id is issued by a server, so two servers can both
    /// have `org-1/DEV` and they are two different projects pointing at two different checkouts.
    #[tokio::test]
    async fn the_same_org_and_prefix_under_two_servers_are_two_mappings() {
        let ctx = ctx_with_servers();
        upsert(&ctx, mapping(A, Some("org-1"), "DEV", "/work/a-dev"))
            .await
            .expect("A");
        upsert(&ctx, mapping(B, Some("org-1"), "DEV", "/work/b-dev"))
            .await
            .expect("B");

        let a = load(&ctx, A).await.expect("load A");
        let b = load(&ctx, B).await.expect("load B");
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_eq!(a[0].source_path, "/work/a-dev");
        assert_eq!(b[0].source_path, "/work/b-dev", "A must not have overwritten B");

        // Both are visible to the machine-wide question, which is what `sandbox` asks.
        let all = load_all(&ctx).await;
        assert_eq!(all.len(), 2);

        // And removing one leaves the other.
        remove(&ctx, A, "DEV", Some("org-1")).await.expect("remove");
        assert!(load(&ctx, A).await.expect("load A").is_empty());
        assert_eq!(load(&ctx, B).await.expect("load B").len(), 1);
    }

    /// Within one server, the org still separates two projects that share a prefix — the check
    /// the desktop comment described.
    #[tokio::test]
    async fn two_orgs_on_one_server_keep_their_own_prefix() {
        let ctx = ctx_with_servers();
        upsert(&ctx, mapping(A, Some("org-1"), "DEV", "/work/one"))
            .await
            .expect("one");
        upsert(&ctx, mapping(A, Some("org-2"), "DEV", "/work/two"))
            .await
            .expect("two");
        assert_eq!(load(&ctx, A).await.expect("load").len(), 2);

        // Re-saving the same (org, prefix) replaces rather than duplicates.
        upsert(&ctx, mapping(A, Some("org-1"), "DEV", "/work/one-moved"))
            .await
            .expect("replace");
        let rows = load(&ctx, A).await.expect("load");
        assert_eq!(rows.len(), 2);
        assert_eq!(
            source_path_of(&ctx, A, "DEV", Some("org-1")).await.as_deref(),
            Some("/work/one-moved")
        );
        assert_eq!(
            source_path_of(&ctx, A, "DEV", Some("org-2")).await.as_deref(),
            Some("/work/two")
        );
    }

    /// Nobody at the machine to answer the picker: the caller is told the choice has to be made
    /// on the target computer, and nothing is written.
    #[tokio::test]
    async fn an_unavailable_picker_registers_nothing_and_says_where_to_go() {
        let ctx = ctx_with_servers();
        // No folder queued — which is what `ScriptedNativeUi` does when there is no dialog to
        // put up, the same answer `NativeDecision::Unavailable` carries for a confirmation.
        let err = register_source_folder(&ctx, mapping(A, Some("org-1"), "DEV", ""))
            .await
            .expect_err("must not register");
        assert!(matches!(err, ProjectsError::NeedsTargetComputer), "{err:?}");
        assert!(err.message().contains("대상 컴퓨터"), "{}", err.message());
        assert!(load(&ctx, A).await.expect("load").is_empty());
        assert!(!ctx.deployment_file(A, DeploymentFile::Projects).exists());
    }

    /// The picker's answer still goes through `picked::accept_root`, so a user who is talked into
    /// selecting their home directory does not get a mapping out of it.
    #[tokio::test]
    async fn a_picked_folder_is_stored_canonically_and_a_too_broad_one_is_still_refused() {
        let ctx = ctx_with_servers();
        // A private directory rather than a fixed name under `temp_dir()`: two test binaries run
        // at once and would otherwise share it.
        let tmp = tempfile::tempdir().expect("temp dir");
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(&dir).expect("temp project dir");
        ctx.ui_script().push_folder(Some(dir.clone()));

        let saved = register_source_folder(&ctx, mapping(A, Some("org-1"), "DEV", ""))
            .await
            .expect("register");
        assert_eq!(
            saved.source_path,
            std::fs::canonicalize(&dir).unwrap().display().to_string(),
            "the canonical path is what gets stored"
        );

        #[allow(deprecated)]
        if let Some(home) = std::env::home_dir() {
            ctx.ui_script().push_folder(Some(home));
            let err = register_source_folder(&ctx, mapping(A, Some("org-2"), "OPS", ""))
                .await
                .expect_err("home is too broad");
            assert!(err.message().contains("너무 넓은"), "{}", err.message());
        }
    }
}
