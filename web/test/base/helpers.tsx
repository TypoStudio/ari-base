// Rendering the app at a path (with the dashboard cards a test hands it), and the real standalone
// server (server/start.js) to talk to.
import { spawn } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import readline from 'node:readline'
import type { ReactNode } from 'react'
import { render } from '@testing-library/react'
import type { Lang } from '@ari/agent-ui'
import type { AgentSide } from '../../src/base/agent/agent'
import { App } from '../../src/base/App'

export function renderApp(agent: AgentSide, at = '/', lang: Lang = 'ko', cards?: ReactNode) {
  history.replaceState(null, '', at)
  return render(<App agent={agent} lang={lang} cards={cards} />)
}

export const SECRET = crypto.randomBytes(32).toString('hex')

/** An HS256 token the way the app signs one: `web` for its standalone server's windows, `mcp` for its tool calls. */
export function signToken(expiresIn = 300, aud: 'web' | 'mcp' = 'web') {
  const b64 = (v: unknown) => Buffer.from(JSON.stringify(v)).toString('base64url')
  const now = Math.floor(Date.now() / 1000)
  const body = `${b64({ alg: 'HS256', typ: 'JWT' })}.${b64({ sub: 'local', aud, iat: now, exp: now + expiresIn })}`
  return `${body}.${crypto.createHmac('sha256', SECRET).update(body).digest('base64url')}`
}

export interface TestServer {
  origin: string
  /** A fetch that sends `/api/...` to this server, for `vi.stubGlobal('fetch', …)`. */
  fetch: typeof fetch
  /** One `tools/call` at `/api/mcp`, as the app's tool host makes it with an `mcp` token (2025 era, no handshake). */
  callTool: (name: string, args: Record<string, unknown>) => Promise<{ isError?: boolean; structuredContent?: Record<string, unknown> }>
  stop: () => Promise<void>
}

/** server/start.js as the app's Supervisor starts it: token auth, stdin control, a fresh data folder. */
export async function startServer(): Promise<TestServer> {
  const dataDir = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'ari-web-test-')), 'data')
  const child = spawn(process.execPath, [path.resolve(import.meta.dirname, '../../../server/start.js')], {
    env: { PATH: process.env.PATH, STANDALONE_DATA_DIR: dataDir, STANDALONE_JWT_SECRET: SECRET, STANDALONE_CONTROL: 'stdin', STANDALONE_WEB_DIR: path.join(dataDir, 'no-web') },
    stdio: ['pipe', 'pipe', 'ignore'],
  })
  const ready = await new Promise<{ origin: string; port: number }>((resolve, reject) => {
    readline.createInterface({ input: child.stdout! }).on('line', (line) => {
      let e: { event?: string; origin: string; port: number }
      try {
        e = JSON.parse(line)
      } catch {
        return
      }
      if (e.event === 'ready') resolve(e)
      if (e.event === 'error') reject(new Error(line))
    })
    child.once('exit', (code) => reject(new Error(`server exited ${code}`)))
  })
  const exited = new Promise<void>((r) => child.once('exit', () => r()))
  const fetch = nodeFetch(ready.port)
  return {
    origin: ready.origin,
    fetch,
    callTool: async (name, args) => {
      const res = await fetch('/api/mcp', {
        method: 'POST',
        headers: { Authorization: `Bearer ${signToken(300, 'mcp')}`, 'Content-Type': 'application/json', Accept: 'application/json, text/event-stream' },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }),
      })
      const reply = (await res.json()) as { result?: { isError?: boolean; structuredContent?: Record<string, unknown> }; error?: unknown }
      if (!res.ok || !reply.result) throw new Error(`/api/mcp ${res.status}: ${JSON.stringify(reply)}`)
      return reply.result
    },
    stop: async () => {
      child.stdin!.write('{"cmd":"stop"}\n')
      await exited
      fs.rmSync(path.dirname(dataDir), { recursive: true, force: true })
    },
  }
}

// happy-dom's fetch applies CORS from its own document origin; this sends the request as the
// served page would, same-origin, over node:http.
function nodeFetch(port: number): typeof fetch {
  return ((input: string, init: RequestInit = {}) =>
    new Promise<Response>((resolve, reject) => {
      const headers = { ...(init.headers as Record<string, string>), Host: `127.0.0.1:${port}` }
      const req = http.request({ host: '127.0.0.1', port, path: input, method: init.method ?? 'GET', headers }, (res) => {
        const chunks: Buffer[] = []
        res.on('data', (c: Buffer) => chunks.push(c))
        res.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8')
          resolve(new Response(res.statusCode === 204 ? null : text, { status: res.statusCode, headers: { 'Content-Type': String(res.headers['content-type'] ?? '') } }))
        })
      })
      req.on('error', reject)
      req.end(init.body as string | undefined)
    })) as typeof fetch
}
