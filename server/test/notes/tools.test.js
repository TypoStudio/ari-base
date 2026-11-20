// The sample's agent tools (notes/tools.js over notes/service.js) against the official MCP client,
// in the 2025 era the agent CLIs use and in the 2026-07-28 revision.
import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { Client, StreamableHTTPClientTransport } from "@modelcontextprotocol/client";
import { api, token } from "../base/helpers.js";
import { serveNotes } from "./helpers.js";

async function connect(origin, versionNegotiation) {
  const client = new Client({ name: "ari-test", version: "1.0.0" }, versionNegotiation && { versionNegotiation });
  const transport = new StreamableHTTPClientTransport(new URL("/api/mcp", origin), {
    requestInit: { headers: { Authorization: `Bearer ${token({ aud: "mcp" })}` } },
  });
  await client.connect(transport);
  return client;
}

describe("list_notes and add_note at /api/mcp", () => {
  let s, port, origin;
  before(async () => {
    s = await serveNotes();
    ({ port, origin } = s);
  });
  after(() => s.stop());

  for (const [era, negotiation] of [["2025 (initialize)", null], ["2026-07-28 (server/discover)", { mode: { pin: "2026-07-28" } }]]) {
    test(`a real client, ${era}: list, call, validation, unknown tool`, async () => {
      const client = await connect(origin, negotiation);
      try {
        const { tools } = await client.listTools();
        assert.deepEqual(tools.map((t) => t.name), ["list_notes", "add_note"]);
        assert.equal(tools.find((t) => t.name === "add_note").annotations.readOnlyHint, false);
        assert.equal(tools.find((t) => t.name === "list_notes").annotations.readOnlyHint, true);

        const title = `from the agent, ${era}`;
        const added = await client.callTool({ name: "add_note", arguments: { title, body: "본문", tags: ["agent"] } });
        assert.equal(added.isError, undefined);
        assert.equal(added.structuredContent.note.title, title);
        assert.deepEqual(added.structuredContent.note.tags, ["agent"]);
        assert.equal(added.structuredContent.note.summary, null);
        // The page sees what the agent wrote (F5): the same service behind REST.
        assert.ok((await api(port, "GET", "/api/notes")).json.data.some((n) => n.title === title));

        const listed = await client.callTool({ name: "list_notes", arguments: { limit: 1 } });
        assert.equal(JSON.parse(listed.content[0].text).notes.length, 1);
        assert.deepEqual(Object.keys(JSON.parse(listed.content[0].text).notes[0]),
          ["id", "title", "body", "summary", "tags", "createdAt", "updatedAt"]);

        for (const [args, expected] of [
          [{}, /arguments\.title is required/],
          [{ title: 42 }, /arguments\.title must be a string/],
          [{ title: "" }, /at least 1 characters/],
          [{ title: "x", path: "/etc/passwd" }, /arguments\.path is not a known field/],
          [{ title: "x", tags: "a" }, /arguments\.tags must be a array/],
          [{ title: "x", tags: [1] }, /arguments\.tags\[0\] must be a string/],
        ]) {
          const r = await client.callTool({ name: "add_note", arguments: args });
          assert.equal(r.isError, true, JSON.stringify(args));
          assert.match(r.content[0].text, expected);
        }
        const r = await client.callTool({ name: "list_notes", arguments: { limit: 1000 } });
        assert.equal(r.isError, true);

        await assert.rejects(client.callTool({ name: "rm_rf", arguments: {} }), /Unknown tool: rm_rf/);
      } finally {
        await client.close();
      }
    });
  }
});
