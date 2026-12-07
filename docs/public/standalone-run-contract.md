# Standalone run contract (contract 1)

> For: anyone who writes the server that the app starts with the optional module `standalone` — the sample in `server/`, or a fork's own server in its place.
> Where this document and the code disagree, the code is right. Each point says who holds it: **app** (the app checks or does it, with the code that does) or **server** (the server must do it; the app relies on it and does not check).

## At a glance

- The app installs one **package** (a `tar.xz` and a manifest), starts `<entry.node> <entry.script>` from it with a cleared environment, and waits for one `ready` line on stdout.
- stdout carries **one JSON event per line**; stdin carries **one JSON command per line**, and the only command is `{"cmd":"stop"}`. EOF on stdin means the app is gone: stop.
- `ready.origin` must be exactly `http://127.0.0.1:<port>`, or the app kills the server.
- The app signs **HS256 tokens** with a secret it passes in `STANDALONE_JWT_SECRET`, new on every start; `aud` is `web` for the pages, `mcp` for `/api/mcp`.
- The contract number lives in the package manifest (`runContract: 1`); the app refuses to install or start a package with another number.

App-side code: `app/src-tauri/src/base/standalone/server.rs` (process and tokens), `package.rs` (manifest and install), `release.rs` (download), `mod.rs` (start and retries).
Change both sides together.

## 1. Start

| Point | Who | Where |
|---|---|---|
| The command is `<entry.node> <entry.script>`, both paths inside the installed package. An entry that is empty or has anything but plain path components (`..`, `/`, `.`) is refused | app | `package::entry_path`, `mod.rs` `build_spec` |
| The environment is cleared. Only `PATH`, `HOME`, `TMPDIR`, `LANG`, `USER`, `LOGNAME` (and on Windows `SystemRoot`, `TEMP`, `USERPROFILE`) are passed on | app | `runtime::transports::util::INHERITED_ENV` |
| Added: `STANDALONE_DATA_DIR` (absolute data folder), `STANDALONE_JWT_SECRET` (64 hex characters, never in argv), `STANDALONE_CONTROL=stdin`, and `STANDALONE_PORT` only when a port is forced (tests) | app | `Supervisor::spawn` |
| stdin and stdout are pipes; **stderr is discarded** — the server writes its own log | app | `Supervisor::spawn` |
| Without `ready` within 180 seconds the app kills the server: `BOOT_FAILED` | app | `START_TIMEOUT` |
| A start refused with `LOCKED` is tried again, up to 5 times, 2 seconds apart (the previous run may still be letting go) | app | `mod.rs` `ensure_started` |

## 2. stdout — events

One JSON object per line with an `event` field. The app ignores lines that are not JSON and events it does not know; the sample writes everything else to its log file.

