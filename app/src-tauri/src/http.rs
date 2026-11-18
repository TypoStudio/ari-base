// The one place an outbound HTTP client is built (RLY-5-121).
//
// reqwest sends no `User-Agent` unless one is asked for, and a request without that header is what
// AWS's managed WAF rule `NoUserAgent_HEADER` answers with 403. That is how pairing died on one
// deployment while working on every other: the deep link arrived, the app went to read the pairing,
// and the edge refused it before the API ran —
//
//   [relay] pairing refused: https://<host> 에 연결하지 못했습니다: HTTP 403
//
// The app cannot know which deployment sits behind such a rule, so every client identifies itself.
// The guard test below keeps a new call site from going back to a bare `reqwest::Client`.

/// `ari-base-desktop/<version>`.
///
/// The crate name and version, which is what a server operator has to work with in an access log
/// when one build behaves differently from another.
pub fn user_agent() -> String {
    format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
}

/// A client builder that already carries the agent. Callers add their own timeout.
pub fn builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().user_agent(user_agent())
}

/// A client for the call sites that have no error path for a failed build.
///
/// `build` only fails when the TLS backend cannot be initialised, which is a broken build rather
/// than a runtime condition — every request would fail anyway, so the fallback keeps today's
/// behaviour instead of taking the app down.
pub fn client() -> reqwest::Client {
    builder().build().unwrap_or_else(|_| reqwest::Client::new())
}

/// Where this app may send a request that carries, or brings back, a credential: https, or plain
/// http to this machine. A machine on the network over plaintext gets nothing, because a token on
/// the wire in the clear there is the same leak whichever way it travels. Answers the origin with
/// any trailing slash trimmed, which is what callers put their paths after. One spelling of "where
/// may this app talk".
pub(crate) fn secure_base(origin: &str) -> Option<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    let url = url::Url::parse(trimmed).ok()?;
    match url.scheme() {
        "https" => {}
        "http" => {
            let host = url.host_str().unwrap_or_default();
            if !matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
                return None;
            }
        }
        _ => return None,
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Reads one request off a loopback socket and answers `200 {}`, handing back the raw head.
    async fn capture(client: reqwest::Client) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind a fake server");
        let port = listener.local_addr().expect("addr").port();

        let captured = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&captured);
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut raw = Vec::new();
            let mut chunk = [0u8; 2048];
            // The head is all this test reads; a GET has no body to wait for.
            loop {
                let read = stream.read(&mut chunk).await.expect("read");
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..read]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            *sink.lock().expect("sink") = String::from_utf8_lossy(&raw).to_lowercase();
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await;
        });

        client
            .get(format!("http://127.0.0.1:{port}/api/agent/devices/pairings/x"))
            .send()
            .await
            .expect("send");
        server.await.expect("server");
        let head = captured.lock().expect("captured").clone();
        head
    }

    #[tokio::test]
    async fn the_agent_names_itself_on_the_wire() {
        let head = capture(client()).await;

        assert!(
            head.contains("user-agent: ari-base-desktop/"),
            "no user-agent in the request head: {head}"
        );
    }

    // The negative control, and the bug itself: this is the request the app used to send, and the
    // one a `NoUserAgent_HEADER` rule refuses. It is here so the assertion above is known to be able
    // to tell the two apart.
    #[tokio::test]
    async fn a_bare_reqwest_client_sends_none() {
        let head = capture(reqwest::Client::new()).await;

        assert!(
            !head.contains("user-agent:"),
            "reqwest started sending an agent of its own, so this module may be unnecessary: {head}"
        );
    }

    #[test]
    fn the_http_client_will_not_send_a_token_to_a_plaintext_host_on_the_network() {
        assert!(secure_base("https://issue.example-a.test").is_some());
        assert!(secure_base("http://localhost:5173").is_some());
        assert!(secure_base("http://127.0.0.1:4000").is_some());
        for bad in ["http://issue.example-a.test", "ftp://a.test", "not a url"] {
            assert!(secure_base(bad).is_none(), "{bad} was accepted");
        }
    }

    /// Every client in the crate comes from here.
    ///
    /// A scan rather than a convention: the failure it prevents is invisible locally (only a
    /// deployment behind that WAF rule refuses the request), so nothing else would catch a new
    /// `reqwest::Client::builder()` until a user's pairing stopped working.
    #[test]
    fn no_other_module_builds_its_own_client() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read src") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                if path == root.join("http.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("read file");
                for (line_no, line) in text.lines().enumerate() {
                    if line.contains("reqwest::Client::new()") || line.contains("reqwest::Client::builder()") {
                        offenders.push(format!("{}:{}", path.display(), line_no + 1));
                    }
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "build these through crate::http so the request carries a User-Agent: {offenders:?}"
        );
    }
}
