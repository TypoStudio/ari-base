declare const __BRAND__: {
  productName: string
  slug: string
  standaloneLabel: { ko: string; en: string }
  managedLogin: string[]
  /** brand.json `tray`: whether the app has a tray/menu-bar icon. */
  tray: boolean
  /** brand.json `pickerAgent`: whether the server picker offers the agent's conversations. */
  pickerAgent: boolean
  /** brand.json `copyright`: the line shown as is in Settings → General → About. */
  copyright: string
  /** brand.json `repoUrl`: the https address of the code; `null` shows no link. */
  repoUrl: string | null
}

// The optional modules this build carries (scripts/modules.mjs). Read where it is used, never cached:
// tests set it on globalThis per case.
declare const __MODULES__: readonly ('servers' | 'standalone' | 'localmodel')[]

// Set only by the native window initialization scripts; never read from a URL.
interface Window {
  __APP_SHOW_UPDATES__?: boolean
  __APP_SHOW_ACCOUNTS__?: boolean
  __APP_FOCUS_CONVERSATION__?: string
  /** The chat window's: what the screen that opened it handed over (`open_chat_window`). */
  __APP_CHAT__?: unknown
}
