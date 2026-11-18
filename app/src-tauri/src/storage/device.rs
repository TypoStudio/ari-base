//! The install id.
//!
//! This is **not** the `deviceId`. A `deviceId` is issued by a deployment server when the app
//! enrols with it, so there is one per server and it lives in `enrollments` (D8). This id is the
//! app's own: one opaque random value per installation, used where the app has to refer to itself
//! before any server has named it — log lines, the lock/diagnostic surface, and the default device
//! name shown during onboarding.
//!
//! It is random rather than derived from anything about the machine (hostname, MAC, serial). A
//! derived id would be the same across reinstalls and comparable between users, and it would leak
//! something about the machine to every server the app talks to.
//!
//! It sits in the credential store next to the storage key rather than in a file, so that the whole
//! "who am I" set has one home and one failure mode: if the protected store is unavailable, the app
//! stops. There is no plaintext copy.

use super::secrets::{SecretScope, SecretStore, NAME_INSTALL_ID};
use super::{hex_encode, random_bytes, StorageError};

/// 128 bits. Enough that two installs never collide; nothing is derived from it, so no more.
const INSTALL_ID_BYTES: usize = 16;

/// Reads the install id, creating it on first run.
pub fn device_install_id(store: &dyn SecretStore) -> Result<String, StorageError> {
    if let Some(existing) = store.get(SecretScope::App, NAME_INSTALL_ID)? {
        if !existing.is_empty() {
            return Ok(existing);
        }
    }

    let id = hex_encode(&random_bytes::<INSTALL_ID_BYTES>());
    store.put(SecretScope::App, NAME_INSTALL_ID, &id)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::secrets::{InMemorySecretStore, RefusingSecretStore};

    #[test]
    fn the_install_id_is_created_once_and_then_reused() {
        let store = InMemorySecretStore::new();
        let first = device_install_id(&store).expect("create");
        let second = device_install_id(&store).expect("reuse");

        assert_eq!(first, second);
        assert_eq!(first.len(), INSTALL_ID_BYTES * 2);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn two_installs_get_different_ids() {
        let a = device_install_id(&InMemorySecretStore::new()).expect("a");
        let b = device_install_id(&InMemorySecretStore::new()).expect("b");
        assert_ne!(a, b);
    }

    #[test]
    fn without_a_protected_store_there_is_no_id() {
        let err = device_install_id(&RefusingSecretStore).expect_err("must refuse");
        assert!(matches!(err, StorageError::ProtectedStoreUnavailable(_)));
    }
}
