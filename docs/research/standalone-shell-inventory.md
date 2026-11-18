# 조사: 단독버전·앱 화면·창 관리·식별자·릴리스 도구 목록

> 2026-11-17 조사. 대상은 이슈트래커 저장소(이 저장소 기준 `../../issue-tracker`)의 `develop` @ `4f4b979e`.
> 본문의 경로·줄 번호는 그 저장소 기준이며, 이후 커밋으로 어긋날 수 있다. 설계서(`../design-ari-base.md`)의 근거 자료다.
> 조사 시점의 가정(Vue 유지 등)은 설계서의 뒤 결정(Astryx, 포크, 외부 브라우저 연결 삭제 등)으로 바뀐 것이 있다 — 설계서가 우선한다.

# Research report: desktop/ + standalone/ as the base for a generic "template app"

Paths below are relative to the issue-tracker repository root (`../../issue-tracker` from this repository).

## Most important finding
**The chat and runner-settings screens are not in `desktop/src`. They live in the issue-tracker web app, which each server serves.**
- `web/src/components/LocalAgentSettings.vue` (2579 lines, route `/:orgSlug/settings/local-agent`, `web/src/router/index.ts:167`)
- `AgentChatDialog.vue` (1184), `AgentLiveDialog.vue` (2849), `views/AgentSessionsView.vue` (1314, `/agents`)
- Transport: `web/src/agent/transport/LocalRelayTransport.ts` (2603) and `agent/relay/*`

These talk to the app's Rust runtime over the `agent_loopback_frame` IPC command (`shell/agent_window.rs:1-28`). That path needs a "server window" whose server provides:
- `/api/agent/manifest` with a `relay.deploymentOrigin` block (`runtime/deployments.rs:14,87`)
- `/api/auth/me` (`agent_window.rs:453`)
- device enrollment endpoints (`/api/agent/devices/...`)

So a template keeping chat and runners must do one of two things:
- **(a)** ship a server that implements those agent and auth endpoints and serves those web components, or
- **(b)** move the chat and runner UI into the app's own bundled pages and call the runtime directly over IPC. The old direct path `web/src/agent/transport/TauriAgentTransport.ts` (407 lines, slated for removal per the design doc, §3.2) is a reference for this.

The runtime sizes: `runtime/` 43.3k lines, `transport/` 8.1k, `auth/` 8.5k, `crypto/` 3.5k. A large share of it is issue-tracker specific:
- `triggers.rs` (personal-trigger job polling `/api/manage/triggers/me/jobs`), `jobs`, `dispatch`
- `deployments`, `pairing`, `remote.rs` relay
- git routes, `share`, `auth/deeplink.rs` (`sitk://draft`)

---

## 1. standalone/server

**How `start.js` (651 lines) puts the pieces together**
Everything runs in one Node process on 127.0.0.1.
1. `readConfig` (93-111). Env: `STANDALONE_DATA_DIR`, `STANDALONE_JWT_SECRET` (at least 32 bytes), `STANDALONE_PORT`, `STANDALONE_CONTROL=stdin`, plus first-run `STANDALONE_ADMIN_NAME`, `_ORG_NAME`, `_ADMIN_EMAIL`, `_ORG_LANG`.
2. Lock file `server.lock` (153-171).
3. `server.json` state (117-130).
4. Port selection (200-213): random port in 20000–40000, saved and reused because the origin is part of the stored data.
5. Embedded PG16 via `embedded-postgres` (272-316). DB and user are both named `issuetracker`. On Windows it uses `pg_ctl` (324-342). It also cleans up an orphaned postmaster (227-244).
6. `configureApiEnv` (358-394) scrubs `PG*`/`AWS_*`/`JWT_*` and sets `DB_BACKEND=postgres`. It also sets dummy DynamoDB values and the S3 endpoint `/_s3`.
7. knex migrations from `api/src/repositories/postgres/migrations` (396-413). Data from a newer package gives `DATA_TOO_NEW`.
8. `ensureAdmin` (419-472) seeds through `authService.signup` and `seedFirstUserService`, with a random password nobody sees.
9. `addAgentInstallGuide` (476-486) is issue-tracker specific.
10. Express setup (561-580): Host-header check returning 421, `/_s3` local S3, static `WEB_DIR`, the api app, then an SPA fallback.

