# 조사: 웹 에이전트 코드·UI 목록 (web/src/agent, 스토어, 컴포넌트, 테스트)

> 2026-11-17 조사. 대상은 이슈트래커 저장소(이 저장소 기준 `../../issue-tracker`)의 `develop` @ `4f4b979e`.
> 본문의 경로·줄 번호는 그 저장소 기준이며, 이후 커밋으로 어긋날 수 있다. 설계서(`../design-ari-base.md`)의 근거 자료다.
> 조사 시점의 가정(Vue 유지 등)은 설계서의 뒤 결정(Astryx, 포크, 외부 브라우저 연결 삭제 등)으로 바뀐 것이 있다 — 설계서가 우선한다.

## Agent web code for the template app: inventory, coupling, server dependencies and tests

**Short answer:**
- **The relay core is already generic.** That is `web/src/agent/relay/` and `web/src/agent/transport/`, about 16k lines including tests. It has no Vue code and no imports of the issue stores.
- **The issue coupling is in the UI layer.** It sits in the stores, `AgentLiveDialog`, `CommandPalette`, `LocalAgentSettings` and `AgentSessionsView`, plus some issue-named fields in the protocol.
- **The app-window path cannot run without a server today.** The page itself makes only two server calls, but the desktop app also needs about five more from the server before it will attach (section 5).

All paths below are relative to the issue-tracker repository root (`../../issue-tracker` from this repository).

---

### 1+2. Inventory and classification

**A. Relay and transport core (`web/src/agent/`)**

