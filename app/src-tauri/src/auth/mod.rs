//! Connection registration — the `sitk://pair` deep link and what it writes down (RLY-2-4).
//!
//! - [`pairing`] — the flow: link → server → native confirmation → signature → approval → rows.
//! - [`confirm`] — the wording of the two native windows.
//! - [`enrollment`] — the `enrollments` / `approved_browsers` tables, and rebuilding
//!   [`ApprovedBrowsers`](crate::transport::ApprovedBrowsers) from them.
//! - [`disconnect`] — how this app *stops* being registered on a server (RLY-4-10), and the note on
//!   what replaced `login`: there is no second sign-in any more, because [`pairing`] is the
//!   sign-in and the credential an agent's MCP config is built from comes back with the approval.
//! - [`lease`] — what keeps that registration alive afterwards (RLY-2-11): the signed device
//!   credential, the per-server renewal loop, and the gate new work has to pass.
//! - [`lifecycle`] — how a connection *ends* (RLY-5-4): 연결 일시 중지, 전체 작업 중단, 로그아웃,
//!   기기 회수 and an expired lease, with one table of what each of them stops and what it keeps.
//! - [`deeplink`] — the *other* deep link, `sitk://draft` (RLY-3-9): what a third-party page
//!   gets in place of the desktop widget bridge. It opens a browser tab and nothing else.
//! - [`browser_approval`] — the rest of an approved browser's life (RLY-4-4): the list, the record
//!   agreement key it has to sign for, the scope a newly approved browser is granted, and
//!   revocation — which is the production writer for `approved_browsers.revoked_at` and the thing
//!   that rotates the record key generation.

pub mod agent_token;
pub mod browser_approval;
pub mod confirm;
pub mod deeplink;
pub mod disconnect;
pub mod enrollment;
pub mod lease;
pub mod lifecycle;
pub mod pairing;

pub use browser_approval::{
    AgreementKeyClaim, ApprovalError, BrowserApproval, KeyEnvelopeApi, RecordScope, Revoked,
};
pub use deeplink::{
    drafts, handle_draft_link, parse_draft_link, Draft, DraftError, DraftLink, DraftStore, OpenUrl,
    SystemBrowser,
};
pub use enrollment::{
    load_approved_browsers, load_enrollments, EnrolledDevice, Enrollment, EnrollmentError,
};
pub use disconnect::{
    DeviceLogout, DisconnectApi, HttpDisconnectApi, LogoutOutcome, RevokeRequest,
};
pub use lease::{
    lease_for_deployment, lease_for_enrollment, AlwaysActive, Lease, LeaseApi, LeaseApiError,
    LeaseDeployment, LeaseGate, LeaseObserver,
    LeaseManager,
    LeaseSnapshot, LeaseState, SessionInterrupter,
};
pub use lifecycle::{
    AbortReport, AccountLogout, LeaseControl, Lifecycle, LogoutReport, LoopbackSessions,
    PausableLeaseGate, SessionControl, TriggerControl,
};
pub use pairing::{
    handle_pair_link, parse_pair_link, DeploymentRegistrar, HttpPairingApi, PairLink, Paired,
    PairingApi, PairingError, PairingResult, PairingView, ProposeRequest, ProposeResponse,
    RuntimeRegistrar,
};
