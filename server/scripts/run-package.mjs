#!/usr/bin/env node
// Plays the desktop app's side of the run contract (README.md) against a standalone package, and
// checks the contract end to end. Also the reference for the app-side implementation (IST-86-5 app
// part): spawn → read the ready line → sign the admin token → stop.
//
//   node scripts/run-package.mjs --pkg /tmp/ist86-5-out/stage/darwin-arm64 --data /tmp/ist86-5-data [--keep]
//   node scripts/run-package.mjs --data /tmp/ist86-5-data          # source checkout (this node, ../start.js)
//
// Steps: first start (empty data dir), its progress stages → smoke.mjs → 40 concurrent issue creates → second instance
// is refused (LOCKED) → SIGTERM stop → restart on existing data (same port) → SIGKILL of the server
// alone, restart recovers the orphaned Postgres and the data → stdin EOF stops the server.
// Prints one JSON summary line at the end. --keep leaves the data dir in place.
import { spawn, spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
const opt = (n, d) => { const i = argv.indexOf(`--${n}`); return i >= 0 ? argv[i + 1] : d; };
const PKG = opt("pkg");
const DATA = path.resolve(opt("data", "/tmp/ist86-5-data"));
const KEEP = argv.includes("--keep");
const IS_WINDOWS = process.platform === "win32";
const NODE = PKG ? path.join(PKG, "node", "bin", IS_WINDOWS ? "node.exe" : "node") : process.execPath;
const START = PKG ? path.join(PKG, "server", "start.js") : path.join(HERE, "..", "start.js");
// The app keeps its own JWT secret (keychain). Here: one per run.
const JWT_SECRET = crypto.randomBytes(32).toString("hex");

const results = { pkg: PKG || "(source)", node: NODE };
function check(name, ok, detail = "") {
  console.log(`${ok ? "PASS" : "FAIL"}  ${name}${detail ? "  — " + detail : ""}`);
  if (!ok) { cleanup(); process.exit(1); }
}

const children = new Set();
function cleanup() {
  for (const c of children) { try { c.kill("SIGKILL"); } catch { /* gone */ } }
  stopOrphans();
}
function stopOrphans() {
  if (IS_WINDOWS) {
    const pid = postmasterPid();
    if (pid) spawnSync("taskkill", ["/pid", String(pid), "/f", "/t"]);
    return;
  }
  spawnSync("pkill", ["-f", `postgres -D ${path.join(DATA, "pg")}`]);
}

// Windows: the pid the data dir's postmaster.pid names, while that process is alive.
function postmasterPid() {
  let pid;
  try { pid = Number(fs.readFileSync(path.join(DATA, "pg", "postmaster.pid"), "utf8").split("\n")[0]); } catch { return null; }
  try { process.kill(pid, 0); return pid; } catch { return null; }
}

// ── the app side of the contract ─────────────────────────────────────────────

const FIRST_RUN = { STANDALONE_ADMIN_NAME: "Local Owner", STANDALONE_ADMIN_EMAIL: "owner@example.com", STANDALONE_ORG_NAME: "내 컴퓨터", STANDALONE_ORG_LANG: "en" };

function startServer({ control = true, firstRun = FIRST_RUN } = {}) {
  const t = performance.now();
  const child = spawn(NODE, [START], {
    env: {
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      ...(IS_WINDOWS ? { SystemRoot: process.env.SystemRoot, TEMP: process.env.TEMP, USERPROFILE: process.env.USERPROFILE } : {}),
      STANDALONE_DATA_DIR: DATA,
      STANDALONE_JWT_SECRET: JWT_SECRET,
      ...(control ? { STANDALONE_CONTROL: "stdin" } : {}),
      ...firstRun,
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
  const next = (match, ms = 120000) => new Promise((resolve, reject) => {
    const hit = events.find(match);
    if (hit) return resolve(hit);
    const w = { match, resolve };
    waiters.push(w);
    setTimeout(() => reject(new Error(`timeout waiting for event; got ${JSON.stringify(events)}`)), ms).unref();
    exited.then(() => setTimeout(() => reject(new Error(`server exited; events ${JSON.stringify(events)}`)), 200));
  });
  const ready = next((e) => e.event === "ready" || e.event === "error").then((e) => ({ ...e, wallMs: Math.round(performance.now() - t) }));
  const send = (msg) => child.stdin.write(JSON.stringify(msg) + "\n");
  return { child, ready, next, send, exited, events };
}

// The stages a start reported, up to its ready line (README "stdout 이벤트"). Windows first-run also
// has runtime-check in front.
const stagesOf = (server) => server.events.filter((e) => e.event === "progress").map((e) => e.stage).join(" ");
const STAGES_FIRST = `${IS_WINDOWS ? "runtime-check " : ""}db-init db-start data-init api-load seed listen`;
const STAGES_LATER = "db-start data-check api-load listen";

// HS256 JWT with the claims from the ready line — all the app needs; no JWT library.
function signAdminToken(admin, secret, ttlSec = 30 * 24 * 3600) {
  const b64 = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
  const iat = Math.floor(Date.now() / 1000);
  const body = `${b64({ alg: "HS256", typ: "JWT" })}.${b64({ ...admin, iat, exp: iat + ttlSec })}`;
  return `${body}.${crypto.createHmac("sha256", secret).update(body).digest("base64url")}`;
}

async function get(origin, p, token, orgId) {
  const headers = token ? { Authorization: `Bearer ${token}` } : {};
  if (orgId) headers["X-Org-Id"] = orgId;
  const r = await fetch(origin + p, { headers });
  return { status: r.status, json: await r.json().catch(() => null) };
}

function postmasterAlive() {
  if (IS_WINDOWS) return postmasterPid() !== null;
  return spawnSync("pgrep", ["-f", `postgres -D ${path.join(DATA, "pg")}`]).status === 0;
}

// ── run ──────────────────────────────────────────────────────────────────────

fs.rmSync(DATA, { recursive: true, force: true });

// 1. First start on an empty data dir.
let s = startServer();
let ready = await s.ready;
check("first start: ready", ready.event === "ready", ready.event === "ready" ? `${ready.wallMs} ms wall, ${ready.timingsMs.listen} ms in-process` : JSON.stringify(ready));
check("first start: progress stages in order, before ready", stagesOf(s) === STAGES_FIRST && s.events.at(-1).event === "ready", stagesOf(s));
results.firstStartMs = ready.wallMs;
results.firstStartTimings = ready.timingsMs;
check("ready line: contract 1, firstRun, admin claims from the env", ready.contract === 1 && ready.firstRun === true && ready.admin?.sub === FIRST_RUN.STANDALONE_ADMIN_EMAIL && ready.admin?.name === FIRST_RUN.STANDALONE_ADMIN_NAME && ready.org?.slug,
  JSON.stringify({ admin: ready.admin, org: ready.org }));
const { origin, port } = ready;
const mode = (fs.statSync(path.join(DATA, "server.json")).mode & 0o777).toString(8);
// Windows has no mode bits; the file is protected by the user profile's ACL.
if (!IS_WINDOWS) check("server.json is private", mode === "600", mode);

const token = signAdminToken(ready.admin, JWT_SECRET);
const me = await get(origin, "/api/auth/me", token);
check("self-signed admin token accepted", me.status === 200, `${me.status}`);
s.send({ cmd: "admin-token", id: "t1" });
const issued = await s.next((e) => e.event === "admin-token" && e.id === "t1");
check("stdin admin-token issues a working token", (await get(origin, "/api/auth/me", issued.token)).status === 200);

// 2. Smoke.
const smoke = spawnSync(process.execPath, [path.join(HERE, "..", "smoke.mjs"), origin], { env: { ...process.env, STANDALONE_TOKEN: token }, encoding: "utf8" });
process.stdout.write(smoke.stdout.split("\n").map((l) => (l ? `    ${l}` : l)).join("\n"));
check("smoke.mjs", smoke.status === 0, smoke.status === 0 ? "" : smoke.stderr.slice(-500));

// 3. Concurrent issue creates (the duplicate-code 500 of IST-86-1).
{
  const orgId = ready.org.id;
  const headers = { Authorization: `Bearer ${token}`, "X-Org-Id": orgId, "Content-Type": "application/json" };
  const projectId = (await get(origin, "/api/manage/projects", token, orgId)).json.data[0].id;
  const t = performance.now();
  const rs = await Promise.all(Array.from({ length: 40 }, (_, i) => fetch(`${origin}/api/manage/issues`, {
    method: "POST", headers, body: JSON.stringify({ projectId, title: `concurrent ${i}`, type: "task", priority: "low", status: "backlog" }),
  }).then(async (r) => ({ status: r.status, json: await r.json().catch(() => null) }))));
  const codes = rs.map((r) => r.json?.data?.code).filter(Boolean);
  results.concurrent = { requests: 40, non2xx: rs.filter((r) => r.status >= 300).length, uniqueCodes: new Set(codes).size, ms: Math.round(performance.now() - t) };
  check("40 concurrent creates: all 201, unique codes", results.concurrent.non2xx === 0 && results.concurrent.uniqueCodes === 40, JSON.stringify(results.concurrent));
}

// 4. A second server on the same data dir is refused.
{
  const second = startServer();
  const r = await second.ready.catch((e) => ({ event: "none", message: e.message }));
  const { code } = await second.exited;
  check("second instance refused with LOCKED (exit 3)", r.event === "error" && r.code === "LOCKED" && code === 3, `${r.code} exit=${code}`);
}

// 5. Graceful stop. Windows has no SIGTERM (kill() there is TerminateProcess), so stdin stop.
{
  const t = performance.now();
  if (IS_WINDOWS) s.send({ cmd: "stop" });
  else s.child.kill("SIGTERM");
  const stopped = await s.next((e) => e.event === "stopped");
  const { code } = await s.exited;
  results.stopMs = Math.round(performance.now() - t);
  check("SIGTERM: stopped event, exit 0, postgres down, lock gone",
    code === 0 && !postmasterAlive() && !fs.existsSync(path.join(DATA, "server.lock")), `${results.stopMs} ms ${JSON.stringify(stopped)}`);
}

// 6. Restart on existing data: same origin, no first run.
let probeCode;
{
  // Values a bootstrapped data dir must ignore.
  s = startServer({ firstRun: { STANDALONE_ADMIN_NAME: "Someone Else", STANDALONE_ADMIN_EMAIL: "else@example.com", STANDALONE_ORG_NAME: "Other Org" } });
  ready = await s.ready;
  check("restart ignores the first-run values", ready.admin?.sub === FIRST_RUN.STANDALONE_ADMIN_EMAIL && ready.admin?.name === FIRST_RUN.STANDALONE_ADMIN_NAME, JSON.stringify(ready.admin));
  check("restart: only the stages it runs, in order", stagesOf(s) === STAGES_LATER, stagesOf(s));
  results.restartMs = ready.wallMs;
  results.restartTimings = ready.timingsMs;
  check("restart: same port, not first run", ready.event === "ready" && ready.port === port && ready.firstRun === false,
    `${ready.wallMs} ms wall, port ${ready.port}`);
  const headers = { Authorization: `Bearer ${token}`, "X-Org-Id": ready.org.id, "Content-Type": "application/json" };
  const projectId = (await get(origin, "/api/manage/projects", token, ready.org.id)).json.data[0].id;
  const r = await fetch(`${origin}/api/manage/issues`, { method: "POST", headers, body: JSON.stringify({ projectId, title: "crash probe", type: "task", priority: "low", status: "backlog" }) });
  probeCode = (await r.json()).data.code;
  check("token from before the restart still works; probe issue created", r.status === 201, probeCode);
}

// 7. The server dies hard (Postgres left running), next start recovers.
{
  s.child.kill("SIGKILL");
  await s.exited;
  check("after SIGKILL the postmaster is orphaned", postmasterAlive());
  s = startServer();
  ready = await s.ready;
  check("restart after crash: the same stages", stagesOf(s) === STAGES_LATER, stagesOf(s));
  results.crashRestartMs = ready.wallMs;
  check("restart after crash: ready (stale lock taken, orphan postgres stopped)", ready.event === "ready", `${ready.wallMs} ms`);
  const found = await get(origin, `/api/issues/${probeCode}`, token, ready.org.id);
  check("data written before the crash is there", found.status === 200 && found.json?.data?.code === probeCode, `${found.status}`);
}

// 8. The app goes away: stdin EOF stops the server.
{
  s.child.stdin.end();
  const { code } = await s.exited;
  check("stdin EOF: clean stop", code === 0 && !postmasterAlive(), `exit=${code}`);
}

if (!IS_WINDOWS) results.dataDirMB = Math.round(Number(spawnSync("du", ["-sk", DATA], { encoding: "utf8" }).stdout.split("\t")[0]) / 1024);
if (!KEEP) fs.rmSync(DATA, { recursive: true, force: true });
console.log(JSON.stringify(results));
