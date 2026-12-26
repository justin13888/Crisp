//! A server signed in to through [`MockProvider`], and the web app's side of
//! the sign-in.

#![allow(dead_code)] // Each test binary uses a different subset.

pub mod device;
pub mod provider;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crisp_core::sign::SecretKeySet;
use crisp_server::config::{ClientAuth, Config, OidcOptions};
use crisp_server::oidc::ClientKey;
use crisp_server::state::App;
use crisp_server::storage::Storage;
use kynos::http::StatusCode;
use kynos::test::{Coverage, TestClient, TestResponse};
use openidconnect::{ClientId, ClientSecret, IssuerUrl, RedirectUrl};
use serde_json::{Value, json};

use crate::common::{Harness, MockStorage, platform, signed_profile, test_config};
use provider::strict::CLIENT_KEY;
use provider::{CLIENT_ID, CLIENT_SECRET, ISSUER, MockProvider, REDIRECT_URL, Tweak};

/// The web app page a sign-in returns to.
pub const RETURN_TO: &str = "https://crisp.example/settings";

/// [`test_config`] with the mock provider configured.
pub fn oidc_config() -> Config {
    let mut config = test_config();
    config.oidc = Some(OidcOptions {
        issuer: IssuerUrl::new(ISSUER.to_owned()).unwrap(),
        client_id: ClientId::new(CLIENT_ID.to_owned()),
        client_auth: ClientAuth::Secret(ClientSecret::new(CLIENT_SECRET.to_owned())),
        redirect_url: RedirectUrl::new(REDIRECT_URL.to_owned()).unwrap(),
        session_ttl_secs: 86_400,
        device_session_ttl_secs: 3_600,
        device_approval_ttl_secs: 2_592_000,
    });
    config
}

/// [`oidc_config`] with the client key a strict provider knows.
pub fn client_key_config() -> Config {
    let mut config = oidc_config();
    let key = ClientKey::parse(CLIENT_KEY).expect("a client key");
    config.oidc.as_mut().expect("a provider").client_auth = ClientAuth::Key(key);
    config
}

/// The router over `storage` and `provider`.
pub fn client(
    config: Config,
    storage: Arc<dyn Storage>,
    provider: Arc<MockProvider>,
) -> TestClient<App> {
    let router = crisp_server::router(&config.http);
    let app = App::new(storage, Arc::new(platform()), Arc::new(config)).with_oidc(provider);
    TestClient::new(router.build(app).expect("router builds"))
}

/// A fixed identity.
pub fn key(seed: u8) -> SecretKeySet {
    SecretKeySet::from_seed(&[seed; 32])
}

/// An ID token as the provider makes it.
pub fn unchanged(_: &mut Value, _: &mut Value) {}

/// A server, its storage, and its provider.
pub struct World {
    pub harness: Harness,
    pub provider: Arc<MockProvider>,
    /// What the browser keeps: the verifier of each login, by its state and
    /// then by its one-time code.
    pub browser: Arc<Mutex<HashMap<String, String>>>,
}

impl World {
    /// A server with the provider configured.
    pub fn new() -> Self {
        Self::with_config(oidc_config())
    }

    /// A server with a client key, and a provider that enforces FAPI 2.0.
    pub fn strict() -> Self {
        let world = Self::with_config(client_key_config());
        world.provider.enforce_fapi();
        world
    }

    /// A server with `config`.
    pub fn with_config(config: Config) -> Self {
        let storage = Arc::new(MockStorage::default());
        let provider = Arc::new(MockProvider::default());
        let client = client(config, Arc::clone(&storage) as _, Arc::clone(&provider));
        Self {
            harness: Harness { client, storage },
            provider,
            browser: Arc::default(),
        }
    }

    /// The same, recording every exchange into `coverage`.
    pub fn covered(config: Config, coverage: &Coverage) -> Self {
        let mut world = Self::with_config(config);
        world.harness.client = world.harness.client.with_coverage(coverage);
        world
    }

    /// Posts `body` to `path` under the API prefix.
    pub async fn post(&self, path: &str, body: &Value) -> TestResponse {
        let path = format!("/api/v1{path}");
        self.harness.client.post(&path).json(body).send().await
    }

    /// Starts a sign-in; the provider page to open.
    pub async fn start(&self) -> String {
        let body = json!({ "return_to": RETURN_TO });
        let response = self.post("/auth/oidc/start", &body).await;
        response.assert_status(StatusCode::OK);
        let body: Value = response.json();
        let url = body["authorization_url"].as_str().unwrap().to_owned();
        let verifier = body["verifier"].as_str().unwrap().to_owned();
        let state = self.provider.parameters(&url).unwrap()["state"].clone();
        self.browser.lock().unwrap().insert(state, verifier);
        url
    }

