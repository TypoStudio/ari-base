import './styles.css'
import { mountAndReportBoot } from './boot'
import { createBundledAgent, createBundledTarget } from './platform/agent'
import { createAgentSettings } from './platform/agentSettings'
import { App, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'
// The bundled document uses its own window IPC. Notes, the agent window and home hold conversations
// (notes starts them and asks one-off questions). Settings attaches the same sealed target for account
// and folder settings, without conversations; logs, standalone, confirm and the runner guide never attach.
const TAKES_THE_AGENT: readonly ScreenName[] = ['notes', 'agent', 'home']
export function mount(screen: ScreenName, given?: AppApi) {
  const target = !given && screen === 'settings' ? createBundledTarget() : null
  const api: AppApi =
    given ??
    createTauriApi(
      createBundledAgent(
        TAKES_THE_AGENT.includes(screen)
          ? { openSettings: () => api.openWindow('settings') }
          : { invoke: null },
      ),
      target ? createAgentSettings(target) : pendingAgentSettings,
    )
  const lang = navigator.language.toLowerCase().startsWith('ko') ? 'ko' : 'en'
  document.documentElement.lang = lang
  return mountAndReportBoot(
    document.getElementById('root')!,
    <App api={api} screen={screen} lang={lang} />,
    api.boot,
    () => {
      api.agent.dispose()
      target?.dispose()
    },
  )
}
