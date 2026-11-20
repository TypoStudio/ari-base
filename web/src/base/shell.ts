// Inside one of the app's windows, or an ordinary browser. The app puts its IPC global into the
// windows it opens (`withGlobalTauri`); a page in a browser has none. Which commands a server page
// may call is the app's list `command_names::CONNECTED_SERVER`.
export type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>

interface AppGlobal {
  __TAURI__?: { core?: { invoke?: Invoke } }
}

/** The app's IPC, or null in an ordinary browser. */
export function appInvoke(): Invoke | null {
  return (globalThis as AppGlobal).__TAURI__?.core?.invoke ?? null
}

/** Opens an http(s) link outside this page: in a window of the app (no IPC there), or a browser tab. */
export function openLink(url: string) {
  const invoke = appInvoke()
  if (invoke) void invoke('open_external_window', { url, tabbed: true }).catch(() => {})
  else window.open(url, '_blank', 'noopener,noreferrer')
}
