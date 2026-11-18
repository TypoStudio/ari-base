#!/usr/bin/env node
// Puts the fonts into the Standalone package's web/ and points its pages at them (IST-86-5).
//
//   node bundle-fonts.mjs <fonts node_modules> <stage web dir>
//
// Only the package's copy of the web build changes: web/ itself ships to every deployment and goes
// on using the CDNs. The weights are the ones the built CSS uses, within what the CDN links offered.
import fs from "node:fs";
import path from "node:path";

const [modules, web] = process.argv.slice(2);
if (!modules || !web) { console.error("usage: bundle-fonts.mjs <fonts node_modules> <stage web dir>"); process.exit(2); }

const PRETENDARD = { 400: "Regular", 500: "Medium", 600: "SemiBold", 700: "Bold", 800: "ExtraBold", 900: "Black" };
const FONTSOURCE = [
  { pkg: "@fontsource/outfit", dir: "outfit", weights: [300, 400, 500, 600, 700, 800] },
  { pkg: "@fontsource/jetbrains-mono", dir: "jetbrains-mono", weights: [400, 500, 600] },
];

const out = path.join(web, "fonts");
const licenses = path.join(out, "licenses");
fs.mkdirSync(licenses, { recursive: true });

function copy(from, to) {
  if (!fs.existsSync(from)) throw new Error(`missing font input: ${from}`);
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.copyFileSync(from, to);
}

let css = "";

// Pretendard has one file per weight and no subsets.
for (const [weight, name] of Object.entries(PRETENDARD)) {
  const file = `Pretendard-${name}.woff2`;
  copy(path.join(modules, "pretendard/dist/web/static/woff2", file), path.join(out, "pretendard", file));
  css += `@font-face{font-family:Pretendard;font-style:normal;font-weight:${weight};font-display:swap;src:url(pretendard/${file}) format("woff2")}\n`;
}
copy(path.join(modules, "pretendard/dist/LICENSE.txt"), path.join(licenses, "Pretendard-LICENSE.txt"));

// Fontsource splits each weight into unicode-range subsets, as Google Fonts does. woff2 only: every
// engine this page runs in has it, so the woff fallback would be dead weight.
for (const { pkg, dir, weights } of FONTSOURCE) {
  for (const weight of weights) {
    const source = fs.readFileSync(path.join(modules, pkg, `${weight}.css`), "utf8");
    css += source.replace(/src:\s*url\(\.\/files\/([^)]+\.woff2)\)\s*format\('woff2'\),\s*url\([^)]+\)\s*format\('woff'\);/g, (_, file) => {
      copy(path.join(modules, pkg, "files", file), path.join(out, dir, file));
      return `src: url(${dir}/${file}) format('woff2');`;
    });
  }
  copy(path.join(modules, pkg, "LICENSE"), path.join(licenses, `${dir}-LICENSE.txt`));
}
if (/url\(\.\//.test(css)) throw new Error("a font rule was not rewritten");
fs.writeFileSync(path.join(out, "fonts.css"), css);

// The page's three CDN tags become one local stylesheet.
const indexFile = path.join(web, "index.html");
const html = fs.readFileSync(indexFile, "utf8");
const external = /[ \t]*<link\b[^>]*\bhref="https:\/\/(?:cdn\.jsdelivr\.net|fonts\.googleapis\.com)[^"]*"[^>]*>\s*/g;
if ((html.match(external) || []).length !== 3) throw new Error("index.html no longer has the three font links this script replaces");
let placed = false;
fs.writeFileSync(indexFile, html.replace(external, () => {
  if (placed) return "";
  placed = true;
  return '    <link rel="stylesheet" href="/fonts/fonts.css">\n';
}));

// base.css imports the same two CDN sheets; the bundler inlines those imports at the top of a chunk.
const assets = path.join(web, "assets");
// Up to the closing quote, not the first semicolon: the Google Fonts URL has semicolons in its query.
const fontImport = /@import\s*(?:url\(\s*)?(["'])https:\/\/(?:cdn\.jsdelivr\.net|fonts\.googleapis\.com)[^"']*\1\s*\)?\s*;/g;
let imports = 0;
for (const name of fs.readdirSync(assets).filter((n) => n.endsWith(".css"))) {
  const file = path.join(assets, name);
  const text = fs.readFileSync(file, "utf8");
  const next = text.replace(fontImport, () => { imports++; return ""; });
  // What is left of a half-removed URL would swallow the stylesheet behind an open quote.
  if (/family=|fonts\.googleapis|cdn\.jsdelivr/.test(next)) throw new Error(`${name}: a font import was not fully removed`);
  if (next !== text) fs.writeFileSync(file, next);
}
if (imports === 0) throw new Error("no CDN font @import found in assets; check what base.css does now");
console.log(`  fonts bundled, ${imports} CDN @import removed`);
