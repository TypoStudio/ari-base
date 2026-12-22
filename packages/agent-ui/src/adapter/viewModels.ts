// Store state → the view models the components take (P5). Pure functions: the hooks call them inside
// `useMemo`, and a host without React (the web app's `AgentSide`) calls them through `derive`.
//
// The field-by-field mapping is the one `.omc/reports/p5a-agent-ui.md` wrote down for this step.
// Words are the only thing that needs a language, so every function that makes text takes `t`.
import type {
  AgentSession,
  AgentToast,
  NotifyState,
  PermissionRequest,
  RoleDefaults,
  Runner,
  SessionItem,
  SessionState,
  TargetState,
} from '@ari/agent-client'
import { isMessageKey, type Translate } from '../i18n/I18n'
import type {
  AccountView,
  AgentRole,
  ChatSessionView,
  PermissionChange,
  PermissionRequestView,
  RoleDefault,
  RunnerOption,
  SessionSummary,
  TargetMetricsView,
  TargetStatus,
  TimelineItem,
  ToastView,
} from '../types'

/** One conversation as the chat window draws it. */
export interface ConversationView {
  session: ChatSessionView
  items: readonly TimelineItem[]
  permissions: readonly PermissionRequestView[]
}

// ── words ───────────────────────────────────────────────────────────────────────────────────

/** A refusal code in the person's words: its own sentence, else the generic one with the code. */
export function rejectionText(t: Translate, code: string | undefined, message = ''): string {
  const key = code ? `reject.${code}` : ''
  if (key && isMessageKey(key)) return t(key)
  return t('reject.generic', { code: code || 'unknown', message })
}

// ── timeline ────────────────────────────────────────────────────────────────────────────────

const ENDED = new Set(['exited', 'failed'])

/**
 * Timeline rows. `running` marks the assistant/thinking row of the open turn as streaming: the last
 * such row after the last turn boundary, while the session runs.
 */
export function toTimelineItems(items: readonly SessionItem[], t: Translate, running = false): TimelineItem[] {
  return mapRows(items, t, running, '')
}

/** `prefix` keeps the keys of a sub-agent's rows apart from every other row's, where a row has none of its own. */
function mapRows(items: readonly SessionItem[], t: Translate, running: boolean, prefix: string): TimelineItem[] {
  let lastEnd = -1
  let lastText = -1
  items.forEach((it, i) => {
    if (it.kind === 'result') lastEnd = i
    if (it.kind === 'assistant' || it.kind === 'thinking') lastText = i
  })
  const streamingAt = running && lastText > lastEnd ? lastText : -1
  return items.map((it, i): TimelineItem => {
    const key = it.key ?? `${prefix}i${i}`
    switch (it.kind) {
      case 'user':
        return { kind: 'user', key, text: it.text, ...(it.attachments?.length ? { attachments: it.attachments } : {}) }
      case 'assistant':
      case 'thinking':
        return { kind: it.kind, key, text: it.text, ...(i === streamingAt ? { streaming: true } : {}) }
      case 'tool':
        return {
          kind: 'tool',
          key,
          name: it.toolName ?? 'tool',
          // The arguments as they came (an Edit is drawn as its change), else the store's readable
          // lines; the hint is its first line's value, so nothing is lost.
          input: it.rawInput ?? (it.input || it.text || undefined),
          ...(it.result !== undefined ? { result: it.result } : {}),
          ...(it.resultOk !== undefined ? { resultOk: it.resultOk } : {}),
          ...(it.subagent ? { subagent: true } : {}),
          ...(it.children ? { children: mapRows(it.children, t, false, `${key}/`) } : {}),
          ...(it.childrenDropped ? { childrenDropped: it.childrenDropped } : {}),
        }
      case 'result':
        return {
          kind: 'turnEnd',
          key,
          ...(it.outcome ? { outcome: it.outcome } : {}),
          ...(it.durationMs !== undefined ? { durationMs: it.durationMs } : {}),
        }
      case 'error':
        return {
          kind: 'error',
          key,
          text:
            it.reason === 'rejected'
              ? rejectionText(t, it.code, it.text)
              : it.reason === 'sendFailed'
                ? t('chat.sendFailed', { error: it.code ? rejectionText(t, it.code, it.text) : it.text })
                : it.text,
        }
      case 'unverified':
        return { kind: 'unverified', key, ...(it.resumable ? { resumable: true } : {}) }
      case 'elided':
        return { kind: 'elided', key }
      // A result whose call is not on screen (older than the page), and the app's raw notices.
      case 'toolResult':
      case 'raw':
        return { kind: 'notice', key, text: it.text }
    }
  })
}

// ── permissions ─────────────────────────────────────────────────────────────────────────────

