//! What a provider that enforces FAPI 2.0 checks on top of the ordinary: the
//! client's signed assertion, that a login was pushed, and the DPoP proof.
//! Everything else is refused, a client secret first of all.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use openidconnect::url::{Url, form_urlencoded};
use openidconnect::{HttpRequest, http};
use serde_json::{Value, json};

use super::{CLIENT_ID, ISSUER, Key};
use crate::common::now;

/// The key this server is registered with, as its settings hold it: PKCS#8
/// DER in base64.
pub const CLIENT_KEY: &str = "MC4CAQAwBQYDK2VwBCIEICoqKioqKioqKioqKioqKioqKioqKioqKioqKioqKioq";
/// The same key, to sign with in a test.
pub const CLIENT: Key = Key::Ed25519(0x2a);
/// The type of the only client assertion accepted.
pub const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// A form's fields.
pub type Form = HashMap<String, String>;
/// An error answer: its status and body.
pub type Refusal = (u16, Value);

/// How the provider asks for its nonce in a DPoP proof.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Nonces {
    /// It does not.
    #[default]
    Off,
    /// It gives one and takes it.
    On,
    /// It gives one and takes none.
    Rejected,
    /// It wants one and gives none.
    Withheld,
    /// It gives one and does not want it back.
    Offered,
}

/// The strict provider's state.
#[derive(Default)]
pub struct Strict {
    /// Pushed requests, by the reference each was given.
    pushed: HashMap<String, Form>,
    /// Every `jti` seen, in assertions and proofs alike.
    seen: HashSet<String>,
    /// How it uses nonces.
    pub nonces: Nonces,
    /// The public key of every proof accepted.
    pub proof_keys: Vec<Value>,
    /// Refuses every pushed request, as before the key is registered.
    pub unregistered: bool,
}

/// The nonce a proof must carry.
const NONCE: &str = "a-nonce";

/// The fields of `request`'s body.
pub fn form(request: &HttpRequest) -> Form {
    form_urlencoded::parse(request.body())
        .into_owned()
        .collect()
}

/// An OAuth error answer that says why.
fn refuse(status: u16, error: &str, why: &str) -> Refusal {
    (status, json!({ "error": error, "error_description": why }))
}

/// Verifies `jwt` with the key `find` picks from its header; its header and
/// claims.
fn verify(jwt: &str, find: impl Fn(&Value) -> Option<[u8; 32]>) -> Option<(Value, Value)> {
    let (message, signature) = jwt.rsplit_once('.')?;
    let (header, claims) = message.split_once('.')?;
    let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
    let header: Value = serde_json::from_slice(&decode(header)?).ok()?;
    let claims: Value = serde_json::from_slice(&decode(claims)?).ok()?;
    let key = VerifyingKey::from_bytes(&find(&header)?).ok()?;
    let signature = Signature::from_slice(&decode(signature)?).ok()?;
    key.verify_strict(message.as_bytes(), &signature).ok()?;
    (header["alg"] == "EdDSA").then_some((header, claims))
}

/// The raw public key of an Ed25519 JWK.
fn public_key(jwk: &Value) -> Option<[u8; 32]> {
    let x = jwk["x"].as_str().filter(|_| jwk["crv"] == "Ed25519")?;
    URL_SAFE_NO_PAD.decode(x).ok()?.try_into().ok()
}

impl Strict {
    /// Adds to `metadata` what a strict provider says of itself.
    pub fn describe(metadata: &mut Value) {
        let field = "token_endpoint_auth_signing_alg_values_supported";
        metadata["token_endpoint_auth_methods_supported"] = json!(["private_key_jwt"]);
        metadata[field] = json!(["EdDSA"]);
        metadata["dpop_signing_alg_values_supported"] = json!(["EdDSA"]);
        metadata["pushed_authorization_request_endpoint"] = json!(format!("{ISSUER}/par"));
        metadata["require_pushed_authorization_requests"] = json!(true);
    }

    /// Marks `claims`' `jti` as used; whether it was new.
    fn first_use(&mut self, claims: &Value) -> bool {
        let jti = claims["jti"].as_str().filter(|jti| !jti.is_empty());
        jti.is_some_and(|jti| self.seen.insert(jti.to_owned()))
    }

