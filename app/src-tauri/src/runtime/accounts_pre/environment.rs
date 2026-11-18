use super::model::BillingKind;
use std::collections::BTreeMap;

pub type Environment = BTreeMap<String, String>;

pub const SUBSCRIPTION_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CODEX_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

pub fn credential_key(key: &str) -> bool {
    let k = key.trim().to_ascii_uppercase();
    k.ends_with("_API_KEY") || k.ends_with("_AUTH_TOKEN") || k.ends_with("_API_TOKEN")
}

/// Additional refusal layer; P4 must still apply runners::classify_env_key's existing policy.
pub fn refused_key(key: &str, managed: bool) -> bool {
    let k = key.trim().to_ascii_uppercase();
    if key != key.trim()
        || key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return true;
    }
    matches!(
        k.as_str(),
        "HOME"
            | "USERPROFILE"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "CLAUDE_CONFIG_DIR"
            | "CODEX_HOME"
            | "CURSOR_CONFIG_DIR"
            | "GOOSE_PATH_ROOT"
            | "COPILOT_HOME"
    ) || k.starts_with("XDG_")
        || k.starts_with("OPENCODE_")
        || ((k.starts_with("GEMINI_") || k.starts_with("QWEN_")) && !credential_key(&k))
        || (managed
            && (k.ends_with("_BASE_URL")
                || matches!(
                    k.as_str(),
                    "HTTP_PROXY"
                        | "HTTPS_PROXY"
                        | "ALL_PROXY"
                        | "NO_PROXY"
                        | "NODE_EXTRA_CA_CERTS"
                        | "SSL_CERT_FILE"
                        | "SSL_CERT_DIR"
                        | "CODEX_CA_CERTIFICATE"
                )))
}

/// Returns names only for logging; secret values must never enter diagnostics.
pub fn sanitize(env: &Environment, managed: bool) -> (Environment, Vec<String>) {
    let mut clean = Environment::new();
    let mut removed = Vec::new();
    for (key, value) in env {
        if refused_key(key, managed) || value.contains('\0') {
            removed.push(key.clone());
        } else {
            clean.insert(key.clone(), value.clone());
        }
    }
    (clean, removed)
}

/// Complete child map: caller must use env_clear(), then this map. Trusted pins are applied last.
/// Ambient HOME/config roots are retained for unmanaged CLIs; page-supplied roots never are.
pub fn child_environment(
    inherited: &Environment,
    runner: &Environment,
    billing: BillingKind,
    managed_pins: Option<&Environment>,
) -> Environment {
    let managed = managed_pins.is_some();
    let mut env = if managed {
        sanitize(inherited, true).0
    } else {
        inherited.clone()
    };
    env.extend(sanitize(runner, managed).0);
    if billing == BillingKind::Subscription {
        env.retain(|key, _| !SUBSCRIPTION_KEYS.contains(&key.to_ascii_uppercase().as_str()));
    }
    if let Some(pins) = managed_pins {
        env.extend(pins.clone());
    }
    env
}
