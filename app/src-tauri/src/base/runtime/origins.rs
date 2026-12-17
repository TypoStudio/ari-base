//! The origins this app talks to: the canonical form of an origin, and the `origins` table every
//! other table hangs off (plan P3 §3.1; `deployments` before protocol v2).
//!
//! An origin is the page's: `app://bundled` for the app's own screen, the standalone server's own
//! address for its window, and later an authenticated remote server's. The wire still calls it
//! `deploymentId` (protocol/README.md §2.1), and Rust parameters outside this module keep that name
//! until the naming pass.
//!
//! `desktop/src-tauri/src/servers.rs` has two functions the ported runtime depends on without
//! naming: `normalize` (`:48`) and `origin_of` (`:69`). `servers.rs` is not ported — it is the
//! window shell — but the rule it encodes is load bearing, because `logins.rs`, `mcp.rs` and
//! every `deployment_id` key are built on the assumption that one server spells its origin
//! exactly one way. Without it `https://x.test` and `https://x.test/` are two different servers,
//! with two directories, two keychain entries and two conversation histories.
//!
//! This is the smallest form of that rule: one function, no I/O, no state. The server list below
//! is built on it. Since P2 rows are made by [`ensure_origin`] for the app's own surfaces; the
//! old manifest fetch and `add_deployment` went with pairing.

/// The ASCII origin of a web address, or `None` when it does not name one.
///
/// Normalises the four things that make the same server look like two: a trailing slash, a path,
/// host case, and an explicitly written default port (`:443` on https, `:80` on http). Those are
/// exactly what `Url::origin().ascii_serialization()` collapses, so the work here is deciding
/// what to refuse:
///
/// - Anything that is not `http`/`https`. A `file:` or `data:` URL has an *opaque* origin, which
///   serialises to the string `"null"` — and `"null" == "null"` would make every one of them the
///   same server.
/// - A host-less address (`https:///x`), which cannot identify anything.
///
/// A scheme is **not** inferred. `servers::normalize` prepends `https://` because a person types
/// the address there; a `deploymentId` is declared by a server and an incoming `Origin` header is
/// sent by a browser, and guessing at either would let `evil.test` be accepted as
/// `https://evil.test`.
pub fn canonical_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if url.host_str().unwrap_or_default().is_empty() {
        return None;
    }
    let origin = url.origin();
    // Belt and braces: a tuple origin is what the two checks above already guarantee, and an
    // opaque one must never reach a caller as the literal string "null".
    if !origin.is_tuple() {
        return None;
    }
    Some(origin.ascii_serialization())
}


// ---------------------------------------------------------------------------------------------
// RLY-1-6 — the server list itself: persistence.
// ---------------------------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use crate::storage::secrets::{SecretScope, NAME_LOGIN_TOKEN};

use super::context::{OriginFile, RuntimeContext, RuntimeError};

/// One origin, as the `origins` table holds it.
///
/// `origin` is the origin the row was made for ([`ensure_origin`]); it serialises as
/// `deploymentId` because that is what the settings window's DTO has always called it. `label` is
/// the app's name for it (the user may rename it) and is what the folder dialog's title shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginRecord {
    #[serde(rename = "deploymentId")]
    pub origin: String,
    pub label: String,
    pub trust_kind: TrustKind,
    /// RFC 3339, UTC, milliseconds. The column is TEXT and SQLite sorts it correctly as a string.
    pub added_at: String,
}

/// T1's deployment id: the app's own bundled page has no web origin, so it is given this fixed one.
/// Never a committed http(s) origin (`canonical_origin` refuses the scheme), so no server can be on it.
pub const BUNDLED_ORIGIN: &str = "app://bundled";

/// The one account of T1 and T2. Both surfaces are the app's own; T3 brings real accounts.
pub const LOCAL_ACCOUNT: &str = "local";

/// Whether an approval made anywhere but the app's own windows may act as `principal`: not empty,
/// not blank, and not the app's own account ([`LOCAL_ACCOUNT`]), which owns every conversation that
/// records no account and holds the app's own screens' baseline (`permissions::baseline`). A T3
/// grant (`shell::agent_window`) and a stored browser approval (`transport::StoredBrowsers`) are
/// both held to it.
pub fn server_principal_ok(principal: &str) -> bool {
    !principal.trim().is_empty() && principal != LOCAL_ACCOUNT
}

