import '../src/base/styles.css'
import { useEffect, useMemo, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Theme } from '@astryxdesign/core/theme'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import { Button } from '@astryxdesign/core/Button'
import { Selector } from '@astryxdesign/core/Selector'
import { Text } from '@astryxdesign/core/Text'
import { AgentUiI18nProvider } from '@ari/agent-ui'
import { App, type ScreenName } from '../src/base/App'
import type { FakeState } from '../src/base/platform/fake'
import { createFakeNotes } from '../src/notes/fake'
import { notesPage } from '../src/notes/page'
// Every screen: the base's, and the app's own (the memo sample), over the sample's fake.
type Screen = ScreenName | 'notes'
function Gallery() {
  const [screen, setScreen] = useState<Screen>('notes')
  const [state, setState] = useState<FakeState>('ready')
  const [lang, setLang] = useState<'ko' | 'en'>('en')
  const [dark, setDark] = useState(false)
  const [revision, reset] = useState(0)
  const fake = useMemo(() => createFakeNotes({ lang, state }), [lang, state, revision])
  useEffect(() => () => fake.api.agent.dispose(), [fake])
  document.documentElement.dataset.theme = dark ? 'dark' : 'light'
  document.documentElement.lang = lang
  // Navigation is in memory and exists only in this gallery, never in a shipping entry.
  const api = useMemo(
    () => ({
      ...fake.api,
      openStandalone: async () => setScreen('standalone'),
      openWindow: async (window: string) => setScreen(window as Screen),
      // The chat window is a screen here: the call is handed over as the app does it, then shown.
      openChat: async (chat: Parameters<typeof fake.api.openChat>[0]) => {
        await fake.api.openChat(chat)
        setScreen('chat')
      },
    }),
    [fake],
  )
  const notes = useMemo(() => notesPage(fake.notes), [fake])
  const names: [Screen, string, string][] = [
    ['notes', '메모', 'Notes'],
    ['home', '홈', 'Home'],
    ['agent', '에이전트', 'Agent'],
    ['settings', '설정', 'Settings'],
    ['logs', '로그', 'Logs'],
    ['standalone', '단독버전', 'Standalone'],
    ['confirm', '확인', 'Confirm'],
    ['guide', '러너 안내', 'Runner guide'],
    ['chat', '작은 대화창', 'Small chat'],
  ]
  return (
    <>
      <Theme theme={neutralTheme} mode={dark ? 'dark' : 'light'}>
        <AgentUiI18nProvider lang={lang}>
          <div className="gallery-controls">
            <Text weight="semibold">{lang === 'ko' ? '화면 갤러리 · 가상 데이터' : 'Screen gallery · fake data'}</Text>
            <Selector
              label={lang === 'ko' ? '화면' : 'Screen'}
              value={screen}
              onChange={(s) => setScreen(s as Screen)}
              options={names.map(([value, ko, en]) => ({ value, label: lang === 'ko' ? ko : en }))}
            />
            <Selector
              label={lang === 'ko' ? '상태' : 'State'}
              value={state}
              onChange={(s) => setState(s as FakeState)}
              options={['ready', 'empty', 'no-runner', 'error', 'storage-lost', 'installing', 'starting', 'running', 'expired'].map((value) => ({
                value,
                label: value,
              }))}
            />
            <Button label={lang === 'en' ? '한국어' : 'English'} onClick={() => setLang(lang === 'en' ? 'ko' : 'en')} />
            <Button label={dark ? 'Light' : 'Dark'} onClick={() => setDark(!dark)} />
            <Button label={lang === 'ko' ? '다시 시작' : 'Reset preview'} onClick={() => reset((n) => n + 1)} />
          </div>
        </AgentUiI18nProvider>
      </Theme>
      <div className="gallery-viewport">
        {screen === 'notes' ? (
          <App key={`${screen}-${lang}-${state}-${revision}`} api={api} lang={lang} mode={dark ? 'dark' : 'light'} astryx={notes.astryx}>
            {notes.render(api)}
          </App>
        ) : (
          <App key={`${screen}-${lang}-${state}-${revision}`} api={api} lang={lang} screen={screen} mode={dark ? 'dark' : 'light'} />
        )}
      </div>
    </>
  )
}
createRoot(document.getElementById('root')!).render(<Gallery />)