The run contract (`README.md:25-122`):
- stdout carries one JSON event per line: `progress`, `ready{origin,admin{sub,name,email,tokenVersion},org…}`, `error`, `stopped`, `admin-token`.
- stdin takes `stop` and `admin-token`; EOF also means stop.
- Exit codes 0–4; `--check-runtime` probes for the VC++ runtime.

**Admin token**
- The app signs it itself: HS256 over `ready.admin` claims plus `iat`/`exp` (30 days) with the JWT secret (`desktop/src-tauri/src/standalone/server.rs:139-153`).
- The secret is created once and kept in the keychain vault under `standalone-jwt-secret` (`standalone/mod.rs:38, 393-411`).
- The token is handed to the window through `resolve_window_login` (`window_login.rs:26-29`, `standalone::token_for` `mod.rs:125`).

**Data dir**
- `<app_data_dir>/standalone/package/` (replaced whole on install) and `<app_data_dir>/standalone/data/` (the `STANDALONE_DATA_DIR`), per `package.rs:1-8, 36-90`.
- `data/` holds `server.json` (port, pgPassword, s3 keys, adminUserId, bootstrapped), `pg/`, `files/`, `logs/server.log` (`README.md:146-156`).

**Upgrades**
- Package: release → verify → stop → swap (see §2).
- Schema: `knex.migrate.latest` on every start.
- Compatibility: the package `package.json` `standalone.runContract=1` and `appVersionRange ">=0.1.0 <1.0.0"` are checked by `package.rs:308-331` before install and before every start.

**Build: `scripts/build-package.sh` (266 lines, macOS host only)**
- Builds web with `VITE_API_URL=/api` and refuses `web/.env*` (66-78).
- api with `npm ci --omit=dev` and no native addons (80-92).
- Fonts pinned in `fonts/package.json` (Pretendard, Outfit, JetBrains Mono), rewritten into `web/fonts` by `bundle-fonts.mjs`. `check-package-web.mjs` then fails the build if any external asset remains.
- Official nodejs.org Node 26.13.0 with pinned sha256 (21-26, 111-140).
- `embedded-postgres` for one os/cpu; `lipo -thin` (PG native 297MB → 70MB), dylib dedupe, `codesign --verify` (155-197).
- Windows: removes symlinks and PL modules, then runs `check-windows-imports.mjs`.
- Output: `tar.xz` (`xz -9e`), signed with `tauri signer` when `TAURI_SIGNING_PRIVATE_KEY` is set. Manifest written twice: versioned, and the fixed name `standalone-<platform>-<arch>.json` (224-262).

**Size**
- Design doc: about 140MB package (`docs/design-issue-tracker-desktop.md:108`).
- Local `api/node_modules` is 140MB with dev dependencies; `web/dist` is 4.6MB.
- Node and PG binaries dominate. No built artifact was present to measure.

**`local-s3.js` (229 lines)**
- An S3-compatible endpoint on disk at `/_s3`: SigV4-verified Put/Get/Head/Delete/List, with public read for `upload/editor-images/`.
- It exists only because the api uses `@aws-sdk/client-s3` without changes. A template does not need it.

**What a minimal template server needs**
Keep (generic):
- the run contract: events, stdin control, exit codes, lock, persistent port, Host check, log rotation, graceful stop
- app-signed HS256 token auth. It is just HMAC, so the server only verifies `Authorization`/cookie with the shared secret; no user DB is needed (a single implicit admin).

Drop:
- embedded PG, which also removes the whole VC++ runtime problem: only the Windows PG binaries need it
- knex/api seeding, `local-s3`, the fonts pipeline (unless web uses CDN fonts), `.well-known/issue-tracker-agent.json`, DynamoDB stubs

For storage, Node 26's built-in `node:sqlite` or JSON files is enough for an example dashboard. The package would then be Node binary + `start.js` + static `web/` + tiny API.

If chat stays server-served (option (a) above), the template server must also implement the agent manifest, `auth/me` and device-enrollment endpoints. That is the dominant cost.

---

## 2. desktop/src-tauri/src/standalone/*.rs (4,893 lines)

| File | Lines | Role |
|---|---|---|
| `mod.rs` | 592 | ties the add-on to the app (lifecycle below) |
| `release.rs` | 990 | fetches the package from the public release |
| `package.rs` | 840 | verifies, unpacks, swaps, deletes |
| `server.rs` | 854 | `Supervisor` for the child process |
| `commands.rs` | 691 | 18 `standalone_*` IPC commands |
| `vc_runtime.rs` + `vc_runtime_win.rs` | 763 + 163 | Windows VC++ runtime install |

