import { createApp } from 'vue'
import App from './App.vue'
import { mountAndReportBoot } from './boot'
import Confirm from './Confirm.vue'
import Logs from './Logs.vue'
import './theme.css'
import './base.css'

// `theme.css` is a verbatim copy of `web/public/themes/damchae.css` — the product's default theme,
// and the source of every colour, space, radius and type token this window uses. It is vendored
// rather than imported because `relay/` is a separate Vite app with no path into `web/`; keep it
// byte-identical so a re-sync is `diff desktop/src/theme.css web/public/themes/damchae.css`.
//
// The web app lets a signed-in user pick a theme and writes it to `<html data-theme>`. This window
// has no such user — one app is connected to several deployment servers at once, so there is no
// single organisation whose theme it should follow. It tracks the OS appearance instead, which is
// what a settings window is expected to do.
const dark = window.matchMedia('(prefers-color-scheme: dark)')
const applyTheme = () => {
  document.documentElement.dataset.theme = dark.matches ? 'dark' : 'light'
}
applyTheme()
dark.addEventListener('change', applyTheme)

// Three windows, one bundle. Rust opens each at its own hash (`#confirm`, `#logs`); they are
// screens the app raises, not routes the user navigates to, so a hash lookup does the job a router
// would be the largest dependency here to do.
const SCREENS: Record<string, unknown> = { '#confirm': Confirm, '#logs': Logs }
mountAndReportBoot(createApp((SCREENS[window.location.hash] ?? App) as typeof App))
