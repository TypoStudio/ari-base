// The base served with the sample's routes, tools and migrations, as start.js wires them.
import path from "node:path";
import { openDatabase } from "../../base/db.js";
import routes from "../../notes/routes.js";
import tools from "../../notes/tools.js";
import { serve, tempDir } from "../base/helpers.js";

export const MIGRATIONS = path.join(import.meta.dirname, "..", "..", "notes", "migrations");

export async function serveNotes(options = {}) {
  const { db } = openDatabase(path.join(tempDir(), "app.db"), MIGRATIONS);
  const s = await serve({ routes, tools, db, ...options });
  return { ...s, db, stop: () => s.stop().then(() => db.close()) };
}
