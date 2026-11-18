ALTER TABLE notes ADD COLUMN summary TEXT;
-- A JSON array of strings.
ALTER TABLE notes ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';
