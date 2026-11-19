// A pretend agent, in memory: sessions that stream replies, a write tool behind a permission prompt,
// runners that probe, and askJson answers made up from the prompt. For tests and for clicking through
// in a plain browser (`@ari/agent-ui/fake`); a host's default build never imports it. It calls the
// host's real functions through `tools` — a real runner would call the same service through /api/mcp.
// Moved here from web/src/agent/fake.ts in P5, so the app's own screens can use it too.
import type { ChatSessionView, PermissionRequestView, SentAttachmentView, SessionSummary, TimelineItem, WorkspaceFolderView } from '../types'
import type { TranscriptTurn } from '@ari/agent-client'
import type { AgentSide, ConversationView, JsonSchema, ReadableStore, RunnerStatus, StartConversation, TargetView, ToolDone } from './agentSide'

export interface FakeAgentOptions {
  inApp?: boolean
  lang?: 'ko' | 'en'
  /** Pause between streamed pieces. 0 in tests. */
  stepMs?: number
  /**
   * What the agent can call. A call to a tool that is here first asks for permission — `add_note`,
   * and `update_note` (after `read_note`, which does not ask) in a conversation about a note.
   */
  tools?: Record<string, (args: Record<string, unknown>) => Promise<unknown>>
  /** Start with two finished conversations, so the dashboard has something to count. */
  seed?: boolean
  /** This origin's workspaces, for a folder picker. */
  workspaces?: WorkspaceFolderView[]
}

class Box<T> implements ReadableStore<T> {
  private listeners = new Set<() => void>()
  constructor(private value: T) {}
  subscribe = (l: () => void) => {
    this.listeners.add(l)
    return () => void this.listeners.delete(l)
  }
  getSnapshot = () => this.value
  set(value: T) {
    this.value = value
    for (const l of [...this.listeners]) l()
  }
}

interface Live {
  createdAt: number
  lastActivityAt: number
  stopped: boolean
  decide?: (optionId: string) => void
  pendingId?: string
}

const RUNNERS: RunnerStatus[] = [
  { id: 'claude', name: 'Claude Code', models: ['sonnet', 'opus'], protocol: 'stream-json', state: 'ready', version: '2.4.1' },
  { id: 'codex', name: 'Codex', models: ['gpt-5.5'], protocol: 'app-server', state: 'ready', version: '0.98.0' },
  { id: 'gemini', name: 'Gemini CLI', models: [], protocol: 'acp', state: 'missing', detail: 'gemini: command not found' },
]

const wantsNote = (text: string) => /note|메모|저장|save|add|추가/i.test(text)
const wantsEdit = (text: string) => /고쳐|고치|수정|바꿔|다듬|rewrite|revise|fix|edit|change/i.test(text)