**Install / download / release flow**
- `release.rs:27` `RELEASE_BASE = https://github.com/TypoStudio/issue-tracker-standalone/releases/latest/download`. Debug builds can override it with env `STANDALONE_RELEASE_BASE` (43-50).
- Manifest name is `standalone-{platform}-{arch}.json` (52-55). Every hop must be https to github.com or `*.githubusercontent.com` (57-68). Archive cap 512MB, manifest cap 64KB.
- `install_latest` / `fetch_and_replace` (309-367):
  1. manifest → `check_compatible`
  2. downgrade refusal
  3. download
  4. `verify_archive` with the minisign signature, which must match the **app's updater pubkey** from `tauri.conf.json` (`mod.rs:110-113`)
  5. stop the server
  6. `replace_package`, which checks the inner manifest equals the downloaded one
- `package.rs:30` `PACKAGE_NAME="issue-tracker-standalone"`. `platform_here` (266-280) maps Windows to x64 always.
- Local-file install (`commands.rs:438-447`) works only in debug builds (`LOCAL_INSTALL_DISABLED`).
- Checks for package updates run at most hourly (`mod.rs:45`).

**VC++ runtime (Windows)**
- `vc_runtime.rs:24-27`: download `https://aka.ms/vs/17/release/vc_redist.x64.exe`; Authenticode signer must be "Microsoft Corporation"; https to Microsoft hosts only.
- Runs elevated with `/install /passive /norestart` (UAC).
- Triggered when `start.js --check-runtime` reports it missing, after unpack and before start (`commands.rs:263-340`).
- PG-only concern, so a no-PG template can drop it.

**Server process lifecycle**
- `Supervisor::spawn` (`server.rs:244-330`) starts `node start.js` with `env_clear` plus `INHERITED_ENV` (35-37), the `STANDALONE_*` env, and `RELAY_AGENT_ENABLED=true`. stdin and stdout are piped; on Windows it uses `CREATE_NO_WINDOW`.
- Timeouts: start 180s, stop 30s, command 10s (26-31).
- `Status` enum (90-106): Stopped / Starting{stage} / Running / Stopping / Failed / Crashed.
- In `mod.rs`:
  - `setup` (134-174) starts with the app if installed and bootstrapped, and offers a restart on crash.
  - `ensure_started` (273-303) retries `LOCKED` 5×2s.
  - `after_ready` (413-441) calls `servers::adopt_standalone` (server-list entry "내 컴퓨터/My Computer", `mod.rs:100`). When the port moved it calls `window_login::move_origin` and alerts the user.
  - `ensure_for_url` (443-459): picker click starts the server. `before_restore` (461-475) waits up to 20s. `stop_on_exit` (477-482).

**Generic vs issue-tracker specific**
- Generic and reusable almost as-is: `Supervisor`, `package.rs`, `release.rs`, and the HS256 signer once the identifiers below are parameterized.
- Specific:
  - repo URL `release.rs:27`; `PACKAGE_NAME` `package.rs:30`
  - the `FirstRun` name/org/email/lang form (`server.rs:42-51`, `mod.rs:358-391`, env `STANDALONE_ADMIN_*`/`ORG_*`)
  - `RELAY_AGENT_ENABLED`
  - Korean/English strings about editor images (`mod.rs:430-438`)
  - `commands_settings::forget_deployment` coupling (`mod.rs:427, 498`)
  - the `PG_DLL_MISSING` / `contract_code` hack (`server.rs:123-129`)

---

## 3. desktop/src (the app's own Vue screens)

`vite.config.ts` builds three entry pages: `index.html`, `picker.html`, `standalone.html`. `main.ts` (29 lines) mounts App, Confirm or Logs by hash; `boot.ts` (19) calls `ui_booted`.

