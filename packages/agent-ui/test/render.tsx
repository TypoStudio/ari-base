// Render inside the providers every component expects (Astryx theme, our i18n, link policy).
import type { ReactElement } from 'react'
import { render } from '@testing-library/react'
import { Theme } from '@astryxdesign/core/theme'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import { AgentUiI18nProvider, type Lang } from '../src/i18n/I18n'
import { AgentLinkPolicyProvider, type AgentLinkPolicy } from '../src/markdown/AgentMarkdown'

export function renderUi(ui: ReactElement, opts: { lang?: Lang; policy?: AgentLinkPolicy } = {}) {
  const wrap = (node: ReactElement) => (
    <Theme theme={neutralTheme}>
      <AgentUiI18nProvider lang={opts.lang ?? 'ko'}>
        <AgentLinkPolicyProvider value={opts.policy ?? {}}>{node}</AgentLinkPolicyProvider>
      </AgentUiI18nProvider>
    </Theme>
  )
  const r = render(wrap(ui))
  // Same providers on rerender, so the component under test keeps its state.
  return { ...r, rerender: (next: ReactElement) => r.rerender(wrap(next)) }
}
