declare const __BRAND__: {
  productName: string
  slug: string
  standaloneLabel: { ko: string; en: string }
  managedLogin: string[]
}

// Set only by the native settings-window initialization script; never read from a URL.
interface Window { __APP_SHOW_UPDATES__?: boolean }
