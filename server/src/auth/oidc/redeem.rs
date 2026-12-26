//! Redeeming the one-time code of a finished provider login, together with the
//! account's key: for a new account, or for a session.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use kynos::http::forwarded::Forwarded;
use kynos::prelude::*;
use sea_orm::ActiveValue::Set;
use sea_orm::DbErr;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::options;
use crate::auth::handshake::{key_login, verified_account};
use crate::auth::{
    LoginError, LoginRequest, LoginResponse, RegisterError, RegisterResponse, signed_in,
};
use crate::db::session;
use crate::error::{Conflict, Forbidden, OidcRequired};
use crate::limits::{Operation, Throttle, client_key};
use crate::operation_error;
use crate::state::{CpuPool, Platform, Settings, Store};
use crate::storage::{InsertError, LinkError, LinkedSession};
use crate::util::{now_epoch, random_token};

/// The `POST /api/v1/auth/oidc/register` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct OidcRegisterRequest {
    /// The hex-encoded `signed-profile` CBOR, as `POST /auth/register` takes.
    pub profile: String,
    /// The one-time code from the return URL's fragment.
    pub code: String,
    /// The verifier the login started with.
    pub verifier: String,
}

/// The `POST /api/v1/auth/oidc/login` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct OidcLoginRequest {
    /// The nonce from the matching challenge.
    pub nonce: String,
    /// The composite signature over the challenge message, hex-encoded.
    pub signature: String,
    /// The one-time code from the return URL's fragment.
    pub code: String,
    /// The verifier the login started with.
    pub verifier: String,
}

operation_error! {
    /// What `POST /auth/oidc/login` can fail with.
    pub enum OidcLoginError {
        BadRequest, Unauthorized, AccountSuspended, OidcRequired, Forbidden, TooManyRequests
    } throttled
}

impl From<LoginError> for OidcLoginError {
    fn from(error: LoginError) -> Self {
        match error {
            LoginError::BadRequest(e) => Self::BadRequest(e),
            LoginError::Unauthorized(e) => Self::Unauthorized(e),
            LoginError::AccountSuspended(e) => Self::AccountSuspended(e),
            LoginError::OidcRequired(e) => Self::OidcRequired(e),
            LoginError::TooManyRequests(e) => Self::TooManyRequests(e),
            LoginError::Internal(e) => Self::Internal(e),
            LoginError::ServiceUnavailable(e) => Self::ServiceUnavailable(e),
        }
    }
}

/// The refusal of a one-time code, the same for every reason.
fn code_gone() -> OidcRequired {
    OidcRequired::new("the sign-in at the provider is missing, expired, or already used")
}

/// The unpadded base64url SHA-256 of `verifier` (RFC 7636 §4.2, `S256`).
pub(super) fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Whether `code` stands for a login begun with `verifier`; reading it does
/// not spend it.
async fn redeemable(storage: &Store, code: &str, verifier: &str) -> Result<bool, DbErr> {
    let found = storage.sign_in_code(code).await?;
    let known = found.is_some();
    let redeemable = found.is_some_and(|found| found.challenge == s256(verifier));
    if !redeemable {
        tracing::info!(
            known,
            "refused: no login for this one-time code and verifier"
        );
    }
    Ok(redeemable)
}

/// Creates an account for a finished login: [`crate::auth::register`], plus the
/// one-time code of the provider login the account is linked to. The code
/// stays good for the sign-in that follows.
///
/// Throttled per client address (see [`crate::limits`]).
#[kynos::post("/auth/oidc/register")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn oidc_register(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(throttle): Inject<Throttle>,
    Inject(cpu): Inject<CpuPool>,
    origin: Forwarded,
    Json(request): Json<OidcRegisterRequest>,
) -> Result<Json<RegisterResponse>, RegisterError> {
    throttle
        .check(Operation::Register, &client_key(&origin))
        .await?;
    options(&settings)?;
    if !redeemable(&storage, &request.code, &request.verifier).await? {
        return Err(code_gone().into());
    }
    let account = verified_account(&storage, &cpu, &request.profile).await?;
    let created = storage.create_linked_account(account.row, &request.code);
    let (usr_id, username) = (account.usr_id, account.username);
    match created.await {
        Ok(()) => {}
        Err(LinkError::CodeGone) => {
            tracing::info!(%usr_id, "register rejected: the login ended meanwhile");
            return Err(code_gone().into());
        }
        Err(LinkError::Insert(InsertError::Duplicate(detail))) => {
            tracing::info!(%usr_id, %username, %detail, "register rejected: concurrent duplicate");
            return Err(Conflict::new("this key or username is already registered").into());
        }
        Err(LinkError::Insert(InsertError::Db(error))) => return Err(error.into()),
    }
    tracing::info!(%usr_id, %username, "registered account linked to an oidc subject");
    Ok(Json(RegisterResponse { usr_id }))
}

/// Issues a session for a finished login *and* an answered key challenge:
/// [`crate::auth::login`], plus the one-time code, which it spends.
///
/// An account registered before the server had a provider is linked to the
/// login's subject here. One linked to another subject is refused 403
/// `forbidden`.
///
/// Throttled per client address (see [`crate::limits`]).
#[kynos::post("/auth/oidc/login")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn oidc_login(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(platform): Inject<Platform>,
    Inject(throttle): Inject<Throttle>,
    Inject(cpu): Inject<CpuPool>,
    origin: Forwarded,
    Json(request): Json<OidcLoginRequest>,
) -> Result<Json<LoginResponse>, OidcLoginError> {
    throttle
        .check(Operation::Login, &client_key(&origin))
        .await?;
    let session_ttl_secs = options(&settings)?.session_ttl_secs;
    if !redeemable(&storage, &request.code, &request.verifier).await? {
        return Err(code_gone().into());
    }
    let answer = LoginRequest {
        nonce: request.nonce,
        signature: request.signature,
    };
    let account = key_login(&storage, &platform, &cpu, &answer).await?;

    let token = random_token();
    let now = now_epoch();
    let expires_at = now + session_ttl_secs;
    let row = session::ActiveModel {
        token: Set(token.clone()),
        usr_id: Set(account.usr_id.clone()),
        created_at: Set(now),
        expires_at: Set(expires_at),
    };
    let usr_id = account.usr_id;
    match storage.create_linked_session(row, &request.code).await? {
        LinkedSession::Created => {}
        LinkedSession::CodeGone => {
            tracing::info!(%usr_id, "login rejected: the oidc login ended meanwhile");
            return Err(code_gone().into());
        }
        LinkedSession::LinkedElsewhere => {
            tracing::warn!(%usr_id, "login rejected: the key is linked to another oidc subject");
            let detail = "this key belongs to another user of the server's sign-in provider";
            return Err(Forbidden::new(detail).into());
        }
    }
    signed_in(&storage, &usr_id, now).await;
    tracing::info!(%usr_id, expires_at, "oidc login succeeded");
    Ok(Json(LoginResponse {
        usr_id,
        token,
        expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_rfc_7636_s256() {
        // RFC 7636, Appendix B.
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
