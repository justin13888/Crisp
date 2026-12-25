//! The accepted algorithms and keys, and RFC 9964's published ML-DSA-65 vector.

use openidconnect::JsonWebKeySet;
use serde_json::{Value, json};

use super::*;

/// RFC 9964's published ML-DSA-65 example.
const VECTOR: &str = include_str!("../../../tests/vectors/rfc9964-ml-dsa-65.json");

fn vector() -> (ProviderKey, Vec<u8>, Vec<u8>) {
    let vector: Value = serde_json::from_str(VECTOR).unwrap();
    let key = serde_json::from_value(vector["jwk"].clone()).unwrap();
    let (message, signature) = vector["jws"].as_str().unwrap().rsplit_once('.').unwrap();
    let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    (key, message.as_bytes().to_vec(), signature)
}

#[test]
fn the_rfc_9964_vector_verifies() {
    let (key, message, signature) = vector();
    assert_eq!(key.key_type(), AKP);
    key.verify_signature(ML_DSA_65, &message, &signature)
        .expect("the published signature verifies");

    let mut forged = signature.clone();
    forged[0] ^= 1;
    assert!(key.verify_signature(ML_DSA_65, &message, &forged).is_err());
    assert!(
        key.verify_signature(ML_DSA_65, b"other", &signature)
            .is_err()
    );
    assert!(
        key.verify_signature(ML_DSA_65, &message, &signature[1..])
            .is_err()
    );
    let eddsa = SigningAlg::Core(Core::EdDsa);
    assert!(key.verify_signature(&eddsa, &message, &signature).is_err());
}

/// Published examples of the algorithms `openidconnect` verifies.
const JOSE: &str = include_str!("../../../tests/vectors/jose.json");

#[test]
fn the_published_rsa_ecdsa_and_ed25519_vectors_verify() {
    let vectors: Vec<Value> = serde_json::from_str(JOSE).unwrap();
    let algorithms = [
        Core::RsaSsaPkcs1V15Sha256,
        Core::EcdsaP256Sha256,
        Core::EdDsa,
    ]
    .map(SigningAlg::Core);
    assert_eq!(vectors.len(), algorithms.len());
    for (vector, algorithm) in vectors.iter().zip(&algorithms) {
        let source = &vector["source"];
        let key: ProviderKey = serde_json::from_value(vector["jwk"].clone()).unwrap();
        let (message, signature) = vector["jws"].as_str().unwrap().rsplit_once('.').unwrap();
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        let verify = |algorithm: &SigningAlg, message: &str| {
            key.verify_signature(algorithm, message.as_bytes(), &signature)
        };
        assert!(verify(algorithm, message).is_ok(), "{source}");
        assert!(verify(algorithm, "other").is_err(), "{source}");
        for other in algorithms.iter().filter(|other| *other != algorithm) {
            assert!(verify(other, message).is_err(), "{source} as {other:?}");
        }
    }
}

#[test]
fn the_allowlist_holds_no_symmetric_or_unsigned_algorithm() {
    let names: Vec<Value> = allowed_algorithms()
        .iter()
        .map(|algorithm| serde_json::to_value(algorithm).unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "ML-DSA-65",
            "EdDSA",
            "ES256",
            "ES384",
            "RS256",
            "RS384",
            "RS512",
            "PS256",
            "PS384",
            "PS512"
        ]
    );
    let key = ProviderKey::new_symmetric(b"secret".to_vec());
    for refused in [Core::HmacSha256, Core::None, Core::EcdsaP521Sha512] {
        let refused = SigningAlg::Core(refused);
        assert!(matches!(
            key.verify_signature(&refused, b"m", b"s"),
            Err(SignatureVerificationError::DisallowedAlg(_))
        ));
    }
}

#[test]
fn a_key_set_keeps_only_the_keys_crisp_accepts() {
    let (ml_dsa, ..) = vector();
    let rsa = |bytes: usize| {
        let modulus = URL_SAFE_NO_PAD.encode(vec![0xff; bytes]);
        json!({ "kty": "RSA", "kid": format!("rsa{bytes}"), "n": modulus, "e": "AQAB" })
    };
    let mut padded = rsa(255);
    let short = [vec![0], vec![0xff; 255]].concat();
    padded["n"] = json!(URL_SAFE_NO_PAD.encode(short));
    let keys: JsonWebKeySet<ProviderKey> = serde_json::from_value(json!({ "keys": [
        serde_json::to_value(&ml_dsa).unwrap(),
        rsa(256),
        rsa(128),
        padded,
        { "kty": "oct", "kid": "shared", "k": "AAAA" },
        { "kty": "AKP", "alg": "ML-DSA-65", "pub": "AAAA" },
        { "kty": "AKP", "alg": "ML-DSA-44", "pub": "AAAA" },
        { "kty": "FUTURE" },
    ]}))
    .unwrap();
    let kept: Vec<_> = (keys.keys().iter())
        .map(|key| key.key_id().unwrap().as_str())
        .collect();
    assert_eq!(kept, [ml_dsa.key_id().unwrap().as_str(), "rsa256"]);
}

#[test]
fn a_token_names_exactly_one_key() {
    let okp = |kid: &str, key_use: &str| -> ProviderKey {
        let x = URL_SAFE_NO_PAD.encode([7; 32]);
        serde_json::from_value(
            json!({ "kty": "OKP", "crv": "Ed25519", "kid": kid, "use": key_use, "x": x }),
        )
        .unwrap()
    };
    let keys = [okp("a", "sig"), okp("b", "sig"), okp("c", "enc")];
    let eddsa = SigningAlg::Core(Core::EdDsa);
    let found = signing_key(&keys, Some("b"), &eddsa).unwrap();
    assert_eq!(found.key_id().unwrap().as_str(), "b");
    for missing in [Some("z"), Some("c")] {
        assert!(matches!(
            signing_key(&keys, missing, &eddsa),
            Err(SignatureVerificationError::NoMatchingKey)
        ));
    }
    assert!(matches!(
        signing_key(&keys, None, &eddsa),
        Err(SignatureVerificationError::AmbiguousKeyId(_))
    ));
    assert!(signing_key(&keys[..1], None, &eddsa).is_ok());
    assert!(signing_key(&keys, Some("a"), ML_DSA_65).is_err());
}
