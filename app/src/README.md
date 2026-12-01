# Bundled React screens

The default build has seven React 19 + Astryx pages: `notes`, `agent`, `settings`,
`logs`, `confirm`, `guide`, and `chat`; the `servers` module adds `home` and
`standalone` adds `standalone` (`scripts/modules.mjs`). The first is the app feature's, named by
`brand.json` `appFeature`. Each page's HTML sits beside its
entry module, with its owner (`base/<page>.html`, `notes/notes.html`); the app still loads them
at the root (`/<page>.html`): `vite.config.ts` builds them to `dist/<page>.html` and the dev
server answers `/<page>.html` with the page's file. Production sources live here, in two folders. Home/agent navigation is in memory. No screen consumes URL query/hash,
`postMessage`, or `window.name` as input. Native settings-menu navigation uses a
fixed initialization flag or a parameterless document event, never a URL. The chat
window is told what its conversation is about the same way: a value Rust checked
(`open_chat_window`) and wrote into its initialization script (`window.__APP_CHAT__`),
or an `app-chat` event once the window is open.

## Layout

The base and the sample stand apart: the sample calls the base, never the reverse. Nothing under
`base/` names the sample, so a fork deletes `notes/`, adds a folder for its own feature, and edits
only the places that put the two together.

- `base/` — the template's own: `App.tsx` (the base's screens, or an app screen given as
  `children`), `mount.tsx`, `boot.tsx`, `ui.tsx`, `platform/` (the screen/app boundary: `api.ts`,
  `tauri.ts`, `fake.ts`, `dto.ts`, …), the screens in `screens/` (agent, chat, confirm, guide,
  home, logs, runner guide, settings, standalone), each page's HTML and entry module (`agent.html`, `agent.tsx`, …),
  `styles.css`, `tokens.css`, `env.d.ts`.
- `notes/` — the memo sample: the `Notes` screen and its editor (`MarkdownEditor.tsx`,
  `useDraft.ts`, `editorKo.ts`, `icons.tsx`), its styles (`notes.css`, with the rich text
  editor's), its api (`api.ts` — the `Note*` types and `NotesApi`; `tauri.ts` — its IPC over the
  base's `Invoke`; `fake.ts` — its store, tools and the pretend agent's script over the base's
  fake), `page.tsx` (how its window is mounted), and its page (`notes.html`) with its entry module (`main.tsx`).

`app/test/` follows the same split: `base/` tests the base alone (an app screen there is made up),
`notes/` tests the sample and the sample with the base.

### How a feature plugs in

A feature's page is an HTML file in its own folder (`app/src/<feature>/<page>.html`, named by
`brand.json` `appFeature`) whose one module mounts the feature through the base:

```tsx
// app/src/<feature>/main.tsx
import { mount } from '../base/mount'
mount('<page>', {
  agent: true,          // the window attaches to the agent over its window IPC (holds or watches conversations)
  openSettings: false,  // …and its agent screens may open the settings window
  folders: true,        // it registers and removes work folders, over a target of its own
  astryx: { 'ko-KR': { /* design-system strings its screen adds */ } },
  render: (api) => <Feature api={api} data={createTauriFeature()} />,
})
```

`mount(name, screen: AppScreen)` (`base/mount.tsx`) builds the base's `AppApi` for that window and
draws `render(api)` inside the base's `App`; the base's own pages are `mount('<name>')`. The
feature owns its data api: its types, a Tauri binding over the base's `Invoke`
(`base/platform/tauri.ts`) and, for tests and the gallery, a fake built on the base's
`createFakeApi`, which takes the feature's part of the pretend agent (`agent: { tools, reply,
seed }` — the `@ari/agent-ui/fake` script interface). A feature's error codes are added with
`addErrorTexts` (`base/ui.tsx`); its styles are imported by its screen and laid after the base's.
`api.openChat` opens the base's chat window on the feature's subject (one window per subject). The places that name both are
the feature's own `<page>.html`, `main.tsx` and page module, and the gallery.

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
Vite dev server uses port 1420, and the app starts on the feature's page (`/<appFeature>.html`);
`/home.html` exists only with the `servers` module.
Every HTML title and screen brand comes from `brand.json` at build time.

## Native boundary and security

`base/platform/api.ts` is the typed screen/app interface; `AgentSide` comes from the
shared `@ari/agent-ui` package. `base/platform/dto.ts` mirrors Rust's native projections.
`base/platform/tauri.ts` names the real IPC calls, tagged by backend status. The fake
is only for tests/gallery and never a fallback for a native failure.

Home, agent, notes and chat attach the shared target/session/ask stores over encrypted
window IPC (`PAGES` in `base/mount.tsx`; the notes window by `agent: true` in its page, `notes/page.tsx`). Chat holds the conversation a line of a
note opens (the small chat, in a window of its own); notes draws no conversation and
attaches to know when the agent is at work on the open note, and to register and remove
its notes' work folders (`workspace.register-root{ key }`, the app's folder
dialog; the page neither chooses nor sends a path — the answers carry the root and the
view model keeps its last name; the key is kept with the note and renewed at each folder
change by `changeSubjectFolder` in `base/platform/subjectFolder.ts`, as Rust does
not check workspace keys per window). After a folder change it tells the note's open chat window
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

UI API **10** (`app/ui-version.json`) identifies the page set and the commands the
screens call; the app takes a downloaded bundle only with the same API number.
Packaging and Rust loading both reject missing pages or extra HTML, including
the gallery. Signature, increasing build number and boot fallback checks remain.

## Pending integration

The storage reset command is deliberately disabled, even if a later merge registers
a matching name. `ARRIVES_LATER` (`base/platform/tauri.ts`) lists one command,
`settings_reset_storage`, which rejects with an explicit unavailable error before IPC; the
`accounts_*` commands are real IPC. The reset implementation must work
without initialized storage, ask native confirmation, stop/invalidate runtime
work, and preserve work folders and standalone files.

The settings window binds the twelve protocol callbacks (settings projection,
runner detection/test/adoption, role/session/default-account defaults, default-folder pick/clear
and folder registration/update/removal) with `createAgentSettings` over its own
target store: the shared sealed v2 transport and the window's existing agent
capability, no plaintext IPC path and no conversation store. A page with `folders: true`
(the agent and chat pages, and the notes page) builds its own target the same way, shares it
with its agent side (a window attaches once), and takes only `registerFolder` and `removeFolder`
from it. The other windows keep `pendingAgentSettings`, which refuses all twelve before any transport.
Legacy native handlers in `command_names::UNEXPOSED` have no page grant.

The native menu opens settings; `mount` binds `AgentSide.openSettings` to `open_app_window`
only for a page with `openSettings` (agent, home). Session deletion/compaction, actual account login, runner execution,
attachment staging, storage reset and signed update behavior require integration
and the first human launch. Browser QA cannot validate WKWebView/Tauri ACLs.

The gallery uses fictional accounts, usage and folders. Its shared agent fake has
no real resume/history and may show a default runner label. The shared chat
composer remains cramped at 320–414 px; it is not forked here.
