Each file is a schema example of one agent protocol v2 message — `outer` is the envelope metadata that travels in plaintext (= the AAD fields), and `inner` is the message inside the envelope **written in plaintext** for readability; it is not a real ciphertext sample. For the meaning of the fields, see [`../README.md`](../README.md).

The tests of Rust `app/src-tauri/src/base/runtime/protocol.rs` and TS `packages/agent-client/src/relay/protocol.ts` must **parse every file in this directory without exception**, and when a new message type is added, a fixture is added with it. The top level has one file per type — 33 commands, 13 events.

`variants/` holds a **second example** (a shape with the optional fields emptied or filled) of a type that already has a fixture at the top level. The top level has one file per type and
the readers count them all, so the variants are kept here. The name is `<type>.<what it shows>.json`; the checker and the Rust round-trip test read them.

`feature/` holds examples of the **app feature commands and events** an app feature adds (`../README.md` §3.8, §4.5) — those of the base tests' fake feature (`board`), named `<type>.json`. They do not count toward the 33 and 13 of the top level. `feature/pages/` holds examples of `/events` pages, not envelopes — how the same record is put into a page that did not ask for the app feature and one that did (§4.5).

Check: `yarn check-fixtures` (= `node protocol/check-fixtures.mjs`)
