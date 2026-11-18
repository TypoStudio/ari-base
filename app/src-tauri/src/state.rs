//! In-memory application state for the tray.
//!
//! The deployment list is a *projection* of the `deployments` table, not a second copy of it:
//! storage is the record, this is what the tray needs to draw a menu without touching SQLite on
//! every open. [`AppState::set_deployments`] is the only way it changes, and every caller runs it
//! straight after a write (`commands_settings`) or at startup (`lib::run`).
//!
//! `status` is the one field that does **not** come from storage. An origin row is
//! [`ConnectionStatus::Connected`] unless it is paused: at T1/T2 there is no registration to report
//! on, so the only thing that moves it is a pause (`auth::Lifecycle`).

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::runtime::origins::OriginRecord;
use crate::storage::Storage;

/// How a single deployment server connection is doing. The labels are the ones the design
/// document (§2) puts in the tray, so they live next to the variants rather than in the menu code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectionStatus {
    Connected,
    /// The row is not in [`AppState`] (yet): the settings window's fallback.
    Disconnected,
    Paused,
}

impl ConnectionStatus {
    pub fn label(self) -> &'static str {
        match self {
            ConnectionStatus::Connected => "연결됨",
            ConnectionStatus::Disconnected => "연결 안 됨",
            ConnectionStatus::Paused => "일시 중지",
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
    pub fn set_deployments(&mut self, records: &[OriginRecord]) {
        // An origin row is connected unless it is paused: no registration is left to give a
        // verdict of its own.
        let fresh = if self.paused_all {
            ConnectionStatus::Paused
        } else {
            ConnectionStatus::Connected
        };
        let next: Vec<Deployment> = records
            .iter()
            .map(|record| Deployment {
                deployment_id: record.origin.clone(),
                label: record.label.clone(),
                status: self
                    .find(&record.origin)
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

    /// Pause or resume one deployment. Resuming lands on `Connected`, the status a row starts in.
    pub fn set_paused(&mut self, deployment_id: &str, paused: bool) {
        if let Some(d) = self
            .deployments
            .iter_mut()
            .find(|d| d.deployment_id == deployment_id)
        {
            d.status = if paused {
                ConnectionStatus::Paused
            } else {
                ConnectionStatus::Connected
            };
        }
        // A single server coming back means the global pause no longer holds.
        if !paused {
            self.paused_all = false;
        }
    }

    /// Sets a status whatever the row shows now, a pause included (RLY-5-4): the lifecycle's
    /// status sink, so a resume moves a server that is currently paused. Returns whether anything
    /// moved.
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
            ConnectionStatus::Connected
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
                status: ConnectionStatus::Connected,
            });
        }
        state
    }

    /// An origin row is connected unless it is paused: there is no registration to wait for.
    #[test]
    fn an_origin_row_reads_연결됨_unless_paused() {
        let record = OriginRecord {
            origin: "http://localhost:5173".into(),
            label: "로컬 도커".into(),
            trust_kind: crate::runtime::origins::TrustKind::Standalone,
            added_at: "2026-09-16T00:00:00.000Z".into(),
        };
        let mut state = AppState::default();
        state.set_deployments(std::slice::from_ref(&record));
        assert_eq!(state.deployments[0].status, ConnectionStatus::Connected);
        assert_eq!(state.deployments[0].status.label(), "연결됨");

        let mut paused = AppState::default();
        paused.set_paused_all(true);
        paused.set_deployments(&[record]);
        assert_eq!(paused.deployments[0].status, ConnectionStatus::Paused);
    }

    /// RLY-5-4: the lifecycle's resume has to move a server the user had paused, so it goes
    /// through `force_status`.
    #[test]
    fn a_resumed_server_stops_looking_paused() {
        let mut state = two_servers();
        let id = state.deployments[0].deployment_id.clone();
        state.set_paused(&id, true);

        assert!(state.force_status(&id, ConnectionStatus::Connected));
        assert_eq!(state.deployments[0].status, ConnectionStatus::Connected);
        assert_eq!(state.deployments[0].status.label(), "연결됨");
        // Saying the same thing twice does not report a change.
        assert!(!state.force_status(&id, ConnectionStatus::Connected));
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
