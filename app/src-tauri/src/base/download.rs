//! Downloading one pinned file: the one streaming loop the app has.
//!
//! What to fetch is pinned by the caller — the address, the exact size, and (when it is known) the
//! SHA-256. The bytes go to `<dest>.part` (owner-only) and become `dest` only once they are all
//! there and match the pin, so a half-written or wrong file never sits under the real name.
//!
//! A `.part` left by an earlier run is resumed with `Range`. Every attempt starts again from the
//! pinned address and never from where a redirect led: a download host answers with a signed CDN
//! address that expires, so a stored one would not work on the next try.
//!
//! The network is not trusted with where it sends the request: the pinned address has to be https,
//! and so does every redirect (at most five). A debug build also lets plain http to this computer
//! through, which is how the tests and the debug release override reach their local servers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Between chunks, so a slow connection can take as long as it needs and a dead one cannot.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// How long to wait before asking again after a connection broke mid-stream or a gateway answered
/// 502/503/504 — and so how many times that is done.
#[cfg(not(test))]
pub const RETRY_DELAYS: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(10)];
#[cfg(test)]
pub const RETRY_DELAYS: [Duration; 3] = [Duration::from_millis(1); 3];

/// One file, as the caller pinned it.
pub struct Pin<'a> {
    pub url: &'a str,
    /// The exact size. More is cut off as soon as it arrives; less is refused at the end.
    pub bytes: u64,
    /// Lowercase or uppercase hex. `None` when the caller checks the file its own way.
    pub sha256: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// The cancel flag was set. The `.part` is kept for the next try.
    Cancelled,
    /// The pinned address or a redirect is not one a download may go to.
    Refused,
    /// No connection could be made.
    Offline(String),
    /// The server answered something other than the file.
    Status(u16),
    /// More than the pin. Nothing is kept.
    TooLarge,
    /// All of it arrived and it is not the pinned file. Nothing is kept.
    SizeMismatch { expected: u64, actual: u64 },
    ChecksumMismatch { expected: String, actual: String },
    /// The connection broke and asking again did not help, or the server answered out of turn.
    Network(String),
    Io(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Cancelled => write!(f, "취소했습니다"),
            DownloadError::Refused => write!(f, "https 가 아닌 주소로는 다운로드하지 않습니다"),
            DownloadError::Offline(e) => write!(f, "연결하지 못했습니다: {e}"),
            DownloadError::Status(status) => write!(f, "HTTP {status}"),
            DownloadError::TooLarge => write!(f, "정해진 크기보다 큽니다"),
            DownloadError::SizeMismatch { expected, actual } => write!(f, "크기가 다릅니다: {actual} (정해진 크기 {expected})"),
            DownloadError::ChecksumMismatch { expected, actual } => write!(f, "체크섬이 다릅니다: {actual} (정해진 값 {expected})"),
            DownloadError::Network(e) => write!(f, "다운로드 중 연결이 끊겼습니다: {e}"),
            DownloadError::Io(e) => write!(f, "파일을 쓰지 못했습니다: {e}"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Where the bytes go until they are all there and checked.
pub fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// https, or — in a debug build only — plain http to this computer.
pub(crate) fn may_go(url: &Url) -> bool {
    url.scheme() == "https"
        || (cfg!(debug_assertions) && url.scheme() == "http" && crate::runtime::runners::is_loopback_url(url))
}

/// A client whose redirects stay on https, at most [`MAX_REDIRECTS`] of them. A caller with a
/// narrower rule (one host, say) builds its own and passes that to [`fetch`].
pub fn client() -> Result<reqwest::Client, DownloadError> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if may_go(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("redirect to an address that is not https")
        }
    });
    crate::http::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .redirect(policy)
        .build()
        .map_err(|e| DownloadError::Network(e.to_string()))
}

/// How one attempt ended, when not with the file.
enum Failure {
    /// Worth asking again: the connection broke mid-stream, a gateway was busy, or the server
    /// answered a range out of turn (after which the `.part` is gone and the next try starts over).
    Again(DownloadError),
    Stop(DownloadError),
}

fn request_error(e: reqwest::Error) -> Failure {
    Failure::Stop(if e.is_redirect() { DownloadError::Refused } else { connection_error(e) })
}

/// A connection that could not be made or went silent is "offline"; anything else is the network's.
fn connection_error(e: reqwest::Error) -> DownloadError {
    if e.is_connect() || e.is_timeout() {
        DownloadError::Offline(e.to_string())
    } else {
        DownloadError::Network(e.to_string())
    }
}

