// Starts the server the way the app's Supervisor does (standalone/server.rs `spawn`): a cleared
// environment with the secret in it, stdout read line by line, stdin as the control channel.
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { signHs256 } from "../../base/auth.js";

export const START = path.join(import.meta.dirname, "..", "..", "start.js");
export const SECRET = crypto.randomBytes(32).toString("hex");

export const tempDir = () => fs.mkdtempSync(path.join(os.tmpdir(), "ari-server-test-"));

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

export const token = (claims = {}, secret = SECRET) => {
  const iat = Math.floor(Date.now() / 1000);
  return signHs256({ sub: "local", aud: "web", iat, exp: iat + 300, ...claims }, secret);
};

// A raw HTTP request, so Host and Origin can be anything (fetch fixes Host).
export function request(port, { method = "GET", path: p = "/", headers = {}, body, host = `127.0.0.1:${port}` } = {}) {
  const data = body === undefined ? undefined : Buffer.from(typeof body === "string" ? body : JSON.stringify(body));
  return new Promise((resolve, reject) => {
    const sized = data ? { "Content-Length": data.length } : {};
    const req = http.request({ host: "127.0.0.1", port, method, path: p, headers: { Host: host, ...sized, ...headers }, setHost: false }, (res) => {
      const chunks = [];
      res.on("data", (c) => chunks.push(c));
      res.on("end", () => {
        const text = Buffer.concat(chunks).toString("utf8");
        let json;
        try {
          json = JSON.parse(text);
        } catch { /* not JSON */ }
        resolve({ status: res.statusCode, headers: res.headers, text, json });
      });
    });
    req.on("error", reject);
    req.end(data);
  });
}

// An authorized JSON request.
export const api = (port, method, p, body, extra = {}) =>
  request(port, {
    method,
    path: p,
    body,
    headers: { Authorization: `Bearer ${token()}`, ...(method !== "GET" && { "Content-Type": "application/json" }), ...extra },
  });
