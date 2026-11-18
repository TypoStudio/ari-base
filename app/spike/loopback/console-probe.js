// Paste into the devtools console of the deployed site (e.g. https://tracker.example.com), with
// ws-probe-server.mjs running on this machine. Console code runs with the page's own origin and
// permissions, so what it measures is what the app would get.
//
// Five checks, then a background check you drive: switch to another tab when told, come back when
// told. The result prints as a table and as one JSON line to paste back.
;(async (PORT = 27499) => {
  const base = `http://127.0.0.1:${PORT}`
  const R = { ua: navigator.userAgent, origin: location.origin, at: new Date().toISOString() }
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
  const say = (m) => console.log(`%c[probe] ${m}`, 'color:#2563eb;font-weight:bold')

  // 1. plain fetch
  try {
    const t0 = performance.now()
    const r = await fetch(`${base}/v1/capabilities`)
    R.fetch = `${r.status} ${Math.round(performance.now() - t0)}ms`
  } catch (e) { R.fetch = `FAIL ${e}` }

  // 2. POST JSON (forces a preflight)
  try {
    const r = await fetch(`${base}/v1/echo`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{"ping":1}' })
    R.postJson = `${r.status} ${await r.text()}`
  } catch (e) { R.postJson = `FAIL ${e}` }

  // 3. SSE and 4. WebSocket, both kept open through the background check
  const sse = { ticks: 0, errors: 0, gaps: [], last: 0 }
  const ws = { ticks: 0, closes: 0, errors: 0, gaps: [], last: 0, echoMs: null, opened: false }
  let hidden = false
  const note = (s) => {
    const now = Date.now()
    if (s.last) s.gaps.push({ gap: now - s.last, hidden })
    s.last = now
    s.ticks++
  }
  let es
  try {
    es = new EventSource(`${base}/v1/events`)
    es.addEventListener('tick', () => note(sse))
    es.onerror = () => sse.errors++
  } catch (e) { R.sse = `FAIL ${e}` }

  let sock
  try {
    sock = new WebSocket(`ws://127.0.0.1:${PORT}/v1/ws`)
    let sentAt = 0
    sock.onopen = () => { ws.opened = true; sentAt = performance.now(); sock.send('{"type":"echo"}') }
    sock.onmessage = (m) => {
      const d = JSON.parse(m.data)
      if (d.type === 'echo' && ws.echoMs === null) ws.echoMs = Math.round(performance.now() - sentAt)
      if (d.type === 'tick') note(ws)
    }
    sock.onerror = () => ws.errors++
    sock.onclose = (e) => { ws.closes++; ws.closeCode = e.code }
  } catch (e) { R.ws = `FAIL ${e}` }

  say('포그라운드 20초 측정 중… 이 탭에 그대로 두세요')
  await sleep(20_000)
  const fgSse = sse.ticks, fgWs = ws.ticks

  document.addEventListener('visibilitychange', () => { hidden = document.hidden })
  say('지금 다른 탭으로 옮기고 60초 뒤에 돌아오세요. 돌아오면 자동으로 결과가 나옵니다.')
  await new Promise((resolve) => {
    let leftAt = 0
    const onVis = () => {
      if (document.hidden) leftAt = Date.now()
      else if (leftAt && Date.now() - leftAt >= 55_000) { document.removeEventListener('visibilitychange', onVis); resolve() }
      else if (leftAt) say(`${Math.round((Date.now() - leftAt) / 1000)}초만 있었습니다. 60초 이상 다른 탭에 있다 오세요.`)
    }
    document.addEventListener('visibilitychange', onVis)
  })
  await sleep(3_000)

  const maxGap = (s, h) => Math.max(0, ...s.gaps.filter((g) => g.hidden === h).map((g) => g.gap))
  R.sse = R.sse ?? `${fgSse} ticks/20s fg · errors ${sse.errors} · max gap fg ${maxGap(sse, false)}ms / bg ${maxGap(sse, true)}ms · total ${sse.ticks}`
  R.ws = R.ws ?? `${ws.opened ? 'open' : 'NOT OPENED'} · ${fgWs} ticks/20s fg · echo ${ws.echoMs}ms · closes ${ws.closes}${ws.closeCode ? ` (code ${ws.closeCode})` : ''} · errors ${ws.errors} · max gap fg ${maxGap(ws, false)}ms / bg ${maxGap(ws, true)}ms · total ${ws.ticks}`
  es?.close()
  sock?.close()

  console.table(R)
  say('아래 한 줄을 복사해서 전달해 주세요')
  console.log(JSON.stringify(R))
})()