fn io(e: std::io::Error) -> Failure {
    Failure::Stop(DownloadError::Io(e.to_string()))
}

/// How often a wait looks at the cancel flag: a cancel is seen within this, whatever is awaited.
const CANCEL_POLL: Duration = Duration::from_millis(200);

/// Answers once `cancel` is set.
async fn cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::SeqCst) {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// What the `.part` holds so far: its length and its bytes run through the hasher. Kept across
/// attempts, so a resume does not read the whole `.part` again.
struct Part {
    done: u64,
    hasher: Sha256,
}

impl Part {
    fn empty() -> Part {
        Part { done: 0, hasher: Sha256::new() }
    }
}

/// What `fetch` reports as it goes: `(done, of, checking)`. While `checking`, a `.part` an earlier
/// run left is being read back through the hasher, and `done` of `of` is how much of it; after,
/// `done` of `of` is the bytes there of the pinned size.
pub type Report<'a> = dyn FnMut(u64, u64, bool) + Send + 'a;

/// Downloads `pin` to `dest` through `client`, resuming a `.part` an earlier run left, reporting
/// to `progress` as it goes ([`Report`]).
///
/// A broken connection or a busy gateway is asked again after each of [`RETRY_DELAYS`]; an attempt
/// that brought bytes starts that count over, so a long file survives any number of drops that each
/// make progress.
pub async fn fetch(
    client: &reqwest::Client,
    pin: &Pin<'_>,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut Report<'_>,
) -> Result<(), DownloadError> {
    let url = Url::parse(pin.url).map_err(|_| DownloadError::Refused)?;
    if !may_go(&url) {
        return Err(DownloadError::Refused);
    }
    let path = part_of(dest);
    let mut part = match resume_from(&path, pin, cancel, progress).await {
        Ok(part) => part,
        Err(Failure::Again(e) | Failure::Stop(e)) => return Err(e),
    };
    let mut retries = 0;
    loop {
        let before = part.done;
        match attempt(client, pin, &path, &mut part, cancel, progress).await {
            Ok(()) => break,
            Err(Failure::Again(e)) => {
                if part.done > before {
                    retries = 0;
                }
                let Some(delay) = RETRY_DELAYS.get(retries) else { return Err(e) };
                retries += 1;
                tokio::select! {
                    () = tokio::time::sleep(*delay) => {}
                    () = cancelled(cancel) => return Err(DownloadError::Cancelled),
                }
            }
            Err(Failure::Stop(e)) => {
                if matches!(e, DownloadError::TooLarge | DownloadError::SizeMismatch { .. } | DownloadError::ChecksumMismatch { .. }) {
                    let _ = tokio::fs::remove_file(&path).await;
                }
                return Err(e);
            }
        }
    }
    tokio::fs::rename(&path, dest).await.map_err(|e| DownloadError::Io(e.to_string()))
}

/// Opens the `.part` for appending, owner-only.
async fn open_part(part: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(part).await
}

/// What a `.part` left by an earlier run holds, run through the hasher once — reported as checked
/// as it goes, so a resume of a large file shows it is moving. One longer than the pin is not this
/// file, and goes.
async fn resume_from(path: &Path, pin: &Pin<'_>, cancel: &AtomicBool, progress: &mut Report<'_>) -> Result<Part, Failure> {
    let mut part = Part::empty();
    let length = match tokio::fs::metadata(path).await {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(part),
        Err(e) => return Err(io(e)),
    };
    if length > pin.bytes {
        tokio::fs::remove_file(path).await.map_err(io)?;
        return Ok(part);
    }
    if pin.sha256.is_some() {
        let mut file = tokio::fs::File::open(path).await.map_err(io)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut checked = 0;
        progress(0, length, true);
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(Failure::Stop(DownloadError::Cancelled));
            }
            let n = file.read(&mut buf).await.map_err(io)?;
            if n == 0 {
                break;
            }
            part.hasher.update(&buf[..n]);
            checked += n as u64;
            progress(checked, length, true);
        }
    }
    progress(length, pin.bytes, false);
    part.done = length;
    Ok(part)
}

/// Where a `206` says its bytes start: `bytes <start>-<end>/<total>`.
fn range_start(response: &reqwest::Response) -> Option<u64> {
    let value = response.headers().get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    value.strip_prefix("bytes ")?.split('-').next()?.trim().parse().ok()
}

