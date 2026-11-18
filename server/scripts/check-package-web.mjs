#!/usr/bin/env node
// Fails the package build if its web/ would load anything from outside this computer.
//
//   node check-package-web.mjs <stage web dir>
//
// Markup and stylesheets are exact: no external resource at all. A plain <a href> is fine, because
// nothing fetches it until someone clicks it. JavaScript cannot be read that closely, so every host
// named in it has to be on the list below with the reason it is harmless; a new one stops the build
// until somebody has looked at what it is for.
import fs from "node:fs";
import path from "node:path";

const web = process.argv[2];
if (!web) { console.error("usage: check-package-web.mjs <stage web dir>"); process.exit(2); }

const ALLOWED_JS_HOSTS = new Map([
  ["localhost", "this computer"],
  ["127.0.0.1", "this computer"],
  ["www.w3.org", "XML namespace names, never fetched"],
  ["react.dev", "links in React's error messages"],
  ["local", "a base for parsing a path with new URL(), never fetched"],
]);
// `.invalid` never resolves (RFC 2606); libraries use it as a base for parsing.
const isPlaceholder = (host) => /^\.+$/.test(host) || host === "example.com" || host.endsWith(".example.com") || host === "invalid" || host.endsWith(".invalid");

const problems = [];
const walk = (dir) => fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
  const p = path.join(dir, e.name);
  return e.isDirectory() ? walk(p) : [p];
});
const external = String.raw`(?:https?:)?//`;
const report = (file, what) => problems.push(`${path.relative(web, file)}: ${what}`);

for (const file of walk(web)) {
  const ext = path.extname(file);
  if (![".html", ".css", ".js", ".json", ".webmanifest"].includes(ext)) continue;
  const text = fs.readFileSync(file, "utf8");

  if (ext === ".html") {
    const tag = new RegExp(String.raw`<(script|link|img|iframe|source|video|audio|embed|object)\b[^>]*?\s(?:src|href|data|srcset|poster)\s*=\s*["']?${external}[^"'\s>]*`, "gi");
    for (const m of text.matchAll(tag)) report(file, m[0].slice(0, 120));
    if (/\bhttp-equiv\s*=\s*["']?refresh/i.test(text)) report(file, "meta refresh");
  }
  if (ext === ".css" || ext === ".html") {
    const rule = new RegExp(String.raw`url\(\s*["']?${external}[^)]*\)|@import\s*(?:url\()?\s*["']?${external}[^;]*`, "gi");
    for (const m of text.matchAll(rule)) report(file, m[0].slice(0, 120));
  }
  if (ext === ".json" || ext === ".webmanifest") {
    const field = new RegExp(String.raw`"(?:src|path|icon|url)"\s*:\s*"${external}[^"]*"`, "g");
    for (const m of text.matchAll(field)) report(file, m[0].slice(0, 120));
  }
  if (ext === ".js") {
    for (const m of text.matchAll(/https?:\/\/([a-zA-Z0-9._-]+)/g)) {
      const host = m[1].replace(/\.$/, "");
      if (!isPlaceholder(host) && !ALLOWED_JS_HOSTS.has(host)) report(file, `host not reviewed: ${m[0]}`);
    }
  }
}

if (problems.length) {
  console.error(`the package's web/ still reaches outside (${problems.length}):`);
  for (const p of [...new Set(problems)]) console.error(`  ${p}`);
  process.exit(1);
}
console.log("  web/ has no external resources");
