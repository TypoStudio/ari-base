// The settings window's account and folder settings over the shared sealed v2 target (protocol
// commands, never new Tauri commands). Every call goes through the target store's own transport,
// the same one the agent tab uses; Rust stays the authority for origin, access and dialogs.
import type { AgentTransport, Candidate, Runner, SessionSettings, WorkspaceFolder } from '@ari/agent-client'
import type { DetectedRunnerView, WorkspaceFolderView } from '@ari/agent-ui'
import type { Account, AgentSettingsView } from './api'
import type { AgentSettingsPort } from './tauri'

/** What the port needs of the target — `TargetStore` is one. */
export interface SettingsTarget {
  refresh(): Promise<void>
  transport(): AgentTransport | null
}

export function createAgentSettings(target: SettingsTarget): AgentSettingsPort {
  /** What `runners.probe` last found, until the next probe. */
  let candidates: Candidate[] = []

  async function connected(): Promise<AgentTransport> {
    if (!target.transport()) await target.refresh()
    const transport = target.transport()
    if (!transport) throw Object.assign(new Error('agent_not_connected'), { code: 'agent_not_connected' })
    return transport
  }

  /** `settings.put` replaces the session fields it carries, so each write starts from what is stored. */
  async function putSession(change: (current: SessionSettings) => Partial<SessionSettings>) {
    const transport = await connected()
    const current = await transport.getSessionSettings()
    await transport.setSessionSettings({
      idleTimeoutMin: current.idleTimeoutMin,
      connectMcp: current.connectMcp,
      defaultRunnerId: current.defaultRunnerId,
      ...change(current),
    })
  }

  return {
    async getAgentSettings(): Promise<AgentSettingsView> {
      const transport = await connected()
      const [runners, settings, workspaces] = await Promise.all([
        transport.listRunners(),
        transport.getSessionSettings(),
        transport.listWorkspaces(),
      ])
      const roles: AgentSettingsView['roles'] = {}
      // `session.roles` is present only once a role was chosen.
      for (const role of ['chat', 'work', 'screen'] as const) {
        const choice = settings.roles?.[role]
        if (choice) roles[role] = { accountId: choice.runnerId, ...(choice.model ? { model: choice.model } : {}) }
      }
      const folder = settings.defaultCwd ? lastSegment(settings.defaultCwd) : undefined
      return {
        accounts: runners.map(accountOf),
        defaultAccountId: settings.roles?.chat?.runnerId ?? settings.defaultRunnerId ?? runners[0]?.id,
        detected: candidates.map((c) => detectedOf(c, runners)),
        roles,
        session: {
          idleTimeoutMin: settings.idleTimeoutMin,
          connectMcp: settings.connectMcp,
          mcpConfigured: settings.mcpConfigured,
          ...(folder ? { defaultFolderLabel: folder } : {}),
        },
        folders: workspaces.map(folderOf),
      }
    },
    async detectRunners() {
      const transport = await connected()
      const [found, runners] = await Promise.all([transport.probeRunners(), transport.listRunners()])
      candidates = found
      return found.map((c) => detectedOf(c, runners))
    },
    async adoptRunner(key, name) {
      const c = candidates.find((c) => keyOf(c) === key)
      if (!c) throw new Error('runner_not_found')
      // A preset by type: the app writes its own command line, and the masked probe has no path.
      const runner: Runner =
        c.kind === 'http'
          ? { kind: 'http', id: '', type: c.type, name: name?.trim() || c.displayName, baseUrl: c.baseUrl, models: [...c.models] }
          : { kind: 'cli', id: '', type: c.type, name: name?.trim() || c.displayName, binary: '', argsTemplate: [], stdinMode: 'stdin', models: [], cwdRequired: true }
      return (await (await connected()).addRunner(runner)).id
    },
    async testAccount(id) {
      const result = await (await connected()).testRunner(id)
      return { state: 'done', ok: result.ok, detail: result.detail }
    },
    setRole: (role, value) =>
      putSession((current) => {
        const roles = { ...current.roles }
        if (value.accountId) roles[role] = { runnerId: value.accountId, ...(value.model ? { model: value.model } : {}) }
        else delete roles[role]
        return { roles }
      }),
    setDefaultAccount: (id) => putSession(() => ({ defaultRunnerId: id, roles: {} })),
    setSession: (patch) => putSession(() => patch),
    async pickDefaultFolder() {
      await pickDefaultCwd(await connected(), {})
    },
    async clearDefaultFolder() {
      // `settings.put` cannot carry a path; the app's own clear needs no dialog.
      await pickDefaultCwd(await connected(), { clear: true })
    },
    async registerFolder(key) {
      return folderOf(await (await connected()).registerWorkspaceRoot(key))
    },
    async updateFolder(id, patch) {
      await (await connected()).setWorkspaceDefaults(id, {
        ...(patch.defaultAccountId !== undefined ? { defaultRunnerId: patch.defaultAccountId } : {}),
        ...(patch.defaultModel !== undefined ? { defaultModel: patch.defaultModel } : {}),
        ...(patch.defaultEffort !== undefined ? { defaultEffort: patch.defaultEffort } : {}),
        ...(patch.extraPrompt !== undefined ? { extraPrompt: patch.extraPrompt } : {}),
      })
    },
    async removeFolder(id) {
      await (await connected()).removeWorkspace(id)
    },
  }
}

