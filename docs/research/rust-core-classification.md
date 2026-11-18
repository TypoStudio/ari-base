# 조사: Rust 코어 모듈 분류 (desktop/src-tauri/src)

> 2026-11-17 조사. 대상은 이슈트래커 저장소(이 저장소 기준 `../../issue-tracker`)의 `develop` @ `4f4b979e`.
> 본문의 경로·줄 번호는 그 저장소 기준이며, 이후 커밋으로 어긋날 수 있다. 설계서(`../design-ari-base.md`)의 근거 자료다.
> 조사 시점의 가정(Vue 유지 등)은 설계서의 뒤 결정(Astryx, 포크, 외부 브라우저 연결 삭제 등)으로 바뀐 것이 있다 — 설계서가 우선한다.

## Module classification for the template app: desktop/src-tauri/src (88,977 lines Rust)

All paths below are relative to `desktop/src-tauri/src/` in the issue-tracker repository (`../../issue-tracker` from this repository). Line counts include in-file tests.

**Main finding:** chat in an app window currently depends on the issue-tracker server. Four things are tied to it:
- **Server manifest:** the window gate reads `GET /api/agent/relay/manifest`.
- **Signed-in account:** it reads `GET /api/auth/me` with the window's token.
- **Server registration:** an `enrollments` row (a server-issued `deviceId`) is required before attach.
- **Lease heartbeat:** a live heartbeat lease is required before any turn starts (`runtime/commands.rs:531`).

So the template has to replace these with a local trust model. Just deleting files will not work.

### Rough bucket totals (they sum to 88,977)

| Bucket | Lines | Main contents |
|---|---|---|
| KEEP-AS-IS | ~22.9k | runners, session protocols, command/event core, crypto, loopback transport, window helpers |
| GENERALIZE | ~34.5k | lib.rs, commands, sessions, protocol, bridge, deployments, servers.rs, agent_window, storage schema |
| CUT | ~15.1k | standalone (4.9k), triggers, quickchat tool loop, jobs/dispatch/jobguard, gitstatus, widget, oauth, logins, chat_attachments, templates |
| OPTIONAL | ~16.6k | pairing/approval/lease/enrollment, remote relay, sharing/record keys, git tools, mcp_proxy, ui_update |

Outside src: the frontend `desktop/src` is 4.6k lines (App.vue settings and picker are GENERALIZE; Standalone.vue, standaloneApi.ts and standalone.ts are CUT). Integration tests in `desktop/src-tauri/tests` are 27.8k lines. The page side of the protocol is `web/src/agent/{relay,transport}` (~18.6k TS including tests), and the template's UI must bring it along.

---

### Top level

| File | Lines | Purpose | Class | Coupling |
|---|---|---|---|---|
| main.rs | 5 | entry point | KEEP | calls lib `simple_issue_tracker_relay_lib` (rename) |
| lib.rs | 1455 | builder: plugins, IPC list, setup wiring | GENERALIZE | titles :39/:44; `sitk://` :45; pair/draft/open/oauth deep links :84-287; lease, triggers and remote startup :832-1301; quickchat + `HttpTrackerApi` :853; standalone window :420 |
| capabilities.rs | 396 | feature table (must match web `AgentTransport.ts`) | GENERALIZE | features projects, git, jobs, templates, triggers, widget |
| command_names.rs | 203 | IPC names → ACL groups | GENERALIZE | `STANDALONE_PAGE`, `EXTERNAL_PAGE` (widget), deployments_*, browsers_* |
| commands_settings.rs | 965 | settings-window IPC | GENERALIZE | `settings_set_trigger_max_concurrent`, `deployments_{add,remove,set_remote,pause,logout,set_auto_connect}`, `browsers_{list,revoke}`. Keep get, autostart, start_in_tray, update, logs, confirm, metrics, `runners_authenticate` |
| http.rs | 141 | reqwest builder + User-Agent | KEEP | UA comes from the crate name |
| logbuf.rs | 315 | captures stderr for the logs window | KEEP | `[relay]` log prefix is used everywhere |
| metrics.rs | 520 | in-process latency/poll/backlog counters | KEEP | polling counters only matter with the remote relay |
| state.rs | 293 | tray state = projection of `deployments` + lease status | GENERALIZE | `ConnectionStatus` (lease, RemoteConnected) |
| tray.rs | 576 | tray menu | GENERALIZE | `TRAY_ID "relay-tray"` :16; "실행 중 작업" (jobs running) and stop-all read `JobStore` |
| updater.rs | 873 | app updater | GENERALIZE | `UPDATE_BASE`/`UI_UPDATE_BASE` = github TypoStudio/issue-tracker-desktop :45/:49; dialog title :74; org-overridable address |
| ui_update.rs | 1285 | signed screen-bundle overlay | OPTIONAL | same URLs; `ui-latest.json` |

