//! The Crisp server, behind a trait: publishing, downloading, and searching
//! through the spargen-generated client, signed in as the user's identity.
//!
//! Sign-in ([`sign_in`]) is challenge → signature → bearer token, done on
//! first need and once more if the server later answers 401. Reading is
//! anonymous until the server answers 401. Accounts are never created here:
//! registering is a deliberate act the user takes in the web app.
//!
//! Every request is bounded by [`Limits`]: an overall timeout from connect
//! to the last body byte, and a cap on the response body's size. A server
//! that asks its clients for a TLS certificate gets the one in
//! [`ClientCertFiles`].

mod bounded;
mod sign_in;
mod tls;

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::info;

use crate::api;
use crate::config::ServerConfig;
use crate::device::Device;
use crate::signer::Signer;

pub use bounded::{Limits, MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, TooLarge};
pub use sign_in::{PendingApproval, SignInState};
pub use tls::ClientCertFiles;

/// A server operation that failed, in words an LLM can relay.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct GatewayError(pub String);

/// What to search for. Empty lists do not filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchQuery {
    /// Free text, e.g. `carbonara`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    /// Cuisine slugs the recipe must have.
    #[serde(default)]
    pub cuisine: Vec<String>,
    /// Course codes the recipe must have.
    #[serde(default)]
    pub course: Vec<String>,
    /// Diet codes the recipe must have.
    #[serde(default)]
    pub diet: Vec<String>,
    /// Allergens the recipe must not declare.
    #[serde(default)]
    pub allergen_free: Vec<String>,
    /// The recipe's language, e.g. `en`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// At most this many results (1–200, default 20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// One published recipe a search found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchHit {
    /// The document id, usable as `based_on`.
    pub doc_id: String,
    /// The title.
    pub title: String,
    /// The title's language.
    pub language: String,
    /// The authors' display names.
    pub authors: Vec<String>,
    /// Cuisine slugs.
    pub cuisine: Vec<String>,
    /// Course codes.
    pub course: Vec<String>,
    /// Diet codes.
    pub diet: Vec<String>,
    /// Free tags.
    pub tags: Vec<String>,
}

/// A Crisp server.
#[async_trait]
pub trait Gateway: Send + Sync {
    /// The server's URL, or `None` when no server is configured.
    fn url(&self) -> Option<String>;

    /// Publishes an author-signed file; returns the endorsed file.
    async fn publish(&self, bundle: Vec<u8>) -> Result<Vec<u8>, GatewayError>;

    /// The latest published revision of `doc_id`, or `None`.
    async fn download(&self, doc_id: &str) -> Result<Option<Vec<u8>>, GatewayError>;

    /// Searches published recipes.
    async fn search(&self, query: SearchQuery) -> Result<Vec<SearchHit>, GatewayError>;

    /// Whether the server can be signed in to, or what it waits for. A
    /// server with nothing to report is the default.
    async fn sign_in_state(&self) -> SignInState {
        SignInState::default()
    }
}

/// The gateway when no server is configured: every call explains the setup.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoServer;

const NO_SERVER: &str = "no Crisp server is configured: set CRISP_SERVER_URL and \
                         CRISP_SERVER_USERNAME (an account registered in the Crisp app)";

#[async_trait]
impl Gateway for NoServer {
    fn url(&self) -> Option<String> {
        None
    }

    async fn publish(&self, _bundle: Vec<u8>) -> Result<Vec<u8>, GatewayError> {
        Err(GatewayError(NO_SERVER.into()))
    }

    async fn download(&self, _doc_id: &str) -> Result<Option<Vec<u8>>, GatewayError> {
        Err(GatewayError(NO_SERVER.into()))
    }

    async fn search(&self, _query: SearchQuery) -> Result<Vec<SearchHit>, GatewayError> {
        Err(GatewayError(NO_SERVER.into()))
    }
}

/// A real server over HTTP.
pub struct HttpGateway {
    config: ServerConfig,
    limits: Limits,
    client: api::Client,
    signer: Arc<Signer>,
    device: Option<Device>,
    session: Mutex<Option<api::Client>>,
}

impl std::fmt::Debug for HttpGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpGateway")
            .field("url", &self.config.url)
            .finish_non_exhaustive()
    }
}

/// The query string for a search: blank text and empty filters are left
/// out, lists are comma-joined, and the page size defaults to 20.
fn search_params(query: SearchQuery) -> api::SearchParams {
    let joined = |values: &[String]| (!values.is_empty()).then(|| values.join(","));
    api::SearchParams {
        q: query.q.filter(|q| !q.trim().is_empty()),
        cuisine: joined(&query.cuisine),
        course: joined(&query.course),
        diet: joined(&query.diet),
        allergen_free: joined(&query.allergen_free),
        ingredient: None,
        language: query.language,
        limit: Some(query.limit.unwrap_or(20)),
        offset: None,
    }
}

/// What a failed download's status means: 404 is "no such recipe"; 410
/// is a recipe the server took down; anything else is a failure.
fn download_status(
    doc_id: &str,
    status: Option<u16>,
) -> Option<Result<Option<Vec<u8>>, GatewayError>> {
    match status {
        Some(404) => Some(Ok(None)),
        Some(410) => Some(Err(GatewayError(format!(
            "{doc_id} was taken down or unpublished on the server (410)"
        )))),
        _ => None,
    }
}

