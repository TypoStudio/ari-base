//! Keeps documents on `xn--` hosts out of every shell window, so one page cannot end the process.
//!
//! Why this exists: tauri (`ipc/protocol.rs:305`, still there in 2.12.5) runs
//! `Url::parse(uri).expect(...)` on the URL of any document that posts to the IPC channel, before
//! any permission check. The webviews accept hosts the `url` crate rejects —
//! `http://xn--a.localhost/` — so a page with no permissions panics the main thread. The release
//! profile aborts on panic, which takes the tray and every running agent with it. The handler
//! cannot help: `on_navigation` skips a URL that does not parse (tauri-runtime-wry 2.12.3,
//! `url.parse().map(handler).unwrap_or(true)`). So the page must never load.
//!
//! **macOS:** a content rule list, the one thing that stops it before it can post anything, in an
//! iframe as well as in a main frame.
//!
//! **Windows:** WebView2 has no rule lists, so `attach` cancels the same URLs in
//! `NavigationStarting`, which is raised with the raw string and so needs no parsing. It is a
//! weaker stop than the rule list. The request has already gone out by the time the handler
//! answers, so the host sees it, as it could from a `fetch` in any page; what the cancel stops is
//! the document, which never commits and so never posts. It covers main frames only: there is no
//! handler on subframes, because on WebView2 a frame's message goes to the frame's own event, which
//! nothing here listens to, and so never reaches that `expect`. Both measured on WebView2 157 with
//! wry 0.57.1, in a throwaway program and in this app; a later wry that forwards frame messages
//! would change the second. `attach` needs the webview to exist, so a window that opens straight on
//! a remote page opens blank first (`servers::build_shell_window`).
//!
//! **What this does not cover.** Every divergence found so far has an `xn--` label, in samples of
//! 274 inputs on WebKit and 375 on WebView2 157: limited samples and not a proof. Any other host or
//! URL that a webview accepts and `Url::parse` rejects would still abort the app. wry 0.56.1 and
//! later no longer panic on Windows on a URL that is not a valid `http::Uri`: the message is
//! dropped, as the WKWebView backend always did. That was wry's own `.unwrap()` and not the
//! `expect` above, which a URL `http::Uri` accepts and `Url::parse` rejects still reaches. The real
//! fix is in Tauri.
//!
//! The filter also blocks valid internationalised domains, whose ASCII form is the same `xn--`
//! label. `blocks_host` is how the rest of the shell refuses those up front instead of showing a
//! blank page.
//!
//! Compiling is asynchronous, and a window keeps the configuration it was built with. So no window
//! is built while the list is pending, and if it cannot be compiled the app fails closed: windows
//! still open on the local picker, and nothing remote loads for the rest of the run. On Windows
//! there is nothing to wait for, and a window whose handler cannot be attached is not kept.

use std::sync::{Mutex, OnceLock};

use tauri::Url;
use tokio::sync::watch;

/// Applied by WebKit to a URL it has already canonicalised — host lowercased, percent-decoded and
/// IDNA-mapped — and `url-filter` is case-insensitive unless told otherwise. `[.@]` is a label
/// boundary, or the end of userinfo. The dialect has no alternation, and `[^/]` keeps the match
/// inside the authority.
#[cfg(any(target_os = "macos", test))]
const RULES: &str = r#"[{"trigger":{"url-filter":"^https?://([^/]*[.@])?xn--","resource-type":["document"]},"action":{"type":"block"}}]"#;
#[cfg(target_os = "macos")]
// The product's own name for the list in WebKit's store, from `brand.json` (design §8).
const RULE_LIST_IDENTIFIER: &str = concat!(env!("BRAND_SLUG"), "-desktop-block-xn-hosts-v1");
/// A completion handler that never fires must not leave the app waiting for ever.
#[cfg(target_os = "macos")]
const COMPILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Status {
    Pending,
    Ready,
    Failed(String),
}

fn status() -> &'static watch::Sender<Status> {
    static STATUS: OnceLock<watch::Sender<Status>> = OnceLock::new();
    STATUS.get_or_init(|| watch::channel(Status::Pending).0)
}

const PENDING_MESSAGE: &str = "보안 필터를 준비하는 중입니다. 잠시 후 다시 시도해 주세요.";

/// Run once, when the status stops being pending.
type OnSettled = Box<dyn FnOnce(&tauri::AppHandle) + Send>;

fn on_settled() -> &'static Mutex<Option<OnSettled>> {
    static ON_SETTLED: Mutex<Option<OnSettled>> = Mutex::new(None);
    &ON_SETTLED
}

