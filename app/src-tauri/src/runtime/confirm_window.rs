//! The confirmation window: the app's own screen for the questions it must ask on this computer.
//!
//! These used to be `tauri-plugin-dialog` message boxes. An OS alert cannot lay anything out — the
//! six-digit code the user is asked to compare sat in a paragraph of grey text, the same size as
//! the sentence around it, which is the one thing on screen that has to be unmissable.
//!
//! So the question is handed to a real window running the same Vue app (and therefore the same
//! design tokens) as the settings screen, and the answer comes back through here. The OS dialog
//! stays as the fallback: a question that cannot be put on screen must not quietly become a yes —
//! `NativeDecision::Unavailable` and the caller refuses (design §8).
//!
//! One question at a time. These are all "a person is standing here deciding something"; two at
//! once would be two windows racing for the same person, so the second **waits its turn** — it does
//! not become an OS alert (RLY-5-83). Two different-looking approval boxes for the same kind of
//! decision is worse than a wait: people learn the shape of the window they are meant to trust, and
//! a second shape teaches them that any box will do. The alert survives for one case only, the one
//! it is actually needed for — a window that cannot be built at all, where the alternative is that
//! nothing on this computer can ever be approved again.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

use super::native::{NativeConfirm, NativeDecision};

/// The window's label. One at a time, so one label.
pub const LABEL: &str = "confirm";

/// How long the window may stay unanswered. Longer than anyone needs to compare six digits, short
/// enough that a forgotten window does not hold a pairing thread for the life of the app. A
/// timeout is a refusal, not an approval.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// What the window renders. Mirrors [`NativeConfirm`] plus the pieces the screen lays out on their
/// own — the code above all, which is the whole reason this is not an alert.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmView {
    /// Which question this is (S-30). The window sends it back with the answer, so a click meant for
    /// an earlier question can never decide the one that replaced it.
    pub id: u64,
    pub deployment_id: String,
    pub summary: String,
    pub detail: String,
    /// The six-digit comparison code, lifted out of `detail` so the window can give it its own
    /// line. `None` for questions that have no code (a new server address, a revocation).
    pub code: Option<String>,
    /// Whether this is the pairing question, which is the one with a code to compare.
    pub is_pairing: bool,
    /// An app window's first registration for a `(server, account)` (IST-86-4): the question is the
    /// summary, and the buttons read 연결 / 취소.
    pub is_window_enrollment: bool,
    /// A page asks to approve tools in a conversation (S-01): the summary is the question.
    pub is_elevation: bool,
}

struct Pending {
    /// Which question this is. The window is reused across questions, so a close event has to name
    /// the one it belonged to — see [`deny_if_current`] (RLY-5-80).
    id: u64,
    /// The server the question is about, so a newer pairing can replace an older one for the same
    /// one. See [`supersedes`].
    deployment_id: String,
    /// Whether this is a pairing question. Two of those for one server cannot both be live.
    is_pairing: bool,
    view: ConfirmView,
    answer: Sender<NativeDecision>,
}

/// Whether a new question replaces the one on screen (RLY-5-80).
///
/// **Only a pairing replacing a pairing for the same server.** A pairing ticket is one-use and
/// five minutes long, so when a second one arrives for the same server the first is already dead:
/// the browser that opened it has moved on (a reload, a second press of 이 컴퓨터 연결) and is
/// waiting on the new ticket. Leaving the stale question up held the single window, so the live
/// question fell back to the OS dialog — the user saw "새 디자인" once, then "구 디자인" on the
/// retry, and approving either one did not finish the pairing the browser was waiting for.
///
/// Every other question stands: a runner command line, a new server address and a trigger approval
/// are each about something the user started and none of them is invalidated by the next one.
fn supersedes(new_is_pairing: bool, new_deployment: &str, current: &Pending) -> bool {
    new_is_pairing && current.is_pairing && current.deployment_id == new_deployment
}

