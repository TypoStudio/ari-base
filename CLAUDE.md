# CLAUDE.md — ari-base

**Ari Base** is a desktop app template with conversations with local AI agents built in (Tauri v2 + Rust, React + Astryx). It has no server; anything server-shaped is an optional module. Products fork this repository and replace the screens and features — Ari Deck (`../deck`) and the issue tracker app are the first. This file is the owner's working instructions; a fork's coding agent starts from `AGENTS.md` at the root (being written).

## At a glance

- **App**: Tauri + the agent conversation module + bundled screens. Seven pages: the feature's (`notes`, the sample) and the base's `agent`, `settings`, `logs`, `confirm`, `guide`, `chat`.
- **Built, all on `dev`**: phases P0–P9, root-fork support (I0), the feature name in `brand.json` (U1), `launch`/`pickerAgent`, the standalone progress display, the built-in local model `localmodel` (in every build), the feature seams the issue tracker needs (T3 `server_trust`/`server_commands`, `protocol`, feature-run conversations, feature routes, `external_commands`, `event_recorded`, `stored_browsers`; branch `tracker-upstreaming`, merged 2026-12-11).
- **State**: not released; the repository is private until it is finished. Human checks left: status document §2 items 13 and 14. Next: design document §11 and §12 (I1–I6).
- **Branches**: work on `dev` (the default branch; external pull requests go there). `main` holds releases only — merge `dev` into `main` when releasing. Rulesets on GitHub: only the owner pushes `main`; neither branch can be deleted or force-pushed (CONTRIBUTING.md).
- **Verify**: `yarn verify`, `yarn verify:all-modules`. Zero Rust warnings. CI (run by hand only, never on push or pull request) runs default, `servers` and all modules, on macOS.
- **Target**: macOS only for the first version. Windows and Linux code stays; CI does not build it.
- **Never** name the sample in `base/`, `packages/*/src` or a base capability file (`yarn check:base`).
- **Never** edit the issue tracker repository. It is read-only.
- **Never** release, and never write customer names, local paths or where signing keys are kept.
- **Running the app**: connect only the app's own screens and your own standalone; register only trusted repositories as work folders.
- When a step is done, leave one local commit and update the status document.

## Documents

Public documents: `docs/public/` (English, in the repository). Internal documents: `docs/internal/` (English, not in the repository — `.gitignore`). New documents follow this split, and every document opens with a short "At a glance".

| Document | Path | Use |
|---|---|---|
| Design document (canonical) | `docs/internal/design-ari-base.md` | Decisions r2–r16, open decisions §10, order of work §11, the issue tracker on Ari Base §12 |
| Developer guide | `docs/public/dev-guide-ari-base.md` | How a fork builds its app. No phases, history or test counts |
| Status document | `docs/internal/status-ari-base.md` | Phases §1, human-check list §2, known limits §3. Old records: `docs/internal/archive/` |
| Security review | `docs/internal/security-review-ari-base.md` | Findings §3, rules to keep §4, controls that must stay §6 |
| Protocol contract | `protocol/README.md` | Protocol v2. AG-UI mapping: `docs/public/protocol-ag-ui-mapping.md` |
| Research | `docs/internal/research/*.md` | Three surveys of the starting-point code |
| Ari Deck design | `../deck/docs/internal/design-ari-deck.md` | What the core must give Ari Deck (tool host, account model) |

## The base does not know the sample

- Everywhere — app screens `app/src/`, Rust `app/src-tauri/src/`, server `server/`, web `web/src/`, and their tests — the base is `base/` and the notes sample is `notes/`. Dependencies go one way, `notes/` → `base/`.
- No `base/` folder, `packages/*/src` or base capability file names the sample — in code, text or comments. `yarn check:base` (a step of `yarn verify`) checks; exceptions: `scripts/base-apart-accepted.tsv`.
- A feature reaches the base as one `AppFeature` value (`base/feature.rs`). A new feature = domain, commands, tools (`app/src-tauri/src/notes/`) + one window (`app/src/notes/`).
- Short Rust paths in documents (`shell/tabs.rs`) are relative to `app/src-tauri/src/base/`.
- State stores are framework-agnostic TS in `packages/agent-client`; the conversation UI is `packages/agent-ui` (Astryx, React 19). Vue components are not ported — only store logic and tests.
- The core takes no product words (issue, project, organization, trigger).

