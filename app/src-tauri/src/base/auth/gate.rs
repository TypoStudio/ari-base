//! The one question the command core asks before new work: is this deployment's connection live?
//!
//! A seam kept for T3 (design §5.1). At T1 and T2 nothing refuses, so the core runs with
//! [`AlwaysActive`]; a server-issued credential with an expiry plugs in here later.

/// The one question the command core asks. A single method on purpose: the core must not be able
/// to read, wait on or renew a lease, only to find out whether there is one.
pub trait LeaseGate: Send + Sync {
    /// Whether new work may start on `deployment_id` for a page acting as `principal` — the account
    /// its approval names (`ScopeCheck::principal`), `None` when the scope records none. Per account,
    /// because several accounts of one server each hold their own connection: one that lapsed must
    /// not start work because another is live.
    fn is_active(&self, deployment_id: &str, principal: Option<&str>) -> bool;
}

/// For builds and tests with no lease manager attached — the loopback-only app, and every
/// `CommandCore` test that is about something else.
pub struct AlwaysActive;

impl LeaseGate for AlwaysActive {
    fn is_active(&self, _deployment_id: &str, _principal: Option<&str>) -> bool {
        true
    }
}
