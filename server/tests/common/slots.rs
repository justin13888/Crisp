//! The bounds on what is in flight, lifted for tests of anything else.

use std::num::NonZeroUsize;

use crisp_server::config::HttpOptions;
use crisp_server::limits::{DownloadLimits, UploadLimits};

/// The default HTTP options with upload and download slots that never run
/// out: the in-process client keeps every answer it has seen, and a bundle
/// keeps its slot.
pub(super) fn unbounded() -> HttpOptions {
    HttpOptions {
        uploads: UploadLimits {
            server: NonZeroUsize::MAX,
            per_account: NonZeroUsize::MAX,
        },
        downloads: DownloadLimits {
            server: NonZeroUsize::MAX,
            per_client: NonZeroUsize::MAX,
            ..DownloadLimits::default()
        },
        ..HttpOptions::default()
    }
}
