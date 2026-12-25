//! The provider's back-channel logout.

use kynos::extract::body::form::Form;
use kynos::prelude::*;
use serde::{Deserialize, Serialize};

use super::{LOGIN_TTL_SECS, options, provider};
use crate::error::{BadRequest, ServiceUnavailable};
use crate::oidc::ProviderError;
use crate::operation_error;
use crate::state::{Oidc, Settings, Store};
use crate::storage::{LogoutScope, NewLogout};
use crate::util::now_epoch;

/// The `POST /api/v1/auth/oidc/backchannel-logout` form.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct BackchannelLogout {
    /// The provider's signed logout token.
    pub logout_token: String,
}

operation_error! {
    /// What `POST /auth/oidc/backchannel-logout` can fail with.
    pub enum BackchannelLogoutError { BadRequest }
}

/// The provider's back-channel logout (OpenID Connect Back-Channel Logout
/// 1.0): ends every session the token names, by `sid` where both have one and
/// by `sub` otherwise, and every sign-in it overlaps. A token is accepted
/// once; an invalid or replayed one is refused 400.
///
/// It is not rate limited, so a burst of logouts is never dropped.
#[kynos::post("/auth/oidc/backchannel-logout")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn backchannel_logout(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(oidc): Inject<Oidc>,
    Form(form): Form<BackchannelLogout>,
) -> Result<(), BackchannelLogoutError> {
    options(&settings)?;
    let provider = provider(&oidc)?;
    let logout = match provider.logout_token(&form.logout_token).await {
        Ok(logout) => logout,
        Err(error @ ProviderError::Unavailable(_)) => {
            return Err(ServiceUnavailable::logged("verifying a logout token", &error).into());
        }
        Err(error @ ProviderError::Refused(_)) => {
            tracing::warn!(%error, "logout token refused");
            return Err(BadRequest::new("the logout token is not valid").into());
        }
    };
    let ended = storage
        .record_logout(NewLogout {
            issuer: provider.issuer().to_owned(),
            jti: logout.jti.clone(),
            scope: LogoutScope {
                sub: logout.sub,
                sid: logout.sid,
            },
            // Kept while the token could be replayed, and while a login that
            // began before it could still come back.
            expires_at: logout.expires_at.max(now_epoch() + LOGIN_TTL_SECS),
        })
        .await?;
    let Some(ended) = ended else {
        tracing::warn!(jti = %logout.jti, "logout token refused: already used");
        return Err(BadRequest::new("the logout token was already used").into());
    };
    tracing::info!(jti = %logout.jti, ended, "oidc back-channel logout");
    Ok(())
}
