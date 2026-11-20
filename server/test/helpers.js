// Starts the whole server, as start.js wires it, the way the app's Supervisor does
// (standalone/server.rs `spawn`): a cleared environment with the secret in it, stdout read line by
// line, stdin as the control channel.
import { spawn } from "node:child_process";
import path from "node:path";
import readline from "node:readline";
import { SECRET, tempDir } from "./base/helpers.js";

export const START = path.join(import.meta.dirname, "..", "start.js");

export function startServer({ dataDir = path.join(tempDir(), "data"), env = {}, control = true, start = START, cwd } = {}) {
  const child = spawn(process.execPath, [start], {
    cwd,
    env: {
      PATH: process.env.PATH,
      HOME: process.env.HOME,
      STANDALONE_DATA_DIR: dataDir,
      STANDALONE_JWT_SECRET: SECRET,
      STANDALONE_WEB_DIR: path.join(dataDir, "..", "no-web"),
      ...(control && { STANDALONE_CONTROL: "stdin" }),
      ...env,
    },
    stdio: ["pipe", "pipe", "ignore"],
  });
  const lines = [];
  const events = [];
  const waiters = [];
  readline.createInterface({ input: child.stdout }).on("line", (line) => {
    lines.push(line);
    let event;
    try {
      event = JSON.parse(line);
    } catch {
      event = { event: "not-json", line };
    }
    events.push(event);
    for (const w of [...waiters]) if (w.match(event)) waiters.splice(waiters.indexOf(w), 1) && w.resolve(event);
  });
  const exited = new Promise((resolve) => child.once("exit", (code, signal) => resolve({ code, signal })));
  const next = (match, ms = 15000) =>
    new Promise((resolve, reject) => {
      const hit = events.find(match);
      if (hit) return resolve(hit);
      waiters.push({ match, resolve });
      setTimeout(() => reject(new Error(`no matching event; got ${JSON.stringify(events)}`)), ms).unref();
    });
  const send = (msg) => child.stdin.write(JSON.stringify(msg) + "\n");
  const settled = next((e) => e.event === "ready" || e.event === "error");
  const stop = async () => {
    if (child.exitCode === null && child.signalCode === null) send({ cmd: "stop" });
    return exited;
  };
  return { child, dataDir, lines, events, next, send, exited, settled, stop };
}
