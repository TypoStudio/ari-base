#!/usr/bin/env node
// Plays the desktop app's side of the run contract (docs/public/standalone-run-contract.md)
// against a built Standalone package, or against this checkout, and checks it end to end. The app's own side is
// app/src-tauri/src/base/standalone/server.rs; test/base/contract.test.js covers the same contract in the
// unit tests, and this script is the same steps against what a package actually ships.
//
//   node server/scripts/run-package.mjs --pkg <out>/stage/darwin-arm64 [--data DIR] [--keep]
//   node server/scripts/run-package.mjs [--data DIR]          # this checkout (this node, ../start.js)
//
// Steps: first start on an empty data folder → tokens (aud web/mcp, wrong or missing aud refused)
// → notes over REST and over /api/mcp → the page at / → a second instance is refused (LOCKED) →
// stop → restart on the same port with the data → SIGKILL, restart takes the stale lock → stdin EOF
// stops it. Prints one JSON summary line at the end. --keep leaves the data folder in place.
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";

const HERE = import.meta.dirname;
const argv = process.argv.slice(2);
const opt = (n, d) => { const i = argv.indexOf(`--${n}`); return i >= 0 ? argv[i + 1] : d; };
const PKG = opt("pkg") && path.resolve(opt("pkg"));
const DATA = path.resolve(opt("data", fs.mkdtempSync(path.join(os.tmpdir(), "standalone-run-"))));
const KEEP = argv.includes("--keep");
const IS_WINDOWS = process.platform === "win32";
const NODE = PKG ? path.join(PKG, JSON.parse(fs.readFileSync(path.join(PKG, "manifest.json"), "utf8")).entry.node) : process.execPath;
const START = PKG ? path.join(PKG, "server", "start.js") : path.join(HERE, "..", "start.js");
// As the app does: a new secret for every start (security review S-17).
let secret = null;

const results = { pkg: PKG || "(source)", node: NODE };
const children = new Set();
function check(name, ok, detail = "") {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? "  — " + detail : ""}`);
  if (!ok) {
    for (const c of children) c.kill("SIGKILL");
    process.exit(1);
  }
}

// ── the app side of the contract ─────────────────────────────────────────────

function startServer() {
  secret = crypto.randomBytes(32).toString("hex");
  const t = performance.now();
  const child = spawn(NODE, [START], {
    env: {
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      ...(IS_WINDOWS ? { SystemRoot: process.env.SystemRoot, TEMP: process.env.TEMP, USERPROFILE: process.env.USERPROFILE } : {}),
      STANDALONE_DATA_DIR: DATA,
      STANDALONE_JWT_SECRET: secret,
      STANDALONE_CONTROL: "stdin",
    },
    stdio: ["pipe", "pipe", "ignore"],
  });
  children.add(child);
  child.on("exit", () => children.delete(child));
  const events = [];
  const waiters = [];
  readline.createInterface({ input: child.stdout }).on("line", (line) => {
    let ev;
    try { ev = JSON.parse(line); } catch { ev = { event: "garbage", line }; }
    events.push(ev);
    for (const w of [...waiters]) if (w.match(ev)) { waiters.splice(waiters.indexOf(w), 1); w.resolve(ev); }
  });
  const exited = new Promise((r) => child.once("exit", (code, signal) => r({ code, signal })));
  const next = (match, ms = 30000) => new Promise((resolve, reject) => {
    const hit = events.find(match);
    if (hit) return resolve(hit);
    waiters.push({ match, resolve });
    setTimeout(() => reject(new Error(`timeout waiting for event; got ${JSON.stringify(events)}`)), ms).unref();
    exited.then(() => setTimeout(() => reject(new Error(`server exited; events ${JSON.stringify(events)}`)), 200));
  });
  const ready = next((e) => e.event === "ready" || e.event === "error").then((e) => ({ ...e, wallMs: Math.round(performance.now() - t) }));
  const send = (msg) => child.stdin.write(JSON.stringify(msg) + "\n");
  return { child, ready, next, send, exited, events };
}

const stagesOf = (server) => server.events.filter((e) => e.event === "progress").map((e) => e.stage).join(" ");

// What Supervisor::sign_token signs: HS256, sub local, an audience, fifteen minutes.
function sign(aud, { ttl = 15 * 60, key = secret } = {}) {
  const b64 = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
  const iat = Math.floor(Date.now() / 1000);
  const body = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ sub: "local", ...(aud && { aud }), iat, exp: iat + ttl })}`;
  return `${body}.${crypto.createHmac("sha256", key).update(body).digest("base64url")}`;
}

