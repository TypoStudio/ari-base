// RLY-0-3 loopback browser-compatibility spike.
//
// A throwaway HTTP server that models the local `/v1` surface of the relay app
// (design doc §6, dev plan D2) so that a page served from a real HTTPS origin can be
// pointed at `http://127.0.0.1:<port>` in Chromium / Safari / Firefox.
//
// It binds loopback only and enforces a per-deployment origin allow-list (D8).
// It is NOT the production implementation: no crypto, no sessions, no auth.

use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tiny_http::{Header, Request, Response, Server};

const DEFAULT_PORT: u16 = 27411;
const CAPABILITIES_BODY: &str = r#"{"protocolVersions":[1],"spike":true}"#;

// ---------------------------------------------------------------------------
// Origin allow-list
// ---------------------------------------------------------------------------

/// Decide whether a request `Origin` header may be answered.
///
/// Models the per-deployment allow-list of D8: the loopback session is bound to the
/// deployment origin, so only an exact serialized-origin match is accepted.
/// Everything else (missing header, the opaque `null` origin, a `*` entry in the
/// allow-list, a different scheme, host or port) is rejected.
fn origin_allowed(origin: Option<&str>, allow_list: &[String]) -> bool {
    let origin = match origin {
        Some(value) => value.trim(),
        // No Origin header at all: a same-origin or non-CORS request. The real app
        // still refuses, because a browser connection always carries one.
        None => return false,
    };

    // The opaque origin serializes to `null` (sandboxed iframe, `file://`, some
    // redirects). It is not attributable to a deployment, so it never matches -
    // not even when someone puts the literal string in the allow-list.
    if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
        return false;
    }

    // Wildcards are meaningless for a credentialed loopback API and must never be
    // treated as "allow anything", so `*` entries are skipped rather than expanded.
    allow_list
        .iter()
        .filter(|entry| entry.as_str() != "*")
        .any(|entry| entry == origin)
}

/// Normalize an allow-list entry supplied on the command line.
/// Only a trailing slash is forgiven; case and port are compared verbatim because
/// a browser always sends the lowercase serialized origin with an explicit port.
fn normalize_allow_entry(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

struct Args {
    port: u16,
    v6: bool,
    origins: Vec<String>,
}

fn parse_args<I: Iterator<Item = String>>(mut argv: I) -> Result<Args, String> {
    let mut args = Args { port: DEFAULT_PORT, v6: false, origins: Vec::new() };
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--port" => {
                let value = argv.next().ok_or("--port needs a number")?;
                args.port = value.parse::<u16>().map_err(|_| format!("bad port: {value}"))?;
            }
            "--origin" => {
                let value = argv.next().ok_or("--origin needs a value")?;
                args.origins.push(normalize_allow_entry(&value));
            }
            "--v6" => args.v6 = true,
            "-h" | "--help" => return Err(usage()),
            other => return Err(format!("unknown argument: {other}\n\n{}", usage())),
        }
    }
    Ok(args)
}

