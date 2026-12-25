//! The provider's signing keys, and the signature algorithms Crisp accepts.
//!
//! `openidconnect` verifies RSA, ECDSA, and Ed25519 signatures. This module
//! wraps its key type to add ML-DSA-65 as RFC 9964 registers it for JOSE
//! (`kty` `AKP`, `alg` `ML-DSA-65`, raw public key in `pub`), and refuses
//! every symmetric key and every RSA key below 2048 bits when it reads a key
//! set. [`allowed_algorithms`] is the whole allowlist: `none`, HMAC, and
//! anything unlisted never verify a token.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ml_dsa::signature::Verifier as _;
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, VerifyingKey};
use openidconnect::core::{
    CoreJsonWebKey, CoreJsonWebKeyType, CoreJsonWebKeyUse, CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm as Core,
};
use openidconnect::{
    JsonWebKey, JsonWebKeyAlgorithm, JsonWebKeyId, JsonWebKeyType, JsonWebKeyUse as _,
    JweContentEncryptionAlgorithm, JwsSigningAlgorithm, SignatureVerificationError,
};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

/// The smallest RSA modulus accepted, in bytes (2048 bits, RFC 7518 §3.3).
const MIN_RSA_MODULUS_BYTES: usize = 256;

/// The one ML-DSA parameter set Crisp accepts, spelled as RFC 9964 does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MlDsaAlg {
    /// ML-DSA-65 with an empty context.
    #[serde(rename = "ML-DSA-65")]
    MlDsa65,
}

/// A JWS signature algorithm: ML-DSA-65, or one `openidconnect` knows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SigningAlg {
    /// ML-DSA-65 (RFC 9964).
    MlDsa(MlDsaAlg),
    /// An algorithm the library names. Naming one does not allow it; see
    /// [`allowed_algorithms`].
    Core(Core),
}

/// Every algorithm that may sign an ID token or a logout token: EdDSA
/// (Ed25519), ECDSA on P-256 and P-384, RSA PKCS#1 v1.5 and PSS, and
/// ML-DSA-65.
#[must_use]
pub fn allowed_algorithms() -> Vec<SigningAlg> {
    let mut algorithms = vec![SigningAlg::MlDsa(MlDsaAlg::MlDsa65)];
    algorithms.extend(
        [
            Core::EdDsa,
            Core::EcdsaP256Sha256,
            Core::EcdsaP384Sha384,
            Core::RsaSsaPkcs1V15Sha256,
            Core::RsaSsaPkcs1V15Sha384,
            Core::RsaSsaPkcs1V15Sha512,
            Core::RsaSsaPssSha256,
            Core::RsaSsaPssSha384,
            Core::RsaSsaPssSha512,
        ]
        .map(SigningAlg::Core),
    );
    algorithms
}

/// The `kty` of an [`MlDsaJwk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AkpType {
    /// "Algorithm Key Pair" (RFC 9964 §3).
    #[serde(rename = "AKP")]
    Akp,
}

/// A JWK `kty`: `AKP`, or one the library knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum KeyType {
    /// `AKP`, the type of every ML-DSA key.
    Akp(AkpType),
    /// A type the library names.
    Core(CoreJsonWebKeyType),
}

impl JsonWebKeyType for KeyType {}

impl JwsSigningAlgorithm for SigningAlg {
    type KeyType = KeyType;

    fn key_type(&self) -> Option<KeyType> {
        match self {
            Self::MlDsa(_) => Some(KeyType::Akp(AkpType::Akp)),
            Self::Core(core) => core.key_type().map(KeyType::Core),
        }
    }

    fn uses_shared_secret(&self) -> bool {
        match self {
            Self::MlDsa(_) => false,
            Self::Core(core) => core.uses_shared_secret(),
        }
    }

    fn rsa_sha_256() -> Self {
        Self::Core(Core::RsaSsaPkcs1V15Sha256)
    }
}

/// A JWE content-encryption algorithm. Crisp decrypts no token; the type
/// exists because the library pairs it with [`SigningAlg`]'s key type.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContentEncryption(CoreJweContentEncryptionAlgorithm);

impl JweContentEncryptionAlgorithm for ContentEncryption {
    type KeyType = KeyType;

    fn key_type(&self) -> Result<KeyType, String> {
        self.0.key_type().map(KeyType::Core)
    }
}

