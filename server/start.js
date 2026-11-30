#!/usr/bin/env node
// The server. The desktop app starts it as a child process (the standalone) and the same file
// runs a remote deployment. This file is the run contract — environment, stdout events, stdin
// commands, exit codes, the data folder — described in docs/public/standalone-run-contract.md; the
// app's side of it is app/src-tauri/src/base/standalone/server.rs. Keep the three in step.
//
// It is also where the base (base/) meets the sample (notes/): the sample's REST routes, agent tools
// and migrations are wired here. A fork swaps them for its own feature's.
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import readline from "node:readline";
import util from "node:util";
import { DatabaseSync } from "node:sqlite";
import { EXIT, StartError, loadConfig } from "./base/config.js";
import { createAuth } from "./base/auth.js";
import { openDatabase } from "./base/db.js";
import { createApp } from "./base/http.js";

const CONTRACT = 1;
// Below the macOS/Windows ephemeral range (49152+), so another program's outgoing connection is
// unlikely to be sitting on the port at the next start.
const PORT_RANGE = [20000, 40000];
const STOP_DEADLINE_MS = 25000;
const LOG_ROTATE_BYTES = 5 * 1024 * 1024;
const HERE = import.meta.dirname;

const t0 = performance.now();
const timings = {};
const mark = (name) => (timings[name] = Math.round(performance.now() - t0));

// ── stdout events and the log ────────────────────────────────────────────────

// stdout carries only one-line JSON events for the app; everything else goes to the log file.
const writeStdout = process.stdout.write.bind(process.stdout);
const emit = (event, fields = {}) => writeStdout(JSON.stringify({ event, ...fields }) + "\n");
// What the server is doing on its way to `ready`, in its own words for the app's page (run contract
// §2): the app cannot know a server's stages.
const STAGES = {
  "data-init": { ko: "데이터 준비 중…", en: "Preparing the data…" },
  "data-check": { ko: "데이터 확인 중…", en: "Checking the data…" },
  listen: { ko: "서버 시작 중…", en: "Starting the server…" },
};
const progress = (stage) => emit("progress", { stage, label: STAGES[stage] });

let logStream = null;
function log(level, ...args) {
  const line = `${new Date().toISOString()} ${level} ${util.format(...args)}\n`;
  if (logStream) logStream.write(line);
  if (!logStream || process.stderr.isTTY) process.stderr.write(line);
}
// Anything else that writes to stdout (console.dir, console.table, a library) goes to the log too.
process.stdout.write = (chunk, encoding, callback) => {
  log("INFO", String(chunk).trimEnd());
  (typeof encoding === "function" ? encoding : callback)?.();
  return true;
};
console.log = console.info = console.debug = (...a) => log("INFO", ...a);
console.warn = (...a) => log("WARN", ...a);
console.error = (...a) => log("ERROR", ...a);
process.removeAllListeners("warning").on("warning", (w) => log("WARN", w.name, w.message));

function openLog(dataDir) {
  const dir = path.join(dataDir, "logs");
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const file = path.join(dir, "server.log");
  try {
    if (fs.statSync(file).size > LOG_ROTATE_BYTES) fs.renameSync(file, file + ".1");
  } catch { /* no log yet */ }
  logStream = fs.createWriteStream(file, { flags: "a", mode: 0o600 });
  return file;
}

function fail(e) {
  const code = e instanceof StartError ? e.code : "BOOT_FAILED";
  log("ERROR", `[server] ${code}:`, e);
  emit("error", { code, message: e?.message || String(e) });
  const exit = () => process.exit(e?.exitCode || EXIT.BOOT_FAILED);
  if (logStream) logStream.end(exit);
  else exit();
}

// ── server.json, the lock, the port ──────────────────────────────────────────

// `port` keeps the origin stable (the webview keeps its storage per origin).
function loadState(dataDir) {
  const file = path.join(dataDir, "server.json");
  let state = {};
  try {
    state = JSON.parse(fs.readFileSync(file, "utf8"));
  } catch { /* first run */ }
  // A damaged file must not stop every later start: keep only what is usable.
  if (typeof state !== "object" || state === null || Array.isArray(state)) state = {};
  if (!(Number.isInteger(state.port) && state.port >= PORT_RANGE[0] && state.port < PORT_RANGE[1])) delete state.port;
  const save = () => {
    fs.writeFileSync(file + ".tmp", JSON.stringify(state, null, 2), { mode: 0o600 });
    fs.renameSync(file + ".tmp", file);
  };
  return { state, save };
}

