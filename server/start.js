#!/usr/bin/env node
// Ari Base server. The desktop app starts it as a child process (the standalone) and the same file
// runs a remote deployment. This file is the run contract — environment, stdout events, stdin
// commands, exit codes, the data folder — described in README.md; the app's side of it is
// app/src-tauri/src/standalone/server.rs. Keep the three in step.
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import readline from "node:readline";
import util from "node:util";
import { spawnSync } from "node:child_process";
import { EXIT, StartError, loadConfig } from "./config.js";
import { createAuth, signHs256 } from "./auth.js";
import { openDatabase } from "./db.js";
import { createApp } from "./http.js";

const CONTRACT = 1;
// Below the macOS/Windows ephemeral range (49152+), so another program's outgoing connection is
// unlikely to be sitting on the port at the next start.
const PORT_RANGE = [20000, 40000];
const STOP_DEADLINE_MS = 25000;
const LOG_ROTATE_BYTES = 5 * 1024 * 1024;
// What `ready.admin` names until the app stops signing its tokens from it (README "앱 쪽에서 바꿀 것").
const LOCAL_USER = { sub: "local" };
const ADMIN_TOKEN_TTL_SECS = 30 * 24 * 3600;
const HERE = import.meta.dirname;
const IS_WINDOWS = process.platform === "win32";

const t0 = performance.now();
const timings = {};
const mark = (name) => (timings[name] = Math.round(performance.now() - t0));

// ── stdout events and the log ────────────────────────────────────────────────

// stdout carries only one-line JSON events for the app; everything else goes to the log file.
const writeStdout = process.stdout.write.bind(process.stdout);
const emit = (event, fields = {}) => writeStdout(JSON.stringify({ event, ...fields }) + "\n");
const progress = (stage) => emit("progress", { stage });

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

// `port` keeps the origin stable (the webview keeps its storage per origin); `bootstrapped` tells
// the app that a first start has finished.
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

// The command line of a live pid, or "" when it cannot be read.
function commandLineOf(pid) {
  if (IS_WINDOWS) {
    // UTF-8 so a Korean user folder compares equal to the path this process holds.
    const script = `[Console]::OutputEncoding=[Text.Encoding]::UTF8;(Get-CimInstance Win32_Process -Filter 'ProcessId=${Number(pid)}').CommandLine`;
    const powershell = path.join(process.env.SystemRoot || "C:\\Windows", "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
    const r = spawnSync(powershell, ["-NoProfile", "-NonInteractive", "-Command", script], { encoding: "utf8", windowsHide: true });
    return r.status === 0 ? r.stdout : "";
  }
  const r = spawnSync("ps", ["-p", String(pid), "-o", "command="], { encoding: "utf8" });
  return r.status === 0 ? r.stdout : "";
}

function isOurServer(pid) {
  try {
    process.kill(pid, 0);
  } catch (e) {
    if (e.code === "ESRCH") return false;
  }
  // A pid left by a crash may since belong to another program; check what it runs.
  return commandLineOf(pid).includes(path.join(HERE, "start.js"));
}

function acquireLock(dataDir) {
  const file = path.join(dataDir, "server.lock");
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      fs.writeFileSync(file, JSON.stringify({ pid: process.pid, startedAt: new Date().toISOString() }), { flag: "wx", mode: 0o600 });
      return () => {
        try {
          if (JSON.parse(fs.readFileSync(file, "utf8")).pid === process.pid) fs.unlinkSync(file);
        } catch { /* gone */ }
      };
    } catch (e) {
      if (e.code !== "EEXIST") throw e;
      let holder = null;
      try {
        holder = JSON.parse(fs.readFileSync(file, "utf8")).pid;
      } catch { /* torn write */ }
      if (holder && holder !== process.pid && isOurServer(holder)) {
        throw new StartError("LOCKED", `data dir is in use by pid ${holder}`, EXIT.LOCKED);
      }
      // Moved aside first, so a server that replaced the stale lock meanwhile does not lose its own.
      const aside = `${file}.${process.pid}`;
      try {
        fs.renameSync(file, aside);
      } catch {
        continue;
      }
      let moved = null;
      try {
        moved = JSON.parse(fs.readFileSync(aside, "utf8")).pid;
      } catch { /* torn write */ }
      if (moved !== holder) {
        try {
          fs.linkSync(aside, file);
        } catch { /* another server holds a new lock already */ }
        fs.rmSync(aside, { force: true });
        throw new StartError("LOCKED", `data dir is in use by pid ${moved}`, EXIT.LOCKED);
      }
      log("WARN", `[server] removing stale lock (pid ${holder || "?"})`);
      fs.rmSync(aside, { force: true });
    }
  }
  throw new StartError("LOCKED", "could not take the data dir lock", EXIT.LOCKED);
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
  const { slug } = JSON.parse(fs.readFileSync(brandFile, "utf8"));

  process.umask(0o077);
  fs.mkdirSync(config.dataDir, { recursive: true, mode: 0o700 });
  const logFile = openLog(config.dataDir);
  log("INFO", `[server] ${pkg.version} starting (node ${process.version} ${process.platform}-${process.arch}, pid ${process.pid}, auth ${config.authMode})`);
  const releaseLock = acquireLock(config.dataDir);
  process.on("exit", releaseLock);

  const { state, save } = loadState(config.dataDir);
  const { port, portChanged, previousPort } = await choosePort(config, state, save);
  const hostPart = config.bind.includes(":") ? `[${config.bind}]` : config.bind;
  const origin = config.publicOrigin || `http://${hostPart}:${port}`;

  const dbFile = path.join(config.dataDir, "app.db");
  progress(fs.existsSync(dbFile) ? "data-check" : "data-init");
  const { db, fresh, applied } = openDatabase(dbFile);
  mark("data");
  const firstRun = !state.bootstrapped;
  if (firstRun) {
    state.bootstrapped = new Date().toISOString();
    save();
  }

  const auth = createAuth(config);
  if (auth.mode === "none") log("WARN", "[server] AUTH_MODE=none: every local program can use the API");
  const onRequest = await createApp({ origin, slug, version: pkg.version, auth, db, webDir: config.webDir, log });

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

  if (config.control) listenForCommands(shutdown, config.secret);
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
    firstRun,
    freshDatabase: fresh,
    migrationsApplied: applied,
    admin: LOCAL_USER,
    node: process.version,
    timingsMs: timings,
  });
  log("INFO", `[server] ready at ${origin} in ${timings.listen} ms`);
}

// The stdin control channel (STANDALONE_CONTROL=stdin): one JSON command per line. EOF means the
// app is gone, so the server follows it out even when the app was killed outright.
function listenForCommands(shutdown, secret) {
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
    // Kept while the app still asks for it (Supervisor::request_admin_token).
    if (msg?.cmd === "admin-token" && secret) {
      const iat = Math.floor(Date.now() / 1000);
      return emit("admin-token", { id, token: signHs256({ ...LOCAL_USER, iat, exp: iat + ADMIN_TOKEN_TTL_SECS }, secret), admin: LOCAL_USER });
    }
    emit("command-error", { id, message: `unknown command ${msg?.cmd}` });
  });
  rl.on("close", () => shutdown("stdin closed"));
}

main().catch(fail);
