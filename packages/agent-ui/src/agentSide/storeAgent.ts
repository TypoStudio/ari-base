// `AgentSide` over @ari/agent-client's stores — the real agent side for the web app and the app's
// own screens (P5). The host builds the stores (it knows the IPC) and hands them in:
//
//   const target = createTargetStore({ invoke })
//   const agent = createStoreAgent({ target, sessions: createSessionStore(target), ask: createAskStore(target), lang })
//
// Everything here is mapping: state through the view-model functions, actions to store methods.
import { rejectionCodeOf, type AgentSession, type AgentTarget, type AskStore, type Candidate, type ReadableStore, type Runner, type SessionStore, type TargetState, type WorkspaceFolder } from '@ari/agent-client'
import { translator, type Lang, type Translate } from '../i18n/I18n'
import { conversationView, derive, sessionSummaries } from '../adapter/derive'
import { findPermission, toRunnerOptions, toTargetView, type ConversationView } from '../adapter/viewModels'
import type { WorkspaceFolderView } from '../types'
import type { AgentSide, RunnerStatus, StartConversation, ToolDone } from './agentSide'

/** What the agent side needs of the target — `TargetStore` is one. */
export type StoreAgentTarget = AgentTarget &
  ReadableStore<TargetState> & { refresh(): Promise<void>; reattach(): Promise<void>; refreshMetrics?(): Promise<void>; dispose?(): void }

export interface StoreAgentDeps {
  target: StoreAgentTarget
  sessions: SessionStore
  ask: AskStore
  lang: Lang
  /** Overrides a host can give for this package's wording. */
  t?: Translate
  /** Whether this is one of the app's windows. Default: the target store's own answer before probing. */
  inApp?: boolean
  /** Opens the app's settings window. Absent: refused with `settings_unavailable` (no command for a server page yet). */
  openSettings?: () => Promise<void>
}

/** What `runners.probe` last found. */
type Probe = { state: 'idle' } | { state: 'probing' } | { state: 'done'; candidates: readonly Candidate[] } | { state: 'error'; detail: string }

class Box<T> implements ReadableStore<T> {
  private readonly listeners = new Set<() => void>()
  constructor(private value: T) {}
  readonly subscribe = (l: () => void) => {
    this.listeners.add(l)
    return () => void this.listeners.delete(l)
  }
  readonly getSnapshot = () => this.value
  set(value: T) {
    this.value = value
    for (const l of [...this.listeners]) l()
  }
}

