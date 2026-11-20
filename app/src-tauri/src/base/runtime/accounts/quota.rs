//! Provider-reported subscription windows, never reconstructed from this app's token ledger.
//! Codex: installed CLI's `app-server generate-json-schema` GetAccountRateLimitsResponse and
//! AccountRateLimitsUpdatedNotification. Claude: installed CLI's rate_limit_info/unifiedWindows
//! schema (utilization fractions, Unix reset seconds). No private OAuth endpoints or model prompts.
use crate::runtime::{
    runners::{CliRunner, Runner},
    RuntimeContext,
};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub windows: Vec<Window>,
    pub updated_at: u64,
}
fn cache() -> std::sync::MutexGuard<'static, HashMap<String, Quota>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Quota>>> = OnceLock::new();
    CACHE
        .get_or_init(Default::default)
        .lock()
        .expect("quota cache")
}
fn now() -> u64 {
    crate::transport::wall_clock_ms()
}

fn generations() -> std::sync::MutexGuard<'static, HashMap<String, u64>> {
    static GENERATIONS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    GENERATIONS
        .get_or_init(Default::default)
        .lock()
        .expect("quota generation")
}

/// Authentication changes start a new generation. Old processes retain their launch key and can
/// never repopulate the new identity's snapshot, without reading or hashing credential material.
pub(crate) fn invalidate(id: &str) {
    let mut generations = generations();
    let value = generations.entry(id.into()).or_default();
    *value = value.saturating_add(1);
    drop(generations);
    cache().retain(|key, _| !key.starts_with(&format!("{id}:")));
}

