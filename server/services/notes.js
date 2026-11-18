// The example domain. The pages' REST routes (routes/notes.js) and the agents' tools (tools/notes.js)
// both call these, so a rule written here holds for both. `ctx` is { db, user }.

const fields = {
  title: { type: "string", minLength: 1, maxLength: 200 },
  body: { type: "string", maxLength: 20000 },
  summary: { type: ["string", "null"], maxLength: 2000, description: "A short summary, or null for none." },
  tags: { type: "array", maxItems: 20, items: { type: "string", minLength: 1, maxLength: 40 } },
};
export const newNote = { type: "object", properties: fields, required: ["title"], additionalProperties: false };
export const notePatch = { type: "object", properties: fields, additionalProperties: false };
export const listOptions = {
  type: "object",
  properties: { limit: { type: "integer", minimum: 1, maximum: 100, description: "How many, newest first. Default 50." } },
  additionalProperties: false,
};

const note = (row) => row && {
  id: row.id, title: row.title, body: row.body, summary: row.summary, tags: JSON.parse(row.tags),
  createdAt: row.created_at, updatedAt: row.updated_at,
};

// What a patch may set, and how each is stored. Only these names ever reach the SQL text.
const COLUMNS = { title: (v) => v, body: (v) => v, summary: (v) => v, tags: (v) => JSON.stringify(v) };

export function list({ db }, { limit = 50 } = {}) {
  return db.prepare("SELECT * FROM notes ORDER BY id DESC LIMIT ?").all(limit).map(note);
}

export function get({ db }, id) {
  return note(db.prepare("SELECT * FROM notes WHERE id = ?").get(id)) ?? null;
}

export function add({ db }, { title, body = "", summary = null, tags = [] }) {
  const now = new Date().toISOString();
  return note(db.prepare("INSERT INTO notes (title, body, summary, tags, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?) RETURNING *")
    .get(title, body, summary, JSON.stringify(tags), now, now));
}

// Sets the fields `patch` names; `summary: null` clears the summary.
export function update({ db }, id, patch) {
  const names = Object.keys(patch).filter((name) => Object.hasOwn(COLUMNS, name));
  const row = db.prepare(`UPDATE notes SET ${names.map((name) => `${name} = ?, `).join("")}updated_at = ? WHERE id = ? RETURNING *`)
    .get(...names.map((name) => COLUMNS[name](patch[name])), new Date().toISOString(), id);
  return note(row) ?? null;
}

export function remove({ db }, id) {
  return db.prepare("DELETE FROM notes WHERE id = ?").run(id).changes > 0;
}
