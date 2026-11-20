//! Source contracts for the React home (the `servers` module's picker page).

use super::page_tests::calls_between;

#[test]
fn home_never_prefills_an_inherited_or_external_address() {
    let source = include_str!("../../../../src/base/screens/Home.tsx");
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