### auth/ (8.5k lines). Server registration; almost all of it can go.

| File | Lines | Purpose | Class |
|---|---|---|---|
| pairing.rs | 2608 | `sitk://pair` flow plus `propose_for_window`/`collect_for_window` for app windows; `/api/agent/devices/pairings/{id}[/proposals,/confirm,/result]`; issues the `itk_` token with scopes `issues:read issues:write comments:write` (:249, :1043) | OPTIONAL |
| browser_approval.rs | 1082 | extra external browsers, revoke, key envelopes `/api/agent/devices/{id}/key-envelopes` | OPTIONAL |
| enrollment.rs | 546 | `enrollments`/`approved_browsers` rows (device_id, account, org_ids) | OPTIONAL (the current app-window path needs it) |
| lease.rs | 1180 | 15s heartbeat `POST /api/agent/devices/{id}/heartbeat`, 60s lease, `LeaseGate` | OPTIONAL (use the `AlwaysActive` default) |
| lifecycle.rs | 1504 | pause / stop-all / logout / revoked coordinator | GENERALIZE: keep "stop all work"; drop triggers, leases, device logout, org-access-lost |
| disconnect.rs | 419 | `DELETE /api/agent/devices/{id}` | OPTIONAL |
| confirm.rs | 326 | wording of the pairing / window-enroll native dialogs | OPTIONAL |
| agent_token.rs | 103 | re-mints the MCP agent token `/api/agent/devices/{id}/agent-token` | CUT |
| deeplink.rs | 672 | `sitk://draft`: third-party page fills the composer | CUT |
| mod.rs | 58 | re-exports | GENERALIZE |

### crypto/ (3.5k lines)

- **KEEP** (generic ECDH P-256 + HKDF + AES-GCM + ECDSA; "deployment" is just a string), as long as the encrypted protocol is kept:
  - envelope.rs 140, frame.rs 708, identity.rs 106, keys.rs 114, session.rs 134, wire.rs 111, vectors.rs 127, mod.rs 25
  - device_identity.rs 619: the app key; it signs the handshake transcript.
- **OPTIONAL:** records.rs 1442 (per-conversation record keys for remote sharing).

### storage/ (2.8k lines)

| File | Lines | Purpose | Class | Coupling |
|---|---|---|---|---|
| db.rs | 1218 | SQLite schema v16, sealed blob columns | GENERALIZE | see (e); file name `relay.sqlite3` :24 |
| mod.rs | 440 | data dir, key, lock | GENERALIZE | `DATA_SUBDIR "agent"` :37 under bundle `kr.typostudio.issue-tracker` |
| secrets.rs | 463 | keychain vault | GENERALIZE | `KEYCHAIN_SERVICE "issue-tracker-desktop"` :27; `NAME_LOGIN_TOKEN` (cut); `NAME_RECORD_AGREEMENT` (optional) |
| device.rs | 64 | install id | KEEP | |
| lock.rs | 89 | single-process lock | KEEP | file name `relay.lock` |
| records.rs | 552 | `record_keys` table | OPTIONAL | |

### runtime/ (~48k lines)

