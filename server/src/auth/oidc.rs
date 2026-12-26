//! Signing in through the configured OpenID Connect provider, on top of the
//! account's Crisp key, and the provider's back-channel logout.
//!
//! 1. The web app asks [`oidc_start`], which answers the provider page to
//!    open and a random verifier for the web app to keep; the server keeps
//!    only its digest.
//! 2. The provider sends the browser to [`oidc_callback`]. The server exchanges
//!    the provider's code, verifies the ID token, and sends the browser on to
//!    the web app with a one-time code of its own in the URL fragment, which
//!    no server or proxy logs. Provider tokens never leave the server.
//! 3. The web app redeems that code with its verifier *and* the key's
//!    signature: [`redeem::oidc_register`] creates an account, [`redeem::oidc_login`] a
//!    session.
//!
//! [`logout::backchannel_logout`] ends all of it when the provider says so.
//!
//! The verifier ties the one-time code to the browser that began the login,
//! so a code that leaks, or one planted by another site, redeems nothing.

use kynos::http::forwarded::Forwarded;
use kynos::prelude::*;
use kynos::response::status::{Location, Redirect};
use openidconnect::url::Url;
use serde::{Deserialize, Serialize};

use crate::config::{HttpOptions, OidcOptions};
use crate::error::{BadRequest, Internal, ServiceUnavailable};
use crate::limits::{Operation, Throttle, client_key};
use crate::oidc::{Provider, ProviderError};
use crate::operation_error;
use crate::state::{Oidc, Settings, Store};
use crate::storage::{LinkedSubject, NewCode, NewLogin};
use crate::util::{now_epoch, random_token};

pub mod logout;
pub mod redeem;

/// How long a browser may take at the provider, in seconds.
pub const LOGIN_TTL_SECS: i64 = 10 * 60;
/// How long the web app may take to redeem its one-time code, in seconds:
/// long enough to type a passphrase.
pub const CODE_TTL_SECS: i64 = 5 * 60;
/// The longest `return_to` accepted, in bytes.
const MAX_RETURN_TO_BYTES: usize = 2048;

/// The `POST /api/v1/auth/oidc/start` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct OidcStartRequest {
    /// The web app page the browser returns to: a URL without a fragment, on
    /// the redirect URL's own origin or one of `CRISP_ALLOWED_ORIGINS`.
    pub return_to: String,
}

/// The `POST /api/v1/auth/oidc/start` response body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct OidcStartResponse {
    /// The provider page to send the browser to.
    pub authorization_url: String,
    /// A secret to keep in the browser that goes there; the one-time code it
    /// comes back with is good only together with it.
    pub verifier: String,
}

/// What the provider adds to the redirect URL.
#[derive(Debug, QueryParams)]
pub struct OidcCallbackParams {
    /// The login this answers.
    pub state: Option<String>,
    /// The provider's authorization code.
    pub code: Option<String>,
    /// Why there is no code, e.g. `access_denied`.
    pub error: Option<String>,
    /// The provider's issuer identifier (RFC 9207), when it sends one.
    pub iss: Option<String>,
}

operation_error! {
    /// What `POST /auth/oidc/start` can fail with.
    pub enum OidcStartError { BadRequest, TooManyRequests } throttled
}

operation_error! {
    /// What `GET /auth/oidc/callback` can fail with.
    pub enum OidcCallbackError { BadRequest }
}

/// The provider's settings, on a server that has one.
pub(super) fn options(settings: &Settings) -> Result<&OidcOptions, BadRequest> {
    settings.oidc.as_ref().ok_or_else(|| {
        BadRequest::new("this server does not sign in through an OpenID Connect provider")
    })
}

/// The provider itself; configured without one is a wiring bug, answered 500.
fn provider(oidc: &Oidc) -> Result<&Provider, Internal> {
    let missing = || Internal::logged("oidc", &"configured, but no provider was connected");
    oidc.0.as_deref().ok_or_else(missing)
}