/// Numbers the questions. Only ever compared, never shown.
fn next_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn pending() -> &'static Mutex<Option<Pending>> {
    &slot().0
}

/// The question on screen, and the signal that it is over. The condvar is what lets a second
/// question wait for the window rather than be pushed into an OS alert (RLY-5-83).
fn slot() -> &'static (Mutex<Option<Pending>>, Condvar) {
    static SLOT: OnceLock<(Mutex<Option<Pending>>, Condvar)> = OnceLock::new();
    SLOT.get_or_init(|| (Mutex::new(None), Condvar::new()))
}

/// Wakes whoever is waiting for the window. Called wherever the slot is emptied.
fn slot_freed() {
    slot().1.notify_all();
}

/// How long a second question waits for the window before giving up on it. Shorter than
/// [`ANSWER_TIMEOUT`] on purpose: the caller behind it is usually a browser that is itself waiting,
/// and a wait nobody sees the end of is its own kind of failure. Giving up here falls back to the
/// OS alert, which is still an answer.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(120);

/// The question currently on screen, for the window to draw. `None` once it has been answered.
pub fn current() -> Option<ConfirmView> {
    pending()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|p| p.view.clone()))
}

/// Delivers the user's answer to question `id`, and only if it is still the one pending (S-30).
/// Ignored otherwise: a stray click on a window that has already been answered, or a late click
/// meant for the question before this one, decides nothing.
pub fn answer(id: u64, decision: NativeDecision) {
    let taken = pending()
        .lock()
        .ok()
        .and_then(|mut slot| match slot.as_ref() {
            Some(p) if p.id == id => slot.take(),
            _ => None,
        });
    if let Some(p) = taken {
        let _ = p.answer.send(decision);
    }
    slot_freed();
}

/// Denies **one particular** question, and only if it is still the one pending (RLY-5-80).
///
/// The close handler's path. The window is a singleton that outlives one question: when a pairing
/// is answered, `ask` closes the window, the close event fires — and by then a second question can
/// already have taken the slot. Answering “whatever is pending” there refused the next person's
/// question on their behalf, which is how one of two concurrent pairings came back
/// `사용자가 연결을 거부했습니다` without anybody pressing 거부.
fn deny_if_current(id: u64) {
    answer(id, NativeDecision::Denied);
}

/// The question for the window labelled `label` to draw. Only the confirmation window may read it
/// (S-30): the settings and log windows hold the same capability, and the question is not theirs.
pub fn current_for(label: &str) -> Result<Option<ConfirmView>, String> {
    only_the_confirm_window(label)?;
    Ok(current())
}

/// The answer from the window labelled `label` to question `id`. Refused from any window but the
/// confirmation window itself (S-30).
pub fn answer_from(label: &str, id: u64, decision: NativeDecision) -> Result<(), String> {
    only_the_confirm_window(label)?;
    answer(id, decision);
    Ok(())
}

fn only_the_confirm_window(label: &str) -> Result<(), String> {
    if label == LABEL {
        Ok(())
    } else {
        Err("확인 창에서만 답할 수 있습니다".to_string())
    }
}