function pickDefaultCwd(transport: AgentTransport, opts: { clear?: boolean }) {
  if (!transport.pickDefaultCwd) throw Object.assign(new Error('agent_not_connected'), { code: 'agent_not_connected' })
  return transport.pickDefaultCwd(opts)
}

/** The masked `runners.list` row as an account. No path, address or secret is in it to copy. */
function accountOf(r: Runner): Account {
  return {
    id: r.id,
    provider: r.type,
    kind: r.kind,
    label: r.name,
    models: [...r.models],
    hasCredential: r.hasApiKey,
    defaultMode: r.defaultMode,
    defaultModel: r.defaultModel,
    ...(r.kind === 'cli' ? { envCount: r.envCount, protocol: r.protocol, defaultEffort: r.defaultEffort } : {}),
    billing: r.billing,
    managed: r.managed,
    signedIn: r.signedIn,
    limited: r.limited,
    tools: r.tools,
    oneshot: r.oneshot,
    promptInArgv: r.promptInArgv,
    ask: r.ask,
    ...(r.prices ? { prices: structuredClone(r.prices) } : {}),
  }
}

function keyOf(c: Candidate): string {
  return c.kind === 'http' ? `http:${c.type}:${c.baseUrl}` : `cli:${c.type}`
}

/** Registered by type: the masked list carries no address to tell two of one type apart. */
function detectedOf(c: Candidate, runners: readonly Runner[]): DetectedRunnerView {
  const version = c.kind === 'cli' ? c.versionOutput?.split('\n')[0]?.trim() : undefined
  return {
    key: keyOf(c),
    kind: c.kind,
    provider: c.type,
    name: c.displayName,
    ...(version ? { version } : {}),
    ...(c.kind === 'http' ? { baseUrl: c.baseUrl, models: [...c.models], ...(c.needsKey ? { needsKey: true } : {}) } : {}),
    registered: runners.some((r) => r.kind === c.kind && r.type === c.type),
  }
}

function folderOf(w: WorkspaceFolder): WorkspaceFolderView {
  const label = w.root ? lastSegment(w.root) : undefined
  return {
    id: w.workspaceId,
    key: w.key,
    hasRoot: w.hasRoot,
    ...(label ? { label } : {}),
    ...(w.defaultRunnerId ? { defaultAccountId: w.defaultRunnerId } : {}),
    ...(w.defaultModel ? { defaultModel: w.defaultModel } : {}),
    ...(w.defaultEffort ? { defaultEffort: w.defaultEffort } : {}),
    ...(w.extraPrompt ? { extraPrompt: w.extraPrompt } : {}),
  }
}

/** Only the folder's name reaches the screen; the path stays in the app (design §5). */
function lastSegment(path: string): string | undefined {
  return path.split(/[\\/]/).filter(Boolean).pop()
}
