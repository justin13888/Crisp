//! The TLS side of every request: which certificate `crisp-mcp` presents to
//! a server that asks its clients for one, and what a refusal means.
//!
//! The certificate is read when the gateway is built, so a bad file stops
//! the process at start, and again each time the server refuses it, so a
//! renewed short-lived one needs no restart. A refused handshake never
//! carried its request to the application, so the request is sent once more.
//! A connection lost before the server's reason could be read may be such a
//! refusal, so the certificate is read again then too, but only a request that
//! changes nothing is sent again. Either way the repeat has only the time the
//! first attempt left it.

use std::error::Error as StdError;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use rustls::AlertDescription;
use rustls::pki_types::pem::{Error as PemError, PemObject as _};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use super::GatewayError;
use crate::api::{self, ExecuteFuture, HttpBackend, HttpBody, TransportError};
use crate::config::ConfigError;
use crate::signer::{open_private, unreadable};

/// The variable naming the certificate, as it appears in error messages.
const CERT_PATH: &str = "CRISP_CLIENT_CERT_PATH";
/// The variable naming the certificate's key, as it appears in error messages.
const KEY_PATH: &str = "CRISP_CLIENT_KEY_PATH";

/// The PEM files of the certificate `crisp-mcp` presents to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCertFiles {
    /// The certificate, followed by any intermediates.
    pub cert: PathBuf,
    /// The certificate's private key, unencrypted.
    pub key: PathBuf,
}

impl ClientCertFiles {
    /// Reads `CRISP_CLIENT_CERT_PATH` and `CRISP_CLIENT_KEY_PATH` through
    /// `lookup`; `None` when neither is set.
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] when only one of the two is set.
    pub fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let alone = |set, missing| Err(ConfigError(format!("{set} is set: also set {missing}")));
        match (lookup(CERT_PATH), lookup(KEY_PATH)) {
            (None, None) => Ok(None),
            (Some(_), None) => alone(CERT_PATH, KEY_PATH),
            (None, Some(_)) => alone(KEY_PATH, CERT_PATH),
            (Some(cert), Some(key)) => Ok(Some(Self {
                cert: cert.into(),
                key: key.into(),
            })),
        }
    }

    /// Reads both files and checks that each holds what it should.
    fn identity(&self) -> Result<reqwest::Identity, GatewayError> {
        let cert = std::fs::read(&self.cert)
            .map_err(|e| GatewayError(unreadable(CERT_PATH, &self.cert, &e).0))?;
        let certs = CertificateDer::pem_slice_iter(&cert)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| not_pem(CERT_PATH, &self.cert, "certificate", &e))?;
        if certs.is_empty() {
            let none = PemError::NoItemsFound;
            return Err(not_pem(CERT_PATH, &self.cert, "certificate", &none));
        }
        let mut key = Zeroizing::new(Vec::new());
        open_private(KEY_PATH, &self.key)
            .map_err(|e| GatewayError(e.0))?
            .read_to_end(&mut key)
            .map_err(|e| GatewayError(unreadable(KEY_PATH, &self.key, &e).0))?;
        PrivateKeyDer::from_pem_slice(&key)
            .map_err(|e| not_pem(KEY_PATH, &self.key, "unencrypted private key", &e))?;
        let both = Zeroizing::new([&cert[..], b"\n", &key[..]].concat());
        debug!(
            cert = %self.cert.display(),
            key = %self.key.display(),
            certificates = certs.len(),
            "read the client certificate"
        );
        reqwest::Identity::from_pem(&both).map_err(|e| self.unusable(&e))
    }

    /// Why the files, each sound on its own, cannot be used together.
    fn unusable(&self, error: &reqwest::Error) -> GatewayError {
        let (cert, key) = (self.cert.display(), self.key.display());
        match tls_error(error) {
            Some(rustls::Error::InconsistentKeys(_)) => GatewayError(format!(
                "{CERT_PATH} {cert} and {KEY_PATH} {key} do not belong together: \
                 the key is not the certificate's"
            )),
            Some(cause) => GatewayError(format!(
                "{CERT_PATH} {cert} and {KEY_PATH} {key} cannot be used: {cause}"
            )),
            None => GatewayError(format!(
                "{CERT_PATH} {cert} and {KEY_PATH} {key} cannot be used: {error}"
            )),
        }
    }
}

