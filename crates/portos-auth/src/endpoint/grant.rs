use super::{AuthClient, Commit, State};
use crate::{
    AuthError, EndpointTokenSource, LinkClient, TokenFuture, discovery, proof,
    store::Grant,
    valid_text,
    wire::{self, Pair, Reply},
};
use portos_types::{Secret, endpoint::ENDPOINT_SCOPES};
use std::sync::atomic::Ordering;

pub(super) struct Access {
    resource: String,
    token: Secret<String>,
    expires: u64,
    claimed: bool,
}

impl Access {
    pub(super) fn matches(&self, grant: &Secret<Grant>) -> bool {
        self.token.expose() == &grant.expose().access_token
    }
}

/// An audience view of the existing registered Port OS grant.
pub struct EndpointGrant<'a> {
    owner: &'a AuthClient,
    resource: String,
}

impl AuthClient {
    /// Use the configured endpoint API origin as its resource indicator.
    ///
    /// # Errors
    /// Refuses invalid destinations and the MCP resource's own origin audience.
    pub fn endpoint_grant(&self, api_base: &str) -> Result<EndpointGrant<'_>, AuthError> {
        let resource = discovery::safe_url(api_base)?.origin().ascii_serialization();
        if self.options.resource_url.trim_end_matches('/') == resource {
            return Err(AuthError::Protocol);
        }
        Ok(EndpointGrant { owner: self, resource })
    }

    /// The sign-in the committed grant came from; `None` without a grant.
    /// Port OS accepts one device authorization per `DPoP` key and every link
    /// signs with a new key, so the grant's public key names the device
    /// authorization an endpoint pairing records its auth link on. A refresh
    /// keeps it; a new sign-in always changes it. Never a secret.
    pub async fn pairing(&self) -> Option<String> {
        let state = self.state.lock().await;
        state.record.grant.as_ref()?;
        Some(proof::public_id(state.record.private_key_jwk.expose()))
    }

    /// Whether the committed grant can serve the endpoint at `api_base`: one
    /// DCR sign-in approved that REST audience with the endpoint scopes. A grant
    /// from before the two-audience sign-in is never refreshed for it; it needs a relink.
    pub async fn endpoint_ready(&self, api_base: &str) -> bool {
        self.endpoint_unready(api_base).await.is_none()
    }

    /// Why the committed grant cannot serve the endpoint at `api_base`, as a
    /// fixed reason for traces: `endpoint_api`, `unlinked`, `refresh_uncertain`,
    /// `not_registered`, `audience_missing` or `scopes_missing`. `None` when it can.
    pub async fn endpoint_unready(&self, api_base: &str) -> Option<&'static str> {
        let Ok(endpoint) = self.endpoint_grant(api_base) else {
            return Some("endpoint_api");
        };
        let state = self.state.lock().await;
        if !self.has_grant() {
            return Some("unlinked");
        }
        endpoint.unregistered(&state)
    }

    pub(super) async fn redeem_refresh(&self, state: &mut State, resource: &str) -> Result<Secret<Grant>, AuthError> {
        if state.uncertain || state.record.grant.is_none() {
            return Err(AuthError::RelinkRequired);
        }
        self.fence(&state.record)?;
        self.linked.store(false, Ordering::Release);
        state.uncertain = true;
        if self.writes_ahead(&state.record) {
            // A rotating refresh may be spent before the response reaches us.
            self.write_ahead(&mut state.record)?;
        }
        let grant = state.record.grant.as_ref().ok_or(AuthError::RelinkRequired)?;
        let resources = grant.expose().resources.clone();
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", grant.expose().refresh_token.as_str()),
            (
                "client_id",
                state.record.client_id.as_deref().ok_or(AuthError::Storage)?,
            ),
            ("resource", resource),
        ];
        let result = wire::post::<Pair>(
            &self.http,
            &self.metadata.token_endpoint,
            &form,
            Some(state.record.private_key_jwk.expose()),
            self.now(),
        )
        .await;
        let minted = match result {
            Ok(Reply::Value(pair)) => pair.grant(self.now(), &resources),
            // Only the issuer's invalid_grant proves the refresh is spent or revoked.
            Err(refusal) if refusal.error == AuthError::RelinkRequired => {
                self.publish(state, None, Commit::Unlink)?;
                return Err(AuthError::RelinkRequired);
            }
            Err(refusal) => Err(refusal.error),
            Ok(_) => Err(AuthError::Protocol),
        };
        if minted.is_err() {
            // Any other answer (lost, overloaded, another OAuth error, an
            // unusable reply) keeps the grant, even one the issuer may have
            // rotated: replaying a spent refresh meets invalid_grant, and only
            // that unlinks.
            self.reinstate(state)?;
        }
        minted
    }

    /// Commit the grant again after a refresh that did not replace it and was
    /// not refused as spent: the write-ahead copy without it is replaced, and
    /// it serves.
    pub(super) fn reinstate(&self, state: &mut State) -> Result<(), AuthError> {
        if self.writes_ahead(&state.record) {
            self.store.save(&state.record)?;
        }
        state.uncertain = false;
        self.linked.store(state.record.grant.is_some(), Ordering::Release);
        Ok(())
    }
}

