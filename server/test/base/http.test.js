// Host, Origin and Content-Type refusals, auth on every /api route, notes CRUD, the manifest, and
// static serving with its headers and path containment.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { after, before, describe, test } from "node:test";
import { api, request, startServer, tempDir, token } from "./helpers.js";

const CSP = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";
const API_ROUTES = [
  ["GET", "/api/health"],
  ["GET", "/api/notes"],
  ["POST", "/api/notes"],
  ["GET", "/api/notes/1"],
  ["PATCH", "/api/notes/1"],
  ["DELETE", "/api/notes/1"],
  ["POST", "/api/mcp"],
  ["GET", "/api/nothing-here"],
];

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
    s = startServer({ dataDir: path.join(root, "data"), env: { STANDALONE_WEB_DIR: web } });
    ({ port, origin } = await s.settled);
  });
  after(() => s.stop());

  test("only this server's Host gets an answer (421)", async () => {
    for (const host of ["localhost:" + port, "127.0.0.1", "evil.example", `127.0.0.1:${port}.evil.example`, "[::1]:" + port]) {
      assert.equal((await request(port, { host })).status, 421, host);
      assert.equal((await request(port, { host, path: "/api/notes", headers: { Authorization: `Bearer ${token()}` } })).status, 421, host);
    }
    assert.equal((await request(port)).status, 200);
  });

  test("another Origin is refused (403), the own one and none pass, no CORS headers", async () => {
    for (const o of ["https://evil.example", "null", `http://localhost:${port}`, `http://127.0.0.1:${port + 1}`]) {
      const r = await api(port, "GET", "/api/notes", undefined, { Origin: o });
      assert.equal(r.status, 403, o);
      assert.equal((await request(port, { method: "OPTIONS", path: "/api/mcp", headers: { Origin: o } })).status, 403);
    }
    const own = await api(port, "GET", "/api/notes", undefined, { Origin: origin });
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
    assert.equal((await api(port, "GET", "/api/notes", undefined, mcpOnly)).status, 401);
    assert.equal((await api(port, "GET", "/api/notes", undefined, webOnly)).status, 200);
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
    assert.equal((await api(port, "POST", "/api/notes", { title: "x" }, { "Content-Type": "application/json; charset=utf-8" })).status, 201);
  });

  test("notes: create, read, list, update, delete, and their refusals", async () => {
    const created = await api(port, "POST", "/api/notes", { title: "첫 메모", body: "본문" });
    assert.equal(created.status, 201);
    const { id } = created.json.data;
    assert.equal((await api(port, "GET", `/api/notes/${id}`)).json.data.title, "첫 메모");
    assert.ok((await api(port, "GET", "/api/notes")).json.data.some((n) => n.id === id));
    const patched = await api(port, "PATCH", `/api/notes/${id}`, { body: "고침" });
    assert.equal(patched.json.data.body, "고침");
    assert.equal(patched.json.data.title, "첫 메모");
    assert.equal((await api(port, "DELETE", `/api/notes/${id}`)).status, 204);
    assert.equal((await api(port, "GET", `/api/notes/${id}`)).status, 404);
    assert.equal((await api(port, "DELETE", `/api/notes/${id}`)).status, 404);
    assert.equal((await api(port, "PATCH", `/api/notes/${id}`, { body: "x" })).status, 404);

    // Summary and tags: absent means null and [], a patch sets only what it names, null clears.
    const bare = (await api(port, "POST", "/api/notes", { title: "요약 없음" })).json.data;
    assert.equal(bare.summary, null);
    assert.deepEqual(bare.tags, []);
    const full = await api(port, "POST", "/api/notes", { title: "요약", summary: "짧게", tags: ["a", "나"] });
    assert.equal(full.status, 201);
    assert.equal(full.json.data.summary, "짧게");
    assert.deepEqual(full.json.data.tags, ["a", "나"]);
    const nid = full.json.data.id;
    const retagged = (await api(port, "PATCH", `/api/notes/${nid}`, { tags: ["b"] })).json.data;
    assert.deepEqual([retagged.summary, retagged.tags, retagged.title], ["짧게", ["b"], "요약"]);
    assert.equal((await api(port, "PATCH", `/api/notes/${nid}`, { summary: null })).json.data.summary, null);
    assert.equal((await api(port, "PATCH", `/api/notes/${nid}`, { summary: "다시" })).json.data.summary, "다시");
    const read = (await api(port, "GET", `/api/notes/${nid}`)).json.data;
    assert.deepEqual([read.summary, read.tags], ["다시", ["b"]]);
    assert.deepEqual((await api(port, "GET", "/api/notes")).json.data.find((n) => n.id === nid).tags, ["b"]);
    for (const patch of [{ summary: 1 }, { summary: "x".repeat(2001) }, { tags: "a" }, { tags: [""] }, { tags: [1] },
      { tags: Array(21).fill("t") }, { tags: ["x".repeat(41)] }, { tags: null }, { title: null }]) {
      assert.equal((await api(port, "PATCH", `/api/notes/${nid}`, patch)).status, 400, JSON.stringify(patch));
    }

    for (const body of [{}, { title: "" }, { title: 1 }, { title: "x", extra: true }, { title: "x".repeat(201) }, [], '"x"', "null"]) {
      const r = await api(port, "POST", "/api/notes", body);
      assert.equal(r.status, 400, JSON.stringify(body));
      assert.equal(r.json.error, "invalid");
    }
    assert.equal((await api(port, "POST", "/api/notes", "{not json")).status, 400);
    assert.equal((await api(port, "POST", "/api/notes", JSON.stringify({ title: "x".repeat(2 * 1024 * 1024) }))).status, 413);
    assert.equal((await api(port, "GET", "/api/notes/abc")).status, 404);
    assert.equal((await api(port, "PUT", "/api/notes/1", {})).status, 405);
  });

  test("health and the agent manifest", async () => {
    const health = await api(port, "GET", "/api/health");
    assert.deepEqual(health.json, { ok: true, version: "0.2.0" });
    const { slug } = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "..", "brand.json"), "utf8"));
    const manifest = await request(port, { path: `/.well-known/${slug}-agent.json` });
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
    s = startServer({ env: { AUTH_MODE: "none", STANDALONE_JWT_SECRET: "" } });
    ({ port } = await s.settled);
  });
  after(() => s.stop());

  test("the placeholder page says the web build is missing", async () => {
    const r = await request(port, { path: "/anything" });
    assert.equal(r.status, 200);
    assert.match(r.text, /web\/dist/);
    const { productName } = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "..", "..", "..", "brand.json"), "utf8"));
    assert.ok(r.text.includes(`<title>${productName}</title>`), "the title is the product's");
    assert.equal(r.headers["content-security-policy"], CSP);
  });

  test("the API needs no token, and the other checks still hold", async () => {
    assert.equal((await request(port, { path: "/api/notes" })).status, 200);
    assert.equal((await request(port, { path: "/api/notes", host: "localhost:" + port })).status, 421);
    assert.equal((await request(port, { path: "/api/notes", headers: { Origin: "https://evil.example" } })).status, 403);
    assert.equal((await request(port, { method: "POST", path: "/api/notes", body: "{}" })).status, 415);
  });
});

function unsigned(header) {
  const b64 = (v) => Buffer.from(JSON.stringify(v)).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  return `${b64(header)}.${b64({ sub: "local", iat: now, exp: now + 300 })}`;
}