/// Public account identity and auth-directory selection only, never credential values. The same
/// key works for masked runner rows, while another account/config directory cannot reuse it.
pub(crate) fn scope(cli: &CliRunner) -> String {
    let directories: Vec<_> = ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_CLI_HOME"]
        .iter()
        .map(|key| {
            (
                *key,
                cli.env
                    .get(*key)
                    .cloned()
                    .or_else(|| std::env::var(key).ok()),
            )
        })
        .collect();
    let generation = generations().get(&cli.id).copied().unwrap_or_default();
    let identity = json!([
        cli.id,
        cli.r#type,
        cli.binary,
        cli.account_dir,
        super::effective_config_dir(cli),
        directories,
        generation
    ]);
    let digest: String = Sha256::digest(identity.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{}:{digest}", cli.id)
}
fn finite(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
}
fn reset(seconds: &Value) -> Option<u64> {
    seconds.as_u64()?.checked_mul(1000)
}
fn window(
    label: String,
    used: Option<f64>,
    remaining: Option<f64>,
    resets_at: Option<u64>,
) -> Option<Window> {
    if used.is_none() && remaining.is_none() {
        return None;
    }
    Some(Window {
        label,
        used_percent: used,
        remaining_percent: remaining,
        resets_at,
    })
}
fn period(value: &Value, fallback: &str) -> String {
    match value.as_u64().filter(|v| *v > 0) {
        Some(mins) if mins % 1440 == 0 => format!("{}d", mins / 1440),
        Some(mins) if mins % 60 == 0 => format!("{}h", mins / 60),
        Some(mins) => format!("{mins} min"),
        None => fallback.into(),
    }
}
fn codex_bucket(bucket: &Value, fallback: &str) -> Vec<Window> {
    let name = bucket["limitName"]
        .as_str()
        .or_else(|| bucket["limitId"].as_str())
        .unwrap_or(fallback);
    let mut windows = Vec::new();
    for (key, label) in [("primary", "Primary"), ("secondary", "Secondary")] {
        let value = &bucket[key];
        let used = finite(&value["usedPercent"]);
        let label = format!("{} · {}", name, period(&value["windowDurationMins"], label));
        if let Some(w) = window(
            label,
            used,
            used.map(|v| (100.0 - v).max(0.0)),
            reset(&value["resetsAt"]),
        ) {
            windows.push(w);
        }
    }
    let individual = &bucket["individualLimit"];
    let remaining = finite(&individual["remainingPercent"]).filter(|v| *v <= 100.0);
    if let Some(w) = window(
        format!("{name} · Individual limit"),
        remaining.map(|v| 100.0 - v),
        remaining,
        reset(&individual["resetsAt"]),
    ) {
        windows.push(w);
    }
    windows
}
fn codex_windows(value: &Value) -> Vec<Window> {
    if let Some(buckets) = value["rateLimitsByLimitId"]
        .as_object()
        .filter(|b| !b.is_empty())
    {
        let mut names: Vec<_> = buckets.keys().collect();
        names.sort();
        names
            .into_iter()
            .flat_map(|name| codex_bucket(&buckets[name], name))
            .collect()
    } else {
        codex_bucket(value.get("rateLimits").unwrap_or(value), "Codex")
    }
}
fn claude_windows(info: &Value) -> Vec<Window> {
    let mut windows = Vec::new();
    if let Some(unified) = info["unifiedWindows"].as_object() {
        for (key, value) in unified {
            let label = match key.as_str() {
                "five_hour" => "5h",
                "seven_day" => "7d",
                "seven_day_overage_included" => "7d · Overage included",
                other => other,
            };
            let used = finite(&value["utilization"])
                .map(|v| v * 100.0)
                .filter(|v| v.is_finite());
            if let Some(w) = window(
                label.into(),
                used,
                used.map(|v| (100.0 - v).max(0.0)),
                reset(&value["resetsAt"]),
            ) {
                windows.push(w);
            }
        }
    }
    if windows.is_empty() {
        if let Some(kind) = info["rateLimitType"].as_str() {
            let label = match kind {
                "five_hour" => "5h",
                "seven_day" => "7d",
                other => other,
            };
            let used = finite(&info["utilization"])
                .map(|v| v * 100.0)
                .filter(|v| v.is_finite());
            if let Some(w) = window(
                label.into(),
                used,
                used.map(|v| (100.0 - v).max(0.0)),
                reset(&info["resetsAt"]),
            ) {
                windows.push(w);
            }
        }
    }
    windows
}
fn put(key: &str, windows: Vec<Window>, merge: bool) {
    if windows.is_empty() {
        return;
    }
    let mut cache = cache();
    let quota = cache.entry(key.into()).or_insert_with(|| Quota {
        windows: vec![],
        updated_at: now(),
    });
    if !merge {
        quota.windows.clear();
    }
    for window in windows {
        if let Some(existing) = quota.windows.iter_mut().find(|w| w.label == window.label) {
            *existing = window;
        } else {
            quota.windows.push(window);
        }
    }
    quota.updated_at = now();
}

/// Called from the reader with the scope captured at process launch, so a later settings edit
/// cannot attribute an old process's quota update to a new authentication directory.
pub(crate) fn observe(key: &str, protocol: &str, value: &Value) {
    if protocol == "stream-json" && value["type"] == "rate_limit_event" {
        put(key, claude_windows(&value["rate_limit_info"]), true);
    } else if protocol == "app-server" && value["method"] == "account/rateLimits/updated" {
        put(key, codex_windows(&value["params"]), true);
    }
}

pub fn snapshot(runner: &Runner) -> Option<Quota> {
    let Runner::Cli(cli) = runner else {
        return None;
    };
    let keys: Vec<_> = cli.env.keys().map(String::as_str).collect();
    if super::model::billing_kind(super::model::BillingInput::Cli { env_keys: &keys })
        != Ok(super::model::BillingKind::Subscription)
    {
        return None;
    }
    let mut quota = cache().get(&scope(cli))?.clone();
    let now = now();
    quota.windows.retain(|w| match w.resets_at {
        Some(reset) => reset > now,
        None => now.saturating_sub(quota.updated_at) < 300_000,
    });
    (!quota.windows.is_empty()).then_some(quota)
}

/// Reads the configured CLI's own account without starting a thread or spending model tokens.
/// Claude's stream values remain available; there is no supported no-prompt query used here.
pub async fn refresh(ctx: &dyn RuntimeContext, id: &str) {
    let Ok(Runner::Cli(cli)) = crate::runtime::runners::find(ctx, id).await else {
        return;
    };
    if cli.r#type != "codex" {
        return;
    }
    let key = scope(&cli);
    let request = json!({"id":901,"method":"account/rateLimits/read","params":{}});
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::runtime::runners::ask_codex_value(&cli, request, 901),
    )
    .await
    .ok()
    .flatten();
    match result {
        Some(value) => {
            cache().remove(&key);
            put(&key, codex_windows(&value), false);
        }
        None => {
            cache().remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cli(id: &str, kind: &str) -> CliRunner {
        CliRunner {
            id: id.into(),
            r#type: kind.into(),
            name: "test".into(),
            binary: "/test/cli".into(),
            ..Default::default()
        }
    }

    #[test]
    fn codex_reports_real_windows_and_unknown_is_absent_rather_than_zero() {
        let windows = codex_windows(
            &json!({"rateLimits":{"primary":{"usedPercent":0,"windowDurationMins":300,"resetsAt":2000000000},"secondary":{"usedPercent":72,"windowDurationMins":10080,"resetsAt":2000500000}}}),
        );
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "Codex · 5h");
        assert_eq!(windows[0].used_percent, Some(0.0));
        assert_eq!(windows[0].remaining_percent, Some(100.0));
        assert_eq!(windows[0].resets_at, Some(2_000_000_000_000));
        assert_eq!(windows[1].remaining_percent, Some(28.0));
        assert!(codex_windows(
            &json!({"rateLimits":{"primary":{"usedPercent":null},"secondary":{"usedPercent":-1}}})
        )
        .is_empty());
    }

    #[test]
    fn codex_preserves_multiple_buckets_and_individual_limits_without_inventing_credit_usage() {
        let windows = codex_windows(&json!({"rateLimitsByLimitId":{
            "codex":{"limitName":"Included","primary":{"usedPercent":33,"windowDurationMins":300}},
            "review":{"limitName":"Review","primary":{"usedPercent":50,"windowDurationMins":10080},"individualLimit":{"remainingPercent":25,"resetsAt":2000000000}}
        }}));
        assert_eq!(windows.len(), 3);
        assert!(windows
            .iter()
            .any(|w| w.label == "Review · Individual limit" && w.used_percent == Some(75.0)));
        assert!(codex_windows(
            &json!({"rateLimits":{"credits":{"hasCredits":true,"balance":"10","unlimited":false}}})
        )
        .is_empty());
    }

    #[test]
    fn claude_stream_windows_use_fractional_utilization_and_preserve_reported_overages() {
        let windows = claude_windows(
            &json!({"unifiedWindows":{"five_hour":{"utilization":0.25,"resetsAt":2000000000},"seven_day":{"utilization":1.1,"resetsAt":2000500000}}}),
        );
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].used_percent, Some(25.0));
        assert_eq!(windows[0].remaining_percent, Some(75.0));
        assert!(windows[1].used_percent.unwrap() > 100.0);
        assert_eq!(windows[1].remaining_percent, Some(0.0));
        assert!(claude_windows(&json!({"status":"allowed"})).is_empty());
    }

    #[test]
    fn a_new_auth_generation_never_accepts_old_process_quota_events() {
        let account = cli("quota_generation_test", "claude");
        let old = scope(&account);
        let event = json!({"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"utilization":0.5,"resetsAt":2000000000}}}});
        assert!(snapshot(&Runner::Cli(account.clone())).is_none());
        observe(&old, "stream-json", &event);
        assert!(snapshot(&Runner::Cli(account.clone())).is_some());
        invalidate(&account.id);
        observe(&old, "stream-json", &event);
        assert!(snapshot(&Runner::Cli(account.clone())).is_none());
        observe(&scope(&account), "stream-json", &event);
        assert!(snapshot(&Runner::Cli(account)).is_some());
    }

    #[test]
    fn auth_directories_are_isolated_and_expired_windows_are_not_shown() {
        let mut account = cli("quota_isolation_test", "claude");
        account.account_dir = Some("/isolated/first".into());
        let key = scope(&account);
        put(
            &key,
            vec![Window {
                label: "5h".into(),
                used_percent: Some(20.0),
                remaining_percent: Some(80.0),
                resets_at: Some(now() + 10_000),
            }],
            false,
        );
        assert!(snapshot(&Runner::Cli(account.clone())).is_some());
        account.account_dir = Some("/isolated/second".into());
        assert!(snapshot(&Runner::Cli(account.clone())).is_none());
        put(
            &scope(&account),
            vec![Window {
                label: "5h".into(),
                used_percent: Some(20.0),
                remaining_percent: Some(80.0),
                resets_at: Some(now() - 1),
            }],
            false,
        );
        assert!(snapshot(&Runner::Cli(account)).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settings_read_codex_limits_without_starting_a_thread_or_sending_a_prompt() {
        use std::os::unix::fs::PermissionsExt;
        let ctx = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("codex");
        let log = dir.path().join("requests");
        let script=format!("#!/bin/sh\nwhile IFS= read -r line; do\nprintf '%s\\n' \"$line\" >> '{}'\ncase \"$line\" in\n*'account/rateLimits/read'*) printf '%s\\n' '{{\"id\":901,\"result\":{{\"rateLimits\":{{\"primary\":{{\"usedPercent\":12,\"windowDurationMins\":300,\"resetsAt\":2000000000}}}}}}}}' ;;\nesac\ndone\n",log.display());
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut account = cli("quota_fake_codex", "codex");
        account.binary = binary.to_string_lossy().into_owned();
        crate::runtime::runners::save(&ctx, &[Runner::Cli(account.clone())])
            .await
            .unwrap();
        refresh(&ctx, &account.id).await;
        let quota = snapshot(&Runner::Cli(account)).expect("provider limits");
        assert_eq!(quota.windows[0].used_percent, Some(12.0));
        let requests = std::fs::read_to_string(log).unwrap();
        assert!(requests.contains("account/rateLimits/read"));
        assert!(!requests.contains("thread/start") && !requests.contains("turn/start"));
    }
}
