#!/usr/bin/env node
// Loopback WebSocket/SSE probe server (RLY-0-3 follow-up).
//
// The question is not whether our app can speak WebSocket — it is whether a page served over HTTPS
// may hold one open to 127.0.0.1 in each browser: mixed-content rules, Chrome's local-network
// permission, Safari's loopback handling, and what a background tab does to the connection. None of
// that depends on the relay app, so this answers it without building or signing one. Zero
// dependencies: the handshake and framing are the few lines RFC 6455 asks for.
//
//   node ws-probe-server.mjs --origin https://tracker.example.com [--port 27499]
//
// Binds 127.0.0.1 only (design §6). Every request is logged with the headers the results table
// asks for. Throwaway, like the rest of desktop/spike.

import http from 'node:http'
import crypto from 'node:crypto'

const args = process.argv.slice(2)
const flag = (name, fallback) => {
  const i = args.indexOf(name)
  return i >= 0 ? args[i + 1] : fallback
}
const PORT = Number(flag('--port', '27499'))
const ORIGINS = args.flatMap((a, i) => (a === '--origin' ? [args[i + 1]] : []))
if (!ORIGINS.length) {
  console.error('usage: node ws-probe-server.mjs --origin https://<site> [--origin …] [--port 27499]')
  process.exit(1)
}

function log(req, outcome) {
  const h = (k) => req.headers[k] ?? '-'
  console.error(
    `[req] ${req.method} ${req.url} | Origin=${h('origin')} | Sec-Fetch-Site=${h('sec-fetch-site')}` +
      ` | Sec-Fetch-Mode=${h('sec-fetch-mode')} | ACR-Private-Network=${h('access-control-request-private-network')}` +
      ` | ACR-Local-Network=${h('access-control-request-local-network')} | UA=${h('user-agent')} -> ${outcome}`,
  )
}

const allowed = (origin) => !!origin && ORIGINS.includes(origin)

function cors(req, res) {
  const origin = req.headers.origin
  if (!allowed(origin)) return false
  res.setHeader('Access-Control-Allow-Origin', origin)
  res.setHeader('Vary', 'Origin')
  return true
}

const server = http.createServer((req, res) => {
  if (req.method === 'OPTIONS') {
    if (!cors(req, res)) {
      res.writeHead(403).end()
      return log(req, '403 preflight origin')
    }
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, OPTIONS')
    res.setHeader('Access-Control-Allow-Headers', 'content-type')
    res.setHeader('Access-Control-Max-Age', '600')
    // Both spellings: Chrome's older Private Network Access and the newer Local Network Access.
    if (req.headers['access-control-request-private-network']) res.setHeader('Access-Control-Allow-Private-Network', 'true')
    if (req.headers['access-control-request-local-network']) res.setHeader('Access-Control-Allow-Local-Network', 'true')
    res.writeHead(204).end()
    return log(req, '204 preflight')
  }
  if (!cors(req, res)) {
    res.writeHead(403, { 'content-type': 'text/plain' }).end('origin not allowed')
    return log(req, '403 origin')
  }
  if (req.method === 'GET' && req.url === '/v1/capabilities') {
    res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ probe: true, ws: true }))
    return log(req, '200 capabilities')
  }
  if (req.method === 'POST' && req.url === '/v1/echo') {
    let body = ''
    req.on('data', (c) => (body += c))
    req.on('end', () => {
      res.writeHead(200, { 'content-type': 'application/json' }).end(body || '{}')
      log(req, '200 echo')
    })
    return
  }
  if (req.method === 'GET' && req.url === '/v1/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' })
    let n = 0
    const t = setInterval(() => res.write(`event: tick\ndata: ${JSON.stringify({ n: ++n, at: Date.now() })}\n\n`), 1000)
    req.on('close', () => {
      clearInterval(t)
      console.error(`[sse] stream closed after ${n} ticks`)
    })
    return log(req, '200 sse open')
  }
  res.writeHead(404).end()
  log(req, '404')
})

// ── WebSocket (RFC 6455, the minimum) ──────────────────────────────────────
const GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'

function frame(text) {
  const payload = Buffer.from(text)
  const len = payload.length
  const head = len < 126 ? Buffer.from([0x81, len]) : Buffer.from([0x81, 126, len >> 8, len & 0xff])
  return Buffer.concat([head, payload])
}

/** Client frames are masked (RFC 6455 §5.3). Enough for small text frames and close. */
function readFrames(buf, onText, onClose) {
  let off = 0
  while (buf.length - off >= 6) {
    const op = buf[off] & 0x0f
    let len = buf[off + 1] & 0x7f
    let p = off + 2
    if (len === 126) {
      if (buf.length - off < 8) break
      len = buf.readUInt16BE(p)
      p += 2
    }
    if (buf.length < p + 4 + len) break
    const mask = buf.subarray(p, p + 4)
    const data = Buffer.from(buf.subarray(p + 4, p + 4 + len))
    for (let i = 0; i < data.length; i++) data[i] ^= mask[i % 4]
    if (op === 0x1) onText(data.toString())
    if (op === 0x8) onClose()
    off = p + 4 + len
  }
  return buf.subarray(off)
}

server.on('upgrade', (req, socket) => {
  if (req.url !== '/v1/ws' || !allowed(req.headers.origin)) {
    socket.end('HTTP/1.1 403 Forbidden\r\n\r\n')
    return log(req, '403 ws')
  }
  const accept = crypto.createHash('sha1').update(req.headers['sec-websocket-key'] + GUID).digest('base64')
  socket.write(
    'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n' +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  )
  log(req, '101 ws open')
  let n = 0
  const t = setInterval(() => socket.write(frame(JSON.stringify({ type: 'tick', n: ++n, at: Date.now() }))), 1000)
  let pending = Buffer.alloc(0)
  const close = () => {
    clearInterval(t)
    socket.end()
  }
  socket.on('data', (chunk) => {
    pending = readFrames(Buffer.concat([pending, chunk]), (text) => socket.write(frame(text)), close)
  })
  socket.on('close', () => {
    clearInterval(t)
    console.error(`[ws] closed after ${n} ticks`)
  })
  socket.on('error', () => clearInterval(t))
})

server.listen(PORT, '127.0.0.1', () => {
  console.error(`[probe] listening on http://127.0.0.1:${PORT} — allowed origins: ${ORIGINS.join(', ')}`)
})