impl EndpointGrant<'_> {
    /// Refresh both audience tokens once the installation can supply its claim.
    ///
    /// # Errors
    /// Reports relinking, protocol, transport or storage failure.
    pub async fn refresh_installation(&self) -> Result<(), AuthError> {
        let mut state = self.owner.state.lock().await;
        self.require_registered(&state)?;
        if self.cached(&state).is_some_and(|access| access.claimed) {
            return Ok(());
        }
        self.owner.rotate(&mut state).await?;
        self.rotate(&mut state, true).await
    }

    fn require_registered(&self, state: &State) -> Result<(), AuthError> {
        self.unregistered(state)
            .map_or(Ok(()), |_| Err(AuthError::RelinkRequired))
    }

    fn unregistered(&self, state: &State) -> Option<&'static str> {
        if state.uncertain {
            return Some("refresh_uncertain");
        }
        let first_party = matches!(self.owner.options.client_id, LinkClient::FirstParty(_));
        if state.record.registration.is_none() && !first_party {
            return Some("not_registered");
        }
        let Some(grant) = state.record.grant.as_ref().map(Secret::expose) else {
            return Some("unlinked");
        };
        if !grant.resources.contains(&self.resource) {
            return Some("audience_missing");
        }
        let scopes: Vec<_> = grant.scope.split_ascii_whitespace().collect();
        ENDPOINT_SCOPES
            .iter()
            .any(|scope| !scopes.contains(scope))
            .then_some("scopes_missing")
    }

    fn cached<'a>(&self, state: &'a State) -> Option<&'a Access> {
        state
            .endpoint
            .as_ref()
            .filter(|access| access.resource == self.resource)
    }

    async fn rotate(&self, state: &mut State, claimed: bool) -> Result<(), AuthError> {
        let minted = self.owner.redeem_refresh(state, &self.resource).await?;
        let minted = minted.expose();
        let mcp = state.record.grant.as_ref().ok_or(AuthError::RelinkRequired)?.expose();
        if !valid_text(&minted.access_token)
            || !valid_text(&minted.refresh_token)
            || minted.access_token == mcp.access_token
        {
            self.owner.reinstate(state)?;
            return Err(AuthError::Protocol);
        }
        let grant = Secret::new(Grant {
            access_token: mcp.access_token.clone(),
            expires_at_unix: mcp.expires_at_unix,
            scope: mcp.scope.clone(),
            refresh_token: minted.refresh_token.clone(),
            resources: mcp.resources.clone(),
        });
        self.owner.publish(state, Some(grant), Commit::Endpoint)?;
        state.endpoint = Some(Access {
            resource: self.resource.clone(),
            token: Secret::new(minted.access_token.clone()),
            expires: minted.expires_at_unix,
            claimed,
        });
        Ok(())
    }
}

impl EndpointTokenSource for EndpointGrant<'_> {
    fn access_token(&self) -> TokenFuture<'_> {
        Box::pin(async move {
            let mut state = self.owner.state.lock().await;
            self.require_registered(&state)?;
            let cached = self.cached(&state);
            if cached.is_none_or(|access| access.expires <= self.owner.now().saturating_add(300)) {
                let claimed = cached.is_some_and(|access| access.claimed);
                self.rotate(&mut state, claimed).await?;
            }
            let access = self.cached(&state).ok_or(AuthError::RelinkRequired)?;
            Ok(Secret::new(access.token.expose().clone()))
        })
    }

    fn fresh_token(&self) -> TokenFuture<'_> {
        Box::pin(async move {
            let mut state = self.owner.state.lock().await;
            self.require_registered(&state)?;
            let claimed = self.cached(&state).is_some_and(|access| access.claimed);
            self.rotate(&mut state, claimed).await?;
            let access = self.cached(&state).ok_or(AuthError::RelinkRequired)?;
            Ok(Secret::new(access.token.expose().clone()))
        })
    }
}