/// An ML-DSA-65 public key as a JWK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MlDsaJwk {
    /// Always `AKP`.
    kty: AkpType,
    /// Always `ML-DSA-65`; RFC 9964 requires the member.
    alg: MlDsaAlg,
    /// The key id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kid: Option<JsonWebKeyId>,
    /// `sig`, when given.
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    key_use: Option<CoreJsonWebKeyUse>,
    /// The 1952-byte public key, base64url without padding.
    #[serde(rename = "pub")]
    public: String,
}

impl MlDsaJwk {
    /// The decoded verifying key.
    fn verifying_key(&self) -> Result<VerifyingKey<MlDsa65>, &'static str> {
        let bytes = URL_SAFE_NO_PAD
            .decode(&self.public)
            .map_err(|_| "`pub` is not base64url")?;
        let encoded = EncodedVerifyingKey::<MlDsa65>::try_from(bytes.as_slice())
            .map_err(|_| "`pub` is not an ML-DSA-65 public key")?;
        Ok(VerifyingKey::decode(&encoded))
    }
}

/// A key the library verifies with, and what its trait returns by reference.
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct CoreKey {
    /// The library's key.
    key: CoreJsonWebKey,
    /// Its `kty`.
    #[serde(skip)]
    key_type: KeyType,
    /// Its `alg`, when it names a signature algorithm.
    #[serde(skip)]
    algorithm: Option<SigningAlg>,
}

impl From<CoreJsonWebKey> for CoreKey {
    fn from(key: CoreJsonWebKey) -> Self {
        let algorithm = match key.signing_alg() {
            JsonWebKeyAlgorithm::Algorithm(algorithm) => Some(SigningAlg::Core(algorithm.clone())),
            _ => None,
        };
        Self {
            key_type: KeyType::Core(key.key_type().clone()),
            algorithm,
            key,
        }
    }
}

/// One asymmetric public key of the provider's JWK set.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum ProviderKey {
    /// An ML-DSA-65 key.
    MlDsa(MlDsaJwk),
    /// An RSA, elliptic-curve, or Ed25519 key.
    Core(Box<CoreKey>),
}

impl<'de> Deserialize<'de> for ProviderKey {
    /// Reads one JWK. The library skips a key that fails here, so a set
    /// holding a key Crisp refuses still serves its other keys.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let jwk = serde_json::Value::deserialize(deserializer)?;
        let member = |name: &str| jwk.get(name).and_then(serde_json::Value::as_str);
        match member("kty") {
            Some("AKP") => {
                let key: MlDsaJwk = serde_json::from_value(jwk).map_err(D::Error::custom)?;
                key.verifying_key().map_err(D::Error::custom)?;
                Ok(Self::MlDsa(key))
            }
            Some("oct") => Err(D::Error::custom("a symmetric key signs no provider token")),
            kty => {
                if kty == Some("RSA") {
                    let modulus = member("n").and_then(|n| URL_SAFE_NO_PAD.decode(n).ok());
                    let bytes = modulus.map_or(0, |n| n.iter().skip_while(|b| **b == 0).count());
                    if bytes < MIN_RSA_MODULUS_BYTES {
                        return Err(D::Error::custom("the RSA modulus is below 2048 bits"));
                    }
                }
                let key: CoreJsonWebKey = serde_json::from_value(jwk).map_err(D::Error::custom)?;
                Ok(Self::Core(Box::new(key.into())))
            }
        }
    }
}

/// The one `kty` value an [`MlDsaJwk`] has, as the trait returns it.
const AKP: &KeyType = &KeyType::Akp(AkpType::Akp);

impl JsonWebKey for ProviderKey {
    type KeyUse = CoreJsonWebKeyUse;
    type SigningAlgorithm = SigningAlg;

    fn key_id(&self) -> Option<&JsonWebKeyId> {
        match self {
            Self::MlDsa(key) => key.kid.as_ref(),
            Self::Core(core) => core.key.key_id(),
        }
    }

    fn key_type(&self) -> &KeyType {
        match self {
            Self::MlDsa(_) => AKP,
            Self::Core(core) => &core.key_type,
        }
    }

    fn key_use(&self) -> Option<&CoreJsonWebKeyUse> {
        match self {
            Self::MlDsa(key) => key.key_use.as_ref(),
            Self::Core(core) => core.key.key_use(),
        }
    }

