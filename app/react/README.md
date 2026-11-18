# Bundled React screens (P6 additive lane)

This directory is a reviewable replacement for the bundled Vue screens. It does not change the running app. The gallery works without Tauri or a server; production entry points use the shared P5 stores over window IPC. Account settings still fail closed until the P4 account DTOs are wired.

From the repository root:

```sh
yarn --mutex network install --frozen-lockfile
yarn --cwd app/react gallery
```

Open `http://localhost:5187/gallery/`. That one command builds and serves the gallery under the production CSP. Select a screen, state and language. The dependencies come from the existing root workspace installation; this directory deliberately adds no workspace or lockfile changes.

```sh
yarn --cwd app/react type-check
yarn --cwd app/react test
yarn --cwd app/react build          # six production pages, dist/
yarn --cwd app/react gallery:build  # separate gallery-dist/
```

The current `app/` build remains unchanged. Neither gallery source nor the fake implementation enters the new production build. Build-time product name, slug, standalone labels and the managed-login provider allow-list come from `brand.json`. An absent `accounts.managedLogin` means no managed subscription sign-in offer, as the P4 plan specifies.

## Boundaries and contracts

- `src/platform/api.ts`: one `AppApi` screen/app boundary. `agent` is the **imported** `AgentSide` from `@ari/agent-ui`, not a copied or extended conversation interface. Origin is always `app://bundled`.
- `src/platform/fake.ts`: working in-memory implementation, using `@ari/agent-ui/fake` for conversation streaming and permissions. Account secrets are never placed in projections or call logs. Data is explicitly fictional.
- `src/platform/tauri.ts`: real native calls, with exists/changes/arrives comments on each function. `ARRIVES_LATER` names every proposed command; tests reject unlisted command names. The opener plugin command is checked separately against the existing scoped opener capability.
- `AgentSettingsPort` is a `Pick<AppApi, …>`, not another agent-side contract. It is the remaining P4 account/settings binding for encrypted protocol operations: runner detection/test/adoption, settings, roles and folders. Every non-P4 operation in it already exists on the shared transport (`TargetStore.transport()`: `probeRunners`, `testRunner`, `addRunner`, `getSessionSettings`/`setSessionSettings`, `pickDefaultCwd`, `registerWorkspaceRoot`, `setWorkspaceDefaults`, `removeWorkspace`), so implement the port over a target store in the settings window, not with new Tauri commands. Do not pass plaintext command bodies to `agent_loopback_frame`.
- `src/platform/agent.ts` creates the real `AgentSide` with `createTargetStore`, `createSessionStore`, `createAskStore` and `createStoreAgent`. The app assigns the bundled origin; no caller supplies it. It differs from `web/src/agent/app.ts` only in where `invoke` comes from (the bundled `@tauri-apps/api` module rather than the injected `window.__TAURI__`). Only home and the agent tab attach; settings, logs, standalone and confirm get the same adapter with `invoke: null`, which makes no IPC call. The screens read the package view models with `useStoreSnapshot`. `mount.tsx` keeps only `pendingAgentSettings` pending P4 account projections. Window IPC is tested with `DeviceDouble`; native sign-in, picker, reset and actual runner execution still require integration checks.

P4 defines the eight `accounts_*` command names but not full Tauri DTO signatures. The `{ input }`, `{ id }`, prices/range arguments, result projections and window event `accounts-sign-in` here are **provisional**. Reconcile them with the landed backend. `settings_reset_storage` is a **P6 proposal for P3 Q4**, not a command already promised by P3/P4.

## Switch-over checklist

