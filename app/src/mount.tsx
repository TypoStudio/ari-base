import './styles.css'
import { mountAndReportBoot } from './boot'
import { createBundledAgent, createBundledTarget } from './platform/agent'
import { createAgentSettings } from './platform/agentSettings'
import { App, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'
// The bundled document uses its own window IPC. The agent window and home hold conversations, and
// so does the memo window: the small chat a line of a note opens. Settings attaches the same sealed
// target for account and folder settings, without conversations; logs, standalone, confirm and the
// runner guide never attach.
const TAKES_THE_AGENT: readonly ScreenName[] = ['agent', 'home', 'notes']
// The memo window opens no other window of the app (it holds no `open_app_window`).
const OPENS_SETTINGS: readonly ScreenName[] = ['agent', 'home']
export function mount(screen: ScreenName, given?: AppApi) {
  const target = !given && screen === 'settings' ? createBundledTarget() : null
  const api: AppApi =
    given ??
    createTauriApi(
      createBundledAgent(
        !TAKES_THE_AGENT.includes(screen)
          ? { invoke: null }
          : OPENS_SETTINGS.includes(screen)
            ? { openSettings: () => api.openWindow('settings') }
            : {},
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
