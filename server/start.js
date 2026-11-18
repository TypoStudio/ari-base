#!/usr/bin/env node
// Issue Tracker Standalone server (IST-86-5): the whole tracker on one computer, no Docker.
//
//   embedded Postgres (PG16) → knex migrations → api (DB_BACKEND=postgres)
//   + web/dist from the same origin + a local-disk S3 endpoint at /_s3, all on 127.0.0.1:<port>
//
// Started by the desktop app as a child process. The run contract — env, stdout events, stdin
// commands, exit codes, data dir layout — is in README.md; keep the two in step.
//
// Package layout (relative to this file): ../node/bin/node · ../api · ../web · ./node_modules.
// From a source checkout it falls back to ../../api and ../../web/dist.
"use strict";
const path = require("path");
const fs = require("fs");
const net = require("net");
const os = require("os");
const util = require("util");
const crypto = require("crypto");
const readline = require("readline");
const { spawnSync } = require("child_process");
const { createRequire } = require("module");

const CONTRACT = 1;
const HOST = "127.0.0.1";
// The account id when the first run names no email. The id actually used is in server.json.
const DEFAULT_ADMIN_USER_ID = "me@standalone.local";
const EMAIL_FORMAT = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
const DEFAULT_ORG_SLUG = "local";
// First-run port range: below the macOS/Windows ephemeral range (49152+), so an outgoing connection
// of another program is unlikely to be sitting on our port at the next start.
const PORT_RANGE = [20000, 40000];
const STOP_DEADLINE_MS = 25000;

const EXIT = { OK: 0, BOOT_FAILED: 1, CONFIG: 2, LOCKED: 3, PORT_IN_USE: 4 };
const IS_WINDOWS = process.platform === "win32";

const t0 = performance.now();
const timings = {};
const mark = (name) => { timings[name] = Math.round(performance.now() - t0); };

const HERE = __dirname;
const firstDir = (...dirs) => dirs.find((d) => fs.existsSync(d)) || dirs[0];
const API_DIR = firstDir(path.join(HERE, "..", "api"), path.join(HERE, "..", "..", "api"));
const WEB_DIR = firstDir(path.join(HERE, "..", "web"), path.join(HERE, "..", "..", "web", "dist"));
const PKG = JSON.parse(fs.readFileSync(path.join(HERE, "package.json"), "utf8"));

// ── stdout events / log ──────────────────────────────────────────────────────

// stdout carries only one-line JSON events for the app. Everything else goes to the log file.
const writeStdout = process.stdout.write.bind(process.stdout);
function emit(event, fields = {}) {
  writeStdout(JSON.stringify({ event, ...fields }) + "\n");
}

let logStream = null;
const mirrorToStderr = process.stderr.isTTY;
function log(level, ...args) {
  const line = `${new Date().toISOString()} ${level} ${util.format(...args)}\n`;
  if (logStream) logStream.write(line);
  if (mirrorToStderr || !logStream) process.stderr.write(line);
}
// The api logs through console.*; route all of it away from stdout.
console.log = console.info = console.debug = (...a) => log("INFO", ...a);
console.warn = (...a) => log("WARN", ...a);
console.error = (...a) => log("ERROR", ...a);

function rotateLog(file) {
  try { if (fs.statSync(file).size > 5 * 1024 * 1024) fs.renameSync(file, file + ".1"); } catch { /* no log yet */ }
}

function openLog(dataDir) {
  const dir = path.join(dataDir, "logs");
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const file = path.join(dir, "server.log");
  rotateLog(file);
  logStream = fs.createWriteStream(file, { flags: "a", mode: 0o600 });
  return file;
}

// What the server is doing on its way to `ready`, for the app's page. Only stages that really run:
// a later start has no `db-init` or `seed`. Older apps ignore the line.
const progress = (stage) => emit("progress", { stage });

function fail(exitCode, code, err) {
  log("ERROR", `[standalone] ${code}:`, err);
  emit("error", { code, message: (err && err.message) || String(err) });
  const done = () => process.exit(exitCode);
  if (logStream) logStream.end(done); else done();
}

