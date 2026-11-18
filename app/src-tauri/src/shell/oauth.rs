// Ported from desktop/src-tauri/src/oauth.rs @ 3d96d285
//
//! System-browser sign-in for the app windows (RFC 8252, IST-86-4).
//!
//! Signing in inside the webview does not work: an embedded WKWebView/WebView2 exposes no platform
//! authenticator, and Google blocks embedded user agents. So the window opens the system browser
//! and the result comes back over the `sitk://oauth` deep link. Neither provider redirects to a
//! custom scheme, so the round trip goes through the web app: `<server>/oauth` (Google) and
//! `<server>/oauth/slack` bounce a `sitk_`-prefixed state to `sitk://oauth`
//! (`web/src/views/LoginView.vue`). The exchange happens on the API server, which holds the client
//! secret. Google adds PKCE; Slack's OpenID Connect has none — a handler that intercepted
//! `sitk://` could take a Slack code and exchange it (accepted for now, U6).
//!
//! Changed from the original:
//!
//! - **The caller's origin is the committed document's**, not `WKWebView.URL`, which moves ahead of
//!   the document during a navigation (the IST-86-3 finding). The commands are in
//!   `window_login::GATED_COMMANDS`, so only that document can start one.
//! - **A result goes back only to the document that asked**: the flow is bound to the window label,
//!   its epoch and its origin, and a code is not returned once any of them has changed.
//! - **A cancel cancels its own window's flow**, not every flow in the app.
//! - No managed state: the deep-link bus and the cancel signal are process-wide statics.

use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::Url;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::broadcast;

use super::window_login::CommittedDocument;
use super::{servers, window_login};

/// The deep-link action the web app bounces the code to.
pub const OAUTH_ACTION: &str = "oauth";

const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const SLACK_AUTH_ENDPOINT: &str = "https://slack.com/openid/connect/authorize";
const SCOPE: &str = "openid email profile";
const APP_SCHEME: &str = "sitk";
/// Marks a state value as a desktop sign-in, so the web relay knows to bounce it.
const STATE_PREFIX: &str = "sitk_";
/// How long to wait for the browser round trip before giving up.
const REDIRECT_TIMEOUT: Duration = Duration::from_secs(300);
const CANCELLED: &str = "로그인을 취소했습니다";

/// `sitk://oauth` links as they arrive.
fn links() -> &'static broadcast::Sender<String> {
    static BUS: OnceLock<broadcast::Sender<String>> = OnceLock::new();
    BUS.get_or_init(|| broadcast::channel(16).0)
}

/// Window labels whose sign-in was cancelled.
fn cancels() -> &'static broadcast::Sender<String> {
    static BUS: OnceLock<broadcast::Sender<String>> = OnceLock::new();
    BUS.get_or_init(|| broadcast::channel(4).0)
}