| File | Lines | What it is |
|---|---|---|
| `App.vue` | 1418 | Settings window (below) |
| `picker.ts` + `picker.html` + `picker.css` | 397 + ~ + 252 | Server picker: list from `servers.json`, address input/probe, "내 컴퓨터" Standalone card with 9 card states, `connect_server`, `open_server_window`, `open_standalone_page`. Brand SVG and "Simple Issue Tracker" in `picker.html:7,12,16`. |
| `Standalone.vue` | 850 | 단독버전 page: install/update/notes, first-run form (name/org/email), start/stop, VC runtime notice, delete data/package. Polled. Also embedded as a settings card. |
| `standaloneApi.ts` | 124 | Wrappers for the `standalone_*` commands |
| `Logs.vue` | 130 | Activity log viewer (`logs_recent`/`logs_clear`) — generic |
| `Confirm.vue` | 214 | Native confirmation window (pairing SAS code, runtime confirmations) — mostly generic; pairing text is relay-specific |
| `api.ts` | 382 | IPC wrappers and `FEATURE_LABEL` |
| `theme.css` | 195 | Byte copy of `web/public/themes/damchae.css` |
| `base.css` | 562 | Shared base styles |
| `icons.ts` | 29 | Section icons |

**How the settings window is organized**
There is no runner settings screen here. `SECTIONS` (`App.vue:55-63`), with a `standalone` section inserted after the second one when the package is installed (85-87):
- **device** (929-1007): device name, autostart, start-in-tray, keep window logins, max concurrent trigger sessions, install ID/version/build/loopback port
- **servers** (1009-1167): agent "deployments" — add / label / remote relay / auto-connect / pause / logout. These are relay registrations, distinct from the picker's address book.
- **triggers** (1170-1182): explanatory text only. Issue-tracker specific.
- **browsers** (1184-1236): approved external browsers, revoke. Relay specific.
- **features** (1238-1252): capability table from `capabilities.rs`
- **diagnostics** (1254-1296): metrics
- **update** (1298-1340): app update, screen (UI bundle) update, update address

Issue-tracker / relay specific: servers (deployments), triggers, browsers, features, the Standalone first-run fields, and all Korean product strings. Generic: device, diagnostics, update, logs.

---

## 4. Window and tab management (shell/, 10,841 lines)

**`servers.rs` (4169 lines). Server-list-specific parts:**
- address book `servers.json`: `normalize`, `resolve`, probe with http fallback only for loopback/private hosts (101-270)
- `MAX_ENTRIES=10`, `ServerEntry{url,lastUsedAt,confirmed,label,standalone}` (46-92)
- Standalone adopt/forget (348-477)
- `connect` / `disconnect` / `reopen_held` (1420-1565)

**`servers.rs` generic tab-manager parts:**
- window labels `main` / `server-*` / `ext-*` (49-54)
- session save/restore/freeze in `session.json` and `session-held.json`, holding tabs until their origin is confirmed (554-1098)
- macOS native NSWindow tabbing, `TABBING_IDENTIFIER="sitk-server"` (56): join group, duplicate tab/window, tab context menu, titlebar back/reload/new-tab buttons, tab overview, next/prev/select-by-index, merge all windows, key monitor (1253-1415, 2114-3310)
- titles (496-540), `build_shell_window` (1890-2041), `open_external_window` (1846)
- On Windows tabs are separate windows (`tab_icon.rs:7`).

**Other shell modules**
| File | Lines | What it does |
|---|---|---|
| `mod.rs` | 592 | setup, start-in-tray, reopen after restart, window files at bundle-dir root (`servers.json`, `session.json`, held, `zoom.json`, 102-132), page-load and window-event hooks |
| `placement.rs` | 211 | window-state plugin plus a two-thirds-of-screen first placement; `window-geometry.json` — generic |
| `zoom.rs` | 151 | 12 app-wide zoom steps in `zoom.json` — generic |
| `menu.rs` | 565 | KO/EN menu: new window/tab, reload, zoom, duplicate, tab nav, merge, back-to-picker, settings, Standalone, logs, update check (14-52) — generic apart from labels |
| `tab_icon.rs` | 330 | fetches `/favicon.svg|.ico` (28) of a connected server and puts it in the macOS tab title — generic |
| `widget.rs` | 486 | issue-tracker **site widget** bridge for `ext-*` windows (`widget_open_agent`) — specific, drop |
| `window_login.rs` | 715 | per-window token in memory, the committed-document origin gate (`GATED_COMMANDS` 47-61, `allowed` 298+), a new tab inherits the server's last login, Standalone windows get the app-signed token — generic pattern; token shape tied to the web's `sessionStorage['jwt-token']` |
| `login_vault.rs` | 614 | persists window logins across restart in the keychain vault (`window-login/<loginRef>`, `server-login`) — generic |
| `oauth.rs` | 308 | system-browser Google/Slack OAuth via `sitk://oauth`, state prefix `sitk_` (43-45) — issue-tracker api specific |
| `content_filter.rs` | 462 | blocks `xn--` hosts (Tauri `Url::parse` panic workaround); rule-list id at :54 — generic, keep |
| `agent_window.rs` | 1206 | app-window agent attach without pairing — chat-critical, server-API coupled |