// ── config ───────────────────────────────────────────────────────────────────

function readConfig() {
  const env = process.env;
  const dataDir = env.STANDALONE_DATA_DIR;
  if (!dataDir || !path.isAbsolute(dataDir)) throw configError("STANDALONE_DATA_DIR must be an absolute path");
  const jwtSecret = env.STANDALONE_JWT_SECRET || "";
  if (Buffer.byteLength(jwtSecret, "utf8") < 32) throw configError("STANDALONE_JWT_SECRET must be at least 32 bytes");
  const port = env.STANDALONE_PORT ? Number(env.STANDALONE_PORT) : 0;
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw configError("STANDALONE_PORT must be 0-65535");
  return {
    dataDir,
    jwtSecret,
    port,
    control: env.STANDALONE_CONTROL === "stdin",
    adminName: env.STANDALONE_ADMIN_NAME || os.userInfo().username || "Me",
    orgName: env.STANDALONE_ORG_NAME || "내 컴퓨터",
    adminEmail: (env.STANDALONE_ADMIN_EMAIL || "").trim(),
    orgLang: env.STANDALONE_ORG_LANG || "",
  };
}
function configError(message) { return Object.assign(new Error(message), { exitCode: EXIT.CONFIG, code: "CONFIG" }); }

// Persistent server-owned state: the port the origin lives on, plus secrets that guard nothing the
// data dir's own permissions do not already guard (anyone who can read this file can read pg/ and
// files/ directly). The JWT secret is the app's and is never written here.
function loadState(dataDir) {
  const file = path.join(dataDir, "server.json");
  let state = {};
  try { state = JSON.parse(fs.readFileSync(file, "utf8")); } catch { /* first run */ }
  const rnd = (n) => crypto.randomBytes(n).toString("hex");
  const fresh = { pgPassword: rnd(24), s3AccessKeyId: `standalone-${rnd(4)}`, s3SecretAccessKey: rnd(24) };
  state = { ...fresh, ...state };
  const save = () => {
    const tmp = file + ".tmp";
    fs.writeFileSync(tmp, JSON.stringify(state, null, 2), { mode: 0o600 });
    fs.renameSync(tmp, file);
  };
  return { state, save };
}

// ── single instance ──────────────────────────────────────────────────────────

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
  try { process.kill(pid, 0); } catch (e) { if (e.code === "ESRCH") return false; }
  // A live pid may have been reused by an unrelated program after a crash; check what it runs.
  return /start\.js/.test(commandLineOf(pid));
}

function acquireLock(dataDir) {
  const file = path.join(dataDir, "server.lock");
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      fs.writeFileSync(file, JSON.stringify({ pid: process.pid, startedAt: new Date().toISOString() }), { flag: "wx", mode: 0o600 });
      return () => { try { if (JSON.parse(fs.readFileSync(file, "utf8")).pid === process.pid) fs.unlinkSync(file); } catch { /* gone */ } };
    } catch (e) {
      if (e.code !== "EEXIST") throw e;
      let holder = null;
      try { holder = JSON.parse(fs.readFileSync(file, "utf8")).pid; } catch { /* torn write */ }
      if (holder && holder !== process.pid && isOurServer(holder)) {
        throw Object.assign(new Error(`data dir is in use by pid ${holder}`), { exitCode: EXIT.LOCKED, code: "LOCKED", pid: holder });
      }
      log("WARN", `[standalone] removing stale lock (pid ${holder || "?"})`);
      fs.rmSync(file, { force: true });
    }
  }
  throw Object.assign(new Error("could not take the data dir lock"), { exitCode: EXIT.LOCKED, code: "LOCKED" });
}

// ── ports ────────────────────────────────────────────────────────────────────

