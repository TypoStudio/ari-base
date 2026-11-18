//! What pairing writes down, and what the transport reads back at startup (RLY-2-4).
//!
//! Two tables, both keyed by `deployment_id` first (D8):
//!
//! - `enrollments` — one row per `(server, account)` (IST-75): the `deviceId` that server issued to
//!   this app for that account, and the orgs it covers. Several accounts — possibly in different
//!   orgs — can be connected to one server at once; each pairing is its own device on the server
//!   with its own agent token. The identity key itself is app-wide and lives in the credential
//!   store; a row is what makes it *this account's* device on *this server*.
//! - `approved_browsers` — one row per `(server, browser key)`: the browser public key this app
//!   agreed to talk to, the pairing it was approved under, and the account it acts as. One browser
//!   profile is one account at a time — the one it last paired as.
//!
//! [`ApprovedBrowsers`] used to be built by hand at construction and lost on restart, which meant
//! every paired browser had to pair again after a relaunch. It is now rebuilt from these two
//! tables — at startup and after every approval — so the durable copy is the database and the
//! registry is a cache of it.
//!
//! A row with `revoked_at` set is skipped rather than deleted: design §7.2 asks that a revoked
//! key's connections be refused, and "we have seen this key and it is finished" is a different
//! fact from "we have never seen this key".

use p256::ecdsa::VerifyingKey;
use rusqlite::{Connection, OptionalExtension};

use crate::crypto::keys::{jwk_to_public, PublicJwk};
use crate::transport::ApprovedBrowser;

/// What one approval needs written down. Built by `pairing::approve`, applied in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    pub deployment_id: String,
    pub device_id: String,
    pub account_user_id: String,
    pub org_ids: Vec<String>,
    pub browser_key_id: String,
    pub browser_public_jwk: PublicJwk,
    pub pairing_id: String,
    /// ISO-8601, the spelling every timestamp column in this schema uses.
    pub at: String,
}

#[derive(Debug)]
pub enum EnrollmentError {
    Sqlite(rusqlite::Error),
    /// A stored `browser_public_jwk` is not a P-256 point any more. Reported rather than skipped:
    /// a row nobody can read is a browser that will silently never connect again.
    MalformedStoredKey,
}

impl std::fmt::Display for EnrollmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnrollmentError::Sqlite(e) => write!(f, "{e}"),
            EnrollmentError::MalformedStoredKey => {
                write!(f, "a stored browser public key is not a P-256 JWK")
            }
        }
    }
}

impl std::error::Error for EnrollmentError {}

impl From<rusqlite::Error> for EnrollmentError {
    fn from(e: rusqlite::Error) -> Self {
        EnrollmentError::Sqlite(e)
    }
}

