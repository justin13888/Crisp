//! The key this server proves itself to the provider with, in place of a
//! client secret (`CRISP_OIDC_CLIENT_KEY`): an Ed25519 key that signs
//! `private_key_jwt` client assertions (RFC 7523). The signing helpers are
//! shared with the DPoP proofs in [`super::dpop`].

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::pkcs8::DecodePrivateKey as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::util::{now_epoch, random_token};

/// The one JWS algorithm this server signs with: `EdDSA`, with Ed25519.
pub(super) const ALGORITHM: &str = "EdDSA";
/// The `client_assertion_type` of a signed JWT (RFC 7523 §2.2).
pub(super) const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
/// How long a client assertion is good for, in seconds.
const ASSERTION_TTL_SECS: i64 = 60;

/// Why a client key could not be read. It never quotes the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClientKeyError {
    /// The value is not one line of base64.
    #[error("not base64 on one line, without the PEM header and footer")]
    NotBase64,
    /// The value decodes to something other than an Ed25519 private key.
    #[error("not an Ed25519 private key in PKCS#8 DER")]
    NotEd25519,
}

/// This server's Ed25519 client key. Its `Debug` form shows the public half
/// only.
#[derive(Debug, Clone)]
pub struct ClientKey(SigningKey);

impl ClientKey {
    /// Reads a key from the base64 of its PKCS#8 DER, on one line.
    ///
    /// # Errors
    ///
    /// Returns an error if `encoded` is not base64, or is not an Ed25519
    /// private key once decoded.
    pub fn parse(encoded: &str) -> Result<Self, ClientKeyError> {
        let der = STANDARD
            .decode(encoded)
            .map_err(|_| ClientKeyError::NotBase64)?;
        SigningKey::from_pkcs8_der(&der)
            .map(Self)
            .map_err(|_| ClientKeyError::NotEd25519)
    }

    /// The public key as a JWK, to register at the provider.
    #[must_use]
    pub fn public_jwk(&self) -> Value {
        let mut jwk = public_jwk(&self.0);
        jwk["alg"] = json!(ALGORITHM);
        jwk["use"] = json!("sig");
        jwk
    }

    /// The public key's SHA-256 thumbprint (RFC 7638), base64url.
    #[must_use]
    pub fn thumbprint(&self) -> String {
        // The required members alone, sorted and without spaces (§3), written
        // out because the order of a `serde_json` map is a feature flag.
        let x = URL_SAFE_NO_PAD.encode(self.0.verifying_key().as_bytes());
        let members = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
        URL_SAFE_NO_PAD.encode(Sha256::digest(members))
    }

    /// A fresh assertion that this server is `client_id`, good once and for a
    /// minute. `issuer` is its only audience, as FAPI 2.0 requires.
    pub(super) fn assertion(&self, client_id: &str, issuer: &str) -> String {
        let now = now_epoch();
        let claims = json!({
            "iss": client_id, "sub": client_id, "aud": issuer,
            "jti": random_token(), "iat": now, "exp": now + ASSERTION_TTL_SECS,
        });
        sign(&self.0, &json!({ "alg": ALGORITHM, "typ": "JWT" }), &claims)
    }
}

/// The required members of `key`'s public JWK (RFC 8037 §2).
pub(super) fn public_jwk(key: &SigningKey) -> Value {
    json!({
        "kty": "OKP", "crv": "Ed25519",
        "x": URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes()),
    })
}

/// The compact JWT of `header` and `claims`, signed by `key`.
pub(super) fn sign(key: &SigningKey, header: &Value, claims: &Value) -> String {
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let message = format!("{}.{}", part(header), part(claims));
    let signature = key.sign(message.as_bytes()).to_bytes();
    format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key of RFC 8037, Appendix A, in PKCS#8 DER.
    const DER: &str = "302e020100300506032b6570042204209d61b19deffd5a60ba844af492ec2cc4\
                       4449c5697b326919703bac031cae7f60";

    fn key() -> ClientKey {
        ClientKey::parse(&STANDARD.encode(hex::decode(DER).unwrap())).unwrap()
    }

    #[test]
    fn the_public_half_and_its_thumbprint_match_rfc_8037() {
        assert_eq!(
            key().public_jwk(),
            json!({
                "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig",
                "x": "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo",
            })
        );
        assert_eq!(
            key().thumbprint(),
            "kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k"
        );
    }

    #[test]
    fn debug_shows_no_private_key() {
        let shown = format!("{:?}", key());
        assert!(!shown.contains("157, 97, 177"), "{shown}");
        assert!(!shown.to_lowercase().contains("9d61b19d"), "{shown}");
    }

    #[test]
    fn anything_but_one_line_of_ed25519_is_refused() {
        let der = hex::decode(DER).unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
            STANDARD.encode(&der)
        );
        assert_eq!(
            ClientKey::parse(&pem).unwrap_err(),
            ClientKeyError::NotBase64
        );
        // The same document naming X25519 (1.3.101.110), a bare seed, and a
        // truncated document.
        let mut x25519 = der.clone();
        x25519[11] = 0x6e;
        for bad in [&x25519[..], &der[16..], &der[..40]] {
            let error = ClientKey::parse(&STANDARD.encode(bad)).unwrap_err();
            assert_eq!(error, ClientKeyError::NotEd25519);
        }
    }

    #[test]
    fn an_assertion_names_the_client_the_issuer_and_one_minute() {
        let read = |jwt: &str| -> (Value, Value) {
            let mut parts = jwt.split('.').map(|part| URL_SAFE_NO_PAD.decode(part));
            let mut next = || serde_json::from_slice(&parts.next().unwrap().unwrap()).unwrap();
            (next(), next())
        };
        let jwt = key().assertion("crisp", "https://id.example");
        let (header, claims) = read(&jwt);
        assert_eq!(header, json!({ "alg": "EdDSA", "typ": "JWT" }));
        assert_eq!(claims["iss"], "crisp");
        assert_eq!(claims["sub"], "crisp");
        assert_eq!(claims["aud"], "https://id.example");
        let issued = claims["iat"].as_i64().unwrap();
        assert!((now_epoch() - issued).abs() <= 1);
        assert_eq!(claims["exp"], issued + 60);

        let (message, signature) = jwt.rsplit_once('.').unwrap();
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        let signature = ed25519_dalek::Signature::from_slice(&signature).unwrap();
        let public = key().0.verifying_key();
        assert!(public.verify_strict(message.as_bytes(), &signature).is_ok());

        let (_, again) = read(&key().assertion("crisp", "https://id.example"));
        assert_ne!(claims["jti"], again["jti"]);
    }
}
