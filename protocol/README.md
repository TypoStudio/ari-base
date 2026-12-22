# Agent protocol contract v2

`protocolVersion: 2` · design document (internal document, not in the repository): `docs/internal/design-ari-base.md` §5.2·§7·§11(P3)
AG-UI mapping table: [`docs/public/protocol-ag-ui-mapping.md`](../docs/public/protocol-ag-ui-mapping.md)

This document is the message contract that a page (the app's own screen, a standalone screen, or a later authenticated remote server screen) and the app exchange over loopback `/v1`. The envelope, the commands, the events and the validation order are the same for all of them. Where the screen comes from is told by the envelope's `deploymentId` (the page's origin).

**You rarely need to implement this document yourself.** A page inside an app window uses `@ari/agent-client` (connection and store) and `@ari/agent-ui` (screens), and those packages do the connection opening, the envelope, the sequence numbers and the resending. Only a client that does not use those packages is built to this document. Who can connect and how a connection is opened: §8.1. The response to a command: §3.6. The flow of one conversation: §4.4. HTTP failures: §8.2.

The implementation artifacts are derived from this document.

| Artifact | Role |
|---|---|
| `protocol/fixtures/*.json` | Schema examples shared by both implementations. 33 commands and 13 events, one file per type |
| `protocol/fixtures/variants/*.json` | A second example of the same type (with the optional fields left empty or filled) |
| `protocol/fixtures/capabilities/capabilities.json` | The feature table. Rust writes it and TS reads it |
| `protocol/fixtures/feature/*.json` | Examples of app feature commands and events (§3.8, §4.5), from the base tests' fake feature (`board`). `feature/pages/` shows how an `/events` page includes or leaves out app feature events (§4.5) |
| `protocol/check-fixtures.mjs` | Checks that the fixtures have not drifted from this document (`yarn check-fixtures`) |
| `protocol/schema-cases.json` | Shared cases for the subset of the tool-argument schema. `server/base/schema.js`, Rust `toolhost::schema` and `ask/schema.ts` of `agent-client` all run them |
| `app/spike/crypto/vectors.json` · `vectors-v2.json` | Envelope byte vectors. The v1 file is left as it is and the v2 envelope cases sit next to it (§7) |
| `app/src-tauri/src/base/runtime/protocol.rs` | serde structs |
| `packages/agent-client/src/relay/protocol.ts` | TS types |

The byte layout (transcript, AAD, nonce, signature payload) is defined by §2.1 and the vectors in `app/spike/crypto/`. This document fixes the meaning, the issuer and the validation order of the fields that go into that layout.

**What changed from v1.** Commands 60 → 33, events 19 → 13. `conversation.start` lost `kind·orgId·projectId·issueCode` and gained `context?` and `instructions?`, and `workspaceId` became optional. `workspace.register-root` accepts only `{ key }`. The session header is `X-Agent-Session`; there is no event socket (`/v1/ws`) and no server relay path. The history-key, sharing, trigger, quick-conversation, template, git, job and draft commands are removed. A module that comes back adds its own commands and feature table rows.

**What P4 added (the version stays 2, §7).** Only optional fields and feature table rows were added: `runnerId` of `runners.ask` became optional and the response gained `truncated?` and `usage?`; `conversation.tool-call.source?`; `outcome?` on snapshot turns and `source?` on their calls; the key list of `turn.ended.usage`; the account fields of the runner projection; `tools?` and `maxOutputTokens?` of `runner`; `settings.session.roles?`; the `tools` and `accounts` rows of the feature table and `direct` of `instructions`; 11 rejection codes. A page recognizes an older app by the feature table rows and the `commands` list.

**What sub-agents added (the version stays 2, §7).** Only optional fields: `conversation.tool-call.subagent?` and `parentToolUseId?`, `conversation.delta.parentToolUseId?`, and the same on snapshot parts — `subagent?` and `parentToolUseId?` on a `toolCall` part, `parentToolUseId?` on a `text` part. A page that does not know them draws a sub-agent's work inline, as before.

---

## 1. Identifiers

### Common format

- An object ID issued by the app or a page is **`<prefix>_` + 22 base64url characters**. 22 characters is the length of a 128-bit random number encoded without padding (`base64url(randomBytes(16))`). Example: `cmd_zGXqvyeSkOnjFVYyQRmpxw`. `check-fixtures.mjs` requires exactly this issuing rule of the IDs in the fixtures.
- **The receiving rule is slightly wider**: the prefix + 1 to 64 characters of `[A-Za-z0-9_-]`. An ID with a different prefix, an empty one, one of 65 or more characters, or one with any other character (`/`, `.`, `%`, control characters, non-ASCII) is **refused at the decode step**. The app reads an ID as a validating type, so a wrong ID is dropped before it reaches storage, whether in the path parser, the frame or the inner message (§5). If the type were flattened to a string, an `attachmentId` in the place of `conversationId` would pass the schema check.
- `runnerId` and `turnId` do not require a prefix — `[A-Za-z0-9_-]`, 1 to 128 characters. The app uses both only for lookup, and the runner ID must let the account model (P4) use its own prefix. A user turn is called by the `cmd_` ID of the command that made it.
- Only `deploymentId` is an exception, an origin string. `generation`, `seq`, `revision`, `keyGeneration` and `expiresAtMs` are integers, not IDs.
- **An ID chosen by a page never becomes a path component.** An attachment file is named by the digest of its ID, and a session directory by a UUID that the app makes.
- The JSON serialization rules are the same as in `app/spike/crypto/vectors.json` — keys are camelCase, `direction` is a kebab-case string, u32 and u64 are JSON numbers (all kept at or below `Number.MAX_SAFE_INTEGER`).

### Scope of uniqueness — everything is unique only under an origin

One app talks with several screens at the same time (the app's own screen, a standalone window, a later remote server), and **each screen issues IDs independently**. So an ID whose "Uniqueness" column in the table below says "under origin" can have the same value in two origins. A key in storage, a key for de-duplication and a key of an in-memory map are **always an `(origin, <id>)` tuple**. Using a bare string as the key mixes data between screens. An ID of another origin gets the same answer as "not found" (telling them apart would allow probing).

### Table

| Identifier | Issuer | Uniqueness | Format | Lifetime |
|---|---|---|---|---|
| `deploymentId` | The app sets it from the page origin of that window | Global. This value is itself the namespace of all other IDs | A canonical origin (scheme+host+port, no path, query or fragment) — `http://127.0.0.1:23456`. A screen bundled in the app has the reserved value **`app://bundled`** | When the origin changes it is a new namespace. The workspaces and conversations of the previous origin are not visible |
| `conversationId` | The page proposes it with `conversation.start` and **the app confirms** | Under origin | `conv_` + body. A control envelope that is not tied to a conversation has the reserved value `"-"` (§2.3) | As long as the conversation record remains. It stays when the generation changes |
| `commandId` | Page | Under origin. **The de-duplication key is `(origin, commandId)`** | `cmd_` + body | The retention period of the command record. A resend must use the same value again |
| `clientRequestId` | The page (tab), per request | Under origin | `req_` + body | One request. It **does not change** when resent |
| `permissionId` | **The app runtime**. An opaque value unrelated to the CLI's original request ID | Under origin | `perm_` + body | Until it is decided or closed (there is no expiry time, §4.4). Only the first response applies |
| `attachmentId` | The page (`attachment.put`) or the app (`attachment.pick`) | Under origin | `att_` + body | Until the owning conversation is removed. And the app removes an attachment made more than **24 hours** ago when it starts — those of the control conversation (`-`) and those of conversations alike |
| `workspaceId` | **The app**, in `workspace.register-root` | Under origin | `wks_` + body | Until `workspace.remove` |
| `runnerId` | The app (runner registration) | The whole app (a runner is a setting of this computer) | `[A-Za-z0-9_-]`, 1 to 128 characters | Until the runner is removed |
| `turnId` | The app runtime | Under conversation | `[A-Za-z0-9_-]`, 1 to 128 characters | Same as the conversation |
| `generation` | The page **proposes** it in `conversation.start` and `conversation.resume` and the app confirms it. The only time the app raises it by itself is restart recovery (§4.4) | Monotonically increasing under `(origin, conversationId)` — it never goes down | u32. 1 and up for a conversation, `0` for a control envelope | The whole life of the conversation |
| `seq` | Two things depending on context — §3.1 | Outer: `(session key, direction)` · inner event: `(origin, conversationId, generation)` | u64, from 0 | Outer: from 0 for each session; inner: from 0 for each generation |
| `expectedRevision` | The page puts in the last `revision` it saw | The `revision` of a conversation increases monotonically under `(origin, conversationId)` | u32 or `null` | One command |
| `expiresAtMs` | Sender | — | u64, Unix epoch milliseconds | Short for a command (30 seconds suggested), a delivery margin for an event (60 seconds suggested) |
| `keyGeneration` | The page proposes it in the handshake and **the app enforces monotonicity** | Monotonically increasing under `(origin, senderId)` | u32, from 0 | Replaced when the session is renegotiated |

`senderId` and `targetId` are `brw_…` on the page side and `dev_…` on the app side (the places swap when the direction changes). Together with the `pairingId` of the handshake transcript they are shapes left as a seam for the remote server connection (T3). None of the three is a means of authentication — the identity of a command is the signature and the session key.

---

## 2. The envelope

### 2.1. The outer JSON

```jsonc
{
  "protocolVersion": 2,
  "deploymentId": "http://127.0.0.1:23456",
  "keyGeneration": 0,
  "senderId": "brw_19CAqY3_VUp3r-nz-R9mxA",
  "targetId": "dev_5BsJZSPshSbKBs11uZRzuQ",
  "conversationId": "conv_eBDSuDrJ2V6vMAmsykyHJg",
  "seq": 1,
  "expiresAtMs": 1789000030000,
  "direction": "browser-to-device",
  "ciphertext": "j5_3EIpE…",      // base64url, ct‖16B tag of AES-256-GCM
  "signature": "1xFehXpK…"        // base64url, 86 characters. Only on commands, not on events
}
```

- **`deploymentId` is the page's origin.** A screen bundled in the app has `app://bundled`. The field name is the same as in v1 — the header of the vectors uses this name, and only the meaning of the value changed, from "deployment server" to "the screen's origin".
- **The first 9 fields are the AAD fields.**
  `AAD = "SITKRELAY-AAD-v1" ‖ u8(protocolVersion) ‖ lp(deploymentId) ‖ u32(keyGeneration) ‖ lp(senderId) ‖
  lp(targetId) ‖ lp(conversationId) ‖ u64(seq) ‖ u64(expiresAtMs) ‖ u32(direction)` — `lp` is a u16 big-endian length + UTF-8 bytes, and all integers are big-endian. The key order of the JSON has no meaning — the AAD is rebuilt from this byte layout, not from the JSON.
- `nonce = u32(direction) ‖ u64(seq)`. `direction` is `"device-to-browser"` (1) · `"browser-to-device"` (2).
- The labels `SITKRELAY-*` are not changed. The one byte that v2 changes is `u8(protocolVersion)`.
- `ciphertext` and `signature` are not part of the AAD. The AEAD itself protects `ciphertext`, and `signature` covers `SHA-256(ciphertext)`.
- No one can change an outer field. All 9 are AAD, so changing even one character makes the AEAD fail to open.
- The inner plaintext is a JSON "inner message". It is serialized as UTF-8 and put into the AEAD as it is. The key is the per-direction session key derived by the handshake.

### 2.2. The command frame — the signature binding is outside the envelope

A command signature must be verified **before** decryption (§5), so the values that the signature covers and that are not in the envelope travel in the transport frame.

```jsonc
// POST /v1/conversations/:conversationId/commands
{
  "binding": {
    "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw",
    "clientRequestId": "req_8Tdjvus_SJ8G80rLWleiEA",
    "targetDeviceId": "dev_5BsJZSPshSbKBs11uZRzuQ",
    "generation": 1
  },
  "envelope": { /* §2.1 */ }
}
```

- The remaining fields of the signature payload (`deploymentId`, `conversationId`, `seq`, `expiresAtMs`) are **read from the envelope**. `CommandBinding` = the 4 of the frame + the 4 of the envelope.
- The 4 values of the frame are **also in the inner plaintext, the same**. After decryption they are compared, and a mismatch is refused.
- De-duplication uses `binding.commandId`, `binding.clientRequestId` and `envelope.conversationId` as storage keys **before** the inner message is opened (§5 step 5), so the app already filters them with the receiving rule of §1 when it parses the frame body.
- A fixture omits the frame and holds only `{ outer, inner }`.
- An event has no frame and no signature. The per-direction session key authenticates the sender of an event.

### 2.3. An envelope not tied to a conversation

`conversationId` is an AAD field, so it cannot be omitted. A command outside a conversation, such as the feature, runner, settings, workspace and attachment lists, uses the reserved value **`"-"`**. It is the only exception to the prefix rule, and it is bound into the AAD as a length-prefixed string, so a control envelope and a conversation envelope never mix. A control command is sent with `POST /v1/conversations/-/commands`, with `generation` `0` and `expectedRevision` `null`.

---

## 3. Inner command messages

### 3.0. Common fields

The `inner` of every command must have the following.

| Field | Meaning |
|---|---|
| `type` | A string from the list in §3.2 |
| `commandId` | The `(origin, commandId)` de-duplication key |
| `clientRequestId` | The request correlation key. Kept when resent |
| `conversationId` | Must equal the outer value |
| `generation` | The target run generation — carry the value read from the snapshot as it is (§4.4). `0` for a control command |
| `issuedAtMs` | Time of sending |
| `expectedRevision` | u32 or `null` (§3.3) |

### 3.1. Do not mix the two `seq`s

They have the same name but are different counters. Merging them into one causes **nonce reuse**.

| | Outer `outer.seq` | Inner event `inner.seq` |
|---|---|---|
| Scope | `(session key, direction)` | `(origin, conversationId, generation)` |
| Role | The last 8 bytes of the AEAD nonce + the sequence number that prevents replay | Runtime event order and cursor |
| Gaps | Allowed (a unit of transport) | **Not allowed**. A gap is a loss, so the snapshot is read again |
| Reset | 0 when `keyGeneration` changes | 0 when `generation` changes |
| Present in commands too | Yes | No |

Even with several conversations, the outer `seq` of one session shares **one counter**.

**The outer `seq` must grow in the order frames reach the app.** The app checks that a frame's `seq` is greater than the largest value already accepted in that session **before** the signature and de-duplication. If it is smaller or equal, or if another frame with the same `seq` is being processed, the answer is an empty 403 (§8.2).

- Send frames in `seq` order. Sealing and signing are asynchronous, so frames made together can go out in reversed order. Therefore put everything from assigning the `seq` to starting the transmission in one line (a single queue). A frame with a lower `seq` that arrives **after** a frame with a higher `seq` has **finished** is refused — this does not happen if you wait for the response to the previous frame.
- A resend is **sealed again with a new `seq`** and keeps the `commandId` (§3.5). `POST`ing the same bytes again gives 403.
- A frame that does not pass validation does not move the counter (§5).

**In the other direction the page checks the app's outer `seq`.** The app numbers its `device-to-browser` envelopes with one counter per session, but they come back on separate requests (several long polls, commands) and may arrive out of order. So the page does not demand growth; it refuses an envelope whose `seq` it has already opened under that session, or one more than 1024 below the highest it has opened — a replay. It checks **after** the AEAD, so an envelope nobody sealed cannot move what it has seen. A new session starts again from nothing (`RelayClient` in `packages/agent-client`, `acceptInboundSeq`).

### 3.2. The command list (33)

The `Confirmation` column — `direct`: provided by the transport layer as is · `native at run time`: the command arrives directly, but the app must go through a confirmation window or a picker window of this computer before it runs (§3.4). If the window cannot be shown or is cancelled, the answer is `command.rejected { code: "native_confirm_required" }`; if the user refuses, `native_denied`.

| `type` | Fields (besides the common fields) | `expectedRevision` | Confirmation |
|---|---|---|---|
| `conversation.start` | `runnerId`, `model`, `mode` · optional `workspaceId`·`title`·`context`·`instructions` | fixed `null` | direct |
| `conversation.prompt` | `text` · optional `attachmentIds[]` | required | direct |
| `conversation.interrupt` | `turnId`, `reason` | required | direct |
| `conversation.stop` | `reason` | required | direct |
| `conversation.resume` | `runnerId`, `resumeFromEventSeq` | required | direct |
| `conversation.set-model` | `model` | required | direct |
| `conversation.set-mode` | `mode` | required | direct (a mode that widens permission is native at run time) |
| `conversation.set-effort` | `effort` (empty string = the runner's default) | required | direct |
| `conversation.remove` | none — the envelope's `conversationId` is the target | `null` | direct |
| `permission.respond` | `permissionId`, `turnId`, `requestHash`, `decision` (`allow`\|`deny`), `optionId` · optional `answers` | fixed `null` (§3.3) | direct (write and execute approvals are native at run time) |
| `workspace.list` | none | `null` (read) | direct |
| `workspace.set-defaults` | `workspaceId` · optional `defaultRunnerId`·`defaultModel`·`extraPrompt`·`defaultEffort` | `null` | direct |
| `workspace.register-root` | `key` | `null` | native at run time (folder picker window) |
| `workspace.remove` | `workspaceId` | `null` | direct |
| `workspace.cli-sessions` | `workspaceId` · optional `limit` | `null` (read) | direct |
| `attachment.put` | `attachmentId`, `filename`, `mimeType`, `byteLength`, `sha256`, `chunkIndex`, `chunkCount`, `data` | `null` | direct |
| `attachment.list` | none | `null` (read) | direct |
| `attachment.preview` | `attachmentId` · optional `maxBytes` | `null` (read) | direct |
| `attachment.remove` | `attachmentId` | `null` | direct |
| `attachment.pick` | none | `null` | native at run time (file picker window) |
| `capabilities.get` | none — the response is the body of `GET /v1/capabilities` without `deploymentId` and `deviceId`. `commands` holds the 33 names of this table, followed by the app feature's commands (§3.8) | `null` (read) | direct |
| `metrics.get` | none | `null` (read) | direct |
| `runners.list` | optional `includeUnavailable` | `null` (read) | direct |
| `runners.probe` | none | `null` (read) | direct |
| `runners.add` | `runner` | `null` | native at run time if outside the presets |
| `runners.update` | `runnerId`, `runner` | `null` | native at run time if outside the presets |
| `runners.remove` | `runnerId` | `null` | direct |
| `runners.test` | `runnerId` | `null` (read) | direct |
| `runners.models` | `runnerId` | `null` (read) | direct |
| `runners.ask` | `prompt` · optional `runnerId`·`model`·`attachmentIds[]`·`effort` | `null` | direct |
| `settings.get` | none | `null` (read) | direct |
| `settings.put` | `session` | `null` | direct |
| `settings.pick-default-cwd` | optional `clear` | `null` | native at run time (folder picker window) |

A `type` that is not in the list is refused at inner message decode. The same holds for the 27 commands removed from v1 (`conversation.share`, `job.*`, `workspace.git-*`, `workspace.run-task`·`create-branch`·`propose-file-change`·`pick-folder`, `attachment.put-remote`, `trigger.*`, `templates.*`, `draft.take`, `quick.*`, `browser.register-agreement`).

#### `conversation.start`

```jsonc
{ "type": "conversation.start", …§3.0…,
  "runnerId": "rnr_8_YKxGubwT9Py97i4qTakQ", "model": "claude-opus-5", "mode": "plan",
  "workspaceId": "wks_Dv9-WBNZPiULBKiZyhDXkQ",           // optional
  "title": "로그인 만료 처리",                            // optional
  "context": { "kind": "issue", "id": "DEV-1284",          // optional
               "title": "로그인 만료 처리", "meta": { "priority": "high" } },
  "instructions": "답은 한국어로 한다."                    // optional
}
```

The receiver checks the following **at the decode step**, and if anything is off it stores nothing and refuses.

- `workspaceId?` — if absent, it is the app's default work folder. Only the app's own screen (`app://bundled`) and the standalone origin can use the default folder; any other origin must point at a workspace it registered. **An empty string is not accepted.** An unknown ID or an ID of another origin is refused with `workspace_not_found`, and a workspace whose root is not yet registered is refused with `native_confirm_required`; **it never falls back to the default folder silently**.
- `context?` — `{ kind, id, title?, meta? }`, no other keys. `kind` is 1 to 64 characters of `[A-Za-z0-9_.:-]`, `id` is 1 to 256 characters, `title` is at most 512 characters, and `id` and `title` have no control characters. `meta` is a JSON object that is at most 8 KiB when serialized. The app **does not interpret** this object — it seals it, stores it, and returns it as it is in snapshots and lists. It puts it into no path, storage key, log line or execution argument. It is the place where a product on top of the app (a fork) records "what this conversation is about" (for example, an issue).
- `instructions?` — a string of at most 32 KiB. A role instruction that attaches to that conversation only. The app seals and stores it and applies it in the way set for each runner (a system sentence, a file, a fixed frame before the first prompt). For a runner that can take it only as an execution argument, it is not applied and the command is refused with `instructions_unsupported` — it does not start silently without the instruction. The `instructions` row of the feature table is `direct`, and the P3 app answers `unsupported`.
- `title?` — the title in lists and snapshots. If absent, `context.title` is used. Like `context.title`, at most 512 characters (code points), no control characters. When it is carried to the confirmation window of this computer, invisible format characters (bidirectional controls, zero-width characters and the like) are removed as well.
- If `runnerId` is a runner that speaks a resident session protocol (`stream-json`, `acp`, `app-server`), the conversation runs as a resident session; otherwise it runs on the one-shot path that calls the model once per prompt. The app decides this once from the runner at `conversation.start` — the page does not choose.

#### `workspace.*` — a work folder is registered by `(origin, key)`

- `workspace.register-root { key }` is the **only way** to allow a work folder. There is no path argument. The folder picker window of this computer is the only input, and the window title is **set by the app** — `"<origin name> — 작업 폴더 선택 (<key>)"` (Choose work folder). The origin name is what the app attached when it opened that window; the page cannot set it. Only one folder or file picker window is open at a time; if one is already open, the answer is `native_confirm_required`.
- `key` matches `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$` and is compared byte by byte. It is a storage key and is only shown in the window title; it never becomes a path component. A fork puts in its own identifier (for example `<organization>/<project>`). The same `key` of the same origin is the same workspace — calling it again goes through the window and then changes the root of that workspace, and a new `key` makes a new row. The response is one item of `workspace.list`.
- Some folders cannot be chosen: the home directory and its ancestors (including the same directory under a different spelling — compared by file identity), the standard user folders of the home, a volume root, a dot directory directly under the home (`.ssh`, `.aws`, `.config` and so on) and everything under it, `~/Library`, the app's data directory, and system directories. Choosing one gives `command.rejected { code: "runtime_error" }` with a reason sentence written by the app, and nothing is stored.
- **A workspace belongs to the origin that registered it.** Another origin does not see it in `workspace.list`, and naming its ID gives `workspace_not_found`. To use the same folder from another origin, that origin must choose it again.
- The execution directory is decided again **at every run**. Each time the app starts or restarts a conversation, it normalizes the workspace root of that origin, checks that it is inside that origin's allowed roots, and then passes that path. If after registration the root has become a symbolic link that points outside the allowed area, it does not run.
- The `workspace.list` response is `{ workspaces: [ { workspaceId, key, defaultRunnerId, defaultModel, defaultEffort, hasRoot, registeredAt } ] }` (§8). For the screens of this computer, the chosen folder `root` is added — showing it to the user who chose that folder is not a leak. The stored `extraPrompt` is also added only for the screens of this computer (so that the settings window shows it and can clear it). Neither is in a relayed response or in `GET /v1/workspaces`.
- `workspace.cli-sessions` answers the conversations the CLI already has on disk, **per workspace** — `{ sessions: [ { sessionId, title, modifiedAt } ] }`. The directory is decided by the execution directory rule above, and there is no path in the request or the response. The app cuts `limit` at 100 entries.

#### Removing a conversation

`conversation.remove` has **no fields.** The conversation to remove is the envelope's `conversationId`, so it goes through the same ownership check as the other `conversation.*` commands. The response is `{ removed: true }`, and the app removes together the conversation record (rows, events, pending permissions), the session (child process, transcript directory) and the attachment files of that conversation. A conversation that does not exist gives `command.rejected { code: "no_conversation" }`. The finished command records of that conversation (§3.5) are removed too, but the de-duplication record of `conversation.remove` itself is **kept** — a resend must be answered with the recorded success.

#### Runners

**Every `runners.*` response passes through the same masking projection** — `{ runnerId, kind, type, name, models, protocol, hasApiKey,
envCount, env?, billing, managed, tools, ask, prices, defaultEffort?, defaultMode?, defaultModel?, modelLabels?, signedIn?, limited?,
quota?, oneshot?, promptInArgv? }`. The executable path, the arguments and the base URL appear in no
response. `apiKey` only comes in and never goes out — it goes to the OS credential store, and the response has only
`hasApiKey: bool`. For a CLI runner's environment variables (`env`), the names come back, and **the value of a key that looks like a credential is an empty string** (an empty value in `update`
means "keep the stored value").

- Account fields (one runner is one account). `billing` is one of `subscription`, `metered` and `local`, and **the app derives it** —
  an HTTP runner without a key is `local`, whether or not the address is loopback; an HTTP runner with a key, or a CLI runner that has an environment variable that looks like a credential, is `metered`;
  any other CLI runner is `subscription` (the CLI's own login). `managed` says whether the account uses a settings folder the app created,
  `signedIn?` says whether that login was confirmed, and `limited?` says whether the CLI reported that it hit a limit and no turn has succeeded since.
  `tools` says whether this runner's conversations use the app's tools — `always`, `per-model` (the app checks for each model), `opt-in` (only when the account has
  `tools: "on"`) or `none`. `oneshot?` is the form in which a CLI runner without a resident session runs: `restricted` is a fixed set of arguments without write or execute
  tools, and `unrestricted` is a form that runs without asking, so each conversation goes through this computer's confirmation window.
  `promptInArgv?` says whether the CLI accepts the question only as an execution argument (S-36) — if so it is `true`, and another user of this computer
  can read the question with `ps`. Such a runner does not accept `instructions` (`instructions_unsupported`). Otherwise the field is absent.
  `ask` says whether the runner can be used for `runners.ask`. `prices` is the per-model price the user entered
  `{ [model]: { inPerMTok, outPerMTok } }` (USD per million tokens) and is **always present** — `{}` when there is none. The command that saves prices
  replaces the whole map, so the screen reads this and sends the whole map. It is not a secret.

- Default fields. `defaultEffort` (the default thinking effort) exists only on CLI runners, and `defaultMode` (the default permission mode) exists on every runner —
  both are `null` if not set. `defaultModel?` is present only when a default model was set on the account. When `conversation.start` sends
  `model` and `mode` empty, the app starts with these values (an HTTP runner without `defaultModel` starts with the first model in `models`, `sessions::initial_model`). The default mode is used only by `stream-json` and `app-server` CLI runners and by HTTP
  runners (any other CLI starts with an empty mode), and it goes through the same confirmation as a mode the screen supplied. Thinking effort is
  not in `conversation.start` — the workspace's `defaultEffort` comes first and the runner's own comes after it; a value that the runner's
  protocol does not accept is dropped.
- `quota?` is the remaining limit reported by a CLI runner that runs on a subscription — `{ windows: [{ label, usedPercent?, remainingPercent?,
  resetsAt? }], updatedAt }` (both times are epoch milliseconds). It is absent when nothing is known.
- `protocol` is the protocol that the runner speaks in a resident session (`stream-json`, `acp` or `app-server`), and it is `null` for a runner
  that runs only one-shot. `runners.list` also answers that subset as `sessionRunners: [{ runnerId, protocol }]`. The value is
  derived by the app from the runner kind, so it cannot differ from the session that is actually opened.
- `runners.probe` finds the agent CLIs and local model servers installed on this computer. The response is `{ candidates: [{ kind, type,
  name, available, version?, baseUrl?, models?, needsKey? }] }` and has no executable path. If `version` looks like a path, it is dropped.
  For an HTTP candidate, only loopback addresses are queried, and without credentials; a server that answers 401 or 403 is reported as `needsKey: true` (no models).
- The `runner` in `runners.add` and `runners.update` is **what a page may say** — `{ type, name, model?, models?,
  baseUrl?, binary?, execCommand?, env?, apiKey?, defaultEffort?, defaultMode?, tools?, maxOutputTokens? }`. Any other key
  is refused (§7). `models` is the list of models that the runner offers (in the order in which they are chosen), and an empty array means "clear all" — `model`
  (one model) is read only when `models` is absent. `tools` is `on` or `off`
  (omitting it keeps the current value), and `maxOutputTokens` is the output limit of one model request (the app default is 8192). The page does not set `managed` or the prices
  — only the settings window (on this computer) writes them. `runners.update` and `runners.remove` on a `managed` account give `account_native_only`. If it is outside the presets (`execCommand`, an unfamiliar `baseUrl`), it is saved only after it passes
  **this computer's confirmation window** — that window also shows the names of the environment variables. An environment variable name is the user's
  choice, so the name alone is neither asked about nor rejected (only a name that is empty or has `=` or NUL, and a value that has NUL, give `runtime_error`). If the window cannot be shown, the code is
  `native_confirm_required`; if the user refuses, `native_denied`; if the credential store does not accept the secret value,
  `secret_store_unavailable` — and **all three write nothing**. In `update`, omitting `apiKey` or sending an `env` value as
  an empty string keeps the stored value. A `runnerId` that does not exist gives `runner_not_found`.
- The response of `runners.test` is `{ ok, message }`, and `message` is **a sentence the app wrote**.
- The response of `runners.models` is `{ models }`: what codex and antigravity list, the models a runner the app runs itself lists in its record (the built-in model's added models — its address is a placeholder a page cannot ask), and an empty list for every other runner.
- `runners.ask` asks once and receives an answer, without a conversation — it runs once with no tools, in a dedicated temporary folder, with a 240-second limit,
  and deletes the folder when it ends. The response is `{ text, truncated?, usage? }` — the answer is cut at 1 MiB and marked `truncated: true`.
  If `runnerId` is omitted, the role default is used (`roles.work`, else `roles.chat`, else `defaultRunnerId`), and if all three are
  absent the code is `runner_required`. A runner that cannot guarantee "no tools" gives `ask_runner_unsupported`; a model that the runner does not list,
  or a value that is not a model name, gives `model_not_allowed`; a `prompt` over 48 KiB gives `ask_too_large`; and more than 2 concurrent
  or 30 per minute for each origin gives `ask_busy` (retryable). `attachmentIds[]` must be that origin's attachments, and they cannot be
  attached for an HTTP runner (`attachment_unsupported`). `effort` is `low`, `medium` or `high`, and any other value is ignored.

#### Settings

`settings.get` and `settings.put` are **app-wide** — these settings concern this computer's agent, not a screen.
The shape is `{ session: { idleTimeoutMin, connectMcp, defaultRunnerId?, roles? }, hasDefaultCwd, mcp: { configured } }`, and
`put` reads, changes and writes, preserving values it does not know. `roles` is `{ chat?, work?, screen? }` and each value is `{ runnerId,
model? }` — `chat` is the runner that the conversation picker chooses first, `work` is the runner of a `runners.ask` that names no runner,
and `screen` is the runner that a fork's screen uses. If `put` omits `roles`, the stored value is kept. The `get` response includes `session.roles` only
when it is set — if no role is chosen, the key is absent. `mcp.configured` means
"a tool host exists for this origin now" (`connectMcp` is the user's choice; this says whether the app can actually provide one). `settings.pick-default-cwd` is the window that sets the default work folder. Its only argument is `clear?`,
and `clear: true` returns to the app's default folder without a window. The response has the same shape as `settings.get`, and for this computer's own screens it also gives
the `defaultCwd` path.

#### Attachments

`attachment.*` speaks **only in attachment IDs** — there is no absolute path in a request or a response. The owning conversation is the envelope's
`conversationId`, and for an attachment in a compose box where no conversation exists yet, the control conversation (`-`) takes that place. An attachment command is not a turn, so
it does not queue in the conversation lane.

- `attachment.put` is a chunked upload. `data` is the bytes of that chunk (base64url), and `sha256` is the hash of the **whole file**, so every
  chunk carries the same value — the unpadded base64url of a 32-byte SHA-256, exactly 43 characters (`^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$`),
  checked at decode. Chunks must arrive in order (`chunkIndex` = the number received so far); at the last chunk, if the hash matches the answer is
  `{ attachmentId, complete: true }`, and if not the app sends `command.rejected { code: "attachment_checksum_mismatch" }` and
  deletes the partial file. The response for a middle chunk is `{ attachmentId, complete: false, receivedChunks }`.
- The limits are **10 files per conversation, 25 MiB per file, 100 MiB in total** per conversation; **200 files and 500 MiB in total** per origin; and
  256 KiB per chunk. Going over gives `command.rejected { code: "attachment_limit" }` and **not one byte is written**. The chunk size is
  checked **after** decryption.
- The `attachment.list` response is `{ attachments: [ { attachmentId, name, mime, size, complete } ] }` — no path and no hash.
- The `attachment.preview` response is `{ mime, text, truncated }` for text, `{ mime, thumbnailPng,
  truncated }` for an image that can be inlined, and `{ mime, previewable: false, truncated }` otherwise. The maximum is 64 KiB. `thumbnailPng` is **standard base64
  with padding** (the other byte fields in this document are base64url). The app does not re-encode images, so the format of the bytes is told by
  `mime`, not by the name.
- `attachment.pick` picks a file that already exists on this computer. The only input is the file-selection window, and the chosen file is copied only if it is inside **that origin's**
  allowed roots. The response has the same shape as `attachment.list`.
- An ID that does not exist, an ID of another origin, an ID of another conversation, and an ID whose upload has not finished are all `attachment_not_found`.
- The `attachmentIds[]` of `conversation.prompt` are these IDs. The app turns an ID into a path in its own storage and passes it to the runner, and
  that path does not leave this computer. A conversation with an HTTP runner cannot open paths, so the app puts **only text files, up to 256 KiB combined in one message,**
  into the message — any other format, or a larger attachment, gives `attachment_unsupported`.

#### `metrics.get`

The response has **integer fields only**. No conversation, command or screen identifier is included, and it returns only the figures of the origin that sent
the command. The field list is defined by `app/src-tauri/src/base/metrics.rs` and is not pinned by a fixture — the receiver reads every field
as optional.

### 3.3. The meaning of `expectedRevision`

A conversation has a `revision`. It increases by 1 **each time a command that changes state is accepted**, and the `command.accepted` and `turn.*` events
report the new value.

- The page puts the last `revision` it saw in `expectedRevision`.
- The app compares it with the current `revision` just before acceptance. If they differ, the app **does not execute** and sends `command.rejected { code:
  "revision_conflict", currentRevision }`. The page reads the snapshot again and sends the command with a **new `commandId`**.
- `null` means execute unconditionally. A conversation command that changes state does not use `null`.
- Only `permission.respond` is the exception and uses `null`. A permission response resolves races with the rule that **only the first response applies**. The second response is
  `permission_already_decided`, and the decided state is delivered to all tabs by `permission.decided`.

### 3.4. Native confirmation during a run

Some things arrive as a direct command but need an answer from the user of this computer before they can run — folder and file selection windows, saving a runner that is outside the presets,
approval of write and execute tools, and modes that widen permission. The app shows a window and asks; if it cannot show one it answers `native_confirm_required`,
and if the user refuses it answers `native_denied`. Because they belong to a command, they go out as `command.rejected`, and the deduplication and resend rules apply unchanged. If it happens in the middle of a run (for example, the runner the conversation chose is not logged in), it is `runtime.error { code:
"native_confirm_required" }`. The page shows only "이 컴퓨터의 앱에서 확인이 필요합니다" (Confirmation is needed in the app on this computer) and provides no way around it. `native_confirm_required` means **there was nobody to ask**, and `native_denied` means **the user was asked and refused** — they are different facts.

### 3.5. Idempotency — `(origin, commandId)`

- The app **persists the command and then accepts it**, and only then executes it. The deduplication store remains after a restart.
- If the same `(origin, commandId)` arrives again, the app **does not execute it again and returns the recorded result** — `command.accepted
  { duplicate: true }`, or, if it has already finished, the recorded `command.completed` or `command.rejected`.
- A resend **must use the same `commandId`**. Even if the session was renegotiated and `keyGeneration` and `outer.seq` changed, a command with the same `commandId`
  runs only once.
- Tabs are told apart by `clientRequestId` — it is for returning the result to the tab that requested it, and **it is not used for deduplication.**
- Retention period of command records: a conversation's command records last as long as that conversation exists; the command records and events of the control envelope (`"-"`) and the records left in deleted
  conversations last **24 hours** (the app deletes them when it starts). After that, the same `commandId` is accepted as a new command.

### 3.6. Responses — when and what comes back

- The response to a `POST` is the command's **finished state** — `command.completed` (`outcome` is always `"ok"`) or `command.rejected`.
  The app holds the response until the execution ends: while this computer's confirmation window or selection window is showing, and for `runners.ask` up to 240 seconds.
  `command.accepted` comes back as the response only when a `commandId` that is still running is sent again (`duplicate: true`).
- `conversation.prompt` **ends when it is handed to the runner.** The answer and the end of the turn arrive as events (§4.4).
- The `revision` in the response is the next command's `expectedRevision`. The commands that raise `revision` are the eight `conversation.start`, `prompt`,
  `interrupt`, `stop`, `resume`, `set-model`, `set-mode` and `set-effort`.
- A conversation command's `command.accepted`, `command.completed` and `command.rejected` are also recorded in that conversation's event stream (§8).

| Command | `command.completed.result` |
|---|---|
| `conversation.start` | `{ state }` — `"running"` for a resident session, `"idle"` for the one-shot path. The conversation's actual state is the snapshot's `state` |
| `conversation.prompt` | `{ delivered: true }` for a resident session, `{ accepted: true, turnId }` for the one-shot path |
| `conversation.interrupt` | `{ interrupted }` — `false` if no turn is running on the one-shot path |
| `conversation.stop` | `{ stopped: true }` |
| `conversation.resume` | `{ state }` — the state of the session that came up, in the same lowercase words as a resident session's `state` in the snapshot (§4.4): `"starting"`, `"idle"`, `"running"`, `"exited"`, `"failed"`. A session that has just come up is `"idle"` |
| `conversation.set-model` · `set-mode` · `set-effort` | `{ model }` · `{ mode }` · `{ effort }` — the value received (for `effort`, the value with leading and trailing whitespace trimmed) |
| `conversation.remove` | `{ removed: true }` |
| `permission.respond` | `{ decision }` |

The `result` of every other command is given in each item of §3.2 and in the table of §8.

**Fields that must be present but that the app does not read.** `runnerId` and `resumeFromEventSeq` of `conversation.resume`, `turnId` and `reason` of `conversation.interrupt`,
and `reason` of `conversation.stop`. If they are missing, decoding refuses the command (§7), so send a value in the correct format.
`interrupt` stops the turn that is running in that conversation now, whatever the `turnId` is, and `resume` brings that conversation's session up again
(`runnerId` cannot change the runner).

### 3.7. The values of `mode`, `effort` and `model`

All three are strings that the app passes to the runner as they are. A value that starts with `-` or has a control character is refused with `runtime_error`
(the same holds for `model`, `models[]`, `defaultEffort` and `defaultMode` of `runners.add` and `runners.update`, for `defaultModel` and
`defaultEffort` of `workspace.set-defaults`, and for `model` and `effort` of `runners.ask`) — these values become option values of the CLI.

**`mode`** — the app sorts names into grades only. Whether the runner knows the name is the runner's business.

| `mode` | What the page must have |
|---|---|
| `""` · `default` · `plan` | Nothing |
| `acceptEdits` · `autoEdit` | The write approval for that conversation's runner. The app's own screens start with it; any other origin goes through this computer's confirmation window (§3.4) |
| Every other name — `bypassPermissions`, `dontAsk`, `auto`, and **a name the app does not know** | This computer's confirmation window. The app's own screens — the bundled page (`app://bundled`) and the running standalone's, in the app's own windows (the app's own account, §8) — are accepted without a window; a browser approved outside an app window is not one of them |

- The spelling decides the grade. A wrong name such as `accept-edits` is treated as the bottom row.
- If the confirmation window refuses, the same request from that origin — from the same account of it (§8) — gets `native_denied` for 60 seconds without a window. One question of an account is on screen at a time.
- **What a yes covers.** A yes is held for the conversation's **runner**, in the working folder and under the mode the window
  named, for the **account** the conversation was started as (§8), on that origin — not for one conversation: another
  conversation of the same account with the same runner, folder and mode is not asked again. Another account's window on the
  same origin is asked for itself. It is held in memory until the app quits, and ends earlier with the tray's stop-all-work,
  the origin's removal (from the app, or from the server list), the end of that account's connection (the app checks it
  each time it would use the yes), or an edit or removal of the runner. A conversation's stop or
  removal ends no grant; it only makes a yes to a question that conversation still has on screen grant nothing. The same
  holds for an unrestricted one-shot runner's start and prompts, under a grant of its own that no mode stands for.
- For a conversation on the one-shot path, `set-mode` is narrow: an HTTP runner accepts only `""`, `default`, `plan` and `bypassPermissions`, and a one-shot CLI runner
  accepts nothing (`runtime_error`).
- A mode that can be accepted only by bringing the session up again changes only when the session is resting (`idle`). Otherwise the code is `runtime_error` with
  `retryable: true` — send it with a new `commandId` after the turn ends.

**`effort`** — decided by the runner's `protocol` (§3.2, Runners). An empty string is the runner's default.

| `protocol` | Values of `conversation.set-effort` |
|---|---|
| `stream-json` | `low` · `medium` · `high` · `xhigh` · `max` |
| `app-server` | `low` · `medium` · `high` · `xhigh` |
| `acp` | None — if the session is alive, `runtime_error` |

The app passes the value of `set-effort` on without checking it against this list. The list is used only to filter the default (`defaultEffort`).

**`model`** — `conversation.set-model` is accepted in a live session only by a `stream-json` runner (any other protocol gives
`runtime_error`). If there is no session, the app stores it as the value for the next run.

### 3.8. App feature commands

The feature of a product that forks the app (`AppFeature`) can add its own commands. The table of 33 above stays as it is; the app feature's commands are a second table beside it.

- The **name** is `<feature label>.<name>` (for the label `board`, `board.card.move`). The name part is ASCII letters, digits, `.` and `-`, with no empty piece. It cannot equal a name of the base table (even if the label is `conversation`, `conversation.start` is the base's).
- The **fields** are the common fields of §3.0 plus the app feature's fields. The common fields are checked in the same format as for a base command; the app feature's fields are checked by the feature at decode — an unknown field is refused, like the base's `deny_unknown_fields`.
- **Class** — the feature declares four facts for each command, and the app applies the gates it applies to base commands by type according to them.

  | Class | Meaning |
  |---|---|
  | Bound to a conversation | `conversationId` is a conversation of this origin. Otherwise it is the control envelope `"-"`. An envelope that does not match the class is refused at decode |
  | Starts work | A pause (`paused`) and an inactive lease (`lease_inactive`) refuse it. If bound to a conversation, it waits behind that conversation's turn |
  | Changes state | Accepting it raises the conversation's `revision` (§3.3). `expectedRevision` is compared first. Bound commands only |
  | Needs elevation | From a page without that conversation's tool approval (S-01), the app asks this computer first (`native_denied`, `native_confirm_required`). The app's own screens hold it from the start and are not asked. It looks once more just before it runs; if the approval ended while the command waited, it is refused with `native_confirm_required`. Bound commands only |

- **The same gates**: envelope, signature, deduplication (§3.5), ownership (`scope`), generation, `command.accepted` and `command.completed`/`rejected` are the same as for a base command. Only the run is the feature's.
- An app feature command the app does not know (a build without that feature, a name not in its table) is the same 403 `frame-inner-schema` as an unknown base type. A page sends one only when the feature table has the app feature's row and the name is in `commands` of `capabilities.get`.
- The app feature's **feature table rows** go into `features` beside the base rows, under keys `<feature label>.<name>`. If the app feature adds no rows and no commands, `features` and `commands` are exactly the base's.
- **There is one elevation, the conversation's.** The approval an app feature command asks for and gets is the same as that conversation's tool approval (S-01, `Approve`) — approving an app feature command also approves that conversation's write tools, and an approval got for a tool lets app feature commands run without asking. It is held for the same thing (the conversation's account, runner, folder and mode — §3.7) and ends at the same moments. There is no approval for app feature commands alone.
- A product keeps the table of its feature's commands in its own folder, with its own contract document, fixtures and checker.

---

## 4. Inner event messages

### 4.1. Common fields

`type` · `conversationId` (the same as the outer one) · `generation` · `seq` · `emittedAtMs`.

### 4.2. The list (13)

| `type` | Main fields | Notes |
|---|---|---|
| `conversation.snapshot` | `revision`, `state`, `runnerId`, `model`, `mode`, `title`, `turns[]`, `pendingPermissionIds[]`, `pendingPermissions[]`, `truncatedBeforeSeq` · optional `workspaceId`, `context`, `historyBefore`, `effort` | The start point of the cursor. `seq` is the number of the last event that this snapshot reflects. `workspaceId` is the one chosen at start (the default folder if none), and `context` is exactly the object that came in `conversation.start`. `title` is `start.title`, or `context.title` if there is none. `turns[]` holds `turnId`, `role`, `startedAtMs`, `endedAtMs`, `text` · optional `parts[]`, `outcome` — `parts[]` splits the turn, in the order it was made, into `{ kind: "text", text, parentToolUseId? }` and `{ kind: "toolCall", toolUseId, name, input, inputTruncated?, ok?, source?, subagent?, parentToolUseId? }`. `ok` is present only on a call whose result was recorded, and the result body is not included. `source`, `subagent` and `parentToolUseId` are exactly the recorded call's (only a call that the app's tool host answered has `source: "host"`). A sub-agent's text is a `text` part of its own with `parentToolUseId` — never joined to the main agent's text or to another sub-agent's — and is not part of the turn's `text`, which is the main agent's answer. `outcome` is that turn's `turn.ended.outcome` and is absent while the turn is running |
| `conversation.delta` | `turnId`, `channel`, `textDelta` · optional `parentToolUseId` | An output increment. Deltas may be sent batched. `channel` is `user`, `assistant`, `thought` or `system` (§4.4). `parentToolUseId` marks text a sub-agent wrote (`assistant` or `thought`): the `toolUseId` of the call that started it (§4.4, "Sub-agents") |
| `conversation.tool-call` | `turnId`, `toolUseId`, `name`, `input` · optional `inputTruncated`, `source`, `subagent`, `parentToolUseId` | A tool call and its arguments. `source: "host"` is a call that the app's tool host answered, and its `name` is the host's tool name on every runner. A runner's own tools have no `source`. `subagent: true` is a call that starts a sub-agent: its `input` has `description` (a short label) and `prompt` (the task). `parentToolUseId` is on a call a sub-agent made: the `toolUseId` of the call that started that sub-agent |
| `conversation.tool-result` | `turnId`, `toolUseId`, `ok`, `text` · optional `truncated` | The result of that call. It is paired by `toolUseId`. For a `subagent` call it is the sub-agent's final report, and `ok` says whether the sub-agent finished |
| `turn.started` | `turnId`, `commandId`, `role`, `revision` | Which command made this turn. `role` is always `assistant` — the user's text has no such event (§4.4) |
| `turn.ended` | `turnId`, `commandId`, `outcome`, `revision` · optional `usage` | `outcome`: `completed`\|`interrupted`\|`failed`\|`unknown`. Only the one-shot path emits `interrupted` — a turn of a resident session ends with one of `completed`, `failed` and `unknown` even when it was stopped (§4.4). Every key of `usage` is optional — `contextTokens` and `contextWindow` (the context size of a resident session), `inputTokens`, `outputTokens`, `cacheReadTokens` and `cacheWriteTokens` (the tokens of this turn; for a tool loop, the sum of the steps), and `costUsd` (the cost the runner reported). There are no other keys |
| `turn.unverified` | `turnId`, `reason` · optional `nativeSessionFound` | A turn that is **interrupted and cannot be confirmed** because the app died between the CLI's start and the record of its completion. `reason` is currently only `app_restart`. The prompt is not re-run automatically. If `nativeSessionFound: true`, the page may offer a **manual** resume |
| `permission.requested` | `permissionId`, `turnId`, `requestHash`, `toolName`, `summary`, `options[]`, `expiresAtMs` · optional `native`, `questions`, `change` | The CLI's original request ID stays inside the app. `expiresAtMs` is **always `0`**, and `0` means "no expiry" — the request stays open until it is decided or closed (§4.4). `options[]` has only `{ optionId, label }`. `change` is what a write or edit tool will change (below). `questions` is an array of questions and choices, and the page answers with `permission.respond.answers` (question → chosen choice). `native: true` is a **request that can be answered only on this computer** — the page does not draw an approve button, and the app refuses `permission.respond` with `native_confirm_required`. When it is false the field is not included |
| `permission.decided` | `permissionId`, `turnId`, `decision`, `optionId`, `decidedBy`, `commandId` | Spreads the decided state to the other tabs. `decidedBy` is the key ID of the page that answered (`brw_…`), `"app"` if it was answered on this computer, and `"closed"` if the app closed it because nobody was left to answer — for the latter two, `commandId` is an empty string (§4.4) |
| `command.accepted` | `commandId`, `clientRequestId`, `revision`, `duplicate` | **It is acceptance, not completion of execution** |
| `command.rejected` | `commandId`, `clientRequestId`, `code`, `message`, `currentRevision`, `retryable` | |
| `command.completed` | `commandId`, `clientRequestId`, `outcome`, `revision`, `result` | The response body of a read command is carried here too |
| `runtime.error` | `code`, `message`, `fatal` · optional `commandId` | Includes failures that are not attributed to a particular command |

The events removed in v1 (`job.progress`, `attachment.shared`, `quick.proposal`, `quick.navigate`, `quick.tool-result`,
`quick.decided`) are no longer emitted.

The page's "delivered" mark is HTTP 200, not `command.accepted`; `command.accepted` means "the app received and stored it",
and `command.completed` means "the execution has finished". Do not merge the three into one UI state.

### 4.3. Sequence numbers, snapshots and cursors

- The event `seq` increases **with no gaps** for each `(origin, conversationId, generation)`. The runtime issues it, stores it and then
  sends it.
- `permission.requested.change` — it is attached to a write or edit request so that a person can see what will be written before approving:
  `{ tool: "edit" | "write" | "patch", path, oldText?, newText?, truncated?: true, omitted?: "binary" | "too_large" }`.
  `edit` replaces `oldText` in the file with `newText`, and for `write`, `newText` becomes the whole file (no `oldText`).
  `patch` is a change that cannot be said as one old/new pair — `newText` is a unified diff (`@@ -a,b +c,d @@` hunks; the text after the header
  says what the hunk is) and there is no `oldText`. With several files, `path` is the paths joined with commas, and each file starts with one line
  of its path. Each text is cut at a character boundary at **64 KiB** of UTF-8 and marked `truncated: true` — it is never cut silently. If even one text
  is over **1 MiB**, the field is `omitted: "too_large"`; if it contains NUL, `omitted: "binary"`; and in both cases the text is not included.
  Where it is made: claude's `Write` (`write`), `Edit` (`edit`; with `replace_all`, a `patch` of one "all places" hunk), `MultiEdit` (a `patch` of one
  "편집 k/N" (edit k/N) hunk per edit), and `NotebookEdit` (only the new content of the cell — the current content is not in the request, so a `patch` that says "보이지 않습니다" (cannot be shown); there is no cell
  deletion); one `diff` block of an ACP (gemini) request (`edit` if `oldText` is present, a new-file `write` if it is null or an empty string, and none if there are
  several blocks); codex's file-change approval (a `patch` that joins, as one hunk per file, the `changes` of the `fileChange` item that the approval points to);
  and the preview of an app tool (`edit` if the tool host gives the current value and the new value before approval, `write` if it creates something new). The line numbers of a hunk
  start at 1 inside the edit (the request has no line numbers of the file) — only codex's diff has the file's numbers. Other tools and runners have none, and when it is absent
  the page draws with `toolName` and `summary` as before.
  The app seals this together with the permission row and puts the same value in the snapshot's `pendingPermissions[]`. This computer's
  confirmation window does not show it.
- `pendingPermissions[]` holds **the same list as `pendingPermissionIds[]`, as records** — the same fields as `permission.requested`
  (including the optional `native`, `questions` and `change`). A tab opened after the permission was raised must also be able to draw the waiting permission.
- The initial load reads **the snapshot and the cursor together**. The `seq` of `conversation.snapshot` is the cursor, and the subscription
  receives what follows it with `GET /…/events?after=<seq>`.
- A gap in the received `seq` means loss. **Read from the snapshot again** instead of resubscribing.
- When `generation` changes, `seq` starts again. Cursors are compared as `(generation, seq)` pairs.
- For a conversation whose front part was cut off after the retention period, the snapshot's `truncatedBeforeSeq` marks the missing range.
- `turns[]` is built from the last 200 events **across all generations**. If records remain before that,
  `historyBefore: { generation, seq }` points to the first event that `turns[]` was built from, and the page reads the range before it
  one page at a time with `GET /…/history?generation=&seq=`. If everything up to the beginning is included, the field is absent.
- If a turn crosses a page boundary, it comes as two halves with the same `turnId` on two pages, and the page joins them. But the result of a call
  and the end of a turn are not split at the boundary — if a call or turn on the earlier page has a result or end recorded later, the app
  folds that in too when it builds that page, and puts `ok`, `endedAtMs` and `outcome` on that half. It does not move the text that lies between.

### 4.4. The flow of one conversation

**Order.** `conversation.start` (response: §3.6) → read the snapshot to get `generation`, `revision` and the cursor → hold on to `events?after=` →
`conversation.prompt` → receive the answer as events → `turn.ended`.

**Generation (`generation`).**

- The `generation` of `conversation.start` is not checked. A conversation is created with generation `max(the value sent, 1)` — even if you send `0`, it is 1.
- After the start, **read the snapshot's `generation`** and send that value. The responses of the list (`GET /v1/conversations`) and of `events` also give
  the current value.
- Every conversation command other than `start` and `resume` must **exactly equal** the current generation — including `permission.respond` and that conversation's
  `attachment.*`. If it differs, the code is `stale_generation`.
- `conversation.resume` sends the generation it opens. If it is lower than the current value the code is `stale_generation`; otherwise the app sets the generation to
  `max(current value, value sent)` — to open a new generation, send `current value + 1`. The generation is moved before execution, so even if `resume` is
  refused, it may already have moved. Read the snapshot again after the response.
- The app raises it by itself in one case: after a restarted app records `turn.unverified` for a turn whose end it could not confirm, it adds 1.

**Turns.**

| What | Event |
|---|---|
| The user's text | One `conversation.delta { channel: "user", turnId: <the commandId of that prompt>, textDelta: <the text sent> }`. There is no `turn.started` or `turn.ended` |
| Start of the answer | `turn.started { turnId, commandId: <the commandId of that prompt>, role: "assistant" }` |
| The answer | `conversation.delta` (`assistant`, `thought`, `system`), `conversation.tool-call` and `conversation.tool-result` — they carry the answer's `turnId`. A `permission.requested` may come between them |
| End of the answer | `turn.ended { outcome }` |

- `channel`: `user` is the user's text, `assistant` is the answer, `thought` is a fragment of thinking (currently only an `acp` runner emits it), and `system` is
  a line that the CLI printed that is not JSON (diagnostic output).
- `outcome`: for a resident session, `completed` when the session returns to the resting state (also for a stopped turn), `failed` if it fails, and
  `unknown` if the process disappears. The one-shot path gives `completed` or `failed`, and `interrupted` if it is stopped.
- Output that a resident session emits outside a turn comes as a `conversation.delta` whose `turnId` is an empty string.
- **Sub-agents.** What a sub-agent does — its calls and its text — carries `parentToolUseId`, the `toolUseId` of the `subagent: true` call that started it; a page draws it under that call, not in the answer. A sub-agent's events may arrive interleaved with the main agent's and, with some CLI versions, under a later `turnId` than the call that started it (a Claude Code background agent reports after its turn's own `result`): look the parent up across the whole timeline. The app holds a Claude Code turn open while its background sub-agents work, so usually all of it is one turn. In the app's own tool loop (an HTTP runner) a sub-agent runs inside the call, one at a time, and cannot start another.
- For a failed turn, a `runtime.error { code, message, commandId }` comes before `turn.ended` (one-shot path).
- A conversation on the one-shot path has one turn at a time. A `conversation.prompt` that arrives before the previous turn ends is `preempted`.

**State (`state`).** The `state` in the snapshot and the list is one of the following. If a live session exists, its value wins.

| Value | Where it comes from |
|---|---|
| `starting` · `idle` · `running` · `exited` · `failed` | That conversation's resident session |
| `new` · `running` · `awaiting_permission` · `failed` · `idle` | When there is no session, the last event of the record: none → `new`, `command.accepted`, `turn.started`, `conversation.delta` → `running`, `permission.requested` → `awaiting_permission`, `runtime.error` → `failed`, anything else → `idle` |
| `unknown` | In the list only — the state could not be read |

**Permission requests.**

- A request does not expire (`expiresAtMs: 0`). Someone answers it (`permission.decided`), or the app closes it when nobody is left to answer —
  when the session becomes `idle`, `exited` or `failed`, all open requests of that conversation are closed with `permission.decided { decision: "deny", optionId: "",
  decidedBy: "closed", commandId: "" }`.
- `permission.respond` returns `permissionId`, `requestHash` and `turnId` exactly as received in the request, and `optionId` must be one
  in `options[]`. `options[]` has no kind, and **`decision` is not checked against `optionId`** —
  the page says allow or deny with `decision`. If a deny choice is picked, send `decision: "deny"`.
- Approval of a write or execute tool (`decision: "allow"`) needs that conversation's write approval (the same as the middle row of §3.7) — if there is none,
  the app shows this computer's confirmation window. A denial works everywhere.

### 4.5. App feature events

The app feature can leave its own events in a conversation's record (the same feature and the same prefix as its commands in §3.8).

- `type` is `<feature label>.<name>`, and only names the feature declared are recorded. The fields are the common fields of §4.1 plus the feature's fields — the app's record sets the common fields, and they overwrite a feature field of the same name.
- `seq` is the same sequence of that conversation (§4.3 — no gaps, one line with the base events).
- They are recorded **only for a conversation that has a conversation row**. The control envelope `"-"` has no event feed — the result of a control command comes back in the response's `command.completed` and from `GET /v1/commands/:id`.
- **They go only to a page that asks for them.** `GET /v1/conversations/:id/events` puts app feature events into the same page as the base events only when `&feature=<feature label>` equals the app feature's label. Without it, or with another value, the page holds base events only — a page built before that feature would stop its whole feed at one unknown type. Either way `cursor` is the last event read (an app feature event left out included), so a poll moves on even when only app feature events pile up (example `fixtures/feature/pages/events-after.json`). `RelayClient` of `packages/agent-client` sends this value when it has a `featurePrefix`.
- No other read path has app feature events. The snapshot's `turns[]` and `state`, the `state` of the conversation list and `/history` read base events only, and app feature events do not take room in the snapshot window (the number of events that hold turns). The snapshot's `cursor` is the last number, app feature events included. The response to a command and `GET /v1/commands/:id` are the base's `command.*`.

---

## 5. Validation order (receiver)

The receiver (both the app and the page) checks **in exactly the order below**. The order is itself a security property.

| # | Check | On failure |
|---|---|---|
| 0 | (app) Do the path's `:conversationId`, `:commandId` and `:permissionId` and the frame's `binding.commandId`, `binding.clientRequestId` and `envelope.conversationId` follow the receiving rules of §1? | 404 for a path, 400 for a frame. No row is created and the outer `seq` is not used |
| 1 | Is `protocolVersion` a value I support? | Refusal. It never falls back to plaintext without negotiation (§7) |
| 2 | Is `deploymentId` the same as the **origin bound to this connection session**? | Refusal. The request's `Origin` must also be exactly the same as that origin |
| 3 | (commands only) Does `signature` verify against `CommandBinding` + `SHA-256(ciphertext)`? | Refusal |
| 4 | Has `expiresAtMs` not yet passed? (monotonic clock + margin) | Refusal |
| 5 | (commands only) Has `(origin, commandId)` already been processed? | **Not a refusal** — the recorded result is returned |
| 6a | Is `direction` the same as the **receiver's own role**? (the app accepts only `browser-to-device`, the page only `device-to-browser`) | Refusal |
| 6 | Open `ciphertext` with AEAD (key = `keyGeneration` and `direction`, nonce = `direction‖seq`, AAD = the 9 outer fields) | Refusal |
| 7 | Does the inner JSON match the schema for its `type` (including the receiving rules for IDs and the limits of `context` and `instructions`)? Do the frame/outer `commandId`, `clientRequestId`, `conversationId` and `generation` match the inner values? | Refusal |
| 8 | Does `expectedRevision` match the current `revision`? | `command.rejected { code: "revision_conflict" }` |
| 9 | Scope: do the conversation, workspace, attachment and permission **belong to this origin**; is the work folder inside this origin's allowed roots; does `generation` match | Refusal |

### 6a — The sender does not choose the direction

There are 2 keys, one per direction, and both sides hold **both**. If step 6 picked the key by `envelope.direction`, **the sender would choose
which key opens the frame**, and the other side would end up opening a frame sealed with the key that it uses for sending. The nonce is `u32(direction) ‖
u64(seq)` and the two send counters are independent of each other, so in that case one `(k, tag‖seq)` would be used for two different plaintexts — with GCM that is
exposure of the plaintext XOR and forgery of the tag. So the receiver **fixes its own role**. The app passes `Direction::BrowserToDevice` to `crypto::frame::verify_and_open`, and the page
rejects any envelope that is not `device-to-browser` in `openInner` of `client.ts`.

### State changes come after validation

The outer `seq` counter is session state. If a frame that did not pass step 3 (signature) could move that value, one forged `seq = u64::MAX` would make
every later frame `<= previous`, and the session would be blocked permanently. So the route **reserves** that value with `reserve_inbound_seq` (it refuses it if the value is at most
a value already accepted, or if another frame holds it) and **commits** it with `SeqReservation::commit` only after `verify_and_open` returns `Ok` and the execution
has ended. A frame that fails validation gives back the value it reserved. A frame that fails at step 0 does not touch this counter either.

### How the app signals a refusal

The app answers step 0 with a 404 for a path and a 400 for a frame, and answers the outer `seq` check and steps 1 to 7 (except 5) with a **403 with no body** — it does not say
which check failed (§8.2). Step 7 includes unknown fields and values over a limit (`instructions`, `context` and so on).
Only steps 8 and 9 are answered with a sealed `command.rejected` (`revision_conflict`, `scope`, `stale_generation`, `no_conversation`).

### Why the signature comes before decryption

Because the signature payload covers **`SHA-256(ciphertext)`, not the plaintext**, verifying the signature does not need decryption.

1. **A forged envelope never reaches AEAD.** An envelope made by moving the ciphertext of another conversation ends at the signature step.
2. **The cheaper check comes first.**
3. **The reason for a refusal becomes exact.** If decryption fails after the signature passed, it is a key generation mismatch and not a forgery, so renegotiation can be the response.

Expiry (4) and deduplication (5) come before decryption (6) for the same reason — both need to look only at values the signature covers.

---

## 6. (removed)

Section 6 of v1, "The server relay boundary", was removed. In v2 there is no path through a server — the remote server screen (T3) carries the same envelope
over an authenticated connection instead of loopback, and the contract for that is added to this document by that phase. The section number is kept so that
references from other documents still work.

---

## 7. Version rules

- **If the byte layout changes, raise `protocolVersion`.** Adding, deleting, reordering or retyping a field of the transcript, the AAD, the nonce or the signature payload
  falls under this.
- Adding or deleting a `type`, adding a required field, and changing the meaning of an existing field also raise it. v1 → v2 was this case: commands and events were deleted
  and the fields of `conversation.start` and `workspace.register-root` were changed. The byte layout stays the same and only the version byte of the AAD differs.
- **Adding an optional field** to an inner message does not raise the version. The receiving side's rule differs by direction.
  - **Events and response bodies (app → page)**: the page ignores fields it does not know.
  - **Commands (page → app)**: the app **refuses if there is even one unknown field** — for an inner command and for objects inside it such as `runner` and `context`, it is a
    403 with no body; for a frame (`binding`, `envelope`) and a handshake body, it is a 400. Which field caused it cannot be
    read (§8.2). Before sending a new optional field, first check with `features` and `commands` of `capabilities.get` whether the app knows it.
- **Adding or removing app feature commands and events (§3.8, §4.5)** does not raise the base's `protocolVersion`. The feature table rows and the `commands` list of `capabilities.get` tell the page.
- **Vectors.** `app/spike/crypto/vectors.json` is left as v1 (it does not change byte for byte), and `vectors-v2.json` is those 8 envelope cases rebuilt with the v2
  header. `node app/spike/crypto/gen-v2-envelope-cases.mjs` first reproduces the v1 cases (it fails if they differ) and then writes the v2 file. `--check` does not write and only compares. Both implementations reproduce both files.
- Both sides **advertise the versions they support as a list** — the app with `protocolVersions: [2]` of `capabilities.get` and `GET /v1/capabilities`, and the standalone server with `protocolVersions: [2]` of
  `/.well-known/<slug>-agent.json`.
- The page and the app choose **the maximum of the intersection**. If the intersection is empty, **they do not connect.** The screen shows the reason and each side's version.
- **It never falls back to plaintext.** In no case — version mismatch, an old peer, a network error — is business data sent without encryption. There is no downgrade negotiation either — the negotiation message is
  outside the encryption, so lowering the protection level on the mere claim that "the other side can only do v1" would be a downgrade attack. The app refuses a v1 envelope.
- The mapping between this protocol and AG-UI is in [`docs/public/protocol-ag-ui-mapping.md`](../docs/public/protocol-ag-ui-mapping.md). It is a mapping table
  only, not an adoption.

## 8. Response bodies of the loopback read path

The response of a read path (`GET`) is **one envelope**, and its plaintext is a result object, not an event. The plaintext of a write path (`POST`) response is the `command.*` event from §4, unchanged. Every request bound to a session carries the **`X-Agent-Session`** header. Only the three paths that open a session (`/v1/health`, `/v1/connections/challenge`, `/v1/connections/open`) exchange plain JSON without a session (§8.1). Status codes of failed requests are in §8.2. An app feature may install routes of its own under **`POST /v1/feature/<path>`** (path segments of lowercase letters, digits and `-`): what they answer, and whether they need a session, is the feature's and is written in its own contract. Every guard rule applies to them, except that a route the feature installed answers its CORS preflight before the pre-session allow-list. Without installed routes — the base installs none — every `/v1/feature/…` path, preflight included, is an unknown path.

| Path | Plaintext |
|---|---|
| `GET /v1/capabilities` | `{ protocolVersions: [2], appVersion, features: { <feature>: "direct" \| "native" \| "unsupported" }, commands, deploymentId, deviceId }` — `features` holds the 14 rows of `fixtures/capabilities/capabilities.json` (names and meanings are in §8.3) plus the app feature's rows (§3.8); `commands` is the same as in `capabilities.get` |
| `GET /v1/workspaces` | `{ workspaces: [ { workspaceId, key, defaultRunnerId, defaultModel, defaultEffort, hasRoot, registeredAt, root? } ] }` — the same body as `workspace.list`. Only the workspaces of that origin. `root` appears only on this computer's screen |
| `GET /v1/conversations` | `{ conversations: [ { conversationId, revision, generation, updatedAt, lastSeq, runnerId, model, mode, title, state, workspaceId?, effort?, context? } ] }` — only the conversations of that origin. `lastSeq` is the number of the last event of the current generation that `state` reflects (`-1` if there is none); a page that rereads the record uses it to tell which events are already reflected. `effort` is present only when a value was chosen with `conversation.set-effort`; `title` is the same as in the snapshot (`null` if there is none) |
| `GET /v1/conversations/:id` | `{ snapshot: <conversation.snapshot event>, cursor }` — `cursor: -1` means no record |
| `GET /v1/conversations/:id/events?after=<seq>[&wait=<seconds>][&feature=<label>]` | `{ events: [ <event>… ], cursor, generation }` — long poll of up to 25 seconds; `events: []` if there are none. If `after` is omitted or `-1`, reads from the beginning. `wait` shortens the wait — `0` answers at once; omitted or unparsable means 25 seconds; it never goes beyond 25 seconds. At most **500 events** at a time — if there are more, ask again with the returned `cursor`. Only events of the current generation are returned — if the `generation` in the response differs from the cursor's, read again from the snapshot. If `feature` is the app feature's label, its events are included too (§4.5); `cursor` passes app feature events that were left out |
| `GET /v1/conversations/:id/history?generation=<g>&seq=<s>` | `{ turns: [ <same shape as turns[]>… ], before }` — turns built from the 200 events before `(g, s)`. `before` is the cursor of the next page; `null` when the start is reached |
| `POST /v1/conversations/:id/commands` | The recorded `command.accepted \| rejected \| completed` |
| `POST /v1/conversations/:id/attachments` | Same as above. **A path only for `attachment.put`** — only the body limit is 1 MiB, and any other command is refused |
| `POST /v1/conversations/:id/permissions/:permissionId/respond` | Same as above |
| `GET /v1/commands/:commandId` | `{ commandId, state: "unknown" \| "accepted" \| "done" \| "unverified", conversationId?, event }` — what became of that command. `event` is the recorded `command.completed \| rejected`, and `null` if there is no result yet |

There is no event socket (`GET /v1/ws`). When there are several conversations, keep the conversations that hold a long poll (a conversation a window is watching, a running one, or one that just sent a command) to 3 or fewer, and ask about the rest with `wait=0` — a browser opens only 6 HTTP/1.1 connections to the loopback.

Use `GET /v1/commands/:commandId` **only when an acknowledgement of receipt was lost** — look up the command state first, and if you resend, use the same command ID. This path **reserves nothing.** The `(origin, commandId)` reservation in step 5 of §5 is made only by a real delivery; if a lookup created a row, a real delivery that arrived afterwards would be refused as `unverified_after_restart` because of that row. For `accepted` (this app is running it now) there is no result yet, so `event` is `null`.

The only reason for the separate upload path is the **body limit**. The `type` of a command is inside the ciphertext, so it cannot be known before the body is read; raising the limit of `/commands` (64 KiB) would raise the limit of every command. Frame, signature, deduplication and ownership checks are exactly the same as for `/commands`.

A conversation ID of another origin gives 404 on the three `GET` paths. On `POST …/commands` it gives a recordable `command.rejected { code: "scope" }` (a prior 404 cannot be used, because `conversation.start` legitimately uses a conversation ID that does not exist yet). If the ID in the path does not match the receiving rule of §1, the answer is 404.

When several accounts of one origin are connected, a conversation is visible only to **the account of the window that started it**. Another account's conversation is answered exactly like one that does not exist — it is left out of the list; the three `GET` paths and the permission answer give 404; a command gives `scope`; `GET /v1/commands/:id` gives `unknown`; and a resend of the same `commandId` gives `scope` instead of the record — judged by the conversation the command was recorded on, so a resend that names another conversation than the record's is refused with `scope` as well. A conversation with no account recorded is visible only to the app's own screens (the app's own account). What a page reaches **by id or on the control conversation** follows the same line: uploads sent on `"-"` are kept per account (`attachment.list` on `"-"` lists the caller's own, and `runners.ask` reads only those); `attachment.preview` and `attachment.remove` of another account's attachment, and `workspace.remove`, `workspace.set-defaults`, `workspace.register-root` and `workspace.cli-sessions` of a work folder another account named first, answer exactly like a missing one (`attachment_not_found`, `workspace_not_found`). Every account of the origin may still **start conversations** in any of its work folders — a work folder is the origin's, chosen in this computer's folder picker.

Rejection codes (those the app uses in v2): `revision_conflict` · `stale_generation` · `scope` · `unverified_after_restart` · `storage_unavailable` · `no_conversation` · `preempted` · `lease_inactive` · `paused` · `permission_already_decided` · `permission_not_found` · `permission_request_mismatch` · `permission_option_unknown` · `workspace_not_found` · `native_confirm_required` · `native_denied` · `secret_store_unavailable` · `runner_not_found` · `attachment_limit` · `attachment_checksum_mismatch` · `attachment_not_found` · `model_error` · `runtime_error` · (P4) `ask_runner_unsupported` · `ask_busy` · `ask_too_large` · `runner_required` · `model_not_allowed` · `runner_changed` · `tools_unsupported` · `attachment_unsupported` · `account_dir_unavailable` · `instructions_unsupported` · `account_native_only` · `app_tools_only_unsupported`.

- `secret_store_unavailable` means the protected storage did not accept the secret value, so **nothing was written** (there is no plaintext fallback).
- `lease_inactive` has no sender now — the test that guards the lease-check seam uses it, and the remote server connection (T3) will use it again.
- `model_error` means the model call of the one-shot path failed (`quick_model_error` in v1).
- `runner_changed` means that after the conversation started, the runner was edited and no longer matches the stored execution path (resident or one-shot) — the app does not change the path silently. `tools_unsupported` means the server of an account with `tools: "on"` rejected the tool declaration.
- `app_tools_only_unsupported` means a conversation that an app feature has bound to "the app's tools only" (a conversation in the app's own screen, decided by `context`) was started or resumed on a runner that cannot switch off its own tools with an allow-list (Codex, Gemini, one-shot CLI). It also ends with the same code if Claude Code, after it was launched and before the first question, reports that it loaded its own things (built-in tools, other MCP servers, memory files, skills and so on). A Claude Code version that is not in the list of verified versions (`sessions::VERIFIED_CLAUDE_CODE`) is also rejected with this code (the message names that version). `conversation.set-mode` that tries to change such a conversation to `bypassPermissions`, and `conversation.prompt` with an attachment on a CLI runner, also give this code.
- `storage_full` was removed — its sender was the outbox (queue) of envelopes to send to a relay server, and v2 has no such queue.
- The v1 codes `not_routed_yet`, `permission_expired`, `draft_not_found`, `task_not_allowed`, `branch_name_invalid`, `path_outside_workspace`, `job_not_found`, `target_mismatch` and the `quick_*` codes are no longer produced.

`command.rejected` is the **recorded result** of that `commandId` — sending the same ID again returns the same rejection. To try again, use a new `commandId`. `retryable: true` means "sending the same thing again later may work", and it is set only on: `revision_conflict` · `paused` · `lease_inactive` · `ask_busy` · `storage_unavailable` that happened before acceptance · `runtime_error` where the mode could not be changed because the session was not idle (§3.7). Everything else is `false`.

| Code | Meaning | What to do next |
|---|---|---|
| `stale_generation` | The command's `generation` is not the current generation of that conversation — the conversation was started again | Reread the snapshot to get `generation` and `revision`, and if it is still needed, send it with a new `commandId` (§4.4) |
| `scope` | The conversation is not of this origin · the page's key approval is missing · **`conversation.start` was sent with an existing conversation ID**. The three are not told apart | Do not send again. Start a new conversation with a new `conv_` ID |
| `no_conversation` | A `conversation.*` command sent to a conversation that was never started or was removed | Reread the list. To continue, start with `conversation.start` |
| `storage_unavailable` | The app's protected storage is closed, so it could not read or write | Send again after a while. If it continues, tell the user to check the app on this computer |
| `preempted` | A queued command was displaced by `interrupt` or `stop` and **was not executed**. On the one-shot path, also a `prompt` that arrived before the previous turn ended | If it is still needed, send it with a new `commandId` after `turn.ended` |
| `paused` | The user paused this origin's connection. Only commands that open a new turn (`start`, `prompt`, `resume`) are refused | Send after the user reconnects. Session requests of a paused origin also fail with HTTP 503 (§8.2) |
| `permission_not_found` | That conversation has no request with that `permissionId` (the same answer for one of another conversation or another origin), or the tool call that was waiting for the answer has already ended | Remove that request from the screen. The source of truth for open requests is `pendingPermissions[]` in the snapshot |
| `permission_request_mismatch` | The `requestHash` or `turnId` sent back differs from the request's | Reread that request from the snapshot and answer with the values exactly as received |
| `permission_option_unknown` | The `optionId` is not in that request's `options[]` | Answer with an offered `optionId` |
| `attachment_unsupported` | An attachment that runner cannot accept — `runners.ask` of an HTTP runner, a non-text file in an HTTP conversation, or attachments totalling more than 256 KiB | Remove or shrink the attachment and send again |
| `account_dir_unavailable` | The settings folder of the managed account could not be created or checked, so the runner was not started | The page cannot fix it. Tell the user to check the account in the settings window on this computer |

### 8.1. Opening a connection

**Who can connect.** A session opens only with **a key created by a document inside an app window**. When a window attaches, the app approves that document's public key; the approval is only in memory and valid only while that document lives. Only the app's own screen (`app://bundled`) and the screen of the running standalone of its own can attach. A page in an ordinary browser or a process outside the app has no way to be approved, and gets 403 at `challenge`.

**Normally you do not do this yourself.** `createTargetStore` of `@ari/agent-client` does all of the following. If you build it yourself, follow this order.

1. IPC `agent_window_status` → `{ state: "ready" | "unavailable", reason? }`. If it is not `ready`, stop.
2. Inside the document, create an ECDSA P-256 key pair and choose a `brw_` ID. Use it only while the document lives and do not store it.
3. IPC `agent_window_attach { browserKeyId, browserPublicKey }` → `{ deploymentId, deviceId, loopbackPort, devicePublicJwk, browserKeyId, pairingId }`. The key is a `{ kty: "EC", crv: "P-256", x, y }` JWK.
4. Send later `/v1` requests with IPC `agent_loopback_frame { path, method, headers, body }` → `{ status, contentType, body }`. `method` is `GET` or `POST`, `body` is JSON text, `headers` is an array of `[name, value]` pairs, and only `content-type` and `x-agent-session` are read. The app fills in `Origin` and `Host`. The same paths are also open on `127.0.0.1:<loopbackPort>` (default 27411), but a page in an app window does not use the socket.
5. Open the session with `POST /v1/connections/challenge` and `POST /v1/connections/open` (below).
6. Put the received `sessionId` in the `X-Agent-Session` header. The outer `seq` counts from 0 on both sides.

| Path | Request | Response (plain JSON) |
|---|---|---|
| `GET /v1/health` | — | `{ ok: true, knowsYou }` — `knowsYou` tells whether a window is approved for this origin |
| `POST /v1/connections/challenge` | `{ deploymentId, browserKeyId, browserAgreePublicJwk, keyGeneration }` | `{ challengeId, serverNonce, deviceAgreePublicJwk, expiresAtMs, deviceSignature }` |
| `POST /v1/connections/open` | `{ challengeId, browserSignature }` | `{ sessionId, deploymentId, deviceId, keyGeneration, idleTimeoutMs }` |

- `browserAgreePublicJwk` is a new ECDH P-256 public key used only for this handshake. `deploymentId` must be the same as the request's `Origin`.
- `keyGeneration` must be **greater** than the value with which a session was last opened for that `(origin, browserKeyId)` (`0` the first time). Otherwise the answer is 409.
- A challenge can be used once, for 2 minutes. `serverNonce` is 32 bytes in base64url.
- The two signatures attach only the role differently to the same transcript. ECDSA P-256 / SHA-256, base64url of 64-byte `r ‖ s` (not DER).

  ```
  T(role) = "SITKRELAY-CONNECT-v1" ‖ role ‖ lp(deploymentId) ‖ lp(challengeId) ‖ lp(browserKeyId)
            ‖ lp(serverNonce bytes) ‖ lp(browserAgree SEC1) ‖ lp(deviceAgree SEC1) ‖ u32(keyGeneration)
  role    = ":device" (deviceSignature) | ":browser" (browserSignature)   — joined directly to the label, without a length prefix
  SEC1    = uncompressed point, 65 bytes (0x04 ‖ X ‖ Y)
  ```

  The page **first verifies** `deviceSignature` with `T(":device")` and the `devicePublicJwk` from step 3, and if it does not match, it does not call `open`. Then it signs `T(":browser")` with the key from step 2 and sends the result as `browserSignature`.
- There is one session key per direction, 32 bytes (the AES-256-GCM key of §2.1).

  ```
  ikm  = X coordinate (32 bytes) of ECDH(browserAgree private key, deviceAgree public key)
  salt = SHA-256("SITKRELAY-HS-v1" ‖ lp(deploymentId) ‖ lp(deviceAgree SEC1) ‖ lp(browserAgree SEC1)
                 ‖ lp(pairingId) ‖ u32(keyGeneration))
  key  = HKDF-SHA256(ikm, salt, info, 32)
  info = "SITKRELAY-KEY-v1:device-to-browser" | "SITKRELAY-KEY-v1:browser-to-device"
  ```

  `pairingId` comes from the response of step 3. Note that the order of the two public keys differs in the two transcripts.
- The command signature (§2.2) is made with the key from step 2. ECDSA P-256 / SHA-256, 64-byte `r ‖ s`.

  ```
  "SITKRELAY-SIG-v1" ‖ lp(deploymentId) ‖ lp(commandId) ‖ lp(clientRequestId) ‖ lp(conversationId)
  ‖ lp(targetDeviceId) ‖ u32(generation) ‖ u64(seq) ‖ u64(expiresAtMs) ‖ lp(SHA-256(ciphertext))
  ```

- A session ends after **15 minutes** without requests (`idleTimeoutMs`). A request after that gets 401, and a new session is opened again from step 5 with a larger `keyGeneration`. When the document changes or the window closes, both the approval and the session end — then start from step 3.

The encoding of `lp` and integers is the same as in §2.1, and the source of truth at byte level is the vectors in `app/spike/crypto/`.

### 8.2. HTTP failures

The body of a refusal is **always empty** — the status code is the whole answer. A sealed `command.rejected` is not a failure but a 200.

| Status | When | What to do |
|---|---|---|
| 400 | The body is not the JSON shape of that path — frame or handshake body, including unknown keys | Fix what was sent |
| 401 | The session header is missing, the session is unknown, or it ended after 15 minutes idle | Reopen the session **once** (§8.1) and send again — reseal the command with the new key and a new `seq`, keeping the `commandId`. If 401 comes again, stop and reattach the window |
| 403 | `Host` is not this listener · `Origin` is missing, `null`, or differs from the session's origin · the approval is gone · the conversation ID of the path and the envelope differ · the outer `seq` did not advance (§3.1) · one of steps 1–7 of §5 — signature, expiry, decryption, unknown `type` or field, a value over a limit (for example `instructions` over 32 KiB) · the key, signature or challenge of the handshake does not match | It cannot be told which. Do not send it again as it is — fix what was sent or reattach the window |
| 404 | A path that does not exist · an ID in the path that does not match the receiving rule of §1 · a conversation of another origin on a `GET` | — |
| 405 | The method is not one of that path | — |
| 409 | Handshake only — an already used challenge, or a `keyGeneration` that did not advance | Start again from `challenge` with a larger `keyGeneration` |
| 413 | The body is over the limit — **64 KiB**, only `…/attachments` **1 MiB** | Shrink or split it (an attachment chunk is up to 256 KiB) |
| 415 | The `Content-Type` of a `POST` with a body is not `application/json` | — |
| 429 | Requests are too frequent — per session (per origin before a session), up to 120 at once, refilling at 30 per second | Send again after a while |
| 503 | The user paused that origin's connection · the app's protected storage is closed · (handshake) the app has no device key | Wait and send again. `GET /v1/health` still answers in the meantime |

### 8.3. Feature table

The values of `features` are `direct` (the page does it directly) · `native` (the page starts it and it ends in a window on this computer) · `unsupported` (this build does not have it). A name that is not in the table means that build does not have that module. An app feature's rows are keyed `<feature label>.<name>` (§3.8). `direct` means "the app implemented it", not "this page may use it" — permission is checked separately for each command.

| Name | What |
|---|---|
| `session` | Conversation — start, prompt, interrupt, stop, start again, record |
| `sessionDelete` | `conversation.remove` |
| `runners` | List and check runners (`runners.*`) |
| `runnerSecrets` | A runner's environment variables and stored secrets. The values never leave this computer |
| `runnerDiscovery` | `runners.probe` |
| `runnerAsk` | `runners.ask` |
| `workspaces` | `workspace.*` |
| `settings` | `settings.get`, `settings.put` |
| `folderPick` | Folder picker window (`workspace.register-root`, `settings.pick-default-cwd`) |
| `attachments` | `attachment.put`, `list`, `preview`, `remove` |
| `filePick` | File picker window (`attachment.pick`) |
| `instructions` | Applies `conversation.start.instructions` to the runner |
| `tools` | The app's tool host — the app decides which conversation receives it |
| `accounts` | Managed accounts (settings folder, login, usage). Only the settings window on this computer does it |

**What differs per runner** is read not from the feature table but from that runner's entry in `runners.list` (§3.2 Runner).

| Field | What it determines |
|---|---|
| `protocol` | `stream-json`, `acp` or `app-server` means a resident session; `null` means the one-shot path. The values of `effort` and whether `set-model` is possible during a session (§3.7) |
| `tools` | Whether conversations of that runner use the app's tools — `always`, `per-model`, `opt-in`, `none` |
| `ask` | Whether it can be used for `runners.ask` |
| `oneshot` | The execution form of a one-shot CLI — if `unrestricted`, a confirmation window on this computer at the start and at every prompt |
| `promptInArgv` | If `true`, it does not accept `instructions` (`instructions_unsupported`) |
| `kind` | `cli` or `http`. An `http` runner accepts a conversation's attachments only as text (§3.2 Attachment) and accepts no attachments for `runners.ask` |