/** A prompt as the permission box draws it. `id` is what the answer is addressed by. */
export function toPermissionView(req: PermissionRequest, sendState: 'sent' | 'pending' | '' = ''): PermissionRequestView {
  const p = req.params
  const content = p.toolCall?.content ?? []
  const texts: string[] = []
  let change: PermissionChange | undefined
  let changeOmitted: PermissionRequestView['changeOmitted']
  for (const block of content) {
    if (block.type === 'diff' && (block.omitted === 'binary' || block.omitted === 'too_large')) {
      changeOmitted = block.omitted
    } else if (block.type === 'diff' && typeof block.unified === 'string') {
      change = {
        kind: 'unified',
        ...(typeof block.path === 'string' ? { path: block.path } : {}),
        diff: block.unified,
        ...(block.truncated === true ? { truncated: true } : {}),
      }
    } else if (block.type === 'diff') {
      change = {
        kind: 'diff',
        ...(typeof block.path === 'string' ? { path: block.path } : {}),
        ...(typeof block.oldText === 'string' ? { oldText: block.oldText } : {}),
        ...(typeof block.newText === 'string' ? { newText: block.newText } : {}),
        ...(block.wholeFile === true ? { wholeFile: true } : {}),
        ...(block.truncated === true ? { truncated: true } : {}),
      }
    }
    const inner = block.content as { text?: unknown } | undefined
    if (typeof inner?.text === 'string') texts.push(inner.text)
  }
  const paths = (p.toolCall?.locations ?? []).map((l) => l.path).filter((x): x is string => !!x)
  return {
    // The store keys prompts by `JSON.stringify(requestId)`; the same here, so `1` and `"1"` stay apart.
    id: JSON.stringify(req.requestId),
    ...(p.toolName ? { toolName: p.toolName } : {}),
    ...(p.toolCall?.title ? { title: p.toolCall.title } : {}),
    ...(texts.length ? { text: texts.join('\n') } : {}),
    ...(change ? { change } : {}),
    ...(changeOmitted && !change ? { changeOmitted } : {}),
    ...(p.input ? { input: p.input } : {}),
    ...(paths.length ? { paths } : {}),
    options: (p.options ?? []).map((o) => ({ id: o.optionId, label: o.name, ...(o.kind ? { kind: o.kind } : {}) })),
    ...(p.questions?.length ? { questions: p.questions } : {}),
    ...(p.native ? { native: true } : {}),
    ...(p.expiresAtMs ? { expiresAtMs: p.expiresAtMs } : {}),
    sendState,
  }
}

/** The request an answer from the box is for — the id the box gives back is `JSON.stringify(requestId)`. */
export function findPermission(state: SessionState, sessionId: string, id: string): PermissionRequest | undefined {
  return state.permissions.get(sessionId)?.find((p) => JSON.stringify(p.requestId) === id)
}

// ── sessions ────────────────────────────────────────────────────────────────────────────────

export function toRunnerOptions(state: SessionState): RunnerOption[] {
  return state.runners.map((r) => ({
    id: r.id,
    name: r.name,
    kind: r.kind,
    provider: r.type,
    models: [...r.models],
    ...(r.modelLabels ? { modelLabels: { ...r.modelLabels } } : {}),
    protocol: r.kind === 'cli' ? (r.protocol ?? state.sessionRunners.find((s) => s.runnerId === r.id)?.protocol ?? null) : null,
  }))
}

// ── accounts (P4 plan §11) ─────────────────────────────────────────────────────────────────

/**
 * A registered runner as the account row draws it. The masked projection carries no binary path
 * or base URL, so `endpoint` comes only from a runner a host built itself.
 */
export function toAccountView(r: Runner): AccountView {
  const endpoint = r.kind === 'cli' ? r.binary : r.baseUrl
  return {
    id: r.id,
    provider: r.type,
    kind: r.kind,
    label: r.name,
    models: [...r.models],
    ...(r.modelLabels ? { modelLabels: { ...r.modelLabels } } : {}),
    ...(endpoint ? { endpoint } : {}),
    ...(r.hasApiKey !== undefined ? { hasCredential: r.hasApiKey } : {}),
    ...(r.kind === 'cli' && r.envCount !== undefined ? { envCount: r.envCount } : {}),
    ...(r.kind === 'cli' && r.protocol !== undefined ? { protocol: r.protocol } : {}),
    ...(r.kind === 'cli' && r.defaultEffort ? { defaultEffort: r.defaultEffort } : {}),
    ...(r.defaultMode ? { defaultMode: r.defaultMode } : {}),
    ...(r.defaultModel ? { defaultModel: r.defaultModel } : {}),
    ...(r.billing ? { billing: r.billing } : {}),
    ...(r.managed !== undefined ? { managed: r.managed } : {}),
    ...(r.signedIn !== undefined ? { signedIn: r.signedIn } : {}),
    ...(r.limited !== undefined ? { limited: r.limited } : {}),
    ...(r.tools ? { tools: r.tools } : {}),
    ...(r.oneshot ? { oneshot: r.oneshot } : {}),
    ...(r.promptInArgv ? { promptInArgv: true } : {}),
    ...(r.ask !== undefined ? { ask: r.ask } : {}),
  }
}

