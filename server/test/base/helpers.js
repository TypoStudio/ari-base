// The base served in this process with whatever routes and tools a test hands it (`serve`), tokens
// as the app signs them, and raw HTTP requests. A feature's tests serve the base with their own
// routes and tools; the whole server as start.js wires it is ../helpers.js.
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { createAuth, signHs256 } from "../../base/auth.js";
import { createApp } from "../../base/http.js";

const SERVER = path.join(import.meta.dirname, "..", "..");
export const SECRET = crypto.randomBytes(32).toString("hex");
export const BRAND = JSON.parse(fs.readFileSync(path.join(SERVER, "..", "brand.json"), "utf8"));
export const VERSION = JSON.parse(fs.readFileSync(path.join(SERVER, "package.json"), "utf8")).version;

export const tempDir = () => fs.mkdtempSync(path.join(os.tmpdir(), "ari-server-test-"));

// createApp behind a loopback listener, as start.js serves it: the same origin (and so the same
// Host and Origin checks), token auth with SECRET unless `authMode: "none"`. `webDir` defaults to
// a folder that does not exist (the placeholder page). `log` collects what the server logs.
export async function serve({ routes = [], tools = [], db = null, webDir = path.join(tempDir(), "no-web"), authMode = "token" } = {}) {
  let onRequest = null;
  const server = http.createServer((req, res) => onRequest(req, res));
  await new Promise((resolve) => server.listen({ port: 0, host: "127.0.0.1" }, resolve));
  const { port } = server.address();
  const origin = `http://127.0.0.1:${port}`;
  const logged = [];
  const log = (...a) => logged.push(a.join(" "));
  const auth = createAuth({ authMode, secret: SECRET });
  onRequest = await createApp({ origin, slug: BRAND.slug, productName: BRAND.productName, version: VERSION, auth, db, webDir, log, routes, tools });
  const stop = () => new Promise((resolve) => {
    server.closeAllConnections();
    server.close(resolve);
  });
  return { port, origin, logged, stop };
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
