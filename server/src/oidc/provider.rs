//! The OpenID Connect provider: its discovered metadata and keys, the
//! Authorization Code exchange, and token verification.

use std::sync::Arc;
use std::time::Duration;

use openidconnect::core::{CoreClientAuthMethod, CoreResponseType};
use openidconnect::{
    AuthType, AuthenticationFlow, ClaimsVerificationError, Client, CsrfToken, JsonWebKey as _,
    Nonce, PkceCodeChallenge, SignatureVerificationError, TokenResponse as _,
};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::MAX_ID_BYTES;
use super::exchange::{OidcClient, Redemption, Tokens};
use super::keys::{allowed_algorithms, signing_key};
use super::logout::{CLOCK_SKEW_SECS, LogoutToken, Unverified};
use super::metadata::{Metadata, Unsupported, push_endpoint};
use super::par::Pusher;
use super::transport::{Http, Transport, chain};
use crate::config::{ClientAuth, OidcOptions};
use crate::util::now_epoch;

/// How long discovered metadata and keys are used before being read again.
const METADATA_MAX_AGE: Duration = Duration::from_secs(15 * 60);
/// How soon metadata may be read again for a token signed by an unknown key,
/// so forged tokens cannot make this server hammer the provider.
const KEY_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
/// How long after a failed read the next one is refused without trying, so
/// sign-ins during an outage fail at once instead of queueing on a timeout.
const OUTAGE_COOLDOWN: Duration = Duration::from_secs(5);

/// Why the provider could not vouch for a login or a logout.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// The provider could not be reached or is misbehaving; retry later.
    #[error("the OIDC provider is unavailable: {0}")]
    Unavailable(String),
    /// The provider refused the login or its code, or its token did not
    /// verify.
    #[error("the OIDC provider's answer was refused: {0}")]
    Refused(String),
}

/// A login to send the browser to, and the secrets to check its return with.
#[derive(Debug)]
pub struct Login {
    /// The provider page the browser goes to.
    pub url: String,
    /// The `state` it returns with.
    pub state: String,
    /// The `nonce` its ID token must carry.
    pub nonce: String,
    /// The PKCE verifier the code is exchanged with.
    pub pkce_verifier: String,
}

/// Who logged in at the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// The stable user id (`sub`).
    pub sub: String,
    /// The provider session (`sid`), when the provider names it.
    pub sid: Option<String>,
}

/// What the last reads of the provider's metadata came to.
#[derive(Default)]
struct Cache {
    /// The latest metadata, and when it was read.
    metadata: Option<(Arc<Metadata>, Instant)>,
    /// When the latest read failed, if it did.
    failed_at: Option<Instant>,
}

/// The configured OpenID Connect provider.
///
/// Its metadata and keys are read on first use, so the server starts while
/// the provider is down, and cached per process: replicas agree because each
/// reads the same provider.
pub struct Provider {
    /// The issuer, credentials, and redirect URL.
    options: OidcOptions,
    /// How requests reach the provider.
    transport: Arc<dyn Transport>,
    /// The cached metadata. The lock is held across a read, so concurrent
    /// sign-ins share one.
    cache: Mutex<Cache>,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Whether `error` says the token's key is not among those cached.
fn unknown_key(error: &ClaimsVerificationError) -> bool {
    matches!(
        error,
        ClaimsVerificationError::SignatureVerification(SignatureVerificationError::NoMatchingKey)
    )
}

impl Provider {
    /// The provider `options` names, reached through `transport`.
    #[must_use]
    pub fn new(options: OidcOptions, transport: Arc<dyn Transport>) -> Self {
        Self {
            options,
            transport,
            cache: Mutex::default(),
        }
    }

    /// The issuer identifier sessions and identities are recorded under.
    #[must_use]
    pub fn issuer(&self) -> &str {
        self.options.issuer.as_str()
    }

    /// Logs the public half of the client key, for registering it, and checks
    /// that the provider supports signing in with it. With a client secret
    /// there is nothing to check.
    ///
    /// A provider that cannot be reached passes, so that its outage does not
    /// keep this server from starting; [`Self::begin`] checks again.
    ///
    /// # Errors
    ///
    /// Returns [`Unsupported`] if the provider lacks something the key needs.
    pub async fn preflight(&self) -> Result<(), Unsupported> {
        let ClientAuth::Key(key) = &self.options.client_auth else {
            return Ok(());
        };
        tracing::info!(
            jwk = %key.public_jwk(),
            thumbprint = key.thumbprint(),
            "signing in to the oidc provider with a client key; register this public key there"
        );
        match self.metadata(METADATA_MAX_AGE).await {
            Ok(metadata) => push_endpoint(&metadata).map(|_| ()),
            Err(error) => {
                tracing::warn!(%error, "cannot check yet that the provider takes the client key");
                Ok(())
            }
        }
    }

