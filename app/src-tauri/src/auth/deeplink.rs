//! `sitk://draft` — what a third-party page gets instead of the widget bridge (RLY-3-9).
//!
//! The desktop app had `widget_open_agent` (`desktop/src-tauri/src/widget.rs`): a page carrying a
//! customer's widget script could ask the shell to hand its page context to a tracker window.
//! `docs/relay-command-map.md` deliberately does **not** port that command — "릴레이에는 이 통로를
//! 만들지 않는다" — because the relay app has no windows to address and an IPC surface opened to a
//! page we do not control is the one thing design §3 refuses:
//!
//! > 제3자 페이지에 릴레이 제어 권한을 주지 않고, 입력 초안만 채운 뒤 사용자가 전송
//!
//! So the replacement is a deep link that can do exactly one thing: **open a browser tab**. It
//! starts nothing, runs nothing, and registers nothing.
//!
//! ```text
//! sitk://draft?deployment=<origin>&issue=<CODE>&text=<≤2 KiB>&source=<page origin>
//! ```
//!
//! The order of the checks is the security property, and it is what the tests pin:
//!
//! 1. **`deployment` is already registered.** Not "is a valid origin", not "ask the user" — a
//!    registered row or nothing. `pair` may put a native window up and add a server because a
//!    person clicked a link *on that server*; this link arrives from a page on somebody else's
//!    site, and a dialog it can raise is a dialog it can raise a hundred times. An unknown server
//!    is logged and dropped, silently as far as the page is concerned.
//! 2. **`issue` is an issue code**, by shape. It ends up in a URL the app opens.
//! 3. **`text` is capped and stripped.** 2 KiB of it, and no control characters: the value is
//!    written into a composer and shown to a person, and a page that could put an escape sequence
//!    or a NUL in front of them is a page writing on a surface it does not own.
//! 4. **`source` is recorded, never trusted.** A page can claim any origin. It is stored with the
//!    draft so the composer can say where the text came from, and it decides nothing.
//!
//! Then the draft text is put **in this app's memory** and the browser is sent to
//! `<deployment>/agent/draft?issue=…&draft=dft_…`. The text never rides that URL: a URL lands in
//! shell history, in `open` logs and in the browser's address bar, and it is readable by whatever
//! handler the OS decides owns the scheme. The browser fetches the text afterwards over the
//! loopback session with `draft.take` (`desktop/protocol/README.md` §3.2), so only a browser this
//! machine already approved for that deployment can read it, once, within [`DRAFT_TTL_MS`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};

use crate::runtime::deployments::canonical_origin;
use crate::runtime::{RuntimeContext, RuntimeError};

use super::enrollment::{self, EnrollmentError};
use super::pairing::DEEP_LINK_SCHEME;

/// The action this module answers to.
pub const DRAFT_ACTION: &str = "draft";

/// How much draft text the link may carry, in bytes of the decoded value. A page selection, not a
/// document: anything larger is a page using the link as a transfer channel.
pub const MAX_TEXT_BYTES: usize = 2 * 1024;

/// How long a stored draft stays takeable. Long enough for a browser to start, sign in and open
/// the page; short enough that a machine that was never opened is not holding a page's text.
pub const DRAFT_TTL_MS: u64 = 10 * 60 * 1000;

/// `dft_` + 22 base64url characters, the protocol's identifier shape (§1).
pub const DRAFT_ID_PREFIX: &str = "dft_";

/// Path on the deployment's web UI that takes the draft and fills the composer.
pub const DRAFT_PATH: &str = "/agent/draft";

/// Most drafts a single machine keeps at once. A bound rather than a policy: every one of these is
/// an unopened link, and without a cap a page that emits links in a loop would grow this map for
/// as long as the app runs.
const MAX_DRAFTS: usize = 32;

// ---------------------------------------------------------------------------
// The link
// ---------------------------------------------------------------------------

