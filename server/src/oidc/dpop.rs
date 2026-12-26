//! Tokens bound to a key (DPoP, RFC 9449): the proof every request to the
//! token endpoint carries when this server signs in with a client key.
//!
//! The key is made for one code exchange and dropped after it, because Crisp
//! drops the tokens it binds too.

use std::sync::{Mutex, PoisonError};

use ed25519_dalek::SigningKey;
use openidconnect::http::HeaderValue;
use openidconnect::{AsyncHttpClient, HttpRequest, HttpResponse};
use rand::Rng as _;
use serde_json::json;

use super::client_key::{ALGORITHM, public_jwk, sign};
use super::transport::{Http, TransportError};
use crate::util::{now_epoch, random_token};

/// The error a server answers with to have its nonce in the proof (§8).
pub(super) const USE_NONCE: &str = "use_dpop_nonce";
/// The header a proof is sent in.
const PROOF_HEADER: &str = "dpop";
/// The header a server gives its nonce in.
const NONCE_HEADER: &str = "dpop-nonce";

/// [`Http`] with a proof on every request, signed by a throwaway key.
pub(super) struct DpopHttp<'t> {
    /// What sends the requests.
    http: Http<'t>,
    /// The throwaway key.
    key: SigningKey,
    /// The latest nonce the provider gave, which the next proof carries.
    nonce: Mutex<Option<String>>,
}

impl<'t> DpopHttp<'t> {
    /// Requests through `http`, proven with a new key.
    pub fn new(http: Http<'t>) -> Self {
        let mut seed = [0; 32];
        rand::rng().fill_bytes(&mut seed);
        Self {
            http,
            key: SigningKey::from_bytes(&seed),
            nonce: Mutex::default(),
        }
    }

    /// Whether the provider has given a nonce.
    pub fn has_nonce(&self) -> bool {
        self.nonce().is_some()
    }

    /// The latest nonce.
    fn nonce(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.nonce.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The proof for `request` (§4.2).
    fn proof(&self, request: &HttpRequest) -> String {
        let uri = request.uri().to_string();
        // The URI without its query; a request has no fragment.
        let target = uri.split('?').next().unwrap_or_default();
        let header = json!({
            "typ": "dpop+jwt", "alg": ALGORITHM, "jwk": public_jwk(&self.key),
        });
        let mut claims = json!({
            "jti": random_token(), "htm": request.method().as_str(), "htu": target,
            "iat": now_epoch(),
        });
        if let Some(nonce) = self.nonce().as_deref() {
            claims["nonce"] = json!(nonce);
        }
        sign(&self.key, &header, &claims)
    }
}

impl<'c> AsyncHttpClient<'c> for DpopHttp<'_> {
    type Error = TransportError;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<HttpResponse, TransportError>> + Send + 'c>>;

    fn call(&'c self, mut request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let proof = HeaderValue::try_from(self.proof(&request))
                .map_err(|error| TransportError::Failed(error.to_string()))?;
            request.headers_mut().insert(PROOF_HEADER, proof);
            let response = self.http.call(request).await?;
            let nonce = response.headers().get(NONCE_HEADER);
            if let Some(nonce) = nonce.and_then(|value| value.to_str().ok()) {
                *self.nonce() = Some(nonce.to_owned());
            }
            Ok(response)
        })
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use openidconnect::http::Request;
    use serde_json::Value;

    use super::super::transport::HttpTransport;
    use super::*;

    #[test]
    fn a_proof_names_the_token_endpoint_without_its_query() {
        let transport = HttpTransport::new().unwrap();
        let http = DpopHttp::new(Http(&transport));
        let request = Request::post("https://id.example/token?tenant=a&v=2")
            .body(Vec::new())
            .unwrap();
        let proof = http.proof(&request);
        let claims = URL_SAFE_NO_PAD
            .decode(proof.split('.').nth(1).unwrap())
            .unwrap();
        let claims: Value = serde_json::from_slice(&claims).unwrap();
        assert_eq!(claims["htu"], "https://id.example/token");
        assert_eq!(claims["htm"], "POST");
    }
}