    /// Checks that `request` is the client's, by its assertion alone.
    pub fn authenticate(&mut self, request: &HttpRequest, form: &Form) -> Result<(), Refusal> {
        let refused = |why| Err(refuse(401, "invalid_client", why));
        if request.headers().contains_key("authorization") || form.contains_key("client_secret") {
            return refused("a client secret");
        }
        if form.get("client_assertion_type").map(String::as_str) != Some(ASSERTION_TYPE) {
            return refused("no assertion");
        }
        let assertion = form.get("client_assertion").map_or("", String::as_str);
        let Some((_, claims)) = verify(assertion, |_| public_key(&CLIENT.jwk())) else {
            return refused("signature");
        };
        if claims["iss"] != CLIENT_ID || claims["sub"] != CLIENT_ID {
            return refused("iss or sub");
        }
        if claims["aud"] != ISSUER {
            return refused("aud");
        }
        let left = claims["exp"].as_i64().unwrap_or_default() - now();
        if !(1..=60).contains(&left) {
            return refused("exp");
        }
        if !self.first_use(&claims) {
            return refused("jti");
        }
        Ok(())
    }

    /// Answers the pushed authorization request endpoint.
    pub fn push(&mut self, request: &HttpRequest) -> Refusal {
        let mut form = form(request);
        if self.unregistered {
            return refuse(401, "invalid_client", "unknown key");
        }
        if let Err(refusal) = self.authenticate(request, &form) {
            return refusal;
        }
        form.retain(|name, _| !name.starts_with("client_assertion"));
        let reference = format!("urn:pushed:{}", crisp_server::util::random_token());
        self.pushed.insert(reference.clone(), form);
        (201, json!({ "request_uri": reference, "expires_in": 60 }))
    }

    /// The pushed parameters the browser's `url` refers to, which it must
    /// refer to and do nothing else.
    pub fn pushed(&self, url: &Url) -> Result<Form, String> {
        let query: Form = url.query_pairs().into_owned().collect();
        let mut names: Vec<_> = query.keys().map(String::as_str).collect();
        names.sort_unstable();
        if names != ["client_id", "request_uri"] || query["client_id"] != CLIENT_ID {
            return Err(format!("not a pushed request: {names:?}"));
        }
        let form = self.pushed.get(&query["request_uri"]);
        form.cloned().ok_or_else(|| "unknown request_uri".into())
    }

    /// Checks the DPoP proof on `request`.
    pub fn check_proof(&mut self, request: &HttpRequest) -> Result<(), Refusal> {
        let refused = |why| Err(refuse(400, "invalid_dpop_proof", why));
        let proofs: Vec<_> = request.headers().get_all("dpop").iter().collect();
        let [proof] = proofs[..] else {
            return refused("not one proof");
        };
        let proof = proof.to_str().unwrap_or_default();
        let Some((header, claims)) = verify(proof, |header| public_key(&header["jwk"])) else {
            return refused("signature");
        };
        if header["typ"] != "dpop+jwt" || header["jwk"].get("d").is_some() {
            return refused("header");
        }
        if claims["htm"] != "POST" || claims["htu"] != format!("{ISSUER}/token") {
            return refused("htm or htu");
        }
        if (claims["iat"].as_i64().unwrap_or_default() - now()).abs() > 5 {
            return refused("iat");
        }
        if !self.first_use(&claims) {
            return refused("jti");
        }
        let taken = match self.nonces {
            Nonces::Off | Nonces::Offered => true,
            Nonces::On => claims["nonce"] == NONCE,
            Nonces::Rejected | Nonces::Withheld => false,
        };
        if !taken {
            return Err(refuse(400, "use_dpop_nonce", "nonce"));
        }
        self.proof_keys.push(header["jwk"].clone());
        Ok(())
    }

    /// Adds the headers a strict provider answers with.
    pub fn answer(&self, response: http::response::Builder) -> http::response::Builder {
        if matches!(self.nonces, Nonces::Off | Nonces::Withheld) {
            return response;
        }
        response.header("dpop-nonce", NONCE)
    }
}
