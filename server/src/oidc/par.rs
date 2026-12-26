//! Pushed authorization requests (PAR, RFC 9126): the login's parameters go
//! to the provider from this server, authenticated, and the browser carries
//! only a reference to them.

use openidconnect::http::header::{ACCEPT, CONTENT_TYPE};
use openidconnect::http::{Method, Request};
use openidconnect::url::{Url, form_urlencoded};
use openidconnect::{AsyncHttpClient as _, HttpRequest};
use serde::Deserialize;

use super::ProviderError;
use super::client_key::{ASSERTION_TYPE, ClientKey};
use super::transport::Http;

/// The provider's answer to a pushed request (§2.2).
#[derive(Deserialize)]
struct Pushed {
    /// The reference that stands for the pushed parameters.
    request_uri: String,
}

/// The provider's refusal of one (§2.3).
#[derive(Default, Deserialize)]
#[serde(default)]
struct Refusal {
    /// The OAuth error code.
    error: String,
    /// What it says about it.
    error_description: String,
}

/// Who pushes a request, and where to.
pub(super) struct Pusher<'p> {
    /// How the request reaches the provider.
    pub http: Http<'p>,
    /// The provider's pushed authorization request endpoint.
    pub endpoint: &'p str,
    /// The provider, as the assertion's audience.
    pub issuer: &'p str,
    /// This server's client id.
    pub client_id: &'p str,
    /// This server's key.
    pub key: &'p ClientKey,
}

impl Pusher<'_> {
    /// Pushes the parameters `login` adds to `page`, the provider's
    /// authorization endpoint, and returns the URL that stands for `login`:
    /// `page` with `client_id` and `request_uri` alone.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Unavailable`] if the provider does not answer
    /// or answers with something else than a reference, and
    /// [`ProviderError::Refused`] if it refuses the request.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn push(&self, page: &Url, login: &Url) -> Result<Url, ProviderError> {
        let unavailable = |why: String| {
            ProviderError::Unavailable(format!("pushing the authorization request: {why}"))
        };
        let request = self
            .request(page, login)
            .map_err(|error| unavailable(error.to_string()))?;
        let answer = self.http.call(request).await;
        let answer = answer.map_err(|error| unavailable(error.to_string()))?;
        if !answer.status().is_success() {
            let refusal: Refusal = serde_json::from_slice(answer.body()).unwrap_or_default();
            return Err(ProviderError::Refused(format!(
                "it refused the pushed authorization request with {}: {:?} {:?}",
                answer.status().as_u16(),
                refusal.error,
                refusal.error_description,
            )));
        }
        let pushed: Pushed = serde_json::from_slice(answer.body())
            .map_err(|error| unavailable(format!("unreadable answer: {error}")))?;
        tracing::debug!("the provider took the pushed authorization request");
        let mut url = page.clone();
        url.query_pairs_mut()
            .append_pair("client_id", self.client_id)
            .append_pair("request_uri", &pushed.request_uri);
        Ok(url)
    }

    /// The request that pushes `login`'s own parameters.
    fn request(&self, page: &Url, login: &Url) -> Result<HttpRequest, openidconnect::http::Error> {
        let assertion = self.key.assertion(self.client_id, self.issuer);
        let form = form_urlencoded::Serializer::new(String::new())
            // `login` is `page` and more; what `page` has is not a parameter.
            .extend_pairs(login.query_pairs().skip(page.query_pairs().count()))
            .append_pair("client_assertion_type", ASSERTION_TYPE)
            .append_pair("client_assertion", &assertion)
            .finish();
        Request::builder()
            .method(Method::POST)
            .uri(self.endpoint)
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form.into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use openidconnect::HttpResponse;
    use openidconnect::http::Response;

    use super::super::transport::{Transport, TransportError};
    use super::*;

    /// Answers every request with the same status and body, and keeps it.
    struct Fixed(u16, &'static str, Mutex<Vec<HttpRequest>>);

    #[async_trait]
    impl Transport for Fixed {
        async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.2.lock().unwrap().push(request);
            let response = Response::builder().status(self.0);
            Ok(response.body(self.1.as_bytes().to_vec()).unwrap())
        }
    }

    /// Pushes a login through `transport`, from a page with its own query.
    async fn push(transport: &Fixed) -> Result<Url, ProviderError> {
        let key = "MC4CAQAwBQYDK2VwBCIEIJ1hsZ3v/VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9g";
        let pusher = Pusher {
            http: Http(transport),
            endpoint: "https://id.example/par",
            issuer: "https://id.example",
            client_id: "crisp",
            key: &ClientKey::parse(key).unwrap(),
        };
        let page = Url::parse("https://id.example/authorize?tenant=a").unwrap();
        let login = "https://id.example/authorize?tenant=a&client_id=crisp&state=s";
        pusher.push(&page, &Url::parse(login).unwrap()).await
    }

    #[tokio::test]
    async fn the_login_is_pushed_and_the_page_keeps_its_own_query() {
        let transport = Fixed(201, r#"{"request_uri":"urn:x:1"}"#, Mutex::default());
        let url = push(&transport).await.unwrap();
        assert_eq!(
            url.as_str(),
            "https://id.example/authorize?tenant=a&client_id=crisp&request_uri=urn%3Ax%3A1"
        );
        let sent = transport.2.into_inner().unwrap();
        let [request] = &sent[..] else {
            panic!("{} requests", sent.len());
        };
        assert_eq!(request.method(), Method::POST);
        assert_eq!(request.uri(), "https://id.example/par");
        let names: Vec<_> = form_urlencoded::parse(request.body())
            .map(|(name, _)| name.into_owned())
            .collect();
        let expected = [
            "client_id",
            "state",
            "client_assertion_type",
            "client_assertion",
        ];
        assert_eq!(names, expected);
    }

    #[tokio::test]
    async fn a_refusal_says_why_and_a_useless_answer_is_no_refusal() {
        let refusal = r#"{"error":"invalid_client","error_description":"unknown key"}"#;
        let error = push(&Fixed(401, refusal, Mutex::default())).await;
        let Err(ProviderError::Refused(why)) = error else {
            panic!("{error:?}");
        };
        for part in ["401", "invalid_client", "unknown key"] {
            assert!(why.contains(part), "{why}");
        }
        let error = push(&Fixed(400, "<html>", Mutex::default())).await;
        assert!(matches!(error, Err(ProviderError::Refused(_))), "{error:?}");
        for (status, body) in [(200, "{}"), (201, "<html>"), (503, "")] {
            let error = push(&Fixed(status, body, Mutex::default())).await;
            let unavailable = matches!(error, Err(ProviderError::Unavailable(_)));
            assert!(unavailable, "{status}: {error:?}");
        }
    }
}