| File | Lines | Purpose | Class |
|---|---|---|---|
| relay/appWindow.ts | 191 | IPC attach inside the Tauri app, `appWindowFetch` | KEEP. Free of Vue and of the API client. |
| relay/client.ts | 1061 | `RelayClient`: loopback session, sealed frames, `/v1/*` | KEEP. `ConversationSummary.projectId/issueCode/orgId` at L171-177 are optional fields. |
| relay/protocol.ts | 1431 | Wire types | GENERALIZE (see list below) |
| relay/crypto/* (envelope, identity, identityStore, keys, records, session, wire, index) | about 1260 | Crypto: sign/verify, ECDH, AEAD, IndexedDB identity | KEEP. `keys.ts` imports `RelayError` from `client.ts`. |
| relay/socket.ts 268, poll.ts 292, transportShared.ts 380, tabs.ts 110 | | Event socket, long poll, shared errors, BroadcastChannel tab id | KEEP. `tabs.ts` imports `separateSessionId` from `utils/windowSession`. |
| relay/pairing.ts | 890 | Pairing an external browser (manifest, SAS codes) | KEEP the types and `takeKeyGeneration`. `client.ts` and `agentTargetStore` import them. The rest is optional. |
| relay/remoteClient.ts 1147, remoteAttachments.ts 468 | | Reaching another computer through `/api/agent/relay/*` | CUT, or keep as an optional feature. Not needed in the app window. |
| relay/draft.ts | 113 | Issue-draft handoff (`/agent/draft?issue=`) | CUT |
| relay/deviceDouble.ts 493, remoteDouble.ts 455 | | Test doubles | Move with the tests. They import `../../../../desktop/protocol/fixtures/*.json`, so the fixtures must be vendored. |
| transport/AgentTransport.ts | 1179 | Transport interface and types | GENERALIZE |
| transport/LocalRelayTransport.ts | 2603 | Interface implemented over `RelayClient` | GENERALIZE |
| transport/RemoteRelayTransport.ts | 409 | Remote target | Optional |
| transport/TauriAgentTransport.ts | 407 | Legacy desktop shell over IPC (protocol v0) | CUT. The new app uses appWindow plus the local relay. |
| transport/fakeTransport.ts 463, index.ts 36 | | | KEEP |

Protocol fields to rename or drop in `protocol.ts`:
- `ConversationKind = 'issue'|'quick'` and `orgId/projectId/issueCode` on `conversation.start` (L74-86) and on the snapshot (L939-941).
- `issueCode` on `job.dispatch` (L209).
- `projectPrefix/orgId` on `workspace.register-root` (L320-333).
- `issueCode`/`issueCodes` on the git commands (L377-417).
- `templates.put.projectId` (L567).
- `quick.start-issue-work` (L802, L1330).
- The tool-name comments on `quick.proposal` and `quick.navigate` (L1177, L1191).

This is a Rust and fixtures protocol change too, because the app parses with `deny_unknown_fields`.

Transport interface and implementation coupling:
- `StartSessionArgs.issueCode` and `AgentSession.issueCode` are required fields.
- `ProjectMapping{prefix, orgId, orgName}`.
- `scanIssue*`, `readIssueFileDiff`, `readGitLog(projectPrefix)`.
- `LocalRelayTransport.startSession` sends `kind: args.issueCode ? 'issue' : 'quick'` with `orgId: ''` (L923-935).
- `workspaceFor(issueCode)` takes the prefix from the issue code (L1220-1222), and every git operation goes through it (L1261-1346).

**B. Stores (`web/src/stores/`)**

| File | Lines | Class | Coupling |
|---|---|---|---|
| agentTargetStore.ts | 1171 | KEEP, small edits | Picks the target and owns the app-window state (L289-330, L752-830). No org or issue imports. Lazily imports `@/api/client` for `/agent/devices*` (L310-317, L404-405). Remove the `server` target. |
| agentSessionStore.ts | 1528 | GENERALIZE | Site widget (L543-628, L949-980, `/widget/config` L606). Issue history reports through `agentSessionReport` (L753-762). `useIssueViewStore().bringToFront` (L1444) only handles window stacking. |
| agentAskStore.ts | 2223 | GENERALIZE heavily | The quick-chat brain, with three paths: `askRelay` (L1275, generic), `askLocal` (L1618, server `/agent/run/*` plus MCP) and the server `/agent/ask` (L1002). Keep only `askRelay`. Issue and org coupling: `orgStore.activeOrgId` (L412, L1113, L1290), `issueStore.projects` (L1074), `startIssueWork` (L1906, L1929), issue attachment upload (L2004), `/agent/permissions` (L667), `/agent/usage` (L775). |
| agentJobsStore.ts | 273 | Optional | One-shot jobs. `issueViewStore` at L231. |
| agentNotifyStore.ts | 221 | KEEP | No imports beyond pinia and vue |
| relayPairingStore.ts 359, relayShareStore.ts 147 | | Optional | Browser pairing and server sharing |
| sourceDiffStore.ts | 170 | GENERALIZE | Diff keyed by `issueCode` |
| triggerJobStore.ts | 603 | CUT | `/manage/triggers/*` and `issueStore` |

**C. Components and views**

| File | Lines | Class | Notes |
|---|---|---|---|
| components/AgentLiveDialog.vue | 2849 | GENERALIZE | The main chat window, mounted by `AgentActivityPanel` (L117-127) and in palette mode by `CommandPalette` (L7). See issue coupling below. |
| components/AgentPermissionBox.vue 521, utils/agentPermission.ts 117 | | KEEP | Permission and approval prompts. Diff is shown as `<pre>` (L129). |
| components/AgentTargetStatusChip.vue 127, AgentTargetPicker.vue 105 | | KEEP | |
| components/AgentToasts.vue 47, AgentToastCard.vue 126 | | KEEP | |
| components/AgentChatDialog.vue | 1184 | Optional / GENERALIZE | One-shot job chat. Issue-code header, `issueStore` imports. |
| components/AgentActivityPanel.vue | 610 | GENERALIZE | Sidebar list plus the dialog host. Trigger, issue-progress and org-scope code to strip. |
| components/CommandPalette.vue | 2809 | GENERALIZE (rewrite) | Mixes issue search/commands and quick chat. Quick chat = `AgentLiveDialog palette` + slash commands + folder picker + `AgentPermissionBox` (L583). |
| utils/quickChatSlash.ts | 110 | GENERALIZE | `resolveIssueCode`, `CODE_RE` |
| components/LocalAgentSettings.vue | 2579 | GENERALIZE | Runner and agent settings. Sections listed below. |
| views/LocalAgentSettingsView.vue | 18 | KEEP | Wrapper |
| components/RelayConnectDialog.vue 212, RelayDeviceList.vue 190 | | Optional | Browser pairing |
| views/AgentSessionsView.vue | 1314 | GENERALIZE (rewrite) | Session list plus the IST-115 board. 66 issue references: lanes, git stages, deploy rule, next steps, trigger rows, `issueStore`, `orgScope`. |
| components/SourceDiffModal.vue 301, DiffLines.vue 127 | | GENERALIZE / KEEP | `DiffLines` only needs highlight.js |
| composables/useAgentAttachments.ts | 239 | KEEP | Attachments in chat. Uses `agentSupports` and `localAgent`. |
| utils/localAgent.ts | 405 | GENERALIZE | Transport wrappers. Uses `deployRule`, which needs `issueStore`. |
| utils/agentErrorMessage.ts 53, agentSeen.ts 59, agentRunTone.ts 25, agentNavigate.ts 58, agentFilters.ts 78, agentPrompt.ts 51 | | KEEP / GENERALIZE | `agentNavigate`/`agentFilters` map `quick.navigate` to tracker routes |
| utils/agentProposal.ts | 213 | GENERALIZE | `issueStore` |
| composables/useAgentCompletionWatch.ts | 154 | GENERALIZE | Uses `useIssueOrgScope` |
| composables/useAgentSetupCheck.ts | 74 | GENERALIZE | `orgStore`, router |

`AgentLiveDialog.vue` issue coupling, by line range:
- Issue-code header and open-issue button: L13-96.
- Side issue panel with `IssueDetailContent` and comments: L556-660 and L1016-1240. Includes `GET /issues/:code` (L980, L1048, L1168) and `POST /manage/issues/.../comments` (L1233).
- Upload limit read from `issueStore.projects[].maxFileSizeMb`: L884-890.
- `linkBareIssueCodes`: L1003, L1013.
- Plugin side panel: L88-96, L636-652.
- `sourceDiff.open(issueCode)`: L82.

`LocalAgentSettings.vue` sections:
- KEEP: app-window card (L8-27), relay card (L29-140), runners (L144), session defaults and MCP (L340), templates (L408), detected runners (L504).
- GENERALIZE: project mappings (L230-339). These use `issueStore.projects`/`orgStore` (L864-1037, L1552-1596) and `gitGraphStore`.
- CUT: deploy rule (L429-485), next-step templates (L486-503).
- `get` is imported (L699) but apparently unused.

CUT outright:
- AgentActions.vue 784
- IssueAgentActions.vue 135
- ActivityAgentRefs.vue 59
- AgentRunPanel.vue 233 and AgentRunRow.vue 196 (server runs)
- PersonalTriggerPanel.vue 1435 and TriggerSettingsView.vue 2625
- useTriggerJobWatch.ts 276 and useTriggerPoke.ts 52
- AgentDraftView.vue 121
- AgentSettingsView.vue 291 (server usage plus PATs `/auth/me/tokens`)
- DeviceAuthView.vue 418 (OAuth device flow)
- useAgentBriefing.ts 81 (`/agent/intents`)
- agentLocalLoop.ts 442 (`/agent/run`, `/agent/intents`)
- agentIssueWork.ts 218
- agentSessionReport.ts 90
- issueDraftAgent.ts 159 and useIssueDraftAgent.ts 249
- agentBoard.ts 78, useAgentBoard.ts 56, agentNextStep.ts 55, deployRule.ts
- ProgressChips.vue 139
- AttachmentPicker.vue 351 and FileAttachments.vue 265 (issue attachments)
- plugins-host/agentBrief.ts and startPluginSession.ts
- ProjectTabBar.vue 93 (issue project tabs, not app tabs)
- FloatingAgentButton.vue 223 (nothing renders it; looks dead)

**D. Window management (web side)**
- In-page floating windows to KEEP: `utils/dialogWindows.ts` 238, `composables/useDialogWindow.ts` 109, `useResizableDialog.ts` 210, `utils/modalStack.ts`, `utils/edgeResize.ts` 175, `directives/dragHandle.ts` 144, `components/WindowArrangeBar.vue` 280.
- `issueViewStore.bringToFront` (149 lines, used at agentSessionStore L1444 and agentJobsStore L231) is only a front-layer counter. Extract it into a small `windowFrontStore`.
- The native tabs live in `desktop/`. The web only calls these Tauri commands: `toggle_tab_overview`, `set_window_title`, `open_external_window`, `save_auth_token`/`clear_auth_token`/`resolve_window_login` (`utils/tauri.ts` 113, `api/client.ts` L40-80, `App.vue` L377, L516, L755).
- `utils/windowSession.ts` (194) keeps the token per window.

### 3. Dependency graph and the minimal shared set

```
AgentLiveDialog / CommandPalette(quick chat) / LocalAgentSettings / SessionsView
  -> agentSessionStore, agentAskStore, agentTargetStore, agentNotifyStore
     -> agent/transport (getAgentTransport -> agentTargetStore.transport())
        -> LocalRelayTransport -> relay/client -> crypto/*, socket, poll, protocol
     -> agentTargetStore -> relay/appWindow (+ utils/tauri invoke), pairing types, tabs
  -> shared UI: BaseModal(92) [useModalDismiss 122, uiIcons], LoadingInline(24),
     ComboSelect(375) [singleOpenMenu], ImageLightbox(491) [modalStack, isStandalone],
     useDialogWindow stack, directives v-drag-handle / v-file-drop(82) / v-tip(91),
     codeCopy(57), jiraMarkup(407: sanitizeHtml/renderMarkup via marked+DOMPurify;
     linkBareIssueCodes is issue-only), useCollapsibleSections(36), dialogStore(96)+GlobalDialog(149)
  -> i18n (vue-i18n; locales en/ko 4418 lines each)
  -> api/client.ts (214): only for enroll/finalize/devices.
```

i18n: carry `agent.*` (711 keys) minus `devStatus`, `deployRule`, `next`, `board`, `gitGraph`, `widget`, `draft`. Also `agentAsk.*` (133 keys) and `common.*`. `appWindow.ts` reasons map to `agent.appWindow.reason.*`.

`api/client.ts` coupling:
- Sends `X-Org-Id` from `getActiveOrgId()`.
- Redirects to `/login` on 401.
- Handles standalone login renewal and `X-New-Token`.

Theme and icons:
- Theme tokens live in `public/themes/*.css` (cobalt, midnight, …) and `public/manifest.json`.
- `src/assets/main.scss` (2448 lines) holds the shared classes `.btn`, `.card`, `.pill`, `.modal-overlay`, `.win-box`, `.win-expanded`, `.dp-header`, `.cmt-composer`.
- `themeStore.ts` saves to the user profile with `PATCH` through the API client: GENERALIZE.
- `uiIcons.ts` (189) plus `plugins/iconPlugin.ts` (57) supply `actionIcon`/`navIcon`. Prune the issue icon sets.
- UnoCSS: `uno.config.ts`.

Estimated shared extract: about 2.5-3k lines of utilities and components, plus about 40 shared SCSS classes.

### 4. Server endpoints and where settings live

**What each part of the web calls:**
- **App window (page side):** `POST /api/agent/devices/enroll`, then `POST /api/agent/devices/pairings/:id/finalize`. Only on `needs_enrollment` (`agentTargetStore` L310-317).
- **Device list:** `GET /api/agent/devices`. Optional, used for names (L404-405).
- **Browser pairing:**
  - `relayPairingStore` L113-137: `/agent/manifest`, `/agent/devices/enroll`, `/pairings/:id/proposals`, `/pairings/:id/finalize`, `/agent/devices/:id`.
  - `RelayDeviceList` L137: DELETE.
- **Remote relay (`remoteClient.ts`):** `/agent/relay/conversations/:id/{events,commands,commands/:cid,attachments/presign}`, `DELETE /agent/relay/conversations/:id`, `/agent/relay/usage`.
- **Server-model and local loop (CUT):** `/agent/ask`, `/agent/run/open`, `/agent/run/:id/close`, `/agent/runs/:id/{approve,reject}`, `/agent/permissions`, `/agent/usage`, `/agent/intents`.
- **Issue and other domain calls:** `/issues/:code`, `/manage/issues/...`, `/widget/config`, `/manage/triggers/*`, `/auth/me/tokens`.

**Where settings are stored:**
- **Runner and agent settings are stored in the app, not on the server.** That covers `runners.*`, `settings.get/put` (idle timeout, `connectMcp`, default cwd and runner), `templates.*` and the workspace/folder registry (`workspace.*`, `pick-folder`, `register-root`).
- **Browser `localStorage`:** selected target, next-step templates (`agentNextStep.ts` L41), deploy rules (`deployRule.ts` L42), `seenAt` (`agentSeen.ts`), the via-server acknowledgement and dialog placement.
- **Server:** only the device registry, key envelopes, PATs and the MCP/agent token.

### 5. appWindow.ts: detection and key negotiation

**Detection:**
1. `utils/tauri.ts` L20-27 checks for `window.__TAURI_INTERNALS__` or `__TAURI__.core.invoke`.
2. `agentTargetStore` starts `appWindow` as `'pending'` (L298), then calls `probeAppWindow` (`invoke('agent_window_status')`, appWindow.ts L86-94).
3. A rejected call or `null` means the old shell, so `'no'`. Any status answer means `'yes'`; `unavailable` comes with a reason code (L40-58).

**Keys:**
1. `createEphemeralIdentity()` (`identityStore.ts` L253) makes a P-256 signing key and an ECDH record key. It is never stored.
2. If the status is `needs_enrollment`: the page calls `enroll` with its JWT, then `invoke('agent_window_enroll')`, then `finalize` (appWindow.ts L123-143).
3. `invoke('agent_window_attach', {browserKeyId, publicSignJwk})` returns `PairedDevice{deploymentId=origin, deviceId, loopbackPort, devicePublicJwk, browserKeyId, pairingId}`.
4. `RelayClient` then runs the normal `/v1/connections/challenge` and `/open` handshake. It uses fresh ECDH keys and checks the device signature against `devicePublicJwk`.
5. All HTTP goes over `appWindowFetch`, i.e. `invoke('agent_loopback_frame')` (L168-190). There is no WebSocket (`agentTargetStore` L366-371).

**What the app requires before attaching** (`desktop/src-tauri/src/shell/agent_window.rs` L124-145, L441-500, L527-540):
- **O1:** a "server window" opened from the app's server picker.
- **O4:** an https origin, or http on localhost/127.0.0.1.
- **O3:** the origin is confirmed in the app's server list.
- **O5:** `GET {origin}/api/agent/manifest` returns `relay.enabled`, a `deploymentOrigin` equal to the origin, and protocol versions.
- **O6:** the window token, saved with `save_auth_token` from `api/client.ts` L40, is checked with `GET {origin}/api/auth/me`, which must return `data.user.userId`.
- An enrollment row for (origin, account). The first enrollment needs these server routes: `/api/agent/devices/enroll` and `finalize` (from the page), plus `/pairings/:id/proposals`, `/result` and `/confirm` (from the app). After that the app's lease uses heartbeat, key-envelopes and agent-token; `/api/mcp` is used too.

**Verdict:** a page bundled into the app (`tauri://` or the asset protocol) fails O1/O4 today. A minimal local server on `http://127.0.0.1:PORT` passes O4, but it still has to implement manifest, `auth/me` and the device enroll/pairing routes. Alternatively, the desktop side would need a new trust mode for a bundled or local page that skips O3/O5/O6 and enrollment. That is a change in `desktop/`, not in the web.

### 6. Tests (`yarn test:relay` = `vitest run`, include globs in `web/vitest.config.ts`)

**Move as-is (no issue imports):**
- All of `src/agent/relay/**/*.test.ts` (about 4.1k lines) except `draft.test.ts`.
- `transport/LocalRelayTransport.test.ts` (2512) and `transport/__tests__/remote-equivalence.test.ts` (1113).
- Stores: `relay-app-state`, `relay-app-window`, `relay-forgotten-drop`, `relay-lost-conversation`, `relay-metrics`, `relay-older-history`, `relay-pairing-select`, `relay-palette-steps`, `relay-quick-runner-switch`, `relay-remote-target`, `relay-send-failure`, `relay-send-rollback`, `relay-session-live-attach`, `relay-tool-detail`, `relay-tool-rows`, `relay-agent-notify-issue-dedupe`.
- Utils and directives: `relay-error-message`, `quickChatSlash`, `modalStack`, `codeCopy`, `dragHandleFit`, `edgeResize`.
- Components: `relay-attachments`, `relay-dialog-resize`, `relay-dialog-window-composable`, `relay-drag-handle`, `relay-metrics-chip`, `relay-path-switch`, `relay-remote-permissions`, `relay-live-dialog`, `relay-palette-mount`.

**Move after the components are generalized** (they mount `LocalAgentSettings`, which pulls in `issueStore`/`orgStore`): `relay-app-window-devices`, `browser-card`, `default-cwd`, `detected-runners`, `forgotten-connect`, `install-guide`, `mcp-status`, `model-picker`, `native-gates`, `probe-error`, `slow-target`, `mapping-model`, `connect-dialog-connected`, `relay-multitab`, `relay-quick-chat`, `relay-palette-work-session`, `relay-dialog-windows`.

**Cut:**
- Components: `relay-agent-actions-open-existing`, `relay-issue-draft-button`, `relay-issue-work`, `relay-progress-chips-status`, `relay-trigger-jobs`, `relay-deploy-rule-settings`, `relay-settings-nav` (`SidebarSettingsPanel`).
- Stores: `relay-trigger-job-toasts`, `relay-trigger-poke`.
- Views: all of `views/__tests__/relay-*`.
- Utils: `relay-deploy-rule`, `relay-issue-brief`, `relay-issue-draft`, `agentBoard`, `agentNextStep`, `agentSessionReport`, `draft.test.ts`.

**Fixtures:** `deviceDouble.ts`, `remoteDouble.ts` and the crypto vector tests read `desktop/protocol/fixtures/`, so those fixtures must travel with them.

### 7. Design docs

- **`docs/design-agent-session-list-layout.md`** (only a draft): a single sessions list grouped by status — 응답 필요 (needs response), 실행 중 (running), 대기 (waiting), 종료됨 (ended, collapsed) — plus an "other server/org" group.
  - Each row has two fixed lines: a status dot, the title, the time and one primary action button, then grey meta text.
  - Clicking a row opens the session. Other actions go in a ⋯ menu.
  - The toolbar has a target picker and a folder dropdown, and the help text moves into one ⓘ tooltip.
  - It is generic except for the issue code, issue status and branch stage in the meta line.
- **`docs/design-agent-orchestration.md`** (IST-115): one card per session, sorted into lanes.
  - Lanes: needs response, needs review (`seenAt`), running, merged but not released (미배포), released (배포됨, via `workspace.git-stages`), waiting.
  - Six count tiles filter the list.
  - Per-lane "next step" buttons send templated prompts, with bulk send except for deploy.
  - A planned "conductor" LLM chat would use tools `list_board`, `send_to_session` and `get_session_tail`.
  - For the template, only the generic lanes carry over (needs response, needs review, running) and the tile pattern could be the example dashboard. The deploy and git-stage lanes are issue/git specific.
