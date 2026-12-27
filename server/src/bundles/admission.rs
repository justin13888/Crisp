//! Who may upload a bundle, decided before any of it is read.
//!
//! Reading an upload commits memory to it for as long as its client keeps it
//! open, so everything that can refuse one from its head does so first. That
//! makes admission the guard of `POST /bundles`, which
//! [`crate::routes::router`] runs ahead of whatever reads the body: the
//! session is resolved, then a slot is taken for the upload
//! ([`UploadSlots`](crate::limits::UploadSlots)), then the publish budget is
//! spent. The slot comes before the budget so that an upload refused for want
//! of one costs the account nothing.

use bytes::Bytes;
use kynos::error::rejection::AuthRejection;
use kynos::prelude::*;
use kynos::security::carrier::BearerToken;
use kynos::security::carrier::presented::Presented;
use kynos::security::{Authenticates, Authenticator, Head};

use crate::auth::{AuthAccount, SessionAuthenticator, SessionError};
use crate::error::{Internal, ServiceUnavailable, TooManyRequests, UploadsFull};
use crate::limits::{Operation, Refusal, UploadRefusal, UploadSlot};
use crate::state::App;

/// An upload the server has agreed to read.
#[derive(Debug)]
pub struct AdmittedUpload {
    /// The authenticated uploader.
    pub caller: AuthAccount,
    /// The upload's slot: keep it for as long as anything of the upload is
    /// in memory.
    pub slot: UploadSlot,
}

/// An endorsed bundle on its way back to its publisher.
struct HeldBytes {
    /// The endorsed `.crisp` file.
    bytes: Vec<u8>,
    /// Released with the bytes.
    _slot: UploadSlot,
}

impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// `bytes`, holding the upload's `slot` until the last of them is sent, so a
/// client that stops reading its answers holds no more of them than it could
/// uploads.
pub(super) fn held(bytes: Vec<u8>, slot: UploadSlot) -> Bytes {
    Bytes::from_owner(HeldBytes { bytes, _slot: slot })
}

/// What refuses an upload before its body is read.
#[derive(Debug, thiserror::Error, kynos::ApiError)]
pub enum AdmissionError {
    /// The session token was refused (401).
    #[error(transparent)]
    Rejected(#[from] AuthRejection),
    /// The account's publish budget is spent, or it has too many uploads in
    /// flight. See [`TooManyRequests`].
    #[error(transparent)]
    TooManyRequests(#[from] TooManyRequests),
    /// See [`UploadsFull`].
    #[error(transparent)]
    UploadsFull(#[from] UploadsFull),
    /// See [`Internal`].
    #[error(transparent)]
    Internal(#[from] Internal),
    /// See [`ServiceUnavailable`].
    #[error(transparent)]
    ServiceUnavailable(#[from] ServiceUnavailable),
}

impl From<SessionError> for AdmissionError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Rejected(e) => Self::Rejected(e),
            SessionError::Internal(e) => Self::Internal(e),
            SessionError::ServiceUnavailable(e) => Self::ServiceUnavailable(e),
        }
    }
}

impl From<UploadRefusal> for AdmissionError {
    fn from(refusal: UploadRefusal) -> Self {
        match refusal {
            UploadRefusal::Account(e) => Self::TooManyRequests(e),
            UploadRefusal::Server(e) => Self::UploadsFull(e),
        }
    }
}

impl From<Refusal> for AdmissionError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Limited(e) => Self::TooManyRequests(e),
            Refusal::Unavailable(e) => Self::ServiceUnavailable(e),
        }
    }
}

/// The session token on `POST /bundles`: the same token as
/// [`SessionToken`](crate::auth::SessionToken), which here must also be let
/// upload.
#[derive(SecurityScheme)]
#[security(bearer)]
#[security(
    name = "sessionToken",
    forbids = false,
    credential = AdmittedUpload,
    description = "An opaque session token issued by `POST /api/v1/auth/login`."
)]
pub struct UploadToken;

/// Admits uploads: resolves the session as [`SessionAuthenticator`] does, then
/// holds its account to the upload limits.
#[derive(Debug)]
pub struct UploadAuthenticator;

impl Authenticates<UploadToken> for App {
    type Authenticator = UploadAuthenticator;

    fn authenticator(&self) -> &Self::Authenticator {
        &UploadAuthenticator
    }
}

impl Authenticator<UploadToken, App> for UploadAuthenticator {
    type Error = AdmissionError;

    async fn authenticate(
        &self,
        presented: Presented<BearerToken>,
        _head: Head<'_>,
        context: &App,
    ) -> Result<AdmittedUpload, AdmissionError> {
        let caller = SessionAuthenticator::account(presented, context).await?;
        let usr_id = &caller.account.usr_id;
        let slot = context.uploads.take(usr_id)?;
        context.throttle.check(Operation::Publish, usr_id).await?;
        tracing::debug!(%usr_id, "upload admitted");
        Ok(AdmittedUpload { caller, slot })
    }
}