**Trust and ACL**
- `command_names.rs` is the single source of truth. `build.rs` compares it with `generate_handler!` and tests keep it equal to the capability JSONs.
- Groups: `APP_WINDOWS` (`capabilities/default.json`; windows settings/confirm/logs; local only), `STANDALONE_PAGE` (`standalone.json`), `UI_BOOT` (`ui-boot.json`), `PICKER` (`shell-picker.json`), `CONNECTED_SERVER` (runtime), `EXTERNAL_PAGE` (`widget-bridge.json`).
- A remote origin gets IPC only through `grant_ipc` (`servers.rs:1194-1206`), which adds a runtime capability `server_capability(url)` (1154-1186). It is scoped to that exact origin URLPattern (escaped, 1126-1139), windows `main`/`server-*`, with event listen, opener and the `CONNECTED_SERVER` commands only.
- `grant_ipc` is called only after the user connects from the picker, or for an origin already marked `confirmed`.
- Gated commands must also come from the window's committed top-level document origin (`window_login.rs`). `STANDALONE_PAGE` commands require a bundled page (`window_login.rs:302-303`, `servers::is_bundled_page` 151).
- The Standalone origin is trusted only while it equals the live child's `ready.origin` (`standalone/mod.rs:120`).
- Note: `src-tauri/src/capabilities.rs` is not Tauri ACL. It is the agent feature table (`Feature`/`Support`) sent to the web.

---

## 5. Identifiers and branding to parameterize

**Config and build files**
- `desktop/src-tauri/tauri.conf.json`:
  - `:3` productName "Simple Issue Tracker"; `:5` identifier `kr.typostudio.issue-tracker`
  - `:16` CSP; `:30` deep-link scheme `sitk`; `:35` updater `pubkey`
  - `:46-55` icons; `:62` WiX `upgradeCode 63e84c7d-614f-55bd-93dc-f159e56a0171`
- `tauri.<customer>.conf.json:3` (customer build identifier, e.g. `com.example.customer-app`)
- `Cargo.toml:2` crate `issue-tracker-desktop` (also the binary name and HTTP UA, `http.rs:13-18`); `:4` description; `:10` lib `simple_issue_tracker_relay_lib`
- `desktop/package.json:2,7`
- `Info.plist`, `en.lproj` / `ko.lproj` `InfoPlist.strings`
- icons in `src-tauri/icons/*`; tray template and busy frames embedded at `tray.rs:209, 247+` (`scripts/make-tray-icon.py`, `make-tray-spinner.py`)

**Rust constants**
- `lib.rs:39` `SETTINGS_TITLE`, `:44` `LOGS_TITLE`, `:45` `DEEP_LINK_SCHEME "sitk://"`
- `auth/pairing.rs:76` scheme, `:85` default device name
- `shell/oauth.rs:43,45`
- `shell/servers.rs:56` `TABBING_IDENTIFIER`, `:58` `DEFAULT_TITLE`
- `shell/content_filter.rs:54`
- `storage/secrets.rs:27` `KEYCHAIN_SERVICE "issue-tracker-desktop"`; `storage/mod.rs:37` `DATA_SUBDIR "agent"`
- `updater.rs:45` `UPDATE_BASE`, `:49` `UI_UPDATE_BASE` (both `TypoStudio/issue-tracker-desktop`), `:74` dialog title
- `standalone/release.rs:27`, `standalone/package.rs:30`, `standalone/mod.rs:38` (keychain name), `:100` entry label
- `tray.rs:356` tooltip
- `runtime/confirm_window.rs:253`, `runtime/tauri_ctx.rs:104` window titles
- `runtime/mcp.rs:461` MCP name; `runtime/codex.rs:73`
- `auth/deeplink.rs` (`sitk://draft`)

