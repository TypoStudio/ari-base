use super::environment::credential_key;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use url::{Host, Url};

/// This is the plan's optional Runner.account field, independent of either runner variant.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountOptions {
    pub managed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Tools>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prices: BTreeMap<String, Price>,
}

/// The account's tools switch: the same type a page sends in `RunnerSpec.tools` (one vocabulary).
pub use crate::runtime::protocol::ToolsSwitch as Tools;

/// USD per million tokens, entered by the user. No built-in prices.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Price {
    pub in_per_m_tok: f64,
    pub out_per_m_tok: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BillingKind {
    Subscription,
    Metered,
    Local,
}

/// Credential presence is supplied by the registry; no secret value is needed here.
pub enum BillingInput<'a> {
    Cli { env_keys: &'a [&'a str] },
    Http { endpoint: &'a str, has_key: bool },
}

pub fn billing_kind(input: BillingInput<'_>) -> Result<BillingKind, &'static str> {
    match input {
        BillingInput::Cli { env_keys } => Ok(if env_keys.iter().any(|k| credential_key(k)) {
            BillingKind::Metered
        } else {
            BillingKind::Subscription
        }),
        BillingInput::Http { endpoint, has_key } => {
            let url = Url::parse(endpoint).map_err(|_| "invalid HTTP endpoint")?;
            if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
                return Err("invalid HTTP endpoint");
            }
            if has_key {
                return Ok(BillingKind::Metered);
            }
            let local = match url.host() {
                Some(Host::Ipv4(ip)) => ip.is_loopback(),
                Some(Host::Ipv6(ip)) => ip.is_loopback(),
                Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
                None => false,
            };
            // The plan does not classify a remote HTTP endpoint without a key. Fail closed.
            if local {
                Ok(BillingKind::Local)
            } else {
                Err("remote HTTP account needs a key")
            }
        }
    }
}
