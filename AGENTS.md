# AGENTS.md

## At a glance

- A desktop-app template (Tauri v2 + Rust, React + Astryx) with conversations with local AI agents built in. A product forks it.
- The sample feature is a notes app in the `notes/` folders; the base is in the `base/` folders. A fork replaces the sample with its own feature and leaves the base alone.
- macOS only for now. The code wins over every document, this one included.

`CLAUDE.md` at the root is the owner's own working note: it describes work on the template itself and points at documents that are not in the repository. It is not the guide for a fork; do not edit it.

## Read in this order

1. `docs/public/dev-guide-ari-base.md` §1 — the seven steps of a fork.
2. The same guide, §6.2 — a feature's four pieces, `AppFeature`, the assembly points, calling the agent from a screen.
3. `packages/agent-ui/README.md` — the line button, the mini chat, `AgentSide`.
4. `protocol/README.md` — only when you write a client from scratch.

## Where code goes

- Your feature: `app/src-tauri/src/<feature>/` (Rust: domain, commands, tools), `app/src/<feature>/` (screen), tests in `app/test/<feature>/`. Model each on the `notes/` folder beside it.
- Assembly points — the only files that name both the base and the feature:
  `app/src-tauri/src/lib.rs` (`pub mod`, `APP_FEATURE`, `generate_handler!`, the change notice), `app/src-tauri/build.rs` (the command-name file, twice), `app/src-tauri/capabilities/<feature>.json`, `app/src-tauri/src/acl_tests.rs`, `app/src/<feature>/<feature>.html` + `main.tsx`, `app/gallery/main.tsx`; with the `standalone` module also `server/start.js` and `web/src/main.tsx`.
- Never edit a `base/` folder or `packages/*/src` for a feature. If the base lacks something, say so instead.

## Feature checklist, in order

1. `brand.json`: `"appFeature": "<name>"` (lowercase letters and inner hyphens), then `yarn gen:tauri-conf`.
2. A complete `AppFeature` (`app/src-tauri/src/base/feature.rs`) — every window, command, tool and step field, including `documents_folder` and `subject_chat`, then `..AppFeature::NONE` for the optional seams; `label` is `<name>`. Copy `FEATURE` in `app/src-tauri/src/notes/mod.rs`.
3. Command names: `COMMANDS` and `SERVER_COMMANDS` (empty unless your feature gives server windows commands) in `app/src-tauri/src/<feature>/command_names.rs` (no `use` lines — `build.rs` includes the file), and that path in `build.rs`.
4. The same commands in `generate_handler!` in `lib.rs`; `build.rs` stops the build if the two lists differ.
5. `capabilities/<name>.json`: `"identifier": "<name>"`, `"windows": ["<name>", "<name>-*"]`, and one permission per command — `allow-` + the command name with `_` → `-`. Start from `capabilities/notes.json`.
6. The page `app/src/<feature>/<name>.html` and `mount('<name>', page)` in the `main.tsx` beside it.
7. `acl_tests.rs`: the assertions about the capability file and the page.

## Agent recipes

Mini chat from a line button — guide §6.2 "Calling the agent from a screen". Save first, read the record again, keep one conversation id per record. Needs `allow-open-chat-window`.

```tsx
<AgentLineButton container={textRoot} onAsk={ask} />
// in ask(line), after saving:
await api.openChat({ id: chatId, title, context: { kind: 'record', id, title }, instructions, ...(line.text ? { quote: line.text } : {}) })
```

An app tool — guide §6.2 "Tools — `AppTool`". The schema root must be `"type": "object"`, or the tool is silently not offered. A write tool is `write: true` and calls your own change hook.

```rust
AppTool { name: "read_record", description: "…", input_schema: read_schema, write: false, run: read_record, preview: None }
fn read_record(storage: &Storage, _caller: &ToolCaller<'_>, args: Value) -> Result<Value, String> { /* … */ }
```

A one-off task with a checked answer — guide §6.3. The page needs `agent: true` and the agent connection in its capability file.

```tsx
const { summary } = await api.agent.askJson<{ summary: string }>({ prompt, schema })
```

A work folder for a record — guide §6.2, 4 (f). Needs `folders: true` on the page, `AppFeature.subject_chat` for your `context.kind`, and `allow-subject-chat`.

```tsx
const changed = await changeSubjectFolder(api, { kind: 'record', id }, record.chatId, 'choose', () => stillOpen(id))
```

A conversation inside your own page — guide §6.3 "A conversation in your own screen".

## Must not

- Put the user's text in `instructions`. Instructions name the record by id; the agent reads the text with tools.
- Change data for the agent any other way than a `write: true` tool. The gate asks the user before each call.
- Give a feature window `open_app_window` (`APP_NAV`). Its way to a conversation is `open_chat_window`.
- Choose or send a folder path from a page. The app's own picker chooses; the page holds ids and keys.
- Edit or renumber a storage schema step that has shipped. Only add steps, with the next free number.
- Run the app against anything but its own screens and your own standalone version, or register a repository you do not trust as a work folder.

## Verify

- `yarn verify` — every check of the default build. Green means every step passed, with zero compiler warnings (`cargo check --all-targets` fails on one).
- With modules: `yarn verify:all-modules`, or `ARI_MODULES=<name> bash scripts/verify.sh`. A direct `cargo` call needs the exact feature list: `node scripts/modules.mjs --features` prints it.
- `yarn check:base` looks for the sample's words only. Put your feature's words in `NAME` in `scripts/check-base-apart.sh`, or your names in `base/` go unnoticed.
- `yarn check:brand` finds the template's names left after you changed `brand.json`.