    /// Whether an answer to the redirect URL naming `iss` may be this
    /// provider's (RFC 9207 §2.4): it names this issuer, or it names none and
    /// may leave it out. It may not where the provider promises an `iss`, or
    /// where this server signs in with a client key, as FAPI 2.0 requires.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Unavailable`] if `iss` is missing and the
    /// provider's metadata cannot be read.
    pub async fn may_have_sent(&self, iss: Option<&str>) -> Result<bool, ProviderError> {
        if let Some(iss) = iss {
            return Ok(iss == self.issuer());
        }
        if matches!(self.options.client_auth, ClientAuth::Key(_)) {
            return Ok(false);
        }
        let metadata = self.metadata(METADATA_MAX_AGE).await?;
        let promise = metadata.additional_metadata();
        Ok(!promise.authorization_response_iss_parameter_supported)
    }

    /// The provider's metadata and keys, no older than `max_age` when they
    /// can be read again.
    async fn metadata(&self, max_age: Duration) -> Result<Arc<Metadata>, ProviderError> {
        let mut cache = self.cache.lock().await;
        if let Some((metadata, read_at)) = &cache.metadata
            && read_at.elapsed() < max_age
        {
            return Ok(Arc::clone(metadata));
        }
        if cache
            .failed_at
            .is_some_and(|at| at.elapsed() < OUTAGE_COOLDOWN)
        {
            return Err(ProviderError::Unavailable(
                "its metadata could not be read moments ago".to_owned(),
            ));
        }
        let http = Http(&*self.transport);
        match Metadata::discover_async(self.options.issuer.clone(), &http).await {
            Ok(metadata) => {
                let keys = metadata.jwks().keys().len();
                tracing::info!(
                    issuer = self.issuer(),
                    keys,
                    "read the oidc provider's metadata"
                );
                let metadata = Arc::new(metadata);
                cache.metadata = Some((Arc::clone(&metadata), Instant::now()));
                cache.failed_at = None;
                Ok(metadata)
            }
            Err(error) => {
                let error = chain(&error);
                tracing::error!(issuer = self.issuer(), %error, "oidc discovery failed");
                cache.failed_at = Some(Instant::now());
                Err(ProviderError::Unavailable(error))
            }
        }
    }

    /// The library's client over `metadata`.
    fn client(&self, metadata: &Metadata) -> OidcClient {
        let options = &self.options;
        // Basic is the default (OpenID Connect Discovery §3).
        let methods = metadata.token_endpoint_auth_methods_supported();
        let in_body = methods.is_some_and(|methods| {
            methods.contains(&CoreClientAuthMethod::ClientSecretPost)
                && !methods.contains(&CoreClientAuthMethod::ClientSecretBasic)
        });
        let secret = match &options.client_auth {
            ClientAuth::Secret(secret) => Some(secret.clone()),
            ClientAuth::Key(_) => None,
        };
        let client =
            Client::from_provider_metadata(metadata.clone(), options.client_id.clone(), secret);
        client
            .set_redirect_uri(options.redirect_url.clone())
            .set_auth_type(if in_body {
                AuthType::RequestBody
            } else {
                AuthType::BasicAuth
            })
    }

    /// Starts a login: Authorization Code with an S256 PKCE challenge,
    /// `state`, and `nonce`, asking for the `openid` scope alone. With a
    /// client key all of that is pushed to the provider first, and the URL
    /// only refers to it.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Unavailable`] if the provider's metadata
    /// cannot be read. With a client key it also returns that if the provider
    /// lacks something the key needs or does not answer the push, and
    /// [`ProviderError::Refused`] if the provider refuses the push.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn begin(&self) -> Result<Login, ProviderError> {
        let metadata = self.metadata(METADATA_MAX_AGE).await?;
        let client = self.client(&metadata);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = client
            .authorize_url(
                AuthenticationFlow::<CoreResponseType>::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge)
            .url();
        let url = match &self.options.client_auth {
            ClientAuth::Secret(_) => url,
            ClientAuth::Key(key) => {
                let endpoint = push_endpoint(&metadata)
                    .map_err(|error| ProviderError::Unavailable(error.to_string()))?;
                let pusher = Pusher {
                    http: Http(&*self.transport),
                    endpoint,
                    issuer: self.issuer(),
                    client_id: &self.options.client_id,
                    key,
                };
                pusher.push(client.auth_uri().url(), &url).await?
            }
        };
        Ok(Login {
            url: url.into(),
            state: state.into_secret(),
            nonce: nonce.secret().clone(),
            pkce_verifier: verifier.into_secret(),
        })
    }

