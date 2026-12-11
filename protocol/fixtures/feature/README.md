Examples of the **app feature messages** an app feature adds to the protocol (`../../README.md` §3.8, §4.5). They have the same `{ outer, inner }` envelope shape as the top-level fixtures, and `inner.type` is `<feature label>.<name>`. The feature label `board` is the base tests' fake feature (`TEST_FEATURE` in `app/src-tauri/src/base/feature.rs`) — it belongs to no product.

The top level holds one file per base type (33 and 13) and the readers count them all, so app feature messages live in this subfolder.

| File | What |
|---|---|
| `board.card.move.json` | An app feature command bound to a conversation. It starts work (`starts_work`), changes the conversation's `revision` and needs the write-approval class |
| `board.card.list.json` | A read app feature command on the control envelope (`"-"`) |
| `board.card.moved.json` | An app feature event. Recorded only for a conversation that has a conversation row |
| `pages/events-after.json` | Not an envelope. How `/events` puts the same record (`log`) into a page that did not ask for the app feature (`plain`) and one that asked with `&feature=board` (`optedIn`) — the first leaves the app feature events out, and its `cursor` still moves past them |

The readers — the three move together:

- Rust `app/src-tauri/src/base/runtime/feature_protocol.rs` — commands are decoded with the fake feature's table and round-tripped; events are checked to be names in that table.
- TS `packages/agent-client/src/relay/protocol.test.ts` — reads them with `parseFixture(…, { featurePrefix: 'board' })`.
- `protocol/check-fixtures.mjs` — checks the common fields, the direction and the prefix rule. For `pages/` it checks that both pages come from the record.
- `pages/events-after.json` is compared with the route's answer by the tests of Rust `transport/routes/conversations.rs`, and the double in TS `client.test.ts` answers with it as is.