/// Moves the status on once. A result arriving after the timeout is ignored: windows have already
/// been built without the list by then, and letting them connect would be the hole this closes.
fn settle(app: &tauri::AppHandle, next: Status) {
    let moved = status().send_if_modified(|current| {
        if *current == Status::Pending {
            *current = next;
            true
        } else {
            false
        }
    });
    if moved {
        if let Some(callback) = on_settled().lock().ok().and_then(|mut slot| slot.take()) {
            callback(app);
        }
    }
}

/// Starts compiling the list. `then` runs on the main thread once there is an answer, either way.
/// Called on the main thread, from `setup`.
pub fn start(app: &tauri::AppHandle, then: impl FnOnce(&tauri::AppHandle) + Send + 'static) {
    #[cfg(target_os = "macos")]
    start_with_rules(app, RULES, then);
    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(mut slot) = on_settled().lock() {
            *slot = Some(Box::new(then));
        }
        settle(app, Status::Ready);
    }
}

/// `start` with the rules spelled out, which is how the failure path gets exercised against WebKit.
#[cfg(target_os = "macos")]
pub fn start_with_rules(
    app: &tauri::AppHandle,
    rules: &str,
    then: impl FnOnce(&tauri::AppHandle) + Send + 'static,
) {
    if let Ok(mut slot) = on_settled().lock() {
        *slot = Some(Box::new(then));
    }
    macos::compile(app.clone(), rules);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(COMPILE_TIMEOUT).await;
        let inner = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            settle(&inner, Status::Failed("컴파일이 끝나지 않았습니다".to_string()));
        });
    });
}

/// Whether the list is still being compiled, in which case no window may be built.
pub fn is_pending() -> bool {
    *status().borrow() == Status::Pending
}

/// Why remote pages are refused for this run, if they are.
pub fn failure() -> Option<String> {
    failure_of(&status().borrow())
}

fn failure_of(status: &Status) -> Option<String> {
    match status {
        Status::Failed(reason) => Some(format!(
            "보안 필터를 준비하지 못해 서버에 연결할 수 없습니다 ({reason}). 앱을 다시 실행해 주세요."
        )),
        _ => None,
    }
}