| Event | Fields | What the app does |
|---|---|---|
| `progress` | `stage`; optional `label` `{ "ko"?: string, "en"?: string }` | Optional: a server may send none. While starting, the Standalone page shows a busy bar with the latest `label` in the page's language (the other language when one is missing). A stage without a `label`, and a server that sends no `progress` at all, get the page's own general text — the app cannot know a server's stages, so it never shows the `stage` id itself. Label text is trimmed and cut at 120 characters; anything else in `label` is ignored. Older apps ignore `label`. The sample sends `data-init` (new database) or `data-check`, then `listen`, each with a label |
| `ready` | Required: `contract` (number), `version`, `origin`, `port`, `pid`, `dataDir`. Optional: `portChanged` (default false), `previousPort`, `logFile`. More fields are ignored | **app**: only the first `ready` while starting counts; a `ready` event whose fields do not parse, or an `origin` other than `http://127.0.0.1:<port>`, fails the start (`BOOT_FAILED`) and kills the process. With `portChanged`, what pointed at `previousPort` is moved to the new origin. The app does not compare `contract` (the manifest's number is what is checked) |
| `error` | `code`, `message` | If the process then exits before `ready`, the start fails with this `code` (default `BOOT_FAILED`). The app words `LOCKED`, `PORT_IN_USE` and `DATA_TOO_NEW` itself (`mod.rs` `failure_text`). The first `https://` address in `message` is offered on the Standalone page as a button — the way to point at something the computer is missing |
| `stopped` | `reason`, `stopMs` | Not read. The sample sends it last |
| `command-error` | `id?`, `message` | Not read. The sample's answer to a stdin line it does not understand |

A process that exits before `ready` without an `error` line fails the start with `BOOT_FAILED`. One that exits after `ready` without being asked is shown as crashed.

## 3. stdin — commands

| Point | Who | Where |
|---|---|---|
| The app sends one line, `{"cmd":"stop"}`, to stop the server | app | `Supervisor::stop` |
| After `stop` the app waits 30 seconds, then kills the process (and waits 5 more) | app | `STOP_TIMEOUT` |
| EOF on stdin means the app is gone: stop. SIGTERM, SIGINT and SIGHUP are normal stops too. The sample ends itself if a stop takes over 25 seconds | server | sample: `server/start.js` |
| Unknown commands get a `command-error` event and nothing else | server | sample |

## 4. Exit codes

The app takes a failed start's code from the `error` event, not from the exit code; it shows the exit code only in its crash message.
The sample's codes: 0 normal, 1 start failure (`BOOT_FAILED`, `DATA_TOO_NEW`), 2 configuration (`CONFIG`), 3 `LOCKED`, 4 `PORT_IN_USE`.

## 5. Data folder

`STANDALONE_DATA_DIR` is `<app data>/standalone/data`, beside the package (`standalone/package/`). The app never writes into it; it deletes it whole when the user deletes the data (`package::delete_data`), and keeps it across package installs.

The rest is the server's (sample: `server/start.js`), and the app relies on it:
- **One server per folder.** A second start on the same folder fails with `LOCKED`. The sample holds an exclusive SQLite lock on `server.lock.db` for its lifetime (the kernel drops it when the process ends, so there is no stale lock to judge — do not delete that file) and names the holder in `server.lock` (`{ pid, startedAt }`).
- **The port is kept.** The origin is the unit of storage for the window, so the server keeps its port across starts (sample: `server.json`, first start picks one in 20000–40000) and moves only when the port is taken — then it says so with `portChanged` and `previousPort`. A port forced with `STANDALONE_PORT` that is taken fails with `PORT_IN_USE`.
- **Data newer than the server** (a migration it does not have) fails with `DATA_TOO_NEW` before anything listens.
- The sample's files: `app.db`, `server.json`, `server.lock`, `server.lock.db`, `logs/server.log` (rotated to `.1` at start when over 5 MB). Files 0600, folders 0700.

## 6. HTTP — what the app and its windows call

| Point | Who | Where |
|---|---|---|
| Tokens are HS256 JWTs, `{"alg":"HS256","typ":"JWT"}`, claims `{ sub: "local", aud, iat, exp }`, 15 minutes, HMAC key = the bytes of `STANDALONE_JWT_SECRET` as given. Sent as `Authorization: Bearer` | app signs | `server::sign_local_token` |
| `aud: "web"` is accepted at the routes the pages call, `aud: "mcp"` only at `/api/mcp`; each is refused (401) at the other's routes. A page that gets a 401 asks the app for a new token (`standalone_renew_login`) | server | sample: `server/base/auth.js` |
| The app's tool host posts MCP JSON-RPC to `{origin}/api/mcp` with an `mcp` token: `initialize` with protocol version `2025-11-25` (accepts `2025-11-25`, `2025-06-18`, `2025-03-26` back), `capabilities.tools` and `serverInfo.{name,version}` required; a request answers 200, a notification 202; 401/403 make the tools unavailable | app | `runtime/toolhost/mcp_http/client.rs` |
| A request whose `Host` is not exactly the origin's is refused (sample: 421); the window must use `ready.origin` as it is | server | sample: `server/base/http.js` |
| `GET /.well-known/<slug>-agent.json` (no token) advertises `{ protocolVersions: [2], mcp: true }` | server | `protocol/README.md` (version rules) |
| A built package is tested with `GET /api/health` → 200 under a `web` token | server | `app/src-tauri/tests/standalone_lifecycle.rs` |

## 7. Package and manifest

The manifest is `manifest.json` at the root of the archive, and the same JSON plus `archive` and `signature` beside the archive. Fields the app reads (`package::Manifest`):

| Field | Value |
|---|---|
| `name` | `<slug>-standalone` (`slug` from `brand.json`) — otherwise `NOT_A_PACKAGE` |
| `version` | semver |
| `platform`, `arch` | `darwin` or `windows`; `arm64` or `x64` — must be this computer's |
| `runContract` | `1` — otherwise `CONTRACT_UNSUPPORTED` |
| `appVersionRange` | space-separated comparators, e.g. `>=0.1.0 <1.0.0`; the app's version must be in it |
| `entry` | `{ node, script }`, relative paths inside the package |
| `archive` | beside the archive only: `{ file, sha256, size, unpackedSize }`; `file` is a plain file name |
| `signature` | what `tauri signer sign` writes for the archive; `null` when unsigned |
| `notes` | optional changelog, `[{ version, ko, en }]`, only shown |

The app checks (**app**, `package.rs`, `release.rs`):
- Compatibility (name, platform, arch, `runContract`, `appVersionRange`) before an install and again before every start.
- From a release: the manifest is fetched as `https://github.com/<standaloneRepo>/releases/latest/download/standalone-<platform>-<arch>.json` (at most 64 KB), then `archive.file` from the same place (at most 512 MB and never more than `size`). Only https to GitHub, redirects included.
- `size` and `sha256` of the archive; from a release, a signature that verifies against the app's updater public key. An unsigned package installs only from a file, in a debug build.
- No version below the installed one, below the highest a release ever installed on this computer, or below `app/standalone-floor.json` at build time.
- Unpacking into a staging folder: no entry may leave it, no extended attributes. The inner `manifest.json` must agree with the outer one (name, version, platform, arch, `runContract`, `appVersionRange`), and both entry files must exist. Then the folder is swapped in whole.

The sample's builder is `server/scripts/build-package.sh` (a pinned Node, `server/`, `brand.json`, `web/dist` if built), and `server/scripts/run-package.mjs` runs a built package against the contract.
A fork that replaces `server/` writes its own builder that produces the same files, and checks its package with the app's test:

```bash
cd app/src-tauri
STANDALONE_TEST_PKG=<builder output folder> cargo test --features servers,standalone --test integration standalone_lifecycle::
```

That test verifies, installs and starts the package (it needs the fixed-name manifest in that folder) and calls `GET /api/health`.
