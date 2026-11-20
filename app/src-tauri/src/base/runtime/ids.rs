//! Ids that validate themselves when they are decoded (plan P3 §1.8, protocol/README.md §1).
//!
//! Every id a page names is one of these types, so a malformed one fails **inside `serde`** — in
//! the route parser, in the frame's binding, or in the inner message — before it reaches a storage
//! key, and a new command cannot forget the check: a field of one of these types has no unchecked
//! constructor.
//!
//! The receiver's rule is wider than the issuer's: issuers mint `<prefix>_` + 22 base64url
//! characters, and a receiver accepts the prefix followed by 1–64 of `[A-Za-z0-9_-]`, so the test
//! suites' short ids (`conv_a`, `cmd_a`) keep working. What is refused is everything that could make
//! an id mean something else: another prefix, an empty body, a 65th character, `/`, `.`, `%`, a
//! control character, anything outside ASCII.
//!
//! `runnerId` and `turnId` carry no prefix (1–128 of the same characters): both are only ever
//! looked up, and the account model of P4 gives runners prefixes of its own.

use std::fmt;
use std::ops::Deref;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Why a value is not an id of the kind asked for. The field name is the wire's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdError {
    pub field: &'static str,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` is not a valid id", self.field)
    }
}

impl std::error::Error for IdError {}

/// `[A-Za-z0-9_-]`, between `min` and `max` of them.
fn body_ok(body: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&body.len())
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident, $field:literal, $check:expr) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// The value, or the refusal. The only way to make one.
            pub fn parse(value: &str) -> Result<$name, IdError> {
                let check: fn(&str) -> bool = $check;
                if check(value) {
                    Ok($name(value.to_string()))
                } else {
                    Err(IdError { field: $field })
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::str::FromStr for $name {
            type Err = IdError;
            fn from_str(value: &str) -> Result<$name, IdError> {
                $name::parse(value)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(value: String) -> Result<$name, IdError> {
                $name::parse(&value)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl Deref for $name {
            type Target = str;
            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                &self.0 == other
            }
        }

        /// Serialised as the bare string, so a fixture round-trips byte for byte.
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<$name, D::Error> {
                let value = String::deserialize(deserializer)?;
                $name::parse(&value).map_err(serde::de::Error::custom)
            }
        }
    };
}

/// `prefix` followed by 1–64 of `[A-Za-z0-9_-]`.
fn prefixed(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|body| body_ok(body, 1, 64))
}

id_type!(
    /// `commandId` — `cmd_…`. The de-duplication key `(origin, commandId)`.
    CommandId, "commandId", |v| prefixed(v, "cmd_")
);
id_type!(
    /// `clientRequestId` — `req_…`.
    RequestId, "clientRequestId", |v| prefixed(v, "req_")
);
id_type!(
    /// `conversationId` — `conv_…`, or the control conversation `-` (README §2.3).
    ConversationId, "conversationId", |v| v == "-" || prefixed(v, "conv_")
);
id_type!(
    /// `permissionId` — `perm_…`.
    PermissionId, "permissionId", |v| prefixed(v, "perm_")
);
id_type!(
    /// `attachmentId` — `att_…`.
    AttachmentId, "attachmentId", |v| prefixed(v, "att_")
);
id_type!(
    /// `workspaceId` — `wks_…`.
    WorkspaceId, "workspaceId", |v| prefixed(v, "wks_")
);
id_type!(
    /// `runnerId` — no prefix, 1–128 of `[A-Za-z0-9_-]`.
    RunnerId, "runnerId", |v| body_ok(v, 1, 128)
);
id_type!(
    /// `turnId` — no prefix, 1–128 of `[A-Za-z0-9_-]`. A prompt's user turn is named by its `cmd_`
    /// id, so the two shapes have to share one type.
    TurnId, "turnId", |v| body_ok(v, 1, 128)
);

id_type!(
    /// `workspace.register-root.key` — `^[A-Za-z0-9][A-Za-z0-9._:/-]{0,127}$`, compared byte for
    /// byte. A storage key and a word in the folder dialog's title; never a path component.
    WorkspaceKey, "key", |v| {
        let bytes = v.as_bytes();
        (1..=128).contains(&bytes.len())
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
    }
);

