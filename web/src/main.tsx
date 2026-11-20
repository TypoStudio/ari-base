// Entry. Astryx's CSS first, then @ari/agent-ui's, then this app's (order matters, P0). Also where
// the base (base/) meets the sample (notes/).
import '@astryxdesign/core/reset.css'
import '@astryxdesign/core/astryx.css'
import '@astryxdesign/theme-neutral/theme.css'
import '@ari/agent-ui/agent-ui.css'
import './base/web.css'
import './notes/notes.css'

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import type { AgentSide } from './base/agent/agent'
import { createAppAgent } from './base/agent/app'
import { App } from './base/App'
import { browserLang } from './base/text'
import { NotesCard } from './notes/NotesCard'
import { addNote } from './notes/notesApi'

const lang = browserLang()
document.documentElement.lang = lang

// `vite --mode fake` / `build:fake`: the in-memory agent, loaded only in that mode so the default
// build does not carry it. It plays the sample's script, and its add_note tool writes through the
// same REST route as the card.
const agent: Promise<AgentSide> =
  import.meta.env.MODE === 'fake'
    ? Promise.all([import('./base/agent/fake'), import('./notes/fake')]).then(([m, notes]) =>
        m.createFakeAgent({
          lang,
          seed: notes.notesSeed(lang),
          tools: { add_note: (args) => addNote(args as { title: string; body?: string }) },
          reply: notes.notesReply(lang),
        }),
      )
    : Promise.resolve(createAppAgent({ lang }))

void agent.then((a) =>
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <App agent={a} lang={lang} cards={<NotesCard />} />
    </StrictMode>,
  ),
)