function canListen(port) {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.once("error", () => resolve(false));
    s.listen({ port, host: HOST, exclusive: true }, () => s.close(() => resolve(true)));
  });
}
function ephemeralPort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once("error", reject);
    s.listen(0, HOST, () => { const { port } = s.address(); s.close(() => resolve(port)); });
  });
}
async function randomFreePort() {
  for (let i = 0; i < 50; i++) {
    const p = PORT_RANGE[0] + crypto.randomInt(PORT_RANGE[1] - PORT_RANGE[0]);
    if (await canListen(p)) return p;
  }
  return ephemeralPort();
}

// The origin is part of stored data: editor images are saved in issue bodies as absolute
// http://127.0.0.1:<port>/_s3/… URLs, and the webview keeps its storage per origin. So the port is
// chosen once and reused; it moves only when something else holds it.
async function choosePort(config, state, save) {
  if (config.port) {
    if (!(await canListen(config.port))) {
      throw Object.assign(new Error(`port ${config.port} is in use`), { exitCode: EXIT.PORT_IN_USE, code: "PORT_IN_USE" });
    }
    return { port: config.port, portChanged: false };
  }
  if (state.port && (await canListen(state.port))) return { port: state.port, portChanged: false };
  const previous = state.port || null;
  state.port = await randomFreePort();
  save();
  if (previous) log("WARN", `[standalone] port ${previous} is in use; moved to ${state.port}`);
  return { port: state.port, portChanged: !!previous, previousPort: previous };
}

// ── Postgres ─────────────────────────────────────────────────────────────────

async function pgBinaries() {
  const plat = process.platform === "win32" ? "windows" : process.platform;
  return import(`@embedded-postgres/${plat}-${process.arch}`);
}

// A server that died without stopping Postgres (SIGKILL of the server only) leaves the postmaster
// running on the data dir, and the next start would fail on its postmaster.pid. Stop it first.
// A pid file whose process is gone is left to Postgres, which discards it on start. One whose pid
// now belongs to some other program (reused after a reboot) makes Postgres refuse to start, and
// pg_ctl would signal that program — so it is removed instead; our lock rules out a live sibling.
async function stopOrphanPostgres(pgDir) {
  const pidFile = path.join(pgDir, "postmaster.pid");
  let pid;
  try { pid = Number(fs.readFileSync(pidFile, "utf8").split("\n")[0]); } catch { return; }
  try { process.kill(pid, 0); } catch (e) { if (e.code === "ESRCH") return; }
  // Windows shows the data dir as pg_ctl wrote it: forward slashes, whatever case it was given in.
  const normal = (s) => (IS_WINDOWS ? s.replace(/\\/g, "/").toLowerCase() : s);
  const cmd = normal(commandLineOf(pid));
  if (!cmd.includes("postgres") || !cmd.includes(normal(pgDir))) {
    log("WARN", `[standalone] postmaster.pid names pid ${pid}, which is not our postgres; removing it`);
    fs.rmSync(pidFile, { force: true });
    return;
  }
  const { pg_ctl } = await pgBinaries();
  const r = spawnSync(pg_ctl, ["stop", "-D", pgDir, "-m", "fast", "-w", "-t", "30"], { encoding: "utf8" });
  log("WARN", `[standalone] stopped orphan postmaster ${pid}: exit=${r.status} ${(r.stdout || r.stderr || "").trim()}`);
  mark("pgOrphanStop");
}

// A Windows program that cannot load a DLL dies in the loader with this exit code and prints nothing.
// The package needs one thing from the computer, the Microsoft Visual C++ runtime, so this means that.
const STATUS_DLL_NOT_FOUND = 0xc0000135;
const VC_RUNTIME_URL = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

