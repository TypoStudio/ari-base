import { invoke, isTauri } from '@tauri-apps/api/core'
import { createAskStore, createSessionStore, createTargetStore, type Invoke, type TargetStore } from '@ari/agent-client'
import { createStoreAgent, type AgentSide, type Lang } from '@ari/agent-ui'

/** Bundled entry only. Rust binds the document to app://bundled; no page-supplied origin or server. */
export function createBundledAgent(
  options: { invoke?: Invoke | null; lang?: Lang; openSettings?: () => Promise<void>; target?: TargetStore } = {},
): AgentSide {
  const ipc = options.invoke === undefined ? (isTauri() ? invoke : null) : options.invoke
  // Exists today: agent_window_status, agent_window_attach, agent_loopback_frame, through the
  // shared target store's sealed v2 transport. Rust remains the authority for origin and access.
  // A window attaches once: one that also registers folders hands its own target in.
  const target = options.target ?? createTargetStore({ invoke: ipc })
  return createStoreAgent({
    target,
    sessions: createSessionStore(target),
    ask: createAskStore(target),
    lang: options.lang ?? (navigator.language.toLowerCase().startsWith('ko') ? 'ko' : 'en'),
    inApp: ipc !== null,
    // `open_app_window{ window: 'settings' }`, bound by mount through the page's AppApi.
    ...(options.openSettings ? { openSettings: options.openSettings } : {}),
  })
}

/** The settings window's target: the same sealed v2 transport, with no session or ask store. */
export function createBundledTarget(): TargetStore {
  return createTargetStore({ invoke: isTauri() ? invoke : null })
}