/// Describes a call that failed with the server's answer, or without one:
/// the status when there is one, then the error.
fn answered<E: std::fmt::Display>(what: &str, error: &api::Error<E>) -> GatewayError {
    match error.status().map(|s| s.as_u16()) {
        Some(401) => GatewayError(format!("{what}: the server refused the sign-in (401)")),
        Some(status) => GatewayError(format!("{what}: the server answered {status}: {error}")),
        None => GatewayError(format!("{what}: {error}")),
    }
}

impl HttpGateway {
    /// A gateway for `config`, signing in with `signer`, under the default
    /// [`Limits`].
    ///
    /// # Errors
    ///
    /// Returns a [`GatewayError`] for a malformed server URL.
    pub fn new(config: ServerConfig, signer: Arc<Signer>) -> Result<Self, GatewayError> {
        Self::with_limits(config, signer, Limits::default())
    }

    /// A gateway for `config`, signing in with `signer`, whose every request
    /// is bounded by `limits`.
    ///
    /// # Errors
    ///
    /// Returns a [`GatewayError`] for a malformed server URL, or when the
    /// HTTP client cannot start (its TLS backend fails to initialise).
    pub fn with_limits(
        config: ServerConfig,
        signer: Arc<Signer>,
        limits: Limits,
    ) -> Result<Self, GatewayError> {
        let client = limits.client(&config.url, None)?;
        Ok(Self {
            config,
            limits,
            client,
            signer,
            device: None,
            session: Mutex::new(None),
        })
    }

    /// This gateway, signing in as `device` where the server approves
    /// devices.
    #[must_use]
    pub fn with_device(mut self, device: Device) -> Self {
        self.device = Some(device);
        self
    }

    /// This gateway, presenting the certificate in `files` to a server that
    /// asks for one. The files are read now, and again whenever the server
    /// refuses the certificate.
    ///
    /// # Errors
    ///
    /// Returns a [`GatewayError`] naming the variable to fix when a file is
    /// missing, is not PEM, or is a key others can read, or when the key is
    /// not the certificate's.
    pub fn with_client_cert(mut self, files: ClientCertFiles) -> Result<Self, GatewayError> {
        self.client = self.limits.client(&self.config.url, Some(files))?;
        Ok(self)
    }

    /// Describes a call to `what` that failed before the server's answer
    /// could say anything: it passed a limit, or the server refused the
    /// client's certificate. `None` for any other failure.
    fn unanswered<E>(
        &self,
        what: &str,
        started: Instant,
        error: &api::Error<E>,
    ) -> Option<GatewayError> {
        self.limits
            .exceeded(what, started, error)
            .or_else(|| tls::refused(what, error))
    }

    /// Describes a call to `what` that started at `started` and failed: as
    /// [`Self::unanswered`] does, else by the status when there is one, then
    /// the error.
    fn failure<E: std::fmt::Display>(
        &self,
        what: &str,
        started: Instant,
        error: &api::Error<E>,
    ) -> GatewayError {
        self.unanswered(what, started, error)
            .unwrap_or_else(|| answered(what, error))
    }
}

#[async_trait]
impl Gateway for HttpGateway {
    fn url(&self) -> Option<String> {
        Some(self.config.url.clone())
    }

    async fn publish(&self, bundle: Vec<u8>) -> Result<Vec<u8>, GatewayError> {
        let body = bytes::Bytes::from(bundle);
        let client = self.signed_in().await?;
        let (started, answer) = self
            .answer(client, |client| {
                let body = body.clone();
                async move { client.publish(&body).await }
            })
            .await?;
        let endorsed = answer
            .map_err(|e| self.failure("publishing", started, &e))?
            .into_inner()
            .to_vec();
        info!(bytes = endorsed.len(), "published");
        Ok(endorsed)
    }

    async fn download(&self, doc_id: &str) -> Result<Option<Vec<u8>>, GatewayError> {
        let (started, answer) = self
            .answer(self.reader().await, |client| async move {
                client.get_latest(doc_id.to_owned()).await
            })
            .await?;
        match answer {
            Ok(bytes) => Ok(Some(bytes.into_inner().to_vec())),
            Err(e) => download_status(doc_id, e.status().map(|s| s.as_u16()))
                .unwrap_or_else(|| Err(self.failure("downloading", started, &e))),
        }
    }

    async fn search(&self, query: SearchQuery) -> Result<Vec<SearchHit>, GatewayError> {
        let params = search_params(query);
        let (started, answer) = self
            .answer(self.reader().await, |client| {
                let params = params.clone();
                async move { client.search(params).await }
            })
            .await?;
        let page = answer
            .map_err(|e| self.failure("searching", started, &e))?
            .into_inner();
        Ok(page
            .recipes
            .into_iter()
            .map(|r| SearchHit {
                doc_id: r.doc_id,
                title: r.title,
                language: r.language,
                authors: r.authors.into_iter().map(|a| a.name).collect(),
                cuisine: r.cuisine,
                course: r.course,
                diet: r.diet,
                tags: r.tags,
            })
            .collect())
    }

    async fn sign_in_state(&self) -> SignInState {
        self.probe().await
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