// The data folder belongs to one server at a time. What holds it is an exclusive SQLite lock on
// `server.lock.db`, kept open for the life of the process: the kernel lets go of it when the
// process ends, however it ends, so there is no stale holder to judge and no window between
// creating a lock and filling it in. `server.lock` beside it names the holder ({ pid, startedAt })
// for people and the app; it is written whole (renamed into place) and only while the lock is held.
let lockDb = null; // kept referenced: closing the handle lets go of the folder
function acquireLock(dataDir) {
  const file = path.join(dataDir, "server.lock");
  try {
    lockDb = new DatabaseSync(path.join(dataDir, "server.lock.db"), { timeout: 0 });
    lockDb.exec("PRAGMA locking_mode = EXCLUSIVE; PRAGMA journal_mode = OFF; BEGIN EXCLUSIVE; COMMIT;");
  } catch (e) {
    lockDb?.close();
    lockDb = null;
    if ((e.errcode & 0xff) !== 5) throw e; // SQLITE_BUSY is a holder; anything else is not a lock
    let holder = null;
    try {
      holder = JSON.parse(fs.readFileSync(file, "utf8")).pid;
    } catch { /* not written yet */ }
    throw new StartError("LOCKED", `data dir is in use${holder ? ` by pid ${holder}` : ""} (${e.message})`, EXIT.LOCKED);
  }
  let stale = null; // the pid a server that is gone left behind, for the log
  try {
    stale = JSON.parse(fs.readFileSync(file, "utf8")).pid ?? "?";
  } catch (e) {
    if (e.code !== "ENOENT") stale = "?";
  }
  fs.writeFileSync(`${file}.${process.pid}`, JSON.stringify({ pid: process.pid, startedAt: new Date().toISOString() }), { mode: 0o600 });
  fs.renameSync(`${file}.${process.pid}`, file);
  const release = () => {
    if (!lockDb) return;
    try {
      if (JSON.parse(fs.readFileSync(file, "utf8")).pid === process.pid) fs.unlinkSync(file);
    } catch { /* gone */ }
    lockDb.close();
    lockDb = null;
  };
  return { release, stale };
}

function canListen(port, host) {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.once("error", () => resolve(false));
    s.listen({ port, host, exclusive: true }, () => s.close(() => resolve(true)));
  });
}

// The port is chosen once and kept; it moves only when something else holds it.
async function choosePort(config, state, save) {
  if (config.port) {
    if (!(await canListen(config.port, config.bind))) throw new StartError("PORT_IN_USE", `port ${config.port} is in use`, EXIT.PORT_IN_USE);
    return { port: config.port, portChanged: false };
  }
  if (state.port && (await canListen(state.port, config.bind))) return { port: state.port, portChanged: false };
  const previous = state.port || null;
  let port = null;
  for (let i = 0; i < 50 && !port; i++) {
    const candidate = PORT_RANGE[0] + crypto.randomInt(PORT_RANGE[1] - PORT_RANGE[0]);
    if (await canListen(candidate, config.bind)) port = candidate;
  }
  if (!port) throw new StartError("PORT_IN_USE", `no free port in ${PORT_RANGE.join("-")}`, EXIT.PORT_IN_USE);
  state.port = port;
  save();
  if (previous) log("WARN", `[server] port ${previous} is in use; moved to ${state.port}`);
  return { port: state.port, portChanged: !!previous, previousPort: previous };
}

// ── main ─────────────────────────────────────────────────────────────────────