**Web pages and server**
- `desktop/index.html:6`; `picker.html:7,12,16` (plus the brand SVG); `standalone.html` title; `App.vue:904`
- `standalone/server`: `package.json:2`; `start.js` lines 2, 26 (`me@standalone.local`), 28 (slug `local`), 107 (`내 컴퓨터`), 280 / 309-312 (PG user/db `issuetracker`); `build-package.sh:77, 108, 221`

**Scripts, CI, server-side setting**
- `scripts/publish-github.sh:17-22` (REPO, PRODUCT, BINARY, ASSET)
- `scripts/publish-release.sh:31-36` and `desktopApp` at 178-239 (org table in DynamoDB)
- `scripts/build-ui-bundle.sh:48`; `scripts/dev-bundle.sh:24, 73-98`
- `.github/workflows/desktop-windows.yml:40, 42` artifact names plus the variant matrix
- Signing key file location (README-release)
- Org setting `desktopApp` lives api/web side: `api/src/routes/orgRoutes.js`, `services/orgService.js`, `mcp/tools.js`, `web/src/views/DownloadsView.vue`, `OrgSettingsView.vue`. It is not used by the app itself.
- Docs table of all of these: `desktop/README-release.md:12-25`, design doc §2.

**Existing variant mechanisms (all thin)**
- Tauri config layering: `-c tauri.prod.conf.json -c tauri.<customer>.conf.json` (`package.json` scripts `build:prod` and `build:<customer>`). The customer layer overrides only the identifier.
- CI `matrix.variant` (prod/customer) runs `yarn build:${variant}`.
- Per-deployment `scripts/publish.<name>.env`.
- Env overrides: `UI_PUBLISH_BASE`, `STANDALONE_RELEASE_BASE` (debug only), `RELAY_BUILD_ID` (`build.rs:66-79`).
- The runtime "update address" setting (`updater.rs:127-186`).

None of the Rust or HTML constants are variant-aware. A template would need one brand file that `build.rs` reads into `env!` constants, plus a Vite define or HTML transform for the pages. Tauri config layering can be reused for identifier, productName, scheme, pubkey, upgradeCode and icons.

---

## 6. Release and update tooling — what is reusable

**`updater.rs` (873 lines)** — reusable as-is apart from the URLs and title.
- Builds endpoints at runtime (`tauri.conf` `endpoints: []`): `{base}/latest-{{target}}.json`, then `latest.json`.
- Base is GitHub, or the user-saved address (`settings.json` `updates.address`; https, http only on loopback).
- Checks 60s after start, then every 6h, plus manual. 404 counts as `NotPublished`.
- Download timeout 900s. Status is kept for the settings view.

**`ui_update.rs` (1285 lines)** — fully generic and valuable for a template.
- Signed screen bundles served through Tauri's asset hook (`OverlayAssets`), so the origin and CSP stay the same.
- `desktop/ui-version.json` `{api:3, build:3}`: a bundle is used only if `api` matches and `build` is above the embedded one.
- Boot-failure rollback after 2 missed boots.
- Required pages are listed at `:63`; data in `<bundle dir>/ui`.

**Scripts** — all reusable once the hardcoded names are parameterized.
- `build-ui-bundle.sh`: tar.xz plus `ui-latest.json`, signs, refuses a dirty tree or a non-increasing build, bumps `build`.
- `bump-version.sh` and `test-bump.sh`: keeps `package.json`, `Cargo.toml` and `tauri.conf.json` versions in step.
- `publish-github.sh`: stages or publishes the app release plus the fixed `ui` tag, which must never become Latest.
- `publish-release.sh`: S3 upload, manifests, org `desktopApp` in DynamoDB. Issue-tracker-infra specific, so drop or replace it.
- `dev-bundle.sh` (needed for deep links on macOS), `dev-signing-setup.sh`.
- `.github/workflows/desktop-windows.yml`: reusable. It still has a push trigger on `feature/IST-86-5-standalone-addon`, and README-release refers to a stale `standalone-windows.yml` name.

**Standalone package pipeline**
- `build-package.sh`, `run-package.mjs` (233 lines, an end-to-end reference for the app side of the run contract), `changelog-notes.mjs` (CHANGELOG ko/en → manifest `notes`), `check-*.mjs`.
- The pattern (pinned Node + signed tar.xz + fixed-name manifest + appVersionRange/runContract) is reusable. The PG, lipo and codesign parts can be dropped for a no-DB template.
- One signing key covers app updates, UI bundles and the Standalone package, all verified against `tauri.conf.json` `plugins.updater.pubkey`.
