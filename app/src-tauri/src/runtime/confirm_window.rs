//! The confirmation window: the app's own screen for the questions it must ask on this computer.
//!
//! These used to be `tauri-plugin-dialog` message boxes. An OS alert cannot lay anything out — the
//! thing being approved sat in a paragraph of grey text, the same size as the sentence around it.
//!
//! The question is handed to a dedicated bundled window and the answer comes back through here.
//! The OS dialog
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

/// How long the window may stay unanswered. Longer than anyone needs to read the question, short
/// enough that a forgotten window does not hold the asking thread for the life of the app. A
/// timeout is a refusal, not an approval.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

/// What the window renders. Mirrors [`NativeConfirm`] plus the pieces the screen lays out on their
/// own.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmView {
    /// Which question this is (S-30). The window sends it back with the answer, so a click meant for
    /// an earlier question can never decide the one that replaced it.
    pub id: u64,
    pub deployment_id: String,
    pub summary: String,
    pub detail: String,
    /// A page asks to approve tools in a conversation (S-01): the summary is the question.
    pub is_elevation: bool,
}

struct Pending {
    /// Which question this is. Window labels are reused, so a close event has to name
    /// the one it belonged to — see [`deny_if_current`] (RLY-5-80).
    id: u64,
    view: ConfirmView,
    /// Taken by the first answer. The question keeps the slot until `ask` has taken its window
    /// down ([`finish`]), so the next question never lands in a window that is going away.
    answer: Option<Sender<NativeDecision>>,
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
    pending().lock().ok().and_then(|slot| {
        slot.as_ref()
            .filter(|p| p.answer.is_some())
            .map(|p| p.view.clone())
    })
}

/// Delivers the user's answer to question `id`, and only if it is still the one pending and
/// unanswered (S-30). Ignored otherwise: a stray click on a window that has already been answered,
/// or a late click meant for the question before this one, decides nothing.
pub fn answer(id: u64, decision: NativeDecision) {
    let taken = pending()
        .lock()
        .ok()
        .and_then(|mut slot| match slot.as_mut() {
            Some(p) if p.id == id => p.answer.take(),
            _ => None,
        });
    if let Some(answer) = taken {
        let _ = answer.send(decision);
    }
}

/// Question `id` is over and its window is gone: the slot is the next question's. Called by `ask`
/// on every way out, after the window has been taken down.
fn finish(id: u64) {
    if let Ok(mut slot) = pending().lock() {
        if slot.as_ref().is_some_and(|p| p.id == id) {
            *slot = None;
        }
    }
    slot_freed();
}

/// Denies **one particular** question, and only if it is still the one pending (RLY-5-80).
///
/// The close handler's path. The window label is reused: when a question
/// is answered, `ask` closes the window, the close event fires — and by then a second question can
/// already have taken the slot. Answering “whatever is pending” there refused the next person's
/// question on their behalf without anybody pressing 거부.
fn deny_if_current(id: u64) {
    answer(id, NativeDecision::Denied);
}

/// The question for the window labelled `label` to draw. Only the confirmation window may read it
/// (S-30): the ACL is narrow too, and this native check remains defense in depth.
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

// Keep the whole native-window lifecycle exclusive, including asynchronous destruction. The
// answered question stays in its slot until the old window disappears; no page is reused.
struct WindowTurn;
fn window_turn() -> &'static (Mutex<bool>, Condvar) {
    static TURN: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
    TURN.get_or_init(|| (Mutex::new(false), Condvar::new()))
}
impl WindowTurn {
    fn acquire(timeout: Duration) -> Option<Self> {
        let (lock, free) = window_turn();
        let held = lock.lock().ok()?;
        let (mut held, _) = free.wait_timeout_while(held, timeout, |held| *held).ok()?;
        if *held { return None; }
        *held = true;
        Some(Self)
    }
}
impl Drop for WindowTurn {
    fn drop(&mut self) {
        if let Ok(mut held) = window_turn().0.lock() { *held = false; }
        window_turn().1.notify_all();
    }
}

/// Shows `req` in a window and waits for the answer.
///
/// Returns `None` when the window could not be used at all — no answer, and the caller should fall
/// back. A closed window or a timeout is a `Denied`, because neither is a yes.
pub fn ask(app: &AppHandle, req: &NativeConfirm) -> Option<NativeDecision> {
    let _turn = WindowTurn::acquire(QUEUE_TIMEOUT)?;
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
            view,
            answer: Some(tx),
        });
    }

    let destroyed = match open(app, id) {
        Ok(destroyed) => destroyed,
        Err(e) => {
            eprintln!("[relay] 확인 창을 열지 못했습니다: {e}");
            deny_if_current(id);
            finish(id);
            return None;
        }
    };

    let decision = wait(&rx);
    // A timeout also clears only its own question. Keep the lifecycle turn until the old native
    // window is gone, so the next page and close handler are both freshly bound to the next id.
    deny_if_current(id);
    take_down(app);
    let _ = destroyed.recv_timeout(Duration::from_secs(10));
    finish(id);
    Some(decision)
}