id_type!(
    /// A model name a page hands to a runner — `runners.ask.model` (plan P4 §4.1) —
    /// `^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,127}$`. It becomes the value of a CLI option or a field
    /// of a vendor's request, so it never starts with `-` (security review S-12) and carries no
    /// space, quote or control character. The protocol keeps `model` a string; the ask parses it.
    ModelName, "model", |v| {
        let bytes = v.as_bytes();
        (1..=128).contains(&bytes.len())
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-'))
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_name_is_the_documented_pattern() {
        for good in ["sonnet", "claude-opus-5-5", "gpt-oss:20b", "qwen3/8b@q4", "llama3.1_8b", "a", &"a".repeat(128)] {
            assert!(ModelName::parse(good).is_ok(), "{good}");
        }
        for bad in ["", "-m", "--yolo", ".x", "a b", "a\nb", "a\"b", "a;b", "가", &"a".repeat(129)] {
            assert!(ModelName::parse(bad).is_err(), "{bad:?}");
        }
    }

    /// The ids the fixtures use pass; every malformed shape §1 lists is refused.
    fn refuses_the_malformed(parse: fn(&str) -> bool, prefix: &str) {
        let long = "a".repeat(65);
        for bad in [
            String::new(),
            prefix.to_string(),
            format!("{prefix}{long}"),
            format!("{prefix}a/b"),
            format!("{prefix}.."),
            format!("{prefix}%2e"),
            format!("{prefix}a\u{0}b"),
            format!("{prefix}a\nb"),
            format!("{prefix}가나"),
            format!("{prefix}a b"),
            format!("{prefix}a.b"),
        ] {
            assert!(!parse(&bad), "{bad:?} was accepted");
        }
        assert!(parse(&format!("{prefix}{}", "a".repeat(64))), "64 characters is the limit, not past it");
        assert!(parse(&format!("{prefix}a")), "a short test id is accepted");
    }

    #[test]
    fn a_command_id_is_cmd_and_a_bounded_body() {
        refuses_the_malformed(|v| CommandId::parse(v).is_ok(), "cmd_");
        assert!(CommandId::parse("cmd_zGXqvyeSkOnjFVYyQRmpxw").is_ok());
        assert!(CommandId::parse("req_zGXqvyeSkOnjFVYyQRmpxw").is_err(), "another prefix");
    }

    #[test]
    fn a_request_id_is_req_and_a_bounded_body() {
        refuses_the_malformed(|v| RequestId::parse(v).is_ok(), "req_");
        assert!(RequestId::parse("cmd_8Tdjvus_SJ8G80rLWleiEA").is_err(), "another prefix");
    }

    #[test]
    fn a_conversation_id_is_conv_or_the_control_conversation() {
        refuses_the_malformed(|v| ConversationId::parse(v).is_ok(), "conv_");
        assert!(ConversationId::parse("-").is_ok());
        assert!(ConversationId::parse("--").is_err());
        assert!(ConversationId::parse("conv_eBDSuDrJ2V6vMAmsykyHJg").is_ok());
        assert!(ConversationId::parse("/tmp/victim").is_err(), "an absolute path is not an id");
    }

    #[test]
    fn permission_attachment_and_workspace_ids_keep_their_prefix() {
        refuses_the_malformed(|v| PermissionId::parse(v).is_ok(), "perm_");
        refuses_the_malformed(|v| AttachmentId::parse(v).is_ok(), "att_");
        refuses_the_malformed(|v| WorkspaceId::parse(v).is_ok(), "wks_");
        assert!(AttachmentId::parse("wks_oLu9IDck7nxUjxSfg4LWRQ").is_err());
        assert!(WorkspaceId::parse("fld_OLe8tU4HoS9xjMAJuz16yA").is_err(), "v1's picked folders are gone");
    }

    #[test]
    fn runner_and_turn_ids_have_no_prefix_and_a_wider_bound() {
        for parse in [
            (|v: &str| RunnerId::parse(v).is_ok()) as fn(&str) -> bool,
            |v: &str| TurnId::parse(v).is_ok(),
        ] {
            assert!(parse("rnr_8_YKxGubwT9Py97i4qTakQ"));
            assert!(parse("cmd_zGXqvyeSkOnjFVYyQRmpxw"), "a user turn is named by its command id");
            assert!(parse(&"a".repeat(128)));
            for bad in ["", "../x", "a/b", "a.b", "가", "a\tb"] {
                assert!(!parse(bad), "{bad:?}");
            }
            assert!(!parse(&"a".repeat(129)));
        }
    }

    #[test]
    fn a_workspace_key_is_the_documented_pattern() {
        for good in ["cards", "cards/main", "org_9f3c21/DEV", "a", "A.b:c-d_e"] {
            assert!(WorkspaceKey::parse(good).is_ok(), "{good}");
        }
        assert!(WorkspaceKey::parse(&"a".repeat(128)).is_ok());
        for bad in ["", "/abs", "../x", ".hidden", "-x", "a b", "a\nb", "가", &"a".repeat(129)] {
            assert!(WorkspaceKey::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_id_round_trips_as_a_bare_string_and_a_bad_one_fails_in_serde() {
        let id: CommandId = serde_json::from_value(serde_json::json!("cmd_a")).expect("parses");
        assert_eq!(serde_json::to_value(&id).unwrap(), serde_json::json!("cmd_a"));
        assert_eq!(id, "cmd_a");
        let error = serde_json::from_value::<CommandId>(serde_json::json!("cmd_../x")).unwrap_err();
        assert!(error.to_string().contains("commandId"), "{error}");
        assert!(serde_json::from_value::<CommandId>(serde_json::json!(7)).is_err(), "not a string");
    }
}
