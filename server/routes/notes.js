// REST for the pages. A route is { method, path, body?: schema, status?, handler(ctx, { params, body }) }.
// `:id` matches digits only. A handler returns the JSON to send, or null for 204.
import { HttpError } from "../http.js";
import * as notes from "../services/notes.js";

const found = (value) => {
  if (!value) throw new HttpError(404, "not_found");
  return value;
};

export default [
  { method: "GET", path: "/api/notes", handler: (ctx) => ({ data: notes.list(ctx) }) },
  { method: "POST", path: "/api/notes", body: notes.newNote, status: 201, handler: (ctx, { body }) => ({ data: notes.add(ctx, body) }) },
  { method: "GET", path: "/api/notes/:id", handler: (ctx, { params }) => ({ data: found(notes.get(ctx, params.id)) }) },
  { method: "PATCH", path: "/api/notes/:id", body: notes.notePatch, handler: (ctx, { params, body }) => ({ data: found(notes.update(ctx, params.id, body)) }) },
  { method: "DELETE", path: "/api/notes/:id", handler: (ctx, { params }) => found(notes.remove(ctx, params.id)) && null },
];
