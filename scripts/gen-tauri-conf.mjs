#!/usr/bin/env node
// Writes app/src-tauri/tauri.conf.json from app/src-tauri/tauri.conf.template.json and brand.json
// (design §8). Run after editing either: `yarn gen:tauri-conf` at the repo root.
//
// The output stays checked in because tauri-build, `generate_context!` and `include_str!` read it at
// compile time. `app/src-tauri/build.rs` refuses to build while it disagrees with brand.json.
// `version` is carried over from the current file: app/scripts/bump-version.sh owns it.
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { appFeature } from './modules.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const dir = join(root, 'app/src-tauri');
const out = join(dir, 'tauri.conf.json');
const read = (path) => JSON.parse(readFileSync(path, 'utf8'));

const brand = read(join(root, 'brand.json'));
const need = (key, ok = (v) => typeof v === 'string' && v !== '') => {
  if (!ok(brand[key])) {
    console.error(`brand.json: "${key}" is missing or malformed`);
    process.exit(1);
  }
  return brand[key];
};

need('copyright');
need('repoUrl', (v) => v === null || (typeof v === 'string' && /^https:\/\/[^\s@]+$/.test(v)));

let feature;
try {
  feature = appFeature(join(root, 'brand.json'));
} catch (e) {
  console.error(e.message);
  process.exit(1);
}

// The app feature's page is the dev server's start page, and its capability file is the feature's
// own (`capabilities/<appFeature>.json`): the template holds the placeholder in both.
const FEATURE = '(brand.json appFeature)';
const conf = read(join(dir, 'tauri.conf.template.json'));
conf.build.devUrl = conf.build.devUrl.replace(FEATURE, feature);
conf.app.security.capabilities = conf.app.security.capabilities.map((id) => (id === FEATURE ? feature : id));
conf.productName = need('productName');
conf.version = existsSync(out) ? read(out).version : read(join(root, 'app/package.json')).version;
conf.identifier = need('identifier');
conf.bundle.windows.wix.upgradeCode = need('msiUpgradeCode');
conf.plugins.updater.pubkey = need('updaterPubkey');
const scheme = need('deepLinkScheme', (v) => v === null || (typeof v === 'string' && v !== ''));
if (scheme === null) delete conf.plugins['deep-link'];
else conf.plugins['deep-link'] = { desktop: { schemes: [scheme] } };

writeFileSync(out, JSON.stringify(conf, null, 2) + '\n');
console.log(`wrote ${out}`);
