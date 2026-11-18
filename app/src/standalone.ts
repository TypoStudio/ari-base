// The 단독버전 page's entry (IST-86-5). Its own page, so that its IPC can be its own capability.

import { createApp } from 'vue'
import { mountAndReportBoot } from './boot'
import Standalone from './Standalone.vue'
import './theme.css'
import './base.css'

// The OS appearance, as in the settings window (`main.ts`).
const dark = window.matchMedia('(prefers-color-scheme: dark)')
const applyTheme = () => {
  document.documentElement.dataset.theme = dark.matches ? 'dark' : 'light'
}
applyTheme()
dark.addEventListener('change', applyTheme)

document.documentElement.lang = (navigator.language || '').toLowerCase().startsWith('ko') ? 'ko' : 'en'
mountAndReportBoot(createApp(Standalone))
