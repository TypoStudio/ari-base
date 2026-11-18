//! The workspace registry (RLY-3-2) — the `wks_` id a browser names instead of a path.
//!
//! Design §5: **"브라우저에 절대 경로를 보내지 않는다."** Every command that works on a checkout
//! (`workspace.git-status`, `workspace.git-diff`, `job.dispatch`, `conversation.start`) carries a
//! `workspaceId`, and this module is the only thing that can turn one back into a directory. The
//! path never travels in either direction: it does not come in on the wire, so a page cannot point
//! the app at `/etc`, and it does not go out, so a page cannot learn the shape of this disk.
//!
//! ## Where a workspace comes from
//!
//! From [`super::projects`], which is the desktop port's `projects.json` — the user's own list of
//! "these trees may be touched", keyed `(deployment, org, prefix)` since D8. On the first
//! [`load_all`] every mapping that has no `wks_` id yet is given one, idempotently, and from then
//! on the table is what answers. Mappings made later (the settings window, [`ensure`]) are picked
//! up by the same pass.
//!
//! **`projects.json` stays** rather than being folded into the table, and the reason is the size of
//! the change rather than a preference: [`super::sandbox::ensure_allowed_cwd`] reads
//! `projects::load_all` to build the *union of every server's roots*, and
//! `projects::register_source_folder` is the ported native-picker path. Those two, their ten tests
//! and the settings surface RLY-3-1 is writing all speak the file. Making the table authoritative
//! would mean rewriting the trust root of the sandbox; keeping it means a write-through of one
//! field. So the table owns the **identity** (`wks_` ↔ `(org, prefix)`), and every write here also
//! writes the file, which keeps the sandbox's union honest about roots registered through the
//! protocol.
//!
//! ## What is refused, and how
//!
//! [`resolve`] answers [`WorkspaceError::NotFound`] for an id that belongs to another deployment,
//! exactly as it does for an id that never existed. D8: "다른 서버의 개체 ID 를 넣으면 존재하지
//! 않는 것으로 답한다" — an error that said "that is server B's" would confirm the id names
//! something, which is the probe the rule exists to prevent.
//!
//! A workspace with no folder chosen yet, and a folder picker that could not be put up, are both
//! `native_confirm_required`: the answer in either case is that somebody has to choose the folder
//! **at the target computer** (design §8), and the browser shows 대상 컴퓨터에서 폴더 선택 필요.

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use super::context::{RuntimeContext, RuntimeError};
use super::projects::{self, ProjectMapping, ProjectsError};

/// The table name, as used for the blob AAD. Must match the schema (storage v4).
const WORKSPACES_TABLE: &str = "workspaces";

/// `workspaceId`'s prefix (§1).
const WORKSPACE_ID_PREFIX: &str = "wks_";

/// One registered checkout.
///
/// Deliberately **not** `Serialize`. The browser's view is [`Workspace::to_json`], which has no
/// `root` in it; a derived `Serialize` would put the path one `#[derive]` away from the wire, and
/// the test at the bottom of this file would be the only thing standing between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub workspace_id: String,
    /// The server this workspace belongs to (D8). Never compared by id alone.
    pub deployment_id: String,
    /// The organization the prefix belongs to. `None` for a server with no organization layer.
    pub org_id: Option<String>,
    pub project_prefix: String,
    /// The checkout on this disk, once the user has chosen one in the native picker.
    ///
    /// Private, and read through [`Workspace::root`]: nothing outside this module and
    /// [`super::sandbox::root_for`] has a reason to hold it.
    root: Option<PathBuf>,
    pub default_runner_id: Option<String>,
    pub default_model: Option<String>,
    pub extra_prompt: Option<String>,
    /// Thinking effort a conversation started here begins at (IST-111). Wins over the runner's.
    pub default_effort: Option<String>,
    pub registered_at: String,
}

impl Workspace {
    /// The checkout, if one has been registered at this machine.
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn has_root(&self) -> bool {
        self.root.is_some()
    }

    /// One entry of `workspace.list` (§3.2), for a browser that is **not** on this computer.
    ///
    /// No `root` and no `extraPrompt`: the first is the remote absolute path design §5 withholds,
    /// the second is a prompt body the picker has no use for.
    pub fn to_json(&self) -> serde_json::Value {
        self.to_json_for(false)
    }

