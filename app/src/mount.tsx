import './styles.css'
import { mountAndReportBoot } from './boot'
import { createBundledAgent, createBundledTarget } from './platform/agent'
import { createAgentSettings } from './platform/agentSettings'
import { App, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'
// The bundled document uses its own window IPC. Only home and the agent tab hold conversations.
// Settings attaches the same sealed target for account and folder settings, without conversations;
// logs, standalone and confirm never attach.
export function mount(screen: ScreenName, given?: AppApi) {
  const target = !given && screen === 'settings' ? createBundledTarget() : null
  const api =
    given ??
    createTauriApi(
      createBundledAgent(screen === 'home' || screen === 'agent' ? {} : { invoke: null }),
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