/// How far an origin is trusted (`origins.trust_kind`, design §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrustKind {
    /// T1: the app's own bundled page, filed under [`BUNDLED_ORIGIN`].
    Bundled,
    /// T2: the origin of the app's own running Standalone server.
    Standalone,
    /// Any other server. Not attached to before T3.
    Server,
}

impl TrustKind {
    /// The kind a column value names, or `None` for one this build does not write.
    pub fn parse(value: &str) -> Option<TrustKind> {
        [TrustKind::Bundled, TrustKind::Standalone, TrustKind::Server]
            .into_iter()
            .find(|k| k.as_str() == value)
    }

    /// The column's value.
    pub fn as_str(self) -> &'static str {
        match self {
            TrustKind::Bundled => "bundled",
            TrustKind::Standalone => "standalone",
            TrustKind::Server => "server",
        }
    }
}

/// The stored trust kind of `deployment_id`, or `None` when there is no row, the store cannot be
/// read, or the value is not one this build writes. Callers treat `None` as the least trust.
pub fn trust_kind_of(ctx: &dyn RuntimeContext, deployment_id: &str) -> Option<TrustKind> {
    let storage = ctx.storage().ok()?;
    let kind: String = storage
        .conn()
        .query_row(
            "SELECT trust_kind FROM origins WHERE origin = ?1",
            [deployment_id],
            |row| row.get(0),
        )
        .ok()?;
    TrustKind::parse(&kind)
}

/// The row an attached window's conversations and commands hang off, made without asking anyone:
/// at T1 and T2 the app made both ends itself, so there is no manifest to read and no registration.
/// An existing row keeps its label and gets `kind`.
///
/// [`BUNDLED_ORIGIN`] is taken only as [`TrustKind::Bundled`] and only it is; it is not a web origin
/// and is never put through `canonical_origin`. Any other origin must already be canonical.
pub fn ensure_origin(
    ctx: &dyn RuntimeContext,
    origin: &str,
    kind: TrustKind,
    label: &str,
) -> Result<OriginRecord, OriginError> {
    let well_formed = match kind {
        TrustKind::Bundled => origin == BUNDLED_ORIGIN,
        TrustKind::Standalone | TrustKind::Server => {
            origin != BUNDLED_ORIGIN && canonical_origin(origin).as_deref() == Some(origin)
        }
    };
    if !well_formed {
        return Err(OriginError::InvalidUrl {
            typed: origin.to_string(),
        });
    }
    let label = if kind == TrustKind::Bundled {
        label.trim().to_string()
    } else {
        fallback_label(label, origin)
    };
    {
        let storage = ctx.storage()?;
        let conn = storage.conn();
        conn.execute(
            "INSERT OR IGNORE INTO origins (origin, label, trust_kind, added_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![origin, label, kind.as_str(), now_iso()],
        )
        .map_err(sqlite("ensure origin"))?;
        conn.execute(
            "UPDATE origins SET trust_kind = ?2 WHERE origin = ?1",
            rusqlite::params![origin, kind.as_str()],
        )
        .map_err(sqlite("set trust kind"))?;
    }
    get(ctx, origin)
}

/// Why a server could not be added, changed or removed.
///
/// Every variant carries what the settings screen has to show, because the useful half of most of
/// these is a pair of values — what was typed and what the server said — and a flattened string
/// would make the screen re-parse it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginError {
    /// Not a web address at all. `canonical_origin` refused it.
    InvalidUrl { typed: String },
    /// No row for that id. A settings window that has fallen behind a removal lands here.
    NotRegistered { deployment_id: String },
    /// [`BUNDLED_ORIGIN`] asked to be removed (design §10 Q19). Its rows are the app's own data —
    /// whatever a feature keeps under it goes with the row — not connection info; the settings
    /// window clears its conversations instead.
    AppOwn,
    /// The protected store is unavailable or the database refused (design §7.2).
    Storage { message: String },
}

impl OriginError {
    /// A stable machine-readable tag. The UI branches on this, never on the message.
    pub fn code(&self) -> &'static str {
        match self {
            OriginError::InvalidUrl { .. } => "INVALID_URL",
            OriginError::NotRegistered { .. } => "NOT_REGISTERED",
            OriginError::AppOwn => "APP_OWN_ORIGIN",
            OriginError::Storage { .. } => "STORAGE_UNAVAILABLE",
        }
    }
}

