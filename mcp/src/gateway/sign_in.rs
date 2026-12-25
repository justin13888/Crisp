//! Signing in: with the identity key alone, or, on a server that signs in
//! through an OpenID Connect provider, with this machine's device key too,
//! which the user approves once in the web app.

use std::future::Future;
use std::time::{Duration, Instant};

use crisp_core::identity::key_fingerprint;
use crisp_core::sign::{device_login_message, login_message};
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tracing::{Instrument as _, debug, info, info_span, warn};

use super::{GatewayError, HttpGateway, answered};
use crate::api::{self, types};

/// How long [`HttpGateway::probe`] waits for the server, so asking
/// for the status never hangs on an unreachable one.
const STATE_TIMEOUT: Duration = Duration::from_secs(10);

/// This machine waiting for its owner to approve it in the web app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingApproval {
    /// The code to enter in the web app, under Settings.
    pub code: String,
    /// When the code stops working, in seconds since the Unix epoch. A new
    /// one is issued after that.
    pub expires_at: i64,
    /// The device name the web app will show.
    pub device_name: String,
    /// The key fingerprint the web app will show.
    pub fingerprint: String,
}

impl std::fmt::Display for PendingApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "this device is waiting for approval: sign in to the Crisp web app on this server, \
             open Settings, and enter the code {}. Approve it only if it shows the name {:?} \
             and the fingerprint {}. Then try again",
            self.code, self.device_name, self.fingerprint
        )
    }
}

/// What a sign-in would find, for `crisp_status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignInState {
    /// The approval this machine waits for, if it does.
    pub pending: Option<PendingApproval>,
    /// Why the server cannot be used, if it cannot.
    pub problem: Option<String>,
}

/// The outcome of a sign-in the server did not refuse.
enum SignIn {
    /// A client carrying the session.
    Open(api::Client),
    /// The device is not approved yet.
    Waiting(PendingApproval),
}

impl HttpGateway {
    /// A sign-in step's [`Self::failure`]: unless a limit was passed, which
    /// says nothing about the account, it adds a hint about registering the
    /// identity, `key` naming what it is registered with.
    fn sign_in_failure<E: std::fmt::Display>(
        &self,
        what: &str,
        started: Instant,
        error: &api::Error<E>,
        key: &str,
    ) -> GatewayError {
        self.limits
            .exceeded(what, started, error)
            .unwrap_or_else(|| {
                let username = &self.config.username;
                GatewayError(format!(
                    "{} (is {username:?} registered on this server{key}? \
                     Register it in the Crisp app first)",
                    answered(what, error).0
                ))
            })
    }

    /// A signed-in client, signing in when there is no session yet.
    pub(super) async fn signed_in(&self) -> Result<api::Client, GatewayError> {
        let mut session = self.session.lock().await;
        if let Some(client) = session.as_ref() {
            return Ok(client.clone());
        }
        let span = info_span!("sign_in", username = %self.config.username);
        match self.sign_in().instrument(span).await? {
            SignIn::Open(client) => {
                *session = Some(client.clone());
                Ok(client)
            }
            SignIn::Waiting(pending) => Err(GatewayError(pending.to_string())),
        }
    }

    /// The client reads go through: the session at hand, or none. A public
    /// server answers both alike.
    pub(super) async fn reader(&self) -> api::Client {
        let session = self.session.lock().await;
        session.as_ref().unwrap_or(&self.client).clone()
    }

    /// Sends `request` through `client`. A refused session (missing, expired,
    /// or ended elsewhere) earns exactly one fresh sign-in; any other answer
    /// is final. Also returns when the answered attempt started.
    pub(super) async fn answer<T, E, F>(
        &self,
        client: api::Client,
        request: impl Fn(api::Client) -> F,
    ) -> Result<(Instant, Result<T, api::Error<E>>), GatewayError>
    where
        F: Future<Output = Result<T, api::Error<E>>>,
    {
        let started = Instant::now();
        match request(client).await {
            Err(e) if e.status().map(|s| s.as_u16()) == Some(401) => {
                debug!("the session was refused; signing in again");
                *self.session.lock().await = None;
                let client = self.signed_in().await?;
                let started = Instant::now();
                Ok((started, request(client).await))
            }
            first => Ok((started, first)),
        }
    }

    /// What signing in finds, giving up after [`STATE_TIMEOUT`]. A server
    /// that takes the key alone is only asked how it signs in.
    pub(super) async fn probe(&self) -> SignInState {
        let checked = tokio::time::timeout(STATE_TIMEOUT, self.checked()).await;
        let (pending, problem) = match checked {
            Ok(Ok(pending)) => (pending, None),
            Ok(Err(error)) => (None, Some(error.0)),
            Err(_) => {
                let message = format!("the server did not answer within {STATE_TIMEOUT:?}");
                (None, Some(message))
            }
        };
        if let Some(problem) = &problem {
            warn!(problem, "the server cannot be used");
        }
        SignInState { pending, problem }
    }