// Shown by app versions that know nothing about this error, so it has to stand on its own.
function missingRuntimeError(program) {
  log("ERROR", `[standalone] ${program} could not load a DLL (exit 0xC0000135, STATUS_DLL_NOT_FOUND): the Microsoft Visual C++ Redistributable (x64) is not installed`);
  return Object.assign(
    new Error(`데이터베이스를 시작하려면 Microsoft Visual C++ 재배포 가능 패키지(x64)가 필요합니다. ${VC_RUNTIME_URL} 에서 내려받아 설치한 뒤 다시 시작하세요. ARM Windows 에서도 x64 용을 설치합니다. / The database needs the Microsoft Visual C++ Redistributable (x64). Download and install it from ${VC_RUNTIME_URL}, then start again. Windows on ARM needs the x64 one too.`),
    { exitCode: EXIT.BOOT_FAILED, code: "PG_DLL_MISSING" },
  );
}

// Runs the package's own programs rather than reading the registry, which says nothing reliable about
// what an x64 program finds under ARM emulation. The program that could not load, or null.
async function programMissingRuntime() {
  if (!IS_WINDOWS) return null;
  const { pg_ctl, initdb } = await pgBinaries();
  for (const program of [pg_ctl, initdb]) {
    const r = spawnSync(program, ["--version"], { stdio: "ignore", windowsHide: true, timeout: 60000 });
    if (r.status === STATUS_DLL_NOT_FOUND) return path.basename(program);
  }
  return null;
}