/// User-visible wording. Korean, because this is what the settings window shows (design §1).
impl std::fmt::Display for OriginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OriginError::InvalidUrl { typed } => {
                write!(f, "서버 주소가 올바르지 않습니다: {typed}")
            }
            OriginError::NotRegistered { deployment_id } => {
                write!(f, "{deployment_id} 는 등록되지 않은 서버입니다")
            }
            OriginError::AppOwn => {
                write!(f, "앱 자체 화면의 연결 정보는 삭제할 수 없습니다. 대화 기록 삭제를 사용하십시오")
            }
            OriginError::Storage { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for OriginError {}

impl From<RuntimeError> for OriginError {
    fn from(e: RuntimeError) -> Self {
        OriginError::Storage {
            message: e.to_string(),
        }
    }
}

impl From<crate::storage::StorageError> for OriginError {
    fn from(e: crate::storage::StorageError) -> Self {
        OriginError::Storage {
            message: e.to_string(),
        }
    }
}

/// Every origin, oldest first — the order the tray and the settings list show.
pub fn list(ctx: &dyn RuntimeContext) -> Result<Vec<OriginRecord>, OriginError> {
    let storage = ctx.storage()?;
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT origin, label, trust_kind, added_at
               FROM origins
              ORDER BY added_at, origin",
        )
        .map_err(sqlite("list origins"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(sqlite("list origins"))?;
    let mut out = Vec::new();
    for row in rows {
        let (origin, label, kind, added_at) = row.map_err(sqlite("read origin row"))?;
        // The column has a CHECK; a value this build does not know is the least trust.
        let trust_kind = TrustKind::parse(&kind).unwrap_or(TrustKind::Server);
        out.push(OriginRecord { origin, label, trust_kind, added_at });
    }
    Ok(out)
}

/// One origin, or `NotRegistered`.
pub fn get(ctx: &dyn RuntimeContext, origin: &str) -> Result<OriginRecord, OriginError> {
    list(ctx)?
        .into_iter()
        .find(|d| d.origin == origin)
        .ok_or_else(|| OriginError::NotRegistered {
            deployment_id: origin.to_string(),
        })
}

/// Renames a server. The label is the only thing about a row the user owns — the id never
/// changes.
pub fn set_label(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    label: &str,
) -> Result<OriginRecord, OriginError> {
    let label = fallback_label(label, deployment_id);
    let changed = {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "UPDATE origins SET label = ?2 WHERE origin = ?1",
                rusqlite::params![deployment_id, label],
            )
            .map_err(sqlite("set label"))?
    };
    if changed == 0 {
        return Err(OriginError::NotRegistered {
            deployment_id: deployment_id.to_string(),
        });
    }
    get(ctx, deployment_id)
}

/// Removes a server and everything derived from it (D8 — "로그아웃은 해당 서버의 작업·연결·파생
/// 자격 증명만 정리한다"). Three stores have to be cleared, and only one of them cascades:
///
/// 1. **SQLite.** Every origin-scoped table carries `REFERENCES origins(origin) ON DELETE CASCADE`
///    and `PRAGMA foreign_keys` is on, so one `DELETE` takes the conversations, commands, events,
///    permissions, workspaces and attachments with it.
/// 2. **The credential store.** Keychain entries are not rows and nothing cascades to them. The
///    names under `SecretScope::Deployment` are `login-token` (a "newest login" mirror older builds
///    wrote; still swept), `login-token/<userId>` per account (what `RuntimeContext::account_token`
///    reads),
///    and `mcp-token/<account>` per account a token was minted for. Since P2 there is one account,
///    [`LOCAL_ACCOUNT`]; real accounts return with T3.
/// 3. **The origin's directory** under `<data>/origins/<encoded origin>/`: MCP metadata, sessions,
///    attachments, scratch folders. Removed wholesale.
///
/// Best-effort past the database: a keychain or filesystem failure is logged, not returned. The
/// row is already gone by then, so returning an error would leave the user with a server that
/// still appears removed and a button that says it failed.
///
/// [`BUNDLED_ORIGIN`] is refused (`AppOwn`): the cascade would take the app's own data with it.
pub async fn remove(ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<(), OriginError> {
    if deployment_id == BUNDLED_ORIGIN {
        return Err(OriginError::AppOwn);
    }
    let accounts = [LOCAL_ACCOUNT];

    let changed = {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "DELETE FROM origins WHERE origin = ?1",
                rusqlite::params![deployment_id],
            )
            .map_err(sqlite("remove origin"))?
    };
    if changed == 0 {
        return Err(OriginError::NotRegistered {
            deployment_id: deployment_id.to_string(),
        });
    }

    let scope = SecretScope::Deployment(deployment_id);
    let mut names = vec![NAME_LOGIN_TOKEN.to_string()];
    for account in &accounts {
        names.push(format!("{NAME_LOGIN_TOKEN}/{account}"));
        names.push(format!("mcp-token/{account}"));
    }
    for name in names {
        if let Err(e) = ctx.secrets().delete(scope, &name) {
            eprintln!("[relay] 자격 증명 정리 실패 ({name}): {e}");
        }
    }

    let dir = deployment_dir_of(ctx, deployment_id);
    if dir.exists() {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("[relay] 서버 폴더 정리 실패 ({}): {e}", dir.display());
        }
    }

    Ok(())
}