    /// The verifier of the login `code` came from.
    pub fn verifier(&self, code: &str) -> String {
        let browser = self.browser.lock().unwrap();
        browser.get(code).cloned().unwrap_or_default()
    }

    /// Follows the provider's redirect back to the server.
    pub async fn callback(&self, query: &[(String, String)]) -> TestResponse {
        let callback = self.harness.client.get("/api/v1/auth/oidc/callback");
        callback.query_string(&query).send().await
    }

    /// Follows the callback's redirect: the fragment the web app reads.
    pub async fn finish(&self, query: &[(String, String)]) -> String {
        let response = self.callback(query).await;
        response.assert_status(StatusCode::SEE_OTHER);
        let location = response.header("location").expect("a location");
        let fragment = location.strip_prefix(&format!("{RETURN_TO}#"));
        let fragment = fragment.expect("the page and a fragment").to_owned();
        if let Some(code) = fragment.strip_prefix("oidc_code=") {
            let verifier = self.verifier(&query[0].1);
            let mut browser = self.browser.lock().unwrap();
            browser.insert(code.to_owned(), verifier);
        }
        fragment
    }

    /// A whole login at the provider by `sub`, its ID token changed by
    /// `tweak`; the fragment the web app reads.
    pub async fn log_in_with(&self, sub: &str, sid: Option<&str>, tweak: Tweak<'_>) -> String {
        let url = self.start().await;
        let query = self.provider.approve(&url, sub, sid, tweak);
        self.finish(&query).await
    }

    /// A whole login at the provider by `sub`; the one-time code.
    pub async fn code(&self, sub: &str, sid: Option<&str>) -> String {
        let fragment = self.log_in_with(sub, sid, &unchanged).await;
        let code = fragment.strip_prefix("oidc_code=");
        code.unwrap_or_else(|| panic!("no code: {fragment}"))
            .to_owned()
    }

    /// Registers `username` with `code`.
    pub async fn register(&self, key: &SecretKeySet, username: &str, code: &str) -> TestResponse {
        let body = json!({
            "profile": signed_profile(key, username, "Tester"), "code": code,
            "verifier": self.verifier(code),
        });
        self.post("/auth/oidc/register", &body).await
    }

    /// The body that answers a fresh challenge for `username` with `code`.
    pub async fn login_body(&self, key: &SecretKeySet, username: &str, code: &str) -> Value {
        let (nonce, audience) = self.harness.challenge(username).await;
        let message =
            crisp_core::sign::login_message(&audience, &hex::decode(&nonce).unwrap()).unwrap();
        let signature = hex::encode(key.sign(&message).unwrap());
        json!({
            "nonce": nonce, "signature": signature, "code": code,
            "verifier": self.verifier(code),
        })
    }

    /// Signs in as `username` with `code`.
    pub async fn login(&self, key: &SecretKeySet, username: &str, code: &str) -> TestResponse {
        let body = self.login_body(key, username, code).await;
        self.post("/auth/oidc/login", &body).await
    }

    /// Registers `username` as `sub` and signs in; the session token.
    pub async fn sign_up(
        &self,
        key: &SecretKeySet,
        username: &str,
        sub: &str,
        sid: Option<&str>,
    ) -> String {
        let code = self.code(sub, sid).await;
        let registered = self.register(key, username, &code).await;
        registered.assert_status(StatusCode::OK);
        self.token(key, username, &code).await
    }

    /// Signs in as `username` with `code`; the session token.
    pub async fn token(&self, key: &SecretKeySet, username: &str, code: &str) -> String {
        let response = self.login(key, username, code).await;
        response.assert_status(StatusCode::OK);
        let body: Value = response.json();
        body["token"].as_str().unwrap().to_owned()
    }

    /// Delivers `token` to the back-channel logout endpoint.
    pub async fn deliver(&self, token: &str) -> TestResponse {
        let logout = (self.harness.client).post("/api/v1/auth/oidc/backchannel-logout");
        logout.form(&[("logout_token", token)]).send().await
    }

    /// Logs `sub` or `sid` out at the provider, asserting success.
    pub async fn log_out(&self, sub: Option<&str>, sid: Option<&str>) {
        let claims = MockProvider::logout_claims(sub, sid);
        let token = self.provider.key().jwt(json!({}), &claims);
        self.deliver(&token).await.assert_status(StatusCode::OK);
    }

    /// Whether `token` still authenticates.
    pub async fn is_live(&self, token: &str) -> bool {
        let sessions = self.harness.client.get("/api/v1/auth/sessions");
        sessions.bearer(token).send().await.status() == StatusCode::OK
    }
}