1. Finish P4 and replace `pendingAgentSettings` in `mount.tsx` with the account/settings projection and protocol callbacks (over the shared transport, see above; the settings window then needs its own attached agent in `mount.tsx`). The P5 conversation adapter is now wired. Verify native bundled-page classification assigns `app://bundled` and preserves the document-bound, epoch-bound encrypted IPC connection. Keep the shared client/stores and `AgentSide`; do not add a separate app conversation contract.
2. Reconcile account payloads/events and register the reset command. Reset must work even when storage initialization failed, require a native confirmation, stop/invalidate runtime work, safely reset only agent storage and sealed secrets, and never delete work-folder or standalone files. Preserve Rust's authoritative approval checks.
3. Point Vite/Tauri pages and native menu/window URLs to the new home, agent, settings, logs, standalone and confirm entries. These are separate HTML files, not hash routes. Keep home/agent navigation in memory; no query/hash, `postMessage`, or `window.name` input. Settings remain in the settings window; this lane adds no broad settings capability to server-capable windows.
4. Update `shell/servers.rs`, `shell/window_login.rs`, native confirm/log/settings constructors and bundled-page classification for the chosen paths. Update `ui_update.rs`'s `PAGES`, bundle/boot validation, UI packaging scripts and fallback tests to cover the new entries. React reports `ui_booted` only after a successful commit.
5. Reconcile `command_names.rs` and capabilities. Home needs PICKER/UI_BOOT, agent needs AGENT_LOCAL/UI_BOOT plus the HTTP(S)-scoped system opener, settings needs APP_WINDOWS and P4 account/reset commands plus AGENT_LOCAL, standalone needs STANDALONE_PAGE, and confirm/logs retain their narrow native window checks. The confirm page registers no close-request listener on purpose: a JS listener makes Tauri prevent the native close, and the confirm window holds no `core:window:allow-destroy`. Keep it that way, and do not grant destroy instead. Events stay local and window-targeted; never grant these capabilities to remote pages. Preserve `frame-ancestors 'none'` in Tauri's CSP (a meta tag cannot enforce it).
6. Port the source-pinning Rust tests in `shell/picker_tests.rs` and `shell/acl_tests.rs`: picker token/CSS/no-inline-script/prefill/invoke tests; settings and standalone command equality; Vue guarded boot; no browser dialogs. Update `ui_update.rs`'s page/asset tests and `app/scripts/test-boot.mjs`. Retain the trust/permission behavior tests. No Cargo command was run by this lane.
7. Only after integration passes, delete legacy `app/src/{App,Logs,Confirm,Standalone}.vue`, `main.ts`, `standalone.ts`, `picker.ts`, `api.ts`, `standaloneApi.ts`, `boot.ts`, `icons.ts`, `base.css`, `picker.css`, `theme.css`, replace legacy `app/{index,picker,standalone}.html`, remove Vue/plugin-vue dependencies and configuration. First relocate the type-only DTO imports in this lane's `api.ts` to the authoritative shared contracts. Keep the separate Astryx check bench unless its owner retires it.
8. In `confirm_window.rs`, when `build` reuses a still-open window for a new question, its close handler is still bound to the previous question's id and the page still shows the previous state; such a question can only time out (denied after 600 s). Either always rebuild the window per question or rebind the handler and reload the page. Not changed in this lane (Rust).
9. Run the real native checks: server-free chat, add/detect/test account, native folder selection, official sign-in/cancel, approval and window-close refusal, storage-key-loss recovery, standalone lifecycle, signed update and UI boot fallback. WebKit gallery QA does not replace WKWebView/Tauri ACL checks.

## Shared gaps, kept visible

The P5 shared interface now provides runner/model/workspace/mode selection, attachments, resume, older history, model/effort/mode changes, sign-in, target status/reconnect and disposal. The agent screen wires these controls. `openSettings` still has no native window-opening command; settings navigation remains owned by the native menu. Runner selection is a start option; changing the runner of an existing conversation is not an `AgentSide` operation. Session deletion and compaction remain unavailable.

The shared fake streams deterministic text, returns attachment handles in memory, has no older page and does not set resumable flags. Tests supply a derived view fixture for resume/history controls without copying the fake. Real history/capability flags, runner execution and attachment staging come from the shared store adapter and the native backend. The gallery has a fictional work folder and account usage/prices; it never probes a filesystem or signs in to a provider.

`AccountSettings` now shows managed/signed-in/limited status, usage and prices, and opens this host's per-model price dialog. The host reads provisional `accountStatus`/`accountUsage`, computes costs only when every row has an explicit cost or a matching price, and preserves other model prices on edit. Missing usage/cost stays unknown. The shared narrow-width field/header fixes are in use. Single-line account metadata and usage still ellipsize at small widths by shared-component design; the host does not override its CSS.

At 320–414 px the shared chat window's composer lets its two-line placeholder run over the runner/model label, and the header's more button is cut at the edge. The shared fake names every session's runner "Claude Code" in `SessionList`, whatever runner was chosen (the chat header is right). The fake agent has one work folder that the fake settings list does not show.

Remaining shared gaps: per-account sign-in eligibility and asynchronous removal completion/error semantics; tools capability presentation; model/environment editing for managed accounts (P4 has not defined those edits). No shared package is forked or modified here.

## Deliberate behavior changes

- Home opens a server in a new tab by default, preserving the bundled home/agent context. “New window” is explicit. The new view does not reuse the legacy current-webview navigation or pending-server prefill.
- No legacy hash navigation, deployment authentication/leases/pairing, remote agent claim, first-run account form or database/VC++ runtime check. Those were removed or prohibited by P2/P3/P7.
- Confirmation shows app summary/origin/detail as exact text. It does not parse label/value rows, trim whitespace, translate app-sent text, render Markdown, reload a replacement question, or size the native window from content. Long text wraps and scrolls with sticky actions. The integrator can set native initial bounds. It does not listen for the close request; Rust denies on close/timeout.
- The settings form keeps drafts across its internal sections. Origins and progress poll without overwriting edited labels. Logs retain lines on failed reads, copy visible rows only, and follow the latest line even when the 1,000-line buffer stays full.
- Session and tool controls use `agent-ui`. Existing credential-centric MCP labels are overridden through its supported translation API to say whether this origin has app tools.
