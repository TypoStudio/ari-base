// /api/mcp: an MCP server over Streamable HTTP — stateless, tools only, one JSON response per request
// (no SSE, no sessions). It speaks the current revision, 2026-07-28 (no handshake: `server/discover`
// and the version in every request's `_meta`), and the 2025 revisions the agent CLIs use today
// (`initialize`, then requests). https://modelcontextprotocol.io/specification
//
// HTTP-level rules (method, Origin, Content-Type, Accept, auth) are http.js's; this takes one parsed
// message and answers { status, json? }.
import { checkSchema, validate } from "./schema.js";

const MODERN = ["2026-07-28"];
const LEGACY = ["2025-11-25", "2025-06-18", "2025-03-26"];
const VERSION_KEY = "io.modelcontextprotocol/protocolVersion";
const SERVER_INFO_KEY = "io.modelcontextprotocol/serverInfo";
const HEADER_MISMATCH = -32020;
const UNSUPPORTED_VERSION = -32022;
const MAX_RESULT_BYTES = 256 * 1024;

class RpcError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

// `id` is null when the request's own could not be read (JSON-RPC 2.0 §5).
const reply = (status, id, error) => ({ status, json: { jsonrpc: "2.0", id, error } });
const isObject = (v) => typeof v === "object" && v !== null && !Array.isArray(v);

export function createMcp(tools, serverInfo, log, { callsPerMinute = 120 } = {}) {
  const byName = new Map();
  for (const tool of tools) {
    if (!/^[a-z][a-z0-9_]{0,63}$/.test(tool.name) || byName.has(tool.name)) throw new Error(`tool name ${tool.name} is invalid or taken`);
    checkSchema(tool.inputSchema, tool.name);
    byName.set(tool.name, tool);
  }
  const listed = tools.map(({ name, description, inputSchema, write }) => ({ name, description, inputSchema, annotations: { readOnlyHint: !write } }));
  const capabilities = { tools: {} };

  // Calls per caller in the current minute.
  const calls = new Map();
  const overLimit = (sub) => {
    const minute = Math.floor(Date.now() / 60000);
    const entry = calls.get(sub);
    if (entry?.minute !== minute) return calls.set(sub, { minute, count: 1 }) && false;
    return ++entry.count > callsPerMinute;
  };

  async function run(tool, ctx, args) {
    const fail = (text) => ({ content: [{ type: "text", text }], isError: true });
    if (overLimit(ctx.user.sub)) return fail(`Too many tool calls: at most ${callsPerMinute} a minute.`);
    // Returned to the model as a tool error so it can call again with better arguments (design §5.3).
    const invalid = validate(tool.inputSchema, args);
    if (invalid) return fail(`Invalid arguments: ${invalid}. Call ${tool.name} again with arguments that match its inputSchema.`);
    let value;
    try {
      value = await tool.handler(ctx, args);
    } catch (e) {
      log("ERROR", `[mcp] ${tool.name} threw:`, e);
      return fail(`${tool.name} failed.`);
    }
    const text = JSON.stringify(value ?? null);
    if (Buffer.byteLength(text) > MAX_RESULT_BYTES) return fail(`${tool.name} returned more than ${MAX_RESULT_BYTES} bytes.`);
    return { content: [{ type: "text", text }], ...(isObject(value) && { structuredContent: value }) };
  }

  async function callTool(ctx, params) {
    const tool = byName.get(params?.name);
    if (!tool) throw new RpcError(-32602, `Unknown tool: ${params?.name}`);
    const started = performance.now();
    const result = await run(tool, ctx, params.arguments ?? {});
    log("INFO", `[mcp] ${tool.name} by ${ctx.user.sub}: ${result.isError ? "error" : "ok"} in ${Math.round(performance.now() - started)} ms`);
    return result;
  }

  return async function handle(message, headers, ctx) {
    if (!isObject(message) || message.jsonrpc !== "2.0") return reply(400, null, { code: -32600, message: "Expected one JSON-RPC 2.0 message" });
    const { id, method, params } = message;
    if (typeof method !== "string") return reply(400, null, { code: -32600, message: "Expected a request or a notification" });
    // A notification (`notifications/initialized`, `notifications/cancelled`): nothing to do here.
    if (id === undefined) return { status: 202 };
    if (typeof id !== "string" && !Number.isSafeInteger(id)) return reply(400, null, { code: -32600, message: "Invalid id" });
    if (params !== undefined && !isObject(params)) return reply(200, id, { code: -32602, message: "params must be an object" });

    const header = headers["mcp-protocol-version"];
    const asked = params?._meta?.[VERSION_KEY];
    const modern = asked !== undefined || method === "server/discover";
    if (modern) {
      const mismatch = (what) => reply(400, id, { code: HEADER_MISMATCH, message: `Header mismatch: ${what}` });
      if (header === undefined || (asked !== undefined && asked !== header)) return mismatch("MCP-Protocol-Version must match the request's protocol version");
      if (headers["mcp-method"] !== method) return mismatch(`Mcp-Method must be ${method}`);
      if (method === "tools/call" && headers["mcp-name"] !== params?.name) return mismatch(`Mcp-Name must be ${params?.name}`);
      if (method !== "server/discover" && !MODERN.includes(header)) {
        return reply(400, id, { code: UNSUPPORTED_VERSION, message: "Unsupported protocol version", data: { supported: [...MODERN, ...LEGACY], requested: header } });
      }
    } else if (header !== undefined && !LEGACY.includes(header)) {
      // The 2025 transport: a request without the header is 2025-03-26; an unknown one is a 400.
      return reply(400, id, { code: -32600, message: `Unsupported MCP-Protocol-Version: ${header}` });
    }

    const done = (result) => ({
      status: 200,
      json: { jsonrpc: "2.0", id, result: modern ? { ...result, _meta: { [SERVER_INFO_KEY]: serverInfo } } : result },
    });
    const complete = modern ? { resultType: "complete" } : {};
    // 2026-07-28 results that may be cached say for how long and for whom: not at all here, so a
    // newer package's tools show at once.
    const uncached = modern ? { ttlMs: 0, cacheScope: "private" } : {};
    try {
      if (method === "server/discover") return done({ ...uncached, supportedVersions: [...MODERN, ...LEGACY], capabilities });
      if (method === "initialize" && !modern) {
        const version = LEGACY.includes(params?.protocolVersion) ? params.protocolVersion : LEGACY[0];
        return done({ protocolVersion: version, capabilities, serverInfo });
      }
      if (method === "ping") return done({});
      if (method === "tools/list") return done({ ...complete, ...uncached, tools: listed });
      if (method === "tools/call") return done({ ...complete, ...(await callTool(ctx, params)) });
    } catch (e) {
      if (e instanceof RpcError) return reply(200, id, { code: e.code, message: e.message });
      throw e;
    }
    return reply(modern ? 404 : 200, id, { code: -32601, message: `Method not found: ${method}` });
  };
}
