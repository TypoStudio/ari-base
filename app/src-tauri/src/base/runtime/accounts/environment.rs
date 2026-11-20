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

/// Only names impossible in an OS environment are refused. User configuration is passed through.
pub fn refused_key(key: &str, _managed: bool) -> bool {
    key.is_empty() || key.contains('=') || key.contains('\0')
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

/// Complete child map: caller must use env_clear(), then this map. User values are applied last.
pub fn child_environment(
    inherited: &Environment,
    runner: &Environment,
    billing: BillingKind,
    managed_pins: Option<&Environment>,
) -> Environment {
    let mut env = inherited.clone();
    if billing == BillingKind::Subscription {
        env.retain(|key, _| !SUBSCRIPTION_KEYS.contains(&key.to_ascii_uppercase().as_str()));
    }
    if let Some(pins) = managed_pins {
        env.extend(pins.clone());
    }
    // Explicit user choices always win over app defaults, including credentials and config roots.
    env.extend(sanitize(runner, managed_pins.is_some()).0);
    env
}