/// Checks that `return_to` is a page of the web app, so the callback is no
/// open redirect, and returns it normalized.
fn web_app_page(
    return_to: &str,
    oidc: &OidcOptions,
    http: &HttpOptions,
) -> Result<String, BadRequest> {
    let refused = || BadRequest::new("return_to is not a page of this server's web app");
    if return_to.len() > MAX_RETURN_TO_BYTES {
        return Err(refused());
    }
    let url = Url::parse(return_to).map_err(|_| refused())?;
    let origin = url.origin();
    let same = |other: &str| Url::parse(other).is_ok_and(|other| other.origin() == origin);
    let mut allowed = http.allowed_origins.iter().flatten();
    let known = same(oidc.redirect_url.as_str()) || allowed.any(|other| same(other));
    let bare = url.username().is_empty() && url.password().is_none() && url.fragment().is_none();
    // An opaque origin (`data:`) equals no other, so only http(s) gets here.
    if known && bare {
        Ok(url.into())
    } else {
        Err(refused())
    }
}

/// Starts a sign-in: remembers it, and answers the provider page to open.
///
/// Throttled per client address, from the login budget (see
/// [`crate::limits`]).
#[kynos::post("/auth/oidc/start")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn oidc_start(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(oidc): Inject<Oidc>,
    Inject(throttle): Inject<Throttle>,
    origin: Forwarded,
    Json(request): Json<OidcStartRequest>,
) -> Result<Json<OidcStartResponse>, OidcStartError> {
    throttle
        .check(Operation::Login, &client_key(&origin))
        .await?;
    let return_to = web_app_page(&request.return_to, options(&settings)?, &settings.http)?;
    let login = provider(&oidc)?
        .begin()
        .await
        .map_err(|error| ServiceUnavailable::logged("starting an oidc login", &error))?;
    let verifier = random_token();
    storage
        .begin_login(NewLogin {
            state: login.state,
            nonce: login.nonce,
            pkce_verifier: login.pkce_verifier,
            return_to,
            challenge: redeem::s256(&verifier),
            expires_at: now_epoch() + LOGIN_TTL_SECS,
        })
        .await?;
    tracing::info!("oidc login started");
    Ok(Json(OidcStartResponse {
        authorization_url: login.url,
        verifier,
    }))
}

/// Why a login came back without a one-time code, as `oidc_error` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// The user, or the provider's policy, declined.
    Denied,
    /// The provider could not be reached; trying again later may work.
    Unavailable,
    /// The provider's answer did not verify, or a logout overtook it.
    Failed,
}

impl Failure {
    /// The `oidc_error` value.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
        }
    }
}

/// Where the provider sends the browser. It exchanges the provider's code
/// and redirects to the web app with either `#oidc_code=…`, a single-use code
/// good for five minutes, or `#oidc_error=…`: `denied`, `unavailable`, or
/// `failed`.
///
/// The login is consumed before anything is sent, so a replayed callback
/// finds nothing. Without a login there is no page to return to: 400.
#[kynos::get("/auth/oidc/callback")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn oidc_callback(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(oidc): Inject<Oidc>,
    Query(params): Query<OidcCallbackParams>,
) -> Result<Redirect<303>, OidcCallbackError> {
    options(&settings)?;
    let provider = provider(&oidc)?;
    let state = params.state.unwrap_or_default();
    let Some(login) = storage.take_login(&state).await? else {
        tracing::info!("oidc callback refused: unknown, used, or expired state");
        let detail = "this sign-in is unknown, expired, or already used; start again";
        return Err(BadRequest::new(detail).into());
    };
    let answer = Answer {
        code: params.code,
        error: params.error,
        issuer: params.iss,
    };
    let outcome = match answer
        .subject(provider, login.nonce, login.pkce_verifier)
        .await
    {
        Ok(subject) => {
            let code = random_token();
            let issued = storage.issue_code(NewCode {
                code: code.clone(),
                challenge: login.challenge,
                subject,
                login_seq: login.seq,
                expires_at: now_epoch() + CODE_TTL_SECS,
            });
            if issued.await? {
                Ok(code)
            } else {
                tracing::info!("oidc login refused: the user logged out meanwhile");
                Err(Failure::Failed)
            }
        }
        Err(failure) => Err(failure),
    };
    let fragment = match outcome {
        Ok(code) => {
            tracing::info!("oidc login verified; one-time code issued");
            format!("oidc_code={code}")
        }
        Err(failure) => format!("oidc_error={}", failure.as_str()),
    };
    let location = Location::try_from(format!("{}#{fragment}", login.return_to))
        .map_err(|error| Internal::logged("the return location", &error))?;
    Ok(Redirect::to(location))
}