/// Whether this server is one the app has been told about. The `deployments` row is what every
/// other server-scoped table hangs off, so nothing may be written before it exists.
pub fn is_registered(conn: &Connection, deployment_id: &str) -> Result<bool, EnrollmentError> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM deployments WHERE deployment_id = ?1",
            rusqlite::params![deployment_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Records a server the user approved in the native window.
///
/// TODO(RLY-1-6): the settings UI owns the server list, and `runtime::deployments::add_deployment`
/// will be the one way a row gets here (label from the manifest, duplicate rejection, manifest
/// fetch). This is the smallest form that lets pairing finish on a server the user just accepted;
/// it must not grow a second policy — when that function lands, call it instead.
pub fn ensure_deployment(
    conn: &Connection,
    deployment_id: &str,
    added_at: &str,
) -> Result<(), EnrollmentError> {
    conn.execute(
        "INSERT OR IGNORE INTO deployments (deployment_id, label, added_at, remote_enabled)
         VALUES (?1, ?1, ?2, 0)",
        rusqlite::params![deployment_id, added_at],
    )?;
    Ok(())
}

/// Writes the device registration and the browser approval as one unit.
///
/// Both are upserts. Re-pairing the same browser with the same server is an ordinary thing to do
/// (the user cleared site data, or the key was revoked and made again), and it has to replace the
/// old approval rather than fail — otherwise the second pairing appears to succeed on the server
/// and leaves the app refusing the new key.
///
/// The registration is keyed by `(server, account)` (IST-75): the same account pairing again
/// replaces its own row (the server has already revoked its previous device), and a different
/// account adds a row next to the existing ones. The browser approval is re-pointed at the account
/// it was just approved as.
pub fn record(conn: &Connection, e: &Enrollment) -> Result<(), EnrollmentError> {
    let org_ids_json = serde_json::to_string(&e.org_ids).unwrap_or_else(|_| "[]".to_string());
    let jwk_json = serde_json::to_string(&e.browser_public_jwk).unwrap_or_default();

    conn.execute("BEGIN IMMEDIATE", [])?;
    let applied = (|| -> Result<(), rusqlite::Error> {
        conn.execute(
            "INSERT INTO enrollments
                 (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)
             ON CONFLICT(deployment_id, account_user_id) DO UPDATE SET
                 device_id       = excluded.device_id,
                 org_ids_json    = excluded.org_ids_json,
                 enrolled_at     = excluded.enrolled_at,
                 revoked_at      = NULL",
            rusqlite::params![
                e.deployment_id,
                e.device_id,
                e.account_user_id,
                org_ids_json,
                e.at
            ],
        )?;
        conn.execute(
            "INSERT INTO approved_browsers
                 (deployment_id, browser_key_id, browser_public_jwk, pairing_id, approved_at,
                  revoked_at, account_user_id)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)
             ON CONFLICT(deployment_id, browser_key_id) DO UPDATE SET
                 browser_public_jwk = excluded.browser_public_jwk,
                 pairing_id         = excluded.pairing_id,
                 approved_at        = excluded.approved_at,
                 account_user_id    = excluded.account_user_id,
                 revoked_at         = NULL",
            rusqlite::params![
                e.deployment_id,
                e.browser_key_id,
                jwk_json,
                e.pairing_id,
                e.at,
                e.account_user_id
            ],
        )?;
        Ok(())
    })();

    match applied {
        Ok(()) => {
            conn.execute("COMMIT", [])?;
            Ok(())
        }
        Err(e) => {
            // A half-written pair is worse than neither: an approved browser whose deployment has
            // no `deviceId` can open a session the app cannot answer for.
            let _ = conn.execute("ROLLBACK", []);
            Err(EnrollmentError::Sqlite(e))
        }
    }
}

/// Writes the device registration alone, for an app window's enrolment (IST-86-4).
///
/// [`record`]'s first half without its second: an app window's key lives as long as one document,
/// so it is approved in memory (`ApprovedBrowsers::approve_window`) and never gets an
/// `approved_browsers` row — a row would outlive the document and be a standing approval for a key
/// nobody holds any more.
pub fn record_device(conn: &Connection, e: &Enrollment) -> Result<(), EnrollmentError> {
    let org_ids_json = serde_json::to_string(&e.org_ids).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        "INSERT INTO enrollments
             (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at, revoked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL)
         ON CONFLICT(deployment_id, account_user_id) DO UPDATE SET
             device_id       = excluded.device_id,
             org_ids_json    = excluded.org_ids_json,
             enrolled_at     = excluded.enrolled_at,
             revoked_at      = NULL",
        rusqlite::params![e.deployment_id, e.device_id, e.account_user_id, org_ids_json, e.at],
    )?;
    Ok(())
}

/// Rebuilds the registry from the tables, and brings the app windows' approvals in step with the
/// registrations those tables now hold (IST-86-4). Answers the window approvals that were dropped.
pub fn rebuild_registry(
    conn: &Connection,
    browsers: &crate::transport::ApprovedBrowsers,
) -> Result<Vec<ApprovedBrowser>, EnrollmentError> {
    browsers.replace_all(load_approved_browsers(conn)?);
    Ok(browsers.refresh_windows(&load_enrollments(conn)?))
}

/// Ends one account's registration on one server (RLY-4-10's 이 서버 연결 해제, per account since
/// IST-75).
///
/// A row is marked rather than deleted, for the reason the module header gives: "we had a device
/// here and it is finished" is a different fact from "we never had one", and the difference is what
/// lets a browser be refused instead of silently re-approved.
///
/// The approvals go with it and they need no write of their own — [`load_approved_browsers`] joins
/// on a live enrolment of the browser's account, so a revoked registration takes every browser that
/// hung off it out of the registry at the next rebuild. That is the point: a pairing is only
/// meaningful while the `deviceId` it was approved under is, because that id is the `senderId` of
/// every sealed answer. The server's other accounts are untouched.
///
/// `false` when there was nothing live to end, which is not an error — a second sign-out and a
/// sign-out of a server that was never paired are both already true.
pub fn revoke(
    conn: &Connection,
    deployment_id: &str,
    account_user_id: &str,
    at: &str,
) -> Result<bool, EnrollmentError> {
    let changed = conn.execute(
        "UPDATE enrollments SET revoked_at = ?3
          WHERE deployment_id = ?1 AND account_user_id = ?2 AND revoked_at IS NULL",
        rusqlite::params![deployment_id, account_user_id, at],
    )?;
    Ok(changed > 0)
}

