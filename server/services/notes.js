// The example domain. The pages' REST routes (routes/notes.js) and the agents' tools (tools/notes.js)
// both call these, so a rule written here holds for both. `ctx` is { db, user }.

const fields = {
  title: { type: "string", minLength: 1, maxLength: 200 },
  body: { type: "string", maxLength: 20000 },
};
export const newNote = { type: "object", properties: fields, required: ["title"], additionalProperties: false };
export const notePatch = { type: "object", properties: fields, additionalProperties: false };
export const listOptions = {
  type: "object",
  properties: { limit: { type: "integer", minimum: 1, maximum: 100, description: "How many, newest first. Default 50." } },
  additionalProperties: false,
};

const note = (row) => row && { id: row.id, title: row.title, body: row.body, createdAt: row.created_at, updatedAt: row.updated_at };

export function list({ db }, { limit = 50 } = {}) {
  return db.prepare("SELECT * FROM notes ORDER BY id DESC LIMIT ?").all(limit).map(note);
}

export function get({ db }, id) {
  return note(db.prepare("SELECT * FROM notes WHERE id = ?").get(id)) ?? null;
}

export function add({ db }, { title, body = "" }) {
  const now = new Date().toISOString();
  return note(db.prepare("INSERT INTO notes (title, body, created_at, updated_at) VALUES (?, ?, ?, ?) RETURNING *").get(title, body, now, now));
}

export function update({ db }, id, { title = null, body = null }) {
  const row = db.prepare("UPDATE notes SET title = coalesce(?, title), body = coalesce(?, body), updated_at = ? WHERE id = ? RETURNING *")
    .get(title, body, new Date().toISOString(), id);
  return note(row) ?? null;
}

export function remove({ db }, id) {
  return db.prepare("DELETE FROM notes WHERE id = ?").run(id).changes > 0;
}