export function createStoreAgent(deps: StoreAgentDeps): AgentSide {
  const { target, sessions, ask } = deps
  const t = deps.t ?? translator(deps.lang)
  const probe = new Box<Probe>({ state: 'idle' })
  const conversations = new Map<string, ReadableStore<ConversationView | null>>()
  /** Conversations whose transcript and prompts are read, or being read. */
  const restoring = new Set<string>()
  /** …and those whose read failed: asked again once the app is reachable, not on every change. */
  const failed = new Set<string>()

  // Boot: ask the app, attach, read the feature table. The session store follows the target on its own.
  void target.refresh().then(() => sessions.init())

  // Each time the app becomes reachable (boot, a reattach after it restarted): pick up conversations
  // started elsewhere — the transport only follows those it knows — read the status chip's numbers,
  // and try again what could not be read while it was away.
  let wasDirect = false
  const stopTarget = target.subscribe(() => {
    const direct = target.getSnapshot().status === 'direct'
    if (direct && !wasDirect) {
      void sessions.refreshList()
      void target.refreshMetrics?.()
      for (const id of [...failed]) {
        failed.delete(id)
        restoring.delete(id)
        restore(id)
      }
    }
    wasDirect = direct
  })
  // A window coming back to the front, or taking the keyboard from another window of the app: the
  // list may have grown meanwhile. A conversation started in another window (the chat window's, seen
  // from a window that holds its subject still) is known here from then on, with its state.
  const onVisible = () => {
    if (typeof document === 'undefined' || document.visibilityState === 'visible') {
      void sessions.refreshList()
      void sessions.refreshRunners().catch(() => {})
    }
  }
  if (typeof document !== 'undefined') document.addEventListener('visibilitychange', onVisible)
  if (typeof window !== 'undefined') window.addEventListener('focus', onVisible)

  const runners: ReadableStore<readonly RunnerStatus[]> = {
    subscribe: (l) => {
      const a = sessions.subscribe(l)
      const b = probe.subscribe(l)
      return () => {
        a()
        b()
      }
    },
    getSnapshot: (() => {
      const view = derive(sessions, (s) => s, (s) => [s.runners, s.sessionRunners])
      let last: { state: unknown; probe: Probe; out: RunnerStatus[] } | null = null
      return () => {
        const state = view.getSnapshot()
        const p = probe.getSnapshot()
        if (last && last.state === state && last.probe === p) return last.out
        const out = runnerStatuses(state.runners, toRunnerOptions(state), p)
        last = { state, probe: p, out }
        return out
      }
    })(),
  }

  /** The session behind an id, once the list has it. */
  const sessionOf = (id: string): AgentSession | undefined => sessions.getSnapshot().sessions.get(id)

  /** On first look at a conversation: its transcript and its open prompts (they do not survive a reload). */
  function restore(id: string) {
    if (restoring.has(id) || !sessionOf(id)) return
    restoring.add(id)
    const timeline = sessions.restoreTimeline(id).then(
      () => true,
      // A conversation the app does not have is marked lost by the store; nothing to try again.
      () => sessions.getSnapshot().lost.has(id),
    )
    void Promise.all([timeline, sessions.refreshPermissions(id)]).then(([read, prompts]) => {
      if (!read || !prompts) failed.add(id)
    })
  }

  /** The agent (and model) a conversation starts on when none is picked: the chat role's default
   *  from the settings, then the older single default, then the first one listed. */
  async function defaultRunner(): Promise<{ runnerId: string; model?: string }> {
    const transport = target.transport()
    const settings = await transport?.getSessionSettings().catch(() => null)
    const chat = settings?.roles?.chat
    if (chat?.runnerId) return { runnerId: chat.runnerId, ...(chat.model ? { model: chat.model } : {}) }
    if (settings?.defaultRunnerId) return { runnerId: settings.defaultRunnerId }
    if (!sessions.getSnapshot().runners.length) await sessions.refreshRunners().catch(() => {})
    const first = sessions.getSnapshot().runners[0]
    if (!first) throw Object.assign(new Error('runner_required'), { rejectionCode: 'runner_required' })
    return { runnerId: first.id }
  }

  return {
    inApp: deps.inApp ?? target.getSnapshot().appWindow !== 'no',
    target: derive(target, toTargetView),
    reconnect: () => target.reattach(),
    sessions: sessionSummaries(sessions),
    runners,

    conversation(id) {
      let store = conversations.get(id)
      if (!store) {
        const view = conversationView(sessions, id, t)
        store = {
          subscribe: (l) => {
            restore(id)
            return view.subscribe(() => {
              restore(id)
              l()
            })
          },
          getSnapshot: view.getSnapshot,
        }
        conversations.set(id, store)
      }
      return store
    },

    async start(args: StartConversation) {
      const pick = args.runnerId ? { runnerId: args.runnerId } : await defaultRunner()
      const model = args.model || pick.model
      const asked = {
        ...(args.conversationId ? { conversationId: args.conversationId } : {}),
        runnerId: pick.runnerId,
        ...(model ? { model } : {}),
        ...(args.context ? { context: args.context } : {}),
        ...(args.instructions ? { instructions: args.instructions } : {}),
        ...(args.workspaceId ? { workspaceId: args.workspaceId } : {}),
        ...(args.permissionMode ? { permissionMode: args.permissionMode } : {}),
      }
      let s: AgentSession
      try {
        s = await sessions.start(asked)
        // Nothing to replay for a conversation that has just begun.
        restoring.add(s.id)
      } catch (e) {
        // An id the app already has is not started again (`scope`): the conversation is there —
        // started in another window, or before a list this window could not read. It is read now
        // and answered, and its transcript is restored like any other's.
        const id = args.conversationId
        if (!id || rejectionCodeOf(e) !== 'scope') throw e
        await sessions.refreshList()
        const known = sessionOf(id)
        if (!known) throw e
        s = known
      }
      // The conversation exists either way. A first prompt that does not land leaves its reason in
      // the timeline (RLY-5-121), so the caller still gets the id and the page shows why.
      if (args.prompt) await sessions.send(s.id, args.prompt).catch(() => {})
      return s.id
    },
    send: (id, text, attachments) => sessions.send(id, text, attachments?.ids, attachments?.shown),
    interrupt: (id) => sessions.interrupt(id),
    end: (id) => sessions.stop(id),
    resume: async (id, mode) => void (await sessions.resume(id, mode)),
    async respond(id, requestId, optionId, answers) {
      const req = findPermission(sessions.getSnapshot(), id, requestId)
      if (!req) throw Object.assign(new Error('permission_not_found'), { rejectionCode: 'permission_not_found' })
      await sessions.respondPermission(req, optionId, answers)
    },
    loadOlder: async (id) => void (await sessions.loadOlder(id)),
    setModel: (id, model) => sessions.setModel(id, model),
    setEffort: (id, effort) => sessions.setEffort(id, effort),
    async setMode(id, mode) {
      // ACP switches in place; the launch-flag protocols take a mode only when the CLI starts.
      if (sessionOf(id)?.protocol === 'acp') await sessions.setMode(id, mode)
      else await sessions.resume(id, mode)
    },
    authenticate: (id, methodId) => sessions.authenticate(id, methodId),
    async stageFile(id, file, onProgress) {
      const transport = target.transport()
      if (!transport) throw Object.assign(new Error('agent_not_connected'), { code: 'AGENT_TRANSPORT_UNAVAILABLE' })
      return transport.stageDroppedFile(file.name, await base64(file), {
        ...(file.type ? { mime: file.type } : {}),
        conversationId: id,
        ...(onProgress ? { onProgress } : {}),
      })
    },
    async listWorkspaces() {
      const transport = target.transport()
      if (!transport) return []
      return (await transport.listWorkspaces()).map(toWorkspaceView)
    },

    async probeRunners() {
      const transport = target.transport()
      if (!transport) {
        probe.set({ state: 'error', detail: 'agent_not_connected' })
        throw new Error('agent_not_connected')
      }
      probe.set({ state: 'probing' })
      try {
        const [candidates] = await Promise.all([transport.probeRunners(), sessions.refreshRunners()])
        probe.set({ state: 'done', candidates })
        return candidates
      } catch (e) {
        probe.set({ state: 'error', detail: e instanceof Error ? e.message : String(e) })
        throw e
      }
    },
    ask: (args) => ask.ask(args),
    transcript: (id, options) => ask.transcript(id, options),
    askJson: <T>(args: { prompt: string; schema: Record<string, unknown> }) => ask.askJson<T>(args).then((r) => r.value),
    onToolDone(name, handler: (event: ToolDone) => void) {
      return sessions.onToolFinished((event) => {
        if (event.source === 'host' && event.name === name) handler(event)
      })
    },
    openSettings: deps.openSettings ?? (() => Promise.reject(Object.assign(new Error('settings_unavailable'), { code: 'settings_unavailable' }))),
    dispose() {
      stopTarget()
      if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', onVisible)
      if (typeof window !== 'undefined') window.removeEventListener('focus', onVisible)
      sessions.dispose()
      target.dispose?.()
    },
  }
}

