// The database: one node:sqlite file. Migrations are `migrations/NNN_name.sql`, numbered from 001
// with no gaps, and `PRAGMA user_version` records how many have run.
import fs from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { StartError } from "./config.js";

const MIGRATIONS = path.join(import.meta.dirname, "migrations");

export function openDatabase(file) {
  const fresh = !fs.existsSync(file);
  const db = new DatabaseSync(file);
  db.exec("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;");

  const files = fs.readdirSync(MIGRATIONS).filter((f) => f.endsWith(".sql")).sort();
  files.forEach((f, i) => {
    if (!new RegExp(`^${String(i + 1).padStart(3, "0")}_[a-z0-9_]+\\.sql$`).test(f)) throw new Error(`migration ${f} is out of sequence`);
  });
  const current = db.prepare("PRAGMA user_version").get().user_version;
  if (current > files.length) {
    db.close();
    throw new StartError("DATA_TOO_NEW", `the data is at migration ${current}; this server knows ${files.length}`);
  }
  for (const [i, f] of files.entries()) {
    if (i < current) continue;
    db.exec("BEGIN");
    try {
      db.exec(fs.readFileSync(path.join(MIGRATIONS, f), "utf8"));
      db.exec(`PRAGMA user_version = ${i + 1}`);
      db.exec("COMMIT");
    } catch (e) {
      db.exec("ROLLBACK");
      throw e;
    }
  }
  return { db, fresh, applied: files.length - current };
}
