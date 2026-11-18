//! What the app has been doing, kept in memory so the settings window can show it.
//!
//! Why this exists: the app is a tray app. Started from Finder it has no terminal, so the
//! `[relay] …` lines — which are the only account of what a registration or a command did — go
//! nowhere, and the browser's side of a stalled pairing says no more than `앱에서 확인을 기다리는
//! 중…`. Twice in one session a failure was invisible until the log was read from a terminal.
//!
//! Rather than route 120 `eprintln!` call sites through a logger, this takes the process's stderr:
//! `dup2` puts a pipe on fd 2 and a reader thread copies every line to the buffer *and* to the
//! original stderr. One place to change, and it catches what a logger would miss — a panic message,
//! and anything a dependency writes.
//!
//! Nothing here is persisted. The lines can name a deployment origin, a device id and a workspace
//! path, and design §7.2 keeps that class of thing out of plaintext files; a ring in memory dies
//! with the process.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use serde::Serialize;

/// How many lines are kept. Enough for a whole pairing plus the commands around it; small enough
/// that a busy hour cannot grow the process.
const CAPACITY: usize = 1000;

/// One captured line.
#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    /// Milliseconds since the epoch — the window formats it, so the format stays in one place.
    pub at: i64,
    pub text: String,
}

fn buffer() -> &'static Mutex<VecDeque<LogLine>> {
    static BUFFER: OnceLock<Mutex<VecDeque<LogLine>>> = OnceLock::new();
    BUFFER.get_or_init(|| Mutex::new(VecDeque::with_capacity(CAPACITY)))
}

/// Drops terminal colour codes (RLY-5-87).
///
/// The capture below takes the process's stderr, and some of what lands there is written for a
/// terminal — Tauri's plugin warnings arrive as `\x1b[33mWARNING\x1b[0m`. A terminal paints those;
/// the 활동 로그 window is HTML and shows them as `[[33mWARNING[0m]`, which is what the user saw.
/// Stripped on the way into the buffer only — the copy that goes on to the real stderr keeps its
/// colour, because there the codes do what they were written for.
pub(crate) fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameters and intermediates, then one final byte in `@`..`~`.
            Some('[') => {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            // OSC: runs to BEL or to ST (`ESC \`).
            Some(']') => {
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            // A two-character escape, or a stray ESC at the end of the line.
            Some(_) | None => {}
        }
    }
    out
}

/// Appends one line, dropping the oldest when full. Public for the capture thread and for tests.
pub fn push(text: impl Into<String>) {
    let line = LogLine {
        at: chrono::Utc::now().timestamp_millis(),
        text: strip_ansi(&text.into()),
    };
    if let Ok(mut lines) = buffer().lock() {
        if lines.len() == CAPACITY {
            lines.pop_front();
        }
        lines.push_back(line);
    }
}

/// The most recent `limit` lines, oldest first. `limit` of 0 means all of them.
pub fn recent(limit: usize) -> Vec<LogLine> {
    let lines = match buffer().lock() {
        Ok(lines) => lines,
        // A poisoned lock means a panic while appending; an empty log is a better answer than
        // taking the window down with it.
        Err(poisoned) => poisoned.into_inner(),
    };
    if limit == 0 || limit >= lines.len() {
        return lines.iter().cloned().collect();
    }
    lines.iter().skip(lines.len() - limit).cloned().collect()
}

/// Forgets everything captured so far.
pub fn clear() {
    if let Ok(mut lines) = buffer().lock() {
        lines.clear();
    }
}

/// Redirects this process's stderr through the buffer. Idempotent; only the first call installs.
///
/// Unix only, because that is where this app runs as a tray process without a console. On anything
/// else the buffer still works — `push` is what fills it — there is simply nothing feeding it
/// automatically.
pub fn install() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }
    #[cfg(unix)]
    install_unix();
}