/// Removes the window, on the main thread, and waits until that has run. `destroy`, not `close`:
/// the app's own removal is not a person pressing the close button, and emits no close event that
/// could reach the next question (RLY-5-80).
fn take_down(app: &AppHandle) {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = app.clone();
    let dispatched = app.run_on_main_thread(move || {
        if let Some(window) = handle.get_webview_window(LABEL) {
            let _ = window.destroy();
        }
        let _ = tx.send(());
    });
    if dispatched.is_ok() {
        let _ = rx.recv_timeout(Duration::from_secs(10));
    }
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
fn open(app: &AppHandle, id: u64) -> Result<Receiver<()>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(build(&handle, id).map_err(|e| e.to_string()));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "확인 창이 응답하지 않습니다".to_string())?
}

fn build(app: &AppHandle, id: u64) -> tauri::Result<Receiver<()>> {
    // Never reuse a page or close callback belonging to another question. A delayed main-thread
    // build (after open timed out) must not create an orphan question either.
    if app.get_webview_window(LABEL).is_some() || current().is_none_or(|q| q.id != id) {
        return Err(tauri::Error::WindowLabelAlreadyExists(LABEL.into()));
    }
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("confirm.html".into()))
        .title(concat!(env!("BRAND_PRODUCT_NAME"), " — 확인 필요"))
        // Exact text wraps and scrolls inside the page; it needs no window-sizing capability.
        .inner_size(480.0, 420.0)
        .min_inner_size(400.0, 240.0)
        .resizable(true)
        // In front of the browser the user is comparing against; they are meant to be read together.
        .always_on_top(true)
        .center()
        .build()?;
    // Closing the window is an answer: `Denied`. Without this the asking thread would sit on the
    // channel until the timeout with nothing on screen to explain why.
    //
    // Each page and callback belongs to one question for its entire lifetime.
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
            deny_if_current(id);
        }
        if matches!(event, tauri::WindowEvent::Destroyed) {
            deny_if_current(id);
            let _ = closed_tx.send(());
        }
    });
    Ok(closed_rx)
}

/// What the window draws for `req`. Every text through [`visible`]: what a person approves here is
/// read in the order it is drawn.
fn view_of(id: u64, req: &NativeConfirm) -> ConfirmView {
    ConfirmView {
        id,
        deployment_id: visible(&req.deployment_id),
        summary: visible(&req.summary),
        detail: visible(&req.detail),
        is_elevation: matches!(req.kind, crate::runtime::NativeConfirmKind::Elevation { .. }),
    }
}

