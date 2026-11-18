// P0 test bench for Astryx inside the Tauri webview (design §6.2 "P0 확인 항목").
// Not product UI: every check prints its result on the page so a human can read it in the real window.
import '@astryxdesign/core/reset.css'
import '@astryxdesign/core/astryx.css'
import '@astryxdesign/theme-neutral/theme.css'
import './bench.css'

import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { Theme } from '@astryxdesign/core/theme'
import { InternationalizationProvider } from '@astryxdesign/core/i18n'
import { neutralTheme } from '@astryxdesign/theme-neutral/built'
import koKR from '@astryxdesign/core/locales/ko-KR.generated.js'
import { installErrorCapture } from './errors'
import { App } from './App'

installErrorCapture()

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Theme theme={neutralTheme}>
      <InternationalizationProvider locale="ko-KR" messages={{ 'ko-KR': koKR }}>
        <App />
      </InternationalizationProvider>
    </Theme>
  </StrictMode>,
)
