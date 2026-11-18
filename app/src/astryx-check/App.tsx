// Item 1: AppShell + SideNav around the checks. The hash keeps the current section across reloads
// and lets automation open a section directly (astryx-check.html#overlays).
import { useEffect, useState } from 'react'
import { AppShell } from '@astryxdesign/core/AppShell'
import { SideNav, SideNavHeading, SideNavItem, SideNavSection } from '@astryxdesign/core/SideNav'
import { ChatBench } from './ChatBench'
import { OverlaysPanel } from './OverlaysPanel'
import { FloatingPanel } from './FloatingPanel'
import { I18nPanel } from './I18nPanel'
import { EnvPanel } from './EnvPanel'

const SECTIONS = {
  chat: { label: '대화 · 스트리밍 · 한글 입력', view: ChatBench },
  overlays: { label: '오버레이 위치', view: OverlaysPanel },
  floating: { label: '떠 있는 대화 창', view: FloatingPanel },
  i18n: { label: '내장 문구 (한국어)', view: I18nPanel },
  env: { label: '환경 · CSS 지원', view: EnvPanel },
} as const
type Key = keyof typeof SECTIONS

const fromHash = (): Key => {
  const h = location.hash.slice(1)
  return h in SECTIONS ? (h as Key) : 'chat'
}

export function App() {
  const [section, setSection] = useState<Key>(fromHash)
  useEffect(() => {
    const on = () => setSection(fromHash())
    window.addEventListener('hashchange', on)
    return () => window.removeEventListener('hashchange', on)
  }, [])
  const View = SECTIONS[section].view
  return (
    <AppShell
      height="fill"
      contentPadding={0}
      sideNav={
        <SideNav header={<SideNavHeading heading="Astryx P0 확인" subheading="ari-base · 시험대" />} resizable>
          <SideNavSection title="확인 항목">
            {(Object.keys(SECTIONS) as Key[]).map((k) => (
              <SideNavItem key={k} label={SECTIONS[k].label} isSelected={k === section} onClick={() => (location.hash = k)} data-testid={`nav-${k}`} />
            ))}
          </SideNavSection>
        </SideNav>
      }
    >
      <View />
    </AppShell>
  )
}