    fn signing_alg(&self) -> JsonWebKeyAlgorithm<&SigningAlg> {
        match self {
            Self::MlDsa(_) => JsonWebKeyAlgorithm::Algorithm(ML_DSA_65),
            Self::Core(core) => match (&core.algorithm, core.key.signing_alg()) {
                (Some(algorithm), _) => JsonWebKeyAlgorithm::Algorithm(algorithm),
                (None, JsonWebKeyAlgorithm::Unspecified) => JsonWebKeyAlgorithm::Unspecified,
                (None, _) => JsonWebKeyAlgorithm::Unsupported,
            },
        }
    }

    fn new_symmetric(key: Vec<u8>) -> Self {
        // Reached only for an HMAC algorithm, which the allowlist refuses
        // first; `verify_signature` refuses it again.
        Self::Core(Box::new(CoreJsonWebKey::new_symmetric(key).into()))
    }

    fn verify_signature(
        &self,
        algorithm: &SigningAlg,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), SignatureVerificationError> {
        let bad = |why: &str| SignatureVerificationError::CryptoError(why.to_owned());
        match (self, algorithm) {
            (_, algorithm) if !allowed_algorithms().contains(algorithm) => Err(
                SignatureVerificationError::DisallowedAlg(format!("{algorithm:?}")),
            ),
            (Self::MlDsa(key), SigningAlg::MlDsa(MlDsaAlg::MlDsa65)) => {
                let key = key.verifying_key().map_err(bad)?;
                let encoded = EncodedSignature::<MlDsa65>::try_from(signature)
                    .map_err(|_| bad("not an ML-DSA-65 signature"))?;
                let signature = Signature::<MlDsa65>::decode(&encoded)
                    .ok_or_else(|| bad("malformed ML-DSA-65 signature"))?;
                key.verify(message, &signature)
                    .map_err(|_| bad("bad ML-DSA-65 signature"))
            }
            (Self::Core(core), SigningAlg::Core(algorithm)) => {
                core.key.verify_signature(algorithm, message, signature)
            }
            _ => Err(SignatureVerificationError::InvalidKey(
                "the key type does not match the algorithm".to_owned(),
            )),
        }
    }

    fn hash_bytes(&self, bytes: &[u8], algorithm: &SigningAlg) -> Result<Vec<u8>, String> {
        match (self, algorithm) {
            (Self::Core(core), SigningAlg::Core(algorithm)) => {
                core.key.hash_bytes(bytes, algorithm)
            }
            _ => Err("ML-DSA-65 names no token hash".to_owned()),
        }
    }
}

/// [`SigningAlg::MlDsa`], as the trait returns it.
const ML_DSA_65: &SigningAlg = &SigningAlg::MlDsa(MlDsaAlg::MlDsa65);

/// The only key of `keys` that can have made a signature with `algorithm`
/// under `kid`.
///
/// # Errors
///
/// Returns [`SignatureVerificationError::NoMatchingKey`] when there is none,
/// which is what a rotated signing key looks like, and
/// [`SignatureVerificationError::AmbiguousKeyId`] when there are several.
pub fn signing_key<'k>(
    keys: &'k [ProviderKey],
    kid: Option<&str>,
    algorithm: &SigningAlg,
) -> Result<&'k ProviderKey, SignatureVerificationError> {
    let mut eligible = keys.iter().filter(|key| {
        let named = kid.is_none_or(|kid| key.key_id().is_some_and(|id| id.as_str() == kid));
        let signs = key
            .key_use()
            .is_none_or(|key_use| key_use.allows_signature());
        let fits = match key.signing_alg() {
            JsonWebKeyAlgorithm::Algorithm(own) => own == algorithm,
            JsonWebKeyAlgorithm::Unspecified => true,
            JsonWebKeyAlgorithm::Unsupported => false,
        };
        let typed = algorithm.key_type().as_ref() == Some(key.key_type());
        named && signs && fits && typed
    });
    match (eligible.next(), eligible.next()) {
        (Some(key), None) => Ok(key),
        (None, _) => Err(SignatureVerificationError::NoMatchingKey),
        (Some(_), Some(_)) => Err(SignatureVerificationError::AmbiguousKeyId(
            "several keys match the token's header".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests;
