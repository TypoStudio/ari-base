// The sample's REST routes (notes/routes.js over notes/service.js), behind the base's checks.
import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { api, request, token } from "../base/helpers.js";
import { serveNotes } from "./helpers.js";

const NOTE_ROUTES = [
  ["GET", "/api/notes"],
  ["POST", "/api/notes"],
  ["GET", "/api/notes/1"],
  ["PATCH", "/api/notes/1"],
  ["DELETE", "/api/notes/1"],
];

describe("/api/notes", () => {
  let s, port;
  before(async () => {
    s = await serveNotes();
    ({ port } = s);
  });
  after(() => s.stop());

  test("every route needs a web token, and a write must be JSON", async () => {
    for (const [method, p] of NOTE_ROUTES) {
      const body = method === "GET" ? undefined : {};
      assert.equal((await request(port, { method, path: p, headers: { "Content-Type": "application/json" }, body })).status, 401, `${method} ${p}`);
      assert.equal((await api(port, method, p, body, { Authorization: `Bearer ${token({ aud: "mcp" })}` })).status, 401, `${method} ${p} mcp`);
    }
    assert.equal((await api(port, "GET", "/api/notes")).status, 200);
    assert.equal((await request(port, { method: "POST", path: "/api/notes", headers: { Authorization: `Bearer ${token()}` }, body: "{}" })).status, 415);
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
});