fn usage() -> String {
    format!(
        "relay-loopback-spike (RLY-0-3)\n\n\
         usage: relay-loopback-spike [--port N] [--v6] --origin <https://example.com> [--origin ...]\n\n\
         --port N     listen port (default {DEFAULT_PORT})\n\
         --v6         also bind [::1] on the same port\n\
         --origin U   allowed browser origin, repeatable. Without one every request is 403.\n"
    )
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn header_value<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn header(name: &str, value: &str) -> Header {
    // Both sides are ASCII literals built by this program, so the parse cannot fail.
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header")
}

/// One stderr line per request, carrying everything the results table asks for.
fn log_request(request: &Request, outcome: &str) {
    let get = |name: &'static str| header_value(request, name).unwrap_or("-").to_string();
    eprintln!(
        "[req] {} {} | Origin={} | Host={} | Sec-Fetch-Site={} | Sec-Fetch-Mode={} | Sec-Fetch-Dest={} | Access-Control-Request-Private-Network={} | User-Agent={} -> {}",
        request.method(),
        request.url(),
        get("Origin"),
        get("Host"),
        get("Sec-Fetch-Site"),
        get("Sec-Fetch-Mode"),
        get("Sec-Fetch-Dest"),
        get("Access-Control-Request-Private-Network"),
        get("User-Agent"),
        outcome
    );
}

fn respond_forbidden(request: Request) {
    // Empty body on purpose: a rejected preflight or request must leak nothing.
    let _ = request.respond(Response::empty(403));
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handle(request: Request, allow_list: &[String]) {
    let origin = header_value(&request, "Origin").map(|s| s.to_string());
    let allowed = origin_allowed(origin.as_deref(), allow_list);
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let path = url.split('?').next().unwrap_or("").to_string();

    if !allowed {
        log_request(&request, "403 origin-rejected");
        respond_forbidden(request);
        return;
    }
    let origin = origin.expect("allowed origin is present");

    if method == "OPTIONS" {
        let requested_headers = header_value(&request, "Access-Control-Request-Headers")
            .unwrap_or("content-type")
            .to_string();
        let wants_private_network =
            header_value(&request, "Access-Control-Request-Private-Network") == Some("true");
        log_request(&request, "204 preflight");

        let mut response = Response::empty(204)
            .with_header(header("Access-Control-Allow-Origin", &origin))
            .with_header(header("Vary", "Origin"))
            .with_header(header("Access-Control-Allow-Methods", "GET, POST, OPTIONS"))
            .with_header(header("Access-Control-Allow-Headers", &requested_headers))
            .with_header(header("Access-Control-Max-Age", "600"));
        // Chromium's private network access check only looks at the preflight.
        if wants_private_network {
            response = response.with_header(header("Access-Control-Allow-Private-Network", "true"));
        }
        let _ = request.respond(response);
        return;
    }

    match (method.as_str(), path.as_str()) {
        ("GET", "/v1/capabilities") => {
            log_request(&request, "200 capabilities");
            let response = Response::from_string(CAPABILITIES_BODY)
                .with_header(header("Content-Type", "application/json"))
                .with_header(header("Access-Control-Allow-Origin", &origin))
                .with_header(header("Vary", "Origin"))
                .with_header(header("Cache-Control", "no-store"));
            let _ = request.respond(response);
        }
        ("GET", "/v1/events") => {
            log_request(&request, "200 sse-open");
            stream_events(request, &origin);
        }
        ("POST", "/v1/echo") => {
            log_request(&request, "200 echo");
            echo(request, &origin);
        }
        _ => {
            log_request(&request, "404");
            let response = Response::empty(404)
                .with_header(header("Access-Control-Allow-Origin", &origin))
                .with_header(header("Vary", "Origin"));
            let _ = request.respond(response);
        }
    }
}

fn echo(mut request: Request, origin: &str) {
    let mut body = String::new();
    if request.as_reader().read_to_string(&mut body).is_err() {
        let _ = request.respond(Response::empty(400));
        return;
    }
    if body.trim().is_empty() {
        body = "null".to_string();
    }
    let response = Response::from_string(body)
        .with_header(header("Content-Type", "application/json"))
        .with_header(header("Access-Control-Allow-Origin", origin))
        .with_header(header("Vary", "Origin"))
        .with_header(header("Cache-Control", "no-store"));
    let _ = request.respond(response);
}

/// Hand-written SSE response. The raw socket is taken over so every tick can be
/// flushed immediately - a buffered/chunk-collecting response would hide whether
/// the browser really keeps the stream open.
fn stream_events(request: Request, origin: &str) {
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/event-stream\r\n\
         Cache-Control: no-store\r\n\
         Connection: keep-alive\r\n\
         X-Accel-Buffering: no\r\n\
         Access-Control-Allow-Origin: {origin}\r\n\
         Vary: Origin\r\n\
         \r\n"
    );
    let mut writer = request.into_writer();
    if writer.write_all(head.as_bytes()).is_err() || writer.flush().is_err() {
        return;
    }
    // Retry hint first, then one `tick` per second until the browser goes away.
    if writer.write_all(b"retry: 2000\n\n").is_err() {
        return;
    }
    let started = Instant::now();
    let mut counter: u64 = 0;
    loop {
        thread::sleep(Duration::from_secs(1));
        counter += 1;
        let frame = format!(
            "event: tick\ndata: {{\"n\":{},\"uptimeMs\":{}}}\n\n",
            counter,
            started.elapsed().as_millis()
        );
        if writer.write_all(frame.as_bytes()).is_err() || writer.flush().is_err() {
            eprintln!("[sse] stream closed after {counter} ticks");
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn serve(server: Server, allow_list: Arc<Vec<String>>) {
    for request in server.incoming_requests() {
        let allow_list = Arc::clone(&allow_list);
        // One thread per request: /v1/events blocks for as long as the browser holds
        // the stream, so the accept loop must not be the thing that serves it.
        thread::spawn(move || handle(request, &allow_list));
    }
}

fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    if args.origins.is_empty() {
        eprintln!("[warn] no --origin given: every request will be answered with 403.");
    }
    let allow_list = Arc::new(args.origins.clone());

    // Loopback only. Never 0.0.0.0 - design doc §6.
    let v4_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, args.port));
    let v4 = match Server::http(v4_addr) {
        Ok(server) => server,
        Err(err) => {
            eprintln!("[fatal] cannot bind {v4_addr}: {err}");
            std::process::exit(1);
        }
    };
    eprintln!("[boot] listening on http://{v4_addr}");

    let mut handles = Vec::new();
    if args.v6 {
        let v6_addr = SocketAddr::from((Ipv6Addr::LOCALHOST, args.port));
        match Server::http(v6_addr) {
            Ok(server) => {
                eprintln!("[boot] listening on http://[::1]:{}", args.port);
                let allow_list = Arc::clone(&allow_list);
                handles.push(thread::spawn(move || serve(server, allow_list)));
            }
            Err(err) => eprintln!("[warn] cannot bind [::1]:{}: {err}", args.port),
        }
    }
    eprintln!("[boot] allowed origins: {:?}", allow_list);
    eprintln!("[boot] routes: GET /v1/capabilities, GET /v1/events, POST /v1/echo");

    serve(v4, allow_list);
    for handle in handles {
        let _ = handle.join();
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|e| normalize_allow_entry(e)).collect()
    }

    #[test]
    fn exact_origin_matches() {
        let allow = list(&["https://issue.example.com", "http://localhost:5173"]);
        assert!(origin_allowed(Some("https://issue.example.com"), &allow));
        assert!(origin_allowed(Some("http://localhost:5173"), &allow));
        // A trailing slash in the allow-list entry is forgiven, browsers never send one.
        assert!(origin_allowed(Some("https://a.example"), &list(&["https://a.example/"])));
    }

    #[test]
    fn missing_and_null_origins_are_rejected() {
        let allow = list(&["https://issue.example.com", "null"]);
        assert!(!origin_allowed(None, &allow));
        assert!(!origin_allowed(Some(""), &allow));
        // `null` stays rejected even when someone puts it in the allow-list.
        assert!(!origin_allowed(Some("null"), &allow));
        assert!(!origin_allowed(Some("NULL"), &allow));
    }

    #[test]
    fn wildcard_entry_allows_nothing() {
        let allow = list(&["*"]);
        assert!(!origin_allowed(Some("https://evil.example"), &allow));
        assert!(!origin_allowed(Some("*"), &allow));
        // A `*` next to a real entry must not widen that entry.
        let mixed = list(&["*", "https://issue.example.com"]);
        assert!(origin_allowed(Some("https://issue.example.com"), &mixed));
        assert!(!origin_allowed(Some("https://evil.example"), &mixed));
    }

    #[test]
    fn scheme_host_and_port_must_all_match() {
        let allow = list(&["https://issue.example.com", "http://localhost:5173"]);
        assert!(!origin_allowed(Some("http://issue.example.com"), &allow)); // scheme
        assert!(!origin_allowed(Some("https://issue.example.com:8443"), &allow)); // port
        assert!(!origin_allowed(Some("https://evil.issue.example.com"), &allow)); // host
        assert!(!origin_allowed(Some("http://localhost:5174"), &allow)); // port
        assert!(!origin_allowed(Some("http://localhost"), &allow)); // implied port
    }

    #[test]
    fn args_parse_port_and_repeated_origins() {
        let argv = ["--port", "30001", "--v6", "--origin", "https://a.example/", "--origin", "https://b.example"]
            .into_iter()
            .map(String::from);
        let args = parse_args(argv).expect("parses");
        assert_eq!(args.port, 30001);
        assert!(args.v6);
        assert_eq!(args.origins, vec!["https://a.example", "https://b.example"]);
    }
}