async function call(origin, method, p, token, body) {
  const headers = { ...(token && { Authorization: `Bearer ${token}` }) };
  if (body !== undefined) Object.assign(headers, { "Content-Type": "application/json", Accept: "application/json, text/event-stream" });
  const r = await fetch(origin + p, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  return { status: r.status, headers: r.headers, json: await r.json().catch(() => null) };
}
const rpc = (origin, token, method, params = {}) => call(origin, "POST", "/api/mcp", token, { jsonrpc: "2.0", id: 1, method, params });

// ── run ──────────────────────────────────────────────────────────────────────

fs.rmSync(DATA, { recursive: true, force: true });

// 1. First start on an empty data folder.
let s = startServer();
let ready = await s.ready;
check("first start: ready", ready.event === "ready", ready.event === "ready" ? `${ready.wallMs} ms wall, ${ready.timingsMs.listen} ms in-process` : JSON.stringify(ready));
check("first start: progress stages in order, before ready", stagesOf(s) === "data-init listen" && s.events.at(-1).event === "ready", stagesOf(s));
check("ready line: contract 1, its own loopback origin, no account", ready.contract === 1 && ready.origin === `http://127.0.0.1:${ready.port}` && ready.admin === undefined && ready.freshDatabase === true,
  JSON.stringify({ contract: ready.contract, origin: ready.origin, freshDatabase: ready.freshDatabase }));
results.firstStartMs = ready.wallMs;
const { origin, port } = ready;
// Windows has no mode bits; the files are protected by the user profile's ACL.
if (!IS_WINDOWS) {
  const modes = ["server.json", "server.lock", "app.db"].map((f) => (fs.statSync(path.join(DATA, f)).mode & 0o777).toString(8));
  check("data files are private", modes.every((m) => m === "600"), modes.join(" "));
}

// 2. Tokens: each audience at its own routes, nothing else.
const web = sign("web");
const mcp = sign("mcp");
check("web token: /api/health", (await call(origin, "GET", "/api/health", web)).status === 200);
check("mcp token: /api/mcp ping", (await rpc(origin, mcp, "ping")).status === 200);
const refused = {
  "web token at /api/mcp": (await rpc(origin, web, "ping")).status,
  "mcp token at /api/notes": (await call(origin, "GET", "/api/notes", mcp)).status,
  "no aud": (await call(origin, "GET", "/api/notes", sign(null))).status,
  expired: (await call(origin, "GET", "/api/notes", sign("web", { ttl: -1 }))).status,
  "another secret": (await call(origin, "GET", "/api/notes", sign("web", { key: "x".repeat(64) }))).status,
  none: (await call(origin, "GET", "/api/notes")).status,
};
check("every other token is 401", Object.values(refused).every((c) => c === 401), JSON.stringify(refused));

// 3. Notes from the page and from an agent (F5): one service behind both.
check("REST: add a note", (await call(origin, "POST", "/api/notes", web, { title: "from the page", tags: ["run"] })).status === 201);
const tools = (await rpc(origin, mcp, "tools/list")).json?.result?.tools?.map((t) => t.name) ?? [];
check("MCP: tools/list", tools.includes("list_notes") && tools.includes("add_note"), tools.join(","));
const added = await rpc(origin, mcp, "tools/call", { name: "add_note", arguments: { title: "from the agent" } });
check("MCP: add_note", added.status === 200 && !added.json?.result?.isError, JSON.stringify(added.json?.result?.content?.[0]?.text ?? added.json));
const titles = (await call(origin, "GET", "/api/notes", web)).json?.data?.map((n) => n.title) ?? [];
check("the page sees what the agent wrote", titles.includes("from the agent") && titles.includes("from the page"), titles.join(", "));

// 4. The page at /: the web build, or the placeholder without one; CSP on it either way.
{
  const r = await fetch(origin + "/");
  const csp = r.headers.get("content-security-policy") || "";
  results.web = PKG ? fs.existsSync(path.join(PKG, "web", "dist", "index.html")) : "(checkout)";
  check("GET / is a page with the CSP", r.status === 200 && /text\/html/.test(r.headers.get("content-type")) && csp.includes("default-src 'self'") && r.headers.get("x-content-type-options") === "nosniff",
    `${r.status} ${r.headers.get("content-type")} web=${results.web}`);
  const host = await fetch(`http://localhost:${port}/api/health`, { headers: { Authorization: `Bearer ${web}` } });
  check("another Host is 421", host.status === 421, `${host.status}`);
}

// 5. A second server on the same data folder is refused.
{
  const second = startServer();
  const r = await second.ready.catch((e) => ({ event: "none", message: e.message }));
  const { code } = await second.exited;
  check("second instance refused with LOCKED (exit 3)", r.event === "error" && r.code === "LOCKED" && code === 3, `${r.code} exit=${code}`);
}

// 6. Stop: stdin as the app does (and SIGTERM, which a terminal sends, on the restart below).
{
  const t = performance.now();
  s.send({ cmd: "stop" });
  const stopped = await s.next((e) => e.event === "stopped");
  const { code } = await s.exited;
  results.stopMs = Math.round(performance.now() - t);
  check("stdin stop: stopped event, exit 0, lock gone", code === 0 && !fs.existsSync(path.join(DATA, "server.lock")), `${results.stopMs} ms ${JSON.stringify(stopped)}`);
}

// 7. Restart on the same data: same origin, the data is there, the old run's token is not.
{
  s = startServer();
  ready = await s.ready;
  results.restartMs = ready.wallMs;
  check("restart: same port, existing data", ready.event === "ready" && ready.port === port && ready.freshDatabase === false && stagesOf(s) === "data-check listen",
    `${ready.wallMs} ms, port ${ready.port}, ${stagesOf(s)}`);
  check("restart: a token from the last run is 401", (await call(origin, "GET", "/api/notes", web)).status === 401);
  const kept = (await call(origin, "GET", "/api/notes", sign("web"))).json?.data?.length;
  check("restart: the notes are there", kept === 2, `${kept}`);
  if (!IS_WINDOWS) {
    s.child.kill("SIGTERM");
    const { code } = await s.exited;
    check("SIGTERM: exit 0", code === 0, `exit=${code}`);
    s = startServer();
    await s.ready;
  }
}

// 8. The server dies hard; the next start takes the stale lock and has the data.
{
  s.child.kill("SIGKILL");
  await s.exited;
  check("after SIGKILL the lock is left behind", fs.existsSync(path.join(DATA, "server.lock")));
  s = startServer();
  ready = await s.ready;
  results.crashRestartMs = ready.wallMs;
  check("restart after the crash", ready.event === "ready" && ready.port === port, `${ready.wallMs} ms`);
  const kept = (await call(origin, "GET", "/api/notes", sign("web"))).json?.data?.length;
  check("data written before the crash is there", kept === 2, `${kept}`);
}

// 9. The app goes away: stdin EOF stops the server.
{
  s.child.stdin.end();
  const { code } = await s.exited;
  check("stdin EOF: clean stop", code === 0 && !fs.existsSync(path.join(DATA, "server.lock")), `exit=${code}`);
}

if (!KEEP) fs.rmSync(DATA, { recursive: true, force: true });
console.log(JSON.stringify(results));
