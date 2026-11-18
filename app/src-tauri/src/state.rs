//! In-memory application state for the tray.
//!
//! The deployment list is a *projection* of the `deployments` table, not a second copy of it:
//! storage is the record, this is what the tray needs to draw a menu without touching SQLite on
//! every open. [`AppState::set_deployments`] is the only way it changes, and every caller runs it
//! straight after a write (`commands_settings`) or at startup (`lib::run`).
//!
//! `status` is the one field that does **not** come from storage. It describes a live connection,
//! so every server starts [`ConnectionStatus::Disconnected`] and the permission lease
//! (`auth::lease`, RLY-2-11) moves it from there through [`AppState::set_status`].

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::runtime::deployments::DeploymentRecord;
use crate::storage::Storage;

/// How a single deployment server connection is doing. The labels are the ones the design
/// document (§2) puts in the tray, so they live next to the variants rather than in the menu code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectionStatus {
    Connected,
    /// Connected, and a browser on another computer is driving this one through that server
    /// (RLY-4-3). Per server, like everything else here (D8): one server relaying says nothing about
    /// another.
    RemoteConnected,
    Disconnected,
    /// No browser has been connected to this server from this computer — there is no registration
    /// here to be connected *with* (RLY-5-49).
    ///
    /// Distinct from [`Disconnected`](ConnectionStatus::Disconnected), which says an attempt was
    /// made and did not work. A server that was only just added, and one this app has signed out
    /// of, are not broken; telling the user `연결 안 됨` about them sends them looking for a fault
    /// instead of to the browser's 이 컴퓨터 연결.
    Unpaired,
    Paused,
    ReauthRequired,
}

impl ConnectionStatus {
    pub fn label(self) -> &'static str {
        match self {
            ConnectionStatus::Connected => "연결됨",
            ConnectionStatus::RemoteConnected => "원격 연결",
            ConnectionStatus::Disconnected => "연결 안 됨",
            ConnectionStatus::Unpaired => "연결 없음",
            ConnectionStatus::Paused => "일시 중지",
            // 연결, not 인증 (RLY-5-92). This app has no login — connecting *is* the authorisation
            // (RLY-4-10) — so 인증 names a step that does not exist, and the way back is the browser's
            // 이 컴퓨터 연결 button. The browser's own message says the same thing, and two names for
            // one state is how a user ends up looking for a screen that is not there.
            ConnectionStatus::ReauthRequired => "다시 연결 필요",
        }
    }
}

/// One deployment server the app talks to (D8). `deployment_id` is the canonical web origin the
/// server declares in `/api/agent/manifest` as `relay.deploymentOrigin`, which is also the URL the
/// tray's "브라우저 열기" opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Deployment {
    pub deployment_id: String,
    pub label: String,
    pub status: ConnectionStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub device_name: String,
    pub deployments: Vec<Deployment>,
    /// The tray's "연결 일시 중지 > 전체" toggle. Kept separate from the per-deployment statuses so
    /// a global pause can be lifted without having to remember what each server was doing.
    pub paused_all: bool,
    /// The OS credential store could not hand over the storage key, so there is no `Storage` and no
    /// command may run (design §7.2 — no plaintext fallback).
    ///
    /// Independent of `ConnectionStatus`: a server can be perfectly reachable while this is true,
    /// and the answer is still "거부". Pausing or resuming a connection does not clear it; only a
    /// restart with a working credential store does.
    pub protected_store_unavailable: bool,
}

impl AppState {
    /// Replaces the list with what storage holds, keeping whatever each surviving server was
    /// doing.
    ///
    /// Called at startup and after every add or removal. A server that is still in the list keeps
    /// its `status` — re-reading the table must not silently resume a connection the user paused —
    /// and a newly added one starts paused if the global pause is on, because "전체" means the
    /// whole app and not just the servers that were there when it was ticked.
    pub fn set_deployments(&mut self, records: &[DeploymentRecord]) {
        // Nothing has connected yet, which is what `Unpaired` says. A server that *does* hold a
        // registration is moved off it by its first heartbeat a moment later (`lib::run` starts a
        // lease for every live enrolment); a server that holds none never gets a lease loop, so it
        // stays here — which is the answer the user needs (RLY-5-49).
        let fresh = if self.paused_all {
            ConnectionStatus::Paused
        } else {
            ConnectionStatus::Unpaired
        };
        let next: Vec<Deployment> = records
            .iter()
            .map(|record| Deployment {
                deployment_id: record.deployment_id.clone(),
                label: record.label.clone(),
                status: self
                    .find(&record.deployment_id)
                    .map(|existing| existing.status)
                    .unwrap_or(fresh),
            })
            .collect();
        self.deployments = next;
    }

    pub fn find(&self, deployment_id: &str) -> Option<&Deployment> {
        self.deployments
            .iter()
            .find(|d| d.deployment_id == deployment_id)
    }

    /// Pause or resume one deployment. Nothing is connected yet in this ticket, so resuming lands
    /// on `Disconnected`; once the transports exist (RLY-2-*) the real status comes from them.
    pub fn set_paused(&mut self, deployment_id: &str, paused: bool) {
        if let Some(d) = self
            .deployments
            .iter_mut()
            .find(|d| d.deployment_id == deployment_id)
        {
            d.status = if paused {
                ConnectionStatus::Paused
            } else {
                ConnectionStatus::Disconnected
            };
        }
        // A single server coming back means the global pause no longer holds.
        if !paused {
            self.paused_all = false;
        }
    }

