//! What the provider says of itself in its discovery document, and whether
//! that is enough to sign in with a client key.

use openidconnect::core::{
    CoreAuthDisplay, CoreClaimName, CoreClaimType, CoreClientAuthMethod, CoreGrantType,
    CoreJweKeyManagementAlgorithm, CoreJwsSigningAlgorithm, CoreResponseMode, CoreResponseType,
    CoreSubjectIdentifierType,
};
use openidconnect::{AdditionalProviderMetadata, ProviderMetadata};
use serde::{Deserialize, Serialize};

use super::client_key::ALGORITHM;
use super::keys::{ContentEncryption, ProviderKey, SigningAlg};

/// The discovery fields Crisp reads beyond the standard ones.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Extensions {
    /// Whether every answer to the redirect URL names its issuer (RFC 9207).
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
    /// Where authorization requests are pushed to (RFC 9126).
    #[serde(default)]
    pushed_authorization_request_endpoint: Option<String>,
    /// The algorithms a DPoP proof may be signed with (RFC 9449).
    #[serde(default)]
    dpop_signing_alg_values_supported: Vec<String>,
}

impl AdditionalProviderMetadata for Extensions {}

/// The provider's metadata, with keys read as [`ProviderKey`]s.
pub(super) type Metadata = ProviderMetadata<
    Extensions,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    ContentEncryption,
    CoreJweKeyManagementAlgorithm,
    ProviderKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

/// The provider lacks something this server's client key needs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("CRISP_OIDC_CLIENT_KEY needs {needs} in {field} of the OIDC provider's metadata")]
pub struct Unsupported {
    /// The discovery field.
    field: &'static str,
    /// What it must hold.
    needs: &'static str,
}

/// Checks that `metadata` offers all a client key needs, and returns the
/// endpoint authorization requests are pushed to.
///
/// # Errors
///
/// Returns [`Unsupported`] for the first thing the provider does not offer.
pub(super) fn push_endpoint(metadata: &Metadata) -> Result<&str, Unsupported> {
    let lacks = |field, needs| Unsupported { field, needs };
    let extensions = metadata.additional_metadata();
    let methods = metadata.token_endpoint_auth_methods_supported();
    if !methods.is_some_and(|methods| methods.contains(&CoreClientAuthMethod::PrivateKeyJwt)) {
        let field = "token_endpoint_auth_methods_supported";
        return Err(lacks(field, "private_key_jwt"));
    }
    let algorithms = metadata.token_endpoint_auth_signing_alg_values_supported();
    if !algorithms.is_some_and(|algorithms| {
        algorithms.contains(&SigningAlg::Core(CoreJwsSigningAlgorithm::EdDsa))
    }) {
        let field = "token_endpoint_auth_signing_alg_values_supported";
        return Err(lacks(field, ALGORITHM));
    }
    let proofs = &extensions.dpop_signing_alg_values_supported;
    if !proofs.iter().any(|algorithm| algorithm == ALGORITHM) {
        return Err(lacks("dpop_signing_alg_values_supported", ALGORITHM));
    }
    let endpoint = extensions.pushed_authorization_request_endpoint.as_deref();
    endpoint.ok_or_else(|| lacks("pushed_authorization_request_endpoint", "an endpoint"))
}
