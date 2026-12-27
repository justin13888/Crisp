//! Retrieval of the stored, endorsed bundles.
//!
//! A bundle is loaded whole, so each download first takes a slot
//! ([`DownloadSlots`]) that it keeps until the last of it is sent.

use kynos::extract::body::binary::Binary;
use kynos::http::forwarded::Forwarded;
use kynos::http::media::OctetStream;
use kynos::prelude::*;

use super::{DocPath, RevisionPath, admission};
use crate::auth::Reader;
use crate::error::{NotFound, Removed};
use crate::limits::{DownloadRefusal, DownloadSlots, client_key};
use crate::operation_error;
use crate::state::Store;
use crate::storage::covering;

operation_error! {
    /// What the bundle-retrieval operations can fail with.
    pub enum FetchError { NotFound, Removed, TooManyRequests, DownloadsFull }
}

impl From<DownloadRefusal> for FetchError {
    fn from(refusal: DownloadRefusal) -> Self {
        match refusal {
            DownloadRefusal::Client(e) => e.into(),
            DownloadRefusal::Server(e) => e.into(),
        }
    }
}

/// Answers a read that found no bundle: 410 `removed` when a tombstone of
/// `doc_id` covers it (for the latest, any tombstone of the document; for a
/// revision, one of the document or that revision), 404 otherwise.
async fn missing(
    storage: &Store,
    doc_id: &str,
    revision: Option<&str>,
    absent: &'static str,
) -> FetchError {
    let tombstones = match storage.tombstones(doc_id).await {
        Ok(tombstones) => tombstones,
        Err(error) => return error.into(),
    };
    let governing = match revision {
        Some(_) => covering(&tombstones, revision),
        None => tombstones.last(),
    };
    match governing {
        Some(tombstone) => {
            tracing::debug!(doc_id, revision, reason = %tombstone.reason, "read of a taken-down document");
            Removed::new(&tombstone.reason).into()
        }
        None => NotFound::new(absent).into(),
    }
}

/// Returns the latest endorsed bundle for a document.
///
/// Answers 410 `removed`, with the reason category, once an administrator
/// has taken every remaining revision down.
///
/// Bounded in how many downloads may be in flight (see [`crate::limits`]):
/// past the bound one waits a few seconds for its turn, and is then refused
/// 429 `rate_limited` if its own address holds too many, or 503 `unavailable`
/// if the server does, both with `Retry-After`.
///
/// Public unless `CRISP_READ_ACCESS=accounts`, which asks for a session.
#[kynos::get("/bundles/{doc_id}")]
#[tracing::instrument(level = "debug", skip(_reader, storage, downloads, origin))]
pub async fn get_latest(
    _reader: Reader,
    Inject(storage): Inject<Store>,
    Inject(downloads): Inject<DownloadSlots>,
    origin: Forwarded,
    Path(path): Path<DocPath>,
) -> Result<Binary<OctetStream>, FetchError> {
    let slot = downloads.take(&client_key(&origin)).await?;
    match storage.bundle_latest(&path.doc_id).await? {
        Some(bundle) => Ok(Binary::new(admission::held(bundle.raw, slot))),
        None => Err(missing(
            &storage,
            &path.doc_id,
            None,
            "no bundle with that document id",
        )
        .await),
    }
}

/// Returns one exact endorsed revision of a document.
///
/// Answers 410 `removed`, with the reason category, when an administrator
/// took the revision or its whole document down.
///
/// Bounded in how many downloads may be in flight, as [`get_latest`] is.
///
/// Public unless `CRISP_READ_ACCESS=accounts`, which asks for a session.
#[kynos::get("/bundles/{doc_id}/{revision}")]
#[tracing::instrument(level = "debug", skip(_reader, storage, downloads, origin))]
pub async fn get_exact(
    _reader: Reader,
    Inject(storage): Inject<Store>,
    Inject(downloads): Inject<DownloadSlots>,
    origin: Forwarded,
    Path(path): Path<RevisionPath>,
) -> Result<Binary<OctetStream>, FetchError> {
    let slot = downloads.take(&client_key(&origin)).await?;
    match storage.bundle_exact(&path.doc_id, &path.revision).await? {
        Some(bundle) => Ok(Binary::new(admission::held(bundle.raw, slot))),
        None => {
            let absent = "no bundle with that document id and revision";
            Err(missing(&storage, &path.doc_id, Some(&path.revision), absent).await)
        }
    }
}
