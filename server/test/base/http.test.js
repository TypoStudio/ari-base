// Host, Origin and Content-Type refusals, auth on every /api route, a feature's REST routes (a
// made-up one, `things`), the manifest, and static serving with its headers and path containment.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { after, before, describe, test } from "node:test";
import { HttpError } from "../../base/http.js";
import { BRAND, api, request, serve, tempDir, token } from "./helpers.js";

const CSP = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";
const API_ROUTES = [
  ["GET", "/api/health"],
  ["GET", "/api/things"],
  ["POST", "/api/things"],
  ["GET", "/api/things/1"],
  ["PATCH", "/api/things/1"],
  ["DELETE", "/api/things/1"],
  ["POST", "/api/mcp"],
  ["GET", "/api/nothing-here"],
];

// A feature's routes as a feature writes them (README "구조"): a schema for each body, `:id` digits
// only, null for 204, an HttpError for a refusal. Kept in a Map; the base hands `ctx` through.
function thingRoutes() {
  const things = new Map();
  let last = 0;
  const thing = { type: "object", properties: { name: { type: "string", minLength: 1, maxLength: 20 } }, required: ["name"], additionalProperties: false };
  const found = (value) => {
    if (!value) throw new HttpError(404, "not_found");
    return value;
  };
  return [
    { method: "GET", path: "/api/things", handler: (ctx) => ({ data: [...things.values()], sub: ctx.user.sub }) },
    { method: "POST", path: "/api/things", body: thing, status: 201, handler: (ctx, { body }) => {
      const t = { id: ++last, ...body };
      things.set(t.id, t);
      return { data: t };
    } },
    { method: "GET", path: "/api/things/:id", handler: (ctx, { params }) => ({ data: found(things.get(params.id)) }) },
    { method: "PATCH", path: "/api/things/:id", body: { ...thing, required: [] }, handler: (ctx, { params, body }) => ({ data: Object.assign(found(things.get(params.id)), body) }) },
    { method: "DELETE", path: "/api/things/:id", handler: (ctx, { params }) => found(things.delete(params.id)) && null },
  ];
}

