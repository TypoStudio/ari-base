#!/usr/bin/env node
// The release notes that go into the package manifest (IST-86-5), from CHANGELOG.md.
//
//   node changelog-notes.mjs <CHANGELOG.md> <version>
//
// Prints a JSON array, this version first, then the ones before it. Exits non-zero when this version
// has no entry or an entry is missing a language, so a package cannot go out without its notes.
import fs from "node:fs";

const KEEP = 5;
// Well under what the app displays (`release::MAX_NOTE_CHARS`), so nothing is cut off on screen.
const MAX_CHARS = 2000;

const [file, version] = process.argv.slice(2);
if (!file || !version) { console.error("usage: changelog-notes.mjs <CHANGELOG.md> <version>"); process.exit(2); }

const fail = (message) => { console.error(`${file}: ${message}`); process.exit(1); };

const sections = fs.readFileSync(file, "utf8").split(/^## +/m).slice(1).map((section) => {
  const [head, ...rest] = section.split("\n");
  const languages = new Map(rest.join("\n").split(/^### +/m).slice(1).map((part) => {
    const [name, ...lines] = part.split("\n");
    return [name.trim(), lines.join("\n").trim()];
  }));
  return { version: head.trim(), ko: languages.get("ko") ?? "", en: languages.get("en") ?? "" };
});

const at = sections.findIndex((s) => s.version === version);
if (at < 0) fail(`no entry for version ${version}`);

const notes = sections.slice(at, at + KEEP);
for (const note of notes) {
  for (const lang of ["ko", "en"]) {
    if (!note[lang]) fail(`${note.version} has no ${lang} text`);
    if ([...note[lang]].length > MAX_CHARS) fail(`${note.version} ${lang} is over ${MAX_CHARS} characters`);
  }
}
process.stdout.write(JSON.stringify(notes));