#[cfg(unix)]
fn install_unix() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::FromRawFd;

    let mut fds = [0_i32; 2];
    // SAFETY: `pipe` writes two descriptors into the array it is given and touches nothing else.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // The read end must not leak into children. Without this, `app.restart()` after an update
    // handed the new process the old pipe's read end, nobody drained it, and once 64 KiB of log
    // had piled up every `eprintln!` blocked — main thread included.
    // SAFETY: `fcntl` on a descriptor we just opened.
    unsafe { libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC) };

    // Keep the real stderr so the lines still reach a terminal when there is one.
    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` of a valid descriptor; -1 is checked below.
    let original = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 0) };
    if original < 0 {
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        return;
    }
    // SAFETY: both descriptors are open; `dup2` closes the old fd 2 and makes it the pipe.
    if unsafe { libc::dup2(write_fd, libc::STDERR_FILENO) } < 0 {
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
            libc::close(original);
        }
        return;
    }
    // SAFETY: fd 2 now refers to the same pipe, so this copy is no longer needed.
    unsafe { libc::close(write_fd) };

    // A pipe or socket that is not a terminal can stop being read, and a blocked passthrough stops
    // this thread draining fd 2. The first launch after updating from a build without the
    // CLOEXEC above still inherits such a pipe as its stderr, so it is dropped rather than trusted.
    let passthrough = if may_block(original) {
        // SAFETY: `original` is ours and not used after this.
        unsafe { libc::close(original) };
        None
    } else {
        // SAFETY: `original` is owned by the reader thread from here on.
        Some(unsafe { std::fs::File::from_raw_fd(original) })
    };

    std::thread::spawn(move || {
        // SAFETY: `read_fd` is owned by this thread from here on and not closed elsewhere.
        let reader = BufReader::new(unsafe { std::fs::File::from_raw_fd(read_fd) });
        let mut passthrough = passthrough;
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if let Some(out) = passthrough.as_mut() {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
            push(line);
        }
    });
}

/// Whether writing to `fd` can block indefinitely: a pipe or socket that is not a terminal.
/// Terminals, regular files and `/dev/null` are safe to copy to.
#[cfg(unix)]
fn may_block(fd: i32) -> bool {
    // SAFETY: `isatty` and `fstat` only read the descriptor; `st` is fully written on success.
    unsafe {
        if libc::isatty(fd) == 1 {
            return false;
        }
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) != 0 {
            return true;
        }
        let kind = st.st_mode & libc::S_IFMT;
        kind == libc::S_IFIFO || kind == libc::S_IFSOCK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The buffer is process-global, so these tests cannot run beside each other — one clearing
    /// while another counts is a failure of the test, not of the ring.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn the_newest_lines_survive_and_the_oldest_are_dropped() {
        let _serial = serial();
        clear();
        for i in 0..CAPACITY + 10 {
            push(format!("line {i}"));
        }

        let lines = recent(0);

        assert_eq!(lines.len(), CAPACITY, "the ring is bounded");
        assert_eq!(lines.first().expect("first").text, format!("line {}", 10));
        assert_eq!(
            lines.last().expect("last").text,
            format!("line {}", CAPACITY + 9),
            "oldest first, so the newest line is last"
        );
    }

    #[test]
    fn a_limit_takes_from_the_end() {
        let _serial = serial();
        clear();
        for i in 0..5 {
            push(format!("line {i}"));
        }

        let lines = recent(2);

        assert_eq!(
            lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["line 3", "line 4"],
            "the two most recent, still oldest first"
        );
    }

    /// RLY-5-87. What a terminal paints, the log window printed as rubbish.
    #[test]
    fn colour_codes_are_left_at_the_terminal() {
        let _serial = serial();
        clear();

        push("\u{1b}[33mWARNING\u{1b}[0m The updater endpoint is http");
        push("plain line");

        let lines = recent(0);
        assert_eq!(lines[0].text, "WARNING The updater endpoint is http");
        assert_eq!(lines[1].text, "plain line", "a line with none is untouched");
    }

    #[test]
    fn a_stray_escape_does_not_eat_the_line() {
        // Negative control: stripping must not be a licence to drop text. A lone ESC, an OSC title
        // sequence and a truncated CSI all leave the readable part readable.
        assert_eq!(strip_ansi("before\u{1b}"), "before");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}after"), "after");
        assert_eq!(strip_ansi("a\u{1b}[31mb"), "ab");
        assert_eq!(strip_ansi("[relay] 상태 좋음"), "[relay] 상태 좋음");
    }

    /// The passthrough is only kept where a write cannot hang the capture thread.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_not_trusted_as_passthrough_but_dev_null_is() {
        use std::os::fd::AsRawFd;
        let mut fds = [0_i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        assert!(may_block(fds[1]), "a pipe nobody reads can fill up");
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        let null = std::fs::OpenOptions::new().write(true).open("/dev/null").expect("/dev/null");
        assert!(!may_block(null.as_raw_fd()), "/dev/null never blocks");
        let file = tempfile::tempfile().expect("temp file");
        assert!(!may_block(file.as_raw_fd()), "a regular file never blocks");
    }

    #[test]
    fn every_line_carries_a_time() {
        let _serial = serial();
        clear();
        let before = chrono::Utc::now().timestamp_millis();

        push("something happened");

        let line = recent(1).pop().expect("one line");
        assert!(line.at >= before, "stamped when it was pushed");
    }
}