**KEEP** (12.6k):
- Runner protocols: acp.rs 247, codex.rs 682, and transports/* 1390 (cli 523, openai_compat 196, anthropic 146, tail 224, agy_stream 128, util 64, mod 109).
- Runners: runners.rs 2208, probe.rs 432, runner_ask.rs 358.
- Command/event core: dedupe.rs 779, turns.rs 662, outbox.rs 1069 (EventLog; the outbox delivery half is relay-only), permissions.rs 968, events.rs 222.
- Attachments and paths: attachments.rs 1277, picked.rs 286, quick_folders.rs 110.
- Support: config.rs 189, confirm_window.rs 444, native.rs 83, shellenv.rs 264, tauri_ctx.rs 148, vault.rs 173, test_ctx.rs 262, tests.rs 346.

**GENERALIZE:**

| File | Lines | What is coupled |
|---|---|---|
| commands.rs | 3385 | Command core plus backend. Arms to cut: `job.*`, `trigger.*`, `quick.*`, `draft.take`, `conversation.share`, `attachment.put-remote`, git and task arms. Lease gate at :531 (wired in lib.rs:943-947). `ConversationStart` passes `issue_code` and `org_id` (:1644, :1683) |
| sessions.rs | 3393 | Resident CLI sessions. `StartInput.issue_code` and `issue_title` :745; `job_token`/`job_lease` :788; `connect_mcp` defaults to **true** :124/:139 and injects tracker MCP :1008-1052; resident mode only for claude, gemini and codex :235-245 |
| protocol.rs | 1607 | `ConversationStart{kind: Issue\|Quick, org_id (required), project_id, issue_code}` :328-341; also the `quick.*`, `job.*`, `trigger.*`, `draft.take` types |
| bridge.rs | 2085 | Session events → protocol events. `chat_uploads` for the IST-53 `create_issue` marker; job partitions |
| conversations.rs | 1265 | `StartMeta.org_id`; `project_id`/`issue_id` columns |
| deployments.rs | 1370 | Server list. `RELAY_MANIFEST_PATH /api/agent/relay/manifest` :83 and fallback `/api/agent/manifest` :87; `relay.enabled`, `deploymentOrigin`, `protocolVersions`; reads `NAME_LOGIN_TOKEN` |
| context.rs | 486 | `DeploymentFile::{Logins, McpToken, Projects, Templates}`; everything is scoped per deployment |
| workspaces.rs | 959 | `wks_` registry keyed `(deployment, org_id, project_prefix)` |
| projects.rs | 451 | per-prefix mappings `deployments/<id>/projects.json` |
| sandbox.rs | 354 | allowed cwd = registered project roots |
| recovery.rs | 1037 | trigger-abort and lease-recheck hooks |
| mcp.rs | 821 | Keep only the config-writing helpers (`write_claude_config`, `write_codex_home`, `acp_entry`). `SERVER_NAME "issue-tracker"` :44, `TOKEN_SCOPES` :271 and token minting via `/api/auth/me/tokens` :458/:624 are cut |
| quickchat.rs (part) | ~400 of 2668 | `RuntimeModelRunner` :1899-2296 is the only chat path for HTTP and one-shot CLI runners; extract it |
| mod.rs | 123 | module list |

**CUT:**
- triggers.rs 2034 (`/api/manage/triggers/me/jobs` :117)
- quickchat.rs remainder ~2268 (`HttpTrackerApi`: `/agent/run/open`, `/agent/intents`, `/agent/run/:id/close`, `/agent/runs/:id/approve|reject` :1816-1878)
- dispatch.rs 558, jobs.rs 520 (first move `ChatMessage` out; `transports::run` takes it), jobguard.rs 592
- gitstatus.rs 1500 (issue-code branch scan), chat_attachments.rs 375 (`/api/manage/issues/.../attachments/upload-urls`)
- logins.rs 473 (tracker JWT store), templates.rs 270 (`execute.md` uses `{{issue.*}}`)

**OPTIONAL:**
- Git and file tools: gitdiff.rs 610, gitroutes.rs 634 (partly depends on gitstatus), gitwrite.rs 169, filediff.rs 210, tasks.rs 239.
- mcp_proxy.rs 436: a generic credential-injecting loopback MCP proxy, but its upstream is `/api/mcp`.
- Remote relay: share.rs 1044, remote_attachments.rs 991.

### transport/ (8.1k lines)

- **KEEP** if the encrypted `/v1` protocol is kept (~5.4k): guard.rs 970, session.rs 1778 (`ApprovedBrowsers`, challenge/open), envelope.rs 611, local.rs 936, mod.rs 401, routes/* 713.
  - Light renames: `x-relay-session` header (session.rs:51) and the `relay.v1` subprotocol (socket.rs:74). The web client uses the same names, so rename both sides together.
  - The `/v1/pairings/complete` route is only for external browsers.
- **OPTIONAL:**
  - socket.rs 528: app windows never use it; `relay_from_window` refuses the socket (local.rs:749-751).
  - remote.rs 2171: lease API, trigger API, and remote polling of `/api/agent/devices/{id}/commands`, `/commands/{cid}/ack`, `/events`, `/attachments/presign`.

### shell/ (10.4k lines)

**KEEP:** placement.rs 211, zoom.rs 151, tab_icon.rs 330, content_filter.rs 462. For content_filter, rename `RULE_LIST_IDENTIFIER` :54.

**GENERALIZE:**

| File | Lines | What is coupled |
|---|---|---|
| servers.rs | 4169 | see (d) |
| agent_window.rs | 1206 | Server-window gate O1-O6: `is_confirmed_origin` from the picker; manifest; `/api/auth/me` :453; enrollment :825; `start_lease_for`; standalone special case :652 |
| window_login.rs | 715 | Committed-document/epoch tracking and `guard_token_commands` are generic and worth keeping. `save_auth_token`/`resolve_window_login` serve the web app's JWT |
| mod.rs | 592 | window files, `sitk://open`, `--background` |
| menu.rs | 565 | "new-server-window", "back-to-picker", standalone item |
| commands.rs | 139 | list/remove/connect/probe/disconnect server |
| acl_tests.rs, picker_tests.rs | 893 | tests |

**OPTIONAL:** login_vault.rs 614 (keeps web-app JWTs across restarts).

**CUT:** widget.rs 486 (customer widget bridge, `ext-*` windows); oauth.rs 308 (Google/Slack sign-in that bounces through `<server>/oauth` to `sitk://oauth`, :38-45).

### standalone/ (4,893 lines): CUT

It installs and runs the issue-tracker server package: `RELEASE_BASE` github issue-tracker-standalone (release.rs:27), the MS VC++ runtime, and a JWT secret.

---

## a) Minimal path for an app-window tab to chat with a local runner

**Web side:** `web/src/agent/relay/appWindow.ts` calls these IPC commands in `shell/agent_window.rs`:

1. **`agent_window_status`** (:561) → `check()` (:480). It runs the gate (server window, https or loopback origin) :137. Then it checks, in order:
   - the origin was confirmed on the picker (`servers::is_confirmed_origin`)
   - the loopback transport is present
   - `deployments::verify_manifest` passes (server manifest)
   - the window has a JWT
   - `account_of` → `GET {origin}/api/auth/me` works
   - `next_step()` (:527) needs an `enrollments` row for (origin, account).
2. **If there is no row, `agent_window_enroll`** (:604):
   - a native confirm
   - `deployments::add_deployment`
   - `pairing::propose_for_window` and `collect_for_window` (server pairing API)
   - `lib::start_lease_for` (lib.rs:179), which starts the lease, the trigger loop and the remote loop.
3. **`agent_window_attach`** (:808): `ApprovedBrowsers::approve_window` (in memory, bound to window label + document epoch). It returns `{deploymentId, deviceId, loopbackPort, devicePublicJwk, browserKeyId, pairingId}`.
4. **`agent_loopback_frame`** (:873) → `transport::local::relay_from_window` (local.rs:732), which serves the request in process (no socket):
   - `serve` (:326) → `guard.check` (Origin must equal the deploymentId)
   - `/v1/connections/challenge` and `/open`: ECDH handshake signed by the device identity (session.rs)
   - `POST /v1/conversations/:id/commands` → `command()` (:606) → `envelope::verify_and_open` → `CommandCore::handle_prepared` (commands.rs:442)
   - `run_gated` checks, in order: scope, pause, **lease** (:531), outbox capacity
   - `RuntimeBackend` match (:1600+): `ConversationStart` → `sessions::start` (sessions.rs:847).
5. **Runner spawn:**
   - claude: stream-json, in sessions.rs.
   - gemini: `acp.rs`.
   - codex: `codex.rs`.
   - All other runners (HTTP ollama/anthropic, agy, cursor-agent, aider…) work only through `kind:"quick"`. That goes to QuickChat → `RuntimeModelRunner` → `transports::run` (transports/mod.rs) → `cli.rs`, `openai_compat.rs` or `anthropic.rs`, and the QuickChat path is wrapped in the tracker tool loop.
6. **Events back to the page:** session `agent://session/*` → `EventSink` (events.rs) → `bridge::spawn` → `EventLog` → `events` table. The page long-polls `GET /v1/conversations/:id/events?after=` through `agent_loopback_frame`.
7. **Permissions:** `routes/permissions.rs` → `permissions.rs`.

**What an app-window-only template can drop:**
- remote.rs (relay polling), share.rs, remote_attachments.rs, crypto/records.rs, storage/records.rs, browser_approval.rs
- pairing.rs and enrollment.rs: replace with a local synthetic device, e.g. `deviceId` = install id, one fixed deploymentId
- lease.rs: construct `CommandCore` without `with_lease_gate`; the default `AlwaysActive` is at commands.rs:329
- disconnect.rs, agent_token.rs, deeplink.rs, the deep-link plugin and the `sitk` scheme (oauth also goes)
- socket.rs, the `/v1/pairings/complete` route, and even the TCP bind (`relay_from_window` calls `serve` in process)
- lifecycle's revoke and logout paths.

**Two template options:**
- **A (smaller change):** keep the envelope protocol (crypto + transport, ~8k lines) because `web/src/agent/relay` already speaks it. Rewrite `agent_window::check` to allow the app's own origins (bundled `tauri://localhost` or a configured origin) with no manifest, `/api/auth/me` or enrollment.
- **B (smallest code):** ship the chat and settings UI as bundled local pages. Tauri's ACL already trusts them, so plain IPC commands can call `CommandCore` directly and emit events through Tauri. This drops crypto, transport and agent_window (~10-11k more lines) but needs a new web client. `web/src/agent/transport/TauriAgentTransport.ts` is a precedent from the old shell: a direct-IPC transport with no envelope.

## b) Server dependency

The runtime itself does not need a server. Runners, sessions, storage and keychain are all local; the device identity is created locally. But the current wiring needs one for chat in app windows: the manifest, `/api/auth/me`, an enrollment, and an active lease. The MCP proxy defaults on (`connect_mcp: true`), but it is only attached when the deployment is reachable (`mcp::reachable_base`, sessions.rs:1023).

Every endpoint the app calls (all are not needed in the template unless noted):

| Endpoint | Where | What it is for | Current app-window chat needs it? |
|---|---|---|---|
| `GET /api/agent/relay/manifest` (fallback `/api/agent/manifest`) | deployments.rs:83/87 | window gate and adding a server | yes |
| `GET /api/auth/me` | agent_window.rs:453 | which account the window is | yes |
| `/api/agent/devices/pairings/{id}[/proposals,/confirm,/result]` | pairing.rs | registering this computer | yes, first time only |
| `POST /api/agent/devices/{id}/heartbeat` | lease.rs | lease, gates every turn start | yes |
| `DELETE /api/agent/devices/{id}` | disconnect.rs | disconnect | no |
| `/api/agent/devices/{id}/agent-token` | agent_token.rs | MCP token | no |
| `/api/agent/devices/{id}/key-envelopes` | browser_approval.rs | remote record keys | no |
| `/api/agent/devices/{id}/{commands, commands/{cid}/ack, events, attachments/presign}` | transport/remote.rs | remote relay | no |
| `/api/agent/relay/conversations/{id}` | share.rs | sharing | no |
| `/api/manage/triggers/me/jobs` | triggers.rs | triggers | no |
| `/api/mcp`, `/api/auth/me/tokens` | mcp.rs, mcp_proxy.rs | agent's issue tools | no |
| `/api/agent/run/open`, `/agent/intents`, `/agent/run/:id/close`, `/agent/runs/:id/approve\|reject` | quickchat.rs | quick chat | no |
| `/api/manage/issues/.../attachments/upload-urls` | chat_attachments.rs | chat files onto issues | no |

Other network calls:
- GitHub releases for app and UI updates (updater.rs:45/49) and for standalone.
- MS vc_redist download (standalone).
- Google and Slack OAuth.
- Local runner probes (`/v1/models`, ollama `/api/tags`).

**Just for chat in the template: none.**

## c) Runner definitions and settings

- **runners.json** (`AppFile::Runners` → `<appdata>/agent/runners.json`, app-wide, not per server):
  - `{schemaVersion, runners: [Runner]}` (runners.rs:456).
  - `Runner` is tagged `kind: "cli" | "http"` (:154).
  - `CliRunner {id, type, name, binary, argsTemplate ({{prompt}}/{{cwd}}/{{model}}), stdinMode, models, cwdRequired, env, nativeSession{initArgs, resumeArgs, sessionIdJsonPath, resultJsonPath}, defaultEffort, defaultMode}` (:201).
  - `HttpRunner {id, type, name, baseUrl, apiKey, models}` (:234).
  - Presets: `CLI_PRESETS` (claude, codex, gemini, antigravity/agy, cursor-agent, aider…) :288; `HTTP_PRESETS` (ollama, lmstudio, … anthropic) :436-448.
  - Secrets go to the keychain vault under `SecretScope::App`, never to the file. Validation: `vet()` :871.
  - Detect and test: probe.rs.
- **settings.json** (`AppFile::Settings`):
  - `session: SessionSettings {idleTimeoutMin, connectMcp (default true), defaultCwd, defaultRunnerId}` (sessions.rs:119).
  - Other modules' keys are flattened alongside: device name, `updates.address` (updater.rs:51), `startup.trayOnly` (shell/mod.rs:44), `windowLogins.keep` (login_vault.rs:47), trigger max concurrent.
- **Per-workspace defaults:** `workspaces.meta_json` (default runner, model, effort, extraPrompt) plus `deployments/<id>/projects.json`.
- **Not in SQLite.** No DB table holds runner settings.
- **Where it is exposed:** runner CRUD is **not** in the app's settings window. It is protocol commands `runners.list|probe|add|update|remove|test|models|ask`, `settings.get|put|pick-default-cwd` and `templates.*` (commands.rs:2195-2420). The server-hosted web app calls them from `web/src/views/LocalAgentSettingsView.vue` and `components/LocalAgentSettings.vue`.
  - The app's own settings window (`desktop/src/App.vue` + commands_settings.rs) covers only: device, autostart, tray, updates, server list, browsers, logs, metrics, and `runners_authenticate` (ACP sign-in).
  - So the template must bring the runner settings UI into its own pages.

## d) Tabs and window management (shell/servers.rs, 4169 lines)

**Tied to the server list:**
- `ServerEntry {url, lastUsedAt, confirmed, label, standalone}` in `servers.json` (:69).
- The picker: `normalize`/`origin_of`/`resolve`/probe with http fallback (:101-300); confirmed-origin gating (:461).
- Standalone entry handling (:348-460, :1566-1623).
- Per-origin runtime ACL grant: `server_capability`/`grant_ipc` (:1154-1210).
- `connect`/`disconnect`/`reopen_held` (:1420-1565).
- `sitk://open` deep-link targets (:1655-1738).
- `SessionEntry.loginRef` + kept logins + `session-held.json` (:554-756).
- Window label semantics `main`/`server-*`/`ext-*` (:49-54; `is_server_window` is what agent_window gates on).
- Identifiers: `TABBING_IDENTIFIER "sitk-server"` :56, `DEFAULT_TITLE` :58.

**Generic, keep (roughly 2.4k of the 4.2k lines):**
- `build_shell_window` (:1890-2075)
- the session save/restore skeleton (:756-1100; `SessionEntry {url, tabbed, active}`)
- loaded/shown/focus tracking
- the macOS NSWindow tab group machinery: join group, settings/logs as tabs (lib.rs:304), tab context menu, duplicate, merge, overview, next/prev, titlebar buttons, key monitor (:1100-1420, :2102-3310)
- title composition (:496-545).

Also generic: placement.rs (two-thirds rule + clamp, `window-geometry.json`), zoom.rs (one app-wide level, `zoom.json`), tab_icon.rs, content_filter.rs (`xn--` host crash guard; only needed if remote pages load).

**Template change:** turn "server" into "page/origin". The dashboard, chat and settings become tabs of bundled pages, plus optional configured remote origins. Drop the picker, confirmed flags, standalone and login refs.

## e) SQLite schema v16 (storage/db.rs)

`deployment_id` leads every primary key, and every table except `window_auto_connect_off` has a foreign key to `deployments`. A template should either keep one synthetic deployment row or restart at v1 with a consolidated schema.

| Table | Class | Why |
|---|---|---|
| `schema_migrations` | KEEP | |
| `commands` | KEEP | dedupe |
| `events` | KEEP | conversation event log |
| `permissions` | KEEP | |
| `attachments` | KEEP | |
| `outbox` | KEEP / OPTIONAL | the delivery queue is relay-only |
| `conversations` | GENERALIZE | issue-specific columns `project_id`, `issue_id`; `kind` 'issue'\|'quick'; `shared` (relay); `account_user_id`; `start_blob` holds `orgId`/`workspaceId` |
| `deployments` | GENERALIZE | `remote_enabled` is relay-only |
| `workspaces` | GENERALIZE | `org_id`, `project_prefix`, unique `(deployment, org, prefix)` |
| `enrollments` | ISSUE / SERVER | `device_id`, `account_user_id`, `org_ids_json` |
| `approved_browsers` | OPTIONAL | external browsers |
| `record_keys`, `record_command_seq` | OPTIONAL | remote relay / sharing |
| `window_auto_connect_off` | OPTIONAL | app-window auto-enroll opt-out |
| `trigger_approvals` | already gone | created v5, dropped v13 |

Per-deployment files outside SQLite:
- `logins` and `mcp-token`: CUT
- `projects.json`: GENERALIZE
- `templates/`: CUT
- `sessions/index.json`, `attachments/`, `quick-logs`: KEEP.

## Identifiers to rename

| Identifier | Location |
|---|---|
| Cargo package `issue-tracker-desktop` and lib `simple_issue_tracker_relay_lib` (the UA comes from the package name) | Cargo.toml |
| productName, identifier `kr.typostudio.issue-tracker`, deep-link scheme `sitk`, updater pubkey | tauri.conf.json (variant `com.example.customer-app` in a customer layer `tauri.<customer>.conf.json`) |
| capability files `standalone.json`, `widget-bridge.json` | capabilities/ |
| keychain service `issue-tracker-desktop` | storage/secrets.rs:27 |
| `sitk://` | lib.rs:45, auth/pairing.rs:76, shell/oauth.rs:43-45 |
| `"sitk-server"` | servers.rs:56 |
| `"relay-tray"` | tray.rs:16 |
| `relay.sqlite3` / `relay.lock` | db.rs:24 / lock.rs:21 |
| update URLs | updater.rs:45/49 |
| MCP `SERVER_NAME "issue-tracker"` and `TOKEN_SCOPES` | mcp.rs:44 / mcp.rs:271 |
| manifest paths | deployments.rs:83/87 |
| `x-relay-session` / `relay.v1` | session.rs:51 / socket.rs:74 (shared with web) |

The `[relay]` log prefix and the Korean UI strings appear throughout the crate.

(The org setting `desktopApp` is only on the server and in the publish script; nothing in the Rust reads it.)
