//! Sign-in through an OpenID Connect provider.
//!
//! With `CRISP_OIDC_ISSUER` set, registering and signing in need both a login
//! at the provider and a signature by the account's Crisp key. This module is
//! the provider's side of that: [`Provider`] starts an Authorization Code
//! login with PKCE, `state`, and `nonce`, exchanges the code for a verified
//! [`Subject`], and verifies the provider's back-channel [`LogoutToken`]s. It
//! keeps no per-login state and never sees a Crisp key: [`crate::auth::oidc`]
//! holds the routes, and [`crate::storage::OidcStore`] what they remember.
//!
//! This server proves itself to the provider with a client secret, or with an
//! Ed25519 key ([`ClientKey`]) as FAPI 2.0 requires: the login's parameters
//! are then pushed to the provider rather than sent through the browser, the
//! code exchange carries a DPoP proof, and every callback must name its
//! issuer. The two never mix.
//!
//! A request authenticated by an existing session never reaches the provider,
//! so an outage there stops new sign-ins only.

mod client_key;
mod dpop;
mod exchange;
mod keys;
mod logout;
mod metadata;
mod par;
mod provider;
mod transport;

pub use client_key::{ClientKey, ClientKeyError};
pub use keys::{ProviderKey, SigningAlg, allowed_algorithms};
pub use logout::{LOGOUT_EVENT, LogoutToken};
pub use metadata::Unsupported;
pub use provider::{Login, Provider, ProviderError, Subject};
pub use transport::{HttpTransport, Transport, TransportError};

/// The longest `sub`, `sid`, or `jti` accepted, in bytes. OpenID Connect caps
/// `sub` at 255; the others have no cap of their own, and all are indexed.
pub(crate) const MAX_ID_BYTES: usize = 512;