    /// The same entry, with the checkout included when the asker is on this computer (RLY-5-55).
    ///
    /// §5's words are 원격 절대 경로 — a *remote* absolute path. A page served to this machine's own
    /// browser is not remote: it is the screen the user chose the folder on, and showing them what
    /// they picked is not a disclosure. §7.1 already counts 작업 경로 정보 as sealed content, so the
    /// relay server never sees it on either road.
    pub fn to_json_for(&self, local: bool) -> serde_json::Value {
        let mut row = serde_json::json!({
            "workspaceId": self.workspace_id,
            // v2 (README §8): the page's own key. It rides in `project_prefix` until the schema
            // restart gives it a column.
            "key": self.project_prefix,
            "defaultRunnerId": self.default_runner_id,
            "defaultModel": self.default_model,
            "defaultEffort": self.default_effort,
            "hasRoot": self.has_root(),
            "registeredAt": self.registered_at,
        });
        if local {
            if let (Some(object), Some(root)) = (row.as_object_mut(), self.root()) {
                object.insert("root".into(), serde_json::json!(root.display().to_string()));
            }
        }
        row
    }
}

/// Why a workspace operation did not happen.
#[derive(Debug)]
pub enum WorkspaceError {
    /// No such workspace **on this server**. Also the answer for another server's id — see the
    /// module note on why the two are not told apart.
    NotFound,
    /// The workspace exists but no folder has been chosen for it at this machine yet, or the
    /// picker could not be shown. Both mean the same thing to a browser: go to the computer.
    NeedsTargetComputer,
    /// A plain refusal with a reason the caller can show as-is — a root the picker did not return,
    /// a root too broad to register, a path that no longer resolves.
    Rejected(String),
    Storage(RuntimeError),
}

impl WorkspaceError {
    /// The `command.rejected.code` this error travels as (§3.4, README §8).
    pub fn code(&self) -> &'static str {
        match self {
            WorkspaceError::NotFound => "workspace_not_found",
            WorkspaceError::NeedsTargetComputer => "native_confirm_required",
            WorkspaceError::Rejected(_) => super::protocol::reject::RUNTIME,
            WorkspaceError::Storage(_) => super::protocol::reject::STORAGE_UNAVAILABLE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            WorkspaceError::NotFound => "워크스페이스를 찾을 수 없습니다.".to_string(),
            WorkspaceError::NeedsTargetComputer => {
                "대상 컴퓨터에서 폴더를 선택해야 합니다. 릴레이 앱이 실행 중인 컴퓨터에서 폴더 선택 창을 확인하세요."
                    .to_string()
            }
            WorkspaceError::Rejected(m) => m.clone(),
            WorkspaceError::Storage(e) => e.to_string(),
        }
    }
}

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for WorkspaceError {}

impl From<RuntimeError> for WorkspaceError {
    fn from(e: RuntimeError) -> Self {
        WorkspaceError::Storage(e)
    }
}

impl From<crate::storage::StorageError> for WorkspaceError {
    fn from(e: crate::storage::StorageError) -> Self {
        WorkspaceError::Storage(RuntimeError::Storage(e))
    }
}

impl From<ProjectsError> for WorkspaceError {
    fn from(e: ProjectsError) -> Self {
        match e {
            ProjectsError::NeedsTargetComputer => WorkspaceError::NeedsTargetComputer,
            ProjectsError::Rejected(m) => WorkspaceError::Rejected(m),
        }
    }
}

/// The three settings a workspace carries for the conversations started in it.
///
/// `None` means "leave it alone" rather than "clear it": `workspace.set-defaults` names only the
/// fields it is changing, and a browser that sent two of the three must not silently wipe the
/// third.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Defaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_runner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_prompt: Option<String>,
    /// See [`Workspace::default_effort`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// Every workspace of one server, after taking in any project mapping that has no id yet.