describe("with a web build", () => {
  let s, port, origin;
  const root = tempDir();
  const web = path.join(root, "web");
  before(async () => {
    fs.mkdirSync(path.join(web, "assets"), { recursive: true });
    fs.writeFileSync(path.join(web, "index.html"), "<!doctype html><title>app</title>");
    fs.writeFileSync(path.join(web, "assets", "app.js"), "console.log(1)");
    fs.writeFileSync(path.join(web, ".env"), "SECRET=1");
    fs.writeFileSync(path.join(root, "outside.txt"), "outside the web root");
    fs.symlinkSync(path.join(root, "outside.txt"), path.join(web, "assets", "link.txt"));
    s = await serve({ routes: thingRoutes(), webDir: web });
    ({ port, origin } = s);
  });
  after(() => s.stop());

  test("only this server's Host gets an answer (421)", async () => {
    for (const host of ["localhost:" + port, "127.0.0.1", "evil.example", `127.0.0.1:${port}.evil.example`, "[::1]:" + port]) {
      assert.equal((await request(port, { host })).status, 421, host);
      assert.equal((await request(port, { host, path: "/api/things", headers: { Authorization: `Bearer ${token()}` } })).status, 421, host);
    }
    assert.equal((await request(port)).status, 200);
  });

  test("another Origin is refused (403), the own one and none pass, no CORS headers", async () => {
    for (const o of ["https://evil.example", "null", `http://localhost:${port}`, `http://127.0.0.1:${port + 1}`]) {
      const r = await api(port, "GET", "/api/things", undefined, { Origin: o });
      assert.equal(r.status, 403, o);
      assert.equal((await request(port, { method: "OPTIONS", path: "/api/mcp", headers: { Origin: o } })).status, 403);
    }
    const own = await api(port, "GET", "/api/things", undefined, { Origin: origin });
    assert.equal(own.status, 200);
    assert.ok(!Object.keys(own.headers).some((h) => h.startsWith("access-control-")), "no CORS headers");
  });

  test("every /api route needs a valid token", async () => {
    const now = Math.floor(Date.now() / 1000);
    const bad = {
      none: null,
      garbage: "Bearer abc",
      "another secret": `Bearer ${token({}, "y".repeat(64))}`,
      expired: `Bearer ${token({ exp: now - 1 })}`,
      "no exp": `Bearer ${token({ exp: undefined })}`,
      "not yet valid": `Bearer ${token({ nbf: now + 600 })}`,
      "no sub": `Bearer ${token({ sub: undefined })}`,
      "no aud": `Bearer ${token({ aud: undefined })}`,
      "another aud": `Bearer ${token({ aud: "other" })}`,
      "alg none": `Bearer ${unsigned({ alg: "none" })}.`,
      "alg none, signed": `Bearer ${unsigned({ alg: "none" })}.${token().split(".")[2]}`,
      "basic auth": `Basic ${Buffer.from("a:b").toString("base64")}`,
    };
    for (const [method, p] of API_ROUTES) {
      for (const [name, authorization] of Object.entries(bad)) {
        const headers = { "Content-Type": "application/json", Accept: "application/json, text/event-stream", ...(authorization && { Authorization: authorization }) };
        const r = await request(port, { method, path: p, headers, body: method === "GET" ? undefined : {} });
        assert.equal(r.status, 401, `${method} ${p} with ${name}`);
      }
    }
  });

  test("the token's audience: web for REST, mcp for /api/mcp", async () => {
    const mcpOnly = { Authorization: `Bearer ${token({ aud: "mcp" })}` };
    const webOnly = { Authorization: `Bearer ${token({ aud: "web" })}` };
    assert.equal((await api(port, "GET", "/api/things", undefined, mcpOnly)).status, 401);
    assert.equal((await api(port, "GET", "/api/things", undefined, webOnly)).status, 200);
    const ping = { jsonrpc: "2.0", id: 1, method: "ping" };
    const accept = { Accept: "application/json, text/event-stream" };
    assert.equal((await api(port, "POST", "/api/mcp", ping, { ...accept, ...webOnly })).status, 401);
    assert.equal((await api(port, "POST", "/api/mcp", ping, { ...accept, ...mcpOnly })).status, 200);
  });

  test("anything but a read must be application/json (415)", async () => {
    for (const [method, p] of API_ROUTES.filter(([m]) => m !== "GET")) {
      for (const type of [undefined, "text/plain", "application/x-www-form-urlencoded", "multipart/form-data; boundary=x"]) {
        const aud = p === "/api/mcp" ? "mcp" : "web";
        const headers = { Authorization: `Bearer ${token({ aud })}`, Accept: "application/json", ...(type && { "Content-Type": type }) };
        assert.equal((await request(port, { method, path: p, headers, body: "{}" })).status, 415, `${method} ${p} ${type}`);
      }
    }
    assert.equal((await api(port, "POST", "/api/things", { name: "x" }, { "Content-Type": "application/json; charset=utf-8" })).status, 201);
  });

  test("a feature's routes: params, body schemas, status, 204, HttpError, and the refusals", async () => {
    const created = await api(port, "POST", "/api/things", { name: "첫째" });
    assert.equal(created.status, 201);
    const { id } = created.json.data;
    assert.equal((await api(port, "GET", `/api/things/${id}`)).json.data.name, "첫째");
    const listed = (await api(port, "GET", "/api/things")).json;
    assert.ok(listed.data.some((t) => t.id === id));
    assert.equal(listed.sub, "local", "the handler gets the caller as ctx.user");
    assert.equal((await api(port, "PATCH", `/api/things/${id}`, { name: "고침" })).json.data.name, "고침");
    assert.equal((await api(port, "DELETE", `/api/things/${id}`)).status, 204);
    assert.equal((await api(port, "GET", `/api/things/${id}`)).status, 404);
    assert.equal((await api(port, "DELETE", `/api/things/${id}`)).status, 404);
    assert.equal((await api(port, "PATCH", `/api/things/${id}`, { name: "x" })).status, 404);
    for (const patch of [{ name: 1 }, { name: "" }, { name: "x".repeat(21) }, { name: null }, { other: 1 }]) {
      assert.equal((await api(port, "PATCH", "/api/things/1", patch)).status, 400, JSON.stringify(patch));
    }

    for (const body of [{}, { name: "" }, { name: 1 }, { name: "x", extra: true }, { name: "x".repeat(21) }, [], '"x"', "null"]) {
      const r = await api(port, "POST", "/api/things", body);
      assert.equal(r.status, 400, JSON.stringify(body));
      assert.equal(r.json.error, "invalid");
    }
    assert.equal((await api(port, "POST", "/api/things", "{not json")).status, 400);
    assert.equal((await api(port, "POST", "/api/things", JSON.stringify({ name: "x".repeat(2 * 1024 * 1024) }))).status, 413);
    assert.equal((await api(port, "GET", "/api/things/abc")).status, 404);
    assert.equal((await api(port, "PUT", "/api/things/1", {})).status, 405);
  });

  test("health and the agent manifest", async () => {
    const health = await api(port, "GET", "/api/health");
    assert.deepEqual(health.json, { ok: true, version: "0.2.0" });
    const manifest = await request(port, { path: `/.well-known/${BRAND.slug}-agent.json` });
    assert.equal(manifest.status, 200);
    assert.deepEqual(manifest.json, { protocolVersions: [2], mcp: true });
  });

  test("static files: index, assets, SPA fallback, and the headers", async () => {
    for (const p of ["/", "/sessions", "/sessions/42"]) {
      const r = await request(port, { path: p });
      assert.equal(r.status, 200, p);
      assert.equal(r.text, "<!doctype html><title>app</title>");
      assert.equal(r.headers["content-security-policy"], CSP);
      assert.equal(r.headers["x-content-type-options"], "nosniff");
      assert.match(r.headers["content-type"], /^text\/html/);
    }
    const js = await request(port, { path: "/assets/app.js" });
    assert.equal(js.text, "console.log(1)");
    assert.match(js.headers["content-type"], /^text\/javascript/);
    assert.equal(js.headers["content-security-policy"], CSP);
    assert.equal((await request(port, { path: "/assets/missing.js" })).status, 404);
    assert.equal((await request(port, { method: "POST", path: "/" })).status, 405);
    assert.equal((await request(port, { method: "HEAD", path: "/assets/app.js" })).text, "");
  });

  test("path traversal never leaves the web root", async () => {
    const attempts = [
      "/../outside.txt", "/assets/../../outside.txt", "/%2e%2e/outside.txt", "/%2e%2e%2foutside.txt", "/..%2foutside.txt",
      "/assets/%2e%2e%2f%2e%2e%2foutside.txt", "/%252e%252e/outside.txt", "/..%5coutside.txt", "/assets%5c..%5c..%5coutside.txt",
      "/outside.txt%00.js", "/.env", "/%2eenv", "/assets/link.txt", `/${"..%2f".repeat(8)}etc%2fpasswd`, "/C:%5cWindows%5cwin.ini",
      "/%E0%A4%A", "//outside.txt", "/./../outside.txt",
    ];
    for (const p of attempts) {
      const r = await request(port, { path: p });
      assert.ok(![/outside the web root/, /SECRET=1/, /root:/].some((re) => re.test(r.text)), `${p} leaked: ${r.status}`);
      assert.ok([200, 400, 404].includes(r.status), `${p}: ${r.status}`);
      if (r.status === 200) assert.equal(r.text, "<!doctype html><title>app</title>", `${p} served something other than the app`);
    }
    // A request target that is not a path, or no URL at all: an answer, not a hung socket.
    for (const p of ["http://evil.example/", "//[/", "//%zz/"]) assert.equal((await request(port, { path: p })).status, 400, p);
    // A name the file system refuses is just no file.
    assert.equal((await request(port, { path: "/" + "a".repeat(300) })).status, 200);
    assert.equal((await request(port, { path: "/" + "a".repeat(300) + ".js" })).status, 404);
  });
});

describe("without a web build, and with AUTH_MODE=none on loopback", () => {
  let s, port;
  before(async () => {
    s = await serve({ routes: thingRoutes(), authMode: "none" });
    ({ port } = s);
  });
  after(() => s.stop());

  test("the placeholder page says the web build is missing", async () => {
    const r = await request(port, { path: "/anything" });
    assert.equal(r.status, 200);
    assert.match(r.text, /web\/dist/);
    assert.ok(r.text.includes(`<title>${BRAND.productName}</title>`), "the title is the product's");
    assert.equal(r.headers["content-security-policy"], CSP);
  });

  test("the API needs no token, and the other checks still hold", async () => {
    assert.equal((await request(port, { path: "/api/things" })).status, 200);
    assert.equal((await request(port, { path: "/api/things", host: "localhost:" + port })).status, 421);
    assert.equal((await request(port, { path: "/api/things", headers: { Origin: "https://evil.example" } })).status, 403);
    assert.equal((await request(port, { method: "POST", path: "/api/things", body: "{}" })).status, 415);
  });
});

function unsigned(header) {
  const b64 = (v) => Buffer.from(JSON.stringify(v)).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  return `${b64(header)}.${b64({ sub: "local", iat: now, exp: now + 300 })}`;
}

