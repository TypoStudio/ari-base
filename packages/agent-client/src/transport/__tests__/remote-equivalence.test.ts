// 계약 동등성, browser side — every `AgentTransport` method, down both roads (RLY-4-9).
//
// The Rust half of this ticket (`desktop/src-tauri/tests/remote_equivalence.rs`) proves the *app*
// answers a command the same way whether it arrived over the loopback or through the server relay.
// This is the other end of the same claim: that the **browser** asks the same question and reads the
// same answer, whichever transport the target store handed it.
//
// `RemoteRelayTransport extends LocalRelayTransport`, so most of that is true by construction — and
// that is exactly why it has to be asserted rather than assumed. The subclass overrides a handful of
// methods, and an override is where a silent divergence would live: a method that resolved to `[]`
// instead of throwing, a capability table quietly rewritten, an upload that reported success without
// uploading. Design §3's rule is the one being protected — 조용히 실패시키지 않는다.
//
// **How the two are made comparable.** One scripted app (`APP_RESULT` below) answers both doubles,
// so the only difference between the roads is the road:
//
//   - `DeviceDouble` is the loopback app: a real handshake, real AEAD, and a stub that opens each
//     command frame and answers `command.completed` with the scripted result;
//   - `RemoteDouble` is the server plus the app behind it: the real record crypto, the fixture's own
//     key envelope, and the same scripted result sealed onto the event stream and the ack.
//
// Three outcomes are allowed for a method, and every method is assigned one:
//
//   1. **equal** — the two roads return the same value. Most of the surface.
//   2. **native** — the remote throws `AgentFeatureUnsupportedError` with the documented feature, and
//      the reason is that the thing is on *this* computer or needs a window on *that* one.
//   3. **delta** — the two roads answer differently for a reason design §7 requires, and the test
//      says what the difference is rather than hiding it behind a looser assertion.
//
// A method with no row here is a method this file does not check, so the last test asserts the table
// covers the interface: adding a method to `AgentTransport` without deciding its road fails.

import { beforeEach, describe, expect, it, vi } from 'vitest'

import capabilityFixture from '../../../../../protocol/fixtures/capabilities/capabilities.json'
import snapshotFixture from '../../../../../protocol/fixtures/conversation.snapshot.json'

import { RelayClient } from '@/agent/relay/client'
import { DeviceDouble } from '@/agent/relay/deviceDouble'
import { RemoteDouble, FIXTURE_CONVERSATION, FIXTURE_DEPLOYMENT } from '@/agent/relay/remoteDouble'
import { RemoteRelayClient } from '@/agent/relay/remoteClient'
import { CONTROL_CONVERSATION_ID } from '@/agent/relay/protocol'
import type { CommandFrame, InnerCommand, InnerEvent } from '@/agent/relay/protocol'
import { AgentFeatureUnsupportedError, clearPathScopes } from '@/agent/relay/transportShared'
import { LocalRelayTransport } from '../LocalRelayTransport'
import { RemoteRelayTransport } from '../RemoteRelayTransport'
import type { AgentTransport, Runner, SessionSettings } from '../AgentTransport'

// ---------------------------------------------------------------------------
// The scripted app
// ---------------------------------------------------------------------------

const WORKSPACE_ID = 'wks_Dv9-WBNZPiULBKiZyhDXkQ'
const ISSUE_CODE = 'DEV-1284'
const JOB_ID = 'job_mintedByTheApp____'
const ATTACHMENT_ID = 'att_oLu9IDck7nxUjxSfg4LWRQ'

/**
 * The snapshot both roads read, straight from the contract fixture — renamed onto the conversation
 * the **relayed** double holds a record key for.
 *
 * `desktop/protocol/fixtures/records/key-envelope.json` wraps its key for `conv_1`, and a record whose
 * header names one conversation while the event inside names another is refused by design (README §5
 * — the AAD is rebuilt from the header, never read out of the plaintext). So the one conversation id
 * is used everywhere here rather than the snapshot fixture's own.
 */
const SNAPSHOT = {
  ...(snapshotFixture.inner as unknown as Record<string, unknown>),
  conversationId: FIXTURE_CONVERSATION,
} as unknown as InnerEvent & { type: 'conversation.snapshot'; seq: number }

/**
 * What the app answers, per command type. One table, read by both doubles.
 *
 * The values are the masked shapes the app really produces — no `binaryPath`, no absolute path, a
 * repository named by its handle — because a shape invented here would let a transport that mangled
 * one pass. Anything not listed answers `{}`, which is what the app answers for a command whose
 * result is "it is done".
 */