    /// Exchanges the callback's `code` and verifies the ID token it yields:
    /// signature, `iss`, `aud`, `azp`, `exp`, `iat`, and `nonce`. Every token
    /// the provider returned is then dropped.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Refused`] if the provider refuses the code or
    /// the ID token does not verify, and [`ProviderError::Unavailable`] if it
    /// cannot be reached.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn exchange(
        &self,
        code: String,
        pkce_verifier: String,
        nonce: String,
    ) -> Result<Subject, ProviderError> {
        let metadata = self.metadata(METADATA_MAX_AGE).await?;
        let client = self.client(&metadata);
        let redemption = Redemption {
            client: &client,
            auth: &self.options.client_auth,
            issuer: self.issuer(),
            code,
            pkce_verifier,
        };
        let tokens = redemption.send(Http(&*self.transport)).await?;
        let nonce = Nonce::new(nonce);
        match self.subject(&client, &tokens, &nonce) {
            Err(Verification::UnknownKey) => {
                tracing::info!("id token signed by an unknown key; reading the keys again");
                let metadata = self.metadata(KEY_REFRESH_COOLDOWN).await?;
                self.subject(&self.client(&metadata), &tokens, &nonce)
            }
            verified => verified,
        }
        .map_err(|error| ProviderError::Refused(error.to_string()))
    }

    /// The subject of the ID token in `tokens`, once verified with
    /// `client`'s keys.
    fn subject(
        &self,
        client: &OidcClient,
        tokens: &Tokens,
        nonce: &Nonce,
    ) -> Result<Subject, Verification> {
        let refused = |why: &str| Verification::Refused(why.to_owned());
        let id_token = tokens
            .id_token()
            .ok_or_else(|| refused("the token response has no ID token"))?;
        let latest_issue = now_epoch() + CLOCK_SKEW_SECS;
        let verifier = client
            .id_token_verifier()
            .set_allowed_algs(allowed_algorithms())
            // A provider may add audiences of its own (Zitadel lists the
            // project); `azp` below then has to name this client.
            .set_other_audience_verifier_fn(|_| true)
            .set_issue_time_verifier_fn(move |issued| {
                if issued.timestamp() > latest_issue {
                    return Err("the ID token was issued in the future".to_owned());
                }
                Ok(())
            });
        let claims = id_token.claims(&verifier, nonce).map_err(|error| {
            if unknown_key(&error) {
                Verification::UnknownKey
            } else {
                Verification::Refused(chain(&error))
            }
        })?;
        match claims.authorized_party() {
            Some(party) if *party != self.options.client_id => {
                return Err(refused("the ID token was issued to another client"));
            }
            None if claims.audiences().len() > 1 => {
                return Err(refused("the ID token has several audiences and no `azp`"));
            }
            _ => {}
        }
        let subject = Subject {
            sub: claims.subject().as_str().to_owned(),
            sid: claims.additional_claims().sid.clone(),
        };
        let fits = |id: &str| !id.is_empty() && id.len() <= MAX_ID_BYTES;
        if !fits(&subject.sub) || !subject.sid.as_deref().is_none_or(fits) {
            return Err(refused("`sub` or `sid` is empty or too long"));
        }
        Ok(subject)
    }

    /// Verifies a back-channel logout token: its claims, then its signature.
    /// Whether its `jti` was seen before is the caller's to check.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Refused`] if the token is not a valid logout
    /// token for this client, and [`ProviderError::Unavailable`] if the
    /// provider's keys cannot be read.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn logout_token(&self, token: &str) -> Result<LogoutToken, ProviderError> {
        // The claims first: they cost nothing to check, so a stranger's junk
        // never reaches the provider or a signature verification.
        let unverified = Unverified::parse(token).map_err(ProviderError::Refused)?;
        let logout = unverified
            .check(self.issuer(), &self.options.client_id, now_epoch())
            .map_err(ProviderError::Refused)?;
        let mut metadata = self.metadata(METADATA_MAX_AGE).await?;
        let kid = unverified.kid.as_deref();
        let mut key = signing_key(metadata.jwks().keys(), kid, &unverified.alg);
        if matches!(key, Err(SignatureVerificationError::NoMatchingKey)) {
            tracing::info!("logout token signed by an unknown key; reading the keys again");
            metadata = self.metadata(KEY_REFRESH_COOLDOWN).await?;
            key = signing_key(metadata.jwks().keys(), kid, &unverified.alg);
        }
        key.and_then(|key| {
            key.verify_signature(&unverified.alg, unverified.message, &unverified.signature)
        })
        .map_err(|error| ProviderError::Refused(chain(&error)))?;
        Ok(logout)
    }
}

/// Why an ID token did not verify.
#[derive(Debug, thiserror::Error)]
enum Verification {
    /// No cached key matches its header: the provider may have rotated.
    #[error("the ID token is signed by an unknown key")]
    UnknownKey,
    /// Anything else, which newer keys would not change.
    #[error("{0}")]
    Refused(String),
}
