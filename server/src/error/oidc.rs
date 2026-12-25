//! The refusal of a sign-in that lacks its provider half.

use kynos::ApiError;

use super::{PROBLEM_BASE, code};

/// The server signs in through an OpenID Connect provider, and the request
/// carries no login there that is still good. The client starts one at
/// `POST /auth/oidc/start`.
#[derive(Debug, thiserror::Error, ApiError)]
#[error("{detail}")]
#[problem(
    base = PROBLEM_BASE,
    status = 403,
    title = "OIDC sign-in required",
    extension(code = code::OIDC_REQUIRED)
)]
pub struct OidcRequired {
    /// What is missing.
    detail: String,
}

impl OidcRequired {
    /// A refusal with an explanation.
    #[must_use]
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}
