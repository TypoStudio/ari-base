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

/// `<slug>-desktop/<version>`, the slug from `brand.json`.
///
/// The product and version, which is what a server operator has to work with in an access log
/// when one build behaves differently from another.
pub fn user_agent() -> String {
    concat!(env!("BRAND_SLUG"), "-desktop/", env!("CARGO_PKG_VERSION")).to_string()
}

/// The TLS provider every TLS connection of the app uses, client or server: aws-lc-rs, whose key
/// exchange offers the hybrid post-quantum group X25519MLKEM768 first (rustls's
/// `prefer-post-quantum`), then X25519, P-256 and P-384 for a peer that does not speak it yet. A
/// connection recorded today cannot be opened later by whoever gets a quantum computer, as long as
/// the other side speaks the hybrid group too. Its protocol versions are rustls's safe defaults,
/// TLS 1.3 and 1.2, as before.
pub fn tls_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Makes [`tls_provider`] the process's default, once: what reqwest's clients take (its rustls
/// backend is built without a provider of its own), and what a library that builds its own TLS
/// configuration finds. Called at start (`lib.rs`) before any plugin runs — `tauri-plugin-updater`
/// installs ring when it finds none — and again by [`builder`], so a test that builds a client first
/// gets the same one. A provider already installed is left as it is.
pub fn install_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Losing a race to another thread installing the same one is fine.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

/// A client builder that already carries the agent, on [`tls_provider`]. Callers add their own
/// timeout.
pub fn builder() -> reqwest::ClientBuilder {
    install_tls_provider();
    reqwest::Client::builder().user_agent(user_agent())
}

/// `builder` sending every request over the Unix socket `socket`, when there is one: a server the
/// app runs itself (`runtime::managed_http`). No proxy is consulted for it — reqwest ignores the
/// proxy settings once a socket is set, and they are switched off here as well.
pub fn over_socket(builder: reqwest::ClientBuilder, socket: Option<&std::path::Path>) -> reqwest::ClientBuilder {
    match socket {
        #[cfg(unix)]
        Some(socket) => builder.no_proxy().unix_socket(socket),
        _ => builder,
    }
}

/// A client for the call sites that have no error path for a failed build.
///
/// `build` only fails when the TLS backend cannot be initialised, which is a broken build rather
/// than a runtime condition — every request would fail anyway, so the fallback keeps today's
/// behaviour instead of taking the app down.
pub fn client() -> reqwest::Client {
    builder().build().unwrap_or_else(|_| reqwest::Client::new())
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
            head.contains(concat!("user-agent: ", env!("BRAND_SLUG"), "-desktop/")),
            "no user-agent in the request head: {head}"
        );
    }

    // The negative control, and the bug itself: this is the request the app used to send, and the
    // one a `NoUserAgent_HEADER` rule refuses. It is here so the assertion above is known to be able
    // to tell the two apart.
    #[tokio::test]
    async fn a_bare_reqwest_client_sends_none() {
        install_tls_provider();
        let head = capture(reqwest::Client::new()).await;

        assert!(
            !head.contains("user-agent:"),
            "reqwest started sending an agent of its own, so this module may be unnecessary: {head}"
        );
    }

    /// A throwaway self-signed P-256 certificate for `localhost` and 127.0.0.1, and its key: only
    /// for the handshake below, whose client takes any certificate. Not a secret of anything.
    const TEST_CERT: &str = "-----BEGIN CERTIFICATE-----\nMIIBezCCASCgAwIBAgIUSxPcRENOlocpLJ9HMouz9j8tV4swCgYIKoZIzj0EAwIw\nFDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MTIxNDA0MjAyOVoYDzIxMjYxMTIw\nMDQyMDI5WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjO\nPQMBBwNCAAQJy39q75dGCOsrAn4sQvgh/XwTMFYkhmWUGqpvn8EZCSvmVu7Ss5R7\nJuIlPjulm1y0WeP2pzOIVxT9xXLeolt8o04wTDAdBgNVHQ4EFgQUy+KwvLfXjRfO\n2Rn2ipywb8j00pcwDwYDVR0TAQH/BAUwAwEB/zAaBgNVHREEEzARgglsb2NhbGhv\nc3SHBH8AAAEwCgYIKoZIzj0EAwIDSQAwRgIhALmrmlg+s5aCyC7nsVDRnNrsj/xR\nwcaUJ5faETWe5YvZAiEAquLbM/xlEsg+m50n1m4yZv1PKf9Ix8E8PduAH5xehfM=\n-----END CERTIFICATE-----";
    const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgZNCQopwJlZ4Hrem9\n4tWCnqjYOa4BqEGdF/bgFnCjzIShRANCAAQJy39q75dGCOsrAn4sQvgh/XwTMFYk\nhmWUGqpvn8EZCSvmVu7Ss5R7JuIlPjulm1y0WeP2pzOIVxT9xXLeolt8\n-----END PRIVATE KEY-----";

    #[test]
    fn the_process_provider_offers_the_post_quantum_group_first() {
        install_tls_provider();
        let provider = rustls::crypto::CryptoProvider::get_default().expect("installed");
        let groups: Vec<_> = provider.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups.first(), Some(&rustls::NamedGroup::X25519MLKEM768), "{groups:?}");
        assert!(groups.contains(&rustls::NamedGroup::X25519), "a peer without it still connects: {groups:?}");
    }

    /// A client from [`builder`] against a TLS server on the app's own provider: the handshake
    /// agrees on the hybrid post-quantum key exchange (X25519MLKEM768), not plain X25519.
    #[tokio::test]
    async fn a_client_agrees_on_the_post_quantum_key_exchange() {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        use std::io::{Read as _, Write as _};
        let cert = CertificateDer::from_pem_slice(TEST_CERT.as_bytes()).expect("cert");
        let key = PrivateKeyDer::from_pem_slice(TEST_KEY.as_bytes()).expect("key");
        let config = rustls::ServerConfig::builder_with_provider(tls_provider())
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("server config");
        let config = Arc::new(config);
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().expect("accept");
            let mut conn = rustls::ServerConnection::new(config).expect("connection");
            while conn.is_handshaking() {
                conn.complete_io(&mut tcp).expect("handshake");
            }
            let group = conn.negotiated_key_exchange_group().map(|g| g.name());
            {
                let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
                let (mut head, mut chunk) = (Vec::new(), [0u8; 1024]);
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let read = tls.read(&mut chunk).expect("read");
                    if read == 0 {
                        break;
                    }
                    head.extend_from_slice(&chunk[..read]);
                }
                tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").expect("write");
            }
            conn.send_close_notify();
            let _ = conn.complete_io(&mut tcp);
            group
        });
        let client = builder().danger_accept_invalid_certs(true).build().expect("client");
        let reply = client.get(format!("https://127.0.0.1:{port}/")).send().await.expect("send");
        assert_eq!(reply.status(), 200);
        assert_eq!(server.join().expect("server"), Some(rustls::NamedGroup::X25519MLKEM768));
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
                if path == root.join("base/http.rs") {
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
