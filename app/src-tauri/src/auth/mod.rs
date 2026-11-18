//! The gate new work passes and how work stops (RLY-5-4). Pairing, enrolment, the lease and
//! disconnect went in P2; at T1/T2 the app trusts its own surfaces (`shell::agent_window`).
//!
//! - [`gate`] — the gate new work has to pass ([`LeaseGate`]), kept as the T3 seam (the lease that
//!   implemented it went in P2; the core's default is [`AlwaysActive`]).
//! - [`lifecycle`] — 연결 일시 중지 and 전체 작업 중단 (RLY-5-4), with one table of what each of them
//!   stops and what it keeps.

pub mod gate;
pub mod lifecycle;

pub use gate::{AlwaysActive, LeaseGate};
pub use lifecycle::{AbortReport, Lifecycle, SessionControl};
