//! The code exchange: the library's client over Crisp's token types, and the
//! request that redeems a code, authenticated with the client secret or key.

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreErrorResponseType, CoreGenderClaim, CoreRevocableToken,
    CoreRevocationErrorResponse, CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AdditionalClaims, AuthorizationCode, Client, CodeTokenRequest, EmptyExtraTokenFields,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, IdTokenFields, PkceCodeVerifier,
    RequestTokenError, StandardErrorResponse, StandardTokenResponse,
};
use serde::{Deserialize, Serialize};

use super::ProviderError;
use super::client_key::{ASSERTION_TYPE, ClientKey};
use super::dpop::{DpopHttp, USE_NONCE};
use super::keys::{ContentEncryption, ProviderKey, SigningAlg};
use super::transport::{Http, TransportError, chain};
use crate::config::ClientAuth;

/// The ID-token claims Crisp reads beyond the standard ones.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct SessionClaims {
    /// The provider's session id, which a back-channel logout may name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
}

impl AdditionalClaims for SessionClaims {}

/// The token endpoint's answer.
pub(super) type Tokens = StandardTokenResponse<
    IdTokenFields<
        SessionClaims,
        EmptyExtraTokenFields,
        CoreGenderClaim,
        ContentEncryption,
        SigningAlg,
    >,
    CoreTokenType,
>;

/// The library's client over those types, built from discovered metadata.
pub(super) type OidcClient = Client<
    SessionClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    ContentEncryption,
    ProviderKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    Tokens,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// The library's request to redeem a code.
type CodeRequest<'r> = CodeTokenRequest<'r, StandardErrorResponse<CoreErrorResponseType>, Tokens>;

/// Why the token endpoint gave no tokens.
type TokenError = RequestTokenError<TransportError, StandardErrorResponse<CoreErrorResponseType>>;

/// A code to redeem, and what redeems it.
pub(super) struct Redemption<'r> {
    /// The library's client.
    pub client: &'r OidcClient,
    /// How this server authenticates.
    pub auth: &'r ClientAuth,
    /// The provider, as a client assertion's audience.
    pub issuer: &'r str,
    /// The callback's code.
    pub code: String,
    /// The login's PKCE verifier.
    pub pkce_verifier: String,
}

impl Redemption<'_> {
    /// Redeems the code through `http`.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Refused`] if the provider refuses the code,
    /// and [`ProviderError::Unavailable`] if it cannot be reached or names no
    /// token endpoint.
    pub async fn send(&self, http: Http<'_>) -> Result<Tokens, ProviderError> {
        let answer = match self.auth {
            ClientAuth::Secret(_) => self.request()?.request_async(&http).await,
            ClientAuth::Key(key) => self.send_proven(key, http).await?,
        };
        answer.map_err(|error| match &error {
            RequestTokenError::Request(_) => ProviderError::Unavailable(chain(&error)),
            _ => ProviderError::Refused(chain(&error)),
        })
    }

    /// The request, authenticated by the client secret if there is one.
    fn request(&self) -> Result<CodeRequest<'_>, ProviderError> {
        let request = self
            .client
            .exchange_code(AuthorizationCode::new(self.code.clone()))
            .map_err(|error| ProviderError::Unavailable(chain(&error)))?;
        Ok(request.set_pkce_verifier(PkceCodeVerifier::new(self.pkce_verifier.clone())))
    }

    /// Sends the request signed by `key` and with a DPoP proof, and once more
    /// if the provider wants its nonce in the proof.
    async fn send_proven(
        &self,
        key: &ClientKey,
        http: Http<'_>,
    ) -> Result<Result<Tokens, TokenError>, ProviderError> {
        let http = DpopHttp::new(http);
        let answer = self.signed(key)?.request_async(&http).await;
        let wants_nonce = matches!(
            &answer,
            Err(RequestTokenError::ServerResponse(refusal))
                if refusal.error().as_ref() == USE_NONCE && http.has_nonce()
        );
        if !wants_nonce {
            return Ok(answer);
        }
        tracing::debug!("the oidc provider wants its nonce in the proof; asking again");
        Ok(self.signed(key)?.request_async(&http).await)
    }

    /// The request with a new assertion by `key`, which is good once.
    fn signed(&self, key: &ClientKey) -> Result<CodeRequest<'_>, ProviderError> {
        let assertion = key.assertion(self.client.client_id(), self.issuer);
        Ok(self
            .request()?
            .add_extra_param("client_assertion_type", ASSERTION_TYPE)
            .add_extra_param("client_assertion", assertion))
    }
}