///
/// Idempotent: a mapping already in the table keeps the id it was given, so the list a browser
/// holds stays valid across restarts and across calls.
pub async fn load_all(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<Vec<Workspace>, WorkspaceError> {
    import_mappings(ctx, deployment_id).await?;
    rows(ctx, deployment_id)
}

/// One workspace, by the id the browser holds.
///
/// The `(deployment_id, workspace_id)` pair is the key, never the id alone (D8).
pub fn resolve(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
) -> Result<Workspace, WorkspaceError> {
    let storage = ctx.storage()?;
    let row = storage
        .conn()
        .query_row(
            "SELECT workspace_id, org_id, project_prefix, root_blob, meta_json, registered_at
               FROM workspaces
              WHERE deployment_id = ?1 AND workspace_id = ?2",
            rusqlite::params![deployment_id, workspace_id],
            |row| read_row(deployment_id, row),
        )
        .optional()
        .map_err(|e| sql("read workspace", e))?;
    let Some((workspace, root_blob)) = row else {
        return Err(WorkspaceError::NotFound);
    };
    Ok(with_root(&storage, deployment_id, workspace, root_blob))
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// The workspace for `(org, prefix)` on this server, creating a rootless one if there is none.
///
/// The entry point for a caller that has a project rather than an id: the settings surface
/// (RLY-3-1) mapping a project the user has not chosen a folder for yet, and the tests. A
/// workspace with no root is a legitimate state — it is what `workspace.register-root` exists to
/// finish — and it is the only state a browser can bring about, since it cannot supply a path.
pub async fn ensure(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    org_id: Option<&str>,
    project_prefix: &str,
) -> Result<Workspace, WorkspaceError> {
    if project_prefix.trim().is_empty() {
        return Err(WorkspaceError::Rejected("prefix는 필수입니다".to_string()));
    }
    import_mappings(ctx, deployment_id).await?;
    if let Some(existing) = find(ctx, deployment_id, org_id, project_prefix)? {
        return Ok(existing);
    }
    insert(ctx, deployment_id, org_id, project_prefix, None, &Defaults::default())?;
    find(ctx, deployment_id, org_id, project_prefix)?.ok_or(WorkspaceError::NotFound)
}

/// Changes the runner, model or extra prompt a workspace starts conversations with.
///
/// Three states per field, not two (RLY-5-56):
///
///   - **absent** (`None`) — leave whatever is stored. What a caller sending a partial update means.
///   - **a value** — store it.
///   - **the empty string** — *clear* it, back to "the app decides".
///
/// The last one is why this is not a plain `.or(current)`. Without it there was no way to say
/// "none": the browser's 기본 runner… option produced an absent field, absent merged to the old
/// value, and a runner once chosen could be swapped but never taken off — which read as 저장이
/// 안 됨.
pub async fn set_defaults(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
    defaults: &Defaults,
) -> Result<Workspace, WorkspaceError> {
    let current = resolve(ctx, deployment_id, workspace_id)?;

    let merged = Defaults {
        default_runner_id: merge_field(&defaults.default_runner_id, &current.default_runner_id),
        default_model: merge_field(&defaults.default_model, &current.default_model),
        extra_prompt: merge_field(&defaults.extra_prompt, &current.extra_prompt),
        default_effort: merge_field(&defaults.default_effort, &current.default_effort),
    };
    write_meta(ctx, deployment_id, workspace_id, &merged)?;
    mirror_to_projects(ctx, &current, current.root(), &merged).await?;
    resolve(ctx, deployment_id, workspace_id)
}

/// One field of [`set_defaults`]: absent keeps, empty clears, anything else replaces.
fn merge_field(incoming: &Option<String>, current: &Option<String>) -> Option<String> {
    match incoming {
        None => current.clone(),
        Some(value) if value.trim().is_empty() => None,
        Some(value) => Some(value.clone()),
    }
}

/// Registers (or moves) the checkout a workspace points at, through the native picker.
///
/// There is no path argument, and that is the whole point: the trust model's "접근할 경로" says a
/// project source is only ever a directory the folder dialog **on this machine** returned. The
/// browser can ask for the dialog; it can never answer it.
pub async fn register_root(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
) -> Result<Workspace, WorkspaceError> {
    let workspace = resolve(ctx, deployment_id, workspace_id)?;

    // `register_source_folder` is the ported path: it puts the dialog up through `ctx.ui()`,
    // remembers what came back in `picked`, runs it through `picked::accept_root` (which refuses a
    // root too broad to be a project even though the user selected it), and writes the mapping.
    // Calling it rather than repeating it keeps one implementation of the rule.
    let stored = projects::register_source_folder(
        ctx,
        ProjectMapping {
            deployment_id: deployment_id.to_string(),
            prefix: workspace.project_prefix.clone(),
            org_id: workspace.org_id.clone(),
            org_name: None,
            source_path: String::new(),
            default_runner_id: workspace.default_runner_id.clone(),
            default_model: workspace.default_model.clone(),
            extra_prompt: workspace.extra_prompt.clone(),
            default_effort: workspace.default_effort.clone(),
        },
    )
    .await?;

    write_root(ctx, deployment_id, workspace_id, Some(&stored.source_path))?;
    resolve(ctx, deployment_id, workspace_id)
}

/// Forgets a workspace: the registry row and the file mapping both go.
///
/// The checkout on disk is untouched. Removing a mapping is the user saying "this app no longer
/// works here", which also takes the directory out of the sandbox's union of roots.
pub async fn remove(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
) -> Result<(), WorkspaceError> {
    let workspace = resolve(ctx, deployment_id, workspace_id)?;
    {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "DELETE FROM workspaces WHERE deployment_id = ?1 AND workspace_id = ?2",
                rusqlite::params![deployment_id, workspace_id],
            )
            .map_err(|e| sql("delete workspace", e))?;
    }
    // A workspace with no root has no mapping to remove, and one whose mapping is already gone is
    // still a workspace to forget — neither is an error.
    let _ = projects::remove(
        ctx,
        deployment_id,
        &workspace.project_prefix,
        workspace.org_id.as_deref(),
    )
    .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// The file ↔ table join
// ---------------------------------------------------------------------------

/// Gives every project mapping of one server a `wks_` id, and refreshes the row from the file.
///
/// Idempotent by the unique index on `(deployment_id, org_id, project_prefix)`: a mapping that
/// already has a row keeps its id. The root and the defaults are copied over on every pass, so a
/// mapping edited in the settings window shows up here without a second write path.
async fn import_mappings(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<(), WorkspaceError> {
    for mapping in projects::load(ctx, deployment_id)
        .await
        .map_err(WorkspaceError::Rejected)?
    {
        let defaults = Defaults {
            default_runner_id: mapping.default_runner_id.clone(),
            default_model: mapping.default_model.clone(),
            extra_prompt: mapping.extra_prompt.clone(),
            default_effort: mapping.default_effort.clone(),
        };
        let root = Some(mapping.source_path.as_str()).filter(|p| !p.trim().is_empty());

        match find(ctx, deployment_id, mapping.org_id.as_deref(), &mapping.prefix)? {
            Some(existing) => {
                write_root(ctx, deployment_id, &existing.workspace_id, root)?;
                write_meta(ctx, deployment_id, &existing.workspace_id, &defaults)?;
            }
            None => insert(
                ctx,
                deployment_id,
                mapping.org_id.as_deref(),
                &mapping.prefix,
                root,
                &defaults,
            )?,
        }
    }
    Ok(())
}

/// Writes the file half of a change, so the sandbox's union of roots sees it.
///
/// Only a workspace that has a root has a mapping: `projects::upsert` requires a `source_path`,
/// and a rootless workspace is exactly the row the file cannot hold.
async fn mirror_to_projects(
    ctx: &dyn RuntimeContext,
    workspace: &Workspace,
    root: Option<&Path>,
    defaults: &Defaults,
) -> Result<(), WorkspaceError> {
    let Some(root) = root else {
        return Ok(());
    };
    projects::upsert(
        ctx,
        ProjectMapping {
            deployment_id: workspace.deployment_id.clone(),
            prefix: workspace.project_prefix.clone(),
            org_id: workspace.org_id.clone(),
            org_name: None,
            source_path: root.display().to_string(),
            default_runner_id: defaults.default_runner_id.clone(),
            default_model: defaults.default_model.clone(),
            extra_prompt: defaults.extra_prompt.clone(),
            default_effort: defaults.default_effort.clone(),
        },
    )
    .await
    .map_err(WorkspaceError::Rejected)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn rows(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<Vec<Workspace>, WorkspaceError> {
    let storage = ctx.storage()?;
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT workspace_id, org_id, project_prefix, root_blob, meta_json, registered_at
               FROM workspaces
              WHERE deployment_id = ?1
              ORDER BY project_prefix, workspace_id",
        )
        .map_err(|e| sql("prepare workspace list", e))?;
    let found = stmt
        .query_map(rusqlite::params![deployment_id], |row| {
            read_row(deployment_id, row)
        })
        .map_err(|e| sql("read workspace list", e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| sql("read workspace list", e))?;

    Ok(found
        .into_iter()
        .map(|(workspace, blob)| with_root(&storage, deployment_id, workspace, blob))
        .collect())
}

fn find(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    org_id: Option<&str>,
    project_prefix: &str,
) -> Result<Option<Workspace>, WorkspaceError> {
    let storage = ctx.storage()?;
    let row = storage
        .conn()
        .query_row(
            "SELECT workspace_id, org_id, project_prefix, root_blob, meta_json, registered_at
               FROM workspaces
              WHERE deployment_id = ?1 AND org_id = ?2 AND project_prefix = ?3",
            rusqlite::params![deployment_id, org_column(org_id), project_prefix],
            |row| read_row(deployment_id, row),
        )
        .optional()
        .map_err(|e| sql("find workspace", e))?;
    Ok(row.map(|(workspace, blob)| with_root(&storage, deployment_id, workspace, blob)))
}

fn insert(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    org_id: Option<&str>,
    project_prefix: &str,
    root: Option<&str>,
    defaults: &Defaults,
) -> Result<(), WorkspaceError> {
    let workspace_id = mint_id();
    let storage = ctx.storage()?;
    let blob = match root {
        Some(path) => Some(storage.encrypt_blob(
            WORKSPACES_TABLE,
            &[deployment_id, &workspace_id],
            path.as_bytes(),
        )?),
        None => None,
    };
    storage
        .conn()
        .execute(
            "INSERT INTO workspaces
                 (deployment_id, workspace_id, org_id, project_prefix, root_blob, meta_json, registered_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            rusqlite::params![
                deployment_id,
                workspace_id,
                org_column(org_id),
                project_prefix,
                blob,
                meta_column(defaults),
            ],
        )
        .map_err(|e| sql("insert workspace", e))?;
    Ok(())
}

fn write_root(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
    root: Option<&str>,
) -> Result<(), WorkspaceError> {
    let storage = ctx.storage()?;
    let blob = match root {
        Some(path) => Some(storage.encrypt_blob(
            WORKSPACES_TABLE,
            &[deployment_id, workspace_id],
            path.as_bytes(),
        )?),
        None => None,
    };
    storage
        .conn()
        .execute(
            "UPDATE workspaces SET root_blob = ?3
              WHERE deployment_id = ?1 AND workspace_id = ?2",
            rusqlite::params![deployment_id, workspace_id, blob],
        )
        .map_err(|e| sql("write workspace root", e))?;
    Ok(())
}

fn write_meta(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
    defaults: &Defaults,
) -> Result<(), WorkspaceError> {
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "UPDATE workspaces SET meta_json = ?3
              WHERE deployment_id = ?1 AND workspace_id = ?2",
            rusqlite::params![deployment_id, workspace_id, meta_column(defaults)],
        )
        .map_err(|e| sql("write workspace defaults", e))?;
    Ok(())
}

/// The row as it comes out of SQLite, with the sealed root still sealed — opening it needs the
/// storage guard, which the row mapper does not hold.
fn read_row(
    deployment_id: &str,
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<(Workspace, Option<Vec<u8>>)> {
    let org: String = row.get(1)?;
    let meta: String = row.get(4)?;
    let defaults: Defaults = serde_json::from_str(&meta).unwrap_or_default();
    Ok((
        Workspace {
            workspace_id: row.get(0)?,
            deployment_id: deployment_id.to_string(),
            org_id: Some(org).filter(|o| !o.is_empty()),
            project_prefix: row.get(2)?,
            root: None,
            default_runner_id: defaults.default_runner_id,
            default_model: defaults.default_model,
            extra_prompt: defaults.extra_prompt,
            default_effort: defaults.default_effort,
            registered_at: row.get(5)?,
        },
        row.get(3)?,
    ))
}

/// Opens the sealed root into the record.
///
/// An unreadable blob leaves the workspace rootless rather than failing the whole read: the row
/// still names a project, and `hasRoot: false` is the honest answer for a root this build cannot
/// open — the user re-picks the folder, which is the same repair as for a checkout that moved.
fn with_root(
    storage: &super::context::StorageRef<'_>,
    deployment_id: &str,
    mut workspace: Workspace,
    blob: Option<Vec<u8>>,
) -> Workspace {
    workspace.root = blob.and_then(|blob| {
        match storage.decrypt_blob(
            WORKSPACES_TABLE,
            &[deployment_id, &workspace.workspace_id],
            &blob,
        ) {
            Ok(bytes) => String::from_utf8(bytes).ok().map(PathBuf::from),
            Err(e) => {
                eprintln!("[relay] workspace root not readable: {e}");
                None
            }
        }
    });
    workspace
}

/// `''` rather than `NULL` for "no organization" — see the v4 migration comment.
fn org_column(org_id: Option<&str>) -> String {
    org_id.unwrap_or("").to_string()
}

fn meta_column(defaults: &Defaults) -> String {
    serde_json::to_string(defaults).unwrap_or_else(|_| "{}".to_string())
}

/// `wks_` + 22 base64url characters = 128 bits (§1).
fn mint_id() -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    format!("{WORKSPACE_ID_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw))
}

fn sql(context: &str, e: rusqlite::Error) -> WorkspaceError {
    WorkspaceError::Storage(RuntimeError::Storage(
        crate::storage::StorageError::Sqlite {
            context: context.to_string(),
            source: e,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    fn ctx() -> InMemoryRuntimeContext {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        ctx
    }

    /// A directory the picker can plausibly have returned, kept alive by the returned guard.
    fn repo(name: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join(name);
        std::fs::create_dir_all(repo.join("src")).expect("repo");
        (dir, repo)
    }

    async fn mapped(ctx: &InMemoryRuntimeContext, deployment: &str, org: &str, prefix: &str, path: &Path) {
        projects::upsert(
            ctx,
            ProjectMapping {
                deployment_id: deployment.into(),
                prefix: prefix.into(),
                org_id: Some(org.into()),
                org_name: None,
                source_path: path.display().to_string(),
                default_runner_id: None,
                default_model: None,
                extra_prompt: None,
                default_effort: None,
            },
        )
        .await
        .expect("mapping");
    }

    /// The id is minted once and then kept: a browser that holds a `wks_` from an earlier call
    /// must still be able to name the same project.
    #[tokio::test]
    async fn ids_are_minted_once_and_survive_a_second_load() {
        let ctx = ctx();
        let (_guard, path) = repo("dev");
        mapped(&ctx, A, "org-1", "DEV", &path).await;

        let first = load_all(&ctx, A).await.expect("load");
        assert_eq!(first.len(), 1);
        let id = first[0].workspace_id.clone();
        assert!(id.starts_with("wks_"), "{id}");
        assert_eq!(id.len(), "wks_".len() + 22, "§1: 22 base64url characters");
        assert!(first[0].has_root());

        let second = load_all(&ctx, A).await.expect("load again");
        assert_eq!(second.len(), 1, "the second pass must not mint a second row");
        assert_eq!(second[0].workspace_id, id);

        // And a store reopened from disk still answers with it.
        ctx.reopen_storage();
        assert_eq!(
            load_all(&ctx, A).await.expect("after restart")[0].workspace_id,
            id
        );
    }

    /// D8. An org id is a value a server makes up, so `org-1/DEV` on two servers is two projects,
    /// two checkouts and two ids — and neither server can name the other's.
    #[tokio::test]
    async fn the_same_org_and_prefix_under_two_servers_get_two_ids() {
        let ctx = ctx();
        let (_a_guard, a_path) = repo("a-dev");
        let (_b_guard, b_path) = repo("b-dev");
        mapped(&ctx, A, "org-1", "DEV", &a_path).await;
        mapped(&ctx, B, "org-1", "DEV", &b_path).await;

        let a = load_all(&ctx, A).await.expect("A");
        let b = load_all(&ctx, B).await.expect("B");
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_ne!(a[0].workspace_id, b[0].workspace_id);
        assert_eq!(a[0].root(), Some(a_path.as_path()));
        assert_eq!(b[0].root(), Some(b_path.as_path()));

        // Resolving across servers is "no such workspace", not "that one is B's".
        let err = resolve(&ctx, A, &b[0].workspace_id).expect_err("not A's");
        assert!(matches!(err, WorkspaceError::NotFound), "{err:?}");
        assert_eq!(err.code(), "workspace_not_found");
        assert!(resolve(&ctx, B, &b[0].workspace_id).is_ok(), "B still has it");

        // An id that never existed anywhere answers the same way.
        assert!(matches!(
            resolve(&ctx, A, "wks_000000000000000000000A"),
            Err(WorkspaceError::NotFound)
        ));
    }

    /// Two organizations on one server keep their own `DEV`, which is `projects.rs`'s key and so
    /// has to be the registry's too.
    #[tokio::test]
    async fn two_orgs_on_one_server_are_two_workspaces() {
        let ctx = ctx();
        let (_one, one) = repo("one");
        let (_two, two) = repo("two");
        mapped(&ctx, A, "org-1", "DEV", &one).await;
        mapped(&ctx, A, "org-2", "DEV", &two).await;

        let list = load_all(&ctx, A).await.expect("load");
        assert_eq!(list.len(), 2);
        assert_ne!(list[0].workspace_id, list[1].workspace_id);
    }

    /// Design §5. The path is in the record, and must not be in what the record serialises to.
    #[tokio::test]
    async fn no_list_item_carries_the_root() {
        let ctx = ctx();
        let dir = tempfile::tempdir().expect("temp dir");
        // A canary rather than any old directory: a name nothing else in the answer could contain,
        // so finding it means the path leaked and not that two strings happened to match.
        let canary = dir.path().join("canary-9f3c21-source-tree");
        std::fs::create_dir_all(&canary).expect("canary dir");
        mapped(&ctx, A, "org-1", "DEV", &canary).await;

        let list = load_all(&ctx, A).await.expect("load");
        assert_eq!(list[0].root(), Some(canary.as_path()), "the app still knows it");

        let json = serde_json::to_string(&list[0].to_json()).expect("serialise");
        assert!(!json.contains("canary-9f3c21-source-tree"), "{json}");
        assert!(!json.contains(&dir.path().display().to_string()), "{json}");
        assert!(!json.contains("root"), "{json}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap()["hasRoot"],
            true
        );
    }

    /// The defaults are merged, not replaced: a browser that names two of the three must not wipe
    /// the third.
    #[tokio::test]
    async fn set_defaults_merges_and_persists() {
        let ctx = ctx();
        let (_guard, path) = repo("dev");
        mapped(&ctx, A, "org-1", "DEV", &path).await;
        let id = load_all(&ctx, A).await.expect("load")[0].workspace_id.clone();

        set_defaults(
            &ctx,
            A,
            &id,
            &Defaults {
                default_runner_id: Some("rnr_claude".into()),
                default_model: Some("sonnet".into()),
                extra_prompt: None,
                default_effort: None,
            },
        )
        .await
        .expect("set");
        set_defaults(
            &ctx,
            A,
            &id,
            &Defaults {
                extra_prompt: Some("한국어로 답할 것".into()),
                ..Defaults::default()
            },
        )
        .await
        .expect("set again");

        ctx.reopen_storage();
        let after = resolve(&ctx, A, &id).expect("resolve");
        assert_eq!(after.default_runner_id.as_deref(), Some("rnr_claude"));
        assert_eq!(after.default_model.as_deref(), Some("sonnet"));
        assert_eq!(after.extra_prompt.as_deref(), Some("한국어로 답할 것"));

        // The file half moved too, so the settings window and the sandbox see the same thing.
        let mapping = projects::load(&ctx, A).await.expect("mappings");
        assert_eq!(mapping[0].default_runner_id.as_deref(), Some("rnr_claude"));
    }

    /// A workspace with no folder yet, finished at the machine. Nothing about the path came from
    /// the caller — the picker supplied it.
    #[tokio::test]
    async fn a_rootless_workspace_gets_its_folder_from_the_picker() {
        let ctx = ctx();
        let workspace = ensure(&ctx, A, Some("org-1"), "DEV").await.expect("ensure");
        assert!(!workspace.has_root());
        assert!(projects::load(&ctx, A).await.expect("mappings").is_empty());

        let (_guard, path) = repo("dev");
        ctx.ui_script().push_folder(Some(path.clone()));
        let registered = register_root(&ctx, A, &workspace.workspace_id)
            .await
            .expect("register");
        assert_eq!(registered.workspace_id, workspace.workspace_id, "the id is stable");
        assert_eq!(
            registered.root(),
            Some(std::fs::canonicalize(&path).unwrap().as_path()),
            "what is stored is the canonical path the picker returned"
        );

        // The file half is what keeps the sandbox's union of roots honest about it.
        let inside = path.join("src").display().to_string();
        assert!(super::super::sandbox::ensure_allowed_cwd(&ctx, A, &inside)
            .await
            .is_ok());
    }

    /// Nobody at the machine to answer the dialog: nothing is stored, and the caller is told where
    /// to go rather than being given a silent failure (design §3).
    #[tokio::test]
    async fn an_unavailable_picker_stores_nothing() {
        let ctx = ctx();
        let workspace = ensure(&ctx, A, Some("org-1"), "DEV").await.expect("ensure");

        // No folder queued — `ScriptedNativeUi`'s answer when there is no dialog to put up.
        let err = register_root(&ctx, A, &workspace.workspace_id)
            .await
            .expect_err("must not register");
        assert!(matches!(err, WorkspaceError::NeedsTargetComputer), "{err:?}");
        assert_eq!(err.code(), "native_confirm_required");
        assert!(err.message().contains("대상 컴퓨터"));

        assert!(!resolve(&ctx, A, &workspace.workspace_id)
            .expect("still there")
            .has_root());
        assert!(projects::load(&ctx, A).await.expect("mappings").is_empty());
    }

    /// `sandbox::root_for` is the only way RLY-3-3/3-4 reach a directory, so the three answers it
    /// can give are the three states those tickets have to handle.
    #[tokio::test]
    async fn root_for_answers_for_this_servers_workspace_only() {
        use super::super::sandbox::root_for;

        let ctx = ctx();
        let (_guard, path) = repo("dev");
        mapped(&ctx, A, "org-1", "DEV", &path).await;
        let a = load_all(&ctx, A).await.expect("load")[0].workspace_id.clone();

        assert_eq!(
            root_for(&ctx, A, &a).await.expect("resolve"),
            std::fs::canonicalize(&path).expect("canonical")
        );
        // Another server's id, and an id that was never issued: both "no such workspace".
        assert!(matches!(
            root_for(&ctx, B, &a).await,
            Err(WorkspaceError::NotFound)
        ));
        // Registered, but nobody has chosen a folder at the machine yet.
        let rootless = ensure(&ctx, A, Some("org-2"), "OPS").await.expect("ensure");
        assert!(matches!(
            root_for(&ctx, A, &rootless.workspace_id).await,
            Err(WorkspaceError::NeedsTargetComputer)
        ));
    }

    /// Removing takes the mapping with it, so the directory leaves the sandbox's roots too.
    #[tokio::test]
    async fn removing_a_workspace_takes_its_mapping() {
        let ctx = ctx();
        let (_guard, path) = repo("dev");
        mapped(&ctx, A, "org-1", "DEV", &path).await;
        let id = load_all(&ctx, A).await.expect("load")[0].workspace_id.clone();

        remove(&ctx, A, &id).await.expect("remove");
        assert!(matches!(resolve(&ctx, A, &id), Err(WorkspaceError::NotFound)));
        assert!(projects::load(&ctx, A).await.expect("mappings").is_empty());
        assert!(load_all(&ctx, A).await.expect("load").is_empty());

        // And the directory is no longer a place this app may run.
        assert!(super::super::sandbox::ensure_allowed_cwd(
            &ctx,
            A,
            &path.display().to_string()
        )
        .await
        .is_err());
    }
}
