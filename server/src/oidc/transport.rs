//! The HTTP requests the server sends to the OpenID Connect provider, behind
//! a trait so tests answer them in memory.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use openidconnect::{AsyncHttpClient, HttpRequest, HttpResponse, http};

/// How long connecting to the provider may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a whole exchange may take, to the last body byte.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest response body read, in bytes.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// A request the provider did not usefully answer.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// No response: the connection, TLS, or a timeout failed.
    #[error("the provider did not answer: {0}")]
    Failed(String),
    /// A 5xx answer: the provider is up but broken.
    #[error("the provider answered {0}")]
    Unhealthy(u16),
    /// A response body past the size limit.
    #[error("the provider's response is larger than {MAX_BODY_BYTES} bytes")]
    TooLarge,
}

/// Sends one request to the provider.
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    /// Sends `request` and returns the whole response, redirects included as
    /// they are: following one could carry the client's credentials elsewhere.
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// The real [`Transport`], over TLS with the system's trust roots.
#[derive(Debug, Clone)]
pub struct HttpTransport(reqwest::Client);

impl HttpTransport {
    /// A transport with a connect timeout, a whole-request timeout, and
    /// redirects off.
    ///
    /// # Errors
    ///
    /// Returns an error if the TLS backend cannot start.
    pub fn new() -> Result<Self, reqwest::Error> {
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("crisp-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map(Self)
    }
}

/// Describes `error` with its causes; the message of a library's error often
/// names only the outermost one.
pub(super) fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// `error` as a request that got no response.
fn failed(error: &reqwest::Error) -> TransportError {
    TransportError::Failed(chain(error))
}

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let request = reqwest::Request::try_from(request).map_err(|e| failed(&e))?;
        let mut answer = self.0.execute(request).await.map_err(|e| failed(&e))?;
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|e| failed(&e))? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(TransportError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let mut response = http::Response::new(body);
        *response.status_mut() = answer.status();
        *response.headers_mut() = std::mem::take(answer.headers_mut());
        Ok(response)
    }
}

/// A [`Transport`] as the client `openidconnect` drives, logging every
/// exchange and turning a 5xx answer into an error.
pub(super) struct Http<'t>(pub &'t dyn Transport);

impl<'c> AsyncHttpClient<'c> for Http<'_> {
    type Error = TransportError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, TransportError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let (method, url) = (request.method().clone(), request.uri().to_string());
            let started = std::time::Instant::now();
            let outcome = self.0.send(request).await.and_then(|response| {
                if response.status().is_server_error() {
                    return Err(TransportError::Unhealthy(response.status().as_u16()));
                }
                Ok(response)
            });
            let elapsed_ms = started.elapsed().as_millis();
            match &outcome {
                Ok(response) => {
                    let status = response.status().as_u16();
                    tracing::debug!(%method, url, status, elapsed_ms, "oidc provider answered");
                }
                Err(error) => {
                    tracing::warn!(%method, url, %error, elapsed_ms, "oidc provider request failed");
                }
            }
            outcome
        })
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// Serves `answer` to one connection and returns the server's URL.
    async fn serve(answer: Vec<u8>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/x", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = [0; 4096];
            let _ = stream.read(&mut head).await;
            let _ = stream.write_all(&answer).await;
        });
        url
    }

    async fn get(url: &str) -> Result<HttpResponse, TransportError> {
        let request = http::Request::get(url).body(Vec::new()).unwrap();
        HttpTransport::new().unwrap().send(request).await
    }

    #[tokio::test]
    async fn a_response_is_returned_whole_and_a_redirect_is_not_followed() {
        let answer = b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\n\
                       Content-Length: 2\r\n\r\nhi";
        let response = get(&serve(answer.to_vec()).await).await.unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(response.headers()["location"], "http://127.0.0.1:1/");
        assert_eq!(response.body(), b"hi");
    }

    #[test]
    fn an_error_is_described_with_its_causes() {
        #[derive(Debug, thiserror::Error)]
        #[error("outer")]
        struct Outer(#[source] TransportError);
        let error = Outer(TransportError::Unhealthy(502));
        assert_eq!(chain(&error), "outer: the provider answered 502");
    }

    #[tokio::test]
    async fn an_oversized_body_is_refused() {
        let mut answer = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        answer.resize(answer.len() + MAX_BODY_BYTES + 1, b'x');
        assert!(matches!(
            get(&serve(answer).await).await,
            Err(TransportError::TooLarge)
        ));
    }

    #[tokio::test]
    async fn an_unreachable_provider_is_a_failure_and_a_5xx_is_unhealthy() {
        let error = get("http://127.0.0.1:1/").await.unwrap_err();
        assert!(matches!(error, TransportError::Failed(_)), "{error}");

        let url = serve(b"HTTP/1.1 502 Bad\r\nContent-Length: 0\r\n\r\n".to_vec()).await;
        let transport = HttpTransport::new().unwrap();
        let request = http::Request::get(url).body(Vec::new()).unwrap();
        let error = Http(&transport).call(request).await.unwrap_err();
        assert!(matches!(error, TransportError::Unhealthy(502)), "{error}");
    }
}
