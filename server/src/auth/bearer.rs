//! The bearer-token security scheme: a session token issued by
//! `POST /auth/login`, resolved to its account on every protected request.
//! A route under `/admin` additionally demands the [`Grant::Admin`] scope,
//! which only the accounts `CRISP_ADMIN_USR_IDS` lists hold.

use kynos::error::rejection::AuthRejection;
use kynos::prelude::*;
use kynos::security::auth::{MaybeAuth, Scoped, Scopes};
use kynos::security::carrier::BearerToken;
use kynos::security::carrier::presented::Presented;
use kynos::security::{Authenticator, Authorizer, Head, Scope};

use sea_orm::DbErr;

use crate::config::ReadAccess;
use crate::db::account;
use crate::error::{DbFailure, Internal, ServiceUnavailable};
use crate::state::App;
use crate::storage::ProviderSession;
use crate::util::now_epoch;

/// An authenticated caller: the account a valid session token resolves to.
#[derive(Debug, Clone)]
pub struct AuthAccount {
    /// The authenticated account record.
    pub account: account::Model,
    /// The bearer token that authenticated this request.
    pub token: String,
    /// When that token's session was issued (epoch seconds): how recently
    /// the caller signed in.
    pub issued_at: i64,
    /// The approved device the session was issued to, by the fingerprint of
    /// its key; `None` for a session its owner opened.
    pub device: Option<String>,
}

/// What the session guard fails with: kynos's own 401 or 403 for a token it
/// judged, or Crisp's 503 or 500 when the session lookup itself failed.
///
/// A failed lookup is not a 401: that would tell every signed-in client its
/// session is invalid. So the authenticator refuses (401) only a token it
/// positively found unknown, expired, or orphaned, and answers a lookup the
/// database interrupted itself, with the problem body (`code` included) a
/// handler's own database failure gets: 503 for an outage, 500 otherwise.
/// No guarded handler runs on a credential nobody checked.
#[derive(Debug, thiserror::Error, kynos::ApiError)]
pub enum SessionError {
    /// The token was refused (401) or lacks a demanded scope (403).
    #[error(transparent)]
    Rejected(#[from] AuthRejection),
    /// See [`Internal`].
    #[error(transparent)]
    Internal(#[from] Internal),
    /// See [`ServiceUnavailable`].
    #[error(transparent)]
    ServiceUnavailable(#[from] ServiceUnavailable),
}

impl From<DbFailure> for SessionError {
    fn from(failure: DbFailure) -> Self {
        match failure {
            DbFailure::Unavailable(e) => Self::ServiceUnavailable(e),
            DbFailure::Internal(e) => Self::Internal(e),
        }
    }
}

/// The opaque session token issued by `POST /auth/login`, presented as
/// `Authorization: Bearer <token>`.
///
/// It sets `forbids = false`: an operation guarded by the bare scheme is
/// open to every valid session, so its authorizer never answers 403 there,
/// and kynos leaves that 403 undeclared. [`AdminSession`] still declares it,
/// since a [`Scoped`] guard always does.
#[derive(SecurityScheme)]
#[security(bearer)]
#[security(
    name = "sessionToken",
    forbids = false,
    credential = AuthAccount,
    scope = Grant,
    description = "An opaque session token issued by `POST /api/v1/auth/login`."
)]
pub struct SessionToken;

/// The same session token on a route that publishes recipes or accounts:
/// ignored while `CRISP_READ_ACCESS` is `public`, and required when it is
/// `accounts`. Its carrier is optional because only the authenticator knows
/// which of the two the server runs with.
#[derive(SecurityScheme)]
#[security(bearer, carrier = optional)]
#[security(
    name = "sessionToken",
    forbids = false,
    credential = (),
    scope = Grant,
    description = "An opaque session token issued by `POST /api/v1/auth/login`."
)]
pub struct ReadToken;

/// The guard of a read route. The description lists anonymous access beside
/// the token, since a server may allow it.
pub type Reader = MaybeAuth<ReadToken>;

/// What a session may be granted beyond acting as its own account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant {
    /// The session's account is a listed administrator.
    Admin,
}

impl Scope for Grant {
    fn name(&self) -> &'static str {
        match self {
            Self::Admin => "admin",
        }
    }
}

/// The scope set every `/admin` route demands: [`Grant::Admin`].
#[derive(Debug, Clone, Copy)]
pub struct AdminOnly;

impl Scopes for AdminOnly {
    type Scope = Grant;
    const REQUIRED: &'static [Grant] = &[Grant::Admin];
}

/// The guard of an `/admin` route: a session whose account is a listed
/// administrator. Any other session is refused 403.
pub type AdminSession = Scoped<SessionToken, AdminOnly>;

/// Whether `caller` may hold `scopes` under `admins`. A device never holds
/// one: its owner approved an agent that writes recipes, not an administrator.
fn authorized(caller: &AuthAccount, scopes: &[Grant], admins: &impl Fn(&str) -> bool) -> bool {
    scopes.iter().all(|scope| match scope {
        Grant::Admin => caller.device.is_none() && admins(&caller.account.usr_id),
    })
}

