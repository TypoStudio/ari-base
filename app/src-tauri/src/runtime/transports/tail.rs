// Ported from desktop/src-tauri/src/transports/tail.rs @ 1b877a8
//
// Verbatim apart from one thing: the tests' `write_temp` helper builds its file under a
// `tempfile::tempdir()` instead of a fixed name in `std::env::temp_dir()`. Recorded here because
// the file is otherwise an unchanged copy. The fixed names collide between test binaries running
// at the same time — this suite and `desktop/`'s use the same four — and since every assertion
// compares exact bytes, the loser reads the other process's body.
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

/// Read the first `head` bytes and the last `tail` bytes of a file, without loading the rest.
///
/// The two log readers used to `fs::read` the whole file and then slice it, which means a job
/// that wrote a gigabyte cost the desktop process a gigabyte of memory to show the last few
/// kilobytes of it. Returns `(head, tail)`; the tail is empty when the file fits in `head`.
pub async fn read_ends(
    path: &std::path::Path,
    head: usize,
    tail: usize,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("open {path:?}: {e}"))?;
    let len = f
        .metadata()
        .await
        .map_err(|e| format!("stat {path:?}: {e}"))?
        .len();

    if len <= head as u64 {
        let mut all = Vec::with_capacity(len as usize);
        f.read_to_end(&mut all)
            .await
            .map_err(|e| format!("read {path:?}: {e}"))?;
        return Ok((all, Vec::new()));
    }

    let mut head_buf = vec![0u8; head];
    f.read_exact(&mut head_buf)
        .await
        .map_err(|e| format!("read {path:?}: {e}"))?;

    // Never read the head twice: with a small file and a large tail the two windows overlap.
    let tail_len = (tail as u64).min(len - head as u64);
    let mut tail_buf = vec![0u8; tail_len as usize];
    if tail_len > 0 {
        f.seek(std::io::SeekFrom::End(-(tail_len as i64)))
            .await
            .map_err(|e| format!("seek {path:?}: {e}"))?;
        f.read_exact(&mut tail_buf)
            .await
            .map_err(|e| format!("read {path:?}: {e}"))?;
    }
    Ok((head_buf, tail_buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of its own, in a directory of its own.
    ///
    /// The original joined a fixed name onto `std::env::temp_dir()`, which two test binaries
    /// running at once — this suite and `desktop/`'s, or two `cargo test` invocations — write to
    /// simultaneously. Every assertion below compares exact bytes, so the loser of that race reads
    /// the other's body and fails for a reason that has nothing to do with `read_ends`. The
    /// returned `TempDir` is kept alive by the caller and removes itself at the end of the test.
    async fn write_temp(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let p = dir.path().join("log");
        tokio::fs::write(&p, bytes).await.unwrap();
        (dir, p)
    }

    #[tokio::test]
    async fn a_small_file_comes_back_whole() {
        let (_dir, p) = write_temp(b"hello").await;
        let (head, tail) = read_ends(&p, 64, 64).await.unwrap();
        assert_eq!(head, b"hello");
        assert!(tail.is_empty());
    }

    #[tokio::test]
    async fn only_the_two_ends_are_read() {
        let body: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let (_dir, p) = write_temp(&body).await;
        let (head, tail) = read_ends(&p, 100, 50).await.unwrap();
        assert_eq!(head, &body[..100]);
        assert_eq!(tail, &body[body.len() - 50..]);
    }

    /// With no head budget this is a plain tail, which is what the job log reader wants.
    #[tokio::test]
    async fn a_zero_head_gives_the_tail_alone() {
        let body: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let (_dir, p) = write_temp(&body).await;
        let (head, tail) = read_ends(&p, 0, 40).await.unwrap();
        assert!(head.is_empty());
        assert_eq!(tail, &body[body.len() - 40..]);
    }

    /// The windows must not overlap and double-count bytes.
    #[tokio::test]
    async fn overlapping_windows_do_not_repeat_the_middle() {
        let (_dir, p) = write_temp(b"0123456789").await;
        let (head, tail) = read_ends(&p, 6, 9).await.unwrap();
        assert_eq!(head, b"012345");
        assert_eq!(tail, b"6789");
    }
}