    /// Reports what a live connection is doing (RLY-2-11: the lease manager calls this on every
    /// state change).
    ///
    /// A paused server is left alone. Pausing is the user's decision and a renewal succeeding is
    /// not an argument against it — without this, the first heartbeat after a pause would quietly
    /// mark the server resumed again. Returns whether anything moved.
    pub fn set_status(&mut self, deployment_id: &str, status: ConnectionStatus) -> bool {
        let Some(d) = self
            .deployments
            .iter_mut()
            .find(|d| d.deployment_id == deployment_id)
        else {
            return false;
        };
        if d.status == ConnectionStatus::Paused || d.status == status {
            return false;
        }
        d.status = status;
        true
    }

    /// Sets a status that outranks a pause (RLY-5-4).
    ///
    /// [`set_status`](AppState::set_status) deliberately leaves a paused server alone, because a
    /// heartbeat succeeding is not an argument against the user's decision. A logout or a revoked
    /// device *is*: the connection is finished, and a menu still reading 일시 중지 would offer to
    /// resume something that no longer exists. So this is the one way past that guard, and it is
    /// named after what it does rather than looking like an ordinary report.
    pub fn force_status(&mut self, deployment_id: &str, status: ConnectionStatus) -> bool {
        let Some(d) = self
            .deployments
            .iter_mut()
            .find(|d| d.deployment_id == deployment_id)
        else {
            return false;
        };
        if d.status == status {
            return false;
        }
        d.status = status;
        // `paused_all` is left alone on purpose: it is the 전체 toggle's own state, and one server
        // ending does not lift a pause the user put on every server. The per-server check mark is
        // read from `status`, so this row stops looking paused by itself.
        true
    }

    pub fn set_paused_all(&mut self, paused: bool) {
        self.paused_all = paused;
        let next = if paused {
            ConnectionStatus::Paused
        } else {
            ConnectionStatus::Disconnected
        };
        for d in &mut self.deployments {
            d.status = next;
        }
    }
}

/// Managed wrapper so Tauri can hand the state out by type.
pub struct SharedState(pub Mutex<AppState>);

impl SharedState {
    pub fn new(state: AppState) -> Self {
        SharedState(Mutex::new(state))
    }
}

/// The open store, managed separately from `AppState` because it is neither cloneable nor
/// serialisable — it owns a SQLite connection, the storage key and the lock file.
///
/// `None` means there is none: either startup has not reached it yet, or the credential store
/// refused, in which case `AppState::protected_store_unavailable` is set and commands are refused.
/// Wrapped in an `Arc` so the same slot can be both Tauri managed state and the
/// `runtime::RuntimeContext`'s handle on the store, without the context having to borrow from the
/// `AppHandle` every time it wants a row.
pub struct SharedStorage(pub Arc<Mutex<Option<Storage>>>);

impl SharedStorage {
    pub fn empty() -> Self {
        SharedStorage(Arc::new(Mutex::new(None)))
    }

    /// A second handle on the same slot.
    pub fn slot(&self) -> Arc<Mutex<Option<Storage>>> {
        Arc::clone(&self.0)
    }
}

/// Moved from the tray's tests when its per-server submenus went (IST-86-3): the statuses are still
/// what the settings window shows.
#[cfg(test)]
mod tests {
    use super::*;

    fn two_servers() -> AppState {
        let mut state = AppState::default();
        for (id, label) in [("https://a.test", "고객사 서버"), ("http://localhost:5173", "로컬 도커")] {
            state.deployments.push(Deployment {
                deployment_id: id.to_string(),
                label: label.to_string(),
                status: ConnectionStatus::Disconnected,
            });
        }
        state
    }

    /// RLY-5-49. A server nothing has connected to says so, rather than reporting a fault:
    /// `연결 안 됨` is an outcome, and a server with no registration has had nothing tried.
    #[test]
    fn a_server_with_nothing_connected_reads_연결_없음() {
        let mut state = AppState::default();
        state.set_deployments(&[DeploymentRecord {
            deployment_id: "http://localhost:5173".into(),
            label: "로컬 도커".into(),
            added_at: "2026-09-16T00:00:00.000Z".into(),
            remote_enabled: false,
        }]);
        assert_eq!(state.deployments[0].status, ConnectionStatus::Unpaired);
        assert_eq!(state.deployments[0].status.label(), "연결 없음");
    }

    /// RLY-5-4: a logout has to move a server the user had paused. `set_status` leaves a paused row
    /// alone on purpose, so a logout goes through `force_status`.
    #[test]
    fn a_logged_out_server_stops_looking_paused() {
        let mut state = two_servers();
        let id = state.deployments[0].deployment_id.clone();
        state.set_paused(&id, true);
        assert!(!state.set_status(&id, ConnectionStatus::ReauthRequired), "a report is ignored");

        assert!(state.force_status(&id, ConnectionStatus::ReauthRequired));
        assert_eq!(state.deployments[0].status, ConnectionStatus::ReauthRequired);
        assert_eq!(state.deployments[0].status.label(), "다시 연결 필요");
        // Saying the same thing twice does not report a change.
        assert!(!state.force_status(&id, ConnectionStatus::ReauthRequired));
    }

    #[test]
    fn pausing_all_pauses_every_deployment() {
        let mut state = two_servers();
        state.set_paused_all(true);
        assert!(state.paused_all);
        assert!(state
            .deployments
            .iter()
            .all(|d| d.status == ConnectionStatus::Paused));
    }
}