Assembly points — the only places that name both the base and the feature:

- `app/src-tauri/src/lib.rs` (`APP_FEATURE`, the command list, the change notice), `build.rs`, `capabilities/<feature>.json`, `src/acl_tests.rs`
- the feature's page and its entry module: `app/src/<feature>/<page>.html`, `main.tsx` with `mount(name, page)`. Base pages are `app/src/base/<page>.html`; the app opens `/<page>.html` either way
- `app/gallery/main.tsx`, `server/start.js`, `web/src/main.tsx`

`scripts/modules.mjs` resolves the module list and reads the feature's name from `brand.json`.

## `brand.json`

Every product identifier comes from this file. After a change run `yarn gen:tauri-conf`. `yarn check:brand` finds leftover names; accepted ones, with reasons, are in `app/scripts/brand-accepted.tsv` (`SITKRELAY-*` labels, crate names).

| Key | Rule |
|---|---|
| `appFeature` | The feature's name: window label, page `<name>.html`, `capabilities/<name>.json`. The crate does not compile unless `APP_FEATURE.label` matches |
| `modules` | Optional modules (`servers`, `standalone`) → Cargo features of the same name. `build.rs` refuses a mismatch. `ARI_MODULES` (`all`, `none`, a list) overrides. `localmodel` is in every build; naming it is accepted and ignored |
| `launch` | `"feature"` (default) or `"servers"`: opening the app opens only the server windows. Needs `servers` |
| `pickerAgent` | `false`: the server picker offers no conversations and does not attach to the agent |
| `tray` | `false` by default: no tray icon |
| `deepLinkScheme` | `null`: nothing is registered or read |
| `accounts.managedLogin` | Empty: subscription sign-in is off |

`AppFeature.in_menus: false` drops the feature window's menu and tray items. The library crate is `ari_base_lib`. The screen bundle `api` is 10 (`app/ui-version.json`).

## Windows and tabs