const APP_RESULT: Record<string, unknown> = {
  'capabilities.get': {
    protocolVersions: [1],
    appVersion: '0.0.0-test',
    features: capabilityFixture.features,
  },
  'runners.probe': {
    candidates: [
      { kind: 'cli', type: 'claude', name: 'Claude Code', version: '2.1.269', available: true },
    ],
  },
  'runners.list': {
    runners: [
      {
        runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
        kind: 'cli',
        type: 'claude',
        name: 'Claude Code',
        models: ['claude-opus-5'],
        hasApiKey: false,
        envCount: 0,
        protocol: 'stream-json',
      },
    ],
    sessionRunners: [{ runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ', protocol: 'stream-json' }],
  },
  'runners.add': {
    runnerId: 'rnr_added______________',
    kind: 'cli',
    type: 'claude',
    name: 'Claude Code',
    models: ['claude-opus-5'],
    hasApiKey: false,
  },
  'runners.update': {
    runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
    kind: 'cli',
    type: 'claude',
    name: 'Claude Code (edited)',
    models: ['claude-opus-5'],
    hasApiKey: false,
  },
  'runners.test': { ok: true, message: '러너가 응답했습니다' },
  'workspace.list': {
    workspaces: [
      {
        workspaceId: WORKSPACE_ID,
        projectPrefix: 'DEV',
        orgId: 'org_9f3c21',
        hasRoot: true,
        defaultRunnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
        defaultModel: 'claude-opus-5',
      },
    ],
  },
  'workspace.set-defaults': {
    workspaceId: WORKSPACE_ID,
    projectPrefix: 'DEV',
    orgId: 'org_9f3c21',
    hasRoot: true,
    defaultRunnerId: 'rnr_other______________',
    defaultModel: 'claude-sonnet-5',
  },
  'settings.get': {
    session: { idleTimeoutMin: 30, connectMcp: true, defaultRunnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ' },
    mcp: { configured: true },
  },
  'settings.put': {
    session: { idleTimeoutMin: 45, connectMcp: false, defaultRunnerId: '' },
    mcp: { configured: true },
  },
  'templates.get': { body: '# 템플릿 본문' },
  'templates.list': { templates: [{ templateId: 'issue-work', scope: 'user' }] },
  'workspace.cli-sessions': {
    sessions: [{ sessionId: 'cli_1', title: '로그인 만료', modifiedAt: '2026-09-12T00:00:00.000Z' }],
  },
  'job.list': {
    jobs: [
      {
        id: JOB_ID,
        issueCode: ISSUE_CODE,
        mode: 'oneshot',
        runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
        model: 'claude-opus-5',
        status: 'running',
        createdAt: 1789000004000,
        server: FIXTURE_DEPLOYMENT,
        workspaceId: WORKSPACE_ID,
      },
    ],
  },
  'job.get': {
    id: JOB_ID,
    issueCode: ISSUE_CODE,
    mode: 'oneshot',
    runnerId: 'rnr_8_YKxGubwT9Py97i4qTakQ',
    model: 'claude-opus-5',
    status: 'done',
    createdAt: 1789000004000,
    server: FIXTURE_DEPLOYMENT,
    workspaceId: WORKSPACE_ID,
  },
  'job.log': { text: 'yarn build\n' },
  // The app mints the job id and answers with it; the browser's proposed `job_` is only the
  // idempotency handle (RLY-3-11's note on `job.dispatch`). Both roads must adopt the app's.
  'job.dispatch': { jobId: JOB_ID },
  'trigger.list': { running: [], skipped: [], workerActive: true },
  'trigger.poll-now': { accepted: true },
  'metrics.get': {
    commandToFirstEventP50Ms: 12,
    commandToFirstEventP95Ms: 40,
    commandToFirstEventSamples: 7,
    pollRequestsTotal: 31,
    pollRequestsPerMinute: 4,
    pollWaitTotalMs: 650000,
    outboxPendingBytes: 0,
    outboxPendingItems: 0,
    acksPending: 0,
    reconnectAttempts: 1,
    reconnectSuccesses: 1,
    leaseRenewOk: 3,
    leaseRenewFail: 0,
    commandsRelayedTotal: 9,
    eventsUploadedTotal: 2,
  },
  'workspace.git-status': { repos: [{ name: 'api', branches: [], extraWorktrees: [] }] },
  'workspace.git-stages': { stages: [{ code: ISSUE_CODE, stage: 'working', repos: [] }] },
  'workspace.git-changes': {
    repos: [
      {
        name: 'api',
        path: 'api',
        branches: [
          {
            branch: `feature/${ISSUE_CODE}`,
            base: 'develop',
            worktree: 'api',
            files: [{ path: 'src/a.js', status: 'M', additions: 1, deletions: 0, uncommitted: true }],
            commits: [],
            emptyReason: null,
          },
        ],
      },
    ],
  },
  'workspace.git-file-diff': { diff: '--- a/src/a.js\n+++ b/src/a.js\n', truncated: false },
  'workspace.git-commit-files': {
    files: [{ path: 'src/a.js', status: 'M', additions: 1, deletions: 0, uncommitted: false }],
  },
  'workspace.git-log': {
    name: 'api',
    commits: [
      {
        sha: 'abc1234',
        parents: [],
        author: 'dev',
        date: '2026-10-01T00:00:00+09:00',
        subject: 'init',
        refs: [{ name: 'develop', kind: 'branch' }],
      },
    ],
    worktrees: [{ path: 'api', branch: 'develop', head: 'abc1234', current: true, dirty: false }],
    hasMore: false,
  },
  'workspace.run-task': {
    exitCode: 0,
    stdout: 'ok\n',
    stderr: '',
    truncated: false,
    durationMs: 12,
    timedOut: false,
  },
  'workspace.propose-file-change': {
    path: 'src/a.js',
    diff: '@@\n+one line\n',
    addedLines: 1,
    removedLines: 0,
    isNew: false,
  },
  'workspace.create-branch': { branch: `feature/${ISSUE_CODE}`, base: 'develop', created: true },
  'attachment.list': {
    attachments: [{ attachmentId: ATTACHMENT_ID, filename: 'shot.png', byteLength: 12, mime: 'image/png' }],
  },
  'attachment.preview': { mime: 'text/plain', text: '첫 줄' },
  'conversation.share': {
    enabled: true,
    serverDeleteRequested: false,
    backupRetentionDays: null,
    queued: 3,
  },
  'draft.take': {
    issueCode: ISSUE_CODE,
    text: '이 문단을 정리해줘',
    sourceOrigin: 'https://docs.example.test',
    createdAtMs: 1789000004000,
  },
}

function appResult(inner: { type: string }): unknown {
  return APP_RESULT[inner.type] ?? {}
}

/** The `command.completed` the app answers with, on either road. */
function completed(inner: Record<string, unknown>): InnerEvent {
  return {
    type: 'command.completed',
    conversationId: inner['conversationId'],
    generation: inner['generation'] ?? 0,
    seq: 0,
    emittedAtMs: 1789000130400,
    commandId: inner['commandId'],
    clientRequestId: inner['clientRequestId'],
    outcome: 'ok',
    revision: 0,
    result: appResult(inner as { type: string }),
  } as unknown as InnerEvent
}

// ---------------------------------------------------------------------------
// The two transports
// ---------------------------------------------------------------------------

/** A `localStorage` — `remoteClient` keeps its per-generation command counter there (RLY-4-4b). */
function installStorage(): void {
  const map = new Map<string, string>()
  vi.stubGlobal('localStorage', {
    get length() {
      return map.size
    },
    key: (i: number) => [...map.keys()][i] ?? null,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => void map.set(k, String(v)),
    removeItem: (k: string) => void map.delete(k),
    clear: () => map.clear(),
  } as unknown as Storage)
}

/** Every command the loopback double opened, for the "same question" half of the comparison. */
interface Loopback {
  transport: LocalRelayTransport
  sent: Record<string, unknown>[]
}

async function loopbackTransport(): Promise<Loopback> {
  const device = await DeviceDouble.create()
  const sent: Record<string, unknown>[] = []

  // One stub for every command road the transport uses — `/commands`, the raised-cap
  // `/attachments` upload and `/permissions/:id/respond` — because on the relayed side all three
  // are the one queue, and a comparison that used different handlers would be comparing handlers.
  device.stub('POST /v1/conversations/', async (request) => {
    const inner = (await device.openCommand(request.body as CommandFrame)) as unknown as Record<
      string,
      unknown
    >
    sent.push(inner)
    return {
      body: await device.sealEvent(inner['conversationId'] as string, completed(inner)),
    }
  })
  // `GET /v1/conversations/:id` (the snapshot) and `…/events` (the poll). The double answers the
  // second on its own, but a stub matched by prefix takes both, so both are served here.
  device.stub('GET /v1/conversations/', async (request) => {
    const id = decodeURIComponent(request.path.split('/')[3] ?? CONTROL_CONVERSATION_ID)
    if (request.path.endsWith('/events')) {
      return { body: await device.sealEventPage(id, [], SNAPSHOT.seq, 1) }
    }
    if (request.path.endsWith('/history')) {
      return { body: await device.seal(id, { turns: [], before: null }) }
    }
    return { body: await device.sealSnapshot(id, { ...SNAPSHOT, conversationId: id }, SNAPSHOT.seq) }
  })

  return { transport: new LocalRelayTransport(new RelayClient(device.pairing, device.clientDeps())), sent }
}

interface Relayed {
  transport: RemoteRelayTransport
  double: RemoteDouble
  /** Every command the app opened on the relayed road. */
  sent: () => Record<string, unknown>[]
}

async function relayedTransport(): Promise<Relayed> {
  const double = await RemoteDouble.create({
    answer: (inner: InnerCommand) => completed(inner as unknown as Record<string, unknown>),
  })
  // The same snapshot the loopback stub answers, put on the stream where the relayed road reads it
  // from (design §7: a remote browser sees a conversation because it was shared, and the share
  // uploads the snapshot first).
  await double.emit(SNAPSHOT, undefined, 'snapshot')

  // RLY-4-6's object store, in memory. `RemoteDouble` serves the four §6.1 routes and not the
  // presign beside them, and a fetch that 404s would make `stageDroppedFile` look like a transport
  // difference when it is the harness that is missing a route. Kept in this file rather than added
  // to the shared double, which `remoteAttachments.test.ts` owns.
  const objects = new Map<string, Uint8Array>()
  const deps = double.clientDeps()
  const postJson = deps.postJson
  const wrapped = {
    ...deps,
    postJson: <T,>(path: string, body: unknown): Promise<T> => {
      if (path.endsWith('/attachments/presign')) {
        const request = body as { attachmentId: string }
        return Promise.resolve({ url: `https://objects.test/${request.attachmentId}` } as T)
      }
      return postJson<T>(path, body)
    },
  }
  vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
    const key = String(url)
    if ((init?.method ?? 'GET') === 'PUT') {
      objects.set(key, new Uint8Array(init?.body as ArrayBuffer))
      return { ok: true, status: 200 } as Response
    }
    const found = objects.get(key)
    if (!found) return { ok: false, status: 404 } as Response
    return {
      ok: true,
      status: 200,
      arrayBuffer: async () => found.buffer.slice(found.byteOffset, found.byteOffset + found.byteLength),
    } as unknown as Response
  })

  const transport = new RemoteRelayTransport(new RemoteRelayClient(double.target, wrapped))
  return {
    transport,
    double,
    sent: () => double.opened.map((o) => o.inner as unknown as Record<string, unknown>),
  }
}

// ---------------------------------------------------------------------------
// Comparing two answers
// ---------------------------------------------------------------------------

/** Wall-clock fields a transport fills in when the app carried none. */
const VOLATILE = new Set(['createdAt', 'lastActivityAt'])

function stable(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stable)
  if (value && typeof value === 'object') {
    const out: Record<string, unknown> = {}
    for (const [key, child] of Object.entries(value as Record<string, unknown>)) {
      out[key] = VOLATILE.has(key) ? '<volatile>' : stable(child)
    }
    return out
  }
  return value
}

