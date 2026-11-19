# Bundled React screens

The app uses six React 19 + Astryx pages: `home`, `agent`, `settings`, `logs`,
`standalone`, and `confirm`. Their HTML entries live in `app/`; production sources
live here. Home/agent navigation is in memory. No screen consumes URL query/hash,
`postMessage`, or `window.name` as input. Native settings-menu navigation uses a
fixed initialization flag or a parameterless document event, never a URL.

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

`platform/api.ts` is the typed screen/app interface; `AgentSide` comes from the
shared `@ari/agent-ui` package. `platform/dto.ts` mirrors Rust's native projections.
`platform/tauri.ts` names the real IPC calls, tagged by backend status. The fake
is only for tests/gallery and never a fallback for a native failure.

Home, agent and notes attach the shared target/session/ask stores over encrypted
window IPC (`TAKES_THE_AGENT` in `mount.tsx`); notes holds them for the small chat a
line of a note opens, and is given no `openSettings`. Rust assigns `app://bundled` and enforces committed document, trust and epoch
checks. The six exact page paths are allow-listed by `shell/servers.rs`; old pages,
unknown paths, query/hash input, credentials and unexpected ports are refused.
`http://tauri.localhost` is bundled only on Windows; the Vite origin only in debug.
The Tauri CSP remains authoritative, including `frame-ancestors 'none'`.

Settings, logs and confirm have separate capabilities. Confirm gets only
`confirm_pending`, `confirm_answer`, and `ui_booted`: no events, opener or window
control. It displays the exact text and ID fetched once, starts with Deny focused,
and guards duplicate/stale answers. It never listens for close requests. Rust
refuses on close/timeout and waits for native teardown before the next question.
`boot.tsx` reports only after a successful commit and effects; the production-React
boot test covers render, child, effect, layout-effect and caught errors.

UI API **4** identifies the six-page contract. API 3 Vue bundles cannot replace it.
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
capability, no plaintext IPC path and no conversation store. The other windows
keep `pendingAgentSettings`, which refuses all eleven before any transport.
Legacy native handlers in `command_names::UNEXPOSED` have no page grant.

The native menu owns opening settings; `AgentSide.openSettings` still has no shell
command. Session deletion/compaction, actual account login, runner execution,
attachment staging, storage reset and signed update behavior require integration
and the first human launch. Browser QA cannot validate WKWebView/Tauri ACLs.

The gallery uses fictional accounts, usage and folders. Its shared agent fake has
no real resume/history and may show a default runner label. The shared chat
composer remains cramped at 320–414 px; it is not forked here.