- Launch opens the notes window. With no usable runner, the runner guide window (`guide`, "Set up an AI agent") opens in front of it: cards for the built-in model (first, downloads in place), agents already on this computer (one press: register, pick a model, make default — `base/agent_setup/`), and Claude Code's install and sign-in. Settings opens it again ("Set up an AI agent…").
- Windows: notes (sample — the developer's window), conversations (`agent`), settings, activity log (`logs`), confirmation window (`confirm`), runner guide, mini chat window (`chat-…`).
- On macOS windows are tabs, in two groups that never mix (`shell/tabs.rs`): the app's windows (`notes`, and `notes-2`… from "New Notes Tab", ⌘T) and the agent module's windows (conversations, settings, activity log). Conversations and settings are always two tabs of one window.
- The feature's window has no app bar, conversation list, runner guide or `APP_NAV`; those belong to the agent module's windows.
- An app window opens only its own page. The screen background is the grey canvas (theme body); cards and panels are surfaces.
- The conversation window (`AgentChatWindow`, `packages/agent-ui`) is laid out as Astryx's AI chat template (`ai-chat`): Astryx's message list, bubbles, tool-call lists and composer on the transcript's own scroller (not `ChatLayout` — `StickToBottom` is the only follower), each turn of the agent one message under one avatar, and a panel at the side for what the conversation made (`artifacts`, `onReadArtifact`; default `localDocuments` — the Markdown and text files the agent wrote). Developer guide §6.3, "What a conversation made".

## The notes sample: editing a note with the agent

- **Notes**: list, search, pin, Markdown file import (one note per file; the name is the title), rich-text editing saved as Markdown (`@astryxdesign/richtext`).
- **Storage**: table `notes` (schema v3; v4 adds `pinned`) seals the title and conversation id. The body is a plain Markdown file in the OS Documents folder `AriMemo`.
- **Commands**: seven `notes_*` (`notes::command_names::COMMANDS`), answered only to `notes.html` in a notes window.
- **Tools**: the in-app tool host `AppToolHost` serves `list_notes`, `search_notes`, `read_note`, `add_note`, `update_note`. Writes pass the same gate and approval. No delete tool.
- **Line button**: hovering a line, or selecting text, shows a button in the left margin (`--note-gutter` 40px, one column; the line is chosen by pointer height alone).
- **Mini chat window**: the button opens window `chat-<32 hex>` beside the notes window — one per subject (`shell/app_windows.rs` `chat_label`) — with the line or selection quoted above the input. The agent edits the whole note; the write is approved in that window's permission box. The window grows with its input (`chat_window_grow`, 0–44px).
- **One conversation per note**: the screen makes the id (`newConversationId()`), keeps it with the note (`chatId`, `notes_set_chat`) and passes it on every call, so any line, and a restart, continue the same conversation.
- **A work folder per note**: the folder button calls `workspace.register-root{ key }` (default key `notes/<note id>`). The app's folder picker chooses; the page never sends a path. Binding a key to a note is the page's rule — Rust does not separate keys by window. A CLI runner works there with its own tools; an HTTP runner gets the notes tools plus the base's folder tools there.
- Setting, changing or clearing the folder of a note that has a conversation always makes a new id (`replace`; the screen asks first if the conversation has started) and retargets an open mini chat window (`api.openChat(topic, true)`) without opening or raising it.
- While the agent works, the note is read-only and the folder button is off. Deleting a note removes its folder registration. A conversation deleted in the conversations window starts again with the same id (`SessionSummary.lost`).
- The base supplies `AgentLineButton`, `AgentMiniChat`, `useAgentWorking` (`@ari/agent-ui`) and command `open_chat_window` (Rust checks the request). Adding them to a screen: developer guide §6.2, "Calling the agent from a screen".

## Capability groups per window

Groups are in `base/command_names.rs`; a test holds each capability file equal to its groups.

| Window | Groups |
|---|---|
| `settings` | `APP_WINDOWS` (settings, `accounts_*`), `APP_NAV`, `AGENT_LOCAL`, `UI_BOOT`; `LOCALMODEL_COMMANDS`, `EXTERNAL_AGENTS` (always) |
| `agent` | `APP_NAV`, `AGENT_LOCAL`, `SUBJECT_CHAT`, `UI_BOOT`, link opening |
| feature (`notes`, `notes-*`) | Its own commands, `CHAT_NAV`, `AGENT_LOCAL`, `SUBJECT_CHAT`, `UI_BOOT`. No link opening |
| `chat`, `chat-*` | `AGENT_LOCAL`, `CHAT_WINDOW`, `SUBJECT_CHAT`, `UI_BOOT`, link opening |
| `guide` | `RUNNER_GUIDE`, `LOCALMODEL_GUIDE` (four of `LOCALMODEL_COMMANDS`), `APP_NAV`, `UI_BOOT` |
| `confirm`, `logs` | `CONFIRM`, `LOGS`; both `UI_BOOT` |
| `main`, `server-*` (`servers`) | `PICKER`, `AGENT_LOCAL`, `UI_BOOT`; `STANDALONE_PAGE`, `STANDALONE_ENTRY` with `standalone`; `CONNECTED_SERVER` for one connected origin |

- `SUBJECT_CHAT` (`subject_chat`) reads and changes any subject's conversation id and work-folder key; it is not bound to the window's subject.
- `SUBJECT_CHAT` also holds `conversation_document`: a Markdown or text file (`.md`, `.markdown`, `.mdx`, `.txt`, at most 1 MiB) inside the folder a conversation of the app's own works in, as it is on disk now — for the artifact panel beside a conversation. The folder is derived at the call, as at a spawn (`sandbox::conversation_cwd`); the path is resolved as a folder tool's is; a conversation that does not exist has no folder (`toolhost/folder.rs` `conversation_document`).
- The notes window uses its agent connection only to keep the note read-only while the agent works, and for `registerFolder` and `removeFolder` on its own subject.

## Optional modules

They stay in the repository and are off in the default build. A module that is off has no commands, permissions, screens or T2 in the build. Module capability files are in `app/src-tauri/modules/<module>/capabilities/`, added at run time only in a build with the module.

- `servers` — server list, server windows, tabs.
- `standalone` (needs `servers`) — the standalone server (`server/`, Node + `node:sqlite`, no Postgres) and its web (`web/`). Its screen always shows what it is doing, with a progress bar; the run contract's `progress` has an optional `label {ko?, en?}`.

## Built-in model (`localmodel`, in every build)

- A built-in local model that runs only on this computer. The user adds any number of models (up to 32; `state.json` v2 is the list, the first the default; the one `localmodel` runner record lists them all, so each conversation picks one). Each model has its own server (a `Supervisor` each, `install::Layout::slot_dir`), started by the first turn naming it, never by adding it; as many run at once as `machine::budget` allows (70 % of RAM less 1.5 GiB, 75 % from 36 GiB), and the one asked for longest ago stops first. A model is pinned (downloaded on a click), found (already on this computer: each program's default folder and wherever it was moved — `OLLAMA_MODELS` or the Ollama app's model location, LM Studio's pointer or `downloadsFolder`, `HF_HUB_CACHE`/`HF_HOME`, `LLAMA_CACHE`; `found::places`) or hub (a fitting list from Hugging Face: the default list from six publishers, a search from every author — by trend, downloads and each publisher; an `owner/name` id also finds that model's quantisations; publishers' builds of the original first; up to 32). A llama.cpp model takes up to eight LoRA adapters (a hub search result or a picked GGUF with `general.type` `adapter` and the model's `general.architecture`): the model's one server loads them all at scale 0 (`--lora … --lora-init-without-apply`), each adapter is a model name of its own in the runner record (`<model alias>.lora-<slug>-<8 hex>`), and a turn naming it sends `lora` with that one on (`managed_http::Endpoint::body`, the base's generic per-request fields). The server runs in a sandbox (macOS) or a Job Object on a checked loopback port (Windows). macOS on Apple Silicon and Windows x64 (Vulkan engine: GPU when there is one, else CPU). On Apple Silicon a second engine, the MLX engine (Ollama's macOS release, `catalog::MLX_ENGINE`, `ollama serve` only, fetched on first use), runs the Ollama models kept for its MLX runner, in place and read-only, on a checked loopback port under `server::MLX_PROFILE`; one `ollama serve` a model, under `run-mlx/`, so both engines and several models run at once. Thirteen `localmodel_*` commands for the settings window (three of them `localmodel_lora_*`); four of them (`LOCALMODEL_GUIDE`: status, download, pause, use) also for the runner guide's first card (design document r15, r16). Not a module: no `cfg`, the commands are always registered, and its capability file (`modules/localmodel/capabilities/localmodel.json`, the one non-optional file in `modules/`) is always granted at startup. Naming it in `modules`/`ARI_MODULES` is accepted and ignored (`RETIRED`); the `localmodel` Cargo feature is empty, kept so an old `--features localmodel` is not refused. The engine and models live in a per-user folder every Ari app shares (`<OS data folder>/Ari/localmodel`, e.g. `%APPDATA%\Ari\localmodel`); partial downloads, `state.json` and `run/` stay per app in `<app data>/localmodel`. Each app lists the model files it uses in `users/<identifier>.json`, and deletes a shared file only when no other app lists it (none at all if a list is unreadable). A llama.cpp model runs at 64K or 32K tokens when the file's own `context_length` and the 70 % rule allow, else at the context it was added with (`machine::run_ctx`). The HTTP tool loop learns a model's window from a refusal for size and sends each request cut to fit, the stored history whole (`runtime/fit.rs`). Real-engine tests need no flags: `cargo test --lib localmodel::install::tests::the_real_engine_installs -- --ignored --nocapture`.

## Agents on this computer (`base/external/`)

- Off by default (`settings.json` `externalAgents.enabled`). When on, agents the app did not launch (Claude Code, Codex, Gemini CLI, Claude Desktop) get the feature's tools over MCP: the app's own binary with `--mcp` is their stdio server and carries messages to an external grant on the MCP proxy (`<app data>/external-agents/endpoint.json`, 0600). The settings card "이 컴퓨터의 에이전트" registers it in each agent (`external_agents_*`, settings page only).
- At start, with the setting on, entries pointing at another copy are re-registered in the background (always when that copy is gone; when it still exists, in a release build only — a debug run leaves it). A failure, or an endpoint that did not open, is an OS notice to check Settings › AI agents, once per key per run (`shell::notice`, the base's "settings need you" notification).
- Origin `app://external-agents`: not T1/T2, gets one host and only while on: the in-app host, or the running standalone's when the feature lists no in-app tool (a `launch: "servers"` fork like the issue tracker). First use per app run and every write are asked in the confirmation window (`ToolGate::approve_here` — same gate). Under a session the app itself launched, the shim offers no tools.

## Agent runtime

- **Protocol v2** is the only protocol the app speaks: 33 commands, 13 events. `conversation.start{ context?, instructions?, workspaceId? }`, `workspace.register-root{ key }`, header `x-agent-session`. Ids a page chooses are format-checked at decode. AG-UI is mapped, not adopted.
- **Storage**: `agent.sqlite3`. Every table starts with `origin`; a sealed value's AAD includes the column name. Schema steps are one numbered line — base v1, v2, v5; sample v3, v4. Never edit or renumber a shipped step.
- **Work folders**: `(origin, key)`, used by that origin only, judged again at every run. Refused: a folder that contains home (`/System/Volumes/Data`), `/private/etc`, a folder that became a link. The default folder is for the app's own screens and the standalone only.
- **Trust model**: T1 — bundled screens, virtual origin `app://bundled`. T2 — the origin of the app's own running standalone. T3 — a server the feature trusts through `AppFeature.server_trust` (`shell/server_trust.rs`, `servers` only; the base has no registration or lease of its own, the product implements them). Anything else is `not_trusted`.
- **Permission box (S-01)**: on every conversation path. Write and run approvals and bypass-type modes go through this computer's confirmation window, and a bypass permit is bound to the one mode that window showed. A mode chosen on the app's own screens skips it.
- **Tools**: one `ToolHost`, one gate (list, schema, limits, write approval). MCP runners use `mcp_proxy`, which terminates MCP itself; HTTP runners use the core's tool loop (Anthropic, OpenAI-compatible, Ollama). The app picks the host by origin; its own screens get the in-app host. A result may carry pictures (`ToolOutcome.pictures`; PNG/JPEG by their bytes, at most two, 4 MB and 4,000 px each, checked at the gate — `runtime/pictures.rs`): MCP `image` content; in the loop only for a model that sees pictures and only in the requests that answer that step; never in stored history (a line in the result's text instead).
- **Folder tools** (`toolhost/folder.rs`): in a tool-loop conversation with a chosen work folder (never the default folder), the gate adds `list_files`, `search_files`, `read_file`, `edit_file`, `write_file`, `run_command` after the host's list (the host wins a name). The folder is derived at every list and call; the writes follow the conversation's mode, read at every call (`ToolGate::unasked`): default asks edit/write/run (diff shown for edits), `plan` neither lists nor runs them, `acceptEdits` runs edit/write unasked and still asks run, `bypassPermissions` asks nothing — the last two only with this computer's grant; HTTP conversations take only these four modes; commands get no inherited secrets and, on macOS, run under `sandbox-exec` as a guard against accidents, not a boundary (writes only to the folder, temp and package caches; no reads of the usual credential files or app data) — the person's approval is the control. Such a turn gets 40 steps / 100 calls and a short coding guide in its system text.
- **Sub-agents**: on the wire, `conversation.tool-call.subagent` marks a call that starts one (`input.description`, `input.prompt`); its calls and deltas carry `parentToolUseId` (the launcher's `toolUseId`), and snapshot parts keep them (a sub-agent's text is a part of its own, never in `turns[].text`); its result is the sub-agent's report. Claude Code (`bridge.rs`): the line's `parent_tool_use_id` is stamped; `Agent`/`Task` is a launcher; a background launch's immediate result (`isAsync`) is dropped and the call remembered, and its `task_notification` becomes the result (other tasks' are nothing); a `SubagentHandback` call is the sub-agent's text. `sessions.rs` holds the turn `Running` through a `result` while `background_tasks_changed` lists any `local_agent`/`local_workflow` (never `local_bash`); `session_state_changed: idle`, an interrupt and the child's end clear it. Tool loop: `run_subagent`, offered after the host's when the model gets tools (never in a confined conversation) — the same loop with no history, depth 1, the same gate and approvals, its own budget, six a turn, within the turn's 30 minutes; only its report is kept in history (`toolloop.rs`).
- **Confined conversations** (`AppFeature.session` → `SessionRule { app_tools_only, folder }`, asked for the bundled origin only, from the context stored once at the start): the app's tools and nothing else — Claude Code only in a verified version (`sessions::VERIFIED_CLAUDE_CODE`) with allow-list flags, checked before the first prompt and on `init`; HTTP as is; other runners refused `app_tools_only_unsupported`. No folder tools (`ToolGate::confined`). `folder` must be inside the app's data directory (`sandbox::rule_folder`). The gate's tool-list cache is per `(origin, conversation)`.
- **Attachments as text and pictures**: an HTTP or confined conversation gets attachments written into the turn (`commands::inline_attachments`; 512 KiB held, 256 KiB HTTP); documents other than text through `AppFeature.attachment_text`; pictures as the model's image input (Claude Code stream-json, an HTTP model that sees them — `capability::model_takes_pictures`), never as a path.
- **The app's own turns**: `commands::app_start`/`app_prompt`/`app_interrupt` (Rust only, the private `Sender::App`, bundled origin, `ScopeCheck::app_may_drive` — the app's own account). `app_prompt` with `shown` gives the model the framed text and records a plain line (`fromApp: true`).
- **Runners**: the runner decides resident or one-shot. Resident: claude (stream-json), codex (app-server), and over ACP gemini plus the agents `ollama launch` offers (OpenCode, Qwen Code, Cline, Copilot CLI, Hermes, Droid, Oh My Pi, Poolside, DeepSeek Harness, OpenClaw — launch words in `sessions::ACP_LAUNCH`; OpenClaw gets no MCP). Pi is one-shot (`-p`, prompt on stdin). A one-shot CLI that cannot ask goes through the confirmation window at start and at every prompt. `instructions` is applied per path; a runner that takes the prompt only in argv answers `instructions_unsupported`. `agent.ask` is `runners.ask` (claude and HTTP only). A one-shot conversation queues a prompt sent while its turn runs (`QUEUED_PROMPTS`, four; an interrupt cancels them with the turn) instead of refusing it, and every streamed chunk of an HTTP reply — thinking, a tool call's arguments — is the turn's sign of life for the five-minute model timeout.
- **Account model**: an account sits on a runner record (subscription, metered, local; several per service); billing is derived. A managed account has a 0700 config folder; secrets are sealed `secrets` rows; usage is the `usage` ledger. The settings window uses sixteen `accounts_*` commands; storage reset is not available. Inherited API keys are removed from the environment of CLI runners billed by subscription. Anthropic prompt caching is not requested.
- **Detection**: a loopback server that needs a key (the local API proxy, `127.0.0.1:8317`) shows as "found — needs a key". A non-vendor Anthropic address gets tools by the account switch.

