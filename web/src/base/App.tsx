// The page: providers, the shell with its side navigation, and the three routes. `cards` are the
// app's features on the dashboard; the entry (main.tsx) hands them in.
import type { ReactNode } from 'react'
import { AppShell } from '@astryxdesign/core/AppShell'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { LinkProvider } from '@astryxdesign/core/Link'
import { SideNav, SideNavHeading, SideNavItem } from '@astryxdesign/core/SideNav'
import { Theme } from '@astryxdesign/core/theme'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import { AgentLinkPolicyProvider, AgentUiI18nProvider, type Lang } from '@ari/agent-ui'
import type { AgentSide } from './agent/agent'
import { AgentProvider } from './agent/AgentProvider'
import { Dashboard } from './pages/Dashboard'
import { Session } from './pages/Session'
import { Sessions } from './pages/Sessions'
import { RouterLink, useLocation } from './router'
import { parseFilter } from './sessions/filters'
import { openLink } from './shell'
import { useText } from './text'

const linkPolicy = { onOpenLink: openLink }

export function App({ agent, lang, cards }: { agent: AgentSide; lang: Lang; cards?: ReactNode }) {
  return (
    <Theme theme={neutralTheme}>
      <AgentUiI18nProvider lang={lang}>
        <AgentLinkPolicyProvider value={linkPolicy}>
          <LinkProvider component={RouterLink}>
            <AgentProvider agent={agent}>
              <Shell cards={cards} />
            </AgentProvider>
          </LinkProvider>
        </AgentLinkPolicyProvider>
      </AgentUiI18nProvider>
    </Theme>
  )
}

/** The id in `/sessions/:id`, or null — also for an id that does not decode. */
function sessionId(pathname: string): string | null {
  const m = /^\/sessions\/([^/]+)$/.exec(pathname)
  try {
    return m ? decodeURIComponent(m[1]!) : null
  } catch {
    return null
  }
}

function Shell({ cards }: { cards?: ReactNode }) {
  const t = useText()
  const { pathname, query } = useLocation()
  const conversation = sessionId(pathname)
  let page: ReactNode
  if (pathname === '/') page = <Dashboard cards={cards} />
  else if (pathname === '/sessions') page = <Sessions filter={parseFilter(query.get('state'))} />
  // Keyed: a page's state (a failure banner) belongs to its conversation.
  else if (conversation) page = <Session key={conversation} id={conversation} />
  else page = <EmptyState title={t('notFound.title')} actions={<Button label={t('notFound.home')} href="/" />} />

  const nav = (
    <SideNav header={<SideNavHeading heading={__BRAND__.productName} headingHref="/" />}>
      <SideNavItem label={t('nav.dashboard')} href="/" isSelected={pathname === '/'} />
      <SideNavItem label={t('nav.sessions')} href="/sessions" isSelected={pathname.startsWith('/sessions')} />
    </SideNav>
  )
  return (
    <AppShell sideNav={nav} height="fill">
      <div className={conversation ? 'web-page web-page-chat' : 'web-page'}>{page}</div>
    </AppShell>
  )
}