export function createFakeAgent(opts: FakeAgentOptions = {}): AgentSide {
  const ko = (opts.lang ?? 'ko') === 'ko'
  const stepMs = opts.stepMs ?? 60
  const tools = opts.tools ?? {}
  const pause = (n = 1) => new Promise<void>((r) => setTimeout(r, stepMs * n))
  const sessions = new Box<readonly SessionSummary[]>([])
  const runners = new Box<readonly RunnerStatus[]>(RUNNERS)
  const live = new Map<string, Live>()
  const views = new Map<string, Box<ConversationView | null>>()
  const viewOf = (id: string) => views.get(id) ?? views.set(id, new Box<ConversationView | null>(null)).get(id)!
  const toolHandlers = new Set<{ name: string; handler: (e: ToolDone) => void }>()
  let counter = 0
  const nextKey = () => `k${++counter}`

  const summaries = () =>
    sessions.set(
      [...live.entries()].flatMap(([id, l]): SessionSummary[] => {
        const v = viewOf(id).getSnapshot()
        if (!v) return []
        const s = v.session
        return [{ id, title: s.title, context: s.context, status: s.status, createdAt: l.createdAt, lastActivityAt: l.lastActivityAt, pendingPermissions: v.permissions.length, runnerName: 'Claude Code', model: s.model }]
      }),
    )

  function update(id: string, change: (v: ConversationView) => Omit<Partial<ConversationView>, 'session'> & { session?: Partial<ChatSessionView> }) {
    const l = live.get(id)
    const v = viewOf(id).getSnapshot()
    if (!l || !v) return
    const next = change(v)
    viewOf(id).set({ ...v, ...next, session: { ...v.session, ...next.session } })
    l.lastActivityAt = Date.now()
    summaries()
  }
  const push = (id: string, ...items: TimelineItem[]) => update(id, (v) => ({ items: [...v.items, ...items] }))
  const replace = (id: string, key: string, item: TimelineItem) => update(id, (v) => ({ items: v.items.map((i) => (i.key === key ? item : i)) }))

  function create(id: string, args: StartConversation, status: ChatSessionView['status'], at = Date.now()) {
    const runner = RUNNERS.find((r) => r.id === args.runnerId) ?? RUNNERS[0]!
    const session: ChatSessionView = {
      id,
      title: args.context?.title,
      context: args.context,
      status,
      runnerId: runner.id,
      model: args.model ?? runner.models[0] ?? '',
      protocol: runner.protocol ?? 'stream-json',
      ...(args.permissionMode ? { permissionMode: args.permissionMode } : {}),
    }
    live.set(id, { createdAt: at, lastActivityAt: at, stopped: false })
    viewOf(id).set({ session, items: [], permissions: [] })
  }

  async function stream(id: string, text: string) {
    const key = nextKey()
    const words = text.split(/(?<= )/)
    let shown = ''
    for (const [i, w] of words.entries()) {
      shown += w
      const done = i === words.length - 1
      if (i === 0) push(id, { kind: 'assistant', key, text: shown, streaming: !done })
      else replace(id, key, { kind: 'assistant', key, text: shown, streaming: !done })
      if (done) return
      await pause()
      if (live.get(id)?.stopped) return replace(id, key, { kind: 'assistant', key, text: shown, streaming: false })
    }
  }

  const addNoteWithPermission = (id: string, title: string) =>
    callWithPermission(id, 'add_note', { title, body: ko ? '대화 중에 에이전트가 남긴 메모입니다.' : 'Left by the agent during a conversation.' })

  /**
   * The note the conversation is about, rewritten: the line the user pointed at (the quote leading
   * their message) is set in bold, or a line is added at the end when there is none to find.
   */
  async function reviseNote(id: string, noteId: string, text: string) {
    const read = (await tools.read_note!({ id: noteId })) as { note?: { body?: unknown } }
    const body = typeof read.note?.body === 'string' ? read.note.body : ''
    const line = /^> (.+)$/m.exec(text)?.[1]?.trim()
    const lines = body.split('\n')
    const at = line ? lines.findIndex((l) => l.includes(line)) : -1
    if (at >= 0) lines[at] = lines[at]!.replace(line!, `**${line}**`)
    else lines.push(ko ? '에이전트가 더한 줄입니다.' : 'A line the agent added.')
    return callWithPermission(id, 'update_note', { id: noteId, body: lines.join('\n') })
  }

  async function callWithPermission(id: string, name: string, args: Record<string, unknown>) {
    const key = nextKey()
    push(id, { kind: 'tool', key, name, input: args })
    const request: PermissionRequestView = {
      id: `perm-${key}`,
      toolName: name,
      title: name,
      input: args,
      options: [
        { id: 'allow_once', label: ko ? '이번만 허용' : 'Allow once', kind: 'allow_once' },
        { id: 'reject_once', label: ko ? '거절' : 'Reject', kind: 'reject_once' },
      ],
    }
    const l = live.get(id)!
    const choice = await new Promise<string>((resolve) => {
      l.decide = resolve
      l.pendingId = request.id
      update(id, (v) => ({ permissions: [...v.permissions, request] }))
    })
    l.decide = undefined
    l.pendingId = undefined
    update(id, (v) => ({ permissions: v.permissions.filter((p) => p.id !== request.id) }))
    const started = Date.now()
    let event: ToolDone
    if (choice !== 'allow_once') event = { sessionId: id, name, source: 'host', ok: false, result: 'The user rejected this call.' }
    else {
      try {
        event = { sessionId: id, name, source: 'host', ok: true, result: JSON.stringify(await tools[name]!(args)) }
      } catch (e) {
        event = { sessionId: id, name, source: 'host', ok: false, result: String(e) }
      }
    }
    replace(id, key, { kind: 'tool', key, name, input: args, result: event.result, resultOk: event.ok, durationMs: Date.now() - started })
    for (const h of [...toolHandlers]) if (h.name === event.name) h.handler(event)
    return event.ok
  }

  async function turn(id: string, text: string, shown?: SentAttachmentView[]) {
    const l = live.get(id)
    if (!l) throw new Error('no_session')
    l.stopped = false
    push(id, { kind: 'user', key: nextKey(), text, ...(shown?.length ? { attachments: shown } : {}) })
    update(id, () => ({ session: { status: 'running', awaitingReply: true, turnStartedAt: Date.now() } }))
    void (async () => {
      await pause(3)
      update(id, () => ({ session: { awaitingReply: false } }))
      const context = viewOf(id).getSnapshot()?.session.context
      const about = context?.title
      if (context?.kind === 'note' && wantsEdit(text) && tools.read_note && tools.update_note) {
        await stream(id, ko ? '메모를 읽고 고치겠습니다.' : "I'll read the note and change it.")
        const saved = !l.stopped && (await reviseNote(id, context.id, text))
        if (!l.stopped) await stream(id, saved ? (ko ? '메모를 고쳤습니다.' : 'The note is changed.') : ko ? '메모는 고치지 않았습니다.' : 'I did not change the note.')
      } else if (wantsNote(text) && tools.add_note) {
        await stream(id, ko ? '좋습니다. 이어서 할 일을 메모로 남기겠습니다.' : "Sure. I'll leave a follow-up note.")
        const saved = !l.stopped && (await addNoteWithPermission(id, about ? (ko ? `후속: ${about}` : `Follow-up: ${about}`) : ko ? '새 메모' : 'New note'))
        if (!l.stopped) await stream(id, saved ? (ko ? '메모를 저장했습니다.' : 'The note is saved.') : ko ? '메모는 저장하지 않았습니다.' : 'I did not save the note.')
      } else {
        await stream(id, about ? (ko ? `"${about}" 메모에 대해 말씀하셨습니다. 메모를 하나 남겨 드릴까요? "메모 남겨 줘"라고 해 주세요.` : `You asked about the note "${about}". Shall I leave a note? Say "add a note".`) : ko ? '네, 듣고 있습니다.' : "Yes, I'm listening.")
      }
      push(id, { kind: 'turnEnd', key: nextKey(), outcome: l.stopped ? 'interrupted' : 'completed' })
      const ended = viewOf(id).getSnapshot()?.session.status === 'exited'
      update(id, () => ({ session: { status: ended ? 'exited' : 'idle', awaitingReply: false, turnStartedAt: null } }))
    })()
  }

  if (opts.seed) {
    const today = new Date().setHours(9, 0, 0, 0)
    for (const [i, title] of [ko ? '이번 주 할 일 정리' : 'This week, sorted', ko ? '회의록 다듬기' : 'Meeting notes, tidied'].entries()) {
      const id = `seed-${i + 1}`
      create(id, { context: { kind: 'note', id: String(i + 1), title } }, 'exited', today - i * 86_400_000)
      push(id, { kind: 'user', key: nextKey(), text: title }, { kind: 'assistant', key: nextKey(), text: ko ? '정리했습니다.' : 'Done.' }, { kind: 'turnEnd', key: nextKey(), outcome: 'completed' })
      live.get(id)!.lastActivityAt = today - i * 86_400_000
    }
    summaries()
  }

  const target = new Box<TargetView>({ status: 'direct', metrics: null, inApp: opts.inApp ?? true })
  const known = (id: string) => {
    if (!live.has(id)) throw new Error('no_session')
  }
  let files = 0

  return {
    inApp: opts.inApp ?? true,
    target,
    reconnect: async () => target.set({ ...target.getSnapshot(), status: 'direct' }),
    sessions,
    runners,
    conversation: viewOf,
    async start(args) {
      // An id that is there already is not started again: that conversation is answered.
      if (args.conversationId && live.has(args.conversationId)) return args.conversationId
      const id = args.conversationId ?? `s${Date.now().toString(36)}${++counter}`
      create(id, args, 'idle')
      if (args.instructions) push(id, { kind: 'notice', key: nextKey(), text: (ko ? '이 대화의 지침: ' : 'Instructions for this conversation: ') + args.instructions })
      summaries()
      if (args.prompt) await turn(id, args.prompt)
      return id
    },
    send: (id, text, attachments) => turn(id, text, attachments?.shown),
    async interrupt(id) {
      const l = live.get(id)
      if (!l) return
      l.stopped = true
      l.decide?.('reject_once')
    },
    async end(id) {
      const l = live.get(id)
      if (!l) return
      l.stopped = true
      l.decide?.('reject_once')
      update(id, () => ({ session: { status: 'exited', turnStartedAt: null, awaitingReply: false } }))
    },
    async respond(id, requestId, optionId) {
      const l = live.get(id)
      // The same refusal the store-backed agent gives for a prompt that is not pending.
      if (l?.pendingId !== requestId) throw Object.assign(new Error('permission_not_found'), { rejectionCode: 'permission_not_found' })
      l.decide?.(optionId)
    },
    async resume(id, permissionMode) {
      known(id)
      update(id, () => ({ session: { status: 'idle', ...(permissionMode !== undefined ? { permissionMode } : {}) } }))
    },
    // Everything is in memory, so there is never an older page.
    loadOlder: async () => {},
    async setModel(id, model) {
      known(id)
      update(id, () => ({ session: { model } }))
    },
    async setEffort(id, effort) {
      known(id)
      update(id, () => ({ session: { effort } }))
    },
    async setMode(id, permissionMode) {
      known(id)
      update(id, () => ({ session: { permissionMode } }))
    },
    authenticate: async (id) => known(id),
    async stageFile(id, file, onProgress) {
      known(id)
      onProgress?.(file.size, file.size)
      return `att_fake${++files}`
    },
    listWorkspaces: async () => [...(opts.workspaces ?? [])],
    async probeRunners() {
      runners.set(RUNNERS.map((r) => ({ ...r, state: 'probing' })))
      await pause(4)
      runners.set(RUNNERS)
      return []
    },
    async ask({ prompt }) {
      await pause(6)
      const about = (prompt.split(/^---$/m).pop() ?? prompt).replace(/\s+/g, ' ').trim()
      return { text: (ko ? '가짜 답: ' : 'Pretend answer: ') + about.slice(0, 120) }
    },
    // The timeline read back as turns, the way the app's read routes give them: no result text.
    async transcript(id, options) {
      known(id)
      const turns: TranscriptTurn[] = []
      let answer: TranscriptTurn | null = null
      for (const item of viewOf(id).getSnapshot()?.items ?? []) {
        if (item.kind === 'user') {
          turns.push({ turnId: item.key, role: 'user', startedAtMs: 0, endedAtMs: 0, text: item.text, toolCalls: [] })
          answer = null
        } else if (item.kind === 'turnEnd') answer = null
        else if (item.kind === 'assistant' || item.kind === 'tool') {
          if (!answer) turns.push((answer = { turnId: item.key, role: 'assistant', startedAtMs: 0, text: '', toolCalls: [] }))
          if (item.kind === 'assistant') answer.text += item.text
          else answer.toolCalls.push({ name: item.name, input: item.input, ...(item.resultOk !== undefined ? { ok: item.resultOk } : {}) })
        }
      }
      const asked = options?.maxTurns
      const max = typeof asked === 'number' && Number.isFinite(asked) ? Math.max(1, Math.floor(asked)) : 500
      return { turns: turns.slice(-max), truncated: turns.length > max }
    },
    async askJson<T>({ prompt, schema }: { prompt: string; schema: JsonSchema }) {
      await pause(6)
      // The text after the last `---` line is what the answer is about.
      return madeUp(schema, prompt.split(/^---$/m).pop() ?? prompt) as T
    },
    onToolDone(name, handler) {
      const entry = { name, handler }
      toolHandlers.add(entry)
      return () => void toolHandlers.delete(entry)
    },
    openSettings: () => Promise.resolve(),
    dispose: () => {
      for (const l of live.values()) {
        l.stopped = true
        l.decide?.('reject_once')
      }
    },
  }
}

/** A value of `schema`'s shape, its strings and string arrays taken from `text`. */
function madeUp(schema: JsonSchema, text: string): unknown {
  const words = [...new Set(text.toLowerCase().match(/[\p{L}\p{N}]{2,}/gu) ?? [])]
  switch (schema.type) {
    case 'object': {
      const props = (schema.properties ?? {}) as Record<string, JsonSchema>
      return Object.fromEntries(Object.entries(props).map(([k, s]) => [k, madeUp(s, text)]))
    }
    case 'array':
      return words.slice(0, Math.min(3, Number(schema.maxItems ?? 3))).map((w) => String(madeUp((schema.items ?? {}) as JsonSchema, w)))
    case 'string': {
      const flat = text.replace(/\s+/g, ' ').trim().replace(/^#\s*/, '')
      return flat.slice(0, Number(schema.maxLength ?? 120)) || '-'
    }
    default:
      return null
  }
}