/// The error for a file that does not hold the PEM `item` it should.
fn not_pem(variable: &str, path: &Path, item: &str, error: &PemError) -> GatewayError {
    let path = path.display();
    GatewayError(match error {
        PemError::NoItemsFound => format!("{variable} {path} holds no {item} in PEM form"),
        _ => format!("{variable} {path} is not valid PEM: {error}"),
    })
}

/// The transport to the server, presenting the certificate in `files` if any.
/// Over HTTPS it accepts TLS 1.3 only: no earlier version can negotiate the
/// post-quantum hybrid key exchange.
fn transport(files: Option<&ClientCertFiles>) -> Result<Arc<dyn HttpBackend>, GatewayError> {
    let mut builder = reqwest::Client::builder().tls_version_min(reqwest::tls::Version::TLS_1_3);
    if let Some(files) = files {
        builder = builder.identity(files.identity()?);
    }
    let http = builder.build().map_err(|e| not_started(files, &e))?;
    Ok(Arc::new(api::ReqwestBackend::new(http)))
}

/// Why the HTTP client could not be built: the certificate in `files` only
/// when the failure is a TLS one.
fn not_started(files: Option<&ClientCertFiles>, error: &reqwest::Error) -> GatewayError {
    match files {
        Some(files) if tls_error(error).is_some() => files.unusable(error),
        _ => GatewayError(format!("could not start the HTTP client: {error}")),
    }
}

/// An [`HttpBackend`] that presents the client certificate, if one is set,
/// and reads it again when the server refuses it.
#[derive(Debug)]
pub(super) struct CertifiedBackend {
    files: Option<ClientCertFiles>,
    current: RwLock<Arc<dyn HttpBackend>>,
}

impl CertifiedBackend {
    /// A transport presenting the certificate in `files`, if any.
    ///
    /// # Errors
    ///
    /// Returns a [`GatewayError`] naming the variable to fix when a file
    /// cannot be used, or when the TLS backend fails to initialise.
    pub(super) fn new(files: Option<ClientCertFiles>) -> Result<Self, GatewayError> {
        let current = RwLock::new(transport(files.as_ref())?);
        Ok(Self { files, current })
    }

    /// The transport holding the certificate read last.
    fn current(&self) -> Arc<dyn HttpBackend> {
        let current = self.current.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&current)
    }

    /// Reads the certificate again, for this request and those after it.
    fn reload(&self, files: &ClientCertFiles) -> Result<Arc<dyn HttpBackend>, GatewayError> {
        let renewed = transport(Some(files))?;
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        *current = Arc::clone(&renewed);
        Ok(renewed)
    }

    /// `error`, as a [`Refused`] when the server refused the handshake over
    /// the client's certificate.
    fn explained(&self, error: TransportError) -> TransportError {
        let Some(alert) = refusal(&error) else {
            return error;
        };
        warn!(
            ?alert,
            set = self.files.is_some(),
            "the server refused the handshake over the client certificate"
        );
        TransportError::connection(match self.files {
            Some(_) => Refused::Presented(alert),
            None => Refused::NoneSet,
        })
    }
}

impl HttpBackend for CertifiedBackend {
    fn execute(&self, request: http::Request<HttpBody>) -> ExecuteFuture<'_> {
        Box::pin(async move {
            let started = Instant::now();
            let (parts, body) = request.into_parts();
            let again = body
                .try_clone()
                .map(|body| http::Request::from_parts(parts.clone(), body));
            let request = http::Request::from_parts(parts, body);
            let error = match self.current().execute(request).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            debug!(?error, "the request failed before its answer");
            let alert = refusal(&error);
            if alert.is_none() && !connection_lost(&error) {
                return Err(error);
            }
            let transport = match (&self.files, alert) {
                (None, Some(_)) => return Err(self.explained(error)),
                (None, None) => self.current(),
                (Some(files), alert) => {
                    info!(
                        ?alert,
                        "the server refused the client certificate, or closed the connection; \
                         reading the certificate again"
                    );
                    match (self.reload(files), alert) {
                        (Ok(renewed), _) => renewed,
                        (Err(problem), Some(alert)) => {
                            warn!(%problem, "could not read the client certificate again");
                            let refused = Refused::Unreadable { alert, problem };
                            return Err(TransportError::connection(refused));
                        }
                        (Err(problem), None) => {
                            debug!(%problem, "keeping the client certificate read before");
                            self.current()
                        }
                    }
                }
            };
            // The server may have acted on a request whose connection was lost.
            let Some(again) = again.filter(|request| alert.is_some() || request.method().is_safe())
            else {
                debug!(?alert, "not repeating the request");
                return Err(self.explained(error));
            };
            transport
                .execute(within(again, started.elapsed())?)
                .await
                .map_err(|error| self.explained(error))
        })
    }
}

