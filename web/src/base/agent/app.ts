// The real agent side: @ari/agent-client's stores over this window's IPC, mapped to the screens'
// view models by @ari/agent-ui's `createStoreAgent` (design §6.1–§6.3).
//
// In an ordinary browser there is no IPC: the target store says `appWindow: 'no'` at once, nothing is
// asked of anybody, and the page shows "open this in the app". In an app window the target store asks
// the app whether this page may have the agent, attaches with a key this document makes, and the
// session store follows it.
import { createAskStore, createSessionStore, createTargetStore, type Invoke } from '@ari/agent-client'
import { createStoreAgent, type AgentSide, type Lang } from '@ari/agent-ui'
import { appInvoke } from '../shell'
import { browserLang } from '../text'

export interface AppAgentOptions {
  lang?: Lang
  /** The app's IPC. Default: the window's own (`window.__TAURI__.core.invoke`), null in a browser. */
  invoke?: Invoke | null
}

export function createAppAgent(opts: AppAgentOptions = {}): AgentSide {
  // A fork serving an ordinary browser must supply a browser connection path as well as a
  // app-side approval and lifetime policy; enabling standalone alone does not provide one.
  const invoke = opts.invoke === undefined ? appInvoke() : opts.invoke
  const target = createTargetStore({ invoke })
  return createStoreAgent({
    target,
    sessions: createSessionStore(target),
    ask: createAskStore(target),
    lang: opts.lang ?? browserLang(),
    inApp: invoke !== null,
    // No command lets a server page open the app's settings window yet (`CONNECTED_SERVER`), so this
    // stays refused (`settings_unavailable`) and the page says the action did not finish.
  })
}
