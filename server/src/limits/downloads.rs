//! The bound on downloads in flight.
//!
//! A stored bundle is loaded whole and stays in memory until its answer has
//! been handed to the client's connection, for as long as the client cares to
//! take. So each download takes a [`DownloadSlot`] before its bundle is
//! loaded: at most so many per client, so one client cannot take them all, and
//! at most so many in total, which is what caps the memory.
//!
//! Unlike an upload ([`super::UploadSlots`]), a download past the bound waits
//! a moment for its turn. A client fetching its library asks for many small
//! bundles at once, each sent within milliseconds, and a waiting request holds
//! next to nothing.
//!
//! The slots count this process's downloads only, since it is this process's
//! memory they protect.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, timeout_at};

use crate::error::{DownloadsFull, TooManyRequests};

/// What a refused download's `Retry-After` says. When a slot frees is up to
/// the clients holding them, so this only keeps a refused one from spinning.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// How many downloads may be in flight at once.
///
/// The defaults, 4 and 2, are sized for memory: a stalled download of the
/// largest bundle takes near 50 MB, so 4 at once fit the 1 GiB `deploy/base`
/// gives the server beside the uploads it allows (docs/deployment.md,
/// "Memory").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadLimits {
    /// Across every client (`CRISP_MAX_DOWNLOADS`).
    pub server: NonZeroUsize,
    /// For one client address (`CRISP_MAX_DOWNLOADS_PER_CLIENT`).
    pub per_client: NonZeroUsize,
    /// How long a download waits for a slot before it is refused. Not
    /// configurable by the operator.
    pub wait: Duration,
}

/// A bound from a literal; zero becomes one.
const fn count(bound: usize) -> NonZeroUsize {
    match NonZeroUsize::new(bound) {
        Some(bound) => bound,
        None => NonZeroUsize::MIN,
    }
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            server: count(4),
            per_client: count(2),
            wait: Duration::from_secs(5),
        }
    }
}

/// Why [`DownloadSlots::take`] refused a download.
#[derive(Debug)]
pub enum DownloadRefusal {
    /// The client kept as many in flight as one may (`429`).
    Client(TooManyRequests),
    /// The server kept as many in flight as it may (`503`).
    Server(DownloadsFull),
}

/// A semaphore of `bound` slots; a bound past what one can count is no bound.
fn slots(bound: NonZeroUsize) -> Arc<Semaphore> {
    Arc::new(Semaphore::new(bound.get().min(Semaphore::MAX_PERMITS)))
}

/// A slot of `semaphore`, or `None` if none frees by `deadline`.
async fn permit(semaphore: &Arc<Semaphore>, deadline: Instant) -> Option<OwnedSemaphorePermit> {
    let permit = timeout_at(deadline, Arc::clone(semaphore).acquire_owned()).await;
    permit.ok().and_then(Result::ok)
}

/// One client's slots, while it has a download waiting or in flight.
#[derive(Debug)]
struct Client {
    /// The slots it may take.
    slots: Arc<Semaphore>,
    /// Its downloads, waiting ones included; at zero the entry goes.
    downloads: usize,
}

/// The slots downloads are held under, shared by all requests.
#[derive(Debug, Clone)]
pub struct DownloadSlots {
    /// How many there are.
    limits: DownloadLimits,
    /// The slots across every client.
    server: Arc<Semaphore>,
    /// The slots of each client that has a download.
    clients: Arc<Mutex<HashMap<String, Client>>>,
}

impl DownloadSlots {
    /// `limits` slots, all free.
    #[must_use]
    pub fn new(limits: DownloadLimits) -> Self {
        Self {
            limits,
            server: slots(limits.server),
            clients: Arc::default(),
        }
    }

    /// The clients. Each update leaves them whole, so a poisoned lock is
    /// still good.
    fn clients(&self) -> MutexGuard<'_, HashMap<String, Client>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a download by `client`, and returns the slots it may take.
    fn enter(&self, client: &str) -> (Arc<Semaphore>, Entry) {
        let mut clients = self.clients();
        let counted = clients.entry(client.to_owned()).or_insert_with(|| Client {
            slots: slots(self.limits.per_client),
            downloads: 0,
        });
        counted.downloads += 1;
        let entry = Entry {
            slots: self.clone(),
            client: client.to_owned(),
        };
        (Arc::clone(&counted.slots), entry)
    }