/// Resolves [`SessionToken`]s against storage.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionAuthenticator;

impl SessionAuthenticator {
    /// The account `presented` authenticates as.
    ///
    /// With an OpenID Connect provider configured, only a session signed in
    /// through it, or by a device whose approval is valid, counts, so turning
    /// the provider on ends every earlier one.
    /// The provider itself is never asked: its outage leaves sessions alone.
    pub(crate) async fn account(
        presented: Presented<BearerToken>,
        context: &App,
    ) -> Result<AuthAccount, SessionError> {
        let token = presented.require()?.into_inner();
        let failed = |what: &str, error: DbErr| {
            // `DbFailure::from` logs the error itself at ERROR.
            tracing::debug!(what, "lookup failed during authentication; refusing");
            Err(SessionError::from(DbFailure::from(error)))
        };
        let found = match &context.settings.oidc {
            Some(oidc) => {
                let validity = oidc.device_validity(now_epoch());
                context.storage.valid_linked_session(&token, validity).await
            }
            None => {
                let found = context.storage.valid_session(&token).await;
                found.map(|session| {
                    session.map(|session| ProviderSession {
                        session,
                        device: None,
                    })
                })
            }
        };
        let ProviderSession { session, device } = match found {
            Ok(Some(session)) => session,
            Ok(None) => {
                tracing::debug!("bearer token unknown or expired");
                return Err(AuthRejection::unauthenticated().into());
            }
            Err(error) => return failed("session", error),
        };
        match context.storage.account_by_usr_id(&session.usr_id).await {
            Ok(Some(account)) => {
                tracing::trace!(usr_id = %account.usr_id, "bearer token authenticated");
                Ok(AuthAccount {
                    account,
                    token,
                    issued_at: session.created_at,
                    device,
                })
            }
            Ok(None) => {
                tracing::warn!(usr_id = %session.usr_id, "session refers to a missing account");
                Err(AuthRejection::unauthenticated().into())
            }
            Err(error) => failed("account", error),
        }
    }
}

impl Authenticator<SessionToken, App> for SessionAuthenticator {
    type Error = SessionError;

    async fn authenticate(
        &self,
        presented: Presented<BearerToken>,
        _head: Head<'_>,
        context: &App,
    ) -> Result<AuthAccount, SessionError> {
        Self::account(presented, context).await
    }
}

impl Authenticator<ReadToken, App> for SessionAuthenticator {
    type Error = SessionError;

    async fn authenticate(
        &self,
        presented: Presented<BearerToken>,
        _head: Head<'_>,
        context: &App,
    ) -> Result<(), SessionError> {
        match context.settings.read_access {
            // Whatever was presented is left unread: an expired session must
            // not cost its holder what an anonymous reader gets.
            ReadAccess::Public => Ok(()),
            ReadAccess::Accounts => Self::account(presented, context).await.map(drop),
        }
    }
}

impl Authorizer<ReadToken, App, Grant> for SessionAuthenticator {
    async fn authorize(&self, (): &(), scopes: &[Grant], _: &App) -> Result<(), SessionError> {
        // No route demands a scope of a reader.
        if scopes.is_empty() {
            return Ok(());
        }
        Err(AuthRejection::forbidden().into())
    }
}

impl Authorizer<SessionToken, App, Grant> for SessionAuthenticator {
    async fn authorize(
        &self,
        credential: &AuthAccount,
        scopes: &[Grant],
        context: &App,
    ) -> Result<(), SessionError> {
        // Any authenticated account may act as itself; only `/admin` routes
        // demand a scope.
        let admins = |usr_id: &str| context.settings.moderation.is_admin(usr_id);
        if authorized(credential, scopes, &admins) {
            return Ok(());
        }
        tracing::info!(?scopes, "admin route refused: not an administrator");
        Err(AuthRejection::forbidden().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(usr_id: &str) -> AuthAccount {
        AuthAccount {
            account: account::Model {
                usr_id: usr_id.to_owned(),
                username: "u".to_owned(),
                display_name: "U".to_owned(),
                ed25519_pk: Vec::new(),
                ml_dsa_65_pk: Vec::new(),
                signed_profile: Vec::new(),
                created_at: 0,
            },
            token: "t".to_owned(),
            issued_at: 0,
            device: None,
        }
    }

    #[test]
    fn only_listed_accounts_hold_the_admin_scope() {
        let admins = |usr_id: &str| usr_id == "usr1admin";
        assert!(authorized(&caller("usr1admin"), &[Grant::Admin], &admins));
        assert!(!authorized(&caller("usr1user"), &[Grant::Admin], &admins));
        assert!(authorized(&caller("usr1user"), &[], &admins));
        assert_eq!(Grant::Admin.name(), "admin");
        let agent = AuthAccount {
            device: Some("ab".to_owned()),
            ..caller("usr1admin")
        };
        assert!(!authorized(&agent, &[Grant::Admin], &admins));
        assert!(authorized(&agent, &[], &admins));
    }
}
