// The run contract end to end, against the real start.js, spawned as the app spawns it: the whole
// server as start.js wires it, the sample included.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { verifyHs256 } from "../base/auth.js";
import { SECRET, api, request, tempDir, token } from "./base/helpers.js";
import { START, startServer } from "./helpers.js";

test("first start, second instance, stop, restart, crash and EOF", async (t) => {
  // First start on an empty data folder.
  let s = startServer();
  let ready = await s.settled;
  assert.equal(ready.event, "ready", JSON.stringify(ready));
  assert.deepEqual(s.events.filter((e) => e.event === "progress").map((e) => e.stage), ["data-init", "listen"]);
  for (const e of s.events.filter((e) => e.event === "progress")) {
    assert.ok(typeof e.label?.ko === "string" && typeof e.label?.en === "string", `${e.stage} names itself`);
  }
  assert.ok(s.lines.every((l) => JSON.parse(l)), "stdout carries only JSON lines");
  // The fields the app's `Ready` requires (standalone/server.rs), and the origin it insists on.
  assert.equal(ready.contract, 1);
  assert.equal(ready.origin, `http://127.0.0.1:${ready.port}`);
  assert.ok(ready.port >= 20000 && ready.port < 40000, `${ready.port}`);
  assert.equal(ready.freshDatabase, true);
  assert.equal(ready.migrationsApplied, 2);
  assert.equal(ready.admin, undefined, "no account: the app signs { sub: \"local\" } itself");
  assert.equal(ready.pid, s.child.pid);
  assert.equal(ready.dataDir, s.dataDir);

  const state = JSON.parse(fs.readFileSync(path.join(s.dataDir, "server.json"), "utf8"));
  assert.equal(state.port, ready.port);
  assert.deepEqual(Object.keys(state), ["port"]);
  if (process.platform !== "win32") {
    for (const f of ["server.json", "server.lock", "app.db", "logs/server.log"]) {
      assert.equal(fs.statSync(path.join(s.dataDir, f)).mode & 0o777, 0o600, f);
    }
  }

  // The token the app signs (Supervisor::sign_token: sub local, aud, minutes of life).
  const iat = Math.floor(Date.now() / 1000);
  const { signHs256 } = await import("../base/auth.js");
  const appToken = signHs256({ sub: "local", aud: "web", iat, exp: iat + 15 * 60 }, SECRET);
  const added = await api(ready.port, "POST", "/api/notes", { title: "kept" }, { Authorization: `Bearer ${appToken}` });
  assert.equal(added.status, 201);
  assert.ok(verifyHs256(appToken, SECRET, "web"));
  assert.equal(verifyHs256(appToken, SECRET, "mcp"), null, "a window's token is no use at /api/mcp");

  // The only command is stop; anything else, the old admin-token included, is answered as unknown.
  s.send({ cmd: "admin-token", id: "t1" });
  assert.match((await s.next((e) => e.event === "command-error" && e.id === "t1")).message, /unknown command/);
  s.send({ cmd: "nope", id: "t2" });
  assert.match((await s.next((e) => e.event === "command-error" && e.id === "t2")).message, /unknown command/);

  // A second server on the same data folder is refused.
  const second = startServer({ dataDir: s.dataDir });
  const refused = await second.settled;
  assert.equal(refused.code, "LOCKED");
  assert.equal((await second.exited).code, 3);

  // stdin stop.
  s.send({ cmd: "stop" });
  assert.equal((await s.next((e) => e.event === "stopped")).reason, "stdin stop");
  assert.equal((await s.exited).code, 0);
  assert.ok(!fs.existsSync(path.join(s.dataDir, "server.lock")), "lock released");
  // After `ready` too: through requests, unknown commands, a refused second start and the stop.
  assert.ok(s.lines.every((l) => JSON.parse(l)), "stdout carries only JSON lines, to the end");

  // Restart: same port, not a first run, the data is there.
  s = startServer({ dataDir: s.dataDir });
  const again = await s.settled;
  assert.equal(again.port, ready.port);
  assert.equal(again.freshDatabase, false);
  assert.equal(again.migrationsApplied, 0);
  assert.deepEqual(s.events.filter((e) => e.event === "progress").map((e) => e.stage), ["data-check", "listen"]);
  assert.equal((await api(again.port, "GET", "/api/notes")).json.data[0].title, "kept");

  // SIGTERM stops it cleanly (Windows has no SIGTERM; the app uses stdin there).
  if (process.platform !== "win32") {
    s.child.kill("SIGTERM");
    assert.equal((await s.next((e) => e.event === "stopped")).reason, "SIGTERM");
    assert.equal((await s.exited).code, 0);
    s = startServer({ dataDir: s.dataDir });
    await s.settled;
  }

  // Killed outright: the stale lock does not stop the next start.
  s.child.kill("SIGKILL");
  await s.exited;
  assert.ok(fs.existsSync(path.join(s.dataDir, "server.lock")), "a killed server leaves its lock");
  s = startServer({ dataDir: s.dataDir });
  assert.equal((await s.settled).event, "ready");

  // The app going away closes stdin: the server follows it out.
  s.child.stdin.end();
  assert.equal((await s.next((e) => e.event === "stopped")).reason, "stdin closed");
  assert.equal((await s.exited).code, 0);
  assert.ok(s.lines.every((l) => JSON.parse(l)), "stdout carries only JSON lines, to the end");
});

