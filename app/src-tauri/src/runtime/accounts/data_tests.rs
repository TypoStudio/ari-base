use super::environment::*;
use super::identity::AccountId;
use super::model::*;
use super::usage::*;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
fn id(value: &str) -> AccountId {
    AccountId::parse(value).unwrap()
}
fn env(keys: &[&str]) -> Environment {
    keys.iter()
        .map(|k| ((*k).to_owned(), "fixture-value".to_owned()))
        .collect()
}
fn variants(key: &str) -> Vec<String> {
    vec![
        key.to_owned(),
        key.to_ascii_lowercase(),
        key.chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect(),
    ]
}
fn tokens(input: u64, output: u64) -> Tokens {
    Tokens {
        input,
        output,
        ..Tokens::default()
    }
}

#[test]
fn ids_reject_paths_unicode_empty_and_oversize() {
    for bad in [
        "",
        ".",
        "..",
        "../other",
        "/absolute",
        "a/b",
        "a\\b",
        "C:\\x",
        "a.b",
        "a b",
        "a\n",
        "a\0",
        "ａｃｃ",
        "a∕b",
        "é",
        "e\u{301}",
        "账户",
    ] {
        assert!(AccountId::parse(bad).is_err(), "{bad:?}");
    }
    assert!(AccountId::parse(&"a".repeat(129)).is_err());
    for good in ["a", "A", "0", "_", "-", "account_One-2", &"Z".repeat(128)] {
        assert!(AccountId::parse(good).is_ok());
    }
}

#[test]
fn deserialization_cannot_bypass_id_validation() {
    assert!(serde_json::from_value::<AccountId>(json!("../escape")).is_err());
    assert_eq!(
        serde_json::from_value::<AccountId>(json!("account-1")).unwrap(),
        id("account-1")
    );
}