/// A parsed, validated `draft` link. Holding one means the grammar was met — not that the
/// deployment is known, which is [`handle_draft_link`]'s first check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftLink {
    /// The raw `deployment` parameter, before canonicalisation.
    pub deployment: String,
    pub issue_code: String,
    /// Already capped and stripped of control characters.
    pub text: String,
    /// The origin the page says it is. Recorded, never trusted, and absent when not given.
    pub source: Option<String>,
}

/// Parses a `draft` deep link, or `None` for anything that is not one.
///
/// Taken apart by hand rather than through a URL parser for the reason `parse_pair_link` gives:
/// a custom scheme has no authority, so `sitk://draft?x` parses with "draft" as the host in
/// some stacks and as the first path segment in others, and both spellings are the same link.
pub fn parse_draft_link(url: &str) -> Option<DraftLink> {
    let rest = url.strip_prefix(DEEP_LINK_SCHEME)?;
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, query.split('#').next().unwrap_or_default()),
        None => (rest.split('#').next().unwrap_or_default(), ""),
    };
    let action = path.trim_matches('/').split('/').next().unwrap_or_default();
    if !action.eq_ignore_ascii_case(DRAFT_ACTION) {
        return None;
    }

    let (mut deployment, mut issue, mut text, mut source) = (None, None, None, None);
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "deployment" => deployment = Some(value.into_owned()),
            "issue" => issue = Some(value.into_owned()),
            "text" => text = Some(value.into_owned()),
            "source" => source = Some(value.into_owned()),
            // Ignored rather than refused, as in `parse_pair_link`: a parameter a later build adds
            // must not make this one reject the link.
            _ => {}
        }
    }

    let issue_code = issue?;
    if !is_issue_code(&issue_code) {
        return None;
    }
    // Measured on what arrived, not on what survives stripping — otherwise 2 KiB of NULs would
    // pass as an empty draft and a page would have found a way to spend the cap.
    let raw_text = text.unwrap_or_default();
    if raw_text.len() > MAX_TEXT_BYTES {
        return None;
    }

    Some(DraftLink {
        deployment: deployment?,
        issue_code,
        text: sanitize_text(&raw_text),
        source: source.filter(|s| !s.is_empty()),
    })
}

/// `^[A-Z][A-Z0-9]{1,9}-[0-9]{1,6}(-[0-9]{1,4})?$` — a tracker issue code, sub-issue included
/// (`api` CLAUDE.md: top-level `<prefix>-<n>`, sub-issue `<parentCode>-<n>`).
fn is_issue_code(code: &str) -> bool {
    let mut parts = code.split('-');
    let (Some(prefix), Some(number)) = (parts.next(), parts.next()) else {
        return false;
    };
    let sub = parts.next();
    if parts.next().is_some() {
        return false;
    }

    if !(2..=10).contains(&prefix.len()) {
        return false;
    }
    let mut chars = prefix.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_uppercase()) {
        return false;
    }
    if !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return false;
    }
    let digits = |value: &str, max: usize| {
        (1..=max).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
    };
    digits(number, 6) && sub.is_none_or(|s| digits(s, 4))
}

/// Drops control characters, keeping the two a person types on purpose.
///
/// The value goes into a composer and onto a screen. A terminal escape, a NUL or a bidi override
/// in it would be a page we do not control deciding how the rest of the text is displayed, which
/// is the same class of thing as `desktop/src-tauri/src/widget.rs` refusing to let a page name the
/// window it talks to. `\r` is a control character and goes with them, which collapses CRLF to LF.
fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

// ---------------------------------------------------------------------------
// The drafts
// ---------------------------------------------------------------------------

/// One stored draft. `deployment_id` is canonical and is compared on the way out: a draft belongs
/// to the server whose link created it, and a browser on another server may not read it even with
/// the id in hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub deployment_id: String,
    pub issue_code: String,
    pub text: String,
    pub source_origin: Option<String>,
    pub created_at_ms: u64,
}