// Refused by config.js (test/base/config.test.js), as the process reports it.
test("the process itself refuses to start: error event, exit 2", async () => {
  for (const env of [{ AUTH_MODE: "none", STANDALONE_BIND: "0.0.0.0", STANDALONE_PUBLIC_ORIGIN: "https://a.example" }, { STANDALONE_JWT_SECRET: "short" }]) {
    const s = startServer({ env });
    const error = await s.settled;
    assert.equal(error.event, "error");
    assert.equal(error.code, "CONFIG");
    assert.equal((await s.exited).code, 2);
  }
});

test("a port that moved is reported, a forced port in use is PORT_IN_USE", async () => {
  const dataDir = path.join(tempDir(), "data");
  let s = startServer({ dataDir });
  const first = await s.settled;
  await s.stop();

  const blocker = net.createServer().listen(first.port, "127.0.0.1");
  await new Promise((r) => blocker.once("listening", r));
  try {
    s = startServer({ dataDir });
    const moved = await s.settled;
    assert.equal(moved.portChanged, true);
    assert.equal(moved.previousPort, first.port);
    assert.notEqual(moved.port, first.port);
    await s.stop();

    s = startServer({ env: { STANDALONE_PORT: String(first.port) } });
    assert.equal((await s.settled).code, "PORT_IN_USE");
    assert.equal((await s.exited).code, 4);
  } finally {
    blocker.close();
  }
});

test("data written by a newer server is DATA_TOO_NEW", async () => {
  const dataDir = path.join(tempDir(), "data");
  fs.mkdirSync(dataDir);
  const db = new DatabaseSync(path.join(dataDir, "app.db"));
  db.exec("PRAGMA user_version = 99");
  db.close();
  const s = startServer({ dataDir });
  const error = await s.settled;
  assert.equal(error.code, "DATA_TOO_NEW");
  assert.equal((await s.exited).code, 1);
});

test("a damaged server.json does not stop the start", async () => {
  for (const content of ["null", '{"port":"abc"}', '{"port":70000}', "[1]", "{"]) {
    const dataDir = path.join(tempDir(), "data");
    fs.mkdirSync(dataDir);
    fs.writeFileSync(path.join(dataDir, "server.json"), content);
    const s = startServer({ dataDir });
    assert.equal((await s.settled).event, "ready", content);
    await s.stop();
  }
});

test("a large log is rotated at start", async () => {
  const dataDir = path.join(tempDir(), "data");
  fs.mkdirSync(path.join(dataDir, "logs"), { recursive: true });
  fs.writeFileSync(path.join(dataDir, "logs", "server.log"), Buffer.alloc(6 * 1024 * 1024, "x"));
  const s = startServer({ dataDir });
  await s.settled;
  await s.stop();
  assert.equal(fs.statSync(path.join(dataDir, "logs", "server.log.1")).size, 6 * 1024 * 1024);
  assert.ok(fs.statSync(path.join(dataDir, "logs", "server.log")).size < 1024 * 1024);
});

