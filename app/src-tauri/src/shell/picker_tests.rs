//! Source contracts for the React home and the six separate bundled entry pages.

pub(super) const ADAPTER: &str = include_str!("../../../src/platform/tauri.ts");

/// Literal calls in the typed adapter. The TS AST audit also rejects computed/aliased calls.
pub(super) fn invoked_commands(source: &str) -> Vec<&str> {
    let mut calls: Vec<_> = source.split("ipc('").skip(1)
        .map(|rest| rest.split('\'').next().unwrap()).collect();
    calls.sort();
    calls.dedup();
    calls
}

pub(super) fn calls_between(start: &str, end: &str) -> Vec<&'static str> {
    invoked_commands(ADAPTER.split_once(start).unwrap().1.split_once(end).unwrap().0)
}

#[test]
fn every_production_page_has_no_inline_script() {
    for page in crate::ui_update::PAGES {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let html = std::fs::read_to_string(root.join(&page[1..])).unwrap();
        let name = page.trim_start_matches('/').trim_end_matches(".html");
        assert_eq!(html.matches("<script").count(), 1, "{page}");
        assert!(html.contains(&format!("<script type=\"module\" src=\"/src/{name}.tsx\">")), "{page}");
        for forbidden in ["<style", "style=", "onload=", "onclick="] {
            assert!(!html.contains(forbidden), "{page}: {forbidden}");
        }
    }
}

#[test]
fn home_never_prefills_an_inherited_or_external_address() {
    let source = include_str!("../../../src/screens/Home.tsx");
    assert!(source.contains("useState('')"));
    assert!(!source.contains("servers[0]"));
    assert!(!source.contains("server_to_prefill"));
    assert!(source.contains("confirmed"), "inherited addresses remain marked");
    for input in ["location.", "window.name", "postMessage", "URLSearchParams"] {
        assert!(!source.contains(input), "{input}");
    }
}

/// The home page's slice of the adapter: the picker's commands and its way to the 단독버전 page, which
/// the page offers only in a build with that module (the two groups are granted as separate files).
#[test]
fn the_home_calls_exactly_what_it_is_granted() {
    let called = calls_between("listServers:", "getCapabilities:");
    let mut granted = [crate::command_names::PICKER, crate::command_names::STANDALONE_ENTRY].concat();
    granted.sort();
    assert_eq!(called, granted);
}
