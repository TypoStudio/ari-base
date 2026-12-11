//! The seam a feature fills to give its own servers' windows this computer's agent (T3).
//!
//! The base trusts the app's own bundled page (T1) and its own running Standalone server (T2), and
//! refuses every other server with `not_trusted` (`shell::agent_window::decide`). A product whose
//! servers are its own business — which ones count, how a window's account is learnt, how a
//! registration and its lease are kept — says so through this trait, as
//! `feature::AppFeature::server_trust`. The base keeps the rest: the window, the committed document,
//! the secure origin, the approval of the document's key, the relay, and the per-frame recheck.
//!
//! Two speeds, because [`ServerTrust::holds`] is asked on every relayed frame (`frame_allowed`) and
//! must answer from memory, while [`ServerTrust::status`], [`ServerTrust::attach`],
//! [`ServerTrust::enroll`] and [`ServerTrust::retry`] may go to the network, and are asked only when a page connects.
//!
//! Nothing here names a product: the trait speaks of servers, windows, accounts (`principal`) and a
//! connection that is either live or not.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tauri::AppHandle;

use crate::runtime::toolhost::ToolHost;

/// What a provider answers to a page: the value, or the reason code the page shows
/// (`shell::agent_window::Refusal::Refused`).
pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, &'static str>> + Send + 'a>>;

/// What a window the provider would trust has to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerStep {
    /// The window's account is connected: attach.
    Attach,
    /// Connect this computer to the window's account first (`agent_window_enroll`).
    Enroll,
}

/// Who an attaching window is, as the provider established it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerGrant {
    /// The device id the server knows this computer by, for this account. The `senderId` of every
    /// sealed response to the window.
    pub device_id: String,
    /// The account the window acts as, in the server's own words — not a claim of the page.
    pub principal: String,
}

/// The window a question is about. `document` is the one stamped at the gate
/// (`window_login::CommittedDocument`), and the base has already checked it is a server window's,
/// on a secure origin, and still the window's.
#[derive(Clone, Copy)]
pub struct ServerWindow<'a> {
    pub app: &'a AppHandle,
    pub label: &'a str,
    pub document: &'a (String, u64),
}

impl ServerWindow<'_> {
    pub fn origin(&self) -> &str {
        &self.document.0
    }
}

/// A feature's rules for the windows of its servers. See the module documentation.
pub trait ServerTrust: Send + Sync {
    /// Whether the window may have the agent, and what it has to do first.
    fn status<'a>(&'a self, window: ServerWindow<'a>) -> Answer<'a, ServerStep>;

    /// The window's grant, once it may attach. Waits for a connection of its account in flight.
    fn attach<'a>(&'a self, window: ServerWindow<'a>) -> Answer<'a, ServerGrant>;

    /// Connects this computer to the window's account, with what the window's page sent for the
    /// server's own registration (`agent_window_enroll`): one JSON object of at most
    /// `agent_window::ENROLL_REQUEST_LIMIT` bytes that the base has not read. The page is a remote
    /// one, so the provider checks every field it uses and refuses one it does not know. Asks the
    /// person on this computer first (`runtime::native::NativeConfirmKind::ServerConnection`).
    /// Answers what the page finishes the registration with — public values only: it goes back to
    /// the remote page as it is.
    fn enroll<'a>(&'a self, window: ServerWindow<'a>, request: serde_json::Value) -> Answer<'a, serde_json::Value>;

    /// The page's own "connect again" after the person said no, or after the connection was ended.
    /// Answers whether anything changed. A page can call it as often as it likes, so the provider
    /// paces it per window account rather than trusting the click to be a person's.
    fn retry<'a>(&'a self, window: ServerWindow<'a>) -> Answer<'a, bool>;

    /// Every relayed frame: whether `principal`'s connection to `origin` still stands. From memory.
    ///
    /// Also what a server account's S-01 grants are held to: the base asks it before it honours or
    /// records one (`RuntimeContext::account_live`, `permissions::held`), and ends that account's
    /// grants the first time it answers no. **The provider's duty**: when an account's connection
    /// ends — the server revoked it, the person disconnected it, a sign-out — answer no from then
    /// on and call `shell::agent_window::end_principal_on(transport, origin, principal)` at once,
    /// which closes that account's windows and sessions and ends its grants and any question it has
    /// on screen. Without the call, a connection that ends and comes back before anything asked
    /// would keep the old grants.
    fn holds(&self, origin: &str, principal: &str) -> bool;

    /// Whether any connection to `origin` stands — the guard's question on every request
    /// (`transport::TransportHost::deployment_live`).
    fn live(&self, origin: &str) -> bool;

    /// Whether new work on `origin` may start for a page acting as `principal` (`auth::LeaseGate`):
    /// that account's own connection, not any of the origin's. `true` for an origin the provider does
    /// not manage.
    fn active(&self, origin: &str, principal: Option<&str>) -> bool;

    /// The tools of `origin`'s conversations, or none (`runtime::RuntimeContext::tool_host`).
    fn tool_host(&self, app: &AppHandle, origin: &str) -> Option<Arc<dyn ToolHost>>;

    /// The person removed `origin` from the app (`origins::remove`, the settings window). The base has
    /// already ended the origin's windows, sessions and grants; taking a server off the picker's list
    /// ends its windows and grants too (`agent_window::end_origin_on`) but keeps the registration, and
    /// does not call this.
    fn origin_removed(&self, app: &AppHandle, origin: &str);
}

/// The command core's lease gate (`auth::LeaseGate`) answered by a feature's [`ServerTrust::active`]:
/// what the app assembles when its feature trusts servers, so a server whose connection lapsed refuses
/// new work with `lease_inactive` and every other origin is unaffected.
pub struct ServerLeaseGate(pub &'static dyn ServerTrust);

impl crate::auth::LeaseGate for ServerLeaseGate {
    fn is_active(&self, deployment_id: &str, principal: Option<&str>) -> bool {
        self.0.active(deployment_id, principal)
    }
}
