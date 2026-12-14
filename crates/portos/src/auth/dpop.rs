//! DPoP (RFC 9449): proofs of possession of an ES256 key.
//!
//! A [`Dpop`] holds a [`DpopKey`] (by default [`EcKey`], an in-memory P-256 key), the
//! [`Clock`] its proofs read `iat` from, and the last `DPoP-Nonce` each server sent.
//! Token requests carry a proof so Port OS binds the tokens to the key; a resource request
//! made with a token whose `token_type` is `DPoP` sends `Authorization: DPoP <token>` and a
//! proof with `ath`.
use crate::{
    Error,
    secret::{Clock, Secret, SystemClock},
    transport::HttpResponse,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64},
};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use p256::elliptic_curve::Generate;
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::UNIX_EPOCH,
};

/// The public half of a P-256 key as a JWK (`kty` `EC`, `crv` `P-256`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PublicJwk {
    pub kty: String,
    pub crv: String,
    /// The x coordinate, base64url without padding.
    pub x: String,
    /// The y coordinate, base64url without padding.
    pub y: String,
}

/// A key that signs DPoP proofs with ES256. Implement it to keep the private key in a
/// hardware store or a key service; [`EcKey`] is the in-memory default.
pub trait DpopKey: Send + Sync {
    /// The public key.
    fn public_jwk(&self) -> PublicJwk;

    /// The ES256 signature of `message`: `r || s`, 64 bytes.
    ///
    /// # Errors
    ///
    /// Any error of the key store, as [`Error::Auth`].
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error>;
}

/// An in-memory P-256 key.
pub struct EcKey(SigningKey);

impl EcKey {
    /// A new random key.
    #[must_use]
    pub fn generate() -> Self {
        Self(SigningKey::generate())
    }

    /// A key from its 32-byte secret scalar, as [`EcKey::to_secret_bytes`] returned it.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the bytes are not a valid P-256 secret key.
    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, Error> {
        SigningKey::from_slice(bytes)
            .map(Self)
            .map_err(|_| Error::Config("not a P-256 secret key".to_owned()))
    }

    /// The secret scalar, to store the key with the tokens bound to it.
    #[must_use]
    pub fn to_secret_bytes(&self) -> Secret<Vec<u8>> {
        Secret::new(self.0.to_bytes().to_vec())
    }
}

impl DpopKey for EcKey {
    fn public_jwk(&self) -> PublicJwk {
        let point = self.0.verifying_key().to_sec1_point(false);
        let bytes = point.as_bytes();
        PublicJwk {
            kty: "EC".to_owned(),
            crv: "P-256".to_owned(),
            x: B64.encode(&bytes[1..33]),
            y: B64.encode(&bytes[33..65]),
        }
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let signature: Signature = self.0.sign(message);
        Ok(signature.to_bytes().to_vec())
    }
}

/// Signs DPoP proofs and remembers each server's `DPoP-Nonce`. Share one `Arc<Dpop>` between
/// the token source and the [`crate::ClientBuilder`] so both see the same key and nonces.
pub struct Dpop {
    key: Arc<dyn DpopKey>,
    clock: Arc<dyn Clock>,
    nonces: Mutex<HashMap<String, String>>,
}

impl Dpop {
    /// DPoP with a new in-memory [`EcKey`].
    #[must_use]
    pub fn generate() -> Self {
        Self::new(EcKey::generate())
    }

    /// DPoP with your own key.
    pub fn new(key: impl DpopKey + 'static) -> Self {
        Self {
            key: Arc::new(key),
            clock: Arc::new(SystemClock),
            nonces: Mutex::default(),
        }
    }

    /// Reads `iat` from `clock` (tests pin it).
    #[must_use]
    pub fn with_clock(mut self, clock: impl Clock + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// The public key in the proofs.
    #[must_use]
    pub fn public_jwk(&self) -> PublicJwk {
        self.key.public_jwk()
    }

    /// The RFC 7638 thumbprint of the public key (the `jkt` Port OS binds tokens to).
    #[must_use]
    pub fn thumbprint(&self) -> String {
        let jwk = self.public_jwk();
        let canonical = format!(
            r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
            jwk.crv, jwk.kty, jwk.x, jwk.y
        );
        B64.encode(Sha256::digest(canonical.as_bytes()))
    }

    /// A proof for one request: `htm` = `method`, `htu` = `url` without query or fragment,
    /// a fresh `jti`, `iat` from the clock, the server's stored `nonce`, and `ath` when an
    /// access token is given.
    ///
    /// # Errors
    ///
    /// [`Error::Auth`] when the key cannot sign, [`Error::Config`] for a URL that is not absolute.
    pub fn proof(&self, method: &str, url: &str, access_token: Option<&str>) -> Result<Secret<String>, Error> {
        let htu = htu(url)?;
        let mut jti = [0_u8; 16];
        OsRng.fill_bytes(&mut jti);
        let iat = self
            .clock
            .now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let mut claims = serde_json::json!({"htm": method, "htu": htu, "iat": iat, "jti": B64.encode(jti)});
        if let Some(nonce) = self.nonce(url) {
            claims["nonce"] = nonce.into();
        }
        if let Some(token) = access_token {
            claims["ath"] = B64.encode(Sha256::digest(token.as_bytes())).into();
        }
        let header = serde_json::json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": self.public_jwk()});
        let input = format!("{}.{}", encode(&header)?, encode(&claims)?);
        let signature = self.key.sign(input.as_bytes())?;
        Ok(Secret::new(format!("{input}.{}", B64.encode(signature))))
    }

    /// The last nonce the server of `url` sent.
    #[must_use]
    pub fn nonce(&self, url: &str) -> Option<String> {
        let origin = origin(url)?;
        self.nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&origin)
            .cloned()
    }

    /// Stores the `DPoP-Nonce` of a response from `url`; returns whether it had one.
    pub fn observe(&self, url: &str, response: &HttpResponse) -> bool {
        let (Some(nonce), Some(origin)) = (response.header("DPoP-Nonce"), origin(url)) else {
            return false;
        };
        self.nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(origin, nonce.trim().to_owned());
        true
    }
}

/// Whether a 401 asks for a DPoP nonce (`WWW-Authenticate: DPoP error="use_dpop_nonce"`).
pub(crate) fn wants_nonce(response: &HttpResponse) -> bool {
    response.status == 401
        && response
            .header("WWW-Authenticate")
            .is_some_and(|value| value.contains("use_dpop_nonce"))
}

/// Base64 for HTTP Basic credentials.
pub(crate) fn basic(user: &str, password: &str) -> String {
    STANDARD.encode(format!("{user}:{password}"))
}

/// base64url SHA-256, as PKCE's S256 and DPoP's `ath` use.
pub(crate) fn s256(text: &str) -> String {
    B64.encode(Sha256::digest(text.as_bytes()))
}

/// `n` random bytes, base64url.
pub(crate) fn random_b64(n: usize) -> String {
    let mut bytes = vec![0_u8; n];
    OsRng.fill_bytes(&mut bytes);
    B64.encode(bytes)
}

fn htu(url: &str) -> Result<String, Error> {
    let mut parsed = url::Url::parse(url).map_err(|_| Error::Config(format!("not an absolute URL: {url}")))?;
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.into())
}

fn origin(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .map(|parsed| parsed.origin().ascii_serialization())
}

fn encode(value: &serde_json::Value) -> Result<String, Error> {
    serde_json::to_vec(value)
        .map(|bytes| B64.encode(bytes))
        .map_err(|error| Error::Encode(error.to_string()))
}
