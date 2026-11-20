// /api/mcp against the official MCP client (@modelcontextprotocol/client), in the 2025 era the
// agent CLIs use and in the 2026-07-28 revision, plus the transport refusals by hand. The tools are
// a made-up feature's (`things`), with a REST route over the same data.
import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { Client, StreamableHTTPClientTransport } from "@modelcontextprotocol/client";
import { createMcp } from "../../base/mcp.js";
import { api, request, serve, token } from "./helpers.js";

const ACCEPT = "application/json, text/event-stream";

// A feature's tools as a feature writes them (README "구조"), over `ctx.db`, which the base hands
// through to tools and routes alike.
const fields = { title: { type: "string", minLength: 1, maxLength: 200 }, tags: { type: "array", maxItems: 20, items: { type: "string", minLength: 1, maxLength: 40 } } };
const TOOLS = [
  {
    name: "list_things",
    description: "List the things, newest first.",
    inputSchema: { type: "object", properties: { limit: { type: "integer", minimum: 1, maximum: 100 } }, additionalProperties: false },
    handler: (ctx, { limit = 50 }) => ({ things: ctx.db.things.slice(-limit).reverse() }),
  },
  {
    name: "add_thing",
    description: "Add a thing.",
    inputSchema: { type: "object", properties: fields, required: ["title"], additionalProperties: false },
    write: true,
    handler: (ctx, args) => {
      const thing = { id: ctx.db.things.length + 1, tags: [], ...args };
      ctx.db.things.push(thing);
      return { thing };
    },
  },
];
const ROUTES = [{ method: "GET", path: "/api/things", handler: (ctx) => ({ data: ctx.db.things }) }];

async function connect(origin, versionNegotiation) {
  const client = new Client({ name: "ari-test", version: "1.0.0" }, versionNegotiation && { versionNegotiation });
  const transport = new StreamableHTTPClientTransport(new URL("/api/mcp", origin), {
    requestInit: { headers: { Authorization: `Bearer ${token({ aud: "mcp" })}` } },
  });
  await client.connect(transport);
  return client;
}

