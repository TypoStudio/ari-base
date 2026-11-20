# Standalone server

This is the standalone server that the app starts as a child process. If you start the same file by itself, it becomes a remote deployment server.
It is one Node process, storage is the built-in `node:sqlite`, and it has no runtime dependencies. For the design see `docs/internal/design-ari-base.md` §6.4, and for the rules to keep see `docs/internal/security-review-ari-base.md` §4.5.

- Node 22.13 or later (the first version that uses `node:sqlite` without a flag). The package uses `standalone.nodeVersion` in `package.json`.
- Tests: `npm install && npm test` (`node:test`, about 2 seconds). The only dev dependency is one MCP client for interoperability tests. `.npmrc` turns off install scripts.

## Structure — the base is `base/`, the notes sample is `notes/`

`base/` does not know the sample — the sample (`notes/`) calls `base/`, and `start.js` alone joins the two.
A fork deletes `notes/`, adds its own feature folder, and edits three lines of `start.js` (the routes, the tools and the migration folder). `base/` stays as is.

| File | What it does |
|---|---|
| `start.js` | The run contract (below) and assembly — passes the feature's routes and tools to `createApp({ …, routes, tools })` and the migration folder to `openDatabase(file, migrations)` |
| `base/http.js` | Checks every request, the API, static files. Registers the routes and tools it is given |
| `base/mcp.js` | The MCP server (Streamable HTTP, stateless, tools only) |
| `base/auth.js` · `base/config.js` · `base/schema.js` · `base/db.js` | Auth mode, environment variables and refusing to start, schema check, DB and migrations |
| `notes/service.js` | The sample's domain functions. They take `ctx` (`{ db, user }`). The screen and the agent call the same functions |
| `notes/routes.js` | REST for the screen. Exports an array of `{ method, path, body?, status?, handler }` |
| `notes/tools.js` | Agent tools (`/api/mcp`). Exports an array of `{ name, description, inputSchema, write?, handler }` |
| `notes/migrations/NNN_*.sql` | From 001, with no gaps in the numbers. `PRAGMA user_version` records how many have run |
| `test/base/` | Tests of the base. The feature is one made up inside the tests (`things`), and `serve({ routes, tools, db })` in `helpers.js` starts `createApp` inside this process |
| `test/notes/` | The sample's tests. They pass the sample's routes, tools and migrations to the same `serve` |
| `test/*.test.js` | The whole server as `start.js` assembles it — the run contract (`contract.test.js`, and `helpers.js` which starts the process) |

A new feature is a set of three files (domain functions, routes, tools) and migrations. `start.js` passes the route and tool arrays to `createApp` and the migration folder to `openDatabase`.
Schemas use only a subset of `base/schema.js` (type (one name or a list, including `"null"`), properties, required, enum, length, range, items),
and objects must state `additionalProperties: false`. If you use any other keyword, the server does not start — so that a check is never silently skipped.
The server checks tool arguments, and if they are wrong it returns a tool error (`isError`) so the model calls again.

## Environment variables

| Name | Meaning |
|---|---|
| `STANDALONE_DATA_DIR` | The data folder. Absolute path, required |
| `STANDALONE_JWT_SECRET` | The token secret, at least 32 bytes. Required in `token` mode. It is removed from the environment right after it is read |
| `STANDALONE_CONTROL=stdin` | Opens the stdin control channel (when the app starts it) |
| `STANDALONE_PORT` | Forces the port. If absent, the first start picks one from 20000–40000 and keeps it in `server.json` |
| `AUTH_MODE` | `token` (default) or `none`. `none` starts only on loopback and only without `STANDALONE_PUBLIC_ORIGIN` |
| `STANDALONE_BIND` | The bind IP. Default `127.0.0.1`. If it is not loopback, the server starts only with `STANDALONE_PUBLIC_ORIGIN` (https) |
| `STANDALONE_PUBLIC_ORIGIN` | The origin that the Host and Origin checks compare against. If absent, `http://127.0.0.1:<port>` |
| `STANDALONE_WEB_DIR` | The web build folder. Default `../web/dist`. If absent, it serves one guide page only |

The product slug is read from `brand.json` at the repository root.

## Run contract (contract 1)

The app-side implementation is `app/src-tauri/src/base/standalone/server.rs`. When you change one, change both.

- **stdout** — one JSON event per line. All other output goes to `logs/server.log`.
  - `progress {stage}` — `data-init` (new DB) or `data-check`, then `listen`
  - `ready {contract, version, origin, port, portChanged, previousPort?, pid, dataDir, logFile, freshDatabase, migrationsApplied, node, timingsMs}` — there is no account. The token's `sub` is always `local`
  - `error {code, message}` — start failure. It exits soon after
  - `stopped {reason, stopMs}`
  - `command-error {id?, message}` — the answer to an unknown stdin command
