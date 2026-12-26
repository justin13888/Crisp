//! An in-memory OpenID Connect provider behind the server's `Transport`:
//! discovery, keys, and a token endpoint that checks what a real one checks
//! (client secret, redirect URL, PKCE, single use), plus hooks to break each
//! answer, rotate the keys, or take the provider down. In its strict mode it
//! enforces FAPI 2.0 instead of taking a client secret.

pub mod strict;

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use crisp_server::oidc::{LOGOUT_EVENT, Transport, TransportError};
use ed25519_dalek::Signer as _;
use ml_dsa::{B32, Keypair as _, MlDsa65};
use openidconnect::url::Url;
use openidconnect::{HttpRequest, HttpResponse, http};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::common::now;
use strict::{Form, Strict};

pub const ISSUER: &str = "https://id.example";
pub const CLIENT_ID: &str = "crisp";
pub const CLIENT_SECRET: &str = "a secret/with+signs";
pub const REDIRECT_URL: &str = "https://crisp.example/api/v1/auth/oidc/callback";

/// A signing key, made from a seed byte.
#[derive(Debug, Clone, Copy)]
pub enum Key {
    /// Ed25519, as Zitadel signs by default.
    Ed25519(u8),
    /// ML-DSA-65 (RFC 9964).
    MlDsa(u8),
}

/// Signs with ML-DSA-65 on a thread of its own: unoptimized, it needs more
/// stack than a test thread has left.
fn ml_dsa<T: Send + 'static>(
    seed: u8,
    work: impl FnOnce(ml_dsa::SigningKey<MlDsa65>) -> T + Send + 'static,
) -> T {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || work(ml_dsa::SigningKey::from_seed(&B32::from([seed; 32]))))
        .expect("spawn")
        .join()
        .expect("ml-dsa")
}

impl Key {
    /// The `alg` its tokens carry.
    fn alg(self) -> &'static str {
        match self {
            Self::Ed25519(_) => "EdDSA",
            Self::MlDsa(_) => "ML-DSA-65",
        }
    }

    /// Its key id.
    pub fn kid(self) -> String {
        format!("{self:?}")
    }

    /// Its public JWK.
    pub fn jwk(self) -> Value {
        match self {
            Self::Ed25519(seed) => {
                let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]).verifying_key();
                json!({
                    "kty": "OKP", "crv": "Ed25519", "use": "sig", "alg": "EdDSA",
                    "kid": self.kid(), "x": URL_SAFE_NO_PAD.encode(key.as_bytes()),
                })
            }
            Self::MlDsa(seed) => {
                let public = ml_dsa(seed, |key| key.verifying_key().encode().as_slice().to_vec());
                json!({
                    "kty": "AKP", "alg": "ML-DSA-65", "use": "sig",
                    "kid": self.kid(), "pub": URL_SAFE_NO_PAD.encode(public),
                })
            }
        }
    }

    /// Signs `message`.
    fn sign(self, message: &str) -> Vec<u8> {
        match self {
            Self::Ed25519(seed) => ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
                .sign(message.as_bytes())
                .to_bytes()
                .to_vec(),
            Self::MlDsa(seed) => {
                let message = message.as_bytes().to_vec();
                ml_dsa(seed, move |key| {
                    key.sign(&message).encode().as_slice().to_vec()
                })
            }
        }
    }

    /// The JWT of `header`, completed with this key's `alg` and `kid` where
    /// it has none, and `claims`.
    pub fn jwt(self, mut header: Value, claims: &Value) -> String {
        for (name, value) in [("alg", self.alg().to_owned()), ("kid", self.kid())] {
            if header.get(name).is_none() {
                header[name] = json!(value);
            }
        }
        let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let message = format!("{}.{}", part(&header), part(claims));
        let signature = URL_SAFE_NO_PAD.encode(self.sign(&message));
        format!("{message}.{signature}")
    }
}

/// What a code is good for.
struct Grant {
    challenge: String,
    header: Value,
    claims: Value,
    key: Key,
}

/// The provider's mutable state.
struct State {
    keys: Vec<Key>,
    down: bool,
    secret_in_body: bool,
    /// The strict mode's state, when it is on.
    strict: Option<Strict>,
    /// The last change to the discovery document.
    describe: fn(&mut Value),
    /// Whether discovery promises `iss` in every callback (RFC 9207).
    promises_iss: bool,
    grants: HashMap<String, Grant>,
    /// The path of every request received.
    requests: Vec<String>,
}