/** What a road answered: a value, or the error it threw. */
type Answer = { ok: true; value: unknown } | { ok: false; error: unknown }

/** A one-line rendering of either outcome, for a failure message that says what actually happened. */
function describe_(answer: Answer): string {
  return answer.ok
    ? `ok ${JSON.stringify(answer.value)?.slice(0, 300)}`
    : `threw ${(answer.error as Error)?.name}: ${(answer.error as Error)?.message}`
}

async function attempt(run: () => Promise<unknown>): Promise<Answer> {
  try {
    return { ok: true, value: await run() }
  } catch (error) {
    return { ok: false, error }
  }
}

/** One row of the table: a method, how to call it, and which road it is expected to take. */
interface Row {
  /** The `AgentTransport` (or `QuickChatTransport`, or relay-only) member this row drives. */
  method: string
  call: (transport: AgentTransport) => Promise<unknown>
  /**
   * `equal` — both roads answer the same value.
   * `{ native }` — the remote throws `AgentFeatureUnsupportedError` for that feature.
   * `{ delta }` — the roads differ, for the documented reason in the string.
   * `{ commandOnly }` — the return value cannot be compared in a double (the browser mints a fresh
   *   conversation id and the relayed double holds a key for one conversation), so what is compared
   *   is the **inner command that went out**: same type, same fields, same conversation scope.
   */
  road: 'equal' | { native: string } | { delta: string } | { commandOnly: string }
}

