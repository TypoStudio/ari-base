import { useMemo, useState, type ReactNode } from 'react'
import { AgentLinkPolicyProvider, AgentUiI18nProvider, type Lang } from '@ari/agent-ui'
import { Theme } from '@astryxdesign/core/theme'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import { Button } from '@astryxdesign/core/Button'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { Bot, House, MessagesSquare, Settings as SettingsIcon } from 'lucide-react'
import type { AppApi, AppWindow } from './platform/api'
import { Home } from './screens/Home'
import { Agent } from './screens/Agent'
import { Settings } from './screens/Settings'
import { Logs } from './screens/Logs'
import { Standalone } from './screens/Standalone'
import { Confirm } from './screens/Confirm'
import { Guide } from './screens/Guide'
import { Chat } from './screens/Chat'
import { ErrorNotice, LangProvider, hasModule } from './ui'
/** The base's own screens. The app's own (a feature's window) comes as `children`. */
export type ScreenName = 'home' | 'agent' | 'settings' | 'logs' | 'standalone' | 'confirm' | 'guide' | 'chat'
/** The design system's strings an app screen adds or replaces, by locale (`AgentUiI18nProvider`). */
export type AstryxStrings = Partial<Record<string, Record<string, string>>>
// The app bar of the agent module's windows — the conversation and settings windows — moves between
// those two. The app's own windows are not listed: they are reached, like these from them, through
// the native menu and the tray, and carry no bar at all.
//
// On macOS there is no bar: the two are the native tabs of one window (`shell/app_windows.rs`), and
// the tab bar is how one moves between them. Not with the `servers` module, where each opens as a
// tab of the server window the user is in and the other may not be beside it.
export const nativeTabs = () => /\bMac/.test(navigator.userAgent) && !hasModule('servers')
const WINDOWS: [AppWindow, string, string, IconType][] = [
  ['agent', '대화', 'Conversations', MessagesSquare],
  ['settings', '설정', 'Settings', SettingsIcon],
]
export function App({
  api,
  lang,
  screen,
  mode = 'system',
  astryx,
  children,
}: {
  api: AppApi
  lang: Lang
  mode?: 'light' | 'dark' | 'system'
  /** What an app screen adds to the design system's strings. */
  astryx?: AstryxStrings
} & ({ screen: ScreenName; children?: undefined } | { screen?: undefined; children: ReactNode })) {
  const [page, setPage] = useState(screen)
  const [linkError, setLinkError] = useState<unknown>(null)
  const policy = useMemo(
    () => ({
      origin: api.origin,
      onOpenLink: (url: string) => {
        void api.openLink(url).catch(setLinkError)
      },
    }),
    [api],
  )
  return (
    <Theme theme={neutralTheme} mode={mode}>
      <AgentUiI18nProvider
        lang={lang}
        astryxOverrides={astryx}
        messages={{
          'settings.mcp': lang === 'ko' ? '앱 도구' : 'App tools',
          'settings.mcpHint':
            lang === 'ko' ? 'CLI 에이전트가 이 앱의 데이터를 검색하고 읽거나 작성·수정할 수 있게 합니다. 켜면 새 대화에 연결되며, 실제 사용 가능 여부와 쓰기 승인은 앱과 권한 설정에 따릅니다. API 에이전트는 각 에이전트의 도구 설정을 사용합니다.' : 'Lets CLI agents search, read, create, and edit this app’s data. When enabled, tools connect to new conversations; availability and write approval depend on the app and permissions. API agents use their own tool settings.',
          'settings.mcpChecking': lang === 'ko' ? '앱 도구를 확인하는 중입니다' : 'Checking app tools',
          'settings.mcpReady': lang === 'ko' ? '앱 도구를 사용할 수 있습니다' : 'App tools available',
          'settings.mcpMissing': lang === 'ko' ? '사용할 수 있는 앱 도구가 없습니다' : 'No app tools available',
        }}
      >
        <AgentLinkPolicyProvider value={policy}>
          <LangProvider value={lang}>
            <div className="bundled-app">
              {(screen === 'agent' || screen === 'settings') && !nativeTabs() && (
                <header className="app-bar">
                  <Text weight="semibold">{__BRAND__.productName}</Text>
                  <nav className="actions" aria-label={lang === 'ko' ? '앱 창' : 'App windows'}>
                    {WINDOWS.map(([id, ko, en, icon]) => (
                      <Button
                        key={id}
                        label={lang === 'ko' ? ko : en}
                        icon={<Icon icon={icon} />}
                        variant={id === screen ? 'secondary' : 'ghost'}
                        size="sm"
                        onClick={() => {
                          if (id !== screen) void api.openWindow(id).catch(setLinkError)
                        }}
                      />
                    ))}
                  </nav>
                </header>
              )}
              {/* The picker's way to the agent's conversations, unless the product leaves it out (brand.json `pickerAgent`). */}
              {screen === 'home' && __BRAND__.pickerAgent && (
                <header className="app-bar">
                  <Text weight="semibold">{__BRAND__.productName}</Text>
                  <nav className="actions" aria-label={lang === 'ko' ? '앱 화면' : 'App screens'}>
                    <Button
                      label={lang === 'ko' ? '홈' : 'Home'}
                      icon={<Icon icon={House} />}
                      variant={page === 'home' ? 'secondary' : 'ghost'}
                      size="sm"
                      onClick={() => setPage('home')}
                    />
                    <Button
                      label={lang === 'ko' ? '에이전트' : 'Agent'}
                      icon={<Icon icon={Bot} />}
                      variant={page === 'agent' ? 'secondary' : 'ghost'}
                      size="sm"
                      onClick={() => setPage('agent')}
                    />
                  </nav>
                </header>
              )}
              <ErrorNotice error={linkError} />
              {children !== undefined ? (
                children
              ) : page === 'home' ? (
                <Home api={api} onAgent={() => setPage('agent')} />
              ) : page === 'agent' ? (
                <Agent api={api} />
              ) : page === 'settings' ? (
                <Settings api={api} />
              ) : page === 'logs' ? (
                <Logs api={api} />
              ) : page === 'standalone' ? (
                <Standalone api={api} />
              ) : page === 'guide' ? (
                <Guide api={api} />
              ) : page === 'chat' ? (
                <Chat api={api} />
              ) : (
                <Confirm api={api} />
              )}
            </div>
          </LangProvider>
        </AgentLinkPolicyProvider>
      </AgentUiI18nProvider>
    </Theme>
  )
}