/// The provider.
pub struct MockProvider(Mutex<State>);

/// Changes an ID token's header and claims before it is signed.
pub type Tweak<'t> = &'t dyn Fn(&mut Value, &mut Value);

impl Default for MockProvider {
    fn default() -> Self {
        Self(Mutex::new(State {
            keys: vec![Key::Ed25519(1)],
            down: false,
            secret_in_body: false,
            strict: None,
            describe: |_| {},
            promises_iss: false,
            grants: HashMap::new(),
            requests: Vec::new(),
        }))
    }
}

impl MockProvider {
    /// Publishes and signs with `keys`; the first one signs.
    pub fn use_keys(&self, keys: &[Key]) {
        self.0.lock().unwrap().keys = keys.to_vec();
    }

    /// Stops, or resumes, answering.
    pub fn set_down(&self, down: bool) {
        self.0.lock().unwrap().down = down;
    }

    /// Accepts the client secret in the request body only.
    pub fn take_secret_in_body(&self) {
        self.0.lock().unwrap().secret_in_body = true;
    }

    /// Enforces FAPI 2.0 from now on, for the client that holds
    /// [`strict::CLIENT_KEY`].
    pub fn enforce_fapi(&self) {
        self.0.lock().unwrap().strict = Some(Strict::default());
    }

    /// Reads or changes the strict mode's state.
    pub fn strictly<T>(&self, work: impl FnOnce(&mut Strict) -> T) -> T {
        work(self.0.lock().unwrap().strict.as_mut().expect("strict"))
    }

    /// Changes the discovery document with `describe` before it is sent.
    pub fn describe(&self, describe: fn(&mut Value)) {
        self.0.lock().unwrap().describe = describe;
    }

    /// The parameters of the login `authorization_url` starts, or why a
    /// strict provider refuses it.
    pub fn parameters(&self, authorization_url: &str) -> Result<Form, String> {
        assert!(authorization_url.starts_with(&format!("{ISSUER}/authorize?")));
        let url = Url::parse(authorization_url).unwrap();
        match &self.0.lock().unwrap().strict {
            Some(strict) => strict.pushed(&url),
            None => Ok(url.query_pairs().into_owned().collect()),
        }
    }

    /// Promises, in discovery, to name the issuer in every callback. Callers
    /// add `iss` to the query [`Self::approve`] returns, or leave it out.
    pub fn promise_iss(&self) {
        self.0.lock().unwrap().promises_iss = true;
    }

    /// How many requests for `path` arrived.
    pub fn count(&self, path: &str) -> usize {
        let state = self.0.lock().unwrap();
        state.requests.iter().filter(|seen| *seen == path).count()
    }

    /// The key that signs.
    pub fn key(&self) -> Key {
        self.0.lock().unwrap().keys[0]
    }