const RUNNER: Runner = {
  kind: 'cli',
  id: 'rnr_8_YKxGubwT9Py97i4qTakQ',
  type: 'claude',
  name: 'Claude Code',
  binary: '',
  argsTemplate: [],
  stdinMode: 'stdin',
  models: ['claude-opus-5'],
  cwdRequired: true,
} as unknown as Runner

const SETTINGS: SessionSettings = {
  idleTimeoutMin: 45,
  connectMcp: false,
  defaultRunnerId: '',
} as unknown as SessionSettings

/**
 * Every member of the contract, and the road it takes.
 *
 * Ordered as `AgentTransport` declares them, so a reader can put the two files side by side. The
 * conversation-scoped calls all name the fixture's conversation, because that is the one the relayed
 * double holds a record key and a shared stream for — a remote browser can only address a
 * conversation somebody shared, which is design §7 rather than a limit of the harness.
 */
const TABLE: Row[] = [
  { method: 'capabilities', road: 'equal', call: (t) => t.capabilities() },

  { method: 'probeRunners', road: 'equal', call: (t) => t.probeRunners() },
  { method: 'listRunners', road: 'equal', call: (t) => t.listRunners() },
  { method: 'addRunner', road: 'equal', call: (t) => t.addRunner(RUNNER) },
  { method: 'updateRunner', road: 'equal', call: (t) => t.updateRunner(RUNNER.id, RUNNER) },
  { method: 'removeRunner', road: 'equal', call: (t) => t.removeRunner(RUNNER.id) },
  { method: 'testRunner', road: 'equal', call: (t) => t.testRunner(RUNNER.id) },
  // RLY-5-74. The runner is asked on the computer it lives on either way, so the two roads
  // differ only in how the question gets there — which is what `equal` means here.
  { method: 'listRunnerModels', road: 'equal', call: (t) => t.listRunnerModels(RUNNER.id) },
  {
    method: 'askRunner',
    // RLY-5-106. A control command's result has no way back over the relay yet, so the remote
    // refuses up front rather than sending a question whose answer would never arrive.
    road: { native: 'runnerAsk' },
    call: (t) => t.askRunner({ runnerId: RUNNER.id, prompt: '제목을 다듬어 주세요' }),
  },
  { method: 'listSessionRunners', road: 'equal', call: (t) => t.listSessionRunners() },
  { method: 'listProjectMappings', road: 'equal', call: (t) => t.listProjectMappings() },
  {
    method: 'setProjectMapping',
    road: 'equal',
    call: (t) => t.setProjectMapping({ prefix: 'DEV', defaultModel: 'claude-sonnet-5' } as never),
  },
  { method: 'removeProjectMapping', road: 'equal', call: (t) => t.removeProjectMapping('DEV') },
  {
    method: 'pickFolder',
    // The base class already refuses: a folder is granted by the dialog on the machine that owns
    // the folders, and that is true of the loopback target too (design §8). So both roads throw the
    // same typed refusal — the remote override is belt and braces, not a difference.
    road: 'equal',
    call: (t) => t.pickFolder(),
  },
  {
    method: 'registerProjectRoot',
    // RLY-5-53. The dialog runs on the target computer either way, and the command carries no path
    // in either direction — so the two roads differ only in how far the request travels, which is
    // exactly what `equal` means here. A remote target's dialog goes unanswered and comes back
    // `native_confirm_required`; that is the app's answer, not a difference between the roads.
    road: 'equal',
    call: (t) => t.registerProjectRoot!({ prefix: 'DEV' }),
  },
  {
    method: 'pickWorkFolder',
    // IST-6. Same standing as `registerProjectRoot`: the dialog is on the target computer on both
    // roads and only a `fld_` handle comes back.
    road: 'equal',
    call: (t) => t.pickWorkFolder!(),
  },
  {
    method: 'pickDefaultCwd',
    // RLY-5-122. Same standing as `pickWorkFolder`: the dialog is on the target computer on both
    // roads.
    road: 'equal',
    call: (t) => t.pickDefaultCwd!(),
  },
  { method: 'getSessionSettings', road: 'equal', call: (t) => t.getSessionSettings() },
  { method: 'setSessionSettings', road: 'equal', call: (t) => t.setSessionSettings(SETTINGS) },
  { method: 'readTemplate', road: 'equal', call: (t) => t.readTemplate('issue-work' as never) },
  {
    method: 'readDefaultTemplate',
    road: 'equal',
    call: (t) => t.readDefaultTemplate('issue-work' as never),
  },
  {
    method: 'writeTemplate',
    road: 'equal',
    call: (t) => t.writeTemplate('issue-work' as never, '# 새 본문'),
  },

  {
    method: 'listSessions',
    road: {
      delta:
        '직접은 GET /v1/conversations 로 이 배포의 대화를 모두 읽고, 원격은 공유된 대화의 스냅샷만 ' +
        '되읽는다(설계서 §7 — 공유하지 않은 대화는 서버에 없다). 목록의 출처가 다른 것이 정답이다.',
    },
    call: (t) => t.listSessions(),
  },
  {
    method: 'readSessionTranscript',
    road: 'equal',
    call: (t) => t.readSessionTranscript(FIXTURE_CONVERSATION, 0),
  },
  {
    method: 'readOlderTranscript',
    road: {
      delta:
        '직접은 스냅샷의 historyBefore 부터 GET /v1/conversations/:id/history 로 이전 턴을 읽고, 원격은 ' +
        '서버에 앱의 전체 기록이 없으므로 더 없다고 답한다(IST-26). 원격 대화창은 스냅샷까지만 보인다.',
    },
    call: async (t) => {
      await t.readSessionTranscript(FIXTURE_CONVERSATION, 0)
      return t.readOlderTranscript!(FIXTURE_CONVERSATION)
    },
  },
  { method: 'listCliSessions', road: 'equal', call: (t) => t.listCliSessions('DEV', 30) },
  {
    method: 'listPendingPermissions',
    road: 'equal',
    call: (t) => t.listPendingPermissions(FIXTURE_CONVERSATION),
  },
  { method: 'listJobs', road: 'equal', call: (t) => t.listJobs() },
  { method: 'getJob', road: 'equal', call: (t) => t.getJob(JOB_ID) },
  { method: 'readJobLog', road: 'equal', call: (t) => t.readJobLog(JOB_ID, 'stdout' as never) },
  { method: 'listTriggerState', road: 'equal', call: (t) => t.listTriggerState() },
  // IST-28. The page only pokes over the loopback, but the command is the same on either road.
  { method: 'pollTriggersNow', road: 'equal', call: (t) => t.pollTriggersNow!() },

  {
    method: 'startSession',
    road: {
      commandOnly:
        '대화 ID 는 브라우저가 새로 민팅한다. 원격 대역의 기록 키는 fixture 대화 하나에만 있으므로 ' +
        '새 대화의 스냅샷을 되읽을 수 없다 — 하네스의 한계이고 경로의 차이가 아니다. 나가는 ' +
        'conversation.start 가 같은지를 대신 본다.',
    },
    call: (t) => t.startSession({ runnerId: RUNNER.id, issueCode: ISSUE_CODE } as never),
  },
  {
    method: 'sendPrompt',
    road: 'equal',
    call: (t) => t.sendPrompt(FIXTURE_CONVERSATION, '토큰 만료 흐름을 정리해줘'),
  },
  {
    method: 'interruptSession',
    road: 'equal',
    call: (t) => t.interruptSession(FIXTURE_CONVERSATION),
  },
  { method: 'stopSession', road: 'equal', call: (t) => t.stopSession(FIXTURE_CONVERSATION) },
  { method: 'removeSession', road: 'equal', call: (t) => t.removeSession(FIXTURE_CONVERSATION) },
  {
    method: 'resumeSession',
    road: 'equal',
    call: (t) => t.resumeSession(FIXTURE_CONVERSATION),
  },
  {
    method: 'setSessionModel',
    road: 'equal',
    call: (t) => t.setSessionModel(FIXTURE_CONVERSATION, 'claude-opus-5'),
  },
  {
    method: 'setSessionMode',
    road: 'equal',
    call: (t) => t.setSessionMode(FIXTURE_CONVERSATION, 'plan'),
  },
  {
    method: 'setSessionEffort',
    road: 'equal',
    call: (t) => t.setSessionEffort(FIXTURE_CONVERSATION, 'high'),
  },
  {
    method: 'authenticateSession',
    // Both roads refuse: a runner's own sign-in happens in the target computer's browser, and that
    // is as true of the machine on this desk as of one across the city (README §3.2, design §3).
    road: 'equal',
    call: (t) => t.authenticateSession(FIXTURE_CONVERSATION, 'oauth'),
  },
  {
    method: 'dispatchJob',
    road: 'equal',
    call: (t) =>
      t.dispatchJob({
        issueCode: ISSUE_CODE,
        mode: 'oneshot',
        runnerId: RUNNER.id,
        model: 'claude-opus-5',
        prompt: '빌드를 고쳐줘',
      } as never),
  },
  { method: 'cancelJob', road: 'equal', call: (t) => t.cancelJob(JOB_ID) },

  {
    method: 'respondPermission',
    road: 'equal',
    call: async (t) => {
      // The pending table is filled from the snapshot, which is what makes a prompt answerable from
      // a tab that never saw the request (RLY-3-11's D-8).
      await t.listPendingPermissions(FIXTURE_CONVERSATION)
      return t.respondPermission({
        sessionId: FIXTURE_CONVERSATION,
        requestId: 'perm_Rb_W3ph7AOl5nbYwDWh1XA',
        optionId: 'allow-once',
      } as never)
    },
  },

  {
    method: 'scanIssueGitStatus',
    road: 'equal',
    call: (t) => t.scanIssueGitStatus(ISSUE_CODE, false),
  },
  { method: 'scanIssueStages', road: 'equal', call: (t) => t.scanIssueStages([ISSUE_CODE]) },
  { method: 'scanIssueChanges', road: 'equal', call: (t) => t.scanIssueChanges(ISSUE_CODE) },
  {
    method: 'readIssueFileDiff',
    road: 'equal',
    call: (t) =>
      t.readIssueFileDiff(ISSUE_CODE, {
        file: { path: 'src/a.js' },
        repoPath: 'api',
        branch: `feature/${ISSUE_CODE}`,
      } as never),
  },
  {
    method: 'readCommitFiles',
    road: 'equal',
    call: (t) => t.readCommitFiles(ISSUE_CODE, 'api', 'abc1234'),
  },
  { method: 'readGitLog', road: 'equal', call: (t) => t.readGitLog('DEV', 0, 'api') },
  { method: 'runTask', road: 'equal', call: (t) => t.runTask('yarn build', WORKSPACE_ID) },
  {
    method: 'proposeFileChange',
    road: 'equal',
    call: (t) => t.proposeFileChange(WORKSPACE_ID, 'src/a.js', 'one line\n'),
  },
  {
    method: 'createBranch',
    road: 'equal',
    call: (t) => t.createBranch(WORKSPACE_ID, `feature/${ISSUE_CODE}`, 'develop'),
  },

  {
    method: 'pickFiles',
    // The files a picker would offer are on the computer running the app. Over the relay that is not
    // this computer, and a picker that resolved to `[]` is indistinguishable from a cancelled one.
    road: { native: 'filePick' },
    call: (t) => t.pickFiles(undefined, FIXTURE_CONVERSATION),
  },
  {
    method: 'stageDroppedFile',
    road: {
      delta:
        '직접은 attachment.put 로 256 KiB 씩 올리고, 원격은 RLY-4-6 대로 여기서 봉인해 객체 저장소에 ' +
        '올린 뒤 attachment.put-remote 로 알린다. 돌려주는 것은 양쪽 다 att_ 아이디이고, 다른 것은 ' +
        '바이트가 지나간 길이다.',
    },
    call: (t) => t.stageDroppedFile('note.txt', btoa('first line\n'), { conversationId: FIXTURE_CONVERSATION }),
  },
  {
    method: 'readAttachmentPreview',
    road: {
      delta:
        '직접은 attachment.preview 로 앱이 만든 발췌를 받고, 원격은 자기가 봉인한 객체를 내려받아 ' +
        '여기서 그린다(평문이 나가지 않는다). 이 하네스의 원격 대역에는 그 아이디로 올린 객체가 ' +
        '없으므로 null 이며, null 은 "보여줄 것이 없다" 이지 실패가 아니다.',
    },
    call: (t) => t.readAttachmentPreview(ATTACHMENT_ID),
  },

  {
    method: 'subscribe',
    road: 'equal',
    call: async (t) => {
      const seen: unknown[] = []
      const stop = await t.subscribe('session/event', FIXTURE_CONVERSATION, (e) => seen.push(e))
      stop()
      return typeof stop
    },
  },

  // QuickChatTransport (RLY-3-6) — present on both, because the loop runs in the app either way.
  {
    method: 'startQuickChat',
    road: {
      commandOnly: 'startSession 과 같은 이유 — 브라우저가 새 대화 ID 를 민팅한다.',
    },
    call: (t) => (t as never as { startQuickChat: (a: unknown) => Promise<string> }).startQuickChat({
      orgId: 'org_9f3c21',
      runnerId: RUNNER.id,
    }),
  },
  {
    method: 'sendQuickPrompt',
    road: 'equal',
    call: (t) =>
      (t as never as { sendQuickPrompt: (...a: unknown[]) => Promise<void> }).sendQuickPrompt(
        FIXTURE_CONVERSATION,
        '이슈를 만들어줘',
        'tab_1',
      ),
  },
  {
    method: 'interruptQuickChat',
    road: 'equal',
    call: (t) =>
      (t as never as { interruptQuickChat: (id: string) => Promise<void> }).interruptQuickChat(
        FIXTURE_CONVERSATION,
      ),
  },
  {
    method: 'approveQuickProposal',
    road: 'equal',
    call: (t) =>
      (t as never as { approveQuickProposal: (...a: unknown[]) => Promise<void> }).approveQuickProposal(
        FIXTURE_CONVERSATION,
        'prp_1',
        'allow',
        'tab_1',
      ),
  },
  {
    method: 'startQuickIssueWork',
    road: 'equal',
    call: (t) =>
      (t as never as { startQuickIssueWork: (...a: unknown[]) => Promise<void> }).startQuickIssueWork(
        FIXTURE_CONVERSATION,
        'prp_1',
        'tab_1',
      ),
  },

  // Relay-only members. Not on `AgentTransport` — the desktop shell has no second implementation
  // for the interface to abstract over — but they are part of what a relay target answers, so they
  // are compared here too.
  {
    method: 'listWorkspaces',
    road: 'equal',
    call: (t) => (t as never as { listWorkspaces: () => Promise<unknown> }).listWorkspaces(),
  },
  {
    method: 'listAttachments',
    road: 'equal',
    call: (t) =>
      (t as never as { listAttachments: (id?: string) => Promise<unknown> }).listAttachments(
        FIXTURE_CONVERSATION,
      ),
  },
  {
    method: 'removeAttachment',
    road: 'equal',
    call: (t) =>
      (t as never as { removeAttachment: (h: string) => Promise<void> }).removeAttachment(
        ATTACHMENT_ID,
      ),
  },
  {
    method: 'metrics',
    // Inherited rather than overridden, and it answers the same either way. What differs is who
    // *calls* it: `agentTargetStore` reads `GET /api/agent/relay/usage` for a remote target because
    // a relayed control command's answer rides on the device's ack (RLY-5-6). That is a choice in
    // the store, not a difference in this method.
    road: 'equal',
    call: (t) => (t as never as { metrics: () => Promise<unknown> }).metrics(),
  },
  {
    method: 'resume',
    road: 'equal',
    call: (t) => (t as never as { resume: () => Promise<void> }).resume(),
  },
  {
    method: 'takeDraft',
    road: 'equal',
    call: (t) => (t as never as { takeDraft: (id: string) => Promise<unknown> }).takeDraft('drf_1'),
  },
  {
    method: 'shareConversation',
    road: 'equal',
    call: (t) =>
      (t as never as { shareConversation: (id: string, on: boolean) => Promise<unknown> }).shareConversation(
        FIXTURE_CONVERSATION,
        true,
      ),
  },
  {
    method: 'dispose',
    road: 'equal',
    call: (t) => (t as never as { dispose: () => Promise<void> }).dispose(),
  },
]

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

