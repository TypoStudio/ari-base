//! The one question the command core asks before new work: is this deployment's connection live?
//!
//! A seam kept for T3 (design §5.1). At T1 and T2 nothing refuses, so the core runs with
//! [`AlwaysActive`]; a server-issued credential with an expiry plugs in here later.

/// The one question the command core asks. A single method on purpose: the core must not be able
/// to read, wait on or renew a lease, only to find out whether there is one.
pub trait LeaseGate: Send + Sync {
    fn is_active(&self, deployment_id: &str) -> bool;
}

/// For builds and tests with no lease manager attached — the loopback-only app, and every
/// `CommandCore` test that is about something else.
pub struct AlwaysActive;

impl LeaseGate for AlwaysActive {
    fn is_active(&self, _deployment_id: &str) -> bool {
        true
    }
}