/// Waits for the list, for anything about to load a remote page. Never on the main thread.
pub async fn ready() -> Result<(), String> {
    let mut changes = status().subscribe();
    let _ = changes.wait_for(|s| *s != Status::Pending).await;
    match failure() {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// The same for a caller that cannot wait: a page asking for this already has its answer.
pub fn check() -> Result<(), String> {
    answer_of(&status().borrow())
}

/// May something remote load, as of this status? Pending and failed are both no.
fn answer_of(status: &Status) -> Result<(), String> {
    match status {
        Status::Pending => Err(PENDING_MESSAGE.to_string()),
        Status::Ready => Ok(()),
        Status::Failed(_) => Err(failure_of(status).unwrap_or_default()),
    }
}

/// Whether the filter would stop this URL's host. Only where a filter exists: elsewhere nothing
/// blocks these hosts, and refusing a valid domain would protect nobody.
pub fn blocks_host(url: &Url) -> bool {
    cfg!(any(target_os = "macos", windows)) && host_has_xn_label(url)
}

fn host_has_xn_label(url: &Url) -> bool {
    url.host_str()
        .unwrap_or_default()
        .split('.')
        .any(|label| label.starts_with("xn--"))
}

/// What a person trying to connect to such a server is told.
pub fn blocked_host_message(url: &Url) -> String {
    format!(
        "국제화 도메인(한글 도메인 등, xn--)은 앱 창에서 열 수 없습니다: {}. 앱을 멈출 수 있는 보안 문제가 있어 차단했습니다. 이 서버는 웹 브라우저에서 사용해 주세요.",
        url.host_str().unwrap_or_default()
    )
}

/// `RULES`' `url-filter`, for a webview that has no rule lists. Works on the string, because a URL
/// worth stopping is one `Url::parse` refuses. `[^/]*` is the authority and `[.@]` a label boundary or
/// the end of userinfo, so the prefix counts at the start of the authority or straight after either.
/// That also stops a username starting `xn--`, as the rule does: nothing there can reach the panic,
/// and the two filters saying the same is worth more than letting it through.
#[cfg(any(windows, test))]
fn uri_is_blocked(uri: &str) -> bool {
    let uri = uri.to_ascii_lowercase();
    let Some(rest) = uri.strip_prefix("http://").or_else(|| uri.strip_prefix("https://")) else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    authority.starts_with("xn--") || authority.contains(".xn--") || authority.contains("@xn--")
}

/// Puts the filter on a new window's webview. Returns once it is on, on either side of the main
/// thread: `with_webview` runs inline there and is queued from anywhere else, ahead of any navigation
/// the caller asks for afterwards.
#[cfg(windows)]
pub fn attach(window: &tauri::WebviewWindow) -> Result<(), String> {
    use webview2_com::{take_pwstr, NavigationStartingEventHandler};
    use windows::core::PWSTR;

    let (tx, rx) = std::sync::mpsc::channel();
    window
        .with_webview(move |webview| {
            let handler = NavigationStartingEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut uri = PWSTR::null();
                // SAFETY: WebView2 fills in a string the caller owns, which `take_pwstr` frees. One it
                // cannot read is one nobody has checked.
                let blocked = unsafe { args.Uri(&mut uri) }
                    .map(|_| uri_is_blocked(&take_pwstr(uri)))
                    .unwrap_or(true);
                if blocked {
                    // SAFETY: on the thread WebView2 called this handler on.
                    unsafe { args.SetCancel(true)? };
                }
                Ok(())
            }));
            let mut token = 0;
            // SAFETY: on the main thread, where `with_webview` runs this.
            let attached = unsafe {
                webview
                    .controller()
                    .CoreWebView2()
                    .and_then(|core| core.add_NavigationStarting(&handler, &mut token))
            };
            let _ = tx.send(attached.map_err(|e| e.to_string()));
        })
        .map_err(|e| format!("보안 필터를 붙이지 못했습니다: {e}"))?;
    rx.recv()
        .map_err(|e| format!("보안 필터를 붙이지 못했습니다: {e}"))?
        .map_err(|e| format!("보안 필터를 붙이지 못했습니다: {e}"))
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::MainThreadMarker;
    use objc2_foundation::{NSError, NSString};
    use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore, WKWebViewConfiguration};

    use super::{settle, Status, RULE_LIST_IDENTIFIER};

    thread_local! {
        /// The compiled list. WebKit objects stay on the main thread, which is the only place it is
        /// written and read.
        static RULE_LIST: RefCell<Option<Retained<WKContentRuleList>>> = const { RefCell::new(None) };
    }

    pub fn compile(app: tauri::AppHandle, rules: &str) {
        let Some(mtm) = MainThreadMarker::new() else {
            settle(&app, Status::Failed("메인 스레드가 아닙니다".to_string()));
            return;
        };
        // SAFETY: on the main thread, as the marker proves.
        let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(mtm) }) else {
            settle(&app, Status::Failed("규칙 저장소를 열 수 없습니다".to_string()));
            return;
        };
        let handler = RcBlock::new(move |list: *mut WKContentRuleList, error: *mut NSError| {
            // SAFETY: WebKit hands over a valid object or nil for each.
            let list = unsafe { Retained::retain(list) };
            let error = unsafe { error.as_ref() };
            let next = match (list, MainThreadMarker::new()) {
                (Some(list), Some(_)) => {
                    RULE_LIST.with(|slot| *slot.borrow_mut() = Some(list));
                    Status::Ready
                }
                (Some(_), None) => Status::Failed("메인 스레드가 아닙니다".to_string()),
                (None, _) => Status::Failed(
                    error
                        .map(|e| e.localizedDescription().to_string())
                        .unwrap_or_else(|| "알 수 없는 오류".to_string()),
                ),
            };
            settle(&app, next);
        });
        let identifier = NSString::from_str(RULE_LIST_IDENTIFIER);
        let rules = NSString::from_str(rules);
        // SAFETY: on the main thread; WebKit copies the block.
        unsafe {
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&identifier),
                Some(&rules),
                Some(&handler),
            );
        }
    }

    /// A new configuration carrying the list, or None when there is no list to carry.
    ///
    /// New for each window: wry registers its URL scheme handlers on the configuration it is given,
    /// and skips any already there, so a shared one would leave a later window with an earlier
    /// window's handlers. A fresh one is what wry would have made for itself, except that it leaves
    /// the data store as the configuration has it — the default store, the same one it would set.
    pub fn new_configuration(mtm: MainThreadMarker) -> Option<Retained<WKWebViewConfiguration>> {
        RULE_LIST.with(|slot| {
            let slot = slot.borrow();
            let list = slot.as_ref()?;
            // SAFETY: on the main thread, as the marker proves.
            unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                config.userContentController().addContentRuleList(list);
                Some(config)
            }
        })
    }
}