#[test]
fn digest_is_fixed_and_contained_even_on_case_insensitive_filesystems() {
    let root = Path::new("app-data");
    assert_eq!(
        id("abc").directory_name(),
        "ba7816bf8f01cfea414140de5dae2223"
    );
    let mut folded = BTreeSet::new();
    for value in [
        "a",
        "A",
        "account",
        "Account",
        "ACCOUNT",
        "_",
        "-",
        &"a".repeat(128),
    ] {
        let account = id(value);
        let name = account.directory_name();
        assert_eq!(name.len(), 32);
        assert!(name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(folded.insert(name.to_ascii_lowercase()));
        assert_eq!(
            account.directory(root).parent().unwrap(),
            root.join("accounts")
        );
    }
}

#[test]
fn config_root_variables_are_refused_for_every_runner_case_and_prefix() {
    let keys = [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "CURSOR_CONFIG_DIR",
        "GOOSE_PATH_ROOT",
        "COPILOT_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_NEW_ROOT",
        "XDG_",
        "GEMINI_CLI_HOME",
        "GEMINI_CONFIG_DIR",
        "GEMINI_SYSTEM_MD",
        "GEMINI_NEW_ROOT",
        "GEMINI_",
        "GEMINI_FORCE_ENCRYPTED_FILE_STORAGE",
        "QWEN_HOME",
        "QWEN_NEW_ROOT",
        "QWEN_",
        "OPENCODE_CONFIG",
        "OPENCODE_HOME",
        "OPENCODE_API_KEY",
        "OPENCODE_NEW_ROOT",
        "OPENCODE_",
    ];
    for managed in [false, true] {
        for key in keys {
            for variant in variants(key) {
                assert!(refused_key(&variant, managed), "{variant}");
                let (clean, removed) = sanitize(&env(&[&variant]), managed);
                assert!(clean.is_empty());
                assert_eq!(removed, [variant]);
            }
        }
    }
}

#[test]
fn gemini_and_qwen_credentials_keep_the_plans_exception() {
    for prefix in ["GEMINI", "QWEN"] {
        for suffix in ["API_KEY", "AUTH_TOKEN", "API_TOKEN"] {
            for key in variants(&format!("{prefix}_{suffix}")) {
                for managed in [false, true] {
                    assert!(!refused_key(&key, managed), "{key}");
                }
                assert!(credential_key(&key));
            }
        }
    }
    for near in ["GEMINI_API_KEY_FILE", "QWEN_AUTH_TOKEN_COMMAND"] {
        assert!(refused_key(near, false));
    }
}

#[test]
fn managed_endpoint_and_interception_variables_are_stripped_in_every_case() {
    for key in [
        "ANTHROPIC_BASE_URL",
        "OPENAI_BASE_URL",
        "ANY_NEW_BASE_URL",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "NODE_EXTRA_CA_CERTS",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CODEX_CA_CERTIFICATE",
    ] {
        for variant in variants(key) {
            assert!(refused_key(&variant, true), "{variant}");
            assert!(!refused_key(&variant, false), "{variant}");
            let dirty = env(&[&variant]);
            let child = child_environment(
                &dirty,
                &dirty,
                BillingKind::Metered,
                Some(&Environment::new()),
            );
            assert!(child.is_empty());
        }
    }
}

#[test]
fn invalid_environment_names_and_nul_values_are_stripped() {
    for key in ["", " HOME", "HOME ", "HOME\n", "HＯME", "A=B", "A\0B"] {
        assert!(refused_key(key, false));
    }
    assert!(
        sanitize(&Environment::from([("SAFE".into(), "a\0b".into())]), false)
            .0
            .is_empty()
    );
    for key in [
        "HOMELESS",
        "XDG",
        "MY_CODEX_HOME",
        "ANTHROPIC_BASE_URL_EXTRA",
    ] {
        assert!(!refused_key(key, false));
    }
}

#[test]
fn subscription_accounts_never_inherit_or_receive_a_stray_api_key() {
    for key in SUBSCRIPTION_KEYS {
        for variant in variants(key) {
            let dirty = env(&[&variant]);
            assert!(child_environment(&dirty, &dirty, BillingKind::Subscription, None).is_empty());
            assert_eq!(
                child_environment(&dirty, &dirty, BillingKind::Metered, None),
                dirty
            );
        }
    }
}

#[test]
fn trusted_account_pins_win_and_unmanaged_ambient_config_survives() {
    let dirty = env(&[
        "HOME",
        "CODEX_HOME",
        "XDG_CONFIG_HOME",
        "GEMINI_FORCE_ENCRYPTED_FILE_STORAGE",
    ]);
    let pins = Environment::from([("CODEX_HOME".into(), "managed-account".into())]);
    assert_eq!(
        child_environment(&dirty, &dirty, BillingKind::Subscription, Some(&pins)),
        pins
    );
    assert_eq!(
        child_environment(&dirty, &Environment::new(), BillingKind::Subscription, None),
        dirty
    );
    assert!(
        child_environment(&Environment::new(), &dirty, BillingKind::Subscription, None).is_empty()
    );
}

#[test]
fn billing_is_derived_from_transport_credentials_and_loopback() {
    assert_eq!(
        billing_kind(BillingInput::Cli { env_keys: &[] }),
        Ok(BillingKind::Subscription)
    );
    assert_eq!(
        billing_kind(BillingInput::Cli {
            env_keys: &["anthropic_api_key"]
        }),
        Ok(BillingKind::Metered)
    );
    assert_eq!(
        billing_kind(BillingInput::Cli {
            env_keys: &["CLAUDE_CODE_OAUTH_TOKEN"]
        }),
        Ok(BillingKind::Subscription)
    );
    for endpoint in [
        "http://127.0.0.1:1",
        "http://127.23.45.67",
        "http://[::1]",
        "https://LOCALHOST/v1",
    ] {
        assert_eq!(
            billing_kind(BillingInput::Http {
                endpoint,
                has_key: false
            }),
            Ok(BillingKind::Local)
        );
        assert_eq!(
            billing_kind(BillingInput::Http {
                endpoint,
                has_key: true
            }),
            Ok(BillingKind::Metered)
        );
    }
    // A keyless server elsewhere is the user's own (owner decision, 2026-11-18): local, not an
    // error. Ported: this loop expected an error for the first three.
    for endpoint in ["https://localhost.example", "http://192.168.1.1", "https://example.invalid"] {
        assert_eq!(
            billing_kind(BillingInput::Http {
                endpoint,
                has_key: false
            }),
            Ok(BillingKind::Local)
        );
    }
    for endpoint in ["file:///x", "bad"] {
        assert!(billing_kind(BillingInput::Http {
            endpoint,
            has_key: false
        })
        .is_err());
    }
    assert_eq!(
        billing_kind(BillingInput::Http {
            endpoint: "https://example.invalid",
            has_key: true
        }),
        Ok(BillingKind::Metered)
    );
}

#[test]
fn account_options_match_the_plans_json_shape_without_stored_billing() {
    let value = json!({"managed":true,"tools":"on","maxOutputTokens":8192,
        "prices":{"model":{"inPerMTok":1.5,"outPerMTok":2.0}}});
    let options: AccountOptions = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(options).unwrap(), value);
    assert!(
        serde_json::from_value::<AccountOptions>(json!({"managed":true,"billing":"local"}))
            .is_err()
    );
}

