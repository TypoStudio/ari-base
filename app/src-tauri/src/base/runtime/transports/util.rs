// Ported from desktop/src-tauri/src/transports/util.rs @ 1b877a8
// Common helpers — execution timeout, cancel watcher.

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const RUN_TIMEOUT: Duration = Duration::from_secs(600);

/// When a detached child is given up on.
///
/// After `RUN_TIMEOUT` a job stops blocking the UI but keeps running, which is what lets a long
/// build finish. Without an outer bound that "keeps running" has no end: a runner that never
/// exits held CPU, network and a log file that grew until the disk did, and survived the app it
/// was started from. Four hours is past anything this app dispatches and short of forever.
pub const HARD_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);

/// Most a single job may write to one stream before it is stopped.
///
/// The output goes to a file, so a runner stuck in a print loop is bounded only by the disk.
/// 256 MiB is far past a real transcript and well short of filling a volume.
pub const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;

/// What a server the app starts as a child (not an agent) needs from this process's environment.
/// The caller clears the rest (`env_clear`), so no shell-exported variable reaches the server.
pub const INHERITED_ENV: [&str; 9] = [
    "PATH", "HOME", "TMPDIR", "LANG", "USER", "LOGNAME", "SystemRoot", "TEMP", "USERPROFILE",
];

/// Terminates a child and everything it started.
///
/// An agent CLI launches its own MCP servers as children. Killing only the agent leaves those
/// behind, and every restart adds a fresh set. The child is spawned as its own process group
/// leader (`process_group(0)`), which is what makes the group reachable by id here.
#[cfg(unix)]
pub fn kill_process_group(pid: u32) {
    // The group id equals the leader's pid because the child was made a group leader.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

/// Windows has no process groups in the POSIX sense, and this app does not put its children in
/// a Job Object, so the tree is walked by `taskkill /T`. `/F` because the point of calling this
/// is that asking nicely has already failed or does not apply.
///
/// It used to be an empty function, which meant `JobStore::kill_all` at app exit did literally
/// nothing on Windows — every running and detached job survived the app that started it.
#[cfg(windows)]
pub fn kill_process_group(pid: u32) {
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/T", "/F", "/PID", &pid.to_string()])
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // Synchronous: the caller is on its way out and an async spawn would not outlive it.
    let _ = cmd.status();
}

#[cfg(not(any(unix, windows)))]
pub fn kill_process_group(_pid: u32) {}

pub async fn cancel_waiter(cancel: Arc<AtomicBool>) {
    loop {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