/// Shows `req` in a window and waits for the answer.
///
/// Returns `None` when the window could not be used at all — no answer, and the caller should fall
/// back. A closed window or a timeout is a `Denied`, because neither is a yes.
pub fn ask(app: &AppHandle, req: &NativeConfirm) -> Option<NativeDecision> {
    let (tx, rx) = std::sync::mpsc::channel();
    let id = next_id();
    let view = view_of(id, req);
    {
        let (lock, free) = slot();
        let mut slot = lock.lock().ok()?;
        let deadline = Instant::now() + QUEUE_TIMEOUT;
        loop {
            match slot.as_ref() {
                None => break,
                // A newer pairing for the same server replaces the stale one rather than queueing
                // behind it (RLY-5-80): the ticket behind the old question is already dead.
                Some(current) if supersedes(view.is_pairing, &req.deployment_id, current) => {
                    if let Some(stale) = slot.take() {
                        let _ = stale.answer.send(NativeDecision::Denied);
                    }
                    break;
                }
                // Somebody is being asked something else. Wait for the window instead of opening a
                // different-looking box beside it (RLY-5-83).
                Some(_) => {
                    let left = deadline.checked_duration_since(Instant::now())?;
                    let (next, timeout) = free.wait_timeout(slot, left).ok()?;
                    slot = next;
                    if timeout.timed_out() && slot.is_some() {
                        // Still occupied after two minutes. The OS alert is the honest way out.
                        return None;
                    }
                }
            }
        }
        *slot = Some(Pending {
            id,
            deployment_id: req.deployment_id.clone(),
            is_pairing: view.is_pairing,
            view,
            answer: tx,
        });
    }

    if let Err(e) = open(app, id) {
        eprintln!("[relay] 확인 창을 열지 못했습니다: {e}");
        let _ = pending().lock().map(|mut slot| slot.take());
        slot_freed();
        return None;
    }

    let decision = wait(&rx);
    // Whether answered, closed or timed out, the question is over.
    let _ = pending().lock().map(|mut slot| slot.take());
    slot_freed();
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.close();
    }
    Some(decision)
}

/// Waits for an answer, treating a closed window and a timeout alike.
fn wait(rx: &Receiver<NativeDecision>) -> NativeDecision {
    match rx.recv_timeout(ANSWER_TIMEOUT) {
        Ok(decision) => decision,
        Err(RecvTimeoutError::Timeout) => {
            eprintln!("[relay] 확인 창이 시간 안에 답을 받지 못해 거부로 처리합니다");
            NativeDecision::Denied
        }
        // The sender is gone: the window was closed without an answer.
        Err(RecvTimeoutError::Disconnected) => NativeDecision::Denied,
    }
}

/// Creates the window on the main thread and waits to hear whether it worked.
///
/// `NativeUi::confirm` is deliberately blocking and runs on a worker, but macOS will not build a
/// window anywhere except the main thread — so the work is dispatched there and the outcome comes
/// back on a channel. Without the round trip a failure to open would be invisible and the caller
/// would wait out the timeout in front of an empty screen.
fn open(app: &AppHandle, id: u64) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(build(&handle, id).map_err(|e| e.to_string()));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "확인 창이 응답하지 않습니다".to_string())?
}

fn build(app: &AppHandle, id: u64) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html#confirm".into()))
        .title(concat!(env!("BRAND_PRODUCT_NAME"), " — 확인 필요"))
        // A starting size only: the page measures its own content and resizes (`fitToContent` in
        // `Confirm.vue`), because "새 주소를 허용할까요?" is two sentences while the pairing question
        // is a code card plus six rows. One fixed size has to guess the tallest, and then the short
        // question opens two thirds empty. The width is fixed on both sides — see `WIDTH` there.
        .inner_size(480.0, 420.0)
        .min_inner_size(400.0, 240.0)
        .resizable(true)
        // In front of the browser the user is comparing against; they are meant to be read together.
        .always_on_top(true)
        .center()
        .build()?;
    // Closing the window is an answer: `Denied`. Without this the pairing thread would sit on the
    // channel until the timeout with nothing on screen to explain why.
    //
    // For **this** question only (RLY-5-80). `ask` closes the window once it has its answer, and
    // this event arrives after that — by which time the next question may already be pending.
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
            deny_if_current(id);
        }
    });
    Ok(())
}