/// What the provider sent the browser back with.
struct Answer {
    /// Its authorization code.
    code: Option<String>,
    /// Its error.
    error: Option<String>,
    /// Its issuer identifier.
    issuer: Option<String>,
}

impl Answer {
    /// Exchanges the code for a verified subject.
    async fn subject(
        self,
        provider: &Provider,
        nonce: String,
        pkce_verifier: String,
    ) -> Result<LinkedSubject, Failure> {
        // RFC 9207: a code minted by another provider is not sent to ours,
        // and another provider's error is not taken for ours.
        let issuer = self.issuer.as_deref();
        match provider.may_have_sent(issuer).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(?issuer, "oidc callback does not name our issuer; refusing");
                return Err(Failure::Failed);
            }
            Err(error) => {
                tracing::error!(%error, "oidc callback names no issuer; cannot check it");
                return Err(Failure::Unavailable);
            }
        }
        let Some(code) = self.code else {
            let error = self.error.unwrap_or_default();
            tracing::info!(?error, "the oidc provider returned no code");
            let denied = error == "access_denied";
            return Err(if denied {
                Failure::Denied
            } else {
                Failure::Failed
            });
        };
        match provider.exchange(code, pkce_verifier, nonce).await {
            Ok(subject) => Ok(LinkedSubject {
                issuer: provider.issuer().to_owned(),
                sub: subject.sub,
                sid: subject.sid,
            }),
            Err(error @ ProviderError::Unavailable(_)) => {
                tracing::error!(%error, "oidc login failed");
                Err(Failure::Unavailable)
            }
            Err(error @ ProviderError::Refused(_)) => {
                tracing::warn!(%error, "oidc login refused");
                Err(Failure::Failed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use openidconnect::{ClientId, ClientSecret, IssuerUrl, RedirectUrl};

    use super::*;
    use crate::config::ClientAuth;

    #[test]
    fn a_login_returns_only_to_the_web_app() {
        let oidc = OidcOptions {
            issuer: IssuerUrl::new("https://id.example".into()).unwrap(),
            client_id: ClientId::new("crisp".into()),
            client_auth: ClientAuth::Secret(ClientSecret::new("s".into())),
            redirect_url: RedirectUrl::new(
                "https://crisp.example/api/v1/auth/oidc/callback".into(),
            )
            .unwrap(),
            session_ttl_secs: 60,
            device_session_ttl_secs: 60,
            device_approval_ttl_secs: 60,
        };
        let http = HttpOptions {
            allowed_origins: Some(vec!["http://localhost:3000".to_owned()]),
            ..HttpOptions::default()
        };
        for good in [
            "https://crisp.example/settings",
            "https://crisp.example:443/?x=1",
            "http://localhost:3000/settings",
        ] {
            assert!(web_app_page(good, &oidc, &http).is_ok(), "{good}");
        }
        let long = format!("https://crisp.example/{}", "a".repeat(MAX_RETURN_TO_BYTES));
        for bad in [
            "https://evil.example/",
            "https://crisp.example.evil.example/",
            "http://crisp.example/",
            "https://crisp.example:8443/",
            "https://user@crisp.example/",
            "https://crisp.example/#oidc_code=x",
            "javascript:alert(1)",
            "/settings",
            &long,
        ] {
            assert!(web_app_page(bad, &oidc, &http).is_err(), "{bad}");
        }
        // Any origin may call the API by default; that is no allowlist here.
        let open = HttpOptions::default();
        assert!(web_app_page("http://localhost:3000/", &oidc, &open).is_err());
    }
}
