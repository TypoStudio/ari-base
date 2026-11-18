// Agent tools, served at /api/mcp. A tool is { name, description, inputSchema, write?, handler(ctx, args) }.
// Arguments are validated against inputSchema before the handler runs. `write: true` marks a tool
// that changes data; the app's permission box asks before each call (design §5.3), and tools/list
// shows it as `annotations.readOnlyHint: false`.
import * as notes from "../services/notes.js";

export default [
  {
    name: "list_notes",
    description: "List the user's notes, newest first. Each has id, title, body, summary (or null), tags, createdAt and updatedAt.",
    inputSchema: notes.listOptions,
    handler: (ctx, args) => ({ notes: notes.list(ctx, args) }),
  },
  {
    name: "add_note",
    description: "Add a note for the user. Give a short title and, optionally, a body in Markdown and tags.",
    inputSchema: notes.newNote,
    write: true,
    handler: (ctx, args) => ({ note: notes.add(ctx, args) }),
  },
];
