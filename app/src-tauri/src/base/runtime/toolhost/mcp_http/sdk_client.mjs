// Official MCP SDK as a stand-in for CLI protocol traffic. Rust owns the
// temporary HTTP adapter; this file never launches a CLI or the desktop app.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const require = createRequire(process.env.MCP_TEST_PACKAGE);
const { Client, StreamableHTTPClientTransport } = await import(pathToFileURL(require.resolve("@modelcontextprotocol/client")));
for (const era of ["legacy", "modern"]) {
  const client = new Client({ name: "ari-interop-test", version: "1" },
    era === "modern" ? { versionNegotiation: { mode: { pin: "2026-07-28" } } } : undefined);
  const transport = new StreamableHTTPClientTransport(new URL(process.env.MCP_TEST_URL));
  try {
    await client.connect(transport);
    const listed = await client.listTools();
    assert.equal(listed.tools.length, 1);
    assert.equal(listed.tools[0].name, "add_item");
    assert.equal(listed.tools[0].annotations.readOnlyHint, false);
    const good = await client.callTool({ name: "add_item", arguments: { title: "allowed" } });
    assert.equal(good.isError, false);
    assert.equal(good.content[0].text, "allowed");
    const refused = await client.callTool({ name: "add_item", arguments: { title: "deny" } });
    assert.equal(refused.isError, true);
    assert.equal(refused.content[0].text, "The user did not allow this call.");
    const unknown = await client.callTool({ name: "not_listed", arguments: {} });
    assert.equal(unknown.isError, true);
    if (era === "legacy") await client.ping();
  } finally {
    await client.close();
  }
}
console.log("official SDK: legacy and modern passed");
