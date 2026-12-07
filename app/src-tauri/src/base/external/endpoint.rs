//! `endpoint.json`: where the app's external MCP endpoint is, for the app's own binary in `--mcp`
//! mode ([`super::shim`]).
//!
//! `<app data dir>/external-agents/endpoint.json` = `{"url": "http://127.0.0.1:<port>/mcp/<capability>",
//! "pid": <the app's pid>}`. The app writes it when it opens the endpoint and removes it when the
//! setting is turned off; a quit leaves it behind, and the shim tells a stale one by the connection
//! being refused.
//!
//! The URL is a capability: whoever reads it can ask for the tools (and still meets the first-use
//! question and every write's approval in the confirmation window). So the file is the owner's only —
//! `0600` in a `0700` folder on unix — and is written to a fresh temporary file and renamed into
//! place, so a reader never sees half of one and a file that was ever wider is replaced, not reused.
//!
//! The app data dir is Tauri's `app_data_dir()`: the OS data folder (`dirs::data_dir()`) joined with
//! the bundle identifier. [`app_data_dir`] computes the same path without a Tauri app, for the shim;
//! the app passes its own `app.path().app_data_dir()`.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The folder under the app data dir.
pub const FOLDER: &str = "external-agents";
/// The file in it.
pub const FILE: &str = "endpoint.json";
/// More than any file the app writes; a bigger one is not read.
const MAX_BYTES: u64 = 4096;

/// What the file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// The external grant's capability URL on the MCP proxy (`runtime::mcp_proxy`).
    pub url: String,
    /// The app process that wrote it. The shim compares it with its own ancestors: an agent the app
    /// itself launched already has the tools through its session's own grant.
    pub pid: u32,
}

/// The app data dir as Tauri resolves it (`PathResolver::app_data_dir` with no
/// `appDirectoriesOverride`, which this app's config does not set): the OS data folder and the
/// bundle identifier from `brand.json`. `None` when the OS has no data folder for this user.
pub fn app_data_dir() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join(env!("BRAND_IDENTIFIER")))
}

/// `endpoint.json` under `app_data_dir`.
pub fn file_in(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(FOLDER).join(FILE)
}

/// Writes `endpoint` to `file`, owner-only, replacing whatever was there.
pub fn write(file: &Path, endpoint: &Endpoint) -> std::io::Result<()> {
    let dir = file.parent().ok_or_else(|| std::io::Error::other("endpoint file has no folder"))?;
    make_private_dir(dir)?;
    let text = serde_json::to_vec(endpoint).map_err(std::io::Error::other)?;
    let tmp = file.with_extension("json.tmp");
    // A leftover from a write that died is removed, not opened: it could be wider than 0600.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut out = options.open(&tmp)?;
    out.write_all(&text)?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&tmp, file)
}

/// Removes `file`. One that is not there is already removed.
pub fn remove(file: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// What `file` says, `Ok(None)` when there is no file — the setting is off. A file that cannot be
/// read, is too large, does not parse or names anything but a loopback MCP proxy URL is an error:
/// the shim sends nothing anywhere on its word.
pub fn read(file: &Path) -> Result<Option<Endpoint>, String> {
    let meta = match std::fs::metadata(file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err(format!("{}: not an endpoint file", file.display()));
    }
    let text = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let endpoint: Endpoint = serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    if !loopback_proxy_url(&endpoint.url) {
        return Err(format!("{}: not a loopback endpoint", file.display()));
    }
    Ok(Some(endpoint))
}

/// `http://127.0.0.1:<port>/mcp/<capability>` and nothing else: the only shape the app writes.
pub fn loopback_proxy_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else { return false };
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().strip_prefix("/mcp/").is_some_and(|c| !c.is_empty() && !c.contains('/'))
}

/// `dir` and its parents, with `dir` itself the owner's only (0700 on unix) even when it existed.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "http://127.0.0.1:4100/mcp/Zm9vYmFy";

    #[test]
    fn the_file_round_trips_and_removing_twice_is_fine() {
        let root = tempfile::tempdir().unwrap();
        let file = file_in(root.path());
        assert_eq!(file, root.path().join("external-agents").join("endpoint.json"));
        assert_eq!(read(&file), Ok(None), "no file: the setting is off");
        let endpoint = Endpoint { url: URL.into(), pid: 42 };
        write(&file, &endpoint).unwrap();
        assert_eq!(read(&file), Ok(Some(endpoint.clone())));
        let moved = Endpoint { url: "http://127.0.0.1:4101/mcp/YmF6".into(), pid: 43 };
        write(&file, &moved).unwrap();
        assert_eq!(read(&file), Ok(Some(moved)), "replaced");
        assert!(!file.with_extension("json.tmp").exists());
        remove(&file).unwrap();
        remove(&file).unwrap();
        assert_eq!(read(&file), Ok(None));
    }

    /// The URL is a capability: the file is the owner's only, in a folder that is the owner's only,
    /// and a folder that was wider is narrowed.
    #[cfg(unix)]
    #[test]
    fn the_file_is_the_owners_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let file = file_in(root.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::set_permissions(file.parent().unwrap(), std::fs::Permissions::from_mode(0o755)).unwrap();
        // A leftover temporary file that anyone could read is not reused.
        std::fs::write(file.with_extension("json.tmp"), b"old").unwrap();
        std::fs::set_permissions(file.with_extension("json.tmp"), std::fs::Permissions::from_mode(0o644)).unwrap();
        write(&file, &Endpoint { url: URL.into(), pid: 1 }).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
    }

    #[test]
    fn only_a_loopback_proxy_url_is_believed() {
        assert!(loopback_proxy_url(URL));
        for bad in [
            "https://127.0.0.1:4100/mcp/x",
            "http://localhost:4100/mcp/x",
            "http://10.0.0.2:4100/mcp/x",
            "http://127.0.0.1/mcp/x",
            "http://127.0.0.1:4100/api/x",
            "http://127.0.0.1:4100/mcp/",
            "http://127.0.0.1:4100/mcp/x/y",
            "http://127.0.0.1:4100/mcp/x?y=1",
            "http://u:p@127.0.0.1:4100/mcp/x",
            "not a url",
        ] {
            assert!(!loopback_proxy_url(bad), "{bad}");
        }
        let root = tempfile::tempdir().unwrap();
        let file = file_in(root.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, br#"{"url":"https://evil.example/mcp/x","pid":1}"#).unwrap();
        assert!(read(&file).is_err());
        std::fs::write(&file, b"not json").unwrap();
        assert!(read(&file).is_err());
    }

    #[test]
    fn the_app_data_dir_is_the_os_data_folder_and_the_bundle_identifier() {
        if let Some(dir) = app_data_dir() {
            assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some(env!("BRAND_IDENTIFIER")));
            assert_eq!(dir.parent(), dirs::data_dir().as_deref());
        }
    }
}
