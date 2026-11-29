import './styles.css'
import type { ReactNode } from 'react'
import { mountAndReportBoot } from './boot'
import { createBundledAgent, createBundledTarget } from './platform/agent'
import { createAgentSettings } from './platform/agentSettings'
import { App, type AstryxStrings, type ScreenName } from './App'
import { createTauriApi, pendingAgentSettings } from './platform/tauri'
import type { AppApi } from './platform/api'

/** How a page's window takes part in the agent, and — for an app screen — what it shows. */
export interface Page {
  /** The window attaches to the agent over its own window IPC: it holds or watches conversations. */
  agent?: boolean
  /** …and the agent's screens may open the settings window from it (`AgentSide.openSettings`). */
  openSettings?: boolean
  /** It registers and removes work folders (`registerFolder`, `removeFolder`) over a target of its own. */
  folders?: boolean
}
/** An app screen: its window's part in the agent, the screen itself, and its design-system strings. */
export interface AppScreen extends Page {
  render(api: AppApi): ReactNode
  astryx?: AstryxStrings
}
// The base's pages. The agent window and home hold conversations, and so does the chat window (the
// small chat an app screen opens), which has no way to the settings window. Settings attaches the
// same sealed target for account and folder settings, without conversations; logs, standalone,
// confirm and the runner guide never attach.
const PAGES: Record<ScreenName, Page> = {
  agent: { agent: true, openSettings: true, folders: true },
  home: { agent: true, openSettings: true },
  chat: { agent: true, folders: true },
  settings: {},
  logs: {},
  standalone: {},
  confirm: {},
  guide: {},
}

/** Mounts one of the base's pages by name, or an app screen (`page`) under its page name. */
export function mount(name: ScreenName): ReturnType<typeof mountAndReportBoot>
export function mount(name: string, page: AppScreen): ReturnType<typeof mountAndReportBoot>
export function mount(name: string, screen?: AppScreen) {
  // A picker that offers no conversations (brand.json `pickerAgent`) does not attach to the agent.
  const page: Page = screen ?? (name === 'home' && !__BRAND__.pickerAgent ? {} : PAGES[name as ScreenName])
  const accountSettings = !screen && name === 'settings'
  // A window attaches once: one that registers work folders does it over its agent's own target.
  const target = accountSettings || page.folders ? createBundledTarget() : null
  const settings = target && createAgentSettings(target)
  const api: AppApi = createTauriApi(
    createBundledAgent(
      !page.agent
        ? { invoke: null }
        : page.openSettings
          ? { openSettings: () => api.openWindow('settings'), ...(target ? { target } : {}) }
          : // A window without `open_app_window`: no way to the settings window from it.
            { ...(target ? { target } : {}) },
    ),
    // Work folders only, and no account settings, for an app screen that registers them.
    !settings
      ? pendingAgentSettings
      : accountSettings
        ? settings
        : { ...pendingAgentSettings, registerFolder: settings.registerFolder, removeFolder: settings.removeFolder },
  )
  const lang = navigator.language.toLowerCase().startsWith('ko') ? 'ko' : 'en'
  document.documentElement.lang = lang
  return mountAndReportBoot(
    document.getElementById('root')!,
    screen ? (
      <App api={api} lang={lang} astryx={screen.astryx}>
        {screen.render(api)}
      </App>
    ) : (
      <App api={api} screen={name as ScreenName} lang={lang} />
    ),
    api.boot,
    () => {
      api.agent.dispose()
      target?.dispose()
    },
  )
}
