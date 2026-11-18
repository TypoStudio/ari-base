import { useMemo, useState } from 'react'
import { AgentLinkPolicyProvider, AgentUiI18nProvider, type Lang } from '@ari/agent-ui'
import { Theme } from '@astryxdesign/core/theme'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import { Button } from '@astryxdesign/core/Button'
import { Text } from '@astryxdesign/core/Text'
import type { AppApi } from './platform/api'
import { Home } from './screens/Home'
import { Agent } from './screens/Agent'
import { Settings } from './screens/Settings'
import { Logs } from './screens/Logs'
import { Standalone } from './screens/Standalone'
import { Confirm } from './screens/Confirm'
import { ErrorNotice } from './ui'
export type ScreenName = 'home' | 'agent' | 'settings' | 'logs' | 'standalone' | 'confirm'
export function App({
  api,
  lang,
  screen = 'home',
  mode = 'system',
}: {
  api: AppApi
  lang: Lang
  screen?: ScreenName
  mode?: 'light' | 'dark' | 'system'
}) {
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
        messages={{
          'settings.mcp': lang === 'ko' ? '앱 도구' : 'App tools',
          'settings.mcpHint':
            lang === 'ko' ? '이 출처에서 사용할 수 있는 앱 도구입니다.' : 'App tools available to this origin.',
          'settings.mcpChecking': lang === 'ko' ? '앱 도구를 확인하는 중입니다' : 'Checking app tools',
          'settings.mcpReady': lang === 'ko' ? '앱 도구를 사용할 수 있습니다' : 'App tools available',
          'settings.mcpMissing': lang === 'ko' ? '사용할 수 있는 앱 도구가 없습니다' : 'No app tools available',
        }}
      >
        <AgentLinkPolicyProvider value={policy}>
          <div className="bundled-app">
            {(page === 'home' || page === 'agent') && (
              <header className="app-bar">
                <Text weight="semibold">{__BRAND__.productName}</Text>
                <nav className="actions" aria-label={lang === 'ko' ? '앱 화면' : 'App screens'}>
                  <Button
                    label={lang === 'ko' ? '홈' : 'Home'}
                    variant={page === 'home' ? 'secondary' : 'ghost'}
                    size="sm"
                    onClick={() => setPage('home')}
                  />
                  <Button
                    label={lang === 'ko' ? '에이전트' : 'Agent'}
                    variant={page === 'agent' ? 'secondary' : 'ghost'}
                    size="sm"
                    onClick={() => setPage('agent')}
                  />
                </nav>
              </header>
            )}
            <ErrorNotice error={linkError} />
            {page === 'home' ? (
              <Home api={api} onAgent={() => setPage('agent')} />
            ) : page === 'agent' ? (
              <Agent api={api} />
            ) : page === 'settings' ? (
              <Settings api={api} />
            ) : page === 'logs' ? (
              <Logs api={api} />
            ) : page === 'standalone' ? (
              <Standalone api={api} />
            ) : (
              <Confirm api={api} />
            )}
          </div>
        </AgentLinkPolicyProvider>
      </AgentUiI18nProvider>
    </Theme>
  )
}
