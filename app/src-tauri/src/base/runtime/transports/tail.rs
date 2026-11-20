// Ported from desktop/src-tauri/src/transports/tail.rs @ 1b877a8
//
// Verbatim, minus `read_ends` and its tests: its one reader, the session transcript, went with
// protocol v2 (the raw CLI stream is no longer written to disk).
// Incremental reader for the CLI child's stdout log file.
//
// The CLI transport redirects stdout to a file rather than an in-memory pipe, so the
// only way to observe progress while the child is alive is to re-read that file from
// the last offset. This module polls the file and pushes newly appended text as
// `RunProgress::Chunk`, which dispatch forwards to the UI.
//
// A read may land in the middle of a multi-byte UTF-8 sequence; the trailing partial
// bytes are carried over to the next poll instead of being lossily replaced.
//
// Shutdown is signalled through an AtomicBool rather than aborting the task, so the
// poller can drain whatever the child wrote between the last poll and its exit.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc::UnboundedSender;

use super::RunProgress;

const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Upper bound per poll. Keeps a single event payload small when the child dumps a lot at once.
const MAX_READ: usize = 64 * 1024;

struct Tail {
    path: PathBuf,
    offset: u64,
    /// Trailing bytes of an incomplete UTF-8 sequence, prepended to the next read.
    carry: Vec<u8>,
}

impl Tail {
    fn new(path: PathBuf) -> Self {
        Self { path, offset: 0, carry: Vec::new() }
    }

    /// Reads whatever has been appended since the last call. Returns None when
    /// there is nothing new (or nothing decodable yet).
    async fn read_more(&mut self) -> Option<String> {
        let mut file = tokio::fs::File::open(&self.path).await.ok()?;
        let len = file.metadata().await.ok()?.len();
        // Truncation/rotation — restart from the beginning.
        if len < self.offset {
            self.offset = 0;
            self.carry.clear();
        }
        if len == self.offset {
            return None;
        }
        file.seek(std::io::SeekFrom::Start(self.offset)).await.ok()?;
        let want = std::cmp::min((len - self.offset) as usize, MAX_READ);
        let mut buf = vec![0u8; want];
        let n = file.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.truncate(n);
        self.offset += n as u64;

        let mut bytes = std::mem::take(&mut self.carry);
        bytes.extend_from_slice(&buf);
        match String::from_utf8(bytes) {
            Ok(s) => Some(s),
            Err(e) => {
                let valid = e.utf8_error().valid_up_to();
                let bytes = e.into_bytes();
                let (head, tail) = bytes.split_at(valid);
                // Keep the incomplete tail for the next poll. A UTF-8 sequence is at most
                // 4 bytes, so anything longer is genuinely invalid data — drop it rather
                // than letting carry grow unbounded.
                self.carry = if tail.len() <= 4 { tail.to_vec() } else { Vec::new() };
                if head.is_empty() {
                    None
                } else {
                    Some(String::from_utf8_lossy(head).into_owned())
                }
            }
        }
    }
}

/// Polls `path` and sends appended text as chunks until `stop` is set, then drains
/// the remainder once more so output written just before the child exited is not lost.
pub fn spawn(
    path: PathBuf,
    tx: UnboundedSender<RunProgress>,
    stop: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tail = Tail::new(path);
        loop {
            let stopping = stop.load(Ordering::SeqCst);
            // Drain fully on the final pass; a single MAX_READ slice may not cover it.
            loop {
                match tail.read_more().await {
                    Some(text) => {
                        // Receiver gone (dispatch finished) — stop polling.
                        if tx.send(RunProgress::Chunk { text }).is_err() {
                            return;
                        }
                        if !stopping {
                            break;
                        }
                    }
                    None => break,
                }
            }
            if stopping {
                return;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    })
}
