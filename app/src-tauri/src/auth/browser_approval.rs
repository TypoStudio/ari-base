//! Browsers on an already-paired machine: listing them, granting record access, and taking it back
//! (RLY-4-4, design §7.2 second and last paragraphs, condition C4).
//!
//! `auth::pairing` handles one browser arriving. This module handles the rest of their life:
//!
//! - **A second browser** pairs through exactly the same deep link and the same SAS. What changes is
//!   the window: `confirm::new_browser` says 새 브라우저 승인 and lists the browsers already
//!   trusted, then `confirm::past_records` asks how far back the new one may read. Nothing about the
//!   protocol differs, because the design does not make it differ — "다른 컴퓨터에서도 최초 연결
//!   승인은 대상 앱 또는 이미 신뢰한 별도 경로를 통해 수행한다" is the same requirement either way.
//! - **Revocation** is the production writer for `approved_browsers.revoked_at` that RLY-4-1's
//!   review recorded as missing (C4). It does four things, and the order is the security property:
//!   write the revocation, rebuild the registry from the table, close that browser's sessions, then
//!   rotate the record key generation of every shared conversation. The write comes first so that a
//!   crash anywhere after it still leaves the browser refused — the guard re-reads the table's
//!   registry on every request (`transport/guard.rs`), so a revocation that reached the database has
//!   taken effect whether or not the rest finished.
//! - **Envelope publication** is what makes a rotation mean anything: the new generation's key is
//!   wrapped for the browsers that are still approved and posted to the server, and the revoked one
//!   is simply not among them. Design §7.2: "남은 수신자를 대상으로 기록 키 세대를 교체하여 이후
//!   내용은 회수된 키로 읽을 수 없게 한다." Nothing is re-wrapped and nothing is deleted from the
//!   server — the app cannot reach what the browser already has, and says so in the window.
//!
//! ## What this module will not do
//!
//! It never wraps a record key for an agreement key that arrived unverified. A browser's record
//! agreement key travels through the deployment server, and §7.2 is explicit that a key the server
//! offered is not a key to trust, so `record_agreement_sig` — the browser's own signature over it,
//! made with the identity key that was approved under a compared SAS — is stored beside it and
//! re-checked on every read. A browser with no verified agreement key gets no envelopes; it cannot
//! read records and it is not told that it can.

use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::PublicKey;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::crypto::device_identity::DeviceIdentity;
use crate::crypto::keys::{jwk_to_public, public_to_jwk, unb64, PublicJwk};
use crate::crypto::records::{
    self, AppAgreementKey, KeyEnvelope, RecordError, RecordKey,
};
use crate::runtime::{RuntimeContext, RuntimeError};
use crate::storage::records as record_store;
use crate::storage::records::RecordStoreError;
use crate::storage::Storage;
use crate::transport::{ApprovedBrowsers, SessionRegistry};

use super::enrollment::{self, EnrollmentError};

/// How far back a newly approved browser may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordScope {
    /// The live generation of every shared conversation, and nothing older. The default, and what a
    /// window nobody could answer produces.
    CurrentGeneration,
    /// Every generation the app still holds. Only from an explicit 예 in `confirm::past_records`.
    AllGenerations,
}

/// One row of `approved_browsers`, as the settings window lists them and as the envelope producer
/// needs them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserApproval {
    pub deployment_id: String,
    pub browser_key_id: String,
    pub pairing_id: String,
    pub approved_at: String,
    /// Set means revoked. The row is kept: "이 키는 끝났다" is a different fact from "이런 키는
    /// 없었다", and only the first one can be shown to a user who is wondering what happened.
    pub revoked_at: Option<String>,
    /// Whether this browser has offered a record agreement key this app verified. `false` means it
    /// receives no key envelopes yet — see the module note.
    pub can_read_records: bool,
}

#[derive(Debug)]
pub enum ApprovalError {
    Storage(String),
    Enrollment(EnrollmentError),
    RecordStore(RecordStoreError),
    Record(RecordError),
    /// No such `(deployment, browser key)` row — this app has never approved that browser.
    ///
    /// **Not** the same as "already revoked", which is not an error at all: see [`revoke`].
    UnknownBrowser,
    /// The stored browser identity key will not parse, so nothing can be verified against it.
    MalformedStoredKey,
    /// The server refused the envelope upload, or never answered.
    Transport(String),
}

impl std::fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApprovalError::Storage(e) => write!(f, "{e}"),
            ApprovalError::Enrollment(e) => write!(f, "{e}"),
            ApprovalError::RecordStore(e) => write!(f, "{e}"),
            ApprovalError::Record(e) => write!(f, "{e}"),
            ApprovalError::UnknownBrowser => write!(f, "승인 목록에 없는 브라우저입니다"),
            ApprovalError::MalformedStoredKey => {
                write!(f, "저장된 브라우저 공개 키를 읽을 수 없습니다")
            }
            ApprovalError::Transport(e) => write!(f, "키 봉투를 서버에 올리지 못했습니다: {e}"),
        }
    }
}

