//! Crypto-bound accounts: registration, login challenge, login, logout,
//! account deletion, and bearer-token authentication (plan Stage 12).
//!
//! An account *is* a Composite ML-DSA key set. The client generates that key
//! set from a random identity seed (in `crisp-core`); a passphrase only wraps
//! the seed in the client's key file and never leaves the client.
//! Registration stores the username and the **public** key set — whose hash is
//! the `usr…` id. Login is a signed-challenge handshake: the server hands out a
//! nonce, the client signs it with the secret key, and the server verifies the
//! signature against the stored public key set. Possessing the account
//! therefore means possessing the identity's secret key.

use kynos::extract::body::binary::Binary;
use kynos::http::forwarded::Forwarded;
use kynos::http::media::OctetStream;
use kynos::prelude::*;
use kynos::security::Authenticates;
use sea_orm::ActiveValue::Set;
use serde::{Deserialize, Serialize};

use crate::db::{self, session};
use crate::error::{Conflict, NotFound, OidcRequired};
use crate::limits::{Operation, Throttle, client_key};
use crate::operation_error;
use crate::state::{App, CpuPool, Platform, Settings, Store};
use crate::storage::InsertError;
use crate::util::{now_epoch, random_token};

mod bearer;
pub mod deletion;
pub mod devices;
mod handshake;
pub mod oidc;
pub mod sessions;

pub use bearer::{
    AdminOnly, AdminSession, AuthAccount, Grant, ReadToken, Reader, SessionAuthenticator,
    SessionError, SessionToken,
};
use handshake::{NewAccount, key_login, verified_account};
pub use handshake::{account_keyset, verify_login_signature};

/// Why the key-only routes refuse on a server with a provider.
const NEEDS_PROVIDER: &str =
    "this server signs in through its OpenID Connect provider; start at /auth/oidc/start";

impl Authenticates<SessionToken> for App {
    type Authenticator = SessionAuthenticator;

    fn authenticator(&self) -> &Self::Authenticator {
        &self.sessions
    }
}

impl Authenticates<ReadToken> for App {
    type Authenticator = SessionAuthenticator;

    fn authenticator(&self) -> &Self::Authenticator {
        &self.sessions
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// The `POST /api/v1/auth/register` request body.
///
/// Registration carries a single self-signed account profile: the username,
/// display name, and public key set all live inside it, signed by the very
/// key they describe. The server trusts none of those fields until the
/// signature verifies, so a display name is self-asserted rather than
/// server-trusted.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct RegisterRequest {
    /// The hex-encoded `signed-profile` CBOR (see `crisp-core`'s `profile`).
    pub profile: String,
}

/// The `POST /api/v1/auth/register` response body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct RegisterResponse {
    /// The derived `usr…` account id.
    pub usr_id: String,
}

/// The `POST /api/v1/auth/challenge` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct ChallengeRequest {
    /// The username to authenticate.
    pub username: String,
}

/// The `POST /api/v1/auth/challenge` response body.
///
/// Deliberately identical in shape for known and unknown usernames, so the
/// endpoint cannot be used to enumerate accounts.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct ChallengeResponse {
    /// The single-use challenge nonce, hex-encoded.
    pub nonce: String,
    /// The platform `usr…` id the answer must be bound to (spec §8.7).
    pub audience: String,
}

/// The `POST /api/v1/auth/login` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct LoginRequest {
    /// The nonce from the matching challenge.
    pub nonce: String,
    /// The composite signature over the challenge message, hex-encoded.
    pub signature: String,
}

/// The `POST /api/v1/auth/login` response body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct LoginResponse {
    /// The authenticated `usr…` id.
    pub usr_id: String,
    /// The issued bearer token.
    pub token: String,
    /// When the token expires (epoch seconds).
    pub expires_at: i64,
}

/// What `GET /accounts/{usr_id}` captures.
#[derive(Debug, Schema, PathParams)]
pub struct AccountPath {
    /// The `usr…` account id.
    pub usr_id: String,
}

operation_error! {
    /// What `POST /auth/register` can fail with.
    pub enum RegisterError { BadRequest, AccountSuspended, OidcRequired, Conflict, TooManyRequests } throttled
}

operation_error! {
    /// What `GET /accounts/{usr_id}` can fail with.
    pub enum AccountError { NotFound }
}

operation_error! {
    /// What `POST /auth/challenge` can fail with.
    pub enum ChallengeError { TooManyRequests } throttled
}

operation_error! {
    /// What `POST /auth/login` can fail with.
    pub enum LoginError { BadRequest, Unauthorized, AccountSuspended, OidcRequired, TooManyRequests } throttled
}