/// Ends every account's registration on one server — the whole-server disconnect (the tray's
/// 로그아웃). Same rules as [`revoke`].
pub fn revoke_all(
    conn: &Connection,
    deployment_id: &str,
    at: &str,
) -> Result<bool, EnrollmentError> {
    let changed = conn.execute(
        "UPDATE enrollments SET revoked_at = ?2
          WHERE deployment_id = ?1 AND revoked_at IS NULL",
        rusqlite::params![deployment_id, at],
    )?;
    Ok(changed > 0)
}

/// One account's live device registration on one server, as the lease loop needs it (RLY-2-11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrolledDevice {
    pub deployment_id: String,
    pub device_id: String,
    pub org_ids: Vec<String>,
    /// The account this device was registered for (IST-75). A server can have several.
    pub account_user_id: String,
}

/// Every `(server, account)` this app still holds a `deviceId` on.
///
/// The revoked rows are left out for the same reason `load_approved_browsers` leaves them out: a
/// revoked enrolment has no lease to renew, and asking would only tell the server what it already
/// decided. An org list that will not parse answers as empty rather than failing the whole read —
/// one unreadable row must not stop every other server's lease from starting.
pub fn load_enrollments(conn: &Connection) -> Result<Vec<EnrolledDevice>, EnrollmentError> {
    let mut stmt = conn.prepare(
        "SELECT deployment_id, device_id, org_ids_json, account_user_id
           FROM enrollments
          WHERE revoked_at IS NULL
          ORDER BY deployment_id, enrolled_at, account_user_id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (deployment_id, device_id, org_ids_json, account_user_id) = row?;
        out.push(EnrolledDevice {
            deployment_id,
            device_id,
            org_ids: serde_json::from_str(&org_ids_json).unwrap_or_default(),
            account_user_id,
        });
    }
    Ok(out)
}

/// The live registrations of one server, oldest first.
pub fn enrollments_of(
    conn: &Connection,
    deployment_id: &str,
) -> Result<Vec<EnrolledDevice>, EnrollmentError> {
    Ok(load_enrollments(conn)?
        .into_iter()
        .filter(|row| row.deployment_id == deployment_id)
        .collect())
}