// ---------- helpers ----------

fn sqlite(context: &'static str) -> impl Fn(rusqlite::Error) -> OriginError {
    move |e| OriginError::Storage {
        message: format!("{context}: {e}"),
    }
}

/// `<data>/origins/<encoded origin>/`, derived from a file the runtime trait does name. The trait
/// hands out files rather than directories on purpose (see `runtime::config`).
fn deployment_dir_of(ctx: &dyn RuntimeContext, deployment_id: &str) -> std::path::PathBuf {
    ctx.origin_file(deployment_id, OriginFile::Scratch)
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// The label to store. A blank one becomes the host, which is what the user would have typed.
fn fallback_label(label: &str, deployment_id: &str) -> String {
    let trimmed = label.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    url::Url::parse(deployment_id)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| deployment_id.to_string())
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trailing_slash_path_case_and_default_port_are_the_same_server() {
        let canonical = "https://issue.example.com";
        for spelling in [
            "https://issue.example.com",
            "https://issue.example.com/",
            "https://issue.example.com/projects/DEV",
            "https://ISSUE.Example.COM",
            "https://issue.example.com:443",
            "https://issue.example.com:443/",
            "  https://issue.example.com/  ",
        ] {
            assert_eq!(
                canonical_origin(spelling).as_deref(),
                Some(canonical),
                "{spelling}"
            );
        }
        // http's default port collapses the same way, and the scheme stays part of the identity.
        assert_eq!(
            canonical_origin("http://localhost:80").as_deref(),
            Some("http://localhost")
        );
        assert_eq!(
            canonical_origin("http://localhost:5173/").as_deref(),
            Some("http://localhost:5173")
        );
    }

    #[test]
    fn a_different_scheme_host_or_port_is_a_different_server() {
        let a = canonical_origin("https://issue.example.com").unwrap();
        for other in [
            "http://issue.example.com",
            "https://issue.example.com:8443",
            "https://issue.example.com.evil.net",
            "https://evil.net/?x=https://issue.example.com",
        ] {
            assert_ne!(canonical_origin(other).unwrap(), a, "{other}");
        }
    }

    #[test]
    fn anything_that_is_not_a_web_origin_is_refused() {
        for bad in [
            "",
            "   ",
            "issue.example.com",          // no scheme — never inferred
            "file:///etc/passwd",         // opaque origin, would serialise to "null"
            "data:text/html,<b>x</b>",    // same
            "probe://pair/abc",     // a deep link is not a server
            "not a url",
            // An authority with nothing in it. (`https:///x` is *not* here: the WHATWG parser
            // tolerates extra slashes for special schemes, so that one really does name
            // `https://x` and accepting it is correct.)
            "https://",
            "https://:8443",
        ] {
            assert_eq!(canonical_origin(bad), None, "{bad:?} was accepted");
        }
    }

    // ---- RLY-1-6: the server list ----

    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::storage::secrets::SecretStore;

    /// T1 and T2 make their row from what the app knows, with no request: the test context has no
    /// network, and a manifest fetch would fail here.
    #[test]
    fn the_apps_own_origin_gets_a_row_without_any_request() {
        let ctx = InMemoryRuntimeContext::new();
        let kind_of = |id: &str| -> String {
            ctx.storage()
                .unwrap()
                .conn()
                .query_row("SELECT trust_kind FROM origins WHERE origin = ?1", [id], |r| r.get(0))
                .unwrap()
        };

        let bundled = ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").unwrap();
        assert_eq!((bundled.origin.as_str(), bundled.label.as_str()), (BUNDLED_ORIGIN, "Ari"));
        assert_eq!(kind_of(BUNDLED_ORIGIN), "bundled");

        let own = "http://127.0.0.1:20000";
        let standalone = ensure_origin(&ctx, own, TrustKind::Standalone, "단독버전").unwrap();
        assert_eq!(standalone.label, "단독버전");
        assert_eq!(kind_of(own), "standalone");

        // Again: one row, the label kept, the kind set.
        ctx.register_deployment("https://a.test");
        assert_eq!(kind_of("https://a.test"), "standalone", "a row made before, with its own kind");
        let again = ensure_origin(&ctx, "https://a.test", TrustKind::Server, "other").unwrap();
        assert_eq!(again.label, "https://a.test");
        assert_eq!(kind_of("https://a.test"), "server");
        ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "renamed").unwrap();
        assert_eq!(get(&ctx, BUNDLED_ORIGIN).unwrap().label, "Ari");
        assert_eq!(list(&ctx).unwrap().len(), 3);

        // The pseudo-origin is T1's alone, and nothing else is taken unless canonical.
        for (origin, kind) in [
            (BUNDLED_ORIGIN, TrustKind::Standalone),
            (BUNDLED_ORIGIN, TrustKind::Server),
            ("http://127.0.0.1:20000", TrustKind::Bundled),
            ("app://bundled/", TrustKind::Bundled),
            ("http://127.0.0.1:20000/", TrustKind::Standalone),
            ("HTTPS://A.TEST", TrustKind::Server),
            ("about:blank", TrustKind::Server),
            ("null", TrustKind::Standalone),
        ] {
            assert!(
                matches!(ensure_origin(&ctx, origin, kind, ""), Err(OriginError::InvalidUrl { .. })),
                "{origin} as {kind:?}"
            );
        }
        assert_eq!(list(&ctx).unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_blank_label_falls_back_to_the_host() {
        let ctx = InMemoryRuntimeContext::new();

        let record = ensure_origin(&ctx, "http://localhost:5173", TrustKind::Standalone, "   ")
            .expect("ensure");
        assert_eq!(record.label, "localhost");
    }

    #[tokio::test]
    async fn the_label_is_the_only_thing_that_changes() {
        let ctx = InMemoryRuntimeContext::new();
        let added = ensure_origin(&ctx, "https://a.test", TrustKind::Server, "처음").expect("ensure");

        let renamed = set_label(&ctx, "https://a.test", " 로컬 도커 ").expect("rename");
        assert_eq!(renamed.label, "로컬 도커");
        assert_eq!(renamed.origin, added.origin);
        assert_eq!(renamed.added_at, added.added_at);

        // A server that is not in the list is not silently created.
        for missing in [
            set_label(&ctx, "https://b.test", "x"),
            get(&ctx, "https://b.test"),
        ] {
            assert_eq!(
                missing.expect_err("unknown server"),
                OriginError::NotRegistered {
                    deployment_id: "https://b.test".into()
                }
            );
        }
    }

    #[tokio::test]
    async fn removing_a_server_takes_its_rows_secrets_and_files_with_it() {
        let ctx = InMemoryRuntimeContext::new();
        ensure_origin(&ctx, "https://a.test", TrustKind::Server, "고객사 서버").expect("ensure");

        // A conversation event: the row the foreign key has to cascade from.
        ctx.emit(
            super::super::EventScope::Conversation {
                deployment_id: "https://a.test".into(),
                conversation_id: "c1".into(),
            },
            "message",
            serde_json::json!({ "text": "hi" }),
        );
        let events_before: i64 = ctx
            .storage()
            .expect("storage")
            .conn()
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(events_before, 1);

        // The credentials filed under the one account, the old `login-token` mirror included —
        // seeded in the credential store directly, as nothing writes them any more.
        let scope = SecretScope::Deployment("https://a.test");
        let accounts = vec![LOCAL_ACCOUNT.to_string()];
        for name in [
            NAME_LOGIN_TOKEN.to_string(),
            format!("{NAME_LOGIN_TOKEN}/{LOCAL_ACCOUNT}"),
            format!("mcp-token/{LOCAL_ACCOUNT}"),
        ] {
            ctx.secret_store().put(scope, &name, "itk_x").expect("file");
        }
        let dir = super::deployment_dir_of(&ctx, "https://a.test");
        std::fs::create_dir_all(&dir).expect("server dir");
        std::fs::write(dir.join("mcp.json"), "{}").expect("a file in it");

        remove(&ctx, "https://a.test").await.expect("remove");

        assert!(list(&ctx).expect("list").is_empty());
        let events_after: i64 = ctx
            .storage()
            .expect("storage")
            .conn()
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(events_after, 0, "the foreign key cascade took the events");

        for name in [
            NAME_LOGIN_TOKEN.to_string(),
            format!("{NAME_LOGIN_TOKEN}/{}", accounts[0]),
            format!("mcp-token/{}", accounts[0]),
        ] {
            assert_eq!(
                ctx.secret_store().get(scope, &name).expect("get"),
                None,
                "{name} survived the removal"
            );
        }
        assert!(!dir.exists(), "the server directory survived the removal");

        // Removing it again is an error, not a second cascade.
        assert_eq!(
            remove(&ctx, "https://a.test")
                .await
                .expect_err("gone"),
            OriginError::NotRegistered {
                deployment_id: "https://a.test".into()
            }
        );
    }

    /// Design §10 Q19: the app's own origin is not connection info. Refused before anything is
    /// touched, so its rows — conversations and whatever a feature keeps under it — stay.
    #[tokio::test]
    async fn the_apps_own_origin_is_never_removed() {
        let ctx = InMemoryRuntimeContext::new();
        ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "").expect("ensure");
        ctx.emit(
            super::super::EventScope::Conversation {
                deployment_id: BUNDLED_ORIGIN.into(),
                conversation_id: "c1".into(),
            },
            "message",
            serde_json::json!({ "text": "hi" }),
        );

        let err = remove(&ctx, BUNDLED_ORIGIN).await.expect_err("refused");
        assert_eq!(err, OriginError::AppOwn);
        assert_eq!(err.code(), "APP_OWN_ORIGIN");
        assert_eq!(get(&ctx, BUNDLED_ORIGIN).expect("still there").trust_kind, TrustKind::Bundled);
        let events: i64 = ctx
            .storage()
            .expect("storage")
            .conn()
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(events, 1, "nothing cascaded");
    }

    #[tokio::test]
    async fn another_servers_secrets_are_left_alone() {
        let ctx = InMemoryRuntimeContext::new();
        ensure_origin(&ctx, "https://a.test", TrustKind::Server, "a").expect("a");
        ensure_origin(&ctx, "https://b.test", TrustKind::Server, "b").expect("b");
        // The same account on both servers, seeded in the credential store directly.
        for origin in ["https://a.test", "https://b.test"] {
            ctx.secret_store()
                .put(SecretScope::Deployment(origin), &format!("{NAME_LOGIN_TOKEN}/{LOCAL_ACCOUNT}"), "header.payload.sig")
                .expect("file");
        }

        remove(&ctx, "https://a.test").await.expect("remove a");

        assert_eq!(
            ctx.secret_store()
                .get(SecretScope::Deployment("https://b.test"), &format!("{NAME_LOGIN_TOKEN}/{LOCAL_ACCOUNT}"))
                .expect("get"),
            Some("header.payload.sig".to_string())
        );
        assert_eq!(
            list(&ctx)
                .expect("list")
                .into_iter()
                .map(|d| d.origin)
                .collect::<Vec<_>>(),
            vec!["https://b.test".to_string()]
        );
    }

    #[tokio::test]
    async fn without_the_protected_store_nothing_can_be_registered_or_listed() {
        let ctx = InMemoryRuntimeContext::without_storage();

        for err in [
            ensure_origin(&ctx, "https://a.test", TrustKind::Server, "").expect_err("ensure"),
            list(&ctx).expect_err("list"),
            set_label(&ctx, "https://a.test", "x").expect_err("label"),
        ] {
            assert!(matches!(err, OriginError::Storage { .. }), "{err:?}");
            assert_eq!(err.code(), "STORAGE_UNAVAILABLE");
        }
    }
}
