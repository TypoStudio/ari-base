// The HTTP side: the checks every request passes, the API (health, manifest, REST routes from
// routes/*, MCP from tools/*), and the web build with SPA fallback. Rules: security review §4.5.
import fs from "node:fs";
import path from "node:path";
import { pipeline } from "node:stream";
import { createMcp } from "./mcp.js";
import { validate, checkSchema } from "./schema.js";

export class HttpError extends Error {
  constructor(status, code, message = code) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

const MAX_BODY_BYTES = 1024 * 1024;
// Inline styles but not inline scripts: Astryx adds <style> elements at run time (theme layers,
// overlay motion, scroll anchoring, code colours), and a style cannot run code or reach anywhere
// the rest of the policy does not allow. Scripts stay 'self' (security review §4.5).
const CSP = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";
const TYPES = {
  ".html": "text/html; charset=utf-8", ".js": "text/javascript; charset=utf-8", ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8", ".json": "application/json", ".map": "application/json", ".svg": "image/svg+xml",
  ".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".gif": "image/gif", ".webp": "image/webp",
  ".ico": "image/x-icon", ".woff": "font/woff", ".woff2": "font/woff2", ".ttf": "font/ttf", ".txt": "text/plain; charset=utf-8",
  ".wasm": "application/wasm",
};
// The page served when there is no web build. Its title is the product's, from brand.json (design §8).
const placeholder = (productName) => `<!doctype html><html lang="ko"><meta charset="utf-8"><title>${
  String(productName).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`)
}</title>
<h1>웹 화면이 아직 없습니다</h1><p>서버는 동작합니다. 웹 빌드(<code>web/dist</code>)가 없어 이 안내만 보입니다.</p>
<p>The server is running. There is no web build (<code>web/dist</code>) to serve yet.</p></html>\n`;

// Each file in `dir` default-exports an array; their concatenation, in file name order.
async function loadAll(dir) {
  const files = fs.readdirSync(path.join(import.meta.dirname, dir)).filter((f) => f.endsWith(".js")).sort();
  const modules = await Promise.all(files.map((f) => import(`./${dir}/${f}`)));
  return modules.flatMap((m) => m.default);
}

const SECURITY = { "Content-Security-Policy": CSP, "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer" };

function send(res, status, body = null, headers = {}) {
  res.writeHead(status, { ...SECURITY, ...headers });
  res.end(body);
}
const sendJson = (res, status, value, headers = {}) =>
  send(res, status, JSON.stringify(value), { "Content-Type": "application/json", "Cache-Control": "no-store", ...headers });

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on("data", (chunk) => {
      size += chunk.length;
      if (size > MAX_BODY_BYTES) {
        req.removeAllListeners("data").resume();
        reject(new HttpError(413, "too_large"));
      } else chunks.push(chunk);
    });
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

// A file's stat, or null for anything that is not one (missing, a name too long, …).
function statFile(file) {
  try {
    const stat = fs.statSync(file, { throwIfNoEntry: false });
    return stat?.isFile() ? stat : null;
  } catch {
    return null;
  }
}

const mediaType = (value = "") => value.split(";")[0].trim().toLowerCase();

export async function createApp({ origin, slug, productName, version, auth, db, webDir, log }) {
  const routes = (await loadAll("routes")).map((r) => {
    if (r.body) checkSchema(r.body, `${r.method} ${r.path}`);
    return { ...r, pattern: new RegExp(`^${r.path.replace(/:(\w+)/g, "(?<$1>\\d+)")}$`) };
  });
  const mcp = createMcp(await loadAll("tools"), { name: slug, version }, log);
  const host = new URL(origin).host;
  const manifestPath = `/.well-known/${slug}-agent.json`;
  const webRoot = fs.existsSync(webDir) ? fs.realpathSync(webDir) : null;
  if (!webRoot) log("WARN", `[http] no web build at ${webDir}; serving the placeholder page`);

  async function api(req, res, pathname) {
    const audience = pathname === "/api/mcp" ? "mcp" : "web";
    const claims = auth.authenticate(req, audience);
    if (!claims) return sendJson(res, 401, { error: "unauthorized" }, { "WWW-Authenticate": "Bearer" });
    const ctx = { db, user: { sub: claims.sub } };

    // Anything that is not a read carries JSON, which a cross-site form cannot send.
    let body;
    if (req.method !== "GET" && req.method !== "HEAD") {
      if (mediaType(req.headers["content-type"]) !== "application/json") return sendJson(res, 415, { error: "content_type", message: "Content-Type must be application/json" });
      const text = await readBody(req);
      try {
        body = text ? JSON.parse(text) : undefined;
      } catch {
        // At /api/mcp the refusal is the JSON-RPC parse error, so an MCP client can read it.
        if (pathname === "/api/mcp") return sendJson(res, 400, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } });
        return sendJson(res, 400, { error: "bad_json" });
      }
    }

    if (pathname === "/api/health") {
      if (req.method !== "GET") return sendJson(res, 405, { error: "method" }, { Allow: "GET" });
      return sendJson(res, 200, { ok: true, version });
    }

    if (pathname === "/api/mcp") {
      // Stateless, no server-to-client stream: GET and DELETE have nothing to open or end.
      if (req.method !== "POST") return sendJson(res, 405, { error: "method" }, { Allow: "POST" });
      const accept = req.headers.accept || "";
      if (!accept.includes("application/json") && !accept.includes("*/*")) return sendJson(res, 406, { error: "accept", message: "Accept must include application/json" });
      const out = await mcp(body, req.headers, ctx);
      return out.json ? sendJson(res, out.status, out.json) : send(res, out.status);
    }

    const allowed = [];
    for (const route of routes) {
      const match = route.pattern.exec(pathname);
      if (!match) continue;
      if (route.method !== req.method) {
        allowed.push(route.method);
        continue;
      }
      if (route.body) {
        const invalid = validate(route.body, body, "body");
        if (invalid) return sendJson(res, 400, { error: "invalid", message: invalid });
      }
      const params = Object.fromEntries(Object.entries(match.groups || {}).map(([k, v]) => [k, Number(v)]));
      const value = await route.handler(ctx, { params, body });
      return value === null ? send(res, 204) : sendJson(res, route.status || 200, value);
    }
    if (allowed.length) return sendJson(res, 405, { error: "method" }, { Allow: allowed.join(", ") });
    return sendJson(res, 404, { error: "not_found" });
  }

  function serveWeb(req, res, pathname) {
    if (req.method !== "GET" && req.method !== "HEAD") return send(res, 405, null, { Allow: "GET, HEAD" });
    if (!webRoot) return send(res, 200, placeholder(productName), { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-cache" });
    let decoded;
    try {
      decoded = decodeURIComponent(pathname);
    } catch {
      return send(res, 400);
    }
    // Decoded and judged segment by segment before the file system sees it: no `..`, no dot files,
    // no backslashes or NULs (a Windows separator, a C string end).
    const segments = decoded.split("/").slice(1);
    if (segments.some((s) => s.startsWith(".") || s.includes("\\") || s.includes("\0") || s.includes(":"))) return send(res, 404);
    let file = path.join(webRoot, ...segments);
    let stat = statFile(file);
    if (!stat) {
      // SPA fallback: a path that names no file is a page; one with an extension was a missing asset.
      if (path.extname(decoded)) return send(res, 404);
      file = path.join(webRoot, "index.html");
      stat = statFile(file);
      if (!stat) return send(res, 404);
    }
    // And kept inside the web root after symlinks are followed.
    const real = fs.realpathSync(file);
    if (!real.startsWith(webRoot + path.sep)) return send(res, 404);
    const ext = path.extname(real).toLowerCase();
    const headers = {
      "Content-Type": TYPES[ext] || "application/octet-stream",
      "Content-Length": stat.size,
      "Cache-Control": ext === ".html" ? "no-cache" : "public, max-age=3600",
    };
    if (req.method === "HEAD") return send(res, 200, null, headers);
    res.writeHead(200, { ...SECURITY, ...headers });
    pipeline(fs.createReadStream(real), res, () => {});
  }

  return async function onRequest(req, res) {
    // DNS rebinding: only this server's own host name gets an answer.
    if (req.headers.host !== host) return send(res, 421);
    // No CORS: a page from anywhere else is turned away, and requests without Origin (CLI MCP
    // clients, same-origin navigation) pass.
    if (req.headers.origin !== undefined && req.headers.origin !== origin) return sendJson(res, 403, { error: "origin" });
    const url = req.url.startsWith("/") ? URL.parse(req.url, origin) : null;
    if (!url) return send(res, 400);
    const { pathname } = url;
    try {
      if (pathname === manifestPath) {
        if (req.method !== "GET") return sendJson(res, 405, { error: "method" }, { Allow: "GET" });
        // The relay protocol is still version 1 until step P3 moves Rust and TS to 2 together.
        return sendJson(res, 200, { protocolVersions: [2], mcp: true });
      }
      if (pathname === "/api" || pathname.startsWith("/api/")) return await api(req, res, pathname);
      serveWeb(req, res, pathname);
    } catch (e) {
      if (e instanceof HttpError) return sendJson(res, e.status, { error: e.code });
      log("ERROR", `[http] ${req.method} ${pathname}:`, e);
      if (!res.headersSent) sendJson(res, 500, { error: "internal" });
      else res.destroy();
    }
  };
}
