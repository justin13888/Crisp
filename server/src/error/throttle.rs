//! The refusals that ask the client to come back later: an exhausted
//! rate-limit budget, and too many uploads or downloads in flight.

use std::time::Duration;

use kynos::ApiError;

use super::{PROBLEM_BASE, code};

/// The `Retry-After` header a [`TooManyRequests`], [`UploadsFull`], or
/// [`DownloadsFull`] answer carries.
#[derive(Debug, kynos::HeaderParams)]
pub struct RetryAfter {
    /// Whole seconds until the request would be allowed (at least 1).
    #[header(rename = "Retry-After")]
    retry_after: u64,
}

impl RetryAfter {
    /// `wait`, rounded up to whole seconds and never less than one.
    fn new(wait: Duration) -> Self {
        let mut retry_after = wait.as_secs();
        if wait.subsec_nanos() > 0 || retry_after == 0 {
            retry_after += 1;
        }
        Self { retry_after }
    }
}

/// The caller exhausted an operation's rate-limit budget, or has too many
/// uploads or downloads in flight (see [`crate::limits`]).
#[derive(Debug, thiserror::Error, ApiError)]
#[error("{detail}")]
#[problem(
    base = PROBLEM_BASE,
    status = 429,
    title = "Too many requests",
    extension(code = code::RATE_LIMITED)
)]
pub struct TooManyRequests {
    /// Which limit was reached and when to retry.
    detail: String,
    /// When the client may retry.
    #[problem(headers)]
    retry: RetryAfter,
}

impl TooManyRequests {
    /// A refusal of `operation` for `wait`, rounded up to whole seconds and
    /// never less than one.
    #[must_use]
    pub fn new(operation: &str, wait: Duration) -> Self {
        let retry = RetryAfter::new(wait);
        Self {
            detail: format!(
                "the {operation} rate limit is exhausted; retry in {}s",
                retry.retry_after
            ),
            retry,
        }
    }

    /// A refusal of an upload because the account already has `limit` in
    /// flight. `wait` is a guess: a slot frees when one of them ends.
    #[must_use]
    pub fn uploads_in_flight(limit: usize, wait: Duration) -> Self {
        Self {
            detail: format!(
                "this account already has {limit} uploads in flight; retry once one ends"
            ),
            retry: RetryAfter::new(wait),
        }
    }

    /// A refusal of a download because the client's address already has
    /// `limit` in flight. `wait` is a guess, as for an upload.
    #[must_use]
    pub fn downloads_in_flight(limit: usize, wait: Duration) -> Self {
        Self {
            detail: format!(
                "this address already has {limit} downloads in flight; retry once one ends"
            ),
            retry: RetryAfter::new(wait),
        }
    }

    /// The `Retry-After` value, in whole seconds.
    #[must_use]
    pub const fn retry_after_secs(&self) -> u64 {
        self.retry.retry_after
    }
}

/// The server already holds as many uploads as `CRISP_MAX_UPLOADS` allows.
/// The number is logged, never exposed: it describes every account's uploads.
#[derive(Debug, thiserror::Error, ApiError)]
#[error("the server is handling as many uploads as it can; retry later")]
#[problem(
    base = PROBLEM_BASE,
    status = 503,
    title = "Too many uploads in flight",
    extension(code = code::UNAVAILABLE)
)]
pub struct UploadsFull {
    /// When the client should retry.
    #[problem(headers)]
    retry: RetryAfter,
}

impl UploadsFull {
    /// A refusal asking the client to retry after `wait`, rounded up to whole
    /// seconds and never less than one.
    #[must_use]
    pub fn new(wait: Duration) -> Self {
        Self {
            retry: RetryAfter::new(wait),
        }
    }
}

/// The server is already sending as many bundles as `CRISP_MAX_DOWNLOADS`
/// allows. The number is logged, never exposed, as for [`UploadsFull`].
#[derive(Debug, thiserror::Error, ApiError)]
#[error("the server is sending as many bundles as it can; retry later")]
#[problem(
    base = PROBLEM_BASE,
    status = 503,
    title = "Too many downloads in flight",
    extension(code = code::UNAVAILABLE)
)]
pub struct DownloadsFull {
    /// When the client should retry.
    #[problem(headers)]
    retry: RetryAfter,
}

impl DownloadsFull {
    /// A refusal asking the client to retry after `wait`, rounded up to whole
    /// seconds and never less than one.
    #[must_use]
    pub fn new(wait: Duration) -> Self {
        Self {
            retry: RetryAfter::new(wait),
        }
    }
}
