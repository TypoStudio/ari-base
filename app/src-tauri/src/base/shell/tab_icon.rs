//! The server's icon in its native tab, and the one place a shell window's title is set (IST-86-4).
//!
//! `NSWindowTab` has no icon property, but `attributedTitle` renders an `NSTextAttachment` beside the
//! text, in both the selected and unselected state and in light and dark mode (checked on macOS 27
//! with a throwaway app before this was written). Once a tab has an attributed title it stops
//! following the window's, so a title change has to rebuild it — hence one function for both.
//! Windows has native windows rather than tabs here and shows no icon.
//!
//! The icon is fetched by this process, not named by the page: always the fixed paths in
//! [`ICON_PATHS`] of a server the user connected to, with redirects off, so nothing a page declares
//! can make the app request another address. Only SVG, ICO and PNG reach the decoder, and only up to
//! [`MAX_ICON_BYTES`].
//! A server with no usable icon simply has none; nothing is shown or logged for it.

// The fetch and the cache have one caller, and it is macOS's.
#![cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tauri::{Manager, Url};

use super::servers;

/// In order. The web app's real icon is the SVG its `index.html` links; `favicon.ico` beside it is
/// still the framework's placeholder, so it is only for servers that have no SVG.
const ICON_PATHS: [&str; 2] = ["/favicon.svg", "/favicon.ico"];
const MAX_ICON_BYTES: usize = 256 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
/// How long an answer stands, a server with no icon included, so a failing one is not asked on
/// every page load.
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);

type Icon = Arc<Vec<u8>>;

/// What is known about each origin's icon. An entry with no bytes is either a fetch in flight or a
/// server without one; both mean "show none for now".
fn cache() -> &'static Mutex<HashMap<String, (Instant, Option<Icon>)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Option<Icon>)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cached(origin: &str) -> Option<Icon> {
    cache().lock().ok()?.get(origin)?.1.clone()
}

/// Claims the fetch of `origin`'s icon if none is fresh. Answers whether the caller should fetch.
fn claim_fetch(origin: &str, now: Instant) -> bool {
    let Ok(mut map) = cache().lock() else {
        return false;
    };
    if map.get(origin).is_some_and(|(at, _)| now.duration_since(*at) < CACHE_TTL) {
        return false;
    }
    map.insert(origin.to_string(), (now, None));
    true
}

/// Whether these bytes are one of the formats handed to the system image decoder. An SVG has to say
/// so near the start: a single-page host answers an unknown path with its HTML.
fn is_supported_image(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let is_svg = (head.trim_ascii_start().starts_with(b"<svg") || head.trim_ascii_start().starts_with(b"<?xml"))
        && head.windows(4).any(|w| w == b"<svg");
    is_svg || bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) || bytes.starts_with(&[0x89, b'P', b'N', b'G'])
}