/** `settings.roles` as the role pickers take them: a runner id is an account id. */
export function toRoleDefaults(roles: RoleDefaults | undefined): Partial<Record<AgentRole, RoleDefault>> {
  const out: Partial<Record<AgentRole, RoleDefault>> = {}
  for (const role of ['chat', 'work', 'screen'] as const) {
    const choice = roles?.[role]
    if (choice) out[role] = { accountId: choice.runnerId, ...(choice.model ? { model: choice.model } : {}) }
  }
  return out
}

function runnerName(runners: readonly Runner[], id: string): string | undefined {
  return runners.find((r) => r.id === id)?.name
}

function resumable(s: AgentSession, state: SessionState): boolean {
  // A conversation the app no longer has cannot be resumed, whatever its record says.
  return ENDED.has(s.status) && !!s.nativeSessionId && !state.lost.has(s.id)
}

/** The list rows, newest first. */
export function toSessionSummaries(state: SessionState): SessionSummary[] {
  return state.list.map((s) => {
    const pending = state.permissions.get(s.id)?.length ?? 0
    const name = runnerName(state.runners, s.runnerId)
    return {
      id: s.id,
      ...(s.title ? { title: s.title } : {}),
      ...(s.context ? { context: { kind: s.context.kind, id: s.context.id, ...(s.context.title ? { title: s.context.title } : {}) } } : {}),
      status: s.status,
      createdAt: s.createdAt,
      lastActivityAt: s.lastActivityAt,
      pendingPermissions: pending,
      ...(name ? { runnerName: name } : {}),
      ...(s.model ? { model: s.model } : {}),
      ...(s.permissionMode ? { permissionMode: s.permissionMode } : {}),
      ...(resumable(s, state) ? { resumable: true } : {}),
      ...(state.lost.has(s.id) ? { lost: true } : {}),
    }
  })
}

export function toChatSessionView(state: SessionState, s: AgentSession): ChatSessionView {
  const older = state.olderState.get(s.id)
  const turnStartedAt = s.status === 'running' ? (state.turnStartedAt.get(s.id) ?? null) : null
  return {
    id: s.id,
    ...(s.workspaceId ? { workspaceId: s.workspaceId } : {}),
    ...(s.title ? { title: s.title } : {}),
    ...(s.context ? { context: { kind: s.context.kind, id: s.context.id, ...(s.context.title ? { title: s.context.title } : {}) } } : {}),
    status: s.status,
    awaitingReply: state.awaitingReply.has(s.id),
    turnStartedAt,
    ...(s.protocol ? { protocol: s.protocol } : {}),
    runnerId: s.runnerId,
    model: s.model,
    ...(s.effort ? { effort: s.effort } : {}),
    ...(s.permissionMode ? { permissionMode: s.permissionMode } : {}),
    ...(s.modes ? { modes: s.modes } : {}),
    ...(s.revivesOnPrompt ? { revivesOnPrompt: true } : {}),
    ...(resumable(s, state) ? { resumable: true } : {}),
    ...(s.authMethods ? { authMethods: s.authMethods } : {}),
    ...(s.error ? { error: s.error } : {}),
    ...(s.contextTokens !== undefined ? { contextTokens: s.contextTokens } : {}),
    ...(s.contextWindow !== undefined ? { contextWindow: s.contextWindow } : {}),
    olderHistory: older === 'loading' ? 'loading' : older === 'more',
  }
}

/** One conversation, or null while the store does not know it. */
export function toConversationView(state: SessionState, id: string, t: Translate): ConversationView | null {
  const s = state.sessions.get(id)
  if (!s) return null
  const items = toTimelineItems(state.timelines.get(id) ?? [], t, s.status === 'running')
  // The app does not have it any more: said in the conversation, under whatever it showed last.
  if (state.lost.has(id)) items.push({ kind: 'notice', key: 'lost', text: t('chat.lost') })
  return {
    session: toChatSessionView(state, s),
    items,
    permissions: (state.permissions.get(id) ?? []).map((req) =>
      toPermissionView(req, state.permissionSendStates.get(`${id}::${JSON.stringify(req.requestId)}`) ?? ''),
    ),
  }
}

// ── target, toasts ──────────────────────────────────────────────────────────────────────────

export interface TargetView {
  status: TargetStatus
  metrics: TargetMetricsView | null
  /** In an app window (or still finding out); false in an ordinary browser. */
  inApp: boolean
}

export function toTargetView(state: TargetState): TargetView {
  return { status: state.status, metrics: state.metrics, inApp: state.appWindow !== 'no' }
}

export function toToastViews(state: NotifyState): ToastView[] {
  return state.toasts.map((x: AgentToast) => ({
    id: x.id,
    source: x.source,
    title: x.title,
    ...(x.body ? { body: x.body } : {}),
    ...(x.failed ? { failed: true } : {}),
    ...(x.asks ? { asks: true } : {}),
    ...(x.action ? { hasAction: true } : {}),
  }))
}