/// `text` with every character a person cannot see written out as `⟨U+XXXX⟩`: the bidirectional
/// controls (which reorder what follows them, so `rm -rf ~/x` can be drawn as something else), the
/// other format characters (zero-width spaces and joiners, the byte-order mark, invisible operators,
/// tag characters), the line and paragraph separators, and control characters other than a line
/// break and a tab. Everything else, Korean included, is kept as it is.
pub(crate) fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_invisible(c) {
            out.push_str(&format!("⟨U+{:04X}⟩", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Unicode's format characters (general category Cf, 16.0), the two separators (Zl, Zp), and the
/// control characters (Cc) but `\n` and `\t`. Written out because no Unicode-tables crate is a
/// dependency of this app.
fn is_invisible(c: char) -> bool {
    if c.is_control() {
        return c != '\n' && c != '\t';
    }
    matches!(c as u32,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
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
            view: view_of(id, &req(&format!("주소\t{deployment}"))),
            answer: Some(tx),
        });
        (id, rx)
    }

    fn req(detail: &str) -> NativeConfirm {
        NativeConfirm {
            kind: NativeConfirmKind::RunnerExecCommand,
            deployment_id: "http://localhost:5173".into(),
            summary: "요약".into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn an_answer_with_nothing_pending_is_ignored_rather_than_panicking() {
        let _serial = serial();
        // A second click on a window that has already been answered.
        let id = next_id();
        answer(id, NativeDecision::Approved);
        answer(id, NativeDecision::Denied);
    }

    #[test]
    fn the_next_question_waits_for_native_window_teardown() {
        let _serial = serial();
        let first = WindowTurn::acquire(Duration::ZERO).unwrap();
        let (id, answer_rx) = pending_question("app://bundled");
        answer(id, NativeDecision::Denied);
        assert_eq!(answer_rx.recv().unwrap(), NativeDecision::Denied);
        assert!(current().is_none(), "an answer frees the question, not the native window turn");
        assert!(WindowTurn::acquire(Duration::ZERO).is_none());
        drop(first);
        assert!(WindowTurn::acquire(Duration::ZERO).is_some());
    }

    /// RLY-5-83. A second question waits for the window; it does not become an OS alert. The wait
    /// ends once the first question is over and its window is down — `finish`, which `ask` calls
    /// after the answer, and which is what `slot_freed` signals. An answer alone does not free the
    /// slot: the window it was given in is still going away.
    #[test]
    fn a_second_question_waits_for_the_window_and_wakes_when_it_frees() {
        let _serial = serial();
        let (first_tx, _first_rx) = std::sync::mpsc::channel();
        let first_id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id: first_id,
            view: view_of(0, &req("주소\thttp://a.test")),
            answer: Some(first_tx),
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
        std::thread::sleep(Duration::from_millis(20));
        assert!(!waiting.is_finished(), "answered, but its window is not down yet");
        finish(first_id);

        assert!(waiting.join().unwrap(), "the waiter was woken when the window freed");
        assert!(pending().lock().unwrap().is_none());
    }

    /// RLY-5-80. Two questions at once: closing the first window denied the second question, with
    /// nobody having pressed 거부.
    #[test]
    fn closing_one_window_does_not_answer_the_next_question() {
        let _serial = serial();
        let (first_tx, first_rx) = std::sync::mpsc::channel();
        let first_id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id: first_id,
            view: view_of(0, &req("주소\thttp://a.test")),
            answer: Some(first_tx),
        });

        // The first question is answered the ordinary way, which empties the slot.
        answer(first_id, NativeDecision::Approved);
        assert_eq!(first_rx.recv().unwrap(), NativeDecision::Approved);

        // The second question arrives before the close event of the first window is delivered.
        let (second_tx, second_rx) = std::sync::mpsc::channel();
        let second_id = next_id();
        *pending().lock().unwrap() = Some(Pending {
            id: second_id,
            view: view_of(0, &req("주소\thttp://b.test")),
            answer: Some(second_tx),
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

    /// S-30. The window label is reused across questions: a click that left for the first question after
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

    /// S-30. Native validation independently refuses every window except the confirmation window.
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

    /// Each fresh window closes the question its callback names, including the next question.
    #[test]
    fn closing_a_fresh_window_refuses_the_question_it_shows() {
        let _serial = serial();
        let (first_id, first_rx) = pending_question("http://a.test");
        answer(first_id, NativeDecision::Approved);
        assert_eq!(first_rx.recv().unwrap(), NativeDecision::Approved);
        finish(first_id);

        // The first window is gone; the next callback is bound to the second question.
        let (second_id, second_rx) = pending_question("http://b.test");
        deny_if_current(second_id);
        assert_eq!(second_rx.recv_timeout(Duration::from_secs(1)).unwrap(), NativeDecision::Denied);
        finish(second_id);
    }

    /// RLY-5-80 still holds: the app taking down an answered question's window refuses nothing, and a
    /// close event that arrives after it — with the next question queued but not yet on screen —
    /// refuses nothing either.
    #[test]
    fn the_apps_own_take_down_refuses_no_other_question() {
        let _serial = serial();
        let (first_id, first_rx) = pending_question("http://a.test");
        answer(first_id, NativeDecision::Approved);
        assert_eq!(first_rx.recv().unwrap(), NativeDecision::Approved);
        // `ask`: take the window down, free the slot.
        finish(first_id);

        let (second_id, second_rx) = pending_question("http://b.test");
        deny_if_current(first_id); // a late event from the first window
        assert!(second_rx.try_recv().is_err(), "the next question was not refused for it");
        answer(second_id, NativeDecision::Denied);
        assert_eq!(second_rx.recv().unwrap(), NativeDecision::Denied);
        finish(second_id);
    }

    /// Bidirectional controls and other invisible characters in a command line, a folder or an
    /// address are drawn as `⟨U+…⟩`, so the order a person reads is the order of the bytes.
    #[test]
    fn invisible_and_reordering_characters_are_drawn_visibly() {
        let tricky = "rm -rf ~/\u{202E}fdp.txt\u{202C} \u{2066}x\u{2069}\u{200B}\u{FEFF}\u{061C}\u{E0041}\u{7}\r\u{2028}";
        let view = view_of(1, &NativeConfirm {
            kind: NativeConfirmKind::RunnerExecCommand,
            deployment_id: "http://a.test\u{202E}".into(),
            summary: "요약\u{200F}".into(),
            detail: format!("명령\t{tricky}\n폴더\t/Users/x/작업"),
        });
        for text in [&view.deployment_id, &view.summary, &view.detail] {
            assert!(!text.chars().any(is_invisible), "{text:?}");
        }
        assert!(view.detail.contains("~/⟨U+202E⟩fdp.txt⟨U+202C⟩"), "{}", view.detail);
        for code in ["2066", "2069", "200B", "FEFF", "061C", "E0041", "0007", "000D", "2028"] {
            assert!(view.detail.contains(&format!("⟨U+{code}⟩")), "{code}: {}", view.detail);
        }
        assert!(view.detail.contains("명령\t") && view.detail.contains("\n폴더\t/Users/x/작업"), "line breaks and tabs stay");
        assert_eq!(view.summary, "요약⟨U+200F⟩");
        assert_eq!(visible("평범한 글 abc"), "평범한 글 abc");
    }
}