    /// Takes a slot for a download by `client`, free again once the returned
    /// [`DownloadSlot`] is dropped. Waits up to [`DownloadLimits::wait`] for
    /// one, first of the client's own and then of the server's, so a client
    /// with too many waits behind itself and not ahead of others.
    ///
    /// # Errors
    ///
    /// [`DownloadRefusal::Client`] if the client's share stayed in flight, or
    /// [`DownloadRefusal::Server`] if every slot stayed taken.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn take(&self, client: &str) -> Result<DownloadSlot, DownloadRefusal> {
        let DownloadLimits {
            server,
            per_client,
            wait,
        } = self.limits;
        let deadline = Instant::now() + wait;
        let (own, entry) = self.enter(client);
        let Some(of_client) = permit(&own, deadline).await else {
            tracing::info!(
                client,
                per_client,
                "download refused: the client's are in flight"
            );
            let refusal = TooManyRequests::downloads_in_flight(per_client.get(), RETRY_AFTER);
            return Err(DownloadRefusal::Client(refusal));
        };
        let Some(of_server) = permit(&self.server, deadline).await else {
            tracing::warn!(client, server, "download refused: every slot is taken");
            return Err(DownloadRefusal::Server(DownloadsFull::new(RETRY_AFTER)));
        };
        tracing::debug!(client, "download slot taken");
        Ok(DownloadSlot {
            _of_server: of_server,
            _of_client: of_client,
            _entry: entry,
        })
    }
}

/// One download's slot, free again when dropped.
#[derive(Debug)]
#[must_use = "dropping the slot frees it while the bundle is still held"]
pub struct DownloadSlot {
    /// Its place in the server's total.
    _of_server: OwnedSemaphorePermit,
    /// Its place in its client's share.
    _of_client: OwnedSemaphorePermit,
    /// Its client's entry; last, so the entry outlives the place in it.
    _entry: Entry,
}

/// A download counted against its client, until dropped.
#[derive(Debug)]
struct Entry {
    /// Where it is counted.
    slots: DownloadSlots,
    /// The client it is counted against.
    client: String,
}

impl Drop for Entry {
    fn drop(&mut self) {
        let mut clients = self.slots.clients();
        if let Some(counted) = clients.get_mut(&self.client) {
            counted.downloads = counted.downloads.saturating_sub(1);
            if counted.downloads == 0 {
                clients.remove(&self.client);
            }
        }
        drop(clients);
        tracing::debug!(client = self.client, "download ended");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots_waiting(server: usize, per_client: usize, wait: Duration) -> DownloadSlots {
        DownloadSlots::new(DownloadLimits {
            server: count(server),
            per_client: count(per_client),
            wait,
        })
    }

    fn slots(server: usize, per_client: usize) -> DownloadSlots {
        slots_waiting(server, per_client, Duration::from_millis(10))
    }

    #[tokio::test]
    async fn one_client_cannot_take_every_slot() {
        let slots = slots(3, 2);
        let first = slots.take("a").await.unwrap();
        let _second = slots.take("a").await.unwrap();
        assert!(matches!(
            slots.take("a").await,
            Err(DownloadRefusal::Client(_))
        ));
        let _other = slots.take("b").await.unwrap();
        drop(first);
        let _third = slots.take("a").await.unwrap();
    }

    #[tokio::test]
    async fn the_total_is_bounded_across_clients() {
        let slots = slots(2, 2);
        let first = slots.take("a").await.unwrap();
        let _second = slots.take("b").await.unwrap();
        assert!(matches!(
            slots.take("c").await,
            Err(DownloadRefusal::Server(_))
        ));
        drop(first);
        let _third = slots.take("c").await.unwrap();
    }

    #[tokio::test]
    async fn a_download_waits_for_a_slot_to_free() {
        let slots = slots_waiting(1, 1, Duration::from_secs(60));
        let held = slots.take("a").await.unwrap();
        for client in ["a", "b"] {
            let waiting = slots.take(client);
            tokio::pin!(waiting);
            let early = tokio::time::timeout(Duration::from_millis(20), &mut waiting).await;
            assert!(early.is_err(), "{client} did not wait");
        }
        let waiting = tokio::spawn({
            let slots = slots.clone();
            async move { slots.take("b").await.is_ok() }
        });
        tokio::task::yield_now().await;
        drop(held);
        assert!(waiting.await.unwrap());
    }

    #[tokio::test]
    async fn a_client_with_nothing_in_flight_leaves_no_entry() {
        let slots = slots(1, 1);
        let held = slots.take("a").await.unwrap();
        assert!(slots.take("a").await.is_err());
        assert!(slots.take("b").await.is_err());
        assert_eq!(slots.clients().len(), 1);
        drop(held);
        assert!(slots.clients().is_empty());
    }

    #[tokio::test]
    async fn a_bound_past_what_a_semaphore_counts_is_no_bound() {
        let slots = DownloadSlots::new(DownloadLimits {
            server: NonZeroUsize::MAX,
            per_client: NonZeroUsize::MAX,
            ..DownloadLimits::default()
        });
        let _held = slots.take("a").await.unwrap();
    }
}
