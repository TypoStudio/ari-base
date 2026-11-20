// The fetch layer for this server's REST API (the routes `server/start.js` wires). Every call carries the window's
// token as `Authorization: Bearer`; the server reads no cookie (security review §4.5).
import { appInvoke } from './shell'

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
  ) {
    super(`${status} ${code}`)
  }
}

let token: Promise<string | null> | undefined
let renewing: Promise<string | null> | undefined

/**
 * The one place the credential comes from. In an app window the app signs a token for the page
 * (`resolve_window_login`, only while this origin is its own running server) and signs a new one
 * when the server refuses the old (`standalone_renew_login`). An ordinary browser has no token: the
 * server then answers 401, unless it runs with `AUTH_MODE=none`. A remote deployment that logs users
 * in another way replaces this function.
 */
export function windowToken(renew = false): Promise<string | null> {
  const invoke = appInvoke()
  if (!invoke) return Promise.resolve(null)
  if (!renew) return (token ??= invoke<string | null>('resolve_window_login').catch(() => null))
  return (renewing ??= invoke<string>('standalone_renew_login')
    .then((fresh) => {
      token = Promise.resolve(fresh)
      return fresh
    })
    .catch(() => null)
    .finally(() => (renewing = undefined)))
}

function send(method: string, path: string, body: unknown, bearer: string | null) {
  const headers: Record<string, string> = { Accept: 'application/json' }
  if (bearer) headers.Authorization = `Bearer ${bearer}`
  // The server wants JSON on every request that is not a read, even one without a body (415).
  if (method !== 'GET' && method !== 'HEAD') headers['Content-Type'] = 'application/json'
  return fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
}

/** One JSON request. Throws ApiError for any answer but 2xx; 204 resolves to undefined. */
export async function api<T>(method: string, path: string, body?: unknown): Promise<T> {
  const sent = await windowToken()
  let res = await send(method, path, body, sent)
  if (res.status === 401 && appInvoke()) {
    // Another request may have renewed it meanwhile; renew only if not.
    const current = await windowToken()
    const fresh = current !== sent ? current : await windowToken(true)
    if (fresh) res = await send(method, path, body, fresh)
  }
  if (!res.ok) {
    const answer = (await res.json().catch(() => ({}))) as { error?: string }
    throw new ApiError(res.status, answer.error ?? 'http')
  }
  return (res.status === 204 ? undefined : await res.json()) as T
}