describe("/api/mcp", () => {
  let s, port, origin;
  before(async () => {
    s = await serve({ routes: ROUTES, tools: TOOLS, db: { things: [] } });
    ({ port, origin } = s);
  });
  after(() => s.stop());

  for (const [era, negotiation] of [["2025 (initialize)", null], ["2026-07-28 (server/discover)", { mode: { pin: "2026-07-28" } }]]) {
    test(`a real client, ${era}: list, call, validation, unknown tool`, async () => {
      const client = await connect(origin, negotiation);
      try {
        const { tools } = await client.listTools();
        assert.deepEqual(tools.map((t) => t.name), ["list_things", "add_thing"]);
        assert.equal(tools.find((t) => t.name === "add_thing").annotations.readOnlyHint, false);
        assert.equal(tools.find((t) => t.name === "list_things").annotations.readOnlyHint, true);

        const title = `from the agent, ${era}`;
        const added = await client.callTool({ name: "add_thing", arguments: { title, tags: ["agent"] } });
        assert.equal(added.isError, undefined);
        assert.equal(added.structuredContent.thing.title, title);
        assert.deepEqual(added.structuredContent.thing.tags, ["agent"]);
        // The page sees what the agent wrote: the same ctx.db behind REST.
        assert.ok((await api(port, "GET", "/api/things")).json.data.some((t) => t.title === title));

        const listed = await client.callTool({ name: "list_things", arguments: { limit: 1 } });
        assert.equal(JSON.parse(listed.content[0].text).things.length, 1);
        assert.deepEqual(Object.keys(JSON.parse(listed.content[0].text).things[0]), ["id", "tags", "title"]);

        for (const [args, expected] of [
          [{}, /arguments\.title is required/],
          [{ title: 42 }, /arguments\.title must be a string/],
          [{ title: "" }, /at least 1 characters/],
          [{ title: "x", path: "/etc/passwd" }, /arguments\.path is not a known field/],
          [{ title: "x", tags: "a" }, /arguments\.tags must be a array/],
          [{ title: "x", tags: [1] }, /arguments\.tags\[0\] must be a string/],
        ]) {
          const r = await client.callTool({ name: "add_thing", arguments: args });
          assert.equal(r.isError, true, JSON.stringify(args));
          assert.match(r.content[0].text, expected);
        }
        const r = await client.callTool({ name: "list_things", arguments: { limit: 1000 } });
        assert.equal(r.isError, true);

        await assert.rejects(client.callTool({ name: "rm_rf", arguments: {} }), /Unknown tool: rm_rf/);
      } finally {
        await client.close();
      }
    });
  }

  const post = (body, headers = {}) =>
    request(port, { method: "POST", path: "/api/mcp", body, headers: { Authorization: `Bearer ${token({ aud: "mcp" })}`, "Content-Type": "application/json", Accept: ACCEPT, ...headers } });

  test("the transport's refusals", async () => {
    for (const method of ["GET", "DELETE", "PUT"]) {
      const r = await request(port, { method, path: "/api/mcp", headers: { Authorization: `Bearer ${token({ aud: "mcp" })}`, Accept: ACCEPT, "Content-Type": "application/json" }, body: method === "GET" ? undefined : "{}" });
      assert.equal(r.status, 405, method);
      assert.equal(r.headers.allow, "POST");
    }
    assert.equal((await post({ jsonrpc: "2.0", id: 1, method: "ping" }, { Accept: "text/html" })).status, 406);
    assert.equal((await post({ jsonrpc: "2.0", id: 1, method: "ping" }, { Origin: "https://evil.example" })).status, 403);
    assert.equal((await post({ jsonrpc: "2.0", id: 1, method: "ping" }, { "Content-Type": "text/plain" })).status, 415);
    // A notification is accepted with nothing to say.
    const notified = await post({ jsonrpc: "2.0", method: "notifications/initialized" });
    assert.equal(notified.status, 202);
    assert.equal(notified.text, "");
    // Batches, responses and non-JSON-RPC bodies.
    assert.equal((await post([{ jsonrpc: "2.0", id: 1, method: "ping" }])).status, 400);
    assert.equal((await post({ jsonrpc: "2.0", id: 1, result: {} })).status, 400);
    assert.equal((await post({ id: 1, method: "ping" })).status, 400);
    assert.equal((await post("{")).status, 400);
    // A 2025 request with an unknown version header.
    assert.equal((await post({ jsonrpc: "2.0", id: 1, method: "tools/list" }, { "MCP-Protocol-Version": "1999-01-01" })).status, 400);
    // Unknown method, 2025 era: a JSON-RPC error.
    assert.equal((await post({ jsonrpc: "2.0", id: 1, method: "resources/list" })).json.error.code, -32601);
  });

  test("a request whose id cannot be read is answered with id null; unparseable JSON with -32700", async () => {
    for (const body of [{ jsonrpc: "2.0", id: null, method: "ping" }, { jsonrpc: "2.0", id: 1.5, method: "ping" }, { id: 1, method: "ping" }, [{ jsonrpc: "2.0", id: 1, method: "ping" }]]) {
      const r = await post(body);
      assert.equal(r.status, 400);
      assert.deepEqual([r.json?.jsonrpc, r.json?.id, r.json?.error?.code], ["2.0", null, -32600], `${JSON.stringify(body)} -> ${r.text}`);
    }
    const r = await post("{");
    assert.equal(r.status, 400);
    assert.deepEqual([r.json?.jsonrpc, r.json?.id, r.json?.error?.code], ["2.0", null, -32700], r.text);
  });

  test("2026-07-28: version and header checks", async () => {
    const meta = (v) => ({ _meta: { "io.modelcontextprotocol/protocolVersion": v } });
    const call = { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "list_things", arguments: {}, ...meta("2026-07-28") } };
    const good = { "MCP-Protocol-Version": "2026-07-28", "Mcp-Method": "tools/call", "Mcp-Name": "list_things" };
    const ok = await post(call, good);
    assert.equal(ok.status, 200);
    assert.equal(ok.json.result.resultType, "complete");

    // The proxy in the app forwards neither Mcp-Method nor Mcp-Name yet (README "앱 쪽에서 바꿀 것").
    for (const drop of ["MCP-Protocol-Version", "Mcp-Method", "Mcp-Name"]) {
      const headers = { ...good };
      delete headers[drop];
      const r = await post(call, headers);
      assert.equal(r.status, 400, drop);
      assert.equal(r.json.error.code, -32020, drop);
    }
    assert.equal((await post(call, { ...good, "Mcp-Name": "add_thing" })).json.error.code, -32020);

    const future = await post({ ...call, params: { ...call.params, ...meta("2099-01-01") } }, { ...good, "MCP-Protocol-Version": "2099-01-01" });
    assert.equal(future.status, 400);
    assert.equal(future.json.error.code, -32022);
    assert.ok(future.json.error.data.supported.includes("2026-07-28"));

    const unknown = await post({ jsonrpc: "2.0", id: 2, method: "resources/list", params: meta("2026-07-28") }, { ...good, "Mcp-Method": "resources/list" });
    assert.equal(unknown.status, 404);
    assert.equal(unknown.json.error.code, -32601);
  });
});