async function main() {
  const config = loadConfig(process.env, HERE);
  const pkg = JSON.parse(fs.readFileSync(path.join(HERE, "package.json"), "utf8"));
  const brandFile = path.join(HERE, "..", "brand.json");
  if (!fs.existsSync(brandFile)) throw new StartError("BOOT_FAILED", `no brand.json at ${brandFile}`);
  const { slug, productName } = JSON.parse(fs.readFileSync(brandFile, "utf8"));

  process.umask(0o077);
  fs.mkdirSync(config.dataDir, { recursive: true, mode: 0o700 });
  // The lock first: a start that is refused must not touch the running server's log.
  const { release: releaseLock, stale } = acquireLock(config.dataDir);
  process.on("exit", releaseLock);
  const logFile = openLog(config.dataDir);
  log("INFO", `[server] ${pkg.version} starting (node ${process.version} ${process.platform}-${process.arch}, pid ${process.pid}, auth ${config.authMode})`);
  if (stale !== null) log("WARN", `[server] replaced the lock a stopped server left (pid ${stale})`);

  const { state, save } = loadState(config.dataDir);
  const { port, portChanged, previousPort } = await choosePort(config, state, save);
  const hostPart = config.bind.includes(":") ? `[${config.bind}]` : config.bind;
  const origin = config.publicOrigin || `http://${hostPart}:${port}`;

  const dbFile = path.join(config.dataDir, "app.db");
  progress(fs.existsSync(dbFile) ? "data-check" : "data-init");
  const { db, fresh, applied } = openDatabase(dbFile, path.join(HERE, "notes", "migrations"));
  mark("data");

  const auth = createAuth(config);
  if (auth.mode === "none") log("WARN", "[server] AUTH_MODE=none: every local program can use the API");
  // Loaded here, not at the top: a sample module that does not load is reported as any other failed
  // start (the `error` event, server.log), rather than ending the process before it can say anything.
  const [{ default: routes }, { default: tools }] = await Promise.all([import("./notes/routes.js"), import("./notes/tools.js")]);
  const onRequest = await createApp({ origin, slug, productName, version: pkg.version, auth, db, webDir: config.webDir, log, routes, tools });

  let stopping = false;
  let server = null;
  async function shutdown(reason, exitCode = EXIT.OK) {
    if (stopping) return;
    stopping = true;
    const started = performance.now();
    log("INFO", `[server] stopping (${reason})`);
    setTimeout(() => {
      log("ERROR", "[server] stop deadline passed");
      process.exit(EXIT.BOOT_FAILED);
    }, STOP_DEADLINE_MS).unref();
    if (server) {
      const closed = new Promise((r) => server.close(r));
      server.closeIdleConnections();
      const force = setTimeout(() => server.closeAllConnections(), 3000);
      await closed;
      clearTimeout(force);
    }
    db.close();
    releaseLock();
    emit("stopped", { reason, stopMs: Math.round(performance.now() - started) });
    logStream.end(() => process.exit(exitCode));
  }
  for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(sig, () => shutdown(sig));
  process.on("uncaughtException", (e) => {
    log("ERROR", "[server] uncaught:", e);
    shutdown("uncaughtException", EXIT.BOOT_FAILED);
  });
  process.on("unhandledRejection", (e) => log("ERROR", "[server] unhandled rejection:", e));

  progress("listen");
  server = http.createServer(onRequest);
  await new Promise((resolve, reject) => {
    server.once("error", (e) => reject(e.code === "EADDRINUSE" ? new StartError("PORT_IN_USE", `port ${port} is in use`, EXIT.PORT_IN_USE) : e));
    server.listen({ port, host: config.bind, exclusive: true }, resolve);
  });
  mark("listen");
  if (stopping) return;

  if (config.control) listenForCommands(shutdown);
  emit("ready", {
    contract: CONTRACT,
    version: pkg.version,
    origin,
    port,
    portChanged,
    ...(portChanged && { previousPort }),
    pid: process.pid,
    dataDir: config.dataDir,
    logFile,
    freshDatabase: fresh,
    migrationsApplied: applied,
    node: process.version,
    timingsMs: timings,
  });
  log("INFO", `[server] ready at ${origin} in ${timings.listen} ms`);
}

// The stdin control channel (STANDALONE_CONTROL=stdin): one JSON command per line. EOF means the
// app is gone, so the server follows it out even when the app was killed outright.
function listenForCommands(shutdown) {
  const rl = readline.createInterface({ input: process.stdin });
  rl.on("line", (line) => {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      return emit("command-error", { message: "not JSON" });
    }
    const id = msg?.id;
    if (msg?.cmd === "stop") return shutdown("stdin stop");
    emit("command-error", { id, message: `unknown command ${msg?.cmd}` });
  });
  rl.on("close", () => shutdown("stdin closed"));
}

main().catch(fail);
