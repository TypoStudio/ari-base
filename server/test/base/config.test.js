// Starting is refused for unsafe configurations (security review §4.5).
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadConfig } from "../../base/config.js";
import { SECRET, startServer } from "./helpers.js";

const base = () => ({ STANDALONE_DATA_DIR: "/tmp/ari-data", STANDALONE_JWT_SECRET: SECRET });
const load = (extra) => loadConfig({ ...base(), ...extra }, "/srv/server");

test("defaults: loopback, token auth, web build next door", () => {
  const c = load({});
  assert.equal(c.bind, "127.0.0.1");
  assert.equal(c.authMode, "token");
  assert.equal(c.webDir, "/srv/web/dist");
  assert.equal(c.secret, SECRET);
});

test("the secret leaves the environment as soon as it is read", () => {
  const env = base();
  loadConfig(env, "/srv/server");
  assert.equal(env.STANDALONE_JWT_SECRET, undefined);
});

test("unsafe or broken configurations are refused", () => {
  const refused = {
    "no data dir": { STANDALONE_DATA_DIR: "" },
    "relative data dir": { STANDALONE_DATA_DIR: "data" },
    "token mode without a secret": { STANDALONE_JWT_SECRET: "" },
    "a short secret": { STANDALONE_JWT_SECRET: "x".repeat(31) },
    "an unknown auth mode": { AUTH_MODE: "open" },
    "no auth on all interfaces": { AUTH_MODE: "none", STANDALONE_BIND: "0.0.0.0", STANDALONE_PUBLIC_ORIGIN: "https://a.example" },
    "no auth on a LAN address": { AUTH_MODE: "none", STANDALONE_BIND: "192.168.0.10", STANDALONE_PUBLIC_ORIGIN: "https://a.example" },
    "a host name as bind address": { STANDALONE_BIND: "localhost" },
    "non-loopback without a public origin": { STANDALONE_BIND: "0.0.0.0" },
    "non-loopback over plain http": { STANDALONE_BIND: "0.0.0.0", STANDALONE_PUBLIC_ORIGIN: "http://a.example" },
    "a public origin with a path": { STANDALONE_PUBLIC_ORIGIN: "https://a.example/app" },
    "a bad port": { STANDALONE_PORT: "70000" },
    "no auth behind a proxy": { AUTH_MODE: "none", STANDALONE_PUBLIC_ORIGIN: "https://a.example" },
  };
  for (const [name, extra] of Object.entries(refused)) {
    assert.throws(() => load(extra), (e) => e.code === "CONFIG" && e.exitCode === 2, name);
  }
});

test("allowed: no auth on loopback, token auth behind a public https origin", () => {
  assert.equal(load({ AUTH_MODE: "none", STANDALONE_JWT_SECRET: "" }).authMode, "none");
  const remote = load({ STANDALONE_BIND: "0.0.0.0", STANDALONE_PUBLIC_ORIGIN: "https://a.example" });
  assert.equal(remote.publicOrigin, "https://a.example");
});

test("the process itself refuses to start: error event, exit 2", async () => {
  for (const env of [{ AUTH_MODE: "none", STANDALONE_BIND: "0.0.0.0", STANDALONE_PUBLIC_ORIGIN: "https://a.example" }, { STANDALONE_JWT_SECRET: "short" }]) {
    const s = startServer({ env });
    const error = await s.settled;
    assert.equal(error.event, "error");
    assert.equal(error.code, "CONFIG");
    assert.equal((await s.exited).code, 2);
  }
});