describe("the tool registry in-process", () => {
  const ctx = { user: { sub: "a" } };
  const call = (mcp, name, args = {}, as = ctx) => mcp({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }, {}, as);
  const quiet = () => {};
  const empty = { type: "object", properties: {}, additionalProperties: false };

  test("calls are limited per caller and minute", async () => {
    // The limit counts calendar minutes: a run that crosses one is not a run of one minute, so it is
    // done again rather than read.
    for (;;) {
      const minute = Math.floor(Date.now() / 60000);
      const mcp = createMcp([{ name: "t", description: "", inputSchema: empty, handler: () => ({}) }], { name: "x", version: "0" }, quiet, { callsPerMinute: 2 });
      const a = [await call(mcp, "t"), await call(mcp, "t"), await call(mcp, "t")];
      const other = await call(mcp, "t", {}, { user: { sub: "b" } });
      if (Math.floor(Date.now() / 60000) !== minute) continue;
      assert.equal(a[0].json.result.isError, undefined);
      assert.equal(a[1].json.result.isError, undefined);
      assert.match(a[2].json.result.content[0].text, /Too many tool calls/);
      assert.equal(other.json.result.isError, undefined, "another caller has its own count");
      break;
    }
  });

  test("a tool that throws or answers too much is a tool error, not a crash", async () => {
    const logged = [];
    const mcp = createMcp([
      { name: "boom", description: "", inputSchema: empty, handler: () => { throw new Error("secret detail"); } },
      { name: "big", description: "", inputSchema: empty, handler: () => ({ text: "x".repeat(300 * 1024) }) },
    ], { name: "x", version: "0" }, (...a) => logged.push(a.join(" ")));
    const boom = (await call(mcp, "boom")).json.result;
    assert.equal(boom.isError, true);
    assert.doesNotMatch(boom.content[0].text, /secret detail/);
    assert.ok(logged.some((l) => /boom by a: error/.test(l)), "every call is logged");
    assert.match((await call(mcp, "big")).json.result.content[0].text, /more than/);
  });

  test("a registry with a bad schema or a duplicate name does not load", () => {
    const t = (over) => ({ name: "t", description: "", inputSchema: empty, handler: () => null, ...over });
    assert.throws(() => createMcp([t({ inputSchema: { type: "object", properties: {} } })], {}, quiet), /additionalProperties/);
    assert.throws(() => createMcp([t({ inputSchema: { type: "object", additionalProperties: false, pattern: "x" } })], {}, quiet), /unsupported/);
    assert.throws(() => createMcp([t({ inputSchema: { type: "object", additionalProperties: false, properties: { a: { type: "nil" } } } })], {}, quiet), /unknown type nil/);
    assert.throws(() => createMcp([t(), t()], {}, quiet), /taken/);
    assert.throws(() => createMcp([t({ name: "Bad Name" })], {}, quiet), /invalid/);
  });
});
