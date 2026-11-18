//! The picker screen follows the same design rule as the settings window: its stylesheet draws from
//! `theme.css` and writes no colour of its own. See "설정창 디자인" in CLAUDE.md.

const PICKER_CSS: &str = include_str!("../../../src/picker.css");
const THEME_CSS: &str = include_str!("../../../src/theme.css");
/// The page column's width and inset, shared with the other pages (`--page-width`, `--page-pad`).
const BASE_CSS: &str = include_str!("../../../src/base.css");
const PICKER_TS: &str = include_str!("../../../src/picker.ts");
const PICKER_HTML: &str = include_str!("../../../picker.html");

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// Every `var(--x)` used in `css`.
fn used_tokens(css: &str) -> Vec<&str> {
    css.split("var(--")
        .skip(1)
        .map(|rest| rest.split(|c| !is_token_char(c)).next().unwrap_or(""))
        .collect()
}

/// Whether the theme declares `--name:`.
fn defined(theme: &str, name: &str) -> bool {
    theme.match_indices(&format!("--{name}")).any(|(at, whole)| {
        theme[at + whole.len()..].trim_start().starts_with(':')
    })
}

/// CSS with its comments taken out, so prose about a colour is not mistaken for one.
fn without_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find("*/")
            .map_or("", |end| &rest[start + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// The commands a page's source calls by name, sorted: `invoke('x', …)` and `invoke<T>('x', …)`.
pub(super) fn invoked_commands(source: &str) -> Vec<&str> {
    let mut called: Vec<&str> = source
        .match_indices("invoke")
        .filter_map(|(at, _)| {
            let rest = &source[at + "invoke".len()..];
            let rest = rest
                .strip_prefix('<')
                .map_or(rest, |r| r.split_once('>').map_or(r, |(_, r)| r));
            rest.strip_prefix("('")?.split('\'').next()
        })
        .collect();
    called.sort();
    called.dedup();
    called
}

#[test]
fn every_token_the_picker_uses_is_defined_by_the_theme() {
    let css = without_comments(PICKER_CSS);
    let tokens = used_tokens(&css);
    assert!(tokens.len() > 20, "the scan found almost nothing: {tokens:?}");
    for token in tokens {
        assert!(
            defined(THEME_CSS, token) || defined(BASE_CSS, token),
            "--{token} is not in theme.css or base.css"
        );
    }
}

#[test]
fn the_picker_writes_no_colour_of_its_own() {
    let css = without_comments(PICKER_CSS);
    for literal in ["rgba(", "rgb(", "hsl(", "oklch(", "#"] {
        assert!(!css.contains(literal), "{literal} in picker.css");
    }
    // Inline styles and SVG presentation attributes would get round the stylesheet check.
    for literal in ["style=", "fill=", "stroke=", "<style"] {
        assert!(!PICKER_HTML.contains(literal), "{literal} in picker.html");
    }
}

/// `script-src 'self'`: the picker's code has to be a file of the bundle.
#[test]
fn the_picker_has_no_inline_script() {
    let opening = PICKER_HTML.matches("<script").count();
    assert_eq!(opening, 1);
    assert!(PICKER_HTML.contains(r#"<script type="module" src="/src/picker.ts">"#));
}

/// What goes into the address field is the app's to decide (`servers::prefill_address`, tested there).
/// Taking it from the list here would prefill an inherited address, which one Enter would confirm.
#[test]
fn the_picker_prefills_only_what_the_app_says() {
    assert!(!PICKER_TS.contains("servers[0]"));
    assert_eq!(PICKER_TS.matches("$url.value =").count(), 1);
    assert!(PICKER_TS.contains("$url.value = prefill"));
    assert!(PICKER_TS.contains("server.confirmed"), "an inherited address is marked as such");
}

/// The commands it calls are the ones its capability grants. A call to anything else would only fail
/// at runtime, in the one screen a user cannot get past.
#[test]
fn the_picker_calls_only_what_it_is_granted() {
    let called = invoked_commands(PICKER_TS);
    assert_eq!(
        called,
        vec![
            "app_version",
            "connect_server",
            "content_filter_error",
            "list_servers",
            "open_server_window",
            "open_standalone_page",
            "probe_server",
            "remove_server",
            "server_to_prefill",
            "set_window_title",
            "standalone_card_state",
            "ui_booted",
        ]
    );
    for command in called {
        let names = crate::command_names::PICKER.iter().chain(crate::command_names::UI_BOOT);
        assert!(names.clone().any(|name| *name == command), "{command}");
    }
}
