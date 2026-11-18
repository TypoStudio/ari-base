//! The wording of the two native windows pairing puts up (RLY-2-4, design §6 steps 2–3).
//!
//! Separate from the flow so that what the user reads is in one place and can be read without
//! following the protocol. Two rules shape every line here:
//!
//! - **Verbatim, never a paraphrase.** `NativeConfirm::detail` shows the exact address and the
//!   exact code. A summary the user cannot check is a summary they cannot refuse.
//! - **Which server is asking** is always named (D8). "고객사 서버가 요청함" and "로컬 도커가 요청함" are
//!   not the same question, and the app is connected to both at once.

use crate::runtime::{NativeConfirm, NativeConfirmKind};

use super::pairing::PairingView;

/// Who the pairing belongs to, as a line a person can check.
///
/// This window is the app's **only** sign-in confirmation — answering it is what puts this computer
/// in front of that account — so the account has to be named well enough for a person to recognise.
///
/// The display name and a **masked** address are what the pairing gives (RLY-4-11, D3): in this
/// product a `userId` *is* an e-mail, and the route this comes from answers a caller with no
/// credential, so it stopped sending the address in the clear. The real one arrives afterwards with
/// the result, which is only handed to the proposer a human approved — too late for this window, and
/// that is the right trade: `hong***@example.com` is enough to recognise an account and not enough
/// to harvest one.
fn account_label(view: &PairingView) -> String {
    let named = [view.user_name.as_deref(), view.user_email.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if named.is_empty() {
        "(알 수 없음)".to_string()
    } else {
        named
    }
}

/// A server address this app has never connected to. Design §6 step 2: "앱이 새 서버를 접속할
/// 때는 정확한 주소를 네이티브에서 확인한다" — the address is shown by itself, because a page on
/// that server is what asked, and it must not be able to add itself.
pub fn new_server(deployment_id: &str) -> NativeConfirm {
    NativeConfirm {
        kind: NativeConfirmKind::NewServerAddress,
        deployment_id: deployment_id.to_string(),
        summary: "새 서버에 연결할까요?".to_string(),
        detail: format!(
            "처음 보는 주소입니다. 이 주소가 맞는지 확인하세요.\n\n{deployment_id}\n\n\
             연결하면 이 서버의 계정으로 이 컴퓨터에서 에이전트를 실행할 수 있게 됩니다."
        ),
    }
}

/// The first registration of this computer for one `(server, account)` from an app window
/// (IST-86-4). Rows the confirm window lays out; the server named is the window's committed origin
/// and the account is what the server said the window's token is.
pub fn window_enrollment(deployment_id: &str, account: &str) -> NativeConfirm {
    NativeConfirm {
        kind: NativeConfirmKind::WindowEnrollment,
        deployment_id: deployment_id.to_string(),
        summary: format!("이 컴퓨터를 {deployment_id} 의 {account} 에 연결할까요?"),
        detail: format!(
            "서버\t{deployment_id}\n계정\t{account}\n\
             연결하면 이 서버의 이 계정으로 이 컴퓨터에서 에이전트를 실행할 수 있게 됩니다. \
             이 서버를 믿을 수 있을 때만 연결하세요."
        ),
    }
}

/// The pairing window. The confirm code is the whole point: the user compares this window with the
/// browser, and the same value is bound into the signature the app is about to make, so a code
/// that matches means the browser being paired is the one on screen.
///
/// Since RLY-4-4 (condition C3) the code is **derived here**, not handed over by the server — six
/// digits of `SHA-256` over this pairing and *both* public keys
/// (`crypto::device_identity::sas_code`). That is what makes the comparison mean something: the
/// browser computes the same number from the key it actually holds, so a deployment server that
/// substituted one of the keys produces two different numbers and the user is the one who notices.
/// The two fingerprints below it say *which* key differs, which a bare mismatch cannot.
pub fn browser_pairing(
    deployment_id: &str,
    view: &PairingView,
    confirm_code: &str,
    browser_fingerprint: &str,
    device_fingerprint: &str,
) -> NativeConfirm {
    let account = account_label(view);
    let org = view.org_id.as_deref().unwrap_or("(알 수 없음)");
    NativeConfirm {
        kind: NativeConfirmKind::BrowserPairing {
            confirm_code: confirm_code.to_string(),
        },
        deployment_id: deployment_id.to_string(),
        summary: format!("브라우저 연결 확인 코드 {confirm_code}"),
        detail: format!(
            "브라우저 화면의 코드와 아래 코드가 같은지 확인하세요. 다르면 거부하세요 — \
             서버가 다른 브라우저의 키를 넣으려 한 것입니다.\n\n\
             확인 코드      {confirm_code}\n\
             서버           {deployment_id}\n\
             계정           {account}\n\
             조직           {org}\n\
             브라우저 키    {browser_key}\n\
             브라우저 키 지문 {browser_fingerprint}\n\
             이 컴퓨터 키 지문 {device_fingerprint}\n\n\
             연결을 허용하면 이 브라우저가 이 컴퓨터의 에이전트에 명령을 보낼 수 있습니다. \
             이 컴퓨터는 위 계정으로 이 서버의 이슈를 읽고 쓰게 됩니다. \
             연결 자체가 조직 권한을 주지는 않습니다.",
            browser_key = view.browser_key_id,
        ),
    }
}

/// The same window for a browser joining a machine that is already paired (design §7.2, second
/// paragraph: "신규 브라우저는 계정 로그인 외에 대상 앱에서 연결을 승인받아야 한다").
///
/// A separate wording rather than a flag, because the question is a different one. The first
/// browser's window asks "may this browser drive this computer at all"; this one asks "may *another*
/// browser join", and the answer depends on what is already approved — so the browsers already
/// trusted are listed by name. A user who is shown "이미 승인된 브라우저: Chrome · macOS" and did not
/// expect a second one has the information to refuse.
pub fn new_browser(
    deployment_id: &str,
    view: &PairingView,
    confirm_code: &str,
    browser_fingerprint: &str,
    device_fingerprint: &str,
    existing: &[String],
) -> NativeConfirm {
    let account = account_label(view);
    let already = if existing.is_empty() {
        "(없음)".to_string()
    } else {
        existing.join(", ")
    };
    NativeConfirm {
        kind: NativeConfirmKind::BrowserPairing {
            confirm_code: confirm_code.to_string(),
        },
        deployment_id: deployment_id.to_string(),
        summary: format!("새 브라우저 승인 — 확인 코드 {confirm_code}"),
        detail: format!(
            "이 컴퓨터에 이미 승인된 브라우저가 있습니다. 새 브라우저를 추가로 승인할까요?\n\
             브라우저 화면의 코드와 아래 코드가 같은지 확인하세요. 다르면 거부하세요.\n\n\
             확인 코드      {confirm_code}\n\
             서버           {deployment_id}\n\
             계정           {account}\n\
             새 브라우저 키  {browser_key}\n\
             브라우저 키 지문 {browser_fingerprint}\n\
             이 컴퓨터 키 지문 {device_fingerprint}\n\
             이미 승인된 브라우저 {already}\n\n\
             승인하면 이 브라우저도 이 컴퓨터의 에이전트에 명령을 보낼 수 있습니다. \
             과거 기록을 함께 열어 줄지는 다음 창에서 선택합니다.",
            browser_key = view.browser_key_id,
        ),
    }
}

/// The second half of approving a new browser: how far back it may read (design §7.2 — "신규
/// 브라우저에 과거 기록을 열어 줄 때는 앱이 별도로 승인한 범위의 키만 전달한다").
///
/// A separate window rather than a checkbox because [`NativeUi`](crate::runtime::NativeUi) has
/// exactly three answers and no widgets, and because the two questions are genuinely different: the
/// first is "is this browser who it says it is", which the SAS settles, and this one is a policy
/// choice the user makes about their own history. **Denied and Unavailable both mean the narrow
/// scope**, so a window nobody could answer grants less rather than more.
pub fn past_records(
    deployment_id: &str,
    browser_key_id: &str,
    conversations: usize,
) -> NativeConfirm {
    NativeConfirm {
        kind: NativeConfirmKind::BrowserPairing {
            // Not a code: the browser has already been confirmed by the window before this one.
            confirm_code: String::new(),
        },
        deployment_id: deployment_id.to_string(),
        summary: "이 브라우저에 과거 기록도 열어 줄까요?".to_string(),
        detail: format!(
            "예를 누르면 공유 중인 대화의 모든 키 세대를 이 브라우저에 전달합니다. \
             아니오를 누르면 현재 세대만 전달하고, 그 이전에 올라간 내용은 이 브라우저에서 \
             열리지 않습니다.\n\n\
             서버           {deployment_id}\n\
             브라우저 키    {browser_key_id}\n\
             공유 중인 대화  {conversations}개\n\n\
             확실하지 않으면 아니오를 누르세요. 나중에 다시 승인할 수 있습니다."
        ),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> PairingView {
        PairingView {
            pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg".into(),
            browser_key_id: "brw_19CAqY3_VUp3r-nz-R9mxA".into(),
            browser_public_key: crate::crypto::keys::PublicJwk {
                kty: "EC".into(),
                crv: "P-256".into(),
                x: String::new(),
                y: String::new(),
            },
            expires_at: "2026-09-12T00:05:00.000Z".into(),
            deployment_origin: Some("https://issue.example-a.test".into()),
            org_id: Some("org_a".into()),
            user_name: Some("앨리스".into()),
            // Masked, because that is the form the unauthenticated read hands over (RLY-4-11, D3).
            user_email: Some("al***@example.test".into()),
            device_name: None,
        }
    }

    /// Answering this window is what puts this computer in front of that account, so the window has
    /// to name the account in a form the user can recognise — and, since RLY-4-11 (D3), without the
    /// address in the clear, because the route it comes from answers a caller with no credential.
    #[test]
    fn the_window_names_the_account_by_name_and_masked_address_and_never_in_the_clear() {
        let detail = browser_pairing(
            "https://issue.example-a.test",
            &view(),
            "048213",
            "AB12 CD34",
            "EF56 AB78",
        )
        .detail;
        assert!(detail.contains("앨리스 · al***@example.test"), "{detail}");
        // Whatever else this window grows, it renders what the pairing gave it — there is no path
        // here that could put an unmasked address on screen, because none arrives.
        assert!(!detail.contains("alice@example.test"), "{detail}");

        // A server that sends neither says so rather than showing an empty line.
        let mut bare = view();
        bare.user_name = None;
        bare.user_email = None;
        let detail = browser_pairing(
            "https://issue.example-a.test",
            &bare,
            "048213",
            "AB12 CD34",
            "EF56 AB78",
        )
        .detail;
        assert!(detail.contains("계정           (알 수 없음)"), "{detail}");
    }

    #[test]
    fn both_windows_name_the_server_and_show_the_value_being_approved() {
        let server = new_server("https://issue.example-a.test");
        assert_eq!(server.deployment_id, "https://issue.example-a.test");
        assert!(server.detail.contains("https://issue.example-a.test"));

        let pairing = browser_pairing(
            "https://issue.example-a.test",
            &view(),
            "048213",
            "AbCdEfGh",
            "IjKlMnOp",
        );
        assert_eq!(
            pairing.kind,
            NativeConfirmKind::BrowserPairing {
                confirm_code: "048213".into()
            }
        );
        // The code is in the title as well as the body: a window the user only glances at still
        // shows the one value they are being asked to compare.
        assert!(pairing.summary.contains("048213"));
        assert!(pairing.detail.contains("048213"));
        assert!(pairing.detail.contains("brw_19CAqY3_VUp3r-nz-R9mxA"));
        // The account by name and masked address — the id is not sent to an unauthenticated caller
        // any more (RLY-4-11, D3), and the organisation is an opaque handle rather than a person.
        assert!(pairing.detail.contains("앨리스 · al***@example.test"));
        assert!(pairing.detail.contains("org_a"));
        // RLY-4-4 / C3: both fingerprints, so a user who sees a mismatch can say which key moved.
        assert!(pairing.detail.contains("AbCdEfGh"));
        assert!(pairing.detail.contains("IjKlMnOp"));
    }

    #[test]
    fn the_new_browser_window_names_the_browsers_already_trusted() {
        let existing = vec!["Chrome · macOS".to_string(), "Safari".to_string()];
        let confirm = new_browser(
            "https://issue.example-a.test",
            &view(),
            "048213",
            "AbCdEfGh",
            "IjKlMnOp",
            &existing,
        );
        assert!(confirm.summary.contains("새 브라우저 승인"));
        assert!(confirm.summary.contains("048213"));
        assert!(confirm.detail.contains("Chrome · macOS"));
        assert!(confirm.detail.contains("Safari"));
        assert!(confirm.detail.contains("AbCdEfGh"));
        assert!(confirm.detail.contains("IjKlMnOp"));
        assert!(confirm.detail.contains("brw_19CAqY3_VUp3r-nz-R9mxA"));

        // An empty list reads honestly rather than as a missing line.
        let none = new_browser(
            "https://issue.example-a.test",
            &view(),
            "048213",
            "AbCdEfGh",
            "IjKlMnOp",
            &[],
        );
        assert!(none.detail.contains("(없음)"));
    }

    #[test]
    fn the_record_scope_window_defaults_the_user_towards_the_narrow_answer() {
        let confirm = past_records(
            "https://issue.example-a.test",
            "brw_19CAqY3_VUp3r-nz-R9mxA",
            4,
        );
        assert!(confirm.detail.contains("brw_19CAqY3_VUp3r-nz-R9mxA"));
        assert!(confirm.detail.contains("4개"));
        assert!(confirm.detail.contains("확실하지 않으면 아니오를 누르세요"));
    }

}