    /// The approval this machine waits for, if any. A session at hand is
    /// tried first, since the server may have ended it: the device removed,
    /// its approval lapsed, or the account suspended.
    async fn checked(&self) -> Result<Option<PendingApproval>, GatewayError> {
        if !self.needs_device().await? {
            return Ok(None);
        }
        let mut session = self.session.lock().await;
        if let Some(client) = session.as_ref() {
            let started = Instant::now();
            match client.sessions().await {
                Ok(_) => return Ok(None),
                Err(e) if e.status().map(|s| s.as_u16()) == Some(401) => {
                    debug!("the session was refused; signing in again");
                    *session = None;
                }
                Err(e) => return Err(self.failure("checking the session", started, &e)),
            }
        }
        match self.sign_in().await? {
            SignIn::Open(client) => {
                *session = Some(client);
                Ok(None)
            }
            SignIn::Waiting(pending) => Ok(Some(pending)),
        }
    }

    /// Whether the server signs in through a provider, and so wants an
    /// approved device.
    async fn needs_device(&self) -> Result<bool, GatewayError> {
        let started = Instant::now();
        let info = self.client.server_info().await;
        let info = info.map_err(|e| self.failure("reading how to sign in", started, &e))?;
        Ok(info.into_inner().oidc_sign_in == Some(true))
    }

    async fn sign_in(&self) -> Result<SignIn, GatewayError> {
        let secret = self.signer.unlock().await.map_err(|e| GatewayError(e.0))?;
        let device = if self.needs_device().await? {
            let device = self.device.as_ref().ok_or_else(|| {
                GatewayError("this server needs a device key, and none is configured".into())
            })?;
            Some((device, device.key().map_err(|e| GatewayError(e.0))?))
        } else {
            None
        };
        let started = Instant::now();
        let challenge = self
            .client
            .challenge(&types::ChallengeRequest {
                username: self.config.username.clone(),
            })
            .await
            .map_err(|e| self.sign_in_failure("starting sign-in", started, &e, ""))?
            .into_inner();
        let nonce = hex::decode(&challenge.nonce)
            .map_err(|e| GatewayError(format!("the server sent a malformed challenge: {e}")))?;
        let unsigned = |e| GatewayError(format!("could not sign in: {e}"));
        let Some((device, device_key)) = device else {
            let message = login_message(&challenge.audience, &nonce).map_err(unsigned)?;
            let signature = hex::encode(secret.sign(&message).map_err(unsigned)?);
            return self.key_login(challenge.nonce, signature).await;
        };
        let keyset = device_key.public_keyset();
        let fingerprint = key_fingerprint(&keyset).map_err(unsigned)?;
        let message =
            device_login_message(&challenge.audience, &nonce, &fingerprint).map_err(unsigned)?;
        let request = types::DeviceLoginRequest {
            nonce: challenge.nonce,
            device_name: device.name().to_owned(),
            device_key: types::DeviceKey {
                ed25519: hex::encode(keyset.ed25519),
                ml_dsa_65: hex::encode(keyset.ml_dsa_65),
            },
            signature: hex::encode(secret.sign(&message).map_err(unsigned)?),
            device_signature: hex::encode(device_key.sign(&message).map_err(unsigned)?),
        };
        self.device_login(&request, hex::encode(fingerprint)).await
    }

    /// The last step of a sign-in with the identity key alone.
    async fn key_login(&self, nonce: String, signature: String) -> Result<SignIn, GatewayError> {
        let started = Instant::now();
        let session = self
            .client
            .login(&types::LoginRequest { nonce, signature })
            .await
            .map_err(|e| {
                self.sign_in_failure("signing in", started, &e, " with the key in CRISP_KEY_FILE")
            })?
            .into_inner();
        info!(expires_at = session.expires_at, "signed in");
        Ok(self.opened(session.token))
    }

    /// The last step of a sign-in as this device.
    async fn device_login(
        &self,
        request: &types::DeviceLoginRequest,
        fingerprint: String,
    ) -> Result<SignIn, GatewayError> {
        let started = Instant::now();
        let answer = self.client.device_login(request).await;
        let answer = answer.map_err(|e| match e.status().map(|s| s.as_u16()) {
            Some(403) => GatewayError(
                "signing in: the server refused this device (403). Either the account is \
                 suspended, or its owner has not signed in to the web app for too long: signing \
                 in there renews the approval"
                    .into(),
            ),
            _ => self.sign_in_failure("signing in", started, &e, " with the key in CRISP_KEY_FILE"),
        })?;
        let answer = answer.into_inner();
        if let Some(session) = answer.session {
            info!(expires_at = session.expires_at, device = %fingerprint, "signed in as a device");
            return Ok(self.opened(session.token));
        }
        let approval = answer.approval.ok_or_else(|| {
            GatewayError("signing in: the server sent neither a session nor a code".into())
        })?;
        info!(expires_at = approval.expires_at, device = %fingerprint, "waiting for approval");
        Ok(SignIn::Waiting(PendingApproval {
            code: approval.code,
            expires_at: approval.expires_at,
            device_name: request.device_name.clone(),
            fingerprint,
        }))
    }

    /// A client carrying the session `token`.
    fn opened(&self, token: String) -> SignIn {
        let credential = api::Credential::Bearer(SecretString::from(token));
        let client = self.client.clone();
        SignIn::Open(client.with_credential("sessionToken", credential))
    }
}
