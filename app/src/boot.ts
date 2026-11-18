// How the app's Vue pages start, and tell `ui_update` that they did.

import { invoke } from '@tauri-apps/api/core'
import type { App } from 'vue'

/**
 * A setup or render error does not make a production `mount()` throw: Vue logs it and carries on,
 * so "mount returned" says nothing. Only a mount that raised no error reports a good boot, which
 * leaves a page that failed to start to be counted as a missed boot.
 */
export function mountAndReportBoot(app: App): void {
  let failed = false
  app.config.errorHandler = (error) => {
    failed = true
    console.error(error)
  }
  app.mount('#app')
  if (!failed) void invoke('ui_booted').catch(() => {})
}
