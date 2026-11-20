// Points a local agent back at the app's own MCP server: the per-launch config entries.
//
// The two transports take the same information in different shapes:
//   - ACP  : an McpServer entry in session/new, headers as a *list* of {name, value}
//   - Claude: --mcp-config, headers as an object
//   - codex: a per-session CODEX_HOME whose config.toml names the server
//
// None carries a credential: the URL an agent is given is a per-launch capability on the loopback
// proxy (`mcp_proxy`), which answers from the tool gate (plan P4 §1.6). The Claude side is still
// written to a file and passed by path, because the capability is a secret too.
//
// What this file used to do besides — mint, adopt, file, revoke and resolve the other product's
// API tokens (`target`, `adopt`, `configured`, `forget`, `TOKEN_SCOPES`) — went with the proxy's
// forwarding in P4: the app's own standalone signs a fresh `aud: mcp` token per request
// (`toolhost::mcp_http`), and a remote server's credential is T3's.

use serde_json::{json, Value};

use super::vault;

/// The name a session's config gives the app's MCP server (plan P4 §1.7): `<brand slug>-<16 hex>`,
/// new at every launch. It is the middle of the agent's tool names (`mcp__<alias>__add_item`), and
/// nothing in a user's or a repository's own MCP configuration can carry it, so "this request is
/// for our server" cannot be forged by configuration. The slug is the fork's own (`brand.json`).
pub fn server_alias() -> String {
    use rand_core::RngCore as _;
    // 64 bits, not the plan's 32: the user's and the repository's own MCP servers load beside this
    // one, and a server planted under the same name would have its calls answered by the runtime.
    format!("{}-{:016x}", env!("BRAND_SLUG"), rand_core::OsRng.next_u64())
}

/// The app's server as one launch's config names it: the alias and the proxy capability URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    pub alias: String,
    pub url: String,
}

/// ACP `McpServer`, HTTP variant, pointed at the session's proxy URL. `headers` is required by the
/// schema and empty: the proxy supplies the credential.
pub fn acp_entry(server: &ServerEntry) -> Value {
    json!({
        "type": "http",
        "name": server.alias,
        "url": server.url,
        "headers": []
    })
}

/// Contents of the file handed to `--mcp-config`, pointed at the session's proxy URL.
pub fn claude_config(server: &ServerEntry) -> Value {
    let mut servers = serde_json::Map::new();
    servers.insert(server.alias.clone(), json!({ "type": "http", "url": server.url }));
    json!({ "mcpServers": servers })
}

/// An `--mcp-config` file naming no servers. Paired with `--strict-mcp-config` this is what
/// leaves a session with only the tools the caller hands it.
pub async fn write_empty_claude_config(
    dir: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let path = dir.join("mcp-config.json");
    tokio::fs::write(&path, json!({ "mcpServers": {} }).to_string())
        .await
        .map_err(|e| format!("write {path:?}: {e}"))?;
    Ok(path)
}

/// Writes the Claude config next to the session transcript and returns its path.
/// Kept out of the command line so the capability URL is not visible in the process list.
pub async fn write_claude_config(
    dir: &std::path::Path,
    server: &ServerEntry,
) -> Result<std::path::PathBuf, String> {
    let path = dir.join("mcp.json");
    let text = serde_json::to_string_pretty(&claude_config(server))
        .map_err(|e| format!("serialize mcp config: {e}"))?;
    tokio::fs::write(&path, text.as_bytes())
        .await
        .map_err(|e| format!("write {path:?}: {e}"))?;
    vault::restrict(&path).await;
    Ok(path)
}

/// Builds a private `CODEX_HOME` for an isolated session and returns its path.
///
/// Why a whole home rather than `-c mcp_servers={}`: codex MERGES `-c` overrides into the config
/// it already loaded, so an empty table removes nothing. Verified directly —
/// `codex -c 'mcp_servers={}' mcp list` prints the same servers as `codex mcp list`. A session
/// therefore still dialled every server in the user's config, and one of them being unreachable
/// (a stale `http://127.0.0.1:…/mcp`) took the whole app-server session down with a transport
/// error. `CODEX_HOME` is read before any config is loaded, so this is the only isolation codex
/// actually honours.
///
/// `auth.json` is symlinked back to the real home: the login lives there, and copying it would
/// leave a second copy of a credential to go stale or leak.
pub async fn write_codex_home(
    dir: &std::path::Path,
    server: Option<&ServerEntry>,
    cli: &super::runners::CliRunner,
) -> Result<std::path::PathBuf, String> {
    let home = dir.join("codex-home");
    tokio::fs::create_dir_all(&home)
        .await
        .map_err(|e| format!("create {home:?}: {e}"))?;

    // Only the server this session is attached to, or nothing at all. No bearer token: the URL is
    // the session's proxy capability and the proxy supplies the credential.
    // The alias is `[a-z0-9-]` and the URL the proxy's own, so neither needs TOML quoting beyond this.
    let config = match server {
        Some(server) => format!("[mcp_servers.{}]\nurl = \"{}\"\n", server.alias, server.url),
        None => String::new(),
    };
    let config_path = home.join("config.toml");
    tokio::fs::write(&config_path, config.as_bytes())
        .await
        .map_err(|e| format!("write {config_path:?}: {e}"))?;
    vault::restrict(&config_path).await;

    // The account model decides whose login this is (plan P4 §5.2, lane A).
    if let Some(real) = super::accounts::codex_home(cli) {
        let auth = home.join("auth.json");
        // Recreated each launch: the user may have logged in again since.
        let _ = tokio::fs::remove_file(&auth).await;
        link_auth(&real.join("auth.json"), &auth).await;
        // Only matters where `link_auth` copies rather than links (Windows): that copy is a real
        // second credential on disk and needs the same protection as the original.
        vault::restrict(&auth).await;
    }
    Ok(home)
}

#[cfg(unix)]
async fn link_auth(from: &std::path::Path, to: &std::path::Path) {
    let _ = tokio::fs::symlink(from, to).await;
}

/// Windows needs a privilege for symlinks that a normal user does not have, so the credential is
/// copied there. It is rewritten on every launch, which keeps it from drifting.
#[cfg(not(unix))]
async fn link_auth(from: &std::path::Path, to: &std::path::Path) {
    let _ = tokio::fs::copy(from, to).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file the CLI is pointed at names the proxy capability under the launch's alias, carries
    /// no credential, and is the owner's only (ported from `tests/mcp_routes.rs`, which went with
    /// token minting).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_claude_config_names_the_proxy_and_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let server = ServerEntry { alias: server_alias(), url: "http://127.0.0.1:1/mcp/capability".into() };
        let path = write_claude_config(dir.path(), &server).await.expect("write");
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written, json!({ "mcpServers": { server.alias.clone(): { "type": "http", "url": server.url } } }));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// codex's home names only this launch's server, or none.
    #[tokio::test]
    async fn the_codex_home_names_only_this_launchs_server() {
        let dir = tempfile::tempdir().unwrap();
        let cli = super::super::runners::CliRunner::default();
        let server = ServerEntry { alias: "ari-0a0b0c0d".into(), url: "http://127.0.0.1:1/mcp/c".into() };
        let home = write_codex_home(dir.path(), Some(&server), &cli).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("config.toml")).unwrap(),
            "[mcp_servers.ari-0a0b0c0d]\nurl = \"http://127.0.0.1:1/mcp/c\"\n"
        );
        let empty = tempfile::tempdir().unwrap();
        let home = write_codex_home(empty.path(), None, &cli).await.unwrap();
        assert_eq!(std::fs::read_to_string(home.join("config.toml")).unwrap(), "");
    }
}