/// Pulls the comparison code out of the question so the window can show it by itself.
///
/// The code lives in `detail` as `확인 코드\t123456`, put there by `auth::confirm`. Parsed rather
/// than passed separately because `NativeConfirm` is what every caller builds and the OS-dialog
/// fallback has to keep rendering the same text.
fn view_of(id: u64, req: &NativeConfirm) -> ConfirmView {
    let code = req
        .detail
        .lines()
        .find_map(|line| line.strip_prefix("확인 코드"))
        .map(|rest| rest.trim().to_string())
        .filter(|code| !code.is_empty());
    ConfirmView {
        id,
        deployment_id: req.deployment_id.clone(),
        summary: req.summary.clone(),
        detail: req.detail.clone(),
        is_pairing: code.is_some(),
        is_window_enrollment: req.kind == crate::runtime::NativeConfirmKind::WindowEnrollment,
        is_elevation: matches!(req.kind, crate::runtime::NativeConfirmKind::Elevation { .. }),
        code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::native::NativeConfirmKind;

    /// The tests that touch the one global slot take turns, so one cannot answer another's question.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pending_question(deployment: &str) -> (u64, Receiver<NativeDecision>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id,
            deployment_id: deployment.into(),
            is_pairing: false,
            view: view_of(id, &req(&format!("주소\t{deployment}"))),
            answer: tx,
        });
        (id, rx)
    }

    fn req(detail: &str) -> NativeConfirm {
        NativeConfirm {
            kind: NativeConfirmKind::NewServerAddress,
            deployment_id: "http://localhost:5173".into(),
            summary: "요약".into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn the_code_is_lifted_out_so_the_window_can_show_it_alone() {
        // Exactly the shape `auth::confirm::browser_pairing` writes.
        let view = view_of(0, &req("확인 코드\t544854\n서버\thttp://localhost:5173"));

        assert_eq!(view.code.as_deref(), Some("544854"));
        assert!(view.is_pairing, "a question with a code is the pairing one");
        // And the full text survives, because the window shows both.
        assert!(view.detail.contains("서버"));
    }

    #[test]
    fn a_question_without_a_code_is_not_treated_as_a_pairing() {
        let view = view_of(0, &req("주소\thttp://localhost:5173"));

        assert_eq!(view.code, None);
        assert!(!view.is_pairing);
    }

    #[test]
    fn an_answer_with_nothing_pending_is_ignored_rather_than_panicking() {
        let _serial = serial();
        // A second click on a window that has already been answered.
        let id = next_id();
        answer(id, NativeDecision::Approved);
        answer(id, NativeDecision::Denied);
    }

    /// RLY-5-83. A second question waits for the window; it does not become an OS alert. The wait
    /// ends the moment the first is answered, which is what `slot_freed` signals.
    #[test]
    fn a_second_question_waits_for_the_window_and_wakes_when_it_frees() {
        let _serial = serial();
        let (first_tx, _first_rx) = std::sync::mpsc::channel();
        let first_id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id: first_id,
            deployment_id: "http://a.test".into(),
            is_pairing: false,
            view: view_of(0, &req("주소\thttp://a.test")),
            answer: first_tx,
        });

        // The waiter, in its own thread: it must not get the slot until the first is answered.
        let waiting = std::thread::spawn(|| {
            let (lock, free) = slot();
            let mut held = lock.lock().unwrap();
            let start = Instant::now();
            while held.is_some() {
                if start.elapsed() > Duration::from_secs(5) {
                    return false;
                }
                let (next, _) = free.wait_timeout(held, Duration::from_secs(5)).unwrap();
                held = next;
            }
            true
        });

        std::thread::sleep(Duration::from_millis(20));
        answer(first_id, NativeDecision::Approved);

        assert!(waiting.join().unwrap(), "the waiter was woken when the window freed");
        assert!(pending().lock().unwrap().is_none());
    }

    /// RLY-5-80. A second pairing for the same server is the live one — the ticket behind the first
    /// is one-use and the browser that opened it has moved on.
    #[test]
    fn a_newer_pairing_question_replaces_a_stale_one_but_nothing_else_does() {
        let pairing = |deployment: &str| Pending {
            id: next_id(),
            deployment_id: deployment.into(),
            is_pairing: true,
            view: view_of(0, &req("확인 코드\t123456")),
            answer: std::sync::mpsc::channel().0,
        };

        assert!(supersedes(true, "http://a.test", &pairing("http://a.test")));
        // Another server's pairing is another person's question.
        assert!(!supersedes(true, "http://b.test", &pairing("http://a.test")));
        // And a runner or a new-address question is not invalidated by a pairing arriving.
        let other = Pending {
            id: next_id(),
            deployment_id: "http://a.test".into(),
            is_pairing: false,
            view: view_of(0, &req("주소\thttp://a.test")),
            answer: std::sync::mpsc::channel().0,
        };
        assert!(!supersedes(true, "http://a.test", &other));
        assert!(!supersedes(false, "http://a.test", &pairing("http://a.test")));
    }

    /// RLY-5-80. Two pairings at once: the first takes the window, the second falls back to the OS
    /// dialog — and then closing the first window denied the second question, which reached the log
    /// as `pairing refused: 사용자가 연결을 거부했습니다` with nobody having pressed 거부.
    #[test]
    fn closing_one_window_does_not_answer_the_next_question() {
        let _serial = serial();
        let (first_tx, first_rx) = std::sync::mpsc::channel();
        let first_id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id: first_id,
            deployment_id: "http://a.test".into(),
            is_pairing: false,
            view: view_of(0, &req("주소\thttp://a.test")),
            answer: first_tx,
        });

        // The first question is answered the ordinary way, which empties the slot.
        answer(first_id, NativeDecision::Approved);
        assert_eq!(first_rx.recv().unwrap(), NativeDecision::Approved);

        // The second question arrives before the close event of the first window is delivered.
        let (second_tx, second_rx) = std::sync::mpsc::channel();
        let second_id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id: second_id,
            deployment_id: "http://b.test".into(),
            is_pairing: false,
            view: view_of(0, &req("주소\thttp://b.test")),
            answer: second_tx,
        });

        deny_if_current(first_id);

        assert!(
            second_rx.try_recv().is_err(),
            "the second question is still waiting for its own answer"
        );
        assert!(pending().lock().unwrap().is_some(), "and still on the screen");

        // Its own close still denies it.
        deny_if_current(second_id);
        assert_eq!(second_rx.recv().unwrap(), NativeDecision::Denied);
    }

    /// S-30. The window is reused across questions: a click that left for the first question after
    /// the second one took the slot must not decide the second.
    #[test]
    fn a_late_answer_to_an_earlier_question_does_not_decide_the_next_one() {
        let _serial = serial();
        let (first_id, first_rx) = pending_question("http://a.test");
        answer(first_id, NativeDecision::Denied);
        assert_eq!(first_rx.recv().unwrap(), NativeDecision::Denied);

        let (second_id, second_rx) = pending_question("http://b.test");
        assert_eq!(current().map(|v| v.id), Some(second_id), "the window draws the second question's id");

        // The late click on the first question's 허용.
        answer(first_id, NativeDecision::Approved);
        assert!(second_rx.try_recv().is_err(), "the second question was not decided by it");
        assert_eq!(current().map(|v| v.id), Some(second_id), "and is still on screen");

        answer(second_id, NativeDecision::Denied);
        assert_eq!(second_rx.recv().unwrap(), NativeDecision::Denied);
    }

    /// S-30. The settings and log windows hold the same two commands; only the confirmation window
    /// may read the question or answer it.
    #[test]
    fn only_the_confirm_window_may_read_or_answer_the_question() {
        let _serial = serial();
        let (id, rx) = pending_question("http://a.test");
        for label in ["main", "settings", "logs", "server-1", "ext-1", ""] {
            assert!(current_for(label).is_err(), "{label} read the question");
            assert!(answer_from(label, id, NativeDecision::Approved).is_err(), "{label} answered");
        }
        assert!(rx.try_recv().is_err(), "nothing was decided");
        assert_eq!(current_for(LABEL).unwrap().map(|v| v.id), Some(id));

        answer_from(LABEL, id, NativeDecision::Approved).unwrap();
        assert_eq!(rx.recv().unwrap(), NativeDecision::Approved);
    }
}
