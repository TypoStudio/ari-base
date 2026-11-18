#!/usr/bin/env node
// Stops a Windows package that needs more from the computer than it says it does (IST-86-5).
//
//   node check-windows-imports.mjs <unpacked package dir>
//
// Reads the import and delay-import tables of every PE file in the package. Each import must be a
// Windows system DLL, carried by the package, or the Microsoft Visual C++ runtime, the one thing the
// user installs (start.js checks for it and says so). Every executable must find the rest in its own
// directory, the first place the loader looks. The runtime itself must not be in the package: its
// licence does not let us ship it.
import fs from "node:fs";
import path from "node:path";

const ROOT = process.argv[2];
if (!ROOT) { console.error("usage: check-windows-imports.mjs <unpacked package dir>"); process.exit(2); }

const MACHINE_X64 = 0x8664;
const DIR_IMPORT = 1;
const DIR_DELAY_IMPORT = 13;

// Part of every supported Windows. Deliberately a list of the ones in use, so a new dependency has to
// be looked at. Checked against System32 of a freshly installed Windows 11.
const SYSTEM = new Set([
  "advapi32.dll", "bcrypt.dll", "comctl32.dll", "comdlg32.dll", "crypt32.dll", "dbghelp.dll", "gdi32.dll",
  "iphlpapi.dll", "kernel32.dll", "msimg32.dll", "msvcrt.dll", "ntdll.dll", "ole32.dll", "oleacc.dll",
  "oleaut32.dll", "pdh.dll", "rpcrt4.dll", "secur32.dll", "shell32.dll", "shlwapi.dll", "user32.dll",
  "userenv.dll", "uxtheme.dll", "version.dll", "winmm.dll", "winspool.drv", "wldap32.dll", "ws2_32.dll",
]);
const VC_RUNTIME = new Set(["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"]);
const isExternal = (name) => SYSTEM.has(name) || VC_RUNTIME.has(name) || /^(api|ext)-ms-/.test(name);

function readPe(file) {
  const b = fs.readFileSync(file);
  if (b.length < 64 || b.readUInt16LE(0) !== 0x5a4d) return null;
  const pe = b.readUInt32LE(60);
  if (pe + 24 > b.length || b.readUInt32LE(pe) !== 0x4550) return null;
  const machine = b.readUInt16LE(pe + 4);
  const sectionCount = b.readUInt16LE(pe + 6);
  const optional = pe + 24;
  const dataDirs = optional + (b.readUInt16LE(optional) === 0x20b ? 112 : 96);
  const sections = Array.from({ length: sectionCount }, (_, i) => {
    const s = optional + b.readUInt16LE(pe + 20) + 40 * i;
    return { virtualSize: b.readUInt32LE(s + 8), rva: b.readUInt32LE(s + 12), rawSize: b.readUInt32LE(s + 16), raw: b.readUInt32LE(s + 20) };
  });
  const offset = (rva) => {
    const s = sections.find((x) => rva >= x.rva && rva < x.rva + Math.max(x.virtualSize, x.rawSize));
    return s ? rva - s.rva + s.raw : -1;
  };
  const name = (rva) => {
    const start = offset(rva);
    if (start < 0) return null;
    return b.toString("latin1", start, b.indexOf(0, start)).toLowerCase();
  };
  const table = (dir, entrySize, nameField) => {
    const rva = b.readUInt32LE(dataDirs + 8 * dir);
    const out = [];
    if (!rva) return out;
    for (let at = offset(rva); at >= 0 && at + entrySize <= b.length; at += entrySize) {
      const nameRva = b.readUInt32LE(at + nameField);
      if (!nameRva) break;
      const n = name(nameRva);
      if (n) out.push(n);
    }
    return out;
  };
  return { machine, imports: [...new Set([...table(DIR_IMPORT, 20, 12), ...table(DIR_DELAY_IMPORT, 32, 4)])] };
}

const binaries = [];
(function walk(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(file);
    else if (entry.isFile()) {
      const pe = readPe(file);
      if (pe) binaries.push({ file, rel: path.relative(ROOT, file), base: entry.name.toLowerCase(), dir, ...pe });
    }
  }
})(ROOT);

const problems = [];
const carried = new Set(binaries.map((b) => b.base));
for (const b of binaries) {
  if (VC_RUNTIME.has(b.base)) problems.push(`${b.rel}: the Microsoft VC++ runtime must not be in the package`);
}
for (const b of binaries) {
  if (b.machine !== MACHINE_X64) problems.push(`${b.rel}: not an x64 binary (machine 0x${b.machine.toString(16)})`);
  for (const name of b.imports) {
    if (!isExternal(name) && !carried.has(name)) problems.push(`${b.rel}: imports ${name}, which is neither a Windows system DLL, the VC++ runtime, nor in the package`);
  }
}

// What an executable loads comes from beside it, including what those DLLs load in turn.
for (const exe of binaries.filter((b) => b.base.endsWith(".exe"))) {
  const beside = new Map(binaries.filter((b) => b.dir === exe.dir).map((b) => [b.base, b]));
  const seen = new Set();
  const visit = (b) => {
    for (const name of b.imports) {
      if (isExternal(name) || seen.has(name)) continue;
      seen.add(name);
      const dep = beside.get(name);
      if (dep) visit(dep);
      else problems.push(`${exe.rel}: needs ${name} (through ${b.base}) in ${path.relative(ROOT, exe.dir)}, the directory it loads from`);
    }
  };
  visit(exe);
}

if (problems.length) {
  console.error(`this Windows package needs fixing:\n  ${problems.join("\n  ")}`);
  process.exit(1);
}
console.log(`  PE imports: ${binaries.length} binaries, all resolve to Windows, the VC++ runtime or the package`);