async fn attempt(
    client: &reqwest::Client,
    pin: &Pin<'_>,
    path: &Path,
    part: &mut Part,
    cancel: &AtomicBool,
    progress: &mut Report<'_>,
) -> Result<(), Failure> {
    let stopped = || Failure::Stop(DownloadError::Cancelled);
    if cancel.load(Ordering::SeqCst) {
        return Err(stopped());
    }
    let mut request = client.get(pin.url);
    if part.done > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={}-", part.done));
    }
    let mut response = tokio::select! {
        sent = request.send() => sent.map_err(request_error)?,
        () = cancelled(cancel) => return Err(stopped()),
    };
    let status = response.status().as_u16();
    match status {
        206 if part.done > 0 && range_start(&response) == Some(part.done) => {}
        200 => {
            // The server sent the whole file: what the `.part` held is replaced.
            if part.done > 0 {
                tokio::fs::remove_file(path).await.map_err(io)?;
                *part = Part::empty();
            }
        }
        416 if part.done == pin.bytes => return finish(path, pin, part).await,
        206 | 416 => {
            let _ = tokio::fs::remove_file(path).await;
            *part = Part::empty();
            return Err(Failure::Again(DownloadError::Network(format!("HTTP {status} 가 요청한 범위와 맞지 않습니다"))));
        }
        502..=504 => return Err(Failure::Again(DownloadError::Status(status))),
        _ => return Err(Failure::Stop(DownloadError::Status(status))),
    }
    if response.content_length().is_some_and(|length| part.done + length > pin.bytes) {
        return Err(Failure::Stop(DownloadError::TooLarge));
    }
    let mut file = open_part(path).await.map_err(io)?;
    progress(part.done, pin.bytes, false);
    loop {
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk,
            () = cancelled(cancel) => {
                file.flush().await.map_err(io)?;
                return Err(stopped());
            }
        };
        let chunk = match chunk {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(e) => {
                file.flush().await.map_err(io)?;
                return Err(Failure::Again(connection_error(e)));
            }
        };
        if part.done + chunk.len() as u64 > pin.bytes {
            return Err(Failure::Stop(DownloadError::TooLarge));
        }
        file.write_all(&chunk).await.map_err(io)?;
        part.done += chunk.len() as u64;
        if pin.sha256.is_some() {
            part.hasher.update(&chunk);
        }
        progress(part.done, pin.bytes, false);
    }
    file.flush().await.map_err(io)?;
    drop(file);
    finish(path, pin, part).await
}