/// The drafts waiting to be taken. In memory only — a draft is a half-written message, not a
/// record, and one that outlived a restart would be a page's text sitting on disk.
#[derive(Debug, Default)]
pub struct DraftStore {
    inner: Mutex<HashMap<String, Draft>>,
}

impl DraftStore {
    pub fn new() -> DraftStore {
        DraftStore {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Stores a draft and returns its id.
    pub fn put(&self, draft: Draft) -> String {
        self.put_at(draft, now_ms())
    }

    /// [`put`](DraftStore::put) with the clock supplied, for tests.
    pub fn put_at(&self, draft: Draft, now_ms: u64) -> String {
        let id = mint_id();
        let mut guard = self.inner.lock().expect("draft store lock");
        guard.retain(|_, held| !expired(held, now_ms));
        // Oldest first, so a burst of links cannot push out the draft the user is about to open by
        // arriving after it.
        while guard.len() >= MAX_DRAFTS {
            let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, held)| held.created_at_ms)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            guard.remove(&oldest);
        }
        guard.insert(id.clone(), draft);
        id
    }

    /// Hands the draft over **once**: taken means gone, whether or not the browser keeps it.
    /// `None` for an unknown id, an expired one, an id already taken, or one belonging to another
    /// deployment.
    pub fn take(&self, deployment_id: &str, draft_id: &str) -> Option<Draft> {
        self.take_at(deployment_id, draft_id, now_ms())
    }

    /// [`take`](DraftStore::take) with the clock supplied, for tests.
    pub fn take_at(&self, deployment_id: &str, draft_id: &str, now_ms: u64) -> Option<Draft> {
        let mut guard = self.inner.lock().expect("draft store lock");
        guard.retain(|_, held| !expired(held, now_ms));
        let held = guard.get(draft_id)?;
        // Not `remove` first: a draft for another server must stay where it is rather than be
        // consumed by the request that was not allowed to see it.
        if held.deployment_id != deployment_id {
            return None;
        }
        guard.remove(draft_id)
    }

    /// How many drafts are held. For the tests and the log line.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("draft store lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn expired(draft: &Draft, now_ms: u64) -> bool {
    now_ms.saturating_sub(draft.created_at_ms) >= DRAFT_TTL_MS
}

/// The one store the deep link writes into and `draft.take` reads from.
///
/// Process-wide because its two ends are built in different places and never meet: the link
/// arrives on the deep-link callback in `lib.rs`, and the command runs inside the command
/// backend, which is constructed before any link can exist. Threading a handle from one to the
/// other would add a field to every type in between for a map that holds at most
/// [`MAX_DRAFTS`] strings and dies with the process.
pub fn drafts() -> &'static Arc<DraftStore> {
    static DRAFTS: OnceLock<Arc<DraftStore>> = OnceLock::new();
    DRAFTS.get_or_init(|| Arc::new(DraftStore::new()))
}

fn mint_id() -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    format!("{DRAFT_ID_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------

/// Opening a URL in the user's default browser. A trait so the tests can see what would have been
/// opened, and so this module does not depend on the app handle.
pub trait OpenUrl: Send + Sync {
    fn open(&self, url: &str) -> Result<(), String>;
}

/// The real one: the OS default browser, through the opener plugin.
pub struct SystemBrowser(pub tauri::AppHandle);

impl OpenUrl for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        self.0
            .opener()
            .open_url(url, None::<&str>)
            .map_err(|e| e.to_string())
    }
}

/// Why a draft link did nothing. Every variant is logged and none is shown to the page — a link
/// that reports back why it was refused is a link a page can probe with.
#[derive(Debug)]
pub enum DraftError {
    /// Not a `draft` link, or one whose issue code, text size or missing parameters put it outside
    /// the grammar.
    BadLink,
    /// The `deployment` is not a server this app has been told about. **No dialog**: a page on
    /// somebody else's site must not be able to raise a "add this server?" window.
    UnknownDeployment { deployment: String },
    /// The browser could not be launched.
    Open(String),
    Storage(String),
}

