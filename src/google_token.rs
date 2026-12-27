//! Access tokens of a Google service account, for the Worker build.
//!
//! The native build uses `yup-oauth2`, which needs a TCP client. This module
//! offers the few names the service uses from it, on top of the shared HTTP
//! client. The flow is the documented one: a JWT signed with the private key of
//! the account is exchanged for a token that lives one hour.

use crate::clock::Instant;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const ASSERTION_SECONDS: i64 = 3600;
/// A token is renewed this long before it expires.
const RENEW_BEFORE: Duration = Duration::from_secs(60);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);

/// A service account file. Only the fields the service reads are kept.
#[derive(Clone, Deserialize)]
pub struct ServiceAccountKey {
    pub private_key_id: Option<String>,
    pub private_key: String,
    pub client_email: String,
    pub token_uri: String,
}

/// Why no token was issued. It never carries a value of the key.
#[derive(Debug)]
pub struct TokenError(String);

impl std::fmt::Display for TokenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone)]
pub struct AccessToken(String);

impl AccessToken {
    pub fn token(&self) -> Option<&str> {
        Some(&self.0)
    }
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: i64,
    exp: i64,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: u64,
}

struct Inner {
    client: reqwest::Client,
    account: ServiceAccountKey,
    signer: EncodingKey,
    /// The live token of each scope. The lock is held during the exchange, so
    /// a burst of sends asks Google once.
    tokens: Mutex<HashMap<String, (AccessToken, Instant)>>,
}

/// Issues tokens for one service account and keeps them until they expire.
#[derive(Clone)]
pub struct Authenticator(Arc<Inner>);

impl Authenticator {
    /// Fails when the private key is not a usable RSA key.
    pub fn new(account: ServiceAccountKey) -> Result<Self, TokenError> {
        let signer = EncodingKey::from_rsa_pem(account.private_key.as_bytes())
            .map_err(|_| TokenError("the private key could not be parsed".to_string()))?;
        let authenticator = Self(Arc::new(Inner {
            client: reqwest::Client::new(),
            account,
            signer,
            tokens: Mutex::new(HashMap::new()),
        }));
        // The PEM frame alone proves little: signing parses the key itself.
        authenticator.assertion("")?;
        Ok(authenticator)
    }

    fn assertion(&self, scope: &str) -> Result<String, TokenError> {
        let account = &self.0.account;
        let now = crate::clock::unix_seconds();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = account.private_key_id.clone();
        let claims = Claims {
            iss: &account.client_email,
            scope,
            aud: &account.token_uri,
            iat: now,
            exp: now + ASSERTION_SECONDS,
        };
        jsonwebtoken::encode(&header, &claims, &self.0.signer)
            .map_err(|_| TokenError("the private key could not sign".to_string()))
    }

    /// The access token of these scopes, from the cache or freshly issued.
    pub async fn token(&self, scopes: &[&str]) -> Result<AccessToken, TokenError> {
        let scope = scopes.join(" ");
        let mut tokens = self.0.tokens.lock().await;
        if let Some((token, renew_at)) = tokens.get(&scope) {
            if Instant::now() < *renew_at {
                return Ok(token.clone());
            }
        }

        let assertion = self.assertion(&scope)?;
        let response = self
            .0
            .client
            .post(&self.0.account.token_uri)
            .timeout(EXCHANGE_TIMEOUT)
            .form(&[("grant_type", GRANT_TYPE), ("assertion", &assertion)])
            .send()
            .await
            .map_err(|_| TokenError("the token request failed".to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(TokenError(format!(
                "the token request was refused with status {}",
                status.as_u16()
            )));
        }
        let answer: TokenAnswer = response
            .json()
            .await
            .map_err(|_| TokenError("the token answer could not be read".to_string()))?;

        let token = AccessToken(answer.access_token);
        let lifetime = Duration::from_secs(answer.expires_in).saturating_sub(RENEW_BEFORE);
        tokens.insert(scope, (token.clone(), Instant::now() + lifetime));
        Ok(token)
    }
}
