use super::{AuthClient, LinkIdentity, State};
use crate::{
    AuthError,
    proof::PrivateJwk,
    store::{Grant, Record},
};
use portos_types::Secret;
use std::sync::{Arc, atomic::Ordering};

/// Installation backup owned by the bridge. Calls run under the grant mutex.
pub trait GrantBackup: Send + Sync {
    /// Exclude the previous backup before a grant can be spent or replaced.
    /// # Errors
    /// Returns a storage error when the exclusion cannot be made durable.
    fn fence(&self, generation: u64) -> Result<(), AuthError>;

    /// Copy the exact durable live record. A failed copy must leave it usable.
    fn committed(&self, generation: u64, record: &Secret<Vec<u8>>, pairing: bool);

    /// Save an admitted live record observed at bridge Ready.
    fn ready(&self, _record: &Secret<Vec<u8>>) {}
}

pub(super) enum Commit {
    Pairing(LinkIdentity, Arc<Secret<PrivateJwk>>),
    Mcp,
    Endpoint,
    Unlink,
}

impl AuthClient {
    /// Attach the installation's durable backup before exposing this owner.
    #[must_use]
    pub fn with_grant_backup(mut self, backup: impl GrantBackup + 'static, generation: Option<u64>) -> Self {
        self.backup = Some(Box::new(backup));
        self.backup_generation = generation;
        self
    }

    /// Offer the committed grant to the backup owner at Ready. A concurrent
    /// mutation owns its own backup and must not delay bridge readiness.
    pub fn save_grant_at_ready(&self) {
        if let Some(backup) = &self.backup
            && let Ok(state) = self.state.try_lock()
            && !state.uncertain
            && state.record.grant.is_some()
            && let Some(bytes) = self.store.read_bytes()
        {
            backup.ready(&bytes);
        }
    }

    pub(super) fn publish(
        &self,
        state: &mut State,
        grant: Option<Secret<Grant>>,
        commit: Commit,
    ) -> Result<(), AuthError> {
        let current = &state.record;
        let pairing = matches!(commit, Commit::Pairing(..));
        let reset_endpoint = pairing || matches!(commit, Commit::Unlink);
        let mcp_changed = !matches!(commit, Commit::Endpoint);
        let previous = current.grant_generation.max(self.backup_generation);
        let grant_generation = if grant.is_some() {
            Some(match previous {
                Some(generation) => generation.checked_add(1).ok_or(AuthError::Storage)?,
                None => 0,
            })
        } else {
            previous
        };
        if pairing {
            self.fence(current)?;
        }
        self.linked.store(false, Ordering::Release);
        state.uncertain = true;
        let (client_id, registration, key) = match commit {
            Commit::Pairing(identity, key) => (Some(identity.client_id), identity.registration, key),
            _ => (
                current.client_id.clone(),
                current.registration.clone(),
                current.private_key_jwk.clone(),
            ),
        };
        let record = Record {
            version: current.version,
            issuer: current.issuer.clone(),
            resource: current.resource.clone(),
            client_id,
            registration,
            private_key_jwk: key,
            grant,
            grant_generation,
        };
        let bytes = self.store.save(&record)?;
        if let (Some(backup), Some(generation), Some(_)) = (&self.backup, grant_generation, &record.grant) {
            backup.committed(generation, &bytes, pairing);
        }
        state.record = record;
        if reset_endpoint {
            state.endpoint = None;
        }
        state.uncertain = false;
        self.linked.store(state.record.grant.is_some(), Ordering::Release);
        if mcp_changed {
            self.generation.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    pub(super) fn fence(&self, record: &Record) -> Result<(), AuthError> {
        if let (Some(backup), Some(generation)) = (&self.backup, record.grant_generation.max(self.backup_generation)) {
            backup.fence(generation)?;
        }
        Ok(())
    }

    pub(super) fn write_ahead(&self, record: &mut Record) -> Result<(), AuthError> {
        let grant = record.grant.take();
        let result = self.store.save(record);
        record.grant = grant;
        result.map(|_| ())
    }

    /// Clear a live record whose restored refresh may have already been spent.
    /// # Errors
    /// Returns a storage error if the unlink cannot be saved.
    pub async fn discard_restored_grant(&self) -> Result<(), AuthError> {
        let mut state = self.state.lock().await;
        self.publish(&mut state, None, Commit::Unlink)
    }
}