impl std::fmt::Display for DraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DraftError::BadLink => write!(f, "초안 링크를 읽을 수 없습니다"),
            DraftError::UnknownDeployment { deployment } => {
                write!(f, "등록되지 않은 서버입니다 — {deployment}")
            }
            DraftError::Open(e) => write!(f, "브라우저를 열지 못했습니다: {e}"),
            DraftError::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DraftError {}

impl From<RuntimeError> for DraftError {
    fn from(e: RuntimeError) -> Self {
        DraftError::Storage(e.to_string())
    }
}

impl From<EnrollmentError> for DraftError {
    fn from(e: EnrollmentError) -> Self {
        DraftError::Storage(e.to_string())
    }
}

/// Handles one `sitk://draft` link: validate, store the text, open the tab. Nothing else.
///
/// Returns the URL that was opened, which carries the draft id and never the draft text.
pub fn handle_draft_link(
    ctx: &dyn RuntimeContext,
    drafts: &DraftStore,
    opener: &dyn OpenUrl,
    url: &str,
) -> Result<String, DraftError> {
    let link = parse_draft_link(url).ok_or(DraftError::BadLink)?;
    let deployment_id = canonical_origin(&link.deployment).ok_or(DraftError::BadLink)?;

    // Step 1. Registered or nothing — see the module comment.
    let registered = {
        let storage = ctx.storage()?;
        enrollment::is_registered(storage.conn(), &deployment_id)?
    };
    if !registered {
        return Err(DraftError::UnknownDeployment {
            deployment: deployment_id,
        });
    }

    let draft_id = drafts.put(Draft {
        deployment_id: deployment_id.clone(),
        issue_code: link.issue_code.clone(),
        text: link.text,
        // Kept as the page spelled it when it is an origin at all. Not canonicalised into
        // something that looks verified: the composer shows it as a claim.
        source_origin: link.source,
        created_at_ms: now_ms(),
    });

    let target = format!(
        "{deployment_id}{DRAFT_PATH}?issue={}&draft={}",
        encode(&link.issue_code),
        encode(&draft_id)
    );
    opener.open(&target).map_err(DraftError::Open)?;
    Ok(target)
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";

    /// Records what would have been opened, and can refuse like a machine with no browser.
    #[derive(Default)]
    struct FakeBrowser {
        opened: Mutex<Vec<String>>,
    }

    impl FakeBrowser {
        fn opened(&self) -> Vec<String> {
            self.opened.lock().expect("lock").clone()
        }
    }

    impl OpenUrl for FakeBrowser {
        fn open(&self, url: &str) -> Result<(), String> {
            self.opened.lock().expect("lock").push(url.to_string());
            Ok(())
        }
    }

    fn link(deployment: &str, issue: &str, text: &str) -> String {
        format!(
            "sitk://draft?deployment={}&issue={issue}&text={}&source={}",
            encode(deployment),
            encode(text),
            encode("https://admin.customer.test"),
        )
    }

    // -- the grammar ---------------------------------------------------------

    #[test]
    fn parses_both_spellings_of_the_action() {
        for url in [
            "sitk://draft?deployment=https%3A%2F%2Fa.test&issue=DEV-1",
            "sitk:///draft?deployment=https%3A%2F%2Fa.test&issue=DEV-1",
            "sitk://DRAFT?deployment=https%3A%2F%2Fa.test&issue=DEV-1",
        ] {
            let parsed = parse_draft_link(url).unwrap_or_else(|| panic!("{url}"));
            assert_eq!(parsed.issue_code, "DEV-1");
            assert_eq!(parsed.deployment, "https://a.test");
            assert!(parsed.text.is_empty());
        }
        assert!(parse_draft_link("sitk://pair?pairingId=x").is_none());
        assert!(parse_draft_link("sitk-relay://draft?issue=DEV-1").is_none());
    }

    #[test]
    fn accepts_issue_codes_and_refuses_everything_else() {
        for good in ["DEV-1", "FON-123", "DEV-1284-2", "AB1-999999", "ABCDEFGHIJ-1"] {
            assert!(is_issue_code(good), "{good}");
        }
        for bad in [
            "dev-1",          // lower case
            "D-1",            // one-character prefix
            "ABCDEFGHIJK-1",  // eleven
            "DEV-",           // no number
            "DEV-1234567",    // seven digits
            "DEV-1-2-3",      // two sub levels
            "DEV-1-12345",    // five sub digits
            "DEV-1x",         // not a number
            "1EV-1",          // starts with a digit
            "../../etc/hosts",
            "DEV-1 OR 1=1",
        ] {
            assert!(!is_issue_code(bad), "{bad}");
        }
    }

    #[test]
    fn a_bad_issue_code_does_not_parse() {
        let url = format!(
            "sitk://draft?deployment={}&issue=not-an-issue",
            encode(DEPLOYMENT_A)
        );
        assert!(parse_draft_link(&url).is_none());
    }

    #[test]
    fn text_over_the_cap_does_not_parse() {
        let ok = "x".repeat(MAX_TEXT_BYTES);
        assert!(parse_draft_link(&link(DEPLOYMENT_A, "DEV-1", &ok)).is_some());
        let too_much = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(parse_draft_link(&link(DEPLOYMENT_A, "DEV-1", &too_much)).is_none());
    }

    #[test]
    fn control_characters_are_stripped_and_newlines_are_not() {
        let parsed = parse_draft_link(&link(
            DEPLOYMENT_A,
            "DEV-1",
            "before\u{0}\u{7}\u{1b}[31mred\r\nafter\tend",
        ))
        .expect("parses");
        assert_eq!(parsed.text, "before[31mred\nafter\tend");
    }

    #[test]
    fn the_source_is_kept_as_a_claim_and_an_empty_one_is_dropped() {
        let parsed = parse_draft_link(&link(DEPLOYMENT_A, "DEV-1", "hi")).expect("parses");
        assert_eq!(parsed.source.as_deref(), Some("https://admin.customer.test"));

        let no_source = format!(
            "sitk://draft?deployment={}&issue=DEV-1&source=",
            encode(DEPLOYMENT_A)
        );
        assert_eq!(parse_draft_link(&no_source).expect("parses").source, None);
    }

    // -- the flow ------------------------------------------------------------

    #[test]
    fn a_registered_server_gets_a_tab_carrying_the_id_and_not_the_text() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let drafts = DraftStore::new();
        let browser = FakeBrowser::default();

        let opened = handle_draft_link(
            &ctx,
            &drafts,
            &browser,
            &link(DEPLOYMENT_A, "DEV-1284", "결제 화면에서 오류가 납니다"),
        )
        .expect("handled");

        assert_eq!(browser.opened(), vec![opened.clone()]);
        assert!(
            opened.starts_with(&format!("{DEPLOYMENT_A}/agent/draft?issue=DEV-1284&draft=dft_")),
            "{opened}"
        );
        assert!(!opened.contains("결제"), "the text must not ride the URL: {opened}");
        assert!(!opened.contains("text="), "{opened}");
        assert_eq!(drafts.len(), 1);
    }

    #[test]
    fn a_trailing_slash_is_the_same_server() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let drafts = DraftStore::new();
        let browser = FakeBrowser::default();

        let opened = handle_draft_link(
            &ctx,
            &drafts,
            &browser,
            &link(&format!("{DEPLOYMENT_A}/"), "DEV-1", "hi"),
        )
        .expect("handled");
        assert!(opened.starts_with(DEPLOYMENT_A), "{opened}");
    }

    #[test]
    fn an_unregistered_server_is_ignored_without_a_dialog_or_a_draft() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let drafts = DraftStore::new();
        let browser = FakeBrowser::default();

        let err = handle_draft_link(&ctx, &drafts, &browser, &link(DEPLOYMENT_B, "DEV-1", "hi"))
            .expect_err("refused");
        assert!(matches!(err, DraftError::UnknownDeployment { .. }), "{err:?}");
        assert!(browser.opened().is_empty(), "nothing is opened");
        assert!(drafts.is_empty(), "nothing is stored");
        // The native window count is the point: `pair` may ask, this must not.
        assert!(ctx.ui_script().requests().is_empty(), "no dialog is raised");
    }

    #[test]
    fn a_link_that_fails_the_grammar_never_reaches_storage() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let drafts = DraftStore::new();
        let browser = FakeBrowser::default();

        for url in [
            link(DEPLOYMENT_A, "nope", "hi"),
            link(DEPLOYMENT_A, "DEV-1", &"x".repeat(MAX_TEXT_BYTES + 1)),
            link("file:///etc/passwd", "DEV-1", "hi"),
            "sitk://draft?issue=DEV-1".to_string(),
        ] {
            let err = handle_draft_link(&ctx, &drafts, &browser, &url).expect_err("refused");
            assert!(matches!(err, DraftError::BadLink), "{url}: {err:?}");
        }
        assert!(browser.opened().is_empty());
        assert!(drafts.is_empty());
    }

    // -- the store -----------------------------------------------------------

    #[test]
    fn a_draft_is_taken_once() {
        let drafts = DraftStore::new();
        let id = drafts.put_at(draft(0), 0);

        let taken = drafts.take_at(DEPLOYMENT_A, &id, 1_000).expect("first take");
        assert_eq!(taken.issue_code, "DEV-1");
        assert_eq!(taken.text, "hello");
        assert_eq!(taken.source_origin.as_deref(), Some("https://admin.customer.test"));
        assert!(drafts.take_at(DEPLOYMENT_A, &id, 1_000).is_none(), "second take");
    }

    #[test]
    fn a_draft_expires() {
        let drafts = DraftStore::new();
        let id = drafts.put_at(draft(0), 0);
        assert!(drafts.take_at(DEPLOYMENT_A, &id, DRAFT_TTL_MS - 1).is_some());

        let id = drafts.put_at(draft(0), 0);
        assert!(drafts.take_at(DEPLOYMENT_A, &id, DRAFT_TTL_MS).is_none());
        assert!(drafts.is_empty(), "an expired draft is dropped, not kept");
    }

    #[test]
    fn a_draft_belongs_to_the_server_whose_link_made_it() {
        let drafts = DraftStore::new();
        let id = drafts.put_at(draft(0), 0);
        assert!(drafts.take_at(DEPLOYMENT_B, &id, 0).is_none());
        assert!(
            drafts.take_at(DEPLOYMENT_A, &id, 0).is_some(),
            "and is still there for the one it does belong to"
        );
    }

    #[test]
    fn the_map_is_bounded() {
        let drafts = DraftStore::new();
        let mut ids = Vec::new();
        for i in 0..(MAX_DRAFTS as u64 + 5) {
            ids.push(drafts.put_at(draft(i), i));
        }
        assert_eq!(drafts.len(), MAX_DRAFTS);
        // The oldest went, the newest stayed.
        assert!(drafts.take_at(DEPLOYMENT_A, &ids[0], MAX_DRAFTS as u64 + 5).is_none());
        assert!(drafts
            .take_at(DEPLOYMENT_A, ids.last().expect("id"), MAX_DRAFTS as u64 + 5)
            .is_some());
    }

    #[test]
    fn ids_are_the_protocol_shape() {
        let id = mint_id();
        let body = id.strip_prefix(DRAFT_ID_PREFIX).expect("prefix");
        assert_eq!(body.len(), 22);
        assert!(body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(mint_id(), mint_id());
    }

    fn draft(created_at_ms: u64) -> Draft {
        Draft {
            deployment_id: DEPLOYMENT_A.into(),
            issue_code: "DEV-1".into(),
            text: "hello".into(),
            source_origin: Some("https://admin.customer.test".into()),
            created_at_ms,
        }
    }
}