/// `request` with `spent` taken off its total timeout, if it has one, so a
/// repeat ends when the first attempt would have. `reqwest` starts the clock
/// anew for each request it sends, and keeps the timeout in an extension only
/// its own request type can read.
fn within(
    mut request: http::Request<HttpBody>,
    spent: Duration,
) -> Result<http::Request<HttpBody>, TransportError> {
    let mut carrier = http::Request::new(reqwest::Body::default());
    *carrier.uri_mut() = request.uri().clone();
    *carrier.extensions_mut() = std::mem::take(request.extensions_mut());
    let mut timed = reqwest::Request::try_from(carrier).map_err(TransportError::from_reqwest)?;
    if let Some(timeout) = timed.timeout_mut() {
        *timeout = timeout.saturating_sub(spent);
        debug!(?timeout, "repeating the request in the time left");
    }
    let mut carrier =
        http::Request::<reqwest::Body>::try_from(timed).map_err(TransportError::from_reqwest)?;
    *request.extensions_mut() = std::mem::take(carrier.extensions_mut());
    Ok(request)
}

/// A handshake the server refused over the client's certificate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum Refused {
    /// The server wants a certificate and none is configured.
    #[error(
        "the server asks for a client certificate and none is set: \
         set {CERT_PATH} and {KEY_PATH}"
    )]
    NoneSet,
    /// The server refused the certificate, as the files hold it now.
    #[error(
        "the server refused the client certificate in {CERT_PATH} ({0:?}): \
         renew or replace it and {KEY_PATH}, then try again"
    )]
    Presented(AlertDescription),
    /// The server refused the certificate, and the files no longer hold one.
    #[error(
        "the server refused the client certificate ({alert:?}), and reading it again failed: {problem}"
    )]
    Unreadable {
        /// The server's reason.
        alert: AlertDescription,
        /// Why the files cannot be used.
        problem: GatewayError,
    },
}

/// A call to `what` that failed because the server refused the handshake
/// over the client's certificate; `None` for any other failure.
pub(super) fn refused<E>(what: &str, error: &api::Error<E>) -> Option<GatewayError> {
    let api::Error::Transport(transport) = error else {
        return None;
    };
    let refused = transport.source()?.downcast_ref::<Refused>()?;
    Some(GatewayError(format!("{what}: {refused}")))
}

/// The alert a server refuses a client's certificate with, or the lack of
/// one, if that is why `error` happened. A general handshake failure is not
/// among them: it also means that no cipher or key exchange is shared.
fn refusal(error: &TransportError) -> Option<AlertDescription> {
    let Some(rustls::Error::AlertReceived(alert)) = tls_error(error) else {
        return None;
    };
    matches!(
        alert,
        AlertDescription::CertificateRequired
            | AlertDescription::BadCertificate
            | AlertDescription::UnsupportedCertificate
            | AlertDescription::CertificateRevoked
            | AlertDescription::CertificateExpired
            | AlertDescription::CertificateUnknown
            | AlertDescription::UnknownCA
            | AlertDescription::AccessDenied
    )
    .then_some(*alert)
}

/// Whether the server closed the connection without answering the request.
/// In TLS 1.3 a server judges the certificate after the client has finished
/// connecting, so one that refuses it and hangs up can end the connection
/// before `reqwest` reads its alert, which is then lost.
fn connection_lost(error: &TransportError) -> bool {
    cause::<reqwest::Error>(error)
        .is_some_and(|e| e.is_request() && !e.is_connect() && !e.is_timeout())
}

/// The TLS error under `error`, if there is one.
fn tls_error<'a>(error: &'a (dyn StdError + 'static)) -> Option<&'a rustls::Error> {
    cause(error)
}

/// The first `T` under `error`, if there is one. An [`std::io::Error`]
/// leaves the error it wraps out of its source chain, so it is opened.
fn cause<'a, T: StdError + 'static>(error: &'a (dyn StdError + 'static)) -> Option<&'a T> {
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(found) = error.downcast_ref() {
            return Some(found);
        }
        next = match error
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
        {
            Some(inner) => Some(inner),
            None => error.source(),
        };
    }
    None
}

#[cfg(test)]
#[path = "tls_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tls_repeat_tests.rs"]
mod repeat_tests;
