// Entry. Astryx's CSS first, then @ari/agent-ui's, then this app's (order matters, P0).
import '@astryxdesign/core/reset.css'
import '@astryxdesign/core/astryx.css'
import '@astryxdesign/theme-neutral/theme.css'
import '@ari/agent-ui/agent-ui.css'
import './web.css'

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import type { AgentSide } from './agent/agent'
import { createAppAgent } from './agent/app'
import { App } from './App'
import { addNote } from './notes/notesApi'
import { browserLang } from './text'

const lang = browserLang()
document.documentElement.lang = lang

// `vite --mode fake` / `build:fake`: the in-memory agent, loaded only in that mode so the default
// build does not carry it. Its add_note tool writes through the same REST route as the card.
const agent: Promise<AgentSide> =
  import.meta.env.MODE === 'fake'
    ? import('./agent/fake').then((m) => m.createFakeAgent({ lang, seed: true, tools: { add_note: (args) => addNote(args as { title: string; body?: string }) } }))
    : Promise.resolve(createAppAgent({ lang }))

void agent.then((a) =>
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <App agent={a} lang={lang} />
    </StrictMode>,
  ),
)