async function startPostgres(dataDir, state) {
  const { default: EmbeddedPostgres } = await import("embedded-postgres");
  const pgDir = path.join(dataDir, "pg");
  const fresh = !fs.existsSync(path.join(pgDir, "PG_VERSION"));
  const port = await ephemeralPort();
  const pg = new EmbeddedPostgres({
    databaseDir: pgDir,
    port,
    user: "issuetracker",
    password: state.pgPassword,
    authMethod: "scram-sha-256",
    persistent: true,
    // Windows: initdb puts its own install path into SQL, in the ANSI code page. Under a Korean user
    // folder a UTF8 cluster rejects those bytes, so the cluster takes any bytes and the one database
    // the api uses is created as UTF8 below.
    initdbFlags: [`--encoding=${IS_WINDOWS ? "SQL_ASCII" : "UTF8"}`, "--locale=C"],
    // Loopback TCP only; no unix socket in /tmp that another install could collide with.
    postgresFlags: ["-c", `listen_addresses=${HOST}`, ...(IS_WINDOWS ? [] : ["-c", "unix_socket_directories="])],
    onLog: (m) => { if (logStream) logStream.write(`[pg] ${m}${m.endsWith("\n") ? "" : "\n"}`); },
    onError: (e) => log("ERROR", "[pg]", e),
  });
  if (fresh) {
    // A half-made cluster from an interrupted first run cannot be resumed; start it over.
    fs.rmSync(pgDir, { recursive: true, force: true });
    progress("db-init");
    await pg.initialise().catch(async (e) => {
      const status = Number(/\(code: (\d+)/.exec(e.message)?.[1]);
      throw status === STATUS_DLL_NOT_FOUND ? missingRuntimeError("initdb.exe") : e;
    });
    mark("pgInit");
  }
  progress("db-start");
  if (!fresh) await stopOrphanPostgres(pgDir);
  if (IS_WINDOWS) await startWithPgCtl(pgDir, port);
  else await pg.start();
  mark("pgStart");
  const { Client } = require("pg");
  const c = new Client({ host: HOST, port, user: "issuetracker", password: state.pgPassword, database: "postgres" });
  await c.connect();
  const exists = (await c.query("SELECT 1 FROM pg_database WHERE datname = 'issuetracker'")).rowCount > 0;
  if (!exists) await c.query(`CREATE DATABASE issuetracker${IS_WINDOWS ? " ENCODING 'UTF8' TEMPLATE template0" : ""}`);
  await c.end();
  mark("pgDb");
  return { pg, port, fresh, pgDir };
}

// On Windows pg_ctl runs Postgres instead of embedded-postgres: postgres.exe refuses to run from an
// elevated process and only pg_ctl drops the rights first, and with no signals there to stop it the
// library falls back to `taskkill /f`. The postmaster is then no child of ours, so `pg.process` stays
// empty and the library's exit hook does nothing. Its output needs its own file: pg_ctl appends through
// CMD.EXE, which cannot open a file this process has open. pg_ctl must not hold a pipe of ours either,
// or the postmaster would inherit it.
async function startWithPgCtl(pgDir, port) {
  const { pg_ctl } = await pgBinaries();
  const log = path.join(path.dirname(pgDir), "logs", "postgres.log");
  rotateLog(log);
  const r = spawnSync(pg_ctl, ["start", "-D", pgDir, "-w", "-t", "60", "-l", log, "-o", `-p ${port} -c listen_addresses=${HOST}`], {
    stdio: "ignore", windowsHide: true, env: { ...process.env, LC_MESSAGES: "C" },
  });
  if (r.status === STATUS_DLL_NOT_FOUND) throw missingRuntimeError("pg_ctl.exe");
  if (r.status !== 0) throw new Error(`pg_ctl start failed (exit ${r.status}): see ${log}`);
}

async function stopWithPgCtl(pgDir) {
  const { pg_ctl } = await pgBinaries();
  const stop = (mode, seconds) => spawnSync(pg_ctl, ["stop", "-D", pgDir, "-m", mode, "-w", "-t", seconds], { stdio: "ignore", windowsHide: true }).status === 0;
  if (!stop("fast", "15")) {
    log("WARN", "[standalone] postgres fast shutdown is slow; stopping it immediately");
    stop("immediate", "5");
  }
}

// Fast shutdown (SIGINT, what `pg_ctl stop -m fast` sends), then immediate if it hangs.
async function stopPostgres(pg, pgDir) {
  if (IS_WINDOWS) return stopWithPgCtl(pgDir);
  const proc = pg.process;
  if (!proc || proc.exitCode !== null) return;
  const exited = new Promise((r) => proc.once("exit", r));
  proc.kill("SIGINT");
  const late = setTimeout(() => { log("WARN", "[standalone] postgres fast shutdown is slow; sending SIGQUIT"); proc.kill("SIGQUIT"); }, 15000);
  await exited;
  clearTimeout(late);
}

// ── api ──────────────────────────────────────────────────────────────────────

function configureApiEnv({ origin, pgPort, state, jwtSecret }) {
  // Nothing from the app's own environment may redirect the api elsewhere.
  for (const k of Object.keys(process.env)) {
    if (/^(DATABASE_URL|PG[A-Z_]*|AWS_[A-Z_]*|DYNAMODB_[A-Z_]*|S3_[A-Z_]*|SMTP_[A-Z_]*|JWT_[A-Z_]*)$/.test(k)) delete process.env[k];
  }
  Object.assign(process.env, {
    NODE_ENV: "production",
    STAGE: "standalone",
    SERVICE_VERSION: PKG.version,
    DB_BACKEND: "postgres",
    DB_AUTO_INIT: "false",
    PGHOST: HOST,
    PGPORT: String(pgPort),
    PGUSER: "issuetracker",
    PGPASSWORD: state.pgPassword,
    PGDATABASE: "issuetracker",
    JWT_SECRET: jwtSecret,
    JWT_EXPIRES_IN: "30d",
    // validateEnv() and config/dynamodb.js (loaded by the DynamoDB-only widget and git services)
    // insist on these two. The endpoint is the discard port, so those services fail locally at
    // once — the git hook fires on every status change — instead of calling AWS with these keys.
    AWS_REGION: "us-east-1",
    DYNAMODB_TABLE_NAME: "standalone-unused",
    DYNAMODB_ENDPOINT: `http://${HOST}:9`,
    // Same-origin local-disk S3 (local-s3.js).
    AWS_ACCESS_KEY_ID: state.s3AccessKeyId,
    AWS_SECRET_ACCESS_KEY: state.s3SecretAccessKey,
    S3_ENDPOINT: `${origin}/_s3`,
    S3_PUBLIC_ENDPOINT: `${origin}/_s3`,
    S3_FORCE_PATH_STYLE: "true",
    UPLOAD_BUCKET: "standalone",
    FRONT_URL: origin,
    IT_SELF_HOST: origin,
    TRUSTED_PROXY_HOPS: "0",
    RELAY_AGENT_ENABLED: process.env.RELAY_AGENT_ENABLED || "false",
  });
}

async function migrate(apiRequire) {
  const knex = apiRequire("./src/repositories/postgres/pool");
  try {
    const [, applied] = await knex.migrate.latest({
      directory: path.join(API_DIR, "src", "repositories", "postgres", "migrations"),
      tableName: "knex_migrations",
    });
    mark("migrate");
    return { knex, applied: applied.length };
  } catch (e) {
    // knex refuses a database that has migrations this package does not ship: an older package on
    // data written by a newer one.
    if (/migration directory is corrupt/i.test(e.message || "")) {
      throw Object.assign(new Error("the data was written by a newer standalone package"), { exitCode: EXIT.BOOT_FAILED, code: "DATA_TOO_NEW" });
    }
    throw e;
  }
}

// First start: the local admin and its org, made through the normal signup path so the account is
// exactly what a self-hosted first user gets (platform admin, master, approved) — but with a random
// password nobody ever sees. Entry is by a token the app holds (README "로그인 없음").
// `bootstrapped` in server.json marks a finished seed, so a crash halfway re-runs only what is missing.
async function ensureAdmin(apiRequire, config, state, save) {
  const authService = apiRequire("./src/services/authService");
  // Data from before the id was recorded used the default.
  let adminUserId = state.adminUserId || DEFAULT_ADMIN_USER_ID;
  let user = await authService.findUserById(adminUserId);
  let firstRun = false;
  if (!user) {
    firstRun = true;
    progress("seed");
    if (config.adminEmail && !EMAIL_FORMAT.test(config.adminEmail)) throw configError("STANDALONE_ADMIN_EMAIL is not an email address");
    adminUserId = config.adminEmail || DEFAULT_ADMIN_USER_ID;
    // Before the account exists, so a crash during signup resumes on this account.
    state.adminUserId = adminUserId;
    save();
    const seedMod = apiRequire("./src/services/seedFirstUserService");
    const seedOriginal = seedMod.seedFirstUserWorkspace;
    let seeding = null;
    // signup() starts the seed without awaiting it; capture it so "ready" means seeded.
    seedMod.seedFirstUserWorkspace = (args) => (seeding = seedOriginal(args));
    try {
      await authService.signup({
        userId: adminUserId,
        email: adminUserId,
        password: `${crypto.randomBytes(24).toString("base64url")}aA1!`,
        name: config.adminName,
        orgName: config.orgName,
        orgSlug: DEFAULT_ORG_SLUG,
      });
    } finally {
      seedMod.seedFirstUserWorkspace = seedOriginal;
    }
    if (seeding) await seeding;
    mark("seed");
    user = await authService.findUserById(adminUserId);
  } else if (!state.bootstrapped && !activeMemberships(user).length) {
    progress("seed");
    await apiRequire("./src/services/seedFirstUserService").seedFirstUserWorkspace({
      userId: adminUserId, name: user.name, orgName: config.orgName, orgSlug: DEFAULT_ORG_SLUG,
    });
    mark("seed");
    user = await authService.findUserById(adminUserId);
  }
  if (!state.bootstrapped) {
    // The seed takes no language, and the org's language decides what is stored and sent.
    const org = activeMemberships(user)[0];
    if (config.orgLang && org) {
      await apiRequire("./src/services/orgService").updateOrg(org.orgId, { emailLang: config.orgLang })
        .catch((e) => log("WARN", "[standalone] org language not set:", e));
    }
    state.bootstrapped = new Date().toISOString();
    save();
  }
  return { authService, user, firstRun };
}

// Data made by a package before the agent install guide (0.1.1 and older) gets it once; an org flag
// makes every later start a single read per org. A failure is logged and the server starts anyway.
async function addAgentInstallGuide(apiRequire) {
  try {
    const { ensureAgentInstallGuide } = apiRequire("./src/services/seedGuideDocs");
    for (const o of await apiRequire("./src/services/orgService").listActiveOrgs()) {
      const r = await ensureAgentInstallGuide(o.id).catch((e) => log("WARN", `[standalone] agent install guide ${o.id} failed:`, e));
      if (r && r.reason !== "already-ran") log("INFO", `[standalone] agent install guide ${o.id}: ${r.action}${r.reason ? ` (${r.reason})` : ""}`);
    }
  } catch (e) {
    log("WARN", "[standalone] agent install guide skipped:", e);
  }
}

function activeMemberships(user) {
  return (Array.isArray(user.memberships) ? user.memberships : []).filter((m) => m && !m.withdrawn);
}

function adminClaims(user) {
  return { sub: user.UserID, name: user.name || null, email: user.email || null, tokenVersion: user.tokenVersion || 0 };
}

// ── main ─────────────────────────────────────────────────────────────────────

async function main() {
  const config = readConfig();
  fs.mkdirSync(config.dataDir, { recursive: true, mode: 0o700 });
  const logFile = openLog(config.dataDir);
  log("INFO", `[standalone] ${PKG.version} starting (node ${process.version} ${process.platform}-${process.arch}, pid ${process.pid})`);
  // Before the first start has written anything: a retry after installing the runtime begins clean.
  if (!fs.existsSync(path.join(config.dataDir, "pg", "PG_VERSION"))) {
    if (IS_WINDOWS) progress("runtime-check");
    const program = await programMissingRuntime();
    if (program) throw missingRuntimeError(program);
  }
  const releaseLock = acquireLock(config.dataDir);
  process.on("exit", releaseLock);

  const { state, save } = loadState(config.dataDir);
  save();
  const { port, portChanged, previousPort } = await choosePort(config, state, save);
  const origin = `http://${HOST}:${port}`;

  const { pg, port: pgPort, fresh, pgDir } = await startPostgres(config.dataDir, state);
  let stopping = false;
  let server = null;
  let knex = null;

  async function shutdown(reason, exitCode = EXIT.OK) {
    if (stopping) return;
    stopping = true;
    const s = performance.now();
    log("INFO", `[standalone] stopping (${reason})`);
    const deadline = setTimeout(() => { log("ERROR", "[standalone] stop deadline passed"); process.exit(EXIT.BOOT_FAILED); }, STOP_DEADLINE_MS);
    deadline.unref();
    if (server) {
      const closed = new Promise((r) => server.close(r));
      server.closeIdleConnections();
      const force = setTimeout(() => server.closeAllConnections(), 3000);
      await closed;
      clearTimeout(force);
    }
    if (knex) await knex.destroy().catch(() => {});
    await stopPostgres(pg, pgDir).catch((e) => log("ERROR", "[standalone] postgres stop failed:", e));
    releaseLock();
    emit("stopped", { reason, stopMs: Math.round(performance.now() - s) });
    logStream.end(() => process.exit(exitCode));
  }
  for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(sig, () => shutdown(sig));
  process.on("uncaughtException", (e) => { log("ERROR", "[standalone] uncaught:", e); shutdown("uncaughtException", EXIT.BOOT_FAILED); });
  process.on("unhandledRejection", (e) => log("ERROR", "[standalone] unhandled rejection:", e));

  try {
    configureApiEnv({ origin, pgPort, state, jwtSecret: config.jwtSecret });
    const apiRequire = createRequire(path.join(API_DIR, "package.json"));
    progress(fresh ? "data-init" : "data-check");
    const migrated = await migrate(apiRequire);
    knex = migrated.knex;

    progress("api-load");
    const express = apiRequire("express");
    const apiApp = apiRequire("./src/app.js");
    mark("apiLoad");
    const { authService, user, firstRun } = await ensureAdmin(apiRequire, config, state, save);
    const org = activeMemberships(user)[0] || null;
    await addAgentInstallGuide(apiRequire);

    const { createLocalS3 } = require("./local-s3");
    const app = express();
    app.disable("x-powered-by");
    // Only the one origin. The local S3 signatures and the webview's stored session are bound to
    // it, and refusing other Host values keeps DNS-rebinding pages from reaching the server.
    const expectedHost = `${HOST}:${port}`;
    app.use((req, res, next) => (req.headers.host === expectedHost ? next() : res.status(421).end()));
    app.use("/_s3", createLocalS3({
      root: path.join(config.dataDir, "files"),
      accessKeyId: state.s3AccessKeyId,
      secretAccessKey: state.s3SecretAccessKey,
      region: "us-east-1",
      apiRequire,
    }));
    // Static web first so the api's no-store / X-Frame-Options middleware does not touch assets.
    app.use(express.static(WEB_DIR, { index: false, maxAge: "1h" }));
    app.use(apiApp);
    // SPA fallback: any other GET that is not an API path gets index.html.
    const indexHtml = path.join(WEB_DIR, "index.html");
    app.get(/^(?!\/(api|_s3)\/).*/, (req, res) => res.sendFile(indexHtml));

    progress("listen");
    server = await new Promise((resolve, reject) => {
      const s = app.listen({ port, host: HOST, exclusive: true }, () => resolve(s));
      s.once("error", (e) => reject(e.code === "EADDRINUSE"
        ? Object.assign(new Error(`port ${port} is in use`), { exitCode: EXIT.PORT_IN_USE, code: "PORT_IN_USE" })
        : e));
    });
    mark("listen");

    if (stopping) return;
    if (config.control) listenForCommands(authService, shutdown, user.UserID);
    emit("ready", {
      contract: CONTRACT,
      version: PKG.version,
      origin,
      port,
      portChanged,
      ...(portChanged ? { previousPort } : {}),
      pid: process.pid,
      dataDir: config.dataDir,
      logFile,
      firstRun,
      freshDatabase: fresh,
      migrationsApplied: migrated.applied,
      admin: adminClaims(user),
      org: org ? { id: org.orgId, slug: org.slug } : null,
      node: process.version,
      timingsMs: timings,
    });
    log("INFO", `[standalone] ready at ${origin} in ${timings.listen} ms`);
  } catch (e) {
    // Boot failed after Postgres came up: take it down rather than leave an orphan.
    stopping = true;
    if (knex) await knex.destroy().catch(() => {});
    await stopPostgres(pg, pgDir).catch(() => {});
    throw e;
  }
}

// stdin control channel (STANDALONE_CONTROL=stdin). One JSON command per line; EOF means the app
// is gone, which is how the server follows the app out even when the app was killed outright.
function listenForCommands(authService, shutdown, adminUserId) {
  const rl = readline.createInterface({ input: process.stdin });
  rl.on("line", async (line) => {
    let msg;
    try { msg = JSON.parse(line); } catch { return emit("command-error", { message: "not JSON" }); }
    const id = msg && msg.id;
    try {
      if (msg.cmd === "stop") return shutdown("stdin stop");
      if (msg.cmd === "admin-token") {
        const user = await authService.findUserById(adminUserId);
        return emit("admin-token", { id, token: authService.signAccessToken(user), admin: adminClaims(user) });
      }
      emit("command-error", { id, message: `unknown command ${msg.cmd}` });
    } catch (e) {
      emit("command-error", { id, message: e.message });
    }
  });
  rl.on("close", () => shutdown("stdin closed"));
}

// The app's question before a first start: one JSON line, no data folder and no environment needed.
if (process.argv[2] === "--check-runtime") {
  programMissingRuntime().then(
    (program) => { emit("runtime", { missing: program !== null, url: VC_RUNTIME_URL }); },
    (e) => { process.stderr.write(`${e && e.message}\n`); process.exitCode = EXIT.BOOT_FAILED; },
  );
} else main().catch((e) => {
  fail((e && e.exitCode) || EXIT.BOOT_FAILED, e && /^[A-Z_]+$/.test(e.code || "") ? e.code : "BOOT_FAILED", e);
});