// The lock names a live server even when it was started through a symlink, as a package under
// macOS's /tmp is (/tmp -> /private/tmp): `ps` shows the path as given, not the resolved one.
test("a server started through a symlinked path still holds its lock", { skip: process.platform === "win32" }, async () => {
  const link = path.join(tempDir(), "server-link");
  fs.symlinkSync(path.dirname(START), link);
  const first = startServer({ start: path.join(link, "start.js") });
  assert.equal((await first.settled).event, "ready");
  const second = startServer({ dataDir: first.dataDir, start: path.join(link, "start.js") });
  try {
    const refused = await second.settled;
    assert.equal(refused.code, "LOCKED", JSON.stringify(refused));
    assert.equal((await second.exited).code, 3);
  } finally {
    await Promise.all([first.stop(), second.stop()]);
  }
});

// `npm start` runs `node start.js` from the server folder, so the holder's command line carries a
// relative script path. The folder is held by the process, whatever it was started as.
test("a server started as `node start.js` from its folder (npm start) holds its lock", async () => {
  const relative = startServer({ start: "start.js", cwd: path.dirname(START) });
  assert.equal((await relative.settled).event, "ready");
  const second = startServer({ dataDir: relative.dataDir });
  try {
    const refused = await second.settled;
    assert.equal(refused.code, "LOCKED", JSON.stringify(refused));
  } finally {
    await Promise.all([relative.stop(), second.stop()]);
  }
});

// A holder that has taken the folder but not written `server.lock` yet: the next start is refused,
// it does not read the empty file as a lock left behind.
test("a lock whose holder has not written it yet is not taken over", async () => {
  const dataDir = path.join(tempDir(), "data");
  fs.mkdirSync(dataDir);
  fs.writeFileSync(path.join(dataDir, "server.lock"), "");
  const holder = spawn(process.execPath, ["-e", `
    const db = new (require("node:sqlite").DatabaseSync)(${JSON.stringify(path.join(dataDir, "server.lock.db"))});
    db.exec("PRAGMA locking_mode = EXCLUSIVE; PRAGMA journal_mode = OFF; BEGIN EXCLUSIVE; COMMIT;");
    console.log("held");
    process.stdin.on("end", () => process.exit(0)).resume();`], { stdio: ["pipe", "pipe", "inherit"] });
  await new Promise((resolve) => holder.stdout.once("data", resolve));
  const s = startServer({ dataDir });
  try {
    const settled = await s.settled;
    assert.equal(settled.code, "LOCKED", JSON.stringify(settled));
  } finally {
    holder.stdin.end();
    await s.stop();
  }
});

test("parallel starts on a data dir a stopped server left its lock in: exactly one runs", async () => {
  for (let round = 0; round < 5; round++) {
    const dataDir = path.join(tempDir(), "data");
    fs.mkdirSync(dataDir);
    fs.writeFileSync(path.join(dataDir, "server.lock"), JSON.stringify({ pid: 999999, startedAt: "2026-01-01T00:00:00.000Z" }));
    const servers = Array.from({ length: 8 }, () => startServer({ dataDir }));
    const settled = await Promise.all(servers.map((s) => s.settled));
    const ready = settled.filter((e) => e.event === "ready").length;
    for (const s of servers) if (s.child.exitCode === null) s.child.kill("SIGTERM");
    await Promise.all(servers.map((s) => s.exited));
    assert.equal(ready, 1, `round ${round}: ${ready} servers ran on one data dir at once`);
    assert.deepEqual(settled.filter((e) => e.event !== "ready").map((e) => e.code), Array(7).fill("LOCKED"));
  }
});

test("a refused second start does not rotate the running server's log", async () => {
  const a = startServer();
  const { port } = await a.settled;
  const log = path.join(a.dataDir, "logs", "server.log");
  fs.appendFileSync(log, Buffer.alloc(6 * 1024 * 1024, "x"));
  try {
    const b = startServer({ dataDir: a.dataDir });
    assert.equal((await b.settled).code, "LOCKED");
    await b.exited;
    // The running server logs every MCP tool call; its line must land in server.log.
    await request(port, {
      method: "POST",
      path: "/api/mcp",
      headers: { Authorization: `Bearer ${token({ aud: "mcp", sub: "after_refused" })}`, "Content-Type": "application/json", Accept: "application/json" },
      body: { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "list_notes", arguments: {} } },
    });
    await new Promise((r) => setTimeout(r, 200));
    assert.ok(!fs.existsSync(log + ".1"), "the running server's log was rotated away");
    assert.match(fs.readFileSync(log, "utf8"), /by after_refused/);
  } finally {
    await a.stop();
  }
});
