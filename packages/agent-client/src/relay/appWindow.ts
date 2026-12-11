// A window of the app uses this computer's agent without pairing (IST-86-4).
//
// A browser pairs: a deep link, two codes a person compares, an approval the app stores. A window of
// the desktop app does not, because the threat that ceremony answers — the server swapping the two
// public keys it relays — cannot arise: this page hands its public key to the app over IPC, and the
// app hands back its own. What the person did instead is pick this server on the app's own picker
// and sign in to it.
//
// So the window's credential is the **public half of a key this document made**, approved by the
// app for as long as this document lives (`shell/agent_window.rs` in `standalone/`). Nothing here is
// stored: not the key (`createEphemeralIdentity`), not the pairing (`relay-pairing:` stays the
// browser's), and nothing is announced to sibling tabs — the app windows share one WebKit data
// store, and a pairing one of them wrote would send the others to a key they do not hold.
//
// The app decides by the window's origin (T1 the bundled screen, T2 the running standalone's pages,
// design §5.1) and answers `ready` or `unavailable`. A server the app's feature trusts (T3, the
// `servers` module and `AppFeature.server_trust`) may also answer `needs_enrollment`: the window's
// account is not connected to this computer yet, and the page connects it with `enrollAppWindow` —
// a request whose shape is that server's own business, which the app hands to its feature unread.
//
// The loopback is reached over IPC rather than over the socket (`appWindowFetch`): an https page in
// WKWebView cannot fetch `http://127.0.0.1`. The frames are the sealed ones `RelayClient` builds,
// unchanged, so the relay protocol is the same on both roads.
//
// Kept free of Vue and of `@/api/client`, like `pairing.ts`: the store injects what it needs, and the
// tests stand this up in node.

import type { BrowserIdentity } from './crypto/identityStore'
import type { PairedDevice } from './pairing'

/** What `agent_window_status` answers. */
export interface AppWindowStatus {
  state: 'ready' | 'needs_enrollment' | 'unavailable'
  reason?: string | null
  /**
   * How far the window is trusted when it may attach: `bundled` (T1), `standalone` (T2) or `server`
   * (T3). Absent from an older app and from `unavailable`.
   */
  level?: 'bundled' | 'standalone' | 'server' | null
}

/**
 * The reasons the app gives (`Refusal::code` in `shell/agent_window.rs`; its test
 * `the_reason_codes_are_the_ones_the_page_knows` names exactly these). Anything else reads `unknown`.
 */
export const APP_WINDOW_REASONS = [
  'not_server_window',
  'insecure_origin',
  'not_trusted',
  'unavailable',
  'document_changed',
  'not_attached',
  'bad_key',
  'bad_request',
] as const

export type AppWindowReason = (typeof APP_WINDOW_REASONS)[number]

/** A refusal with the app's reason code, or `unknown` for anything else that went wrong. */
export class AppWindowError extends Error {
  constructor(readonly reason: AppWindowReason | 'needs_enrollment' | 'unknown') {
    super(reason)
    this.name = 'AppWindowError'
  }
}

export function asReason(value: unknown): AppWindowReason | 'unknown' {
  const text = typeof value === 'string' ? value : String((value as Error)?.message ?? value ?? '')
  return (APP_WINDOW_REASONS as readonly string[]).includes(text)
    ? (text as AppWindowReason)
    : 'unknown'
}

export type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>

/**
 * Whether this page is a window of the new desktop app, and if so what it may do.
 *
 * `null` means "not that app": an ordinary browser never gets here (the caller checks `isTauri()`
 * first), and the old desktop shell has no such command, so its invoke rejects. Any answer at all —
 * `unavailable` included — means the new app is there and has spoken.
 */
export async function probeAppWindow(invoke: Invoke): Promise<AppWindowStatus | null> {
  try {
    const status = await invoke<AppWindowStatus>('agent_window_status')
    if (!status || typeof status !== 'object' || typeof status.state !== 'string') return null
    return status
  } catch {
    return null
  }
}

export interface AppWindowDeps {
  invoke: Invoke
  /** This document's key. The same one for every call in one document. */
  identity: () => Promise<BrowserIdentity>
}

/**
 * Approves this document's key and answers what the loopback is opened with.
 *
 * Throws `AppWindowError` with the app's reason when the window may not have the agent.
 */
export async function connectAppWindow(deps: AppWindowDeps): Promise<PairedDevice> {
  const status = await probeAppWindow(deps.invoke)
  if (!status) throw new AppWindowError('unavailable')
  // A T3 window whose account this computer is not connected to yet: `enrollAppWindow` first.
  if (status.state === 'needs_enrollment') throw new AppWindowError('needs_enrollment')
  if (status.state !== 'ready') throw new AppWindowError(asReason(status.reason))

  const identity = await deps.identity()
  try {
    return await deps.invoke<PairedDevice>('agent_window_attach', {
      browserKeyId: identity.browserKeyId,
      browserPublicKey: identity.publicSignJwk,
    })
  } catch (e) {
    throw new AppWindowError(asReason(e))
  }
}

/**
 * Connects this computer to the account of a T3 window (`needs_enrollment`), with `request` — what
 * the server's own registration needs, which the app hands to its feature unread (at most 16 KiB of
 * JSON). Answers what the feature answers. A refusal is an `AppWindowError` with the app's reason,
 * or the feature's own code read as `unknown`.
 */
export async function enrollAppWindow(invoke: Invoke, request: Record<string, unknown>): Promise<unknown> {
  try {
    return await invoke<unknown>('agent_window_enroll', { request })
  } catch (e) {
    throw new AppWindowError(asReason(e))
  }
}

/**
 * The page's "connect again" after the person said no, or after the connection was ended (T3).
 * Answers whether anything changed; `false` for a window that has nothing to retry, or an app
 * without the command.
 */
export async function retryAppWindow(invoke: Invoke): Promise<boolean> {
  try {
    return (await invoke<boolean>('agent_window_retry')) === true
  } catch {
    return false
  }
}

interface RelayedResponse {
  status: number
  contentType?: string | null
  body: string
}

/**
 * A `fetch` for `RelayClient` that goes over IPC (`agent_loopback_frame`) instead of the socket.
 *
 * Only the path, the method, the body and the two headers the `/v1` surface reads are handed over;
 * `Origin` and `Host` are the app's to set. A rejected invoke is thrown as a network failure, which
 * the client reads as `DISCONNECTED` — the same as a closed port.
 */
export function appWindowFetch(invoke: Invoke): typeof fetch {
  return async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
    const url = new URL(raw)
    const headers: Array<[string, string]> = []
    new Headers(init?.headers).forEach((value, name) => {
      headers.push([name, value])
    })
    const body = typeof init?.body === 'string' ? init.body : null
    const relayed = await invoke<RelayedResponse>('agent_loopback_frame', {
      path: url.pathname + url.search,
      method: init?.method ?? 'GET',
      headers,
      body,
    }).catch((e: unknown) => {
      throw new TypeError(`loopback relay failed: ${String((e as Error)?.message ?? e)}`)
    })
    const nullBody = relayed.status === 204 || relayed.status === 304 || relayed.body === ''
    return new Response(nullBody ? null : relayed.body, {
      status: relayed.status,
      headers: relayed.contentType ? { 'content-type': relayed.contentType } : {},
    })
  }
}