/// Hands an incoming `sitk://oauth` link to whichever sign-in is waiting for its state.
pub fn deliver(url: &str) {
    let _ = links().send(url.to_string());
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleAuthCode {
    pub code: String,
    pub code_verifier: String,
    /// Echoed back because the token exchange must repeat the exact redirect_uri.
    pub redirect_uri: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlackAuthCode {
    pub code: String,
    pub redirect_uri: String,
}

/// PKCE verifier — unreserved characters only, 43..128 long (RFC 7636).
fn random_verifier() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn challenge_of(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn checked_client_id(client_id: &str, provider: &str) -> Result<String, String> {
    let id = client_id.trim();
    if id.is_empty() {
        return Err(format!("{provider} 클라이언트 ID가 없습니다"));
    }
    Ok(id.to_string())
}

/// Where the provider sends the code back: on the server the calling document is on, and nowhere
/// else — the page names it, and the page is remote.
fn checked_redirect_uri(redirect_uri: &str, caller_origin: &str) -> Result<String, String> {
    let uri = redirect_uri.trim();
    let parsed = Url::parse(uri).map_err(|_| "리디렉션 주소가 올바르지 않습니다".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("리디렉션 주소가 올바르지 않습니다".to_string());
    }
    if parsed.origin().ascii_serialization() != caller_origin {
        return Err("리디렉션 주소가 접속한 서버와 다릅니다".to_string());
    }
    Ok(uri.to_string())
}

/// The document that passed the gate, which the flow is bound to. Only a server window's.
fn caller_document(
    window: &tauri::WebviewWindow,
    document: &CommittedDocument,
) -> Result<(String, u64), String> {
    if !servers::is_server_window(window.label()) {
        return Err("접속한 서버 창에서만 로그인할 수 있습니다".to_string());
    }
    Ok(document.pair())
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Opens Google's consent screen in the system browser and waits for the `sitk://` hand-off.
#[tauri::command]
pub async fn start_google_oauth(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
    client_id: String,
    redirect_uri: String,
) -> Result<GoogleAuthCode, String> {
    let document = caller_document(&window, &document)?;
    let client_id = checked_client_id(&client_id, "Google")?;
    let redirect_uri = checked_redirect_uri(&redirect_uri, &document.0)?;
    let verifier = random_verifier();
    let state = format!("{STATE_PREFIX}{}", uuid::Uuid::new_v4().simple());
    let auth_url = format!(
        "{AUTH_ENDPOINT}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}&code_challenge_method=S256&state={}&prompt=select_account",
        urlencode(&client_id),
        urlencode(&redirect_uri),
        urlencode(SCOPE),
        challenge_of(&verifier),
        urlencode(&state),
    );
    let code = browser_round_trip(&app, &window, document, auth_url, &state).await?;
    Ok(GoogleAuthCode {
        code,
        code_verifier: verifier,
        redirect_uri,
    })
}

/// Opens Slack's consent screen in the system browser and waits for the `sitk://` hand-off.
#[tauri::command]
pub async fn start_slack_oauth(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
    client_id: String,
    redirect_uri: String,
) -> Result<SlackAuthCode, String> {
    let document = caller_document(&window, &document)?;
    let client_id = checked_client_id(&client_id, "Slack")?;
    let redirect_uri = checked_redirect_uri(&redirect_uri, &document.0)?;
    let state = format!("{STATE_PREFIX}{}", uuid::Uuid::new_v4().simple());
    let auth_url = format!(
        "{SLACK_AUTH_ENDPOINT}?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}",
        urlencode(&client_id),
        urlencode(&redirect_uri),
        urlencode(SCOPE),
        urlencode(&state),
    );
    let code = browser_round_trip(&app, &window, document, auth_url, &state).await?;
    Ok(SlackAuthCode { code, redirect_uri })
}

/// Stops waiting for this window's sign-in. Nothing waiting is not a failure.
#[tauri::command]
pub fn cancel_oauth(window: tauri::WebviewWindow) {
    let _ = cancels().send(window.label().to_string());
}

async fn browser_round_trip(
    app: &tauri::AppHandle,
    window: &tauri::WebviewWindow,
    document: (String, u64),
    auth_url: String,
    state: &str,
) -> Result<String, String> {
    // Subscribed before the browser opens: a fast sign-in could otherwise land first.
    let mut incoming = links().subscribe();
    let mut cancelled = cancels().subscribe();
    let label = window.label().to_string();

    app.opener()
        .open_url(auth_url, None::<&str>)
        .map_err(|e| format!("브라우저를 열 수 없습니다: {e}"))?;

    let own_cancel = async {
        loop {
            match cancelled.recv().await {
                Ok(from) if from == label => return,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    };
    let code = tokio::select! {
        waited = tokio::time::timeout(REDIRECT_TIMEOUT, await_code(&mut incoming, state)) => {
            waited.map_err(|_| "로그인 대기 시간이 초과되었습니다".to_string())??
        }
        _ = own_cancel => return Err(CANCELLED.to_string()),
    };

    // Only to the document that asked: a window that navigated or signed out meanwhile is
    // somebody else's page now.
    if window_login::current_document(&label) != Some(document) {
        return Err("로그인을 시작한 화면이 바뀌었습니다".to_string());
    }
    let _ = window.unminimize();
    let _ = window.set_focus();
    Ok(code)
}

/// Consumes links until one carries this sign-in's state. Anything else is ignored.
async fn await_code(links: &mut broadcast::Receiver<String>, state: &str) -> Result<String, String> {
    loop {
        let raw = match links.recv().await {
            Ok(url) => url,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => {
                return Err("딥링크 수신이 중단되었습니다".to_string())
            }
        };
        if let Some(found) = code_for(&raw, state) {
            return found;
        }
    }
}

/// The outcome a `sitk://oauth` link carries for `state`, or none when it is not this sign-in's.
fn code_for(raw: &str, state: &str) -> Option<Result<String, String>> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != APP_SCHEME {
        return None;
    }
    let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
    if params.get("state").map(|s| s.as_ref()) != Some(state) {
        return None;
    }
    if let Some(err) = params.get("error") {
        return Some(Err(format!("로그인이 취소되었거나 실패했습니다: {err}")));
    }
    Some(
        params
            .get("code")
            .map(|c| c.to_string())
            .ok_or_else(|| "인가 코드를 받지 못했습니다".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_redirect_target_has_to_be_the_server_the_document_is_on() {
        let here = "https://issue.example.com";
        assert!(checked_redirect_uri("https://issue.example.com/oauth", here).is_ok());
        assert!(checked_redirect_uri("https://issue.example.com/oauth/slack", here).is_ok());
        assert!(checked_redirect_uri("https://evil.example.net/cb", here).is_err());
        assert!(checked_redirect_uri("http://issue.example.com/oauth", here).is_err());
        assert!(checked_redirect_uri("https://issue.example.com:8443/oauth", here).is_err());
        assert!(checked_redirect_uri("sitk://oauth", here).is_err());
        assert!(checked_redirect_uri("javascript:alert(1)", here).is_err());
        assert!(checked_redirect_uri("", here).is_err());
        let local = "http://127.0.0.1:4100";
        assert!(checked_redirect_uri("http://127.0.0.1:4100/oauth", local).is_ok());
        assert!(checked_redirect_uri("http://127.0.0.1:4000/oauth", local).is_err());
    }

    #[test]
    fn only_the_link_with_this_sign_ins_state_answers_it() {
        let state = "sitk_abc";
        assert_eq!(code_for("sitk://oauth?state=sitk_abc&code=c1", state), Some(Ok("c1".into())));
        assert_eq!(code_for("sitk://oauth?state=sitk_other&code=c1", state), None);
        assert_eq!(code_for("sitk-relay://oauth?state=sitk_abc&code=c1", state), None);
        assert!(matches!(code_for("sitk://oauth?state=sitk_abc&error=access_denied", state), Some(Err(_))));
        assert!(matches!(code_for("sitk://oauth?state=sitk_abc", state), Some(Err(_))));
    }

    #[test]
    fn the_pkce_challenge_is_s256_of_a_long_verifier() {
        let verifier = random_verifier();
        assert!((43..=128).contains(&verifier.len()));
        assert_eq!(challenge_of(verifier.as_str()).len(), 43);
    }
}