/// The first of [`ICON_PATHS`] that `origin` answers with a usable image.
async fn fetch_icon(origin: &str) -> Option<Vec<u8>> {
    let client = crate::http::builder()
        .timeout(FETCH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    for path in ICON_PATHS {
        if let Some(bytes) = fetch_one(&client, &format!("{origin}{path}")).await {
            return Some(bytes);
        }
    }
    None
}

/// `url`, or none for anything but a capped, recognisable image answered directly.
async fn fetch_one(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let mut response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response.content_length().is_some_and(|n| n > MAX_ICON_BYTES as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_ICON_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    is_supported_image(&bytes).then_some(bytes)
}

/// Sets a shell window's title, with its server's icon on the tab. `url` is the page it is showing;
/// the picker passes none. An icon is shown only for a server window on a server the user chose.
pub fn show_title(app: &tauri::AppHandle, window: &tauri::WebviewWindow, title: &str, url: Option<&Url>) {
    let _ = window.set_title(title);
    #[cfg(target_os = "macos")]
    {
        let origin = url
            .filter(|_| servers::is_server_window(window.label()))
            .map(|url| url.origin().ascii_serialization())
            .filter(|origin| servers::is_confirmed_now(app, origin));
        render(window, title.to_string(), origin.as_deref().and_then(cached));
        if let Some(origin) = origin {
            if claim_fetch(&origin, Instant::now()) {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { fetch_and_apply(app, origin).await });
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, url);
}

/// Fetches an icon and puts it on every tab already showing that server.
#[cfg(target_os = "macos")]
async fn fetch_and_apply(app: tauri::AppHandle, origin: String) {
    let Some(bytes) = fetch_icon(&origin).await else {
        return;
    };
    let icon: Icon = Arc::new(bytes);
    if let Ok(mut map) = cache().lock() {
        map.insert(origin.clone(), (Instant::now(), Some(Arc::clone(&icon))));
    }
    for (label, window) in app.webview_windows() {
        if !servers::is_server_window(&label) {
            continue;
        }
        let Some(url) = servers::loaded_url(&window) else {
            continue;
        };
        if url.origin().ascii_serialization() == origin {
            render(&window, servers::window_title(&app, &label, &url), Some(Arc::clone(&icon)));
        }
    }
}

/// Gives the tab an icon beside `title`, or takes the attributed title off so it follows the window.
#[cfg(target_os = "macos")]
fn render(window: &tauri::WebviewWindow, title: String, icon: Option<Icon>) {
    use objc2::runtime::AnyObject;
    let _ = servers::with_window(window, move |w| {
        let Ok(ns_window) = w.ns_window() else {
            return;
        };
        // SAFETY: on the main thread (`with_window`), with a live NSWindow; `tab` is never nil on an
        // NSWindow, and a nil attributed title is what AppKit documents for "use the window's".
        unsafe {
            let tab: *mut AnyObject = objc2::msg_send![ns_window as *mut AnyObject, tab];
            let attributed = icon.and_then(|icon| attributed_title(&title, &icon));
            let value: *const AnyObject = attributed.as_deref().map_or(std::ptr::null(), |a| a);
            let _: () = objc2::msg_send![tab, setAttributedTitle: value];
        }
    });
}

/// `<icon> title`, cut with an ellipsis when the tab runs out of room. None if the image will not
/// decode.
///
/// # Safety
/// Main thread only.
#[cfg(target_os = "macos")]
unsafe fn attributed_title(title: &str, icon: &[u8]) -> Option<objc2::rc::Retained<objc2::runtime::AnyObject>> {
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::{NSData, NSPoint, NSRange, NSRect, NSSize, NSString};

    const SIDE: f64 = 14.0;
    /// `.byTruncatingTail`.
    const LINE_BREAK_TRUNCATING_TAIL: usize = 4;

    let data = NSData::with_bytes(icon);
    let alloc: Allocated<AnyObject> = msg_send![class!(NSImage), alloc];
    let image: Option<Retained<AnyObject>> = msg_send![alloc, initWithData: &*data];
    let image = image?;
    let valid: Bool = msg_send![&*image, isValid];
    if !valid.as_bool() {
        return None;
    }
    let _: () = msg_send![&*image, setSize: NSSize::new(SIDE, SIDE)];

    let attachment: Retained<AnyObject> = msg_send![class!(NSTextAttachment), new];
    let _: () = msg_send![&*attachment, setImage: &*image];
    let bounds = NSRect::new(NSPoint::new(0.0, -3.0), NSSize::new(SIDE, SIDE));
    let _: () = msg_send![&*attachment, setBounds: bounds];

    let with_icon: Retained<AnyObject> =
        msg_send![class!(NSAttributedString), attributedStringWithAttachment: &*attachment];
    let alloc: Allocated<AnyObject> = msg_send![class!(NSMutableAttributedString), alloc];
    let out: Retained<AnyObject> = msg_send![alloc, initWithAttributedString: &*with_icon];

    let text = NSString::from_str(&format!(" {title}"));
    let alloc: Allocated<AnyObject> = msg_send![class!(NSAttributedString), alloc];
    let text: Retained<AnyObject> = msg_send![alloc, initWithString: &*text];
    let _: () = msg_send![&*out, appendAttributedString: &*text];

    let style: Retained<AnyObject> = msg_send![class!(NSMutableParagraphStyle), new];
    let _: () = msg_send![&*style, setLineBreakMode: LINE_BREAK_TRUNCATING_TAIL];
    let key = NSString::from_str("NSParagraphStyle");
    let length: usize = msg_send![&*out, length];
    let _: () = msg_send![&*out, addAttribute: &*key, value: &*style, range: NSRange::new(0, length)];
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    const ICO: [u8; 6] = [0x00, 0x00, 0x01, 0x00, 0x01, 0x00];
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>"#;

    /// Answers one request with `head` and `body`, and reports the request line it got.
    async fn serve_once(head: &'static str, body: Vec<u8>) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).await.unwrap();
            let line = String::from_utf8_lossy(&request[..read]).lines().next().unwrap().to_string();
            let reply = format!("{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.write_all(&body).await;
            line
        });
        (origin, task)
    }

    #[tokio::test]
    async fn the_icon_comes_from_the_fixed_path_of_that_origin() {
        let (origin, task) = serve_once("HTTP/1.1 200 OK", SVG.to_vec()).await;
        assert_eq!(fetch_icon(&origin).await, Some(SVG.to_vec()));
        assert_eq!(task.await.unwrap(), "GET /favicon.svg HTTP/1.1");
    }

    #[tokio::test]
    async fn a_server_without_the_svg_falls_back_to_the_ico() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut lines = Vec::new();
            for (head, body) in [("404 Not Found", Vec::new()), ("200 OK", ICO.to_vec())] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).await.unwrap();
                lines.push(String::from_utf8_lossy(&request[..read]).lines().next().unwrap().to_string());
                let reply = format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
            lines
        });
        assert_eq!(fetch_icon(&origin).await, Some(ICO.to_vec()));
        assert_eq!(task.await.unwrap(), ["GET /favicon.svg HTTP/1.1", "GET /favicon.ico HTTP/1.1"]);
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (origin, task) =
            serve_once("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil.png", Vec::new()).await;
        assert_eq!(fetch_icon(&origin).await, None);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn an_oversized_or_unrecognised_answer_is_not_an_icon() {
        let mut large = ICO.to_vec();
        large.resize(MAX_ICON_BYTES + 1, 0);
        let (origin, _task) = serve_once("HTTP/1.1 200 OK", large).await;
        assert_eq!(fetch_icon(&origin).await, None, "over the cap");

        // What a single-page host answers for a path it does not have.
        let (origin, _task) = serve_once("HTTP/1.1 200 OK", b"<!doctype html>".to_vec()).await;
        assert_eq!(fetch_icon(&origin).await, None);

        let (origin, _task) = serve_once("HTTP/1.1 404 Not Found", PNG.to_vec()).await;
        assert_eq!(fetch_icon(&origin).await, None);
    }

    /// The AppKit calls themselves: the debug `msg_send!` checks every selector and argument type
    /// against the runtime, so this is what catches a wrong one without a window.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_attributed_title_is_built_from_a_real_icon_and_refuses_a_bad_one() {
        let png = include_bytes!("../../../icons/32x32.png");
        // SAFETY: nothing here touches a window; these classes only build values.
        unsafe {
            assert!(attributed_title("조직 · 나", png).is_some());
            assert!(attributed_title("조직 · 나", &PNG).is_none(), "a header and no image");
        }
    }

    #[test]
    fn only_svg_ico_and_png_reach_the_decoder() {
        assert!(is_supported_image(&ICO));
        assert!(is_supported_image(&PNG));
        assert!(is_supported_image(SVG));
        assert!(is_supported_image(b"\n  <?xml version=\"1.0\"?><svg></svg>"));
        for other in [
            b"<!doctype html><svg></svg>".as_slice(),
            b"<?xml version=\"1.0\"?><item/>".as_slice(),
            b"GIF89a".as_slice(),
            b"".as_slice(),
        ] {
            assert!(!is_supported_image(other));
        }
    }

    #[test]
    fn one_fetch_per_origin_until_the_answer_goes_stale() {
        let origin = "https://claim.example.com";
        let now = Instant::now();
        assert!(claim_fetch(origin, now));
        assert!(!claim_fetch(origin, now + Duration::from_secs(1)), "already claimed");
        assert!(claim_fetch(origin, now + CACHE_TTL), "asked again later");
    }
}
