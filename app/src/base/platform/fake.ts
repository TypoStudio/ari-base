// In-memory implementation. Imported only by gallery/tests; all data is deliberately fictional.
import { createFakeAgent } from '@ari/agent-ui/fake'
import type { AgentSide, ReadableStore, RunnerStatus } from '@ari/agent-ui'
import type {
  AppApi,
  Account,
  AgentSettingsView,
  ConfirmView,
  SettingsView,
  SignInEvent,
  StandaloneView,
  UpdateStatusView,
} from './api'
import { BUNDLED_ORIGIN } from './api'
import type { Note, NotePatch } from '../../notes/api'
// `no-runner`: as `ready`, but no runner is set up yet (the first-run guide shows).
export type FakeState =
  | 'ready'
  | 'empty'
  | 'no-runner'
  | 'error'
  | 'storage-lost'
  | 'installing'
  | 'running'
  | 'expired'
export function createFakeApi(options: { lang?: 'ko' | 'en'; state?: FakeState; stepMs?: number } = {}) {
  const ko = options.lang !== 'en'
  const state = options.state ?? 'ready'
  const copy = <T>(v: T): T => structuredClone(v)
  let serial = 0
  let servers =
    state === 'empty' ? [] : [{ url: 'https://demo.example', confirmed: true, lastUsedAt: 1, label: 'Demo' }]
  let settings: SettingsView = {
    appVersion: '0.0.0',
    buildId: 'preview',
    deviceName: 'Desktop',
    installId: null,
    loopbackPort: null,
    protectedStoreUnavailable: state === 'storage-lost',
    autostart: false,
    keepWindowLogins: true,
    startInTray: false,
    updateAddress: '',
    deployments:
      state === 'empty'
        ? []
        : [
            {
              deploymentId: BUNDLED_ORIGIN,
              label: __BRAND__.productName,
              addedAt: '2026-11-18',
              status: 'connected',
              statusLabel: '',
            },
          ],
  }
  const agents: AgentSettingsView = {
    accounts:
      state === 'empty'
        ? []
        : [
            {
              id: 'run_preview',
              provider: 'openai-compat',
              kind: 'http',
              label: ko ? '개발용 계정' : 'Development account',
              billing: 'metered',
              models: ['example-model'],
              endpoint: 'https://api.example/v1',
              hasCredential: true,
              signedIn: true,
              limited: state === 'expired',
              prices: { 'example-model': { inPerMTok: 1, outPerMTok: 2 } },
            },
          ],
    detected: [],
    roles: {},
    folders: [],
    session: { idleTimeoutMin: 30, connectMcp: true, mcpConfigured: true },
  }
  let updates: UpdateStatusView = {
    appVersion: '0.0.0',
    uiBuild: 0,
    uiDownloaded: false,
    checking: false,
    checkedAt: null,
    app: { state: 'notChecked' },
    ui: { state: 'notChecked' },
  }
  let standalone: StandaloneView = {
    installed: ['ready', 'running', 'error'].includes(state),
    version: '0.0.0',
    status:
      state === 'running'
        ? { state: 'running', origin: 'http://127.0.0.1:23456', version: '0.0.0' }
        : state === 'error'
          ? {
              state: 'failed',
              code: 'OFFLINE',
              message: ko ? '서버를 시작하지 못했습니다.' : 'The server could not start.',
            }
          : { state: 'stopped' },
    installing: state === 'installing',
    progress: state === 'installing' ? { phase: 'downloading', done: 40, total: 100 } : null,
    packageDir: 'standalone/package',
    dataDir: 'standalone/data',
    dataExists: true,
    localInstall: true,
    deleting: false,
    lastFailure: null,
    release: { state: 'available', latestVersion: '0.0.1', downloadSize: null, compatible: true, notes: [] },
  }
  let question: ConfirmView | null =
    state === 'expired' || state === 'empty'
      ? null
      : {
          id: 7,
          deploymentId: BUNDLED_ORIGIN,
          summary: ko ? '이 대화의 권한을 높이시겠습니까?' : 'Allow more access for this conversation?',
          isElevation: true,
          detail: ko
            ? '대화\tconv_demo\n작업 폴더\twork/example\n모드\tbypassPermissions\n\n이 허용은 표시된 대화와 작업 폴더에만 적용됩니다.'
            : 'Conversation\tconv_demo\nWork folder\twork/example\nMode\tbypassPermissions\n\nThis permission applies only to the conversation and folder shown here.',
        }
  let logs =
    state === 'empty'
      ? []
      : [
          { at: 1805500800000, text: ko ? '앱 자체 화면이 연결되었습니다.' : 'Bundled page connected.' },
          { at: 1805500801000, text: ko ? '로컬 에이전트를 감지했습니다.' : 'Local runner detected.' },
        ]
  const signInListeners = new Set<(event: SignInEvent) => void>()
  const calls: { name: string; args?: unknown }[] = []
  const record = (name: string, args?: unknown) => calls.push({ name, args })
  const check = () => {
    if (state === 'error') throw new Error('connection_unavailable')
  }
  // Each CLI agent's environment: the names are read back, the values never.
  const envs: Record<string, Record<string, string>> = {}
  const envOf = (id: string) => (account(id).kind === 'cli' ? (envs[id] ??= {}) : {})
  const account = (id: string) => {
    const a = agents.accounts.find((a) => a.id === id)
    if (!a) throw new Error('account_not_found')
    return a
  }
  // The notes sample's store, with the same rules as `src-tauri/src/notes`: pinned first, then the
  // last edited; search over title and body, every word, any case.
  const minute = 60_000
  const now = Date.now()
  const seed = (id: string, title: string, body: string, ago: number, pinned = false): Note => ({
    id,
    title,
    body,
    pinned,
    createdAt: now - ago - 7 * minute,
    updatedAt: now - ago,
  })
  let notes: Note[] =
    state === 'empty'
      ? []
      : ko
        ? [
            seed('note_1', '장 볼 것', '- 우유\n- 달걀\n- 사과\n', 1440 * minute),
            seed('note_2', '다음 주 발표 준비', SAMPLE_TALK_KO, 5 * minute),
            seed('note_3', '읽을 책', '1. 『작별하지 않는다』\n2. *The Pragmatic Programmer*\n', 300 * minute, true),
            seed('note_4', '여행 계획', '## 부산\n\n- [x] 기차표\n- [ ] 숙소\n\n> 바다 보이는 곳이면 좋겠다.\n', 2880 * minute),
          ]
        : [
            seed('note_1', 'Groceries', '- Milk\n- Eggs\n- Apples\n', 1440 * minute),
            seed('note_2', 'Prepare next week’s talk', SAMPLE_TALK_EN, 5 * minute),
            seed('note_3', 'Reading list', '1. *The Pragmatic Programmer*\n2. _A Philosophy of Software Design_\n', 300 * minute, true),
            seed('note_4', 'Trip to Busan', '## Busan\n\n- [x] Train tickets\n- [ ] Hotel\n\n> Somewhere with a view of the sea.\n', 2880 * minute),
          ]
  const ordered = () => [...notes].sort((x, y) => Number(y.pinned) - Number(x.pinned) || y.updatedAt - x.updatedAt)
  // As the Rust excerpt: the Markdown's marks out, one line of text.
  const excerpt = (body: string) => {
    const text = body
      .split('\n')
      .map((l) => l.trim().replace(/^[#>*+\- ]+/, '').replace(/^\[[ xX]\] /, ''))
      .filter((l) => l && !l.startsWith('```') && !l.startsWith('~~~') && !l.startsWith('|'))
      .join(' ')
      .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
      .replace(/[*`~[\]]/g, '')
      .split(/\s+/)
      .map((word) => word.replace(/^_+|_+$/g, ''))
      .join(' ')
    return [...text].length > 140 ? `${[...text].slice(0, 140).join('')}…` : text
  }
  const summaryOf = ({ body, ...rest }: Note) => ({ ...rest, excerpt: excerpt(body) })
  const valid = (title: string, body: string) => {
    if (!title.trim() || [...title].length > 200 || [...body].length > 100_000) throw new Error('invalid_note')
  }
  const findNote = (id: string) => {
    const note = notes.find((n) => n.id === id)
    if (!note) throw new Error('not_found')
    return note
  }
  const addNote = (input: { title?: unknown; body?: unknown }): Note => {
    const title = typeof input.title === 'string' ? input.title : ''
    const body = typeof input.body === 'string' ? input.body : ''
    valid(title, body)
    const at = Date.now()
    const note: Note = { id: `note_${++serial + 100}`, title, body, pinned: false, createdAt: at, updatedAt: at }
    notes = [note, ...notes]
    return note
  }
  const updateNote = (id: string, patch: NotePatch): Note => {
    const note = findNote(id)
    const title = patch.title ?? note.title
    const body = patch.body ?? note.body
    valid(title, body)
    const edited = title !== note.title || body !== note.body
    Object.assign(note, { title, body, pinned: patch.pinned ?? note.pinned })
    if (edited) note.updatedAt = Math.max(Date.now(), note.updatedAt + 1)
    return note
  }
  const base = createFakeAgent({
    lang: options.lang,
    inApp: true,
    seed: state !== 'empty',
    workspaces: [{ id: 'wks_example', key: 'example', label: 'example', hasRoot: true }],
    stepMs: options.stepMs ?? 35,
    // What a runner reaches through the app's tool host: the same store as the notes window.
    // An agent's tool changed the notes: the app tells the memo window, as Rust does (`app-notes-changed`).
    tools: {
      add_note: async (args) => {
        const id = addNote(args).id
        window.dispatchEvent(new Event('app-notes-changed'))
        return { id }
      },
      // As the app's own tools answer (`notes/tools.rs`): the note under `note`.
      read_note: async (args) => {
        const { chatId: _, ...note } = findNote(String(args.id))
        return { note: copy(note) }
      },
      update_note: async (args) => {
        const { chatId: _, ...note } = copy(updateNote(String(args.id), { body: String(args.body) }))
        window.dispatchEvent(new Event('app-notes-changed'))
        return { note }
      },
    },
  })
  // Runners: the pretend ones, or none until `connectRunner` (a runner set up in settings).
  let connected = state !== 'no-runner'
  const runnerListeners = new Set<() => void>()
  let runnerList: readonly RunnerStatus[] = connected ? base.runners.getSnapshot() : []
  const setRunners = (list: readonly RunnerStatus[]) => {
    runnerList = list
    for (const l of [...runnerListeners]) l()
  }
  base.runners.subscribe(() => connected && setRunners(base.runners.getSnapshot()))
  const runners: ReadableStore<readonly RunnerStatus[]> = {
    subscribe: (l) => {
      runnerListeners.add(l)
      return () => void runnerListeners.delete(l)
    },
    getSnapshot: () => runnerList,
  }
  const agent: AgentSide = {
    ...base,
    runners,
    probeRunners: async () => (connected ? base.probeRunners() : []),
    // The folders registered here too (`registerFolder`), as `workspace.list` answers them.
    listWorkspaces: async () => [...(await base.listWorkspaces()), ...copy(agents.folders)],
    openSettings: () => api.openWindow('settings'),
  }
  const api: AppApi = {
    storageResetAvailable: true,
    origin: BUNDLED_ORIGIN,
    agent,
    boot: async () => {
      record('boot')
    },
    listServers: async () => {
      check()
      return copy(servers)
    },
    probeServer: async (value) => {
      check()
      const u = new URL(value)
      if (!['https:', 'http:'].includes(u.protocol) || u.username || u.password) throw new Error('invalid_url')
      return u.origin
    },
    openServer: async (url, tabbed) => {
      check()
      record('openServer', { url, tabbed })
      if (!servers.some((s) => s.url === url)) servers.push({ url, confirmed: true, lastUsedAt: Date.now(), label: '' })
    },
    removeServer: async (url) => {
      servers = servers.filter((s) => s.url !== url)
      return copy(servers)
    },
    pickerError: async () => null,
    openStandalone: async () => {
      record('openStandalone')
    },
    getCapabilities: async () => ({
      protocolVersions: [2],
      features: { session: 'direct', accounts: 'native', tools: 'direct' },
    }),
    getMetrics: async () => ({
      takenAtMs: Date.now(),
      deployments: [{ deploymentId: BUNDLED_ORIGIN, commandsRelayedTotal: 0 }],
    }),
    getSettings: async () => {
      check()
      return copy(settings)
    },
    setDeviceName: async (name) => (settings.deviceName = name.trim()),
    setAutostart: async (v) => (settings.autostart = v),
    setKeepLogins: async (v) => (settings.keepWindowLogins = v),
    setStartInTray: async (v) => (settings.startInTray = v),
    setUpdateAddress: async (v) => {
      if (v && new URL(v).protocol !== 'https:') throw new Error('invalid_url')
      return (settings.updateAddress = v)
    },
    pauseOrigin: async (origin, paused) => {
      const row = settings.deployments.find((d) => d.deploymentId === origin)
      if (!row) throw new Error('origin_not_found')
      row.status = paused ? 'paused' : 'connected'
      return copy(row)
    },
    removeOrigin: async (origin) => {
      settings.deployments = settings.deployments.filter((d) => d.deploymentId !== origin)
    },
    setOriginLabel: async (origin, label) => {
      const row = settings.deployments.find((d) => d.deploymentId === origin)
      if (!row) throw new Error('origin_not_found')
      row.label = label
      return copy(row)
    },
    getUpdates: async () => copy(updates),
    checkUpdates: async () => {
      check()
      updates = {
        ...updates,
        checkedAt: new Date().toISOString(),
        app: { state: 'available', version: '0.0.1', notes: null, source: 'Preview' },
        ui: { state: 'ready', build: 1 },
      }
    },
    installAppUpdate: async () => {
      record('installAppUpdate')
    },
    restartUi: async () => {
      record('restartUi')
    },
    resetStorage: async () => {
      record('resetStorage')
      settings.protectedStoreUnavailable = false
    },
    getAgentSettings: async () => {
      check()
      return copy(agents)
    },
    addAccount: async (input) => {
      check()
      const cli = ['claude', 'codex', 'gemini'].includes(input.provider)
      const a: Account = {
        id: `run_${++serial}`,
        label: input.name,
        provider: input.provider,
        kind: cli ? 'cli' : 'http',
        billing: cli ? 'subscription' : input.credential ? 'metered' : 'local',
        models: [],
        endpoint: input.endpoint,
        hasCredential: !!input.credential,
        managed: cli,
        signedIn: !cli,
        ...(cli ? { protocol: 'stream-json' as const } : {}),
        prices: {},
        // As the app derives it: tools are switched on only for the servers it cannot ask.
        ...(cli
          ? {}
          : {
              tools: ['ollama', 'lmstudio'].includes(input.provider)
                ? ('per-model' as const)
                : input.provider === 'anthropic' && (input.endpoint ?? 'https://api.anthropic.com').startsWith('https://api.anthropic.com')
                  ? ('always' as const)
                  : ('none' as const),
            }),
      }
      agents.accounts.push(a)
      record('addAccount', { provider: input.provider, name: input.name })
      return copy(a)
    },
    signIn: async (id) => {
      check()
      const a = account(id)
      for (const f of signInListeners)
        f({ accountId: id, state: 'running', text: ko ? '브라우저에서 로그인하십시오.' : 'Sign in in your browser.' })
      a.signedIn = true
      for (const f of signInListeners)
        f({ accountId: id, state: 'done', text: ko ? '로그인이 끝났습니다.' : 'Signed in.' })
    },
    cancelSignIn: async (id) => {
      record('cancelSignIn', id)
    },
    onSignIn: async (f) => {
      signInListeners.add(f)
      return () => {
        signInListeners.delete(f)
      }
    },
    accountStatus: async (id) => copy(account(id)),
    removeAccount: async (id) => {
      agents.accounts = agents.accounts.filter((a) => a.id !== id)
    },
    setAccountTools: async (id, tools) => {
      account(id).tools = tools === 'on' ? 'opt-in' : 'none'
      record('setAccountTools', { id, tools })
    },
    setAccountPrices: async (id, prices) => {
      account(id).prices = copy(prices)
      record('setAccountPrices', { id, prices })
    },
    accountModels: async (id) => {
      const a = account(id)
      return a.provider === 'claude' ? ['fable', 'opus', 'sonnet', 'haiku'] : a.kind === 'http' ? ['qwen3', 'llama3.3'] : []
    },
    setAccountModels: async (id, models) => {
      account(id).models = [...models]
      record('setAccountModels', { id, models })
    },
    setAccountDefaults: async (id, defaults) => {
      const a = account(id)
      a.defaultEffort = defaults.effort || undefined
      a.defaultMode = defaults.mode || undefined
      record('setAccountDefaults', { id, ...defaults })
    },
    accountEnv: async (id) => Object.keys(envOf(id)).sort(),
    setAccountEnv: async (id, env) => {
      const old = envOf(id)
      const next: Record<string, string> = {}
      for (const e of env) {
        const value = e.value ?? old[e.name]
        if (value === undefined) throw Object.assign(new Error(`${e.name} needs a value`), { code: 'ACCOUNT_REJECTED' })
        next[e.name] = value
      }
      envs[id] = next
      account(id).envCount = env.length
      // Names only: a value never leaves the app, and the record is what a test reads.
      record('setAccountEnv', { id, env: env.map((e) => ({ name: e.name, set: e.value !== undefined })) })
    },
    accountUsage: async () =>
      agents.accounts.map((a) => ({
        accountId: a.id,
        model: a.models[0] ?? 'example-model',
        day: '2026-11-18',
        input: 12000,
        output: 2400,
      })),
    adoptRunner: async (key) => {
      const d = agents.detected.find((d) => d.key === key)
      if (!d) throw new Error('runner_not_found')
      const added = await api.addAccount({ provider: d.provider as 'ollama', name: d.name, endpoint: d.baseUrl })
      d.registered = true
      account(added.id).models = d.models?.length ? [...d.models] : await api.accountModels(added.id)
      return added.id
    },
    pickDefaultFolder: async () => {
      agents.session.defaultFolderLabel = 'example'
      record('pickDefaultFolder')
    },
    clearDefaultFolder: async () => {
      delete agents.session.defaultFolderLabel
    },
    detectRunners: async () => {
      check()
      agents.detected = [
        {
          key: 'ollama',
          name: 'Ollama',
          provider: 'ollama',
          kind: 'http',
          baseUrl: 'http://localhost:11434/v1',
          models: ['demo-model'],
        },
        {
          key: 'http:openai-compat:http://127.0.0.1:8317/v1',
          name: 'Local API proxy (127.0.0.1:8317)',
          provider: 'openai-compat',
          kind: 'http',
          baseUrl: 'http://127.0.0.1:8317/v1',
          models: [],
          needsKey: true,
        },
      ]
      record('detectRunners')
      return copy(agents.detected)
    },
    testAccount: async (id) => {
      const a = account(id)
      a.models = ['demo-model']
      a.test = { state: 'done', ok: true, detail: ko ? '연결을 확인했습니다.' : 'Connection verified.' }
      record('testAccount', id)
      return copy(a.test)
    },
    setRole: async (role, value) => {
      agents.roles[role] = copy(value)
    },
    setSession: async (patch) => {
      agents.session = { ...agents.session, ...patch }
    },
    registerFolder: async (key) => {
      const old = agents.folders.find((f) => f.key === key)
      if (old) return copy(old)
      const f = { id: `wks_${++serial}`, key, label: key, hasRoot: true }
      agents.folders.push(f)
      record('registerFolder', { origin: BUNDLED_ORIGIN, key })
      return copy(f)
    },
    updateFolder: async (id, patch) => {
      // As `workspace.set-defaults`: an absent field keeps what is stored, '' clears it.
      const merged = (f: (typeof agents.folders)[number]) =>
        Object.fromEntries(Object.entries({ ...f, ...patch }).filter(([, v]) => v !== '')) as unknown as typeof f
      agents.folders = agents.folders.map((f) => (f.id === id ? merged(f) : f))
    },
    removeFolder: async (id) => {
      agents.folders = agents.folders.filter((f) => f.id !== id)
    },
    logsRecent: async () => {
      check()
      return copy(logs)
    },
    logsClear: async () => {
      logs = []
      record('logsClear')
    },
    copyText: async (text) => {
      record('copyText', text)
    },
    confirmPending: async () => {
      check()
      return copy(question)
    },
    confirmAnswer: async (id, approved) => {
      check()
      if (question?.id !== id) return
      record('confirmAnswer', { id, approved })
      question = null
    },
    standaloneStatus: async () => copy(standalone),
    standaloneInstallLatest: async () => {
      check()
      standalone = {
        ...standalone,
        installed: true,
        installing: false,
        version: '0.0.1',
        progress: null,
        release: { ...standalone.release, state: 'latest' },
      }
      return copy(standalone)
    },
    standaloneInstallLocal: async (archivePath) => {
      record('standaloneInstallLocal', archivePath)
      return api.standaloneInstallLatest()
    },
    standaloneCheckUpdate: async () => {
      check()
      return copy(standalone)
    },
    standaloneCancelInstall: async () => {
      standalone.installing = false
      standalone.progress = null
    },
    standaloneStart: async () => {
      check()
      if (!standalone.installed) throw new Error('not_installed')
      standalone.status = { state: 'running', origin: 'http://127.0.0.1:23456', version: standalone.version! }
      record('standaloneStart')
      return copy(standalone)
    },
    standaloneStop: async () => {
      standalone.status = { state: 'stopped' }
      record('standaloneStop')
      return copy(standalone)
    },
    standaloneOpen: async () => {
      record('standaloneOpen')
    },
    standaloneReveal: async () => {
      record('standaloneReveal')
    },
    standaloneDeleteData: async () => {
      standalone.dataExists = false
      record('standaloneDeleteData')
      return copy(standalone)
    },
    standaloneDeletePackage: async () => {
      standalone.installed = false
      standalone.status = { state: 'stopped' }
      record('standaloneDeletePackage')
      return copy(standalone)
    },
    openLink: async (url) => {
      record('openLink', url)
    },
    openWindow: async (window, options) => {
      record('openWindow', { window, ...options })
    },
    listNotes: async (query) => {
      check()
      const words = (query ?? '').toLowerCase().split(/\s+/).filter(Boolean)
      const hit = (n: Note) => words.every((w) => n.title.toLowerCase().includes(w) || n.body.toLowerCase().includes(w))
      record('listNotes', query)
      return copy(ordered().filter(hit).map(summaryOf))
    },
    getNote: async (id) => {
      check()
      return copy(findNote(id))
    },
    addNote: async (input) => {
      check()
      return copy(addNote(input))
    },
    updateNote: async (id, patch) => {
      check()
      const note = updateNote(id, patch)
      record('updateNote', { id, ...patch })
      return copy(note)
    },
    setNoteChat: async (id, chatId, replace) => {
      check()
      const note = findNote(id)
      // The first id stays, as in the app's store, unless the screen replaces it.
      if (replace) note.chatId = chatId
      else note.chatId ??= chatId
      record('setNoteChat', replace ? { id, chatId, replace } : { id, chatId })
      return copy(note)
    },
    // No window to grow here.
    growChatWindow: async () => {},
    // As the app does it: the chat window's page is handed the call — at its start, and as an event when it is open.
    // A retarget opens nothing: a chat page already handed a call hears it as an event marked
    // `retarget`, and takes it only while it shows that subject.
    openChat: async (chat, retarget = false) => {
      record('openChat', retarget ? { ...chat, retarget: true } : chat)
      if (retarget) {
        if (window.__APP_CHAT__ !== undefined) window.dispatchEvent(new CustomEvent('app-chat', { detail: { ...copy(chat), retarget: true } }))
        return
      }
      window.__APP_CHAT__ = copy(chat)
      window.dispatchEvent(new CustomEvent('app-chat', { detail: copy(chat) }))
    },
    deleteNote: async (id) => {
      const before = notes.length
      notes = notes.filter((n) => n.id !== id)
      record('deleteNote', id)
      return notes.length < before
    },
    runnerStatus: async () => {
      const found = await agent.probeRunners()
      const first = found[0]
      const keyed = first?.kind === 'http' && found.every((c) => c.kind === 'http' && c.needsKey)
      return { usable: connected, needsKey: keyed ? first.displayName : null }
    },
    closeRunnerGuide: async () => {
      record('closeRunnerGuide')
    },
  }
  return {
    api,
    calls,
    replaceQuestion: (q: ConfirmView | null) => {
      question = copy(q)
    },
    appendLog: (text: string) => logs.push({ at: Date.now(), text }),
    /** A runner was set up in settings: the pretend runners appear. */
    connectRunner: () => {
      connected = true
      setRunners(base.runners.getSnapshot())
    },
  }
}

const SAMPLE_TALK_EN = `# Next week’s talk

Ten slides, one demo, **time for questions**.

## Outline

1. Why a desktop app
2. What the app owns
   - its data, sealed
   - its own windows
3. Demo

- [x] Book the room
- [ ] Rehearse the demo

| Part | Minutes |
|:-----|-------:|
| Talk | 20 |
| Q&A  | 10 |

\`\`\`ts
const minutes = slides.length * 2
\`\`\`

See [the manual](https://example.com/manual) for the details.
`

const SAMPLE_TALK_KO = `# 다음 주 발표

슬라이드 열 장, 데모 하나, **질문 받을 시간**.

## 순서

1. 왜 데스크톱 앱인가
2. 앱이 가진 것
   - 봉인된 데이터
   - 자기 창
3. 데모

- [x] 발표실 예약
- [ ] 데모 연습

| 순서 | 분 |
|:-----|---:|
| 발표 | 20 |
| 질문 | 10 |

\`\`\`ts
const minutes = slides.length * 2
\`\`\`

자세한 내용은 [설명서](https://example.com/manual)를 보십시오.
`