/// The configuration a shell window is built with: Err while the list is pending, None if it failed
/// (so a window on the local picker only), otherwise a new one carrying the list.
#[cfg(target_os = "macos")]
pub fn window_configuration(
    mtm: objc2::MainThreadMarker,
) -> Result<Option<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>>, String> {
    if is_pending() {
        return Err(PENDING_MESSAGE.to_string());
    }
    if failure().is_some() {
        return Ok(None);
    }
    macos::new_configuration(mtm)
        .map(Some)
        .ok_or_else(|| "보안 필터를 찾을 수 없습니다".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(u: &str) -> Url {
        Url::parse(u).unwrap()
    }

    /// Reads a host label by label, so neither a look-alike nor another part of the URL counts.
    #[test]
    fn an_xn_label_is_found_only_in_the_host() {
        for hit in [
            "https://xn--bj0bj06e.kr/",
            "https://a.xn--bj0bj06e.kr/x",
            "https://user:pw@xn--bj0bj06e.kr:8443/",
            "https://한글.kr/",
        ] {
            assert!(host_has_xn_label(&url(hit)), "{hit}");
        }
        for miss in [
            "https://issue.example.com/",
            "https://plainxn--a.example.com/",
            "https://a-xn--b.example.com/",
            "https://issue.example.com/xn--a",
            "https://issue.example.com/?h=.xn--a",
            "https://xn--a:pw@issue.example.com/",
            "http://localhost:5173/",
        ] {
            assert!(!host_has_xn_label(&url(miss)), "{miss}");
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", windows))]
    fn the_filter_covers_what_the_rule_blocks_and_nothing_else() {
        assert!(blocks_host(&url("https://xn--bj0bj06e.kr/")));
        assert!(!blocks_host(&url("https://issue.example.com/xn--a")));
    }

    /// The same URLs the rule's `url-filter` stops, as WebView2 hands them over. Most of these are
    /// what `Url::parse` refuses, so the test has to be on strings too.
    #[test]
    fn the_uri_test_says_what_the_rule_says() {
        for hit in [
            "http://xn--a.localhost/",
            "http://xn--a.localhost:18400/page",
            "https://xn--bj0bj06e.kr/",
            "http://a.xn--b.localhost/",
            "http://a.b.xn--c/",
            "HTTP://XN--A.LOCALHOST/",
            "http://user@xn--a.localhost/",
            "http://user:pw@xn--a.localhost:8443/",
            "http://user:pw@a.xn--b.localhost/",
            "http://xn--a:pw@issue.example.com/",
            "http://a.xn--b@issue.example.com/",
        ] {
            assert!(uri_is_blocked(hit), "{hit}");
        }
        for miss in [
            "http://foo.localhost/",
            "http://10.211.55.2:5173/",
            "https://issue.example.com/xn--a",
            "https://issue.example.com/a.xn--b",
            "https://issue.example.com/?h=.xn--a",
            "https://issue.example.com/#.xn--a",
            "https://plainxn--a.example.com/",
            "https://a-xn--b.example.com/",
            "http://user@issue.example.com/",
            "http://tauri.localhost/home.html",
            "http://tauri.localhost/standalone.html",
            "about:blank",
            "blob:http://xn--a.localhost/uuid",
            "data:text/html,http://xn--a.localhost/",
            "ftp://xn--a.localhost/",
            "",
        ] {
            assert!(!uri_is_blocked(miss), "{miss}");
        }
    }

    /// The rule is JSON WebKit parses at runtime, so its shape is held here where a test can see it.
    /// Whether WebKit accepts it and what it stops takes WebKit itself: during IST-86-3 this file was
    /// run in a throwaway app against main frames, iframes, redirects and each spelling of the host.
    #[test]
    fn the_rule_blocks_documents_only() {
        let rules: serde_json::Value = serde_json::from_str(RULES).unwrap();
        let rule = &rules[0];
        assert_eq!(rules.as_array().unwrap().len(), 1);
        assert_eq!(rule["trigger"]["url-filter"], "^https?://([^/]*[.@])?xn--");
        assert_eq!(rule["trigger"]["resource-type"], serde_json::json!(["document"]));
        assert_eq!(rule["action"]["type"], "block");
    }

    /// Fail closed: only a finished, successful compile lets anything remote load.
    #[test]
    fn only_a_ready_list_lets_anything_remote_load() {
        assert!(answer_of(&Status::Pending).is_err());
        assert!(answer_of(&Status::Ready).is_ok());
        let failed = Status::Failed("x".to_string());
        assert!(answer_of(&failed).unwrap_err().contains('x'));
        assert_eq!(failure_of(&Status::Pending), None);
        assert_eq!(failure_of(&Status::Ready), None);
        assert!(failure_of(&failed).is_some());
    }

    #[test]
    fn the_message_names_the_host_in_ascii() {
        let message = blocked_host_message(&url("https://한글.kr/"));
        assert!(message.contains("xn--bj0bj06e.kr"), "{message}");
    }
}