    /// Logs `sub` in at `authorization_url`, checking it as the provider's
    /// page would, and returns the query the browser goes back with.
    pub fn approve(
        &self,
        authorization_url: &str,
        sub: &str,
        sid: Option<&str>,
        tweak: Tweak,
    ) -> Vec<(String, String)> {
        let query = self.parameters(authorization_url).unwrap();
        for (name, expected) in [
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URL),
            ("scope", "openid"),
            ("code_challenge_method", "S256"),
        ] {
            assert_eq!(query[name], expected, "{name}");
        }
        let mut claims = json!({
            "iss": ISSUER, "sub": sub, "aud": CLIENT_ID, "nonce": query["nonce"],
            "iat": now(), "exp": now() + 300,
        });
        if let Some(sid) = sid {
            claims["sid"] = json!(sid);
        }
        let mut header = json!({ "typ": "JWT" });
        tweak(&mut header, &mut claims);
        let code = format!("code-{}", crisp_server::util::random_token());
        let mut state = self.0.lock().unwrap();
        let grant = Grant {
            challenge: query["code_challenge"].clone(),
            header,
            claims,
            key: state.keys[0],
        };
        state.grants.insert(code.clone(), grant);
        let answer = [
            ("state", query["state"].as_str()),
            ("code", &code),
            // Providers add parameters of their own; they are ignored.
            ("session_state", "opaque"),
        ];
        answer.map(|(k, v)| (k.to_owned(), v.to_owned())).to_vec()
    }

    /// The claims of a complete logout token for `sub` and `sid`.
    pub fn logout_claims(sub: Option<&str>, sid: Option<&str>) -> Value {
        let mut claims = json!({
            "iss": ISSUER, "aud": CLIENT_ID, "iat": now(), "exp": now() + 120,
            "jti": crisp_server::util::random_token(), "events": { LOGOUT_EVENT: {} },
        });
        for (name, value) in [("sub", sub), ("sid", sid)] {
            if let Some(value) = value {
                claims[name] = json!(value);
            }
        }
        claims
    }

    /// Answers the token endpoint: a verified grant's tokens, or an error.
    fn token(state: &mut State, request: &HttpRequest) -> (u16, Value) {
        let form = strict::form(request);
        let encoded = |value: &str| -> String {
            openidconnect::url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
        };
        let basic = STANDARD.encode(format!("{}:{}", encoded(CLIENT_ID), encoded(CLIENT_SECRET)));
        let authorization = request.headers().get("authorization");
        let authorized = if let Some(strict) = &mut state.strict {
            let proven = strict
                .authenticate(request, &form)
                .and_then(|()| strict.check_proof(request));
            if let Err(refusal) = proven {
                return refusal;
            }
            true
        } else if state.secret_in_body {
            authorization.is_none()
                && form
                    .get("client_secret")
                    .is_some_and(|s| s == CLIENT_SECRET)
        } else {
            authorization.is_some_and(|value| value == &format!("Basic {basic}"))
        };
        if !authorized {
            return (401, json!({ "error": "invalid_client" }));
        }
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["redirect_uri"], REDIRECT_URL);
        // Removed whether or not the rest holds: a code is good once.
        let Some(grant) = state.grants.remove(&form["code"]) else {
            return (400, json!({ "error": "invalid_grant" }));
        };
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
        if challenge != grant.challenge {
            return (400, json!({ "error": "invalid_grant" }));
        }
        let token_type = if state.strict.is_some() {
            "DPoP"
        } else {
            "Bearer"
        };
        let tokens = json!({
            "access_token": "provider-access-token", "token_type": token_type, "expires_in": 300,
            "id_token": grant.key.jwt(grant.header, &grant.claims),
        });
        (200, tokens)
    }
}

#[async_trait]
impl Transport for MockProvider {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut state = self.0.lock().unwrap();
        let path = request.uri().path().to_owned();
        state.requests.push(path.clone());
        if state.down {
            return Err(TransportError::Failed("connection refused".to_owned()));
        }
        let method = if state.secret_in_body {
            "client_secret_post"
        } else {
            "client_secret_basic"
        };
        let (status, body) = match path.as_str() {
            "/.well-known/openid-configuration" => {
                let mut metadata = json!({
                    "issuer": ISSUER,
                    "authorization_endpoint": format!("{ISSUER}/authorize"),
                    "token_endpoint": format!("{ISSUER}/token"),
                    "jwks_uri": format!("{ISSUER}/keys"),
                    "response_types_supported": ["code", "id_token token"],
                    "subject_types_supported": ["public"],
                    "id_token_signing_alg_values_supported": ["RS256", "EdDSA", "ML-DSA-65", "X"],
                    "token_endpoint_auth_methods_supported": [method, "private_key_jwt"],
                    "backchannel_logout_supported": true,
                });
                // Left out, as by a provider that predates RFC 9207.
                if state.promises_iss {
                    metadata["authorization_response_iss_parameter_supported"] = json!(true);
                }
                if state.strict.is_some() {
                    Strict::describe(&mut metadata);
                }
                (state.describe)(&mut metadata);
                (200, metadata)
            }
            "/keys" => {
                let keys: Vec<Value> = state.keys.iter().map(|key| key.jwk()).collect();
                (200, json!({ "keys": keys }))
            }
            "/token" => Self::token(&mut state, &request),
            "/par" if state.strict.is_some() => state.strict.as_mut().unwrap().push(&request),
            other => panic!("unexpected provider request: {other}"),
        };
        let mut response = http::Response::builder()
            .status(status)
            .header("content-type", "application/json");
        if let Some(strict) = &state.strict {
            response = strict.answer(response);
        }
        Ok(response.body(body.to_string().into_bytes()).unwrap())
    }
}