/// The browser key ids still approved for one server, for `confirm::new_browser`'s "이미 승인된
/// 브라우저" line. (Moved from `browser_approval` when P1 removed it.)
///
/// Key ids rather than the friendly names the server's device list carries: the app has the ids
/// locally and would have to ask the server for the names, and a name supplied by the party being
/// guarded against is not a name to put in a security window.
pub fn live_browser_ids(conn: &Connection, deployment_id: &str) -> Result<Vec<String>, EnrollmentError> {
    let mut stmt = conn.prepare(
        "SELECT browser_key_id
           FROM approved_browsers
          WHERE deployment_id = ?1 AND revoked_at IS NULL
          ORDER BY approved_at, browser_key_id",
    )?;
    let rows = stmt.query_map(rusqlite::params![deployment_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Every live approval, in the shape [`ApprovedBrowsers`](crate::transport::ApprovedBrowsers)
/// holds them.
///
/// The join is the point: a browser is only approved *for an account this app has a `deviceId` on
/// for that server*, because `device_id` is the `senderId` of every sealed answer. The join is on
/// `(server, account)` (IST-75), so a browser carries its own account's device id and drops out
/// when that account — and only that account — is disconnected. An approval whose enrolment was
/// revoked drops out of the registry on the next rebuild, and the guard re-reads the registry on
/// every request — so revoking is a write here and nothing else.
pub fn load_approved_browsers(conn: &Connection) -> Result<Vec<ApprovedBrowser>, EnrollmentError> {
    let mut stmt = conn.prepare(
        "SELECT b.deployment_id, b.browser_key_id, b.browser_public_jwk, b.pairing_id, e.device_id,
                b.account_user_id
           FROM approved_browsers b
           JOIN enrollments e
             ON e.deployment_id = b.deployment_id AND e.account_user_id = b.account_user_id
          WHERE b.revoked_at IS NULL AND e.revoked_at IS NULL
          ORDER BY b.deployment_id, b.browser_key_id",
    )?;

    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (deployment_id, browser_key_id, jwk_json, pairing_id, device_id, account_user_id) =
            row?;
        let jwk: PublicJwk =
            serde_json::from_str(&jwk_json).map_err(|_| EnrollmentError::MalformedStoredKey)?;
        let public = jwk_to_public(&jwk).map_err(|_| EnrollmentError::MalformedStoredKey)?;
        out.push(ApprovedBrowser {
            deployment_id,
            browser_key_id,
            identity_public: VerifyingKey::from(public),
            pairing_id,
            device_id,
            account_user_id,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::secrets::InMemorySecretStore;
    use crate::storage::Storage;
    use p256::ecdsa::SigningKey;
    use p256::SecretKey;
    use rand_core::OsRng;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";

    fn browser_jwk() -> PublicJwk {
        let key = SigningKey::from(&SecretKey::random(&mut OsRng));
        crate::crypto::keys::public_to_jwk(&p256::PublicKey::from(key.verifying_key()))
    }

    fn enrollment(deployment_id: &str, browser_key_id: &str) -> Enrollment {
        Enrollment {
            deployment_id: deployment_id.to_string(),
            device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".to_string(),
            account_user_id: "u_alice".to_string(),
            org_ids: vec!["org_a".to_string()],
            browser_key_id: browser_key_id.to_string(),
            browser_public_jwk: browser_jwk(),
            pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg".to_string(),
            at: "2026-09-12T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn an_approval_survives_a_restart_and_comes_back_as_a_registry_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();
        let recorded = enrollment(DEPLOYMENT_A, "brw_19CAqY3_VUp3r-nz-R9mxA");

        {
            let storage = Storage::open_in(dir.path(), &secrets).expect("open");
            ensure_deployment(storage.conn(), DEPLOYMENT_A, &recorded.at).expect("register");
            record(storage.conn(), &recorded).expect("record");
        }

        // The restart is the whole reason these rows exist: the in-memory registry starts empty.
        let storage = Storage::open_in(dir.path(), &secrets).expect("reopen");
        let entries = load_approved_browsers(storage.conn()).expect("load");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].deployment_id, DEPLOYMENT_A);
        assert_eq!(entries[0].browser_key_id, recorded.browser_key_id);
        assert_eq!(entries[0].pairing_id, recorded.pairing_id);
        assert_eq!(entries[0].device_id, recorded.device_id);
    }

    #[test]
    fn re_pairing_replaces_the_approval_rather_than_failing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open");
        let first = enrollment(DEPLOYMENT_A, "brw_19CAqY3_VUp3r-nz-R9mxA");
        ensure_deployment(storage.conn(), DEPLOYMENT_A, &first.at).expect("register");
        record(storage.conn(), &first).expect("first");

        let mut again = enrollment(DEPLOYMENT_A, &first.browser_key_id);
        again.device_id = "dev_zGXqvyeSkOnjFVYyQRmpxw".into();
        again.pairing_id = "pair_8Tdjvus_SJ8G80rLWleiEA".into();
        record(storage.conn(), &again).expect("second");

        let entries = load_approved_browsers(storage.conn()).expect("load");
        assert_eq!(entries.len(), 1, "one row per (server, browser key)");
        assert_eq!(entries[0].device_id, again.device_id);
        assert_eq!(entries[0].pairing_id, again.pairing_id);
    }

    #[test]
    fn two_servers_keep_their_own_registrations() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open");

        // D8: the same browser key id from two servers is two different browsers, and each server
        // issued its own deviceId.
        let mut a = enrollment(DEPLOYMENT_A, "brw_19CAqY3_VUp3r-nz-R9mxA");
        let mut b = enrollment(DEPLOYMENT_B, "brw_19CAqY3_VUp3r-nz-R9mxA");
        b.device_id = "dev_zGXqvyeSkOnjFVYyQRmpxw".into();
        a.at = "2026-09-12T00:00:00.000Z".into();
        b.at = "2026-09-12T00:00:01.000Z".into();

        for e in [&a, &b] {
            ensure_deployment(storage.conn(), &e.deployment_id, &e.at).expect("register");
            record(storage.conn(), e).expect("record");
        }

        let entries = load_approved_browsers(storage.conn()).expect("load");
        assert_eq!(entries.len(), 2);
        assert_ne!(entries[0].device_id, entries[1].device_id);
    }

    #[test]
    fn two_accounts_on_one_server_are_two_connections_and_end_separately() {
        // IST-75: a second account pairing the same server used to overwrite the first one's row.
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open");
        let alice = enrollment(DEPLOYMENT_A, "brw_alice");
        let mut bob = enrollment(DEPLOYMENT_A, "brw_bob");
        bob.account_user_id = "u_bob".into();
        bob.device_id = "dev_bob".into();
        bob.org_ids = vec!["org_b".into()];
        bob.at = "2026-09-12T00:00:01.000Z".into();
        ensure_deployment(storage.conn(), DEPLOYMENT_A, &alice.at).expect("register");
        record(storage.conn(), &alice).expect("alice");
        record(storage.conn(), &bob).expect("bob");

        let rows = load_enrollments(storage.conn()).expect("load");
        assert_eq!(rows.len(), 2, "one row per (server, account)");
        assert_eq!(rows[0].account_user_id, "u_alice");
        assert_eq!(rows[1].account_user_id, "u_bob");
        assert_eq!(rows[1].org_ids, vec!["org_b".to_string()]);

        let browsers = load_approved_browsers(storage.conn()).expect("browsers");
        assert_eq!(browsers.len(), 2);
        let of = |key: &str| browsers.iter().find(|b| b.browser_key_id == key).cloned().unwrap();
        assert_eq!(of("brw_alice").device_id, alice.device_id);
        assert_eq!(of("brw_alice").account_user_id, "u_alice");
        assert_eq!(of("brw_bob").device_id, "dev_bob");
        assert_eq!(of("brw_bob").account_user_id, "u_bob");

        // The same account pairing again replaces its own row, not the other account's.
        let mut bob_again = bob.clone();
        bob_again.device_id = "dev_bob_2".into();
        record(storage.conn(), &bob_again).expect("bob again");
        let rows = load_enrollments(storage.conn()).expect("load");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].device_id, alice.device_id);
        assert_eq!(rows[1].device_id, "dev_bob_2");

        // Disconnecting Bob leaves Alice's registration and browser alone.
        assert!(revoke(storage.conn(), DEPLOYMENT_A, "u_bob", "2026-09-12T02:00:00Z").expect("revoke"));
        let rows = load_enrollments(storage.conn()).expect("load");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].account_user_id, "u_alice");
        let browsers = load_approved_browsers(storage.conn()).expect("browsers");
        assert_eq!(browsers.len(), 1);
        assert_eq!(browsers[0].browser_key_id, "brw_alice");

        // The whole-server disconnect ends the rest.
        assert!(revoke_all(storage.conn(), DEPLOYMENT_A, "2026-09-12T03:00:00Z").expect("all"));
        assert!(load_enrollments(storage.conn()).expect("load").is_empty());
    }

    #[test]
    fn a_revoked_enrolment_or_browser_drops_out_of_the_registry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open");
        let e = enrollment(DEPLOYMENT_A, "brw_19CAqY3_VUp3r-nz-R9mxA");
        ensure_deployment(storage.conn(), DEPLOYMENT_A, &e.at).expect("register");
        record(storage.conn(), &e).expect("record");

        storage
            .conn()
            .execute(
                "UPDATE approved_browsers SET revoked_at = '2026-09-12T01:00:00Z'",
                [],
            )
            .expect("revoke the browser");
        assert!(load_approved_browsers(storage.conn()).expect("load").is_empty());

        storage
            .conn()
            .execute("UPDATE approved_browsers SET revoked_at = NULL", [])
            .expect("un-revoke");
        storage
            .conn()
            .execute(
                "UPDATE enrollments SET revoked_at = '2026-09-12T01:00:00Z'",
                [],
            )
            .expect("revoke the device");
        assert!(
            load_approved_browsers(storage.conn()).expect("load").is_empty(),
            "a browser is only approved for a server this app still has a deviceId on"
        );
    }

    #[test]
    fn a_server_nobody_registered_is_not_registered() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open");

        assert!(!is_registered(storage.conn(), DEPLOYMENT_A).expect("query"));
        ensure_deployment(storage.conn(), DEPLOYMENT_A, "2026-09-12T00:00:00Z").expect("add");
        assert!(is_registered(storage.conn(), DEPLOYMENT_A).expect("query"));
        // Idempotent — a second deep link from the same server must not ask again or fail.
        ensure_deployment(storage.conn(), DEPLOYMENT_A, "2026-09-12T00:00:00Z").expect("again");
    }
}
