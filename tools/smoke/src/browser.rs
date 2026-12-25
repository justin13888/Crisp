//! A person at a browser: the web app's side of the API, and the provider's
//! login page.

use crisp_core::model::meta::PublicKeySet;
use crisp_core::model::primitives::Timestamp;
use crisp_core::profile::sign_profile;
use crisp_core::sign::{SecretKeySet, login_message};
use crisp_core::verify::PlatformKey;
use crisp_mcp::api::{self, types};
use eyre::{OptionExt as _, Result, ensure, eyre};
use secrecy::SecretString;
use url::Url;

/// A browser on the stack's one origin, holding a Crisp key.
pub struct Browser {
    /// The origin.
    url: String,
    /// The provider.
    issuer: String,
    key: SecretKeySet,
    /// Follows no redirect, so each one can be looked at.
    http: reqwest::Client,
    api: api::Client,
}

/// How a login at the provider came back to the web app.
pub struct Login {
    /// The one-time code, or the reason there is none.
    pub outcome: Result<String, String>,
    verifier: String,
}

impl Browser {
    /// A browser at `url` whose user holds `key`.
    pub fn new(url: &str, issuer: &str, key: SecretKeySet) -> Result<Self> {
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        Ok(Self {
            url: url.to_owned(),
            issuer: issuer.to_owned(),
            key,
            http: http.build()?,
            api: api::Client::new(url).map_err(|e| eyre!("{url}: {e}"))?,
        })
    }

    /// Fetches `path` without a session.
    pub async fn get(&self, path: &str) -> Result<reqwest::Response> {
        Ok(self.http.get(format!("{}{path}", self.url)).send().await?)
    }

    /// The API without a session.
    pub fn anonymous(&self) -> &api::Client {
        &self.api
    }

    /// The API with the session `token`.
    pub fn signed_in(&self, token: &str) -> Result<api::Client> {
        let credential = api::Credential::Bearer(SecretString::from(token.to_owned()));
        let client = api::Client::new(&self.url).map_err(|e| eyre!("{}: {e}", self.url))?;
        Ok(client.with_credential("sessionToken", credential))
    }

    /// Whether `token` still authenticates; any answer but yes and 401 is an
    /// error.
    pub async fn is_signed_in(&self, token: &str) -> Result<bool> {
        match self.signed_in(token)?.sessions().await {
            Ok(_) => Ok(true),
            Err(e) if e.status().is_some_and(|s| s.as_u16() == 401) => Ok(false),
            Err(e) => Err(eyre!("listing sessions: {e}")),
        }
    }

    /// The hex-encoded signed profile that registers `username`.
    pub fn profile(&self, username: &str) -> Result<String> {
        let signed_at = Timestamp(crate::now()?);
        let profile = sign_profile(&self.key, username, "Smoke Cook", signed_at)?;
        Ok(hex::encode(profile))
    }

    /// Follows one redirect of a page load; where it leads.
    async fn follow(&self, page: Url) -> Result<Url> {
        let answer = self.http.get(page.clone()).send().await?;
        let status = answer.status();
        let location = answer.headers().get("location");
        let location = location.ok_or_else(|| eyre!("{page} answered {status}"))?;
        Ok(page.join(location.to_str()?)?)
    }

    /// Logs in at the provider as `user`, from the web app and back to it.
    pub async fn log_in(&self, user: &str) -> Result<Login> {
        let return_to = format!("{}/settings", self.url);
        let request = types::OidcStartRequest {
            return_to: return_to.clone(),
        };
        let started = self.api.oidc_start(&request).await;
        let started = started.map_err(|e| eyre!("starting: {e}"))?.into_inner();
        let mut page = Url::parse(&started.authorization_url)?;
        ensure!(page.as_str().starts_with(&self.issuer), "{page}");
        page.query_pairs_mut().append_pair("login_hint", user);
        let callback = self.follow(page).await?;
        let app = self.follow(callback).await?;
        let fragment = app.fragment().unwrap_or_default().to_owned();
        ensure!(app.as_str().starts_with(&return_to), "sent back to {app}");
        let outcome = match fragment.split_once('=') {
            Some(("oidc_code", code)) => Ok(code.to_owned()),
            Some(("oidc_error", reason)) => Err(reason.to_owned()),
            _ => return Err(eyre!("sent back to {app}")),
        };
        Ok(Login {
            outcome,
            verifier: started.verifier,
        })
    }

    /// Logs in at the provider as `username`, which must work; the code and
    /// its verifier.
    async fn let_in(&self, username: &str) -> Result<(String, String)> {
        let Login { outcome, verifier } = self.log_in(username).await?;
        let code = outcome.map_err(|reason| eyre!("the provider login failed: {reason}"))?;
        Ok((code, verifier))
    }

    /// Registers `username`, both here and at the provider.
    pub async fn register(&self, username: &str) -> Result<()> {
        let (code, verifier) = self.let_in(username).await?;
        let request = types::OidcRegisterRequest {
            profile: self.profile(username)?,
            code,
            verifier,
        };
        let registered = self.api.oidc_register(&request).await;
        registered.map_err(|e| eyre!("registering: {e}"))?;
        Ok(())
    }

    /// Signs in as `username` with the provider and the key; the session.
    pub async fn sign_in(&self, username: &str) -> Result<String> {
        let (code, verifier) = self.let_in(username).await?;
        let request = types::ChallengeRequest {
            username: username.to_owned(),
        };
        let challenge = self.api.challenge(&request).await;
        let challenge = challenge.map_err(|e| eyre!("challenge: {e}"))?.into_inner();
        let message = login_message(&challenge.audience, &hex::decode(&challenge.nonce)?)?;
        let request = types::OidcLoginRequest {
            nonce: challenge.nonce,
            signature: hex::encode(self.key.sign(&message)?),
            code,
            verifier,
        };
        let session = self.api.oidc_login(&request).await;
        let session = session.map_err(|e| eyre!("signing in: {e}"))?.into_inner();
        Ok(session.token)
    }

    /// Has the provider end `user`'s sessions and tell the server.
    pub async fn end_provider_session(&self, user: &str) -> Result<()> {
        let url = format!("{}/end-session?sub={user}", self.issuer);
        let answer = self.http.post(url).send().await?;
        let status = answer.status();
        ensure!(
            status.is_success(),
            "the server answered the logout {status}: {}",
            answer.text().await?
        );
        Ok(())
    }

    /// The keys the server endorses with, as a client pins them.
    pub async fn platform_keys(&self) -> Result<Vec<PlatformKey>> {
        let info = self.api.server_info().await;
        let info = info.map_err(|e| eyre!("server-info: {e}"))?.into_inner();
        let keys = info.platform_keys.iter().map(|key| {
            let bytes = |hex: &str| hex::decode(hex);
            Ok(PlatformKey {
                keyset: PublicKeySet {
                    ed25519: bytes(&key.ed25519)?,
                    ml_dsa_65: bytes(&key.ml_dsa_65)?,
                },
                valid_from: Timestamp(0),
                valid_until: None,
            })
        });
        let keys = keys.collect::<Result<Vec<_>>>()?;
        keys.first().ok_or_eyre("no platform key")?;
        Ok(keys)
    }
}
