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
//!   credential and the per-server renewal loop.
//! - [`gate`] — the gate new work has to pass ([`LeaseGate`]), kept as the T3 seam.
//! - [`lifecycle`] — how a connection *ends* (RLY-5-4): 연결 일시 중지, 전체 작업 중단, 로그아웃,
//!   기기 회수 and an expired lease, with one table of what each of them stops and what it keeps.

pub mod confirm;
pub mod disconnect;
pub mod enrollment;
pub mod gate;
pub mod lease;
pub mod lifecycle;
pub mod pairing;

pub use gate::{AlwaysActive, LeaseGate};
pub use enrollment::{
    load_approved_browsers, load_enrollments, EnrolledDevice, Enrollment, EnrollmentError,
};
pub use disconnect::{
    DeviceLogout, DisconnectApi, HttpDisconnectApi, LogoutOutcome, RevokeRequest,
};
pub use lease::{
    lease_for_deployment, lease_for_enrollment, Lease, LeaseApi, LeaseApiError,
    LeaseDeployment, LeaseObserver,
    LeaseManager,
    LeaseSnapshot, LeaseState, SessionInterrupter,
};
pub use lifecycle::{
    AbortReport, AccountLogout, LeaseControl, Lifecycle, LogoutReport, LoopbackSessions,
    PausableLeaseGate, SessionControl,
};
pub use pairing::{
    handle_pair_link, parse_pair_link, DeploymentRegistrar, HttpPairingApi, PairLink, Paired,
    PairingApi, PairingError, PairingResult, PairingView, ProposeRequest, ProposeResponse,
    RuntimeRegistrar,
};
