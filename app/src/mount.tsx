import './styles.css'
import { mountAndReportBoot } from './boot'
import { createBundledAgent, createBundledTarget } from './platform/agent'
import { createAgentSettings } from './platform/agentSettings'
import { App, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'
// The bundled document uses its own window IPC. The agent window and home hold conversations, and
// so does the chat window (the small chat a line of a note opens). The memo window attaches to
// know when the agent is at work on the open note, which it holds still meanwhile. Settings
// attaches the same sealed target for account and folder settings, without conversations; logs,
// standalone, confirm and the runner guide never attach.
const TAKES_THE_AGENT: readonly ScreenName[] = ['agent', 'home', 'notes', 'chat']
export function mount(screen: ScreenName, given?: AppApi) {
  // The memo window registers a note's work folder over its agent's own target (a window attaches once).
  const target = !given && (screen === 'settings' || screen === 'notes') ? createBundledTarget() : null
  const settings = target && createAgentSettings(target)
  const api: AppApi =
    given ??
    createTauriApi(
      createBundledAgent(
        !TAKES_THE_AGENT.includes(screen)
          ? { invoke: null }
          : // The memo and chat windows hold no `open_app_window`: no way to the settings window from them.
            screen === 'notes' || screen === 'chat'
            ? { ...(target ? { target } : {}) }
            : { openSettings: () => api.openWindow('settings') },
      ),
      // The memo window's: its notes' work folders, and no account settings.
      !settings
        ? pendingAgentSettings
        : screen === 'notes'
          ? { ...pendingAgentSettings, registerFolder: settings.registerFolder, removeFolder: settings.removeFolder }
          : settings,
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
