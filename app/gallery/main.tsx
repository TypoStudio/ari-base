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
  const [screen, setScreen] = useState<Screen>((new URLSearchParams(location.search).get('screen') as Screen | null) ?? 'notes')
  const [state, setState] = useState<FakeState>((new URLSearchParams(location.search).get('state') as FakeState | null) ?? 'ready')
  const [lang, setLang] = useState<'ko' | 'en'>(new URLSearchParams(location.search).get('lang') === 'ko' ? 'ko' : 'en')
  const [dark, setDark] = useState(false)
  const [revision, reset] = useState(0)
  const fake = useMemo(() => {
    const f = createFakeNotes({ lang, state })
    // `?offers`: the guide window lists what it found on this computer (one used before, one that needs a key).
    if (new URLSearchParams(location.search).has('offers'))
      f.setup.offers = [
        { key: 'server:ollama', kind: 'server', name: 'Ollama', models: 3, modelNames: ['llama3.2', 'qwen2.5'], needsKey: false, usedBefore: true },
        { key: 'server:openai-compat', kind: 'server', name: 'Local API proxy', models: 0, modelNames: [], needsKey: true, usedBefore: false },
        { key: 'cli:codex', kind: 'cli', name: 'Codex', version: '0.40.0', models: 0, modelNames: [], needsKey: false, usedBefore: false },
      ]
    return f
  }, [lang, state, revision])
  useEffect(() => () => fake.api.agent.dispose(), [fake])
  document.documentElement.dataset.theme = dark ? 'dark' : 'light'
  document.documentElement.lang = lang
  // Navigation is in memory and exists only in this gallery, never in a shipping entry.
  const api = useMemo(
    () => ({
      ...fake.api,
      // `?rich` : several accounts of different kinds, the app's built-in model row and found runners.
      ...(new URLSearchParams(location.search).has('rich')
        ? {
            getAgentSettings: async () => {
              const v = await fake.api.getAgentSettings()
              const ko = lang === 'ko'
              return {
                ...v,
                defaultAccountId: 'a_claude',
                accounts: [
                  { id: 'a_claude', provider: 'claude', kind: 'cli' as const, label: 'Claude Code', billing: 'subscription' as const, endpoint: 'claude', models: ['sonnet', 'opus'], managed: true, signedIn: true, protocol: 'stream-json' as const, envCount: 1 },
                  { id: 'a_codex', provider: 'codex', kind: 'cli' as const, label: ko ? '코덱스 (회사)' : 'Codex (work)', billing: 'subscription' as const, endpoint: 'codex', models: [], signedIn: false, oneshot: 'unrestricted' as const, promptInArgv: true },
                  { id: 'a_ollama', provider: 'ollama', kind: 'http' as const, label: 'Ollama', billing: 'local' as const, endpoint: 'http://localhost:11434/v1', models: ['llama3.2', 'qwen2.5', 'gemma3', 'phi4', 'mistral'], tools: 'per-model' as const },
                  { id: 'a_api', provider: 'openai-compat', kind: 'http' as const, label: ko ? '개발용 계정' : 'Development account', billing: 'metered' as const, endpoint: 'https://api.example/v1', models: ['example-model'], hasCredential: true, tools: 'opt-in' as const, usage: { inputTokens: 12000, outputTokens: 2400, costMicros: 1_200_000 } },
                  { id: 'a_builtin', provider: 'llamacpp', kind: 'http' as const, label: 'Gemma 4 E4B', billing: 'local' as const, endpoint: 'unix socket', models: ['gemma-4-e4b'], fixed: true, tools: 'always' as const },
                ],
                detected: [
                  { key: 'ollama2', name: 'LM Studio', provider: 'lmstudio', kind: 'http' as const, baseUrl: 'http://localhost:1234/v1', models: ['demo-model'] },
                  { key: 'proxy', name: 'Local API proxy (127.0.0.1:8317)', provider: 'openai-compat', kind: 'http' as const, baseUrl: 'http://127.0.0.1:8317/v1', models: [], needsKey: true },
                  { key: 'cli:gemini', name: 'Gemini CLI', provider: 'gemini', kind: 'cli' as const, version: '0.9.1' },
                ],
              }
            },
          }
        : {}),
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
    ['guide', 'AI 에이전트 준비', 'AI agent setup'],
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