describe('RLY-4-9 — AgentTransport over the loopback and over the relay', () => {
  beforeEach(() => {
    installStorage()
    // RLY-5-1. A conversation's revision, generation, pending permissions and event cursor now live
    // in a module-level scope keyed by `(deployment, device)` so that switching path keeps them
    // (`transportShared.ts`). Both doubles in this file are deliberately the *same* machine, so
    // without this every road would inherit the previous row's conversation — the leakage the note
    // below already refuses.
    clearPathScopes()
  })

  for (const row of TABLE) {
    const label =
      row.road === 'equal'
        ? `${row.method} answers the same on both roads`
        : 'native' in row.road
          ? `${row.method} is refused as ${row.road.native} over the relay`
          : 'commandOnly' in row.road
            ? `${row.method} sends the same command on both roads`
            : `${row.method} differs by design`

    it(label, async () => {
      // A transport pair per row. Sharing one pair across rows would make an earlier row's cached
      // workspace index or conversation state decide a later row's answer, and then a failure would
      // be about the order of this file rather than about the transports.
      const local = await loopbackTransport()
      const onLoopback = await attempt(() => row.call(local.transport))
      // And between the two roads, for the same reason: since RLY-5-1 they share that state when
      // they reach one machine, which is what makes a path switch keep the conversation — and what
      // would otherwise let the loopback's answer decide the relay's. Each road has to be asked the
      // same question from the same starting point.
      clearPathScopes()
      const remote = await relayedTransport()
      const onRelay = await attempt(() => row.call(remote.transport))

      if (row.road === 'equal') {
        // A method that throws on both roads for the same typed reason is "the same answer" too:
        // `pickFolder` and `authenticateSession` are refusals of the target computer, not of the
        // relay, and the loopback target refuses them in exactly the same words.
        if (!onLoopback.ok || !onRelay.ok) {
          expect(
            onLoopback.ok,
            `${row.method}: only one road threw — 직접 ${describe_(onLoopback)} · 원격 ${describe_(onRelay)}`,
          ).toBe(onRelay.ok)
          expect((onLoopback.error as Error).constructor.name).toBe(
            (onRelay.error as Error).constructor.name,
          )
          expect((onLoopback.error as Error).message).toBe((onRelay.error as Error).message)
          return
        }
        expect(stable(onRelay.value), row.method).toEqual(stable(onLoopback.value))
        return
      }

      if ('native' in row.road) {
        expect(onRelay.ok, `${row.method}: the relay did not refuse`).toBe(false)
        const error = (onRelay as { error: unknown }).error
        expect(error).toBeInstanceOf(AgentFeatureUnsupportedError)
        expect((error as AgentFeatureUnsupportedError).feature).toBe(row.road.native)
        expect((error as AgentFeatureUnsupportedError).support).toBe('native')
        // The message is an i18n key, so the screen says the same sentence wherever it was thrown.
        expect((error as Error).message).toBe('agent.target.needsTargetComputer')
        return
      }

      if ('commandOnly' in row.road) {
        // The comparison is the question, not the answer: same command type, same fields, same
        // conversation scope. The reason the answer cannot be compared is in the row.
        const outbound = (c: Record<string, unknown>) => {
          const { commandId, clientRequestId, conversationId, issuedAtMs, ...rest } = c
          void commandId
          void clientRequestId
          void issuedAtMs
          return { ...rest, controlScoped: conversationId === CONTROL_CONVERSATION_ID }
        }
        const fromLoopback = local.sent.at(-1)
        const fromRelay = remote.sent().at(-1)
        expect(fromLoopback, `${row.method}: the loopback sent nothing`).toBeTruthy()
        expect(fromRelay, `${row.method}: the relay sent nothing`).toBeTruthy()
        expect(outbound(fromRelay!), row.method).toEqual(outbound(fromLoopback!))
        expect(row.road.commandOnly.length).toBeGreaterThan(20)
        return
      }

      // A documented delta. Both roads must still *answer* — a delta is a different answer, never a
      // crash — and the reason is carried in the row so the report can quote it.
      expect(onLoopback.ok, `${row.method}: the loopback failed — ${describe_(onLoopback)}`).toBe(true)
      expect(
        onRelay.ok,
        `${row.method}: the relay failed where a delta was expected — ${describe_(onRelay)}`,
      ).toBe(true)
      expect(row.road.delta.length).toBeGreaterThan(20)
    })
  }

  /**
   * The capability table is the same on both roads, key for key.
   *
   * `withRemoteFileRules` rewrites `filePick` and `folderPick` — and both are already `native` in the
   * app's own table, so the rewrite is a no-op and the two tables must match exactly. A remote table
   * that differed would mean either the app started answering `direct` for a picker (which it cannot
   * honour remotely) or the override grew a rule nobody wrote down.
   */
  it('answers one capability table on both roads, with no remote-only delta', async () => {
    const local = await loopbackTransport()
    const remote = await relayedTransport()

    const fromLoopback = await local.transport.capabilities()
    const fromRelay = await remote.transport.capabilities()

    expect(fromRelay.features).toEqual(fromLoopback.features)
    expect(fromRelay.protocolVersions).toEqual(fromLoopback.protocolVersions)
    // And against the app's own file, so a double that drifted is caught rather than agreed with.
    expect(fromRelay.features).toEqual(capabilityFixture.features)
    expect(fromRelay.features.filePick).toBe('native')
    expect(fromRelay.features.folderPick).toBe('native')
  })

  /**
   * The same question, whichever road it goes down.
   *
   * The rows above compare what came *back*; this compares what went *out*. It is the half that
   * catches a subclass which asked for something else — a different command type, a field dropped,
   * a conversation renamed — and then mapped the answer into the same shape.
   */
  it('sends the same inner command for the methods whose return value cannot be compared', async () => {
    const local = await loopbackTransport()
    const remote = await relayedTransport()

    const args = { orgId: 'org_9f3c21', runnerId: RUNNER.id, title: '빠른 대화' }
    await attempt(() =>
      (local.transport as never as { startQuickChat: (a: unknown) => Promise<string> }).startQuickChat(args),
    )
    await attempt(() =>
      (remote.transport as never as { startQuickChat: (a: unknown) => Promise<string> }).startQuickChat(args),
    )

    const fromLoopback = local.sent.find((c) => c['type'] === 'conversation.start')
    const fromRelay = remote.sent().find((c) => c['type'] === 'conversation.start')
    expect(fromLoopback, 'the loopback sent no conversation.start').toBeTruthy()
    expect(fromRelay, 'the relay sent no conversation.start').toBeTruthy()

    // Everything but the per-call identifiers, which are minted from each client's own randomness.
    const fields = (c: Record<string, unknown>) => ({
      type: c['type'],
      kind: c['kind'],
      orgId: c['orgId'],
      workspaceId: c['workspaceId'],
      runnerId: c['runnerId'],
      model: c['model'],
      mode: c['mode'],
      title: c['title'],
      generation: c['generation'],
      expectedRevision: c['expectedRevision'],
    })
    expect(fields(fromRelay!)).toEqual(fields(fromLoopback!))
  })

  /**
   * The relayed POST carries the **whole frame** — the binding as well as the envelope.
   *
   * README §2.2 puts four values under the command signature that the envelope does not carry
   * (`commandId`, `clientRequestId`, `targetDeviceId`, `generation`), so an enqueue that posted only
   * the outer envelope would hand the app a ciphertext it could verify nothing against. It is
   * asserted here rather than left to the double because the double would happily ignore a missing
   * half: it is the *app* that needs the binding, and the app is on the other side of this test.
   */
  it('posts the signed binding alongside the envelope on the relayed road', async () => {
    const remote = await relayedTransport()
    await remote.transport.capabilities()

    const enqueue = remote.double.seen.filter(
      (request) => request.method === 'POST' && request.path.endsWith('/commands'),
    )
    expect(enqueue.length, 'no command was enqueued').toBeGreaterThan(0)
    const frame = (enqueue.at(-1)!.body as { envelope?: Record<string, unknown> }).envelope
    expect(frame, 'the enqueue body carries no envelope').toBeTruthy()
    expect(Object.keys(frame!).sort()).toEqual(['binding', 'envelope'])
    const binding = (frame as { binding: Record<string, unknown> }).binding
    expect(Object.keys(binding).sort()).toEqual([
      'clientRequestId',
      'commandId',
      'generation',
      'targetDeviceId',
    ])
  })

  /**
   * The table covers the contract.
   *
   * Without this, a method added to `AgentTransport` would simply never be compared and the ticket's
   * claim — 전 메서드 — would quietly stop being true.
   */
  it('covers every member of AgentTransport', async () => {
    const local = await loopbackTransport()
    const covered = new Set(TABLE.map((row) => row.method))

    // Read off the instance rather than from a list typed here: the interface has no runtime form,
    // and the prototype chain is the closest thing to it that cannot drift from the code.
    const members = new Set<string>()
    let proto: object | null = Object.getPrototypeOf(local.transport)
    while (proto && proto !== Object.prototype) {
      for (const name of Object.getOwnPropertyNames(proto)) {
        if (name === 'constructor' || name.startsWith('_')) continue
        const descriptor = Object.getOwnPropertyDescriptor(proto, name)
        if (typeof descriptor?.value === 'function') members.add(name)
      }
      proto = Object.getPrototypeOf(proto)
    }

    // The protected helpers are not contract members; they are how the public ones are built.
    const INTERNAL = new Set([
      'guard',
      'control',
      'mutate',
      'decide',
      'send',
      'inner',
      'absorb',
      'apply',
      'snapshot',
      'remember',
      'rememberSummary',
      'state',
      'ensurePoller',
      // RLY-5-100. Dropping a conversation the app no longer has is local bookkeeping — nothing is
      // sent, so there is no road for it to travel.
      'forgetConversation',
      'emit',
      'applySnapshot',
      'attachmentCommand',
      'workspaceFor',
      'workspaceIdFor',
      'workspaceForMapping',
      'onConnectionTrouble',
      'publish',
      // RLY-5-125. Which polls may hold a loopback connection — pacing, decided on this side, with
      // nothing sent for it.
      'holdFor',
      'eventsLikely',
    ])

    const missing = [...members].filter((name) => !covered.has(name) && !INTERNAL.has(name))
    expect(missing, 'these transport methods have no road assigned in TABLE').toEqual([])
  })
})
