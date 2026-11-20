//! Source contracts for the bundled entry pages and the typed adapter they all call through.

pub(super) const ADAPTER: &str = include_str!("../../../../src/base/platform/tauri.ts");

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
        // The sample's entry is `app/src/notes/main.tsx`, every other page's `app/src/base/<page>.tsx`.
        let entry = if name == "notes" { "notes/main.tsx".to_string() } else { format!("base/{name}.tsx") };
        assert!(html.contains(&format!("<script type=\"module\" src=\"/src/{entry}\">")), "{page}");
        for forbidden in ["<style", "style=", "onload=", "onclick="] {
            assert!(!html.contains(forbidden), "{page}: {forbidden}");
        }
    }
}
