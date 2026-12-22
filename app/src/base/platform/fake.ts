// In-memory implementation. Imported only by gallery/tests; all data is deliberately fictional.
import { createFakeAgent, type FakeAgentOptions } from '@ari/agent-ui/fake'
import type { AgentSide, ReadableStore, RunnerStatus } from '@ari/agent-ui'
import type {
  AppApi,
  Account,
  AgentSettingsView,
  ConfirmView,
  ExternalAgentsView,
  LocalModelAdded,
  LocalModelFound,
  LocalModelHub,
  LocalModelStatus,
  SettingsView,
  SetupOffer,
  SignInEvent,
  StandaloneView,
  UpdateStatusView,
} from './api'
import { BUNDLED_ORIGIN } from './api'
// `no-runner`: as `ready`, but no runner is set up yet (the first-run guide shows).
export type FakeState =
  | 'ready'
  | 'empty'
  | 'no-runner'
  | 'error'
  | 'storage-lost'
  | 'installing'
  | 'starting'
  | 'running'
  | 'expired'
export function createFakeApi(
  options: {
    lang?: 'ko' | 'en'
    state?: FakeState
    stepMs?: number
    /** The app's own part of the pretend agent: its tools, its script, its seeded subjects. */
    agent?: Pick<FakeAgentOptions, 'tools' | 'reply' | 'seed'>
  } = {},
) {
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
    buildId: 'preview',
    uiBuild: 0,
    uiDownloaded: false,
    checking: false,
    checkedAt: null,
    app: { state: 'notChecked' },
    ui: { state: 'notChecked' },
  }
  let standalone: StandaloneView = {
    installed: ['ready', 'starting', 'running', 'error'].includes(state),
    version: '0.0.0',
    status:
      state === 'running'
        ? { state: 'running', origin: 'http://127.0.0.1:23456', version: '0.0.0' }
        : state === 'starting'
          ? { state: 'starting', stage: 'data-init', label: { ko: '데이터 준비 중…', en: 'Preparing the data…' } }
          : state === 'error'
            ? {
                state: 'failed',
                code: 'OFFLINE',
                message: ko ? '서버를 시작하지 못했습니다.' : 'The server could not start.',
              }
            : { state: 'stopped' },
    installing: state === 'installing',
    progress: state === 'installing' ? { phase: 'downloading', done: 24_600_000, total: 61_500_000 } : null,
    packageDir: 'standalone/package',
    dataDir: 'standalone/data',
    dataExists: true,
    localInstall: true,
    deleting: false,
    lastFailure: null,
    release: { state: 'available', latestVersion: '0.0.1', downloadSize: null, compatible: true, changelog: [] },
  }
  // The built-in model: `installing` is mid-download, `running` is serving, `error` has failed,
  // `ready` has it installed, the rest have none. Tests drive it with `setLocalModel`.
  const gib = 1024 ** 3
  const localModelModels = [
    { id: 'gemma-4-e2b', label: 'Gemma 4 E2B', bytes: 3.1 * gib, minRamBytes: 8 * gib, quant: 'Q4_K_M', fits: true, recommended: false, onDisk: false },
    { id: 'gemma-4-e4b', label: 'Gemma 4 E4B', bytes: 5.1 * gib, minRamBytes: 16 * gib, quant: 'Q4_K_M', fits: true, recommended: true, onDisk: false },
  ].map((m) => ({ ...m, license: 'Apache-2.0', page: `https://huggingface.co/example/${m.id}` }))
  let localModel: LocalModelStatus = {
    supported: true,
    reason: null,
    ramBytes: 16 * gib,
    freeDiskBytes: 200 * gib,
    engine: { tag: 'b13409', license: 'MIT', installed: state === 'ready' || state === 'running' || state === 'error' },
    mlxEngine: { tag: 'ollama-v0.40.21', license: 'MIT', installed: false },
    models: localModelModels,
    selected: null,
    added: ['ready', 'running', 'error'].includes(state)
      ? [
          {
            kind: 'pinned', id: 'gemma-4-e4b', label: 'Gemma 4 E4B', bytes: 5.1 * gib, ctx: 32768, tools: 'yes', source: 'pinned', missing: false, engine: 'llama',
            server: state === 'running' ? 'running' : state === 'error' ? 'failed' : 'stopped',
            failure: state === 'error' ? (ko ? '서버를 시작하지 못했습니다.' : 'The server could not start.') : null,
            removal: 'deletes_file', arch: 'gemma4', quant: 'Q4_K_M', adapters: [],
          },
        ]
      : [],
    paused: null,
    phase:
      state === 'installing'
        ? { state: 'downloading', what: 'model', received: 2 * gib, total: 5.1 * gib }
        : state === 'running'
          ? { state: 'running' }
          : state === 'error'
            ? { state: 'failed', message: ko ? '서버를 시작하지 못했습니다.' : 'The server could not start.' }
            : state === 'ready'
              ? { state: 'ready' }
              : { state: 'absent' },
  }
  localModel.selected = localModel.added[0] ?? null
  // Found models and the Hugging Face list: nothing is listed until a call asks for it (`rescan`/`refresh`).
  const foundSeed: LocalModelFound['entries'] = [
    { id: 'f_llama', label: 'Llama 3.2 3B', source: 'lmstudio', bytes: 2 * gib, usable: true, reason: null, ctx: 8192, quant: 'Q4_K_M', engine: 'llama' },
    { id: 'f_mlx', label: 'qwen3.8:27b', source: 'ollama', bytes: 17 * gib, usable: true, reason: null, ctx: 16384, quant: 'MLX', engine: 'mlx' },
    { id: 'f_blob', label: 'qwen2.5:7b', source: 'ollama', bytes: 4.7 * gib, usable: false, reason: 'ollama_tensors', ctx: null, quant: null, engine: 'llama' },
  ]
  let found: LocalModelFound = { scanned: false, entries: [] }
  let foundSeen: LocalModelFound['entries'] = foundSeed
  const hubSeed: LocalModelHub['entries'] = [
    { id: 'h_qwen', label: 'Qwen3 4B', repo: 'example/Qwen3-4B-GGUF', publisher: 'example', bytes: 2.5 * gib, license: 'Apache-2.0', page: 'https://huggingface.co/example/Qwen3-4B-GGUF', updated: '2026-11-01', kind: 'model', quant: 'Q4_K_M', toolsHint: true, arch: 'gemma4', baseModel: null },
    { id: 'h_phi', label: 'Phi 5 Mini', repo: 'example/Phi-5-mini-GGUF', publisher: 'example', bytes: 2.2 * gib, license: 'MIT', page: 'https://huggingface.co/example/Phi-5-mini-GGUF', updated: '2026-10-20', kind: 'model', quant: 'Q5_K_M', toolsHint: null, arch: 'gemma4', baseModel: null },
    { id: 'h_lora', label: 'Gemma 4 Tone LoRA', repo: 'example/gemma4-tone-lora-GGUF', publisher: 'example', bytes: 0.2 * gib, license: 'Apache-2.0', page: 'https://huggingface.co/example/gemma4-tone-lora-GGUF', updated: '2026-11-15', kind: 'lora', quant: 'LoRA', toolsHint: null, arch: 'gemma4', baseModel: 'google/gemma-4-e4b' },
  ]
  let hubMode: 'ok' | 'empty' | 'offline' = 'ok'
  // Which model the download under way is of: a pause keeps it as `paused`.
  let downloadingId = 'gemma-4-e4b'
  let hub: LocalModelHub = { query: null, fetchedAt: null, failure: null, skipped: 0, entries: [] }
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
  // Agents on this computer: off, with Claude Code and Codex here (Codex registered from an older
  // copy of the app) and the other two not. Tests drive it with `setExternalAgents`.
  let external: ExternalAgentsView = {
    enabled: false,
    agents: [
      { agent: 'claude-code', name: 'Claude Code', status: 'not_registered' },
      { agent: 'codex', name: 'Codex', status: 'registered_elsewhere' },
      { agent: 'gemini', name: 'Gemini CLI', status: 'not_installed' },
      { agent: 'claude-desktop', name: 'Claude Desktop', status: 'not_installed' },
    ],
  }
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
  const base = createFakeAgent({
    lang: options.lang,
    inApp: true,
    seed: state !== 'empty' && (options.agent?.seed ?? true),
    workspaces: [{ id: 'wks_example', key: 'example', label: 'example', hasRoot: true }],
    stepMs: options.stepMs ?? 35,
    tools: options.agent?.tools,
    reply: options.agent?.reply,
  })
  // Runners: the pretend ones, or none until `connectRunner` (a runner set up in settings).
  let connected = state !== 'no-runner'
  // The guide window's part: what it offers (what probing finds, unless a test or the gallery sets
  // the list) and what a press on one answers.
  const setup: { offers?: SetupOffer[]; useFoundError?: unknown } = {}
  // Claude Code on the pretend computer: there when probing finds it, or once the guide window has
  // installed it.
  let claudeCodeInstalled = false
  const claudeCodeView = (found: boolean) => ({ found, installable: true, command: 'curl -fsSL https://claude.ai/install.sh | bash' })
  const claudeCodeHere = async () => claudeCodeInstalled || (await agent.probeRunners()).some((c) => c.kind === 'cli' && c.type === 'claude')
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
      if (origin === BUNDLED_ORIGIN) throw new Error('APP_OWN_ORIGIN')
      settings.deployments = settings.deployments.filter((d) => d.deploymentId !== origin)
    },
    clearOriginHistory: async (origin) => {
      record('clearOriginHistory', origin)
      return 0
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
        app: { state: 'available', version: '0.0.1', changes: null, source: 'Preview' },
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
      if (agents.defaultAccountId === id) agents.defaultAccountId = undefined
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
      if (defaults.effort !== undefined) a.defaultEffort = defaults.effort || undefined
      if (defaults.mode !== undefined) a.defaultMode = defaults.mode || undefined
      if (defaults.model !== undefined) a.defaultModel = defaults.model || undefined
      record('setAccountDefaults', { id, ...defaults })
    },
    accountEnv: async (id) => Object.entries(envOf(id)).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0).map(([name, value]) => ({ name, value })),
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
      // Keep values out of the fake call log, as in the app's logs.
      record('setAccountEnv', { id, env: env.map((e) => ({ name: e.name, set: e.value !== undefined })) })
    },
    setAccountCredential: async (id, _credential) => { account(id).hasCredential = true; record('setAccountCredential', { id }) },
    setAccountName: async (id, name) => {
      account(id).label = name
      record('setAccountName', { id, name })
    },
    accountUsage: async () =>
      agents.accounts.map((a) => ({
        accountId: a.id,
        model: a.models[0] ?? 'example-model',
        day: '2026-11-18',
        input: 12000,
        output: 2400,
      })),
    adoptRunner: async (key, name) => {
      const d = agents.detected.find((d) => d.key === key)
      if (!d) throw new Error('runner_not_found')
      const added = await api.addAccount({ provider: d.provider as 'ollama', name: name?.trim() || d.name, endpoint: d.baseUrl })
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
        {
          key: 'cli:claude', name: 'Claude Code', provider: 'claude', kind: 'cli',
          registered: agents.accounts.some((a) => a.kind === 'cli' && a.provider === 'claude'),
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
    setDefaultAccount: async (id) => {
      account(id)
      agents.defaultAccountId = id
      agents.roles = {}
      record('setDefaultAccount', id)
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
    localModelStatus: async () => copy(localModel),
    localModelDownload: async (id) => {
      record('localModelDownload', id)
      const paused = localModel.paused
      if (!localModel.models.some((m) => m.id === id) && !hubSeed.some((h) => h.id === id) && paused?.id !== id) throw { code: 'UNKNOWN_MODEL', message: 'unknown' }
      downloadingId = id
      // Another model's paused download is discarded; the same one goes on from what it kept.
      const phase = paused?.id === id
        ? { state: 'downloading' as const, what: 'model' as const, received: paused.received, total: paused.total }
        : { state: 'downloading' as const, what: 'engine' as const, received: 0, total: 1 }
      localModel = { ...localModel, paused: null, phase }
      return copy(localModel)
    },
    localModelCancel: async () => {
      record('localModelCancel')
      const p = localModel.phase
      const entry = [...localModel.models, ...hubSeed].find((m) => m.id === downloadingId)
      const paused =
        p.state === 'downloading' && entry
          ? { id: entry.id, label: entry.label, received: p.what === 'model' ? p.received : 0, total: entry.bytes, kind: downloadingId.startsWith('h_') ? ('hub' as const) : ('pinned' as const) }
          : localModel.paused
      localModel = { ...localModel, paused, phase: { state: 'absent' } }
      return copy(localModel)
    },
    localModelDiscard: async () => {
      record('localModelDiscard')
      if (localModel.phase.state === 'downloading') throw { code: 'BUSY', message: 'busy' }
      localModel = { ...localModel, paused: null }
      return copy(localModel)
    },
    localModelRemove: async (id) => {
      record('localModelRemove', id)
      if (!localModel.added.some((a) => a.id === id)) throw { code: 'UNKNOWN_MODEL', message: 'unknown' }
      const added = localModel.added.filter((a) => a.id !== id)
      const phase: LocalModelStatus['phase'] = added.some((a) => a.server === 'running') ? { state: 'running' } : added.length ? { state: 'ready' } : { state: 'absent' }
      localModel = { ...localModel, added, selected: added[0] ?? null, phase }
      return copy(localModel)
    },
    localModelFound: async (rescan) => {
      record('localModelFound', rescan)
      if (rescan) found = { scanned: true, entries: foundSeen }
      return copy(found)
    },
    localModelPickFile: async () => {
      record('localModelPickFile')
      const picked = { id: 'f_picked', label: 'my-model', source: 'picked' as const, bytes: 1 * gib, usable: true, reason: null, ctx: 4096, quant: 'Q8_0', engine: 'llama' as const }
      found = { scanned: true, entries: [...found.entries.filter((e) => e.id !== picked.id), picked] }
      return copy(found)
    },
    localModelUse: async (id) => {
      record('localModelUse', id)
      // A model added already becomes the default; a found one is added, the default. Nothing
      // starts: a conversation's turn starts a model's server.
      const had = localModel.added.find((a) => a.id === id)
      const entry = found.entries.find((e) => e.id === id)
      if (!had && !entry) throw { code: 'UNKNOWN_MODEL', message: 'unknown' }
      if (entry && !entry.usable) throw { code: 'UNUSABLE', message: 'unusable' }
      const model: LocalModelAdded = had
        ? { ...had, server: had.server === 'failed' ? 'stopped' : had.server, failure: null }
        : { kind: 'found', id, label: entry!.label, bytes: entry!.bytes, ctx: entry!.ctx ?? 0, tools: 'unknown', source: entry!.source, missing: false, engine: entry!.engine, server: 'stopped', failure: null, removal: 'found_file', arch: null, quant: entry!.quant, adapters: [] }
      const added = [model, ...localModel.added.filter((a) => a.id !== id)]
      const phase: LocalModelStatus['phase'] = added.some((a) => a.server === 'running') ? { state: 'running' } : { state: 'ready' }
      localModel = { ...localModel, added, selected: model, phase }
      return copy(localModel)
    },
    localModelHub: async (refresh, query) => {
      record('localModelHub', query ? { refresh, query } : refresh)
      const words = (query ?? '').toLowerCase().split(/\s+/).filter(Boolean)
      if (words.length) {
        const found = hubSeed.filter((m) => words.every((word) => m.repo.toLowerCase().includes(word)))
        return copy(
          !refresh
            ? { query: words.join(' '), fetchedAt: null, failure: null, skipped: 0, entries: [] }
            : hubMode === 'offline'
              ? { query: words.join(' '), fetchedAt: null, failure: 'Cannot reach huggingface.co.', skipped: 0, entries: [] }
              : { query: words.join(' '), fetchedAt: Date.now(), failure: null, skipped: 0, entries: hubMode === 'ok' ? found : [] },
        )
      }
      if (refresh) {
        hub =
          hubMode === 'offline'
            ? { query: null, fetchedAt: null, failure: 'Cannot reach huggingface.co.', skipped: 0, entries: [] }
            : { query: null, fetchedAt: Date.now(), failure: null, skipped: 0, entries: hubMode === 'ok' ? hubSeed : [] }
      }
      return copy(hub)
    },
    localModelLoraDownload: async (model, lora) => {
      record('localModelLoraDownload', { model, lora })
      const m = localModel.added.find((a) => a.id === model)
      const entry = hubSeed.find((h) => h.id === lora && h.kind === 'lora')
      if (!m) throw { code: 'UNKNOWN_MODEL', message: 'unknown' }
      if (!entry) throw { code: 'UNKNOWN_LORA', message: 'unknown' }
      if (m.arch && entry.arch && m.arch !== entry.arch) throw { code: 'MISMATCH', message: 'architecture differs' }
      if (m.adapters.some((a) => a.id === `${m.id}.lora-${entry.id}`)) throw { code: 'ADDED', message: 'added' }
      const adapter = { id: `${m.id}.lora-${entry.id}`, kind: 'hub' as const, label: entry.label, bytes: entry.bytes, source: entry.repo, missing: false }
      localModel = { ...localModel, added: localModel.added.map((a) => (a.id === model ? { ...a, adapters: [...a.adapters, adapter] } : a)) }
      localModel.selected = localModel.added[0] ?? null
      return copy(localModel)
    },
    localModelLoraPick: async (model) => {
      record('localModelLoraPick', model)
      const m = localModel.added.find((a) => a.id === model)
      if (!m) throw { code: 'UNKNOWN_MODEL', message: 'unknown' }
      const adapter = { id: `${m.id}.lora-picked`, kind: 'found' as const, label: 'my-lora', bytes: 0.1 * gib, source: 'picked', missing: false }
      localModel = { ...localModel, added: localModel.added.map((a) => (a.id === model ? { ...a, adapters: [...a.adapters.filter((x) => x.id !== adapter.id), adapter] } : a)) }
      localModel.selected = localModel.added[0] ?? null
      return copy(localModel)
    },
    localModelLoraRemove: async (model, lora) => {
      record('localModelLoraRemove', { model, lora })
      const m = localModel.added.find((a) => a.id === model)
      if (!m || !m.adapters.some((x) => x.id === lora)) throw { code: 'UNKNOWN_MODEL', message: 'unknown' }
      localModel = { ...localModel, added: localModel.added.map((a) => (a.id === model ? { ...a, adapters: a.adapters.filter((x) => x.id !== lora) } : a)) }
      localModel.selected = localModel.added[0] ?? null
      return copy(localModel)
    },
    localModelStop: async (id) => {
      record('localModelStop', id)
      const added = localModel.added.map((a) => (!id || a.id === id ? { ...a, server: 'stopped' as const, failure: null } : a))
      const phase: LocalModelStatus['phase'] = added.some((a) => a.server === 'running') ? { state: 'running' } : added.length ? { state: 'ready' } : { state: 'absent' }
      localModel = { ...localModel, added, selected: added[0] ?? null, phase }
      return copy(localModel)
    },
    openLink: async (url) => {
      record('openLink', url)
    },
    openWindow: async (window, options) => {
      record('openWindow', { window, ...options })
    },
    // No window to grow here.
    growChatWindow: async () => {},
    // As the app does it: the chat window's page is handed the call — at its start, and as an event when it is open.
    // A retarget opens nothing: a chat page already handed a call hears it as an event marked
    // `retarget`, and takes it only while it shows that subject.
    subjectChat: async () => { throw new Error('subject_unsupported') },
    // No folder behind a pretend conversation: the panel shows what the conversation carried.
    readConversationDocument: async () => { throw new Error('document_not_found') },
    openChat: async (chat, retarget = false) => {
      record('openChat', retarget ? { ...chat, retarget: true } : chat)
      if (retarget) {
        if (window.__APP_CHAT__ !== undefined) window.dispatchEvent(new CustomEvent('app-chat', { detail: { ...copy(chat), retarget: true } }))
        return
      }
      window.__APP_CHAT__ = copy(chat)
      window.dispatchEvent(new CustomEvent('app-chat', { detail: copy(chat) }))
    },
    closeRunnerGuide: async () => {
      record('closeRunnerGuide')
    },
    // As `agent_setup` does: what probing found, servers before programs; a server with no model
    // (and no key to ask for) is not offered.
    setupStatus: async () => {
      const found = await agent.probeRunners()
      const offers: SetupOffer[] =
        setup.offers ??
        found
          .filter((c) => c.kind === 'cli' || c.models.length > 0 || c.needsKey)
          .map((c) => ({
            key: `${c.kind === 'cli' ? 'cli' : 'server'}:${c.type}`,
            kind: c.kind === 'cli' ? ('cli' as const) : ('server' as const),
            name: c.displayName,
            models: c.kind === 'http' ? c.models.length : 0,
            modelNames: c.kind === 'http' ? c.models.slice(0, 8) : [],
            needsKey: c.kind === 'http' && !!c.needsKey,
            usedBefore: false,
          }))
          .sort((a, b) => Number(a.kind !== 'server') - Number(b.kind !== 'server'))
      const claudeCode = claudeCodeInstalled || offers.some((o) => o.key === 'cli:claude')
      return copy({ usable: connected, offers, claudeCodeFound: claudeCode, claudeCode: claudeCodeView(claudeCode) })
    },
    useFound: async (key) => {
      record('useFound', key)
      if (setup.useFoundError) throw setup.useFoundError
      connected = true
      setRunners(base.runners.getSnapshot())
    },
    useBuiltInModel: async () => {
      record('useBuiltInModel')
      if (!localModel.selected || localModel.selected.missing) throw { code: 'NOT_FOUND', message: 'no built-in model is selected' }
      connected = true
      setRunners(base.runners.getSnapshot())
    },
    openInstallPage: async (page) => {
      record('openInstallPage', page)
    },
    installClaudeCode: async () => {
      record('installClaudeCode')
      await new Promise((done) => setTimeout(done, 1200))
      claudeCodeInstalled = true
      return claudeCodeView(true)
    },
    signInClaudeCode: async () => {
      record('signInClaudeCode')
      if (!(await claudeCodeHere())) throw new Error('not_found')
    },
    externalAgentsStatus: async () => copy(external),
    externalAgentsSetEnabled: async (on) => {
      record('externalAgentsSetEnabled', on)
      external.enabled = on
      return copy(external)
    },
    externalAgentsRegister: async (agent) => {
      record('externalAgentsRegister', agent)
      if (!external.enabled) throw { code: 'EXTERNAL_OFF', message: 'off' }
      const row = external.agents.find((a) => a.agent === agent)
      if (!row || row.status === 'not_installed') throw { code: 'AGENT_NOT_INSTALLED', message: agent }
      row.status = 'registered'
      return copy(external)
    },
    externalAgentsUnregister: async (agent) => {
      record('externalAgentsUnregister', agent)
      const row = external.agents.find((a) => a.agent === agent)
      if (!row || row.status === 'not_installed') throw { code: 'AGENT_NOT_INSTALLED', message: agent }
      row.status = 'not_registered'
      return copy(external)
    },
  }
  return {
    api,
    calls,
    record,
    check,
    setLocalModel: (patch: Partial<LocalModelStatus>) => {
      localModel = { ...localModel, ...copy(patch) }
      // `selected` is the first added: a patch of one keeps the other in line.
      if (patch.added && !('selected' in patch)) localModel.selected = localModel.added[0] ?? null
      if ('selected' in patch && !patch.added) {
        const sel = localModel.selected
        localModel.added = sel ? [sel, ...localModel.added.filter((a) => a.id !== sel.id)] : []
      }
    },
    setLocalModelFound: (entries: LocalModelFound['entries'], scanned = true) => {
      foundSeen = copy(entries)
      found = { scanned, entries: scanned ? copy(entries) : [] }
    },
    setLocalModelHub: (mode: 'ok' | 'empty' | 'offline') => {
      hubMode = mode
    },
    setExternalAgents: (view: ExternalAgentsView) => {
      external = copy(view)
    },
    replaceQuestion: (q: ConfirmView | null) => {
      question = copy(q)
    },
    appendLog: (text: string) => logs.push({ at: Date.now(), text }),
    /** The guide window's offers and answers, for a test or the gallery to set. */
    setup,
    /** A runner was set up in settings: the pretend runners appear. */
    connectRunner: () => {
      connected = true
      setRunners(base.runners.getSnapshot())
    },
  }
}