/// Records that `usr_id`'s owner signed in `at`, for the administrators'
/// account list. A failure is logged and the sign-in stands: its session is
/// already issued, and the time only informs.
async fn signed_in(storage: &Store, usr_id: &str, at: i64) {
    if let Err(error) = storage.record_sign_in(usr_id, at).await {
        tracing::warn!(%usr_id, at, %error, "the sign-in time was not recorded");
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Creates a crypto-bound account.
///
/// The submitted profile's signature is verified before any field is trusted;
/// the `usr…` id is then derived from the profile's key set. Uniqueness is
/// enforced on both the username and the key: a duplicate key and a duplicate
/// username are distinct conflicts, so the client can tell "this is already
/// your identity" apart from "name taken". A suspended key is refused 403
/// `account_suspended` before either check, even after its account is
/// deleted.
///
/// A server that signs in through an OpenID Connect provider refuses it 403
/// `oidc_required`; see [`oidc::redeem::oidc_register`].
///
/// Throttled per client address (see [`crate::limits`]).
#[kynos::post("/auth/register")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn register(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(throttle): Inject<Throttle>,
    Inject(cpu): Inject<CpuPool>,
    origin: Forwarded,
    Json(request): Json<RegisterRequest>,
) -> Result<Json<RegisterResponse>, RegisterError> {
    throttle
        .check(Operation::Register, &client_key(&origin))
        .await?;
    if settings.oidc.is_some() {
        tracing::info!("register refused: this server signs in through its OIDC provider");
        return Err(OidcRequired::new(NEEDS_PROVIDER).into());
    }
    let NewAccount {
        usr_id,
        username,
        row,
    } = verified_account(&storage, &cpu, &request.profile).await?;
    match storage.create_account(row).await {
        Ok(()) => {}
        // A concurrent registration won the race between the checks above
        // and this insert; the unique constraint is the real arbiter.
        Err(InsertError::Duplicate(detail)) => {
            tracing::info!(%usr_id, %username, %detail, "register rejected: concurrent duplicate");
            return Err(Conflict::new("this key or username is already registered").into());
        }
        Err(InsertError::Db(error)) => return Err(error.into()),
    }
    tracing::info!(%usr_id, %username, "registered account");
    Ok(Json(RegisterResponse { usr_id }))
}

/// Returns an account's self-signed profile.
///
/// The bytes are a `signed-profile` (canonical CBOR); any client can
/// re-verify them with `crisp-core`'s `verify_profile`, so the display name
/// stays self-asserted even when read back from the server.
///
/// Public unless `CRISP_READ_ACCESS=accounts`, which asks for a session.
#[kynos::get("/accounts/{usr_id}")]
#[tracing::instrument(level = "debug", skip(_reader, storage))]
pub async fn account_profile(
    _reader: Reader,
    Inject(storage): Inject<Store>,
    Path(path): Path<AccountPath>,
) -> Result<Binary<OctetStream>, AccountError> {
    let account = storage
        .account_by_usr_id(&path.usr_id)
        .await?
        .ok_or_else(|| NotFound::new("no account with that id"))?;
    Ok(Binary::new(account.signed_profile))
}

/// Issues a single-use login nonce.
///
/// Always answers 200 with a fresh nonce, whether or not the username exists,
/// so the endpoint cannot be used to discover accounts. For an unknown
/// username nothing is stored, so its nonce can never be redeemed.
///
/// Throttled per submitted username, known or not, which bounds the
/// outstanding challenges any one account can accumulate, and per client
/// address, which bounds a client that rotates usernames.
#[kynos::post("/auth/challenge")]
#[kynos::public]
#[tracing::instrument(level = "debug", skip_all)]
pub async fn challenge(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(platform): Inject<Platform>,
    Inject(throttle): Inject<Throttle>,
    origin: Forwarded,
    Json(request): Json<ChallengeRequest>,
) -> Result<Json<ChallengeResponse>, ChallengeError> {
    throttle
        .check(Operation::ChallengePeer, &client_key(&origin))
        .await?;
    throttle
        .check(Operation::Challenge, &request.username)
        .await?;
    let nonce = random_token();
    if let Some(account) = storage.account_by_username(&request.username).await? {
        let now = now_epoch();
        let model = db::challenge::ActiveModel {
            nonce: Set(nonce.clone()),
            usr_id: Set(account.usr_id.clone()),
            created_at: Set(now),
            expires_at: Set(now + settings.challenge_ttl_secs),
        };
        storage.create_challenge(model).await?;
        tracing::debug!(usr_id = %account.usr_id, "issued login challenge");
    } else {
        tracing::debug!("issued decoy challenge for an unknown username");
    }

    Ok(Json(ChallengeResponse {
        nonce,
        audience: platform.user_id().to_owned(),
    }))
}

/// Verifies a signed challenge and issues a session token.
///
/// The nonce is consumed atomically before anything else, so it can be
/// redeemed at most once — a replayed or concurrent second login fails. A
/// suspended account that answers correctly is refused 403
/// `account_suspended`.
///
/// A server that signs in through an OpenID Connect provider refuses it 403
/// `oidc_required`; see [`oidc::redeem::oidc_login`] and, for an agent,
/// [`devices::login::device_login`].
///
/// Throttled per client address (see [`crate::limits`]).
#[kynos::post("/auth/login")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn login(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(platform): Inject<Platform>,
    Inject(throttle): Inject<Throttle>,
    Inject(cpu): Inject<CpuPool>,
    origin: Forwarded,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, LoginError> {
    throttle
        .check(Operation::Login, &client_key(&origin))
        .await?;
    if settings.oidc.is_some() {
        tracing::info!("login refused: this server signs in through its OIDC provider");
        return Err(OidcRequired::new(NEEDS_PROVIDER).into());
    }
    let account = key_login(&storage, &platform, &cpu, &request).await?;

    let token = random_token();
    let now = now_epoch();
    let expires_at = now + settings.session_ttl_secs;
    let model = session::ActiveModel {
        token: Set(token.clone()),
        usr_id: Set(account.usr_id.clone()),
        created_at: Set(now),
        expires_at: Set(expires_at),
    };
    storage.create_session(model).await?;
    signed_in(&storage, &account.usr_id, now).await;
    tracing::info!(usr_id = %account.usr_id, expires_at, "login succeeded");

    Ok(Json(LoginResponse {
        usr_id: account.usr_id,
        token,
        expires_at,
    }))
}
