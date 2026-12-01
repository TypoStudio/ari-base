The **feature table** of `GET /v1/capabilities`. It is not an envelope message, so it is kept in this subdirectory and not in the parent `fixtures/`
(`check-fixtures.mjs` and the Rust contract test read every `*.json` directly under `fixtures/` as `{ outer, inner }`).

**The source of truth is `capabilities()` in `app/src-tauri/src/base/capabilities.rs`, and this file is written by that function.**
Regenerate it only on purpose:

```
cd app/src-tauri && RELAY_REGEN_FIXTURES=1 cargo test capabilities
```

Run without the environment variable, it **only compares and fails on a mismatch**. Changing one feature to `direct` tells a page
"you may draw this button", so this file must change in the same commit.

v2 has 14 rows — for names and meanings see [`../../README.md`](../../README.md) §8.3. A row that is not in the table means that build does not have that module — modules that come back later (`jobs`, `git` and others) add their own rows. `instructions` is `direct`: the app seals
`conversation.start.instructions` and stores it, applies it by the method set for each runner, and refuses runners that can receive it only as an execution argument with
`instructions_unsupported`.

## Read by both sides

- Rust `app/src-tauri/src/base/capabilities.rs` — the test above compares it with `capabilities()`.
- TS `packages/agent-client/src/transport/LocalRelayTransport.test.ts` — compares `capabilitiesBody()` of the app double
  (`packages/agent-client/src/relay/deviceDouble.ts`) with this table.

A table written twice by hand is normal to drift apart, so if only one side is changed, the test breaks.

`appVersion` and `protocolVersions` are not included — the former changes with every release, and the latter is checked by the Rust version test.
