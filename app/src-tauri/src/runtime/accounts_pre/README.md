# P4 account primitives (not wired into launches)

Verified 2026-11-18 on macOS. This module depends on data, the filesystem and existing
crates only. It imports no runner registry, session, conversation, protocol, storage or
keychain code. It starts no process and never reads a CLI credential's contents.

## Integration contract

`AccountId` mirrors P3's `RunnerId`: `[A-Za-z0-9_-]{1,128}`, case-sensitive, including
serde validation. `AccountOptions` is exactly the optional `account` object in plan
§5.1. `BillingInput` takes a transport, endpoint and credential presence/names from
the registry; no credential value is needed. `Metered` means pay-per-use. A remote
HTTP endpoint without a key has no billing rule in the plan and returns an error.

`prepare(data, id, provider, deny)` requires an existing app-owned absolute data
directory. Its ancestors must not be symlinks. On macOS the caller should obtain
the actual application-data path, not a symlink alias. Pass workspace, scratch and
temporary roots in `deny`; tests substitute fixture roots. Missing deny paths and
aliases are checked too. No production path or real home is guessed by this module.

The account directory is `accounts/<first 32 lowercase hex of SHA-256(id)>` under
data. Case variants hash independently, so filesystem case folding cannot merge
their spelling. A 128-bit digest is not mathematically collision-free: `.account-id`
stores the validated identity and a mismatch refuses preparation before rewriting
templates. Tests simulate that collision instead of claiming to prove SHA-256 injective.

Unix operations are descriptor-relative and use `O_NOFOLLOW`; directories are 0700,
files 0600. Descendant symlinks, multiply-linked files, wrong owners, special files
and nesting beyond 64 levels fail closed. Templates use exclusive temporary files
and atomic rename. Unknown files are removed, not imported. Opaque auth files are
checked as filesystem objects but never parsed. No account removal API is provided.

Hold a per-account lock and call `prepare` immediately before **every** launch,
including sign-in and probes. Any error means do not spawn. Apply the returned pins
last with `child_environment`, using `Command::env_clear()` before the complete
map; otherwise removed inherited keys would leak back in. Its `managed_pins` input
is app-owned, never a page field. Retain the existing runner environment policy as
well: this module adds refusals, it does not approve arbitrary executable env keys.
Unknown inherited names for unmanaged runners are deliberately preserved.

`PreparedAccount::launch_flags()` requires Claude's strict MCP flag. Codex's returned
`CODEX_HOME` is for account login only: `requires_session_home()` is true. P4 lane H
must create a fresh per-session home, write `CODEX_CONFIG` plus only its MCP entry,
and link `auth.json` to this account, never an ambient home. Gemini's ACP launch
must likewise carry only that session's MCP entry. These are integration requirements,
not properties established by compiling this unused module. Workspace/system policies
and concurrent writes by a running same-user process are outside this directory boundary.

## CLI verification and template policy

All three installed binaries were invoked only with `--help` and `--version`, with
empty temporary homes and no inherited credentials. All returned exit 0. Help can
verify flags and versions; it does not prove token storage or multi-login behavior.

### Claude Code 2.1.325

[Directory documentation](https://code.claude.com/docs/en/claude-directory) confirms
`CLAUDE_CONFIG_DIR` moves user configuration and `.claude.json`.
[Authentication documentation](https://code.claude.com/docs/en/authentication)
confirms a directory-specific macOS Keychain entry, plus a `.credentials.json`
fallback when Keychain storage fails. That macOS fallback is an addition to the
plan's Linux/Windows description. Keyless Console profiles are shared outside this
directory; they do not provide per-account isolation. No Keychain operation was run.

Each preparation replaces `settings.json` with `{}`. It removes hooks, helpers,
permissions, status-line commands, env settings, memory files and all extension
folders by removing everything except `.account-id`, `.claude.json`,
`.credentials.json`, `history.jsonl` and `projects/` transcript data. Only `.jsonl`
files survive inside transcript trees; planted memory/settings files do not.
The opaque `.claude.json` requires `--strict-mcp-config`, verified in local help.
[Environment documentation](https://code.claude.com/docs/en/env-vars) confirms
the config variable and the precedence risk of a stray API key.

### Codex 0.160.0

[Advanced configuration](https://learn.chatgpt.com/docs/config-file/config-advanced)
confirms `CODEX_HOME`, config, history, hooks and profile files.
[Authentication](https://learn.chatgpt.com/docs/auth) confirms
`cli_auth_credentials_store = "file"` uses `CODEX_HOME/auth.json`; enterprise
requirements can override the selected credential store. Current docs also name
`CODEX_CA_CERTIFICATE`, absent from the plan, so managed environments refuse it in
addition to the plan's interception list. No login or credential status was queried.

The template is only `cli_auth_credentials_store = "file"`. Everything else is
removed except `.account-id`, `auth.json`, `history.jsonl`, and `.jsonl` transcripts
under `sessions/` and `archived_sessions/`. Local help confirms config overrides,
`$CODEX_HOME/<name>.config.toml` profile layering and hook-trust flags. Help does not
independently establish credential storage or the account/session link behavior.

### Gemini CLI 0.58.0

[Configuration](https://geminicli.com/docs/reference/configuration/) and
[enterprise documentation](https://geminicli.com/docs/cli/enterprise.md) confirm
`GEMINI_CLI_HOME` is the parent of `.gemini`, not `.gemini` itself; they document
`security.auth.selectedType` and `advanced.ignoreLocalEnv`.
Current [paths source](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/utils/paths.ts)
and [storage source](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/config/storage.ts)
confirm that layout. The latter redirects some runtime state to `.cache/.gemini`
under a Seatbelt sandbox; this module targets the plan's ordinary ACP launch.

[OAuth source](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/code_assist/oauth2.ts),
[token-store constants](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/mcp/token-storage/index.ts)
and [OAuth storage](https://github.com/google-gemini/gemini-cli/blob/main/packages/core/src/code_assist/oauth-credential-storage.ts)
identify the formerly unconfirmed switch: `GEMINI_FORCE_ENCRYPTED_FILE_STORAGE`.
The alternative store uses a fixed service/account identity. The `GEMINI_*` refusal
removes the switch, so managed launches do not opt into that shared storage.

Only `.gemini/oauth_creds.json` and `.gemini/google_accounts.json` are preserved
opaque. Settings are reduced to a recognized `security.auth.selectedType` leaf;
everything else is replaced with `advanced.ignoreLocalEnv: true`. Missing, malformed,
oversized or unreadable settings fall back to that template. All unlisted files and
folders, including `.env`, commands, extensions, policies and caches, are removed.
Local help confirms ACP, MCP and hook options, but does not list the root variable.
Storage claims were checked against current vendor source, not a real login.

## Usage and remaining P4 work

`Tokens` counts input/output/cache tokens with checked arithmetic. `UsageTotals`
accumulates independently by validated account ID; subscriptions are excluded as
§5.6 requires. Reported micro-USD cost wins, then the user-supplied model price;
otherwise cost is absent. Zero is known. Invalid prices and overflow fail atomically.
There is no built-in price table. Because the plan has no cache-price fields,
cached requests without reported cost remain unpriced rather than inventing rates.
Partly priced totals expose their known subtotal and unpriced count separately.

P4 still owns registry/schema integration, all spawn sites and launch pins, model
price selection, ledger rows and deduplication, day/model grouping and retention,
role defaults, secrets/keychain, sign-in/status/logout, native-only management,
masked page projections, account removal, and the default-empty managed-login gate.
Live CLI runs and account-isolation acceptance checks have not been performed.