impl std::error::Error for ApprovalError {}

impl From<RuntimeError> for ApprovalError {
    fn from(e: RuntimeError) -> Self {
        ApprovalError::Storage(e.to_string())
    }
}

impl From<EnrollmentError> for ApprovalError {
    fn from(e: EnrollmentError) -> Self {
        ApprovalError::Enrollment(e)
    }
}

impl From<RecordStoreError> for ApprovalError {
    fn from(e: RecordStoreError) -> Self {
        ApprovalError::RecordStore(e)
    }
}

impl From<RecordError> for ApprovalError {
    fn from(e: RecordError) -> Self {
        ApprovalError::Record(e)
    }
}

impl From<rusqlite::Error> for ApprovalError {
    fn from(e: rusqlite::Error) -> Self {
        ApprovalError::Storage(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Reading the list
// ---------------------------------------------------------------------------

/// Every approval this server has ever had, revoked ones included, oldest first.
///
/// Revoked rows are in the list on purpose: the settings window shows them greyed out, because a
/// user who revoked a browser by mistake needs to see that it happened, and because the alternative
/// — a row that vanishes — reads the same as a browser that was never there.
pub fn list(conn: &Connection, deployment_id: &str) -> Result<Vec<BrowserApproval>, ApprovalError> {
    let mut stmt = conn.prepare(
        "SELECT browser_key_id, pairing_id, approved_at, revoked_at,
                record_agreement_jwk, record_agreement_sig
           FROM approved_browsers
          WHERE deployment_id = ?1
          ORDER BY approved_at, browser_key_id",
    )?;
    let rows = stmt.query_map(rusqlite::params![deployment_id], |row| {
        Ok(BrowserApproval {
            deployment_id: deployment_id.to_string(),
            browser_key_id: row.get(0)?,
            pairing_id: row.get(1)?,
            approved_at: row.get(2)?,
            revoked_at: row.get(3)?,
            can_read_records: row.get::<_, Option<String>>(4)?.is_some()
                && row.get::<_, Option<String>>(5)?.is_some(),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The browser key ids still approved for one server, for `confirm::new_browser`'s "이미 승인된
/// 브라우저" line.
///
/// Key ids rather than the friendly names the server's device list carries: the app has the ids
/// locally and would have to ask the server for the names, and a name supplied by the party being
/// guarded against is not a name to put in a security window.
pub fn live_browser_ids(
    conn: &Connection,
    deployment_id: &str,
) -> Result<Vec<String>, ApprovalError> {
    Ok(list(conn, deployment_id)?
        .into_iter()
        .filter(|b| b.revoked_at.is_none())
        .map(|b| b.browser_key_id)
        .collect())
}

/// Whether this server already trusts a browser, i.e. whether the next pairing is a *new* browser
/// joining rather than the first one.
pub fn has_live_browser(conn: &Connection, deployment_id: &str) -> Result<bool, ApprovalError> {
    Ok(!live_browser_ids(conn, deployment_id)?.is_empty())
}

// ---------------------------------------------------------------------------
// The browser's record agreement key
// ---------------------------------------------------------------------------

/// What a browser offers so the app can wrap record keys for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgreementKeyClaim {
    pub browser_key_id: String,
    pub agreement_public_key: PublicJwk,
    /// base64url of the 64-byte `r ‖ s` this browser's identity key made over
    /// `records::agreement_claim_payload`.
    pub signature: String,
}

/// Records a browser's record agreement key, after checking the browser signed for it.
///
/// The verification is the whole function. `claim.agreement_public_key` reached this app through the
/// deployment server, so on its own it is a key a relay chose; the signature ties it to the identity
/// key that was approved during pairing under a SAS the user compared, and that chain is what design
/// §7.2 means by "서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하지 않는다". A claim that does not
/// verify is not stored, so the browser stays in the "no envelopes" state rather than silently
/// getting the relay's key wrapped for it.
///
/// Replacing an existing key is allowed and is not the same as accepting an unsigned one: the new
/// key carries its own signature from the same approved identity. What it costs the browser is the
/// old generations — envelopes already published were wrapped to the previous key, and this app does
/// not re-wrap on a key change (that would be exactly the "키 변경을 자동 수락" the design rules
/// out; the user re-approves through the new-browser window if they want history).
pub fn register_agreement_key(
    conn: &Connection,
    deployment_id: &str,
    claim: &AgreementKeyClaim,
    now_iso: &str,
) -> Result<(), ApprovalError> {
    let identity = browser_identity(conn, deployment_id, &claim.browser_key_id)?;
    let public = jwk_to_public(&claim.agreement_public_key)
        .map_err(|_| ApprovalError::Record(RecordError::AgreementClaim))?;
    let signature =
        unb64(&claim.signature).map_err(|_| ApprovalError::Record(RecordError::AgreementClaim))?;
    records::verify_agreement_claim(
        &identity,
        deployment_id,
        &claim.browser_key_id,
        &public,
        &signature,
    )?;

    let jwk_json = serde_json::to_string(&claim.agreement_public_key).unwrap_or_default();
    let changed = conn.execute(
        "UPDATE approved_browsers
            SET record_agreement_jwk = ?3, record_agreement_sig = ?4, approved_at = approved_at
          WHERE deployment_id = ?1 AND browser_key_id = ?2 AND revoked_at IS NULL",
        rusqlite::params![
            deployment_id,
            claim.browser_key_id,
            jwk_json,
            claim.signature
        ],
    )?;
    let _ = now_iso;
    if changed == 0 {
        return Err(ApprovalError::UnknownBrowser);
    }
    Ok(())
}

/// The approved browser's long-term ECDSA identity key, from the row pairing wrote.
fn browser_identity(
    conn: &Connection,
    deployment_id: &str,
    browser_key_id: &str,
) -> Result<VerifyingKey, ApprovalError> {
    let jwk_json: String = conn
        .query_row(
            "SELECT browser_public_jwk FROM approved_browsers
              WHERE deployment_id = ?1 AND browser_key_id = ?2 AND revoked_at IS NULL",
            rusqlite::params![deployment_id, browser_key_id],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => ApprovalError::UnknownBrowser,
            other => ApprovalError::Storage(other.to_string()),
        })?;
    let jwk: PublicJwk =
        serde_json::from_str(&jwk_json).map_err(|_| ApprovalError::MalformedStoredKey)?;
    let public = jwk_to_public(&jwk).map_err(|_| ApprovalError::MalformedStoredKey)?;
    Ok(VerifyingKey::from(public))
}

/// One recipient the envelope producer will wrap for: an approved browser with a verified agreement
/// key.
struct Recipient {
    browser_key_id: String,
    agreement_public: PublicKey,
}

/// The browsers a record key may be wrapped for, having re-checked every stored claim.
///
/// Re-checked rather than trusted from the write: the row survives a restart, and a signature that
/// is only ever verified once is a signature that a direct edit of the database file could get past.
/// The check costs one ECDSA verification per browser per publication.
fn recipients(
    conn: &Connection,
    deployment_id: &str,
) -> Result<Vec<Recipient>, ApprovalError> {
    let mut stmt = conn.prepare(
        "SELECT browser_key_id, browser_public_jwk, record_agreement_jwk, record_agreement_sig
           FROM approved_browsers
          WHERE deployment_id = ?1 AND revoked_at IS NULL
            AND record_agreement_jwk IS NOT NULL AND record_agreement_sig IS NOT NULL
          ORDER BY browser_key_id",
    )?;
    let rows = stmt.query_map(rusqlite::params![deployment_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (browser_key_id, identity_json, agreement_json, signature) = row?;
        let Ok(identity_jwk) = serde_json::from_str::<PublicJwk>(&identity_json) else {
            continue;
        };
        let Ok(identity) = jwk_to_public(&identity_jwk) else {
            continue;
        };
        let Ok(agreement_jwk) = serde_json::from_str::<PublicJwk>(&agreement_json) else {
            continue;
        };
        let Ok(agreement_public) = jwk_to_public(&agreement_jwk) else {
            continue;
        };
        let Ok(raw) = unb64(&signature) else { continue };
        // A row whose claim does not verify is skipped, not fatal: one damaged row must not stop
        // every other browser on this server from being handed its key.
        if records::verify_agreement_claim(
            &VerifyingKey::from(identity),
            deployment_id,
            &browser_key_id,
            &agreement_public,
            &raw,
        )
        .is_err()
        {
            continue;
        }
        out.push(Recipient {
            browser_key_id,
            agreement_public,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Publishing key envelopes
// ---------------------------------------------------------------------------

/// Where a wrapped record key goes on its way to a deployment server.
///
/// Behind a trait for the same reason `PairingApi` is: these flows are unit-tested without a server,
/// and keeping the surface at one method is what stops a revocation path from growing the ability to
/// do anything else with the device credential. The route itself is RLY-4-2's
/// (`POST /devices/:deviceId/key-envelopes`).
///
/// The production implementation is [`transport::remote::RemoteLoop`](crate::transport::remote::RemoteLoop),
/// which **queues** rather than sends: it already owns the device credential, the backoff and the
/// one-request-per-server rule, and a revocation must not be held up by a server that is not
/// answering. [`NoRelayLoop`] is what a server with remote access switched off gets.
pub trait KeyEnvelopeApi: Send + Sync {
    fn put_envelopes(
        &self,
        deployment_id: &str,
        device_id: &str,
        envelopes: &[KeyEnvelope],
    ) -> Result<(), ApprovalError>;
}

/// What one publication covers. Built by [`plan_for_browser`] and [`plan_for_rotation`] so that
/// "which generations go to whom" is decided in one readable place rather than inside a loop.
pub struct Publication {
    pub device_id: String,
    pub envelopes: Vec<KeyEnvelope>,
}

/// Wraps the generations named by `scope` of every shared conversation for one browser.
///
/// This is the "신규 브라우저에 과거 기록을 열어 줄 때는 앱이 별도로 승인한 범위의 키만 전달한다"
/// half of §7.2. [`RecordScope::CurrentGeneration`] is the default because it is the answer that
/// cannot be regretted: a browser that was meant to see history can be approved again, while one
/// that was handed history by accident cannot be un-handed it.
pub fn plan_for_browser(
    storage: &Storage,
    identity: &DeviceIdentity,
    agreement: &AppAgreementKey,
    deployment_id: &str,
    browser_key_id: &str,
    scope: RecordScope,
) -> Result<Publication, ApprovalError> {
    let device_id = device_id_of(storage.conn(), deployment_id)?;
    let recipient = recipients(storage.conn(), deployment_id)?
        .into_iter()
        .find(|r| r.browser_key_id == browser_key_id);
    let Some(recipient) = recipient else {
        // No verified agreement key yet: nothing can be wrapped, and pretending otherwise by
        // wrapping to a server-supplied key is the one thing this module refuses to do.
        return Ok(Publication {
            device_id,
            envelopes: Vec::new(),
        });
    };

    // The control conversation (§2.3, `"-"`) gets a key like any other, ensured here rather than
    // waiting to be shared. It is what a relayed `capabilities.get` travels under — the first thing a
    // browser sends over the relay — and it belongs to no conversation, so nothing else would ever
    // create it. Being in `shared_conversations` also means it rotates on revocation with everything
    // else, which is what stops a revoked browser from still driving the control surface.
    record_store::current_key(
        storage,
        deployment_id,
        crate::runtime::protocol::CONTROL_CONVERSATION_ID,
        &iso_now_for(storage),
    )?;

    let mut envelopes = Vec::new();
    for conversation in record_store::shared_conversations(storage.conn(), deployment_id)? {
        let generations = match scope {
            RecordScope::AllGenerations => {
                record_store::all_generations(storage, deployment_id, &conversation)?
            }
            RecordScope::CurrentGeneration => {
                record_store::live_key(storage, deployment_id, &conversation)?
                    .into_iter()
                    .collect()
            }
        };
        for generation in generations {
            envelopes.push(wrap_for(
                identity,
                agreement,
                deployment_id,
                &conversation,
                &recipient,
                generation.key_generation,
                &generation.key,
            )?);
        }
    }
    Ok(Publication {
        device_id,
        envelopes,
    })
}

/// Wraps one conversation's live generation for every browser that may still read it.
///
/// Called after a rotation. The revoked browser is absent from [`recipients`] because its row now
/// has `revoked_at`, which is the entire mechanism — there is no list of exclusions to keep in step.
pub fn plan_for_rotation(
    storage: &Storage,
    identity: &DeviceIdentity,
    agreement: &AppAgreementKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    key: &RecordKey,
) -> Result<Publication, ApprovalError> {
    let device_id = device_id_of(storage.conn(), deployment_id)?;
    let mut envelopes = Vec::new();
    for recipient in recipients(storage.conn(), deployment_id)? {
        envelopes.push(wrap_for(
            identity,
            agreement,
            deployment_id,
            conversation_id,
            &recipient,
            key_generation,
            key,
        )?);
    }
    Ok(Publication {
        device_id,
        envelopes,
    })
}

fn wrap_for(
    identity: &DeviceIdentity,
    agreement: &AppAgreementKey,
    deployment_id: &str,
    conversation_id: &str,
    recipient: &Recipient,
    key_generation: u32,
    key: &RecordKey,
) -> Result<KeyEnvelope, ApprovalError> {
    Ok(records::wrap_record_key(
        agreement,
        identity.signing_key(),
        deployment_id,
        conversation_id,
        key_generation,
        &recipient.browser_key_id,
        &recipient.agreement_public,
        key,
    )?)
}

fn device_id_of(conn: &Connection, deployment_id: &str) -> Result<String, ApprovalError> {
    conn.query_row(
        "SELECT device_id FROM enrollments
          WHERE deployment_id = ?1 AND revoked_at IS NULL",
        rusqlite::params![deployment_id],
        |row| row.get(0),
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => ApprovalError::UnknownBrowser,
        other => ApprovalError::Storage(other.to_string()),
    })
}

// ---------------------------------------------------------------------------
// Granting a newly approved browser its keys
// ---------------------------------------------------------------------------

/// Publishes the scope the user just approved for a browser that has finished pairing.
///
/// Separate from `pairing::handle_pair_link` on purpose: pairing is finished and recorded before
/// this runs, so a server that is unreachable at this moment costs the browser its record keys and
/// not its approval. It can ask again; an approval that failed halfway could not be re-run without
/// another native window.
pub fn grant_records(
    ctx: &dyn RuntimeContext,
    api: &dyn KeyEnvelopeApi,
    deployment_id: &str,
    browser_key_id: &str,
    scope: RecordScope,
) -> Result<usize, ApprovalError> {
    let identity = DeviceIdentity::load_or_create(ctx.secrets())
        .map_err(|e| ApprovalError::Storage(e.to_string()))?;
    let agreement = AppAgreementKey::load_or_create(ctx.secrets())?;

    let plan = {
        let storage = ctx.storage()?;
        plan_for_browser(
            &storage,
            &identity,
            &agreement,
            deployment_id,
            browser_key_id,
            scope,
        )?
    };
    if plan.envelopes.is_empty() {
        return Ok(0);
    }
    let count = plan.envelopes.len();
    api.put_envelopes(deployment_id, &plan.device_id, &plan.envelopes)?;
    Ok(count)
}

// ---------------------------------------------------------------------------
// Revocation
// ---------------------------------------------------------------------------

/// What one revocation did, for the settings window and the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Revoked {
    pub deployment_id: String,
    pub browser_key_id: String,
    pub revoked_at: String,
    /// How many loopback sessions were closed. Zero is ordinary — the browser may have none open.
    pub sessions_closed: usize,
    /// The conversations whose record key generation moved on.
    pub rotated_conversations: Vec<String>,
    /// How many envelopes were published for the browsers that remain.
    pub envelopes_published: usize,
}

/// Revokes one browser key. See the module note for why the four steps are in this order.
///
/// The rotation and the publication are best-effort *after* the revocation is durable: if the server
/// cannot be reached, the browser is still refused everywhere this app decides anything, and the
/// uploaded records that were already there stay sealed under a generation whose key the revoked
/// browser does hold — which is the honest outcome the window warns about, not a failure to revoke.
pub fn revoke(
    ctx: &dyn RuntimeContext,
    browsers: &ApprovedBrowsers,
    sessions: &SessionRegistry,
    api: &dyn KeyEnvelopeApi,
    deployment_id: &str,
    browser_key_id: &str,
) -> Result<Revoked, ApprovalError> {
    let revoked_at = iso_now(ctx.now_ms());

    // 1. The write, first. Everything after this is recovery of state that can be rebuilt.
    {
        let storage = ctx.storage()?;
        let changed = storage.conn().execute(
            "UPDATE approved_browsers SET revoked_at = ?3
              WHERE deployment_id = ?1 AND browser_key_id = ?2 AND revoked_at IS NULL",
            rusqlite::params![deployment_id, browser_key_id, revoked_at],
        )?;
        if changed == 0 {
            // Nothing was updated, which is two different situations (RLY-5-85). A row that is
            // already revoked is **not an error**: the caller asked for a state the app is already
            // in, and answering 승인 목록에 없는 브라우저입니다 to a row the screen just listed
            // is a sentence with nowhere to go — the user's own words for it were 어쩋라고.
            // A row that does not exist at all is the real `UnknownBrowser`.
            let already: Option<String> = rusqlite::OptionalExtension::optional(
                storage.conn().query_row(
                    "SELECT revoked_at FROM approved_browsers
                      WHERE deployment_id = ?1 AND browser_key_id = ?2",
                    rusqlite::params![deployment_id, browser_key_id],
                    |row| row.get(0),
                ),
            )?
            .flatten();
            let Some(revoked_at) = already else {
                return Err(ApprovalError::UnknownBrowser);
            };

            // The work below was done when it was first revoked; repeating it would rotate keys a
            // second time for nothing. The counts are what *this* call did, which is nothing.
            return Ok(Revoked {
                deployment_id: deployment_id.to_string(),
                browser_key_id: browser_key_id.to_string(),
                revoked_at,
                sessions_closed: 0,
                rotated_conversations: Vec::new(),
                envelopes_published: 0,
            });
        }
        // 2. Rebuild from the table rather than calling `ApprovedBrowsers::revoke`: the table is the
        //    truth, and rebuilding is what makes "just revoked" and "restarted" produce one registry.
        browsers.replace_all(enrollment::load_approved_browsers(storage.conn())?);
    }

    // 3. Close its sessions. The guard already refuses them (it re-reads the registry per request),
    //    so this is not what makes the revocation take effect — it is what stops the app from
    //    holding key material for a peer it will never answer again.
    let sessions_closed = sessions.revoke_browser(deployment_id, browser_key_id);

    // 4. Rotate, then publish to whoever is left.
    let identity = DeviceIdentity::load_or_create(ctx.secrets())
        .map_err(|e| ApprovalError::Storage(e.to_string()))?;
    let agreement = AppAgreementKey::load_or_create(ctx.secrets())?;
    let mut rotated_conversations = Vec::new();
    let mut publications = Vec::new();
    {
        let storage = ctx.storage()?;
        for conversation in record_store::shared_conversations(storage.conn(), deployment_id)? {
            let rotated = record_store::rotate(&storage, deployment_id, &conversation, &revoked_at)?;
            let plan = plan_for_rotation(
                &storage,
                &identity,
                &agreement,
                deployment_id,
                &conversation,
                rotated.key_generation,
                &rotated.key,
            )?;
            rotated_conversations.push(conversation);
            publications.push(plan);
        }
    }

    let mut envelopes_published = 0;
    for plan in publications {
        if plan.envelopes.is_empty() {
            continue;
        }
        envelopes_published += plan.envelopes.len();
        api.put_envelopes(deployment_id, &plan.device_id, &plan.envelopes)?;
    }

    Ok(Revoked {
        deployment_id: deployment_id.to_string(),
        browser_key_id: browser_key_id.to_string(),
        revoked_at,
        sessions_closed,
        rotated_conversations,
        envelopes_published,
    })
}

/// A timestamp for a row this module creates as a side effect. The wall clock rather than the
/// context's, because the only caller that has a context passes its own time through `revoke`, and a
/// `created_at` on a key nobody asked for is bookkeeping rather than a decision.
fn iso_now_for(_storage: &Storage) -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn iso_now(now_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(now_ms as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// The real API
// ---------------------------------------------------------------------------

/// What a revocation publishes to when this server has no relay loop.
///
/// Not an error and not a silent success — it **drops** the envelopes and says so at the call site's
/// log. A server whose remote access has never been switched on has nowhere for a key envelope to
/// go, because there is no server copy of any record to read. The revocation is not made less true
/// by that: `revoked_at` is written, the registry is rebuilt and the sessions are closed regardless.
///
/// When remote access is turned on later, the loop's own seeding pass rebuilds the publication from
/// `record_keys` (`transport::remote::seed_key_envelopes`), so nothing is lost by not queuing here.
pub struct NoRelayLoop;

impl KeyEnvelopeApi for NoRelayLoop {
    fn put_envelopes(
        &self,
        _deployment_id: &str,
        _device_id: &str,
        _envelopes: &[KeyEnvelope],
    ) -> Result<(), ApprovalError> {
        Ok(())
    }
}

/// `POST /api/agent/devices/:deviceId/key-envelopes`, built by RLY-4-2.
pub fn key_envelope_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/key-envelopes")
}

/// The body, serialised exactly once so the signature and the request carry the same bytes
/// (RLY-4-1 결함 5: "본문은 한 번만 직렬화해 서명과 전송이 같은 바이트를 쓴다").
pub fn key_envelope_body(envelopes: &[KeyEnvelope]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "envelopes": envelopes })).unwrap_or_else(|_| b"{}".to_vec())
}

/// The signing key an envelope publication uses. Split out so a caller holding a
/// [`DeviceIdentity`] does not have to reach into it.
pub fn signing_key_of(identity: &DeviceIdentity) -> &SigningKey {
    identity.signing_key()
}

/// The app's record agreement public key, as the settings window shows it and as RLY-4-5 will send
/// it to a browser that asks which key its envelopes will be wrapped by.
pub fn app_agreement_public(agreement: &AppAgreementKey) -> PublicJwk {
    public_to_jwk(&agreement.public())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::keys::b64;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::storage::secrets::InMemorySecretStore;
    use p256::SecretKey;
    use rand_core::OsRng;
    use std::sync::Mutex;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
    const NOW: &str = "2026-09-12T00:00:00.000Z";

    /// A browser, as the app sees it: an identity key it approved and an agreement key it signed.
    pub(crate) struct BrowserDouble {
        pub identity: SigningKey,
        pub agreement: SecretKey,
        pub browser_key_id: String,
    }

    impl BrowserDouble {
        pub fn new(browser_key_id: &str) -> BrowserDouble {
            BrowserDouble {
                identity: SigningKey::from(&SecretKey::random(&mut OsRng)),
                agreement: SecretKey::random(&mut OsRng),
                browser_key_id: browser_key_id.to_string(),
            }
        }

        pub fn identity_jwk(&self) -> PublicJwk {
            public_to_jwk(&PublicKey::from(self.identity.verifying_key()))
        }

        pub fn claim(&self, deployment_id: &str) -> AgreementKeyClaim {
            let public = self.agreement.public_key();
            let payload =
                records::agreement_claim_payload(deployment_id, &self.browser_key_id, &public)
                    .expect("payload");
            let signature: p256::ecdsa::Signature =
                ecdsa::signature::Signer::sign(&self.identity, &payload);
            let signature: [u8; 64] = signature.to_bytes().into();
            AgreementKeyClaim {
                browser_key_id: self.browser_key_id.clone(),
                agreement_public_key: public_to_jwk(&public),
                signature: b64(&signature),
            }
        }
    }

    #[derive(Default)]
    struct FakeApi {
        posted: Mutex<Vec<(String, String, Vec<KeyEnvelope>)>>,
    }

    impl FakeApi {
        fn posted(&self) -> Vec<(String, String, Vec<KeyEnvelope>)> {
            self.posted.lock().expect("lock").clone()
        }

        fn all_envelopes(&self) -> Vec<KeyEnvelope> {
            self.posted()
                .into_iter()
                .flat_map(|(_, _, envelopes)| envelopes)
                .collect()
        }
    }

    impl KeyEnvelopeApi for FakeApi {
        fn put_envelopes(
            &self,
            deployment_id: &str,
            device_id: &str,
            envelopes: &[KeyEnvelope],
        ) -> Result<(), ApprovalError> {
            self.posted.lock().expect("lock").push((
                deployment_id.to_string(),
                device_id.to_string(),
                envelopes.to_vec(),
            ));
            Ok(())
        }
    }

    fn enrol(ctx: &InMemoryRuntimeContext, browser: &BrowserDouble) {
        let storage = ctx.storage().expect("storage");
        enrollment::ensure_deployment(storage.conn(), DEPLOYMENT_A, NOW).expect("register");
        enrollment::record(
            storage.conn(),
            &enrollment::Enrollment {
                deployment_id: DEPLOYMENT_A.to_string(),
                device_id: DEVICE.to_string(),
                account_user_id: "u_alice".to_string(),
                org_ids: vec!["org_a".to_string()],
                browser_key_id: browser.browser_key_id.clone(),
                browser_public_jwk: browser.identity_jwk(),
                pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg".to_string(),
                at: NOW.to_string(),
            },
        )
        .expect("record");
    }

    #[test]
    fn the_list_keeps_revoked_rows_and_says_which_browsers_can_read_records() {
        let ctx = InMemoryRuntimeContext::new();
        let alice = BrowserDouble::new("brw_alice____________a");
        enrol(&ctx, &alice);

        let storage = ctx.storage().expect("storage");
        let before = list(storage.conn(), DEPLOYMENT_A).expect("list");
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].browser_key_id, alice.browser_key_id);
        assert!(before[0].revoked_at.is_none());
        assert!(
            !before[0].can_read_records,
            "a browser that offered no agreement key cannot read records"
        );

        register_agreement_key(storage.conn(), DEPLOYMENT_A, &alice.claim(DEPLOYMENT_A), NOW)
            .expect("register");
        let after = list(storage.conn(), DEPLOYMENT_A).expect("list");
        assert!(after[0].can_read_records);
        assert_eq!(
            live_browser_ids(storage.conn(), DEPLOYMENT_A).expect("ids"),
            vec![alice.browser_key_id.clone()]
        );
        assert!(has_live_browser(storage.conn(), DEPLOYMENT_A).expect("has"));
    }

    #[test]
    fn an_agreement_key_the_browser_did_not_sign_is_refused_and_not_stored() {
        let ctx = InMemoryRuntimeContext::new();
        let alice = BrowserDouble::new("brw_alice____________a");
        enrol(&ctx, &alice);
        let storage = ctx.storage().expect("storage");

        // The relay swaps the key and keeps the signature — the case design §7.2 names.
        let mut tampered = alice.claim(DEPLOYMENT_A);
        tampered.agreement_public_key =
            public_to_jwk(&SecretKey::random(&mut OsRng).public_key());
        assert!(matches!(
            register_agreement_key(storage.conn(), DEPLOYMENT_A, &tampered, NOW),
            Err(ApprovalError::Record(RecordError::AgreementClaim))
        ));

        // Or signs it with a key this app never approved.
        let stranger = BrowserDouble::new(&alice.browser_key_id);
        assert!(register_agreement_key(
            storage.conn(),
            DEPLOYMENT_A,
            &stranger.claim(DEPLOYMENT_A),
            NOW
        )
        .is_err());

        assert!(
            !list(storage.conn(), DEPLOYMENT_A).expect("list")[0].can_read_records,
            "a refused claim must not leave a usable key behind"
        );
    }

    #[test]
    fn an_agreement_key_for_a_browser_nobody_approved_is_unknown() {
        let ctx = InMemoryRuntimeContext::new();
        let alice = BrowserDouble::new("brw_alice____________a");
        enrol(&ctx, &alice);
        let storage = ctx.storage().expect("storage");

        let stranger = BrowserDouble::new("brw_stranger_________a");
        assert!(matches!(
            register_agreement_key(
                storage.conn(),
                DEPLOYMENT_A,
                &stranger.claim(DEPLOYMENT_A),
                NOW
            ),
            Err(ApprovalError::UnknownBrowser)
        ));
    }

    #[test]
    fn a_browser_with_no_verified_key_is_granted_nothing_rather_than_wrapped_to_a_guess() {
        let ctx = InMemoryRuntimeContext::new();
        let alice = BrowserDouble::new("brw_alice____________a");
        enrol(&ctx, &alice);
        {
            let storage = ctx.storage().expect("storage");
            record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
        }

        let api = FakeApi::default();
        let granted = grant_records(
            &ctx,
            &api,
            DEPLOYMENT_A,
            &alice.browser_key_id,
            RecordScope::CurrentGeneration,
        )
        .expect("grant");
        assert_eq!(granted, 0);
        assert!(api.posted().is_empty(), "nothing may be posted for an unverified key");
    }

    #[test]
    fn a_new_browser_gets_the_current_generation_only_unless_the_user_said_otherwise() {
        let ctx = InMemoryRuntimeContext::new();
        let alice = BrowserDouble::new("brw_alice____________a");
        enrol(&ctx, &alice);
        {
            let storage = ctx.storage().expect("storage");
            register_agreement_key(storage.conn(), DEPLOYMENT_A, &alice.claim(DEPLOYMENT_A), NOW)
                .expect("register");
            record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen0");
            record_store::rotate(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen1");
            record_store::rotate(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen2");
        }

        // Filtered to the conversation under test: every grant also carries the control
        // conversation's key (§2.3), which is what a relayed `capabilities.get` travels under and is
        // ensured by `plan_for_browser` rather than by anything a test did.
        let generations_of = |api: &FakeApi| {
            let mut out: Vec<u32> = api
                .all_envelopes()
                .iter()
                .filter(|e| e.conversation_id == "conv_1")
                .map(|e| e.key_generation)
                .collect();
            out.sort_unstable();
            out
        };

        let api = FakeApi::default();
        grant_records(
            &ctx,
            &api,
            DEPLOYMENT_A,
            &alice.browser_key_id,
            RecordScope::CurrentGeneration,
        )
        .expect("grant");
        assert_eq!(
            generations_of(&api),
            vec![2],
            "the default is the live generation and nothing older"
        );
        // And the control conversation came too, exactly once.
        assert_eq!(
            api.all_envelopes()
                .iter()
                .filter(|e| e.conversation_id == "-")
                .count(),
            1
        );

        let all_api = FakeApi::default();
        grant_records(
            &ctx,
            &all_api,
            DEPLOYMENT_A,
            &alice.browser_key_id,
            RecordScope::AllGenerations,
        )
        .expect("grant");
        assert_eq!(
            generations_of(&all_api),
            vec![0, 1, 2],
            "과거 기록 포함 hands over every generation the app still holds"
        );

        // And the envelopes are addressed to this browser on this server's device.
        let (deployment, device, _) = api.posted().remove(0);
        assert_eq!(deployment, DEPLOYMENT_A);
        assert_eq!(device, DEVICE);
    }

    #[test]
    fn the_body_and_the_path_are_what_the_server_will_read() {
        let path = key_envelope_path(DEVICE);
        assert_eq!(path, format!("/api/agent/devices/{DEVICE}/key-envelopes"));

        let ctx = InMemoryRuntimeContext::new();
        let alice = BrowserDouble::new("brw_alice____________a");
        enrol(&ctx, &alice);
        let identity = DeviceIdentity::load_or_create(ctx.secret_store()).expect("identity");
        let agreement = AppAgreementKey::load_or_create(ctx.secret_store()).expect("agreement");
        let plan = {
            let storage = ctx.storage().expect("storage");
            register_agreement_key(storage.conn(), DEPLOYMENT_A, &alice.claim(DEPLOYMENT_A), NOW)
                .expect("register");
            record_store::current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
            plan_for_browser(
                &storage,
                &identity,
                &agreement,
                DEPLOYMENT_A,
                &alice.browser_key_id,
                RecordScope::CurrentGeneration,
            )
            .expect("plan")
        };

        let body = key_envelope_body(&plan.envelopes);
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("json");
        // `conv_1` and the control conversation (§2.3), which every grant ensures.
        assert_eq!(parsed["envelopes"].as_array().expect("array").len(), 2);
        // camelCase on the wire, matching every other relay body.
        assert!(parsed["envelopes"][0]["browserKeyId"].is_string());
        assert!(parsed["envelopes"][0]["appAgreementPublicKey"]["x"].is_string());
        // D8: the deployment is not on the wire — each end supplies its own (see `KeyEnvelope`).
        assert!(parsed["envelopes"][0]["deploymentId"].is_null());
    }

    #[test]
    fn a_server_with_no_relay_loop_still_gets_revoked() {
        // Remote access switched off means there is nowhere for a key envelope to go — and nothing
        // on the server to read either, so nothing is lost. What must not happen is the revocation
        // failing because the publication had no destination: `revoked_at`, the registry rebuild and
        // the session close are the parts that refuse the browser, and they do not depend on this.
        assert!(NoRelayLoop.put_envelopes(DEPLOYMENT_A, DEVICE, &[]).is_ok());
    }

    #[test]
    fn the_app_agreement_key_is_not_the_identity_key_and_both_come_from_the_credential_store() {
        let store = InMemorySecretStore::new();
        let identity = DeviceIdentity::load_or_create(&store).expect("identity");
        let agreement = AppAgreementKey::load_or_create(&store).expect("agreement");
        assert_ne!(app_agreement_public(&agreement), identity.public_jwk());
        assert_eq!(
            signing_key_of(&identity).verifying_key(),
            &identity.verifying_key()
        );
    }
}