#[test]
fn reported_cost_wins_user_price_is_optional_and_zero_is_known() {
    let price = Price {
        in_per_m_tok: 2.0,
        out_per_m_tok: 3.0,
    };
    assert_eq!(cost_micros(tokens(100, 200), None, None), Ok(None));
    assert_eq!(
        cost_micros(tokens(100, 200), Some(7), Some(price)),
        Ok(Some(7))
    );
    assert_eq!(cost_micros(tokens(100, 200), Some(0), None), Ok(Some(0)));
    assert_eq!(
        cost_micros(tokens(100, 200), None, Some(price)),
        Ok(Some(800))
    );
    assert_eq!(
        cost_micros(
            tokens(1, 0),
            None,
            Some(Price {
                in_per_m_tok: 0.5,
                out_per_m_tok: 0.0
            })
        ),
        Ok(Some(1))
    );
    assert_eq!(
        cost_micros(
            tokens(100, 200),
            None,
            Some(Price {
                in_per_m_tok: 0.0,
                out_per_m_tok: 0.0
            })
        ),
        Ok(Some(0))
    );
}

#[test]
fn unknown_cache_prices_are_not_invented() {
    let t = Tokens {
        cache_read: 4,
        cache_write: 8,
        ..tokens(10, 20)
    };
    let price = Price {
        in_per_m_tok: 1.0,
        out_per_m_tok: 2.0,
    };
    assert_eq!(cost_micros(t, None, Some(price)), Ok(None));
    assert_eq!(cost_micros(t, Some(12), Some(price)), Ok(Some(12)));
}

#[test]
fn invalid_and_overflowing_prices_fail_without_saturating() {
    for value in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
        assert!(cost_micros(
            tokens(2, 2),
            None,
            Some(Price {
                in_per_m_tok: value,
                out_per_m_tok: 1.0
            })
        )
        .is_err());
        assert!(cost_micros(
            tokens(2, 2),
            None,
            Some(Price {
                in_per_m_tok: 1.0,
                out_per_m_tok: value
            })
        )
        .is_err());
    }
}

#[test]
fn alternating_accounts_accumulate_independent_token_and_cost_totals() {
    let mut usage = UsageTotals::default();
    let a = id("personal");
    let b = id("work");
    for (account, input, cost) in [(&a, 10, Some(30)), (&b, 20, None), (&a, 30, Some(40))] {
        usage
            .record(account, BillingKind::Metered, tokens(input, 1), cost, None)
            .unwrap();
    }
    assert_eq!(usage.get(&a).unwrap().tokens, tokens(40, 2));
    assert_eq!(usage.get(&a).unwrap().complete_cost_micros(), Some(70));
    assert_eq!(usage.get(&b).unwrap().tokens, tokens(20, 1));
    assert_eq!(usage.get(&b).unwrap().complete_cost_micros(), None);
    usage
        .record(&a, BillingKind::Metered, tokens(5, 1), None, None)
        .unwrap();
    assert_eq!(usage.get(&a).unwrap().known_cost_micros, 70);
    assert_eq!(usage.get(&a).unwrap().complete_cost_micros(), None);
}

#[test]
fn subscriptions_are_not_counted_and_local_usage_is_counted_without_assumed_cost() {
    let mut usage = UsageTotals::default();
    let account = id("one");
    assert!(!usage
        .record(
            &account,
            BillingKind::Subscription,
            tokens(10, 20),
            Some(5),
            None
        )
        .unwrap());
    assert!(usage.get(&account).is_none());
    assert!(usage
        .record(&account, BillingKind::Local, tokens(10, 20), None, None)
        .unwrap());
    assert_eq!(usage.get(&account).unwrap().complete_cost_micros(), None);
}

#[test]
fn token_and_cost_overflow_leave_the_previous_totals_unchanged() {
    for t in [
        Tokens {
            input: u64::MAX,
            ..Tokens::default()
        },
        Tokens {
            output: u64::MAX,
            ..Tokens::default()
        },
        Tokens {
            cache_read: u64::MAX,
            ..Tokens::default()
        },
        Tokens {
            cache_write: u64::MAX,
            ..Tokens::default()
        },
    ] {
        let mut usage = UsageTotals::default();
        let account = id("one");
        usage
            .record(&account, BillingKind::Metered, t, Some(0), None)
            .unwrap();
        let before = usage.get(&account).unwrap().clone();
        assert!(usage
            .record(
                &account,
                BillingKind::Metered,
                Tokens {
                    input: 1,
                    output: 1,
                    cache_read: 1,
                    cache_write: 1
                },
                Some(0),
                None
            )
            .is_err());
        assert_eq!(usage.get(&account), Some(&before));
    }
    let mut usage = UsageTotals::default();
    let account = id("one");
    usage
        .record(
            &account,
            BillingKind::Metered,
            tokens(1, 1),
            Some(u64::MAX),
            None,
        )
        .unwrap();
    let before = usage.get(&account).unwrap().clone();
    assert!(usage
        .record(&account, BillingKind::Metered, tokens(1, 1), Some(1), None)
        .is_err());
    assert_eq!(usage.get(&account), Some(&before));
}
