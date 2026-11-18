# Bundled React screens (P6 additive lane)

This directory is a reviewable replacement for the bundled Vue screens. It does not change the running app. The gallery works without Tauri or a server; production entry points use the real IPC adapter and fail closed where the P5 stores are not wired yet.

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

- `src/platform/api.ts`: one `AppApi` screen/app boundary. `agent` is the **imported** `AgentSide` from `web/src/agent/agent.ts`, not a copied or extended conversation interface. Origin is always `app://bundled`.
- `src/platform/fake.ts`: working in-memory implementation, using the web app's existing fake for conversation streaming and permissions. Account secrets are never placed in projections or call logs. Data is explicitly fictional.
- `src/platform/tauri.ts`: real native calls, with exists/changes/arrives comments on each function. `ARRIVES_LATER` names every proposed command; tests reject unlisted command names. The opener plugin command is checked separately against the existing scoped opener capability.
- `AgentSettingsPort` is a `Pick<AppApi, …>`, not another agent-side contract. It is the P5 store binding for encrypted protocol operations: runner detection/test/adoption, settings, roles and folders. Do not implement these by passing plaintext command bodies to `agent_loopback_frame`.
- `src/mount.tsx` currently uses the existing web agent stub plus `pendingAgentSettings`. Replace both with real P5 stores at integration. No real conversation, sign-in, native picker or native reset is claimed to work in this isolated lane.

P4 defines the eight `accounts_*` command names but not full Tauri DTO signatures. The `{ input }`, `{ id }`, prices/range arguments, result projections and window event `accounts-sign-in` here are **provisional**. Reconcile them with the landed backend. `settings_reset_storage` is a **P6 proposal for P3 Q4**, not a command already promised by P3/P4.

## Switch-over checklist

1. Finish P3/P4 and wire the real P5 `AgentSide` and `AgentSettingsPort` in `mount.tsx`. The adapter must attach only to `app://bundled`, using the existing document-bound, epoch-bound encrypted protocol connection; reject any different attach origin. Keep the web and bundled page on the same client/store implementation.
2. Reconcile account payloads/events and register the reset command. Reset must work even when storage initialization failed, require a native confirmation, stop/invalidate runtime work, safely reset only agent storage and sealed secrets, and never delete work-folder or standalone files. Preserve Rust's authoritative approval checks.
3. Point Vite/Tauri pages and native menu/window URLs to the new home, agent, settings, logs, standalone and confirm entries. These are separate HTML files, not hash routes. Keep home/agent navigation in memory; no query/hash, `postMessage`, or `window.name` input. Settings remain in the settings window; this lane adds no broad settings capability to server-capable windows.
4. Update `shell/servers.rs`, `shell/window_login.rs`, native confirm/log/settings constructors and bundled-page classification for the chosen paths. Update `ui_update.rs`'s `PAGES`, bundle/boot validation, UI packaging scripts and fallback tests to cover the new entries. React reports `ui_booted` only after a successful commit.
5. Reconcile `command_names.rs` and capabilities. Home needs PICKER/UI_BOOT, agent needs AGENT_LOCAL/UI_BOOT plus the HTTP(S)-scoped system opener, settings needs APP_WINDOWS and P4 account/reset commands plus AGENT_LOCAL, standalone needs STANDALONE_PAGE, and confirm/logs retain their narrow native window checks. Events stay local and window-targeted; never grant these capabilities to remote pages. Preserve `frame-ancestors 'none'` in Tauri's CSP (a meta tag cannot enforce it).
6. Port the source-pinning Rust tests in `shell/picker_tests.rs` and `shell/acl_tests.rs`: picker token/CSS/no-inline-script/prefill/invoke tests; settings and standalone command equality; Vue guarded boot; no browser dialogs. Update `ui_update.rs`'s page/asset tests and `app/scripts/test-boot.mjs`. Retain the trust/permission behavior tests. No Cargo command was run by this lane.
7. Only after integration passes, delete legacy `app/src/{App,Logs,Confirm,Standalone}.vue`, `main.ts`, `standalone.ts`, `picker.ts`, `api.ts`, `standaloneApi.ts`, `boot.ts`, `icons.ts`, `base.css`, `picker.css`, `theme.css`, replace legacy `app/{index,picker,standalone}.html`, remove Vue/plugin-vue dependencies and configuration. First relocate the type-only DTO imports in this lane's `api.ts` to the authoritative shared contracts. Keep the separate Astryx check bench unless its owner retires it.
8. Run the real native checks: server-free chat, add/detect/test account, native folder selection, official sign-in/cancel, approval and window-close refusal, storage-key-loss recovery, standalone lifecycle, signed update and UI boot fallback. WebKit gallery QA does not replace WKWebView/Tauri ACL checks.

## Shared gaps, kept visible

`AgentSide` lacks selected runner/model/workspace/mode/effort in `start`, their mutation callbacks, attachments, resume/history/delete, and connection/error state. This UI therefore uses default runner/model/folder settings, and does not show unsupported chat controls. `openSettings` is also still a stub; the native menu owns settings navigation for now. Move the common interface to agent-client with a web re-export later rather than copying it here.

`AccountSettings` has no per-account sign-in eligibility, managed/signed-in/limited/tools/usage/price presentation, or asynchronous removal completion/error contract. Prices/tools/usage are typed native methods ready for its future controls. Model/environment editing is not exposed because P4 does not name a managed-account edit command; never route managed changes through page `runners.update`. At 320–414 px its fixed 360 px session field and nonwrapping section headers clip/truncate. That shared component must gain responsive widths and header wrapping; it is neither edited nor forked here. Desktop layouts were reviewed at 1280 px and narrow layouts at 320/375/414/768 px.

## Deliberate behavior changes

- Home opens a server in a new tab by default, preserving the bundled home/agent context. “New window” is explicit. The new view does not reuse the legacy current-webview navigation or pending-server prefill.
- No legacy hash navigation, deployment authentication/leases/pairing, remote agent claim, first-run account form or database/VC++ runtime check. Those were removed or prohibited by P2/P3/P7.
- Confirmation shows app summary/origin/detail as exact text. It does not parse label/value rows, trim whitespace, translate app-sent text, render Markdown, reload a replacement question, or size the native window from content. Long text wraps and scrolls with sticky actions. The integrator can set native initial bounds; Rust still denies on close/timeout.
- The settings form keeps drafts across its internal sections. Origins and progress poll without overwriting edited labels. Logs retain lines on failed reads, copy visible rows only, and follow the latest line even when the 1,000-line buffer stays full.
- Session and tool controls use `agent-ui`. Existing credential-centric MCP labels are overridden through its supported translation API to say whether this origin has app tools.
