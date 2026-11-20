# Bundled React screens

The default build has seven React 19 + Astryx pages: `notes`, `agent`, `settings`,
`logs`, `confirm`, `guide`, and `chat`; the `servers` module adds `home` and
`standalone` adds `standalone` (`scripts/modules.mjs`). Their HTML entries live in
`app/`; production sources live here, in two folders. Home/agent navigation is in memory. No screen consumes URL query/hash,
`postMessage`, or `window.name` as input. Native settings-menu navigation uses a
fixed initialization flag or a parameterless document event, never a URL. The chat
window is told what its conversation is about the same way: a value Rust checked
(`open_chat_window`) and wrote into its initialization script (`window.__APP_CHAT__`),
or an `app-chat` event once the window is open.

## Layout

The base and the sample stand apart, so that a fork sees what it keeps and what it replaces:

- `base/` — the template's own: `App.tsx` (the screen table), `mount.tsx`, `boot.tsx`, `ui.tsx`,
  `platform/` (the screen/app boundary: `api.ts`, `tauri.ts`, `fake.ts`, `dto.ts`, …), the screens
  in `screens/` (agent, chat, confirm, guide, home, logs, runner guide, settings, standalone),
  one entry module per page (`agent.tsx`, `chat.tsx`, …), `styles.css`, `tokens.css`, `env.d.ts`.
- `notes/` — the memo sample alone: the `Notes` screen, its editor (`MarkdownEditor.tsx`,
  `useDraft.ts`, `editorKo.ts`, `icons.tsx`), its styles (`notes.css`, imported by the screen and
  laid after the base's), its part of the boundary (`api.ts` — the `Note*` types and `NotesApi`,
  which `AppApi` extends), and its page's entry module (`main.tsx`).

`app/test/` follows the same split (`base/`, `notes/`; a test of both is the base's).

The base still names the sample where a fork edits it for its own feature: the screen table
(`ScreenName`, the `Notes` import and the editor's Korean strings in `base/App.tsx`), the notes
window's agent wiring in `base/mount.tsx`, `AppWindow`'s `'notes'` and `AppApi extends NotesApi`
in `base/platform/api.ts`, the notes IPC calls in `base/platform/tauri.ts`, the notes store, its
seed and its agent tools in `base/platform/fake.ts`, the rich text editor's stylesheet and
placeholder rule in `base/styles.css`, and the gallery's screen list.

From the repository root:

```sh
yarn --cwd app test
yarn --cwd app type-check
yarn --cwd app vite:build
node app/scripts/test-boot.mjs
yarn --cwd app gallery
```

The gallery is served at `http://localhost:5187/gallery/`. Its fake, sources and
output are excluded from the production build and the signed UI bundle. The
production Vite server uses port 1420 and the native home is `/home.html`.
Every HTML title and screen brand comes from `brand.json` at build time.

## Native boundary and security

`base/platform/api.ts` is the typed screen/app interface; `AgentSide` comes from the
shared `@ari/agent-ui` package. `base/platform/dto.ts` mirrors Rust's native projections.
`base/platform/tauri.ts` names the real IPC calls, tagged by backend status. The fake
is only for tests/gallery and never a fallback for a native failure.

Home, agent, notes and chat attach the shared target/session/ask stores over encrypted
window IPC (`TAKES_THE_AGENT` in `base/mount.tsx`). Chat holds the conversation a line of a
note opens (the small chat, in a window of its own); notes draws no conversation and
attaches to know when the agent is at work on the open note, and to register and remove
its notes' work folders (`workspace.register-root{ key: 'notes/<id>' }`, the app's folder
dialog; the page neither chooses nor sends a path — the answers carry the root and the
view model keeps its last name; the `notes/<id>` key is the page's own rule, as Rust does
not check workspace keys per window). After a folder change it tells an open chat window
to turn to the note's new conversation (`api.openChat(topic, true)`, a retarget: nothing
is opened or brought forward). Neither is given `openSettings`. The chat page may
also ask its own window for a little more height as its message box grows
(`chat_window_grow`, 0–44 px, bounded in Rust; `capabilities/chat.json`). Rust assigns `app://bundled` and enforces committed document, trust and epoch
checks. The build's exact page paths (`ui_update::PAGES` — seven by default, nine with
every module) are allow-listed by `shell/pages.rs`; old pages,
unknown paths, query/hash input, credentials and unexpected ports are refused.
`http://tauri.localhost` is bundled only on Windows; the Vite origin only in debug.
The Tauri CSP remains authoritative, including `frame-ancestors 'none'`.

Settings, logs and confirm have separate capabilities. Confirm gets only
`confirm_pending`, `confirm_answer`, and `ui_booted`: no events, opener or window
control. It displays the exact text and ID fetched once, starts with Deny focused,
and guards duplicate/stale answers. It never listens for close requests. Rust
refuses on close/timeout and waits for native teardown before the next question.
`base/boot.tsx` reports only after a successful commit and effects; the production-React
boot test covers render, child, effect, layout-effect and caught errors.

UI API **7** (`app/ui-version.json`) identifies the page set and the commands the
screens call; the app takes a downloaded bundle only with the same API number.
Packaging and Rust loading both reject missing pages or extra HTML, including
the gallery. Signature, increasing build number and boot fallback checks remain.

## Pending integration

Account/reset commands are deliberately disabled, even if a later merge registers
a matching name. `ARRIVES_LATER` lists the eight `accounts_*` commands and
`settings_reset_storage`. They reject with an explicit unavailable error before
IPC; `accounts-sign-in` is not subscribed. Their DTOs/event spelling must be
reconciled with P4 before enabling anything. The reset implementation must work
without initialized storage, ask native confirmation, stop/invalidate runtime
work, and preserve work folders and standalone files.

The settings window binds the eleven protocol callbacks (settings projection,
runner detection/test/adoption, role/session defaults, default-folder pick/clear
and folder registration/update/removal) with `createAgentSettings` over its own
target store: the shared sealed v2 transport and the window's existing agent
capability, no plaintext IPC path and no conversation store. The notes window builds
its own target the same way, shares it with its agent side (a window attaches once),
and takes only `registerFolder` and `removeFolder` from it. The other windows keep
`pendingAgentSettings`, which refuses all eleven before any transport.
Legacy native handlers in `command_names::UNEXPOSED` have no page grant.

The native menu owns opening settings; `AgentSide.openSettings` still has no shell
command. Session deletion/compaction, actual account login, runner execution,
attachment staging, storage reset and signed update behavior require integration
and the first human launch. Browser QA cannot validate WKWebView/Tauri ACLs.

The gallery uses fictional accounts, usage and folders. Its shared agent fake has
no real resume/history and may show a default runner label. The shared chat
composer remains cramped at 320–414 px; it is not forked here.