/** Registered runners against what probing this computer found. */
export function runnerStatuses(runners: readonly Runner[], options: ReturnType<typeof toRunnerOptions>, probe: Probe): RunnerStatus[] {
  return options.map((option, i) => {
    const runner = runners[i]!
    if (probe.state === 'idle') return { ...option, state: 'ready' }
    if (probe.state === 'probing') return { ...option, state: 'probing' }
    if (probe.state === 'error') return { ...option, state: 'error', detail: probe.detail }
    // By type; for an HTTP runner also by address when the list told us one (the masked list does not).
    const found = probe.candidates.find((c) => {
      if (c.kind !== runner.kind || c.type !== runner.type) return false
      return runner.kind === 'cli' || c.kind === 'cli' || !runner.baseUrl || c.baseUrl === runner.baseUrl
    })
    if (!found) return { ...option, state: 'missing' }
    const version = found.kind === 'cli' ? found.versionOutput?.split('\n')[0]?.trim() : undefined
    return { ...option, state: 'ready', ...(version ? { version } : {}) }
  })
}

function toWorkspaceView(w: WorkspaceFolder): WorkspaceFolderView {
  const label = w.root?.split(/[\\/]/).filter(Boolean).pop()
  return {
    id: w.workspaceId,
    key: w.key,
    hasRoot: w.hasRoot,
    ...(label ? { label } : {}),
    ...(w.defaultRunnerId ? { defaultAccountId: w.defaultRunnerId } : {}),
    ...(w.defaultModel ? { defaultModel: w.defaultModel } : {}),
    ...(w.defaultEffort ? { defaultEffort: w.defaultEffort } : {}),
  }
}

async function base64(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer())
  let binary = ''
  // Chunked: `String.fromCharCode(...bytes)` blows the argument limit on anything sizeable.
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return btoa(binary)
}