- **stdin** — one JSON command per line. There is only one: `{"cmd":"stop"}`. EOF means the app is gone, and the server stops too.
- **Exit codes** — 0 normal, 1 start failure (`BOOT_FAILED`, `DATA_TOO_NEW`), 2 configuration (`CONFIG`), 3 `LOCKED`, 4 `PORT_IN_USE`.
- **Data folder** — `app.db`, `server.json` (`port`), `server.lock` (`{ pid, startedAt }` of the server that holds the folder now, replaced as a whole), `server.lock.db` (the SQLite exclusive lock that holds the folder — the kernel releases it when the process ends, so no one has to judge a leftover lock. Do not delete it), `logs/server.log` (rotated to `.1` at start when it is over 5MB). Files are 0600, the folder is 0700.
- SIGTERM, SIGINT and SIGHUP are also normal exits. If it cannot stop within 25 seconds, it ends itself.

## API

Every request first needs a Host exactly equal to the server's own (otherwise 421), and if there is an `Origin`, it must be the server's own origin (otherwise 403). No CORS headers are sent.

| Path | Auth | Content |
|---|---|---|
| `GET /.well-known/<slug>-agent.json` | None | `{ protocolVersions: [2], mcp: true }` — the envelope protocol version the app speaks |
| `GET /api/health` | Yes | `{ ok, version }` |
| `/api/notes`, `/api/notes/:id` | Yes | The sample's note CRUD (GET, POST, PATCH, DELETE). A note is `{id, title, body, summary, tags, createdAt, updatedAt}` — `summary` is a string or `null` (default), `tags` is an array of strings (default `[]`). PATCH changes only the fields given, and `summary: null` clears the summary |
| `POST /api/mcp` | Yes | MCP. See below |
| Any other path | None | The web build. A path with no file and no extension gets `index.html` (SPA) |

- `/api/*` accepts only an HS256 token in `Authorization: Bearer`. It does not read cookies. `alg` is fixed to HS256, and `exp` is required.
  `aud` is required too — `web` for REST, `mcp` for `/api/mcp`. In the standalone, the app makes a new secret (`STANDALONE_JWT_SECRET`) at every start and passes it in,
  and signs tokens with a 15-minute lifetime. When the screen gets a 401, it gets a new token from the app (`standalone_renew_login`) and sends once more.
- A `/api/*` request that is not a read (GET, HEAD) must have `Content-Type: application/json` (415). The body is up to 1MB (413).
- Every response carries a CSP (`default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'`) and `X-Content-Type-Options: nosniff`.
- A static path is decoded and then judged piece by piece — a piece that starts with `.`, a backslash, NUL, or `:` gets 404. The real path after following symbolic links must also be inside the web folder.

### `/api/mcp`

It accepts both the current MCP spec 2026-07-28 (no handshake, `server/discover`, a version in `_meta` on every request and the `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` headers) and
the 2025 version that agent CLIs use today (`initialize`, 2025-11-25, 2025-06-18, 2025-03-26). There are no sessions and no SSE — the response is always one JSON.
GET and DELETE get 405, notifications get 202, and if `Accept` lacks `application/json` it gets 406.
Tool calls are limited to 120 per minute per caller, results to 256KB, and every call logs the name, caller, result and time (arguments are not logged).
A `write: true` tool shows as `annotations.readOnlyHint: false` — approval is done by the app's permission box, not by the server.

## Package

`scripts/build-package.sh [--arch arm64|x64|all] [--platform darwin|windows] [--out DIR] [--no-web]` (on macOS) bundles a pinned Node binary
(checksum pinned) + this folder's server files + `brand.json` + `web/dist` if present into one `tar.xz`, and writes the manifest that the app's `package.rs` reads
under two names (`<slug>-standalone-<version>-<platform>-<arch>.json`, and the fixed name `standalone-<platform>-<arch>.json`).
It does not build the web here — without `web/dist` the server's guide page shows, and with it `scripts/check-package-web.mjs` checks that it calls no outside resources.
It signs only when `TAURI_SIGNING_PRIVATE_KEY` is present, calling the repository's Tauri CLI by path. Without it, `signature: null`, and it installs only as a file install in a debug build.

`node scripts/run-package.mjs --pkg <out>/stage/<platform>-<arch>` runs the app-side run contract against the package as it is (without `--pkg`, it runs this folder).
`STANDALONE_TEST_PKG=<out> cargo test --test standalone_lifecycle` checks the app-side install and signature with a throwaway key.

## What is left on the app side

`mcp_proxy`: add `Upstream::Standalone` (a token with `aud: "mcp"` signed by the app — `Supervisor::sign_token(Audience::Mcp)`, upstream `{ready.origin}/api/mcp`),
and add `mcp-method` and `mcp-name` to the forwarded headers (needed for 2026-07-28 requests). This is work for the tool-host phase (P4).