## Security

- The state of each finding is in the security review ("At a glance", §3). Keep its §4 rules; never remove a §6 control.
- Open, all medium or low: S-04, S-05, S-16 (reopened — a runner's environment variable names are the user's choice), S-25, S-32, S-37, S-38. Accepted for `localmodel`: S-49–S-53, and S-54 (tool calls the built-in model writes as text are run — security review §8).
- Fixed with a limit left: S-18, S-33 (`app/standalone-floor.json`, raised by hand), S-36 (cursor-agent and `{{prompt}}` templates take the prompt in argv — the screen says so), S-47, S-48.

## Decisions in force

- Order: the core → Ari Base → Ari Deck. App first (r9): the default app has no server and the sample lives inside the app.
- The issue tracker repository is the root fork of Ari Base (r14).
- License: Apache License 2.0 since 2026-12-17 (owner) — `LICENSE` (the unchanged Apache text), `NOTICE` (copyright line), `LICENSE.ko.md` (a Korean summary, shown first in Settings › About). It replaced the Ari Base License 1.0 and its no-resale clause.
- Korean UI words (owner, 2026-12-17): "easy" means *commonly used*, not native Korean. Use the words Korean software UIs use, Sino-Korean and loanwords included: 검색 (not 찾기), 삭제 (not 지우기/잊기), 선택 (not 고르기), 다운로드 (not 내려받기/받기), 수정, 변경, 이동, 복원, 연결 해제. Keep 지우기 only for "Clear" (a field, the log). Removing an item from a list says 삭제, and its confirmation says what really happens — the file is deleted, or only the list entry goes (another app uses the file, or it is another program's file).
- The built-in model's written tool calls are run (owner, 2026-12-19, "내장 모델만 허용"): for a `managed_http` runner only, a call the model wrote into its text (Gemma 4 `call:<name>{…}`, Hermes `<tool_call>`, Qwen `<function=…>`) naming an offered tool, at a line's start (or within a line with its closing token after it) and outside a code block, quote or code span, is read and goes through the same checks, budget and gate as a structured one; one that cannot be read is a failed call fed back, and its text is never shown; one in a code block is not run, the model is only told so (twice a turn at most); an argument in a type it plainly stands for is taken as its schema declares (`runtime/written_calls.rs`, S-54). Every other runner still reads calls only from the native field. A built-in model's turn with tools asks for no thinking (`chat_template_kwargs.enable_thinking: false`, unless its source set it — `oneshot.rs` `no_thinking`): measured, it finishes the work sooner and more often.
- The built-in model's failed step is asked once more (owner's goal: app making must work with the built-in model): a step that ended in an output-limit cut, a repetition stop, an empty reply or llama.cpp failing to read the model's own tool call ("Invalid diff…", "input is nested more than…") is sent again with fresh sampling — a short platform hint for a cut, a repetition or an empty reply, carried by that request only — nothing of the failed attempt run or kept, at most two steps a turn and each once (`toolloop.rs` `retries_failed_steps`, `RETRIED_STEPS`). Every other runner fails the turn at once, as before. For every runner, a repeated line, short cycle or run-on piece is not a repetition stop while the messages sent with the request hold each of its words at least that often (`toolloop.rs` `Repetition`).
- Windows x64 builds again (`scripts/tauri.mjs`, the app manifest linked in `build.rs`), but Windows is not a target.

## Starting-point code

The issue tracker repository (`../../issue-tracker` from here): `desktop/`, `desktop/protocol/`, `web/src/agent/` and its standalone server. `desktop/…` and `web/…` paths in the design document and the research documents are relative to that repository.

## Terminology

Ari Base (this app) · Ari Deck (the platform app) · Ari app (an app on Ari Deck) · AriUI (an Ari app's screen document format). Never write "mini app" or "template app".