/// All of it is there: the pinned size and hash, then on disk for good.
async fn finish(path: &Path, pin: &Pin<'_>, part: &Part) -> Result<(), Failure> {
    if part.done != pin.bytes {
        return Err(Failure::Stop(DownloadError::SizeMismatch { expected: pin.bytes, actual: part.done }));
    }
    if let Some(expected) = pin.sha256 {
        let actual: String = part.hasher.clone().finalize().iter().map(|b| format!("{b:02x}")).collect();
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Failure::Stop(DownloadError::ChecksumMismatch { expected: expected.to_string(), actual }));
        }
    }
    // Opened for writing: Windows refuses to flush a handle that was opened read-only.
    let file = tokio::fs::OpenOptions::new().write(true).open(path).await.map_err(io)?;
    file.sync_all().await.map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncWriteExt;

    /// How the test server answers one path.
    #[derive(Clone)]
    enum Answer {
        /// The body, honouring `Range: bytes=N-` with a 206. After `drop_after` bytes of the first
        /// `drops` answers, the connection is closed mid-stream.
        File { body: Vec<u8>, ranges: bool, drop_after: usize, drops: usize },
        Redirect(String),
        /// These statuses, one a request, then the file.
        Busy { statuses: Vec<u16>, body: Vec<u8> },
        /// A range is answered from the start of the file, whatever was asked.
        WrongRange(Vec<u8>),
        /// The head and `after` bytes, then nothing while the connection stays open.
        Stall { body: Vec<u8>, after: usize },
    }

    struct Server {
        base: String,
        /// The `Range` header of each request, per path.
        asked: Arc<Mutex<Vec<(String, Option<String>)>>>,
    }

    /// A download server: one request a connection, answers from the table, 404 for the rest.
    async fn serve(routes: Vec<(&str, Answer)>) -> Server {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let routes: Arc<Mutex<Vec<(String, Answer)>>> =
            Arc::new(Mutex::new(routes.into_iter().map(|(p, a)| (p.to_string(), a)).collect()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (routes, log) = (routes.clone(), log.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&head).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    let range = text
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("range:").map(|v| v.trim().to_string()));
                    log.lock().unwrap().push((path.clone(), range.clone()));
                    let answer = routes.lock().unwrap().iter_mut().find(|(p, _)| *p == path).map(|(_, a)| {
                        let now = a.clone();
                        match a {
                            Answer::File { drops, .. } => *drops = drops.saturating_sub(1),
                            Answer::Busy { statuses, .. } if !statuses.is_empty() => {
                                statuses.remove(0);
                            }
                            _ => {}
                        }
                        now
                    });
                    let answer = match answer {
                        Some(Answer::Busy { statuses, body }) => match statuses.first() {
                            Some(status) => {
                                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                let _ = socket.write_all(reply.as_bytes()).await;
                                return;
                            }
                            None => Some(Answer::File { body, ranges: true, drop_after: 0, drops: 0 }),
                        },
                        Some(Answer::WrongRange(body)) => {
                            let (status, headers) = if range.is_some() {
                                (206, format!("Content-Range: bytes 0-{}/{}\r\n", body.len() - 1, body.len()))
                            } else {
                                (200, String::new())
                            };
                            let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len());
                            let _ = socket.write_all(reply.as_bytes()).await;
                            let _ = socket.write_all(&body).await;
                            return;
                        }
                        Some(Answer::Stall { body, after }) => {
                            let reply = format!("HTTP/1.1 200 X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                            let _ = socket.write_all(reply.as_bytes()).await;
                            let _ = socket.write_all(&body[..after]).await;
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            return;
                        }
                        other => other,
                    };
                    let (status, headers, body, cut) = match answer {
                        None => (404, String::new(), b"Not Found".to_vec(), None),
                        Some(Answer::Redirect(to)) => (302, format!("Location: {to}\r\n"), Vec::new(), None),
                        Some(Answer::Busy { .. } | Answer::WrongRange(_) | Answer::Stall { .. }) => unreachable!(),
                        Some(Answer::File { body, ranges, drop_after, drops }) => {
                            let start = range
                                .as_deref()
                                .and_then(|r| r.strip_prefix("bytes="))
                                .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok())
                                .filter(|_| ranges);
                            let cut = (drops > 0).then_some(drop_after);
                            match start {
                                Some(s) if s >= body.len() => (416, format!("Content-Range: bytes */{}\r\n", body.len()), Vec::new(), None),
                                Some(s) => (
                                    206,
                                    format!("Content-Range: bytes {s}-{}/{}\r\n", body.len() - 1, body.len()),
                                    body[s..].to_vec(),
                                    cut,
                                ),
                                None => (200, String::new(), body, cut),
                            }
                        }
                    };
                    let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len());
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let sent = cut.unwrap_or(body.len()).min(body.len());
                    let _ = socket.write_all(&body[..sent]).await;
                });
            }
        });
        Server { base, asked }
    }

    fn body() -> Vec<u8> {
        (0..200_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn file(body: &[u8]) -> Answer {
        Answer::File { body: body.to_vec(), ranges: true, drop_after: 0, drops: 0 }
    }

    async fn get(url: &str, bytes: u64, sha256: Option<&str>, dest: &Path, cancel: &AtomicBool) -> Result<(), DownloadError> {
        let pin = Pin { url, bytes, sha256 };
        fetch(&client().unwrap(), &pin, dest, cancel, &mut |_, _, _| {}).await
    }

    fn ranges(server: &Server) -> Vec<Option<String>> {
        server.asked.lock().unwrap().iter().map(|(_, r)| r.clone()).collect()
    }

    #[tokio::test]
    async fn a_whole_file_arrives_under_its_name_and_owner_only() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let mut seen = Vec::new();
        let pin = Pin { url: &format!("{}/f", server.base), bytes: data.len() as u64, sha256: Some(&sha(&data)) };
        fetch(&client().unwrap(), &pin, &dest, &AtomicBool::new(false), &mut |done, total, checking| if !checking { seen.push((done, total)) })
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert!(!part_of(&dest).exists());
        assert_eq!(seen.last(), Some(&(data.len() as u64, data.len() as u64)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn a_dropped_connection_is_resumed_from_where_it_broke() {
        let data = body();
        let server = serve(vec![("/f", Answer::File { body: data.clone(), ranges: true, drop_after: 70_000, drops: 1 })]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        let asked = ranges(&server);
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert_eq!(asked[0], None);
        let resumed: u64 = asked[1].as_deref().unwrap().trim_start_matches("bytes=").trim_end_matches('-').parse().unwrap();
        assert!(resumed > 0 && resumed <= 70_000, "{resumed}");
    }

    #[tokio::test]
    async fn a_part_left_by_an_earlier_run_is_resumed() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        std::fs::write(part_of(&dest), &data[..12_345]).unwrap();
        let pin = Pin { url: &format!("{}/f", server.base), bytes: data.len() as u64, sha256: Some(&sha(&data)) };
        let mut seen = Vec::new();
        fetch(&client().unwrap(), &pin, &dest, &AtomicBool::new(false), &mut |done, of, checking| seen.push((done, of, checking))).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(ranges(&server), vec![Some("bytes=12345-".to_string())]);
        let total = data.len() as u64;
        assert_eq!(seen[..3], [(0, 12_345, true), (12_345, 12_345, true), (12_345, total, false)], "the kept bytes are checked first, then the download goes on from them");
        assert!(seen[3..].iter().all(|&(_, of, checking)| of == total && !checking));
    }

    #[tokio::test]
    async fn a_whole_part_is_only_checked() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        std::fs::write(part_of(&dest), &data).unwrap();
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data, "a 416 to the whole length goes straight to the check");
    }

    #[tokio::test]
    async fn a_server_that_ignores_the_range_starts_the_file_over() {
        let data = body();
        let server = serve(vec![("/f", Answer::File { body: data.clone(), ranges: false, drop_after: 0, drops: 0 })]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        std::fs::write(part_of(&dest), vec![0xAAu8; 5_000]).unwrap();
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
    }

    #[tokio::test]
    async fn a_part_longer_than_the_pin_goes() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        std::fs::write(part_of(&dest), vec![0u8; data.len() + 1]).unwrap();
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(ranges(&server), vec![None]);
    }

    #[tokio::test]
    async fn more_than_the_pin_is_cut_off_and_nothing_is_kept() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let err = get(&format!("{}/f", server.base), data.len() as u64 - 1, None, &dest, &AtomicBool::new(false))
            .await
            .unwrap_err();
        assert_eq!(err, DownloadError::TooLarge);
        assert!(!dest.exists() && !part_of(&dest).exists());
    }

    #[tokio::test]
    async fn a_wrong_hash_leaves_nothing_behind() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let err = get(&format!("{}/f", server.base), data.len() as u64, Some(&"0".repeat(64)), &dest, &AtomicBool::new(false))
            .await
            .unwrap_err();
        assert!(matches!(err, DownloadError::ChecksumMismatch { .. }), "{err:?}");
        assert!(!dest.exists() && !part_of(&dest).exists());
    }

    #[tokio::test]
    async fn a_short_file_is_refused() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let err = get(&format!("{}/f", server.base), data.len() as u64 + 1, None, &dest, &AtomicBool::new(false))
            .await
            .unwrap_err();
        assert_eq!(err, DownloadError::SizeMismatch { expected: data.len() as u64 + 1, actual: data.len() as u64 });
        assert!(!dest.exists() && !part_of(&dest).exists());
    }

    #[tokio::test]
    async fn cancelling_keeps_the_part_for_the_next_try() {
        let data = body();
        let server = serve(vec![("/f", file(&data))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let cancel = AtomicBool::new(false);
        let pin = Pin { url: &format!("{}/f", server.base), bytes: data.len() as u64, sha256: Some(&sha(&data)) };
        let err = fetch(&client().unwrap(), &pin, &dest, &cancel, &mut |done, _, _| {
            if done > 0 {
                cancel.store(true, Ordering::SeqCst);
            }
        })
        .await
        .unwrap_err();
        assert_eq!(err, DownloadError::Cancelled);
        assert!(!dest.exists());
        let kept = std::fs::read(part_of(&dest)).unwrap();
        assert!(!kept.is_empty() && data.starts_with(&kept));

        get(pin.url, pin.bytes, pin.sha256, &dest, &AtomicBool::new(false)).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
    }

    /// A download host answers with a signed address elsewhere; the `Range` has to reach it, and
    /// every resume starts again from the pinned address.
    #[tokio::test]
    async fn the_range_follows_a_redirect_and_each_try_starts_at_the_pin() {
        let data = body();
        let cdn = serve(vec![("/signed", Answer::File { body: data.clone(), ranges: true, drop_after: 50_000, drops: 1 })]).await;
        let host = serve(vec![("/resolve", Answer::Redirect(format!("{}/signed", cdn.base)))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        std::fs::write(part_of(&dest), &data[..1_000]).unwrap();
        get(&format!("{}/resolve", host.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(host.asked.lock().unwrap().len(), 2, "the pinned address, once for each try");
        let at_cdn = ranges(&cdn);
        assert_eq!(at_cdn[0].as_deref(), Some("bytes=1000-"));
        assert!(at_cdn[1].as_deref().is_some_and(|r| r != "bytes=1000-"), "{at_cdn:?}");
    }

    /// A busy gateway is asked again, three times; a fourth is the answer.
    #[tokio::test]
    async fn a_busy_gateway_is_asked_again_three_times() {
        let data = body();
        let server = serve(vec![("/f", Answer::Busy { statuses: vec![502, 503, 504], body: data.clone() })]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);

        let server = serve(vec![("/f", Answer::Busy { statuses: vec![502, 502, 502, 502], body: data.clone() })]).await;
        let dest = dir.path().join("g.bin");
        let err = get(&format!("{}/f", server.base), data.len() as u64, None, &dest, &AtomicBool::new(false)).await.unwrap_err();
        assert_eq!(err, DownloadError::Status(502));
        assert_eq!(server.asked.lock().unwrap().len(), 4);
    }

    /// Every drop that brought bytes starts the count of tries over: more than three drops still
    /// finish the file.
    #[tokio::test]
    async fn drops_that_make_progress_do_not_use_up_the_retries() {
        let data = body();
        let server = serve(vec![("/f", Answer::File { body: data.clone(), ranges: true, drop_after: 30_000, drops: 5 })]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(server.asked.lock().unwrap().len(), 6);
    }

    /// A 206 that starts somewhere else than asked: the `.part` goes and the file starts over.
    #[tokio::test]
    async fn a_range_answered_from_elsewhere_starts_the_file_over() {
        let data = body();
        let server = serve(vec![("/f", Answer::WrongRange(data.clone()))]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        std::fs::write(part_of(&dest), &data[..1_000]).unwrap();
        get(&format!("{}/f", server.base), data.len() as u64, Some(&sha(&data)), &dest, &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(ranges(&server), vec![Some("bytes=1000-".to_string()), None]);
    }

    /// A cancel is seen while a stalled server sends nothing, not only between chunks.
    #[tokio::test]
    async fn a_cancel_is_seen_while_the_server_is_silent() {
        let data = body();
        let server = serve(vec![("/f", Answer::Stall { body: data.clone(), after: 1_000 })]).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let started = std::time::Instant::now();
        let err = get(&format!("{}/f", server.base), data.len() as u64, None, &dest, &cancel).await.unwrap_err();
        assert_eq!(err, DownloadError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(std::fs::read(part_of(&dest)).unwrap(), &data[..1_000], "what came is kept");
    }

    #[tokio::test]
    async fn plain_http_elsewhere_is_refused_first_or_by_redirect() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let never = AtomicBool::new(false);
        assert_eq!(get("http://example.invalid/f", 10, None, &dest, &never).await.unwrap_err(), DownloadError::Refused);
        assert_eq!(get("ftp://example.invalid/f", 10, None, &dest, &never).await.unwrap_err(), DownloadError::Refused);

        let host = serve(vec![("/resolve", Answer::Redirect("http://example.invalid/signed".into()))]).await;
        let err = get(&format!("{}/resolve", host.base), 10, None, &dest, &never).await.unwrap_err();
        assert_eq!(err, DownloadError::Refused);
        assert!(!dest.exists());
    }

    #[test]
    fn only_https_goes_in_a_release_build() {
        let go = |u: &str| may_go(&Url::parse(u).unwrap());
        assert!(go("https://huggingface.co/x"));
        assert!(!go("http://example.com/x"));
        assert!(!go("http://192.168.1.5/x"));
        // Loopback http is the debug builds' (tests, the release override) and theirs only.
        assert_eq!(go("http://127.0.0.1:1/x"), cfg!(debug_assertions));
    }
}
