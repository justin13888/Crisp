//! The bound on uploads in flight.
//!
//! An upload is held in memory from its first byte until its answer is sent,
//! for as long as its client cares to take. A [`super::Budget`] does not bound
//! how many are held at once, so each upload takes an [`UploadSlot`] before
//! its body is read: at most so many per account, so one account cannot take
//! them all, and at most so many in total, which is what caps the memory.
//!
//! The slots count this process's uploads only, since it is this process's
//! memory they protect.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::error::{TooManyRequests, UploadsFull};

/// What a refused upload's `Retry-After` says. When a slot frees is up to the
/// clients holding them, so this only keeps a refused one from spinning.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// How many uploads may be in flight at once.
///
/// The defaults, 4 and 2, are sized for memory: publishing one bundle of the
/// default 16 MiB peaks near 150 MB, most of it between the last byte arriving
/// and the bundle being stored, so 4 at once fit the 1 GiB `deploy/base` gives
/// the server (docs/deployment.md, "Memory").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadLimits {
    /// Across every account (`CRISP_MAX_UPLOADS`).
    pub server: NonZeroUsize,
    /// For one account (`CRISP_MAX_UPLOADS_PER_ACCOUNT`).
    pub per_account: NonZeroUsize,
}

/// A bound from a literal; zero becomes one.
const fn count(bound: usize) -> NonZeroUsize {
    match NonZeroUsize::new(bound) {
        Some(bound) => bound,
        None => NonZeroUsize::MIN,
    }
}

impl Default for UploadLimits {
    fn default() -> Self {
        Self {
            server: count(4),
            per_account: count(2),
        }
    }
}

/// Why [`UploadSlots::take`] refused an upload.
#[derive(Debug)]
pub enum UploadRefusal {
    /// The account has as many in flight as one may (`429`).
    Account(TooManyRequests),
    /// The server has as many in flight as it may (`503`).
    Server(UploadsFull),
}

/// The uploads in flight.
#[derive(Debug, Default)]
struct InFlight {
    /// Across every account.
    total: usize,
    /// Per account; an account with none has no entry.
    accounts: HashMap<String, usize>,
}

/// The slots uploads are held under, shared by all requests.
#[derive(Debug, Clone)]
pub struct UploadSlots {
    /// How many there are.
    limits: UploadLimits,
    /// Which are taken.
    in_flight: Arc<Mutex<InFlight>>,
}

impl UploadSlots {
    /// `limits` slots, all free.
    #[must_use]
    pub fn new(limits: UploadLimits) -> Self {
        Self {
            limits,
            in_flight: Arc::default(),
        }
    }

    /// The counts. Each update leaves them whole, so a poisoned lock is
    /// still good.
    fn counts(&self) -> MutexGuard<'_, InFlight> {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// How many uploads are in flight.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.counts().total
    }

    /// Takes a slot for an upload by `usr_id`, free again once the returned
    /// [`UploadSlot`] is dropped. Never waits.
    ///
    /// # Errors
    ///
    /// [`UploadRefusal::Account`] if the account has its share in flight, or
    /// [`UploadRefusal::Server`] if every slot is taken.
    pub fn take(&self, usr_id: &str) -> Result<UploadSlot, UploadRefusal> {
        let UploadLimits {
            server,
            per_account,
        } = self.limits;
        let mut counts = self.counts();
        let held = counts.accounts.get(usr_id).copied().unwrap_or(0);
        let total = counts.total;
        if held >= per_account.get() {
            drop(counts);
            tracing::info!(usr_id, held, "upload refused: the account's are in flight");
            let refusal = TooManyRequests::uploads_in_flight(per_account.get(), RETRY_AFTER);
            return Err(UploadRefusal::Account(refusal));
        }
        if total >= server.get() {
            drop(counts);
            tracing::warn!(usr_id, total, "upload refused: every slot is taken");
            return Err(UploadRefusal::Server(UploadsFull::new(RETRY_AFTER)));
        }
        counts.total += 1;
        counts.accounts.insert(usr_id.to_owned(), held + 1);
        drop(counts);
        tracing::debug!(
            usr_id,
            held = held + 1,
            total = total + 1,
            "upload slot taken"
        );
        Ok(UploadSlot {
            slots: self.clone(),
            usr_id: usr_id.to_owned(),
        })
    }
}

/// One upload's slot, free again when dropped.
#[derive(Debug)]
#[must_use = "dropping the slot frees it while the upload is still held"]
pub struct UploadSlot {
    /// Where the slot goes back to.
    slots: UploadSlots,
    /// The account it counts against.
    usr_id: String,
}

impl Drop for UploadSlot {
    fn drop(&mut self) {
        let mut counts = self.slots.counts();
        counts.total = counts.total.saturating_sub(1);
        if let Some(held) = counts.accounts.get_mut(&self.usr_id) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.accounts.remove(&self.usr_id);
            }
        }
        let total = counts.total;
        drop(counts);
        tracing::debug!(usr_id = self.usr_id, total, "upload slot freed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(server: usize, per_account: usize) -> UploadSlots {
        UploadSlots::new(UploadLimits {
            server: count(server),
            per_account: count(per_account),
        })
    }

    #[test]
    fn one_account_cannot_take_every_slot() {
        let slots = slots(3, 2);
        let held = [slots.take("alice").unwrap(), slots.take("alice").unwrap()];
        assert!(matches!(
            slots.take("alice"),
            Err(UploadRefusal::Account(_))
        ));
        let other = slots.take("bob").unwrap();
        assert_eq!(slots.in_flight(), 3);
        drop((held, other));
        assert_eq!(slots.in_flight(), 0);
    }

    #[test]
    fn the_total_is_bounded_across_accounts() {
        let slots = slots(2, 2);
        let first = slots.take("alice").unwrap();
        let _second = slots.take("bob").unwrap();
        assert!(matches!(slots.take("carol"), Err(UploadRefusal::Server(_))));
        drop(first);
        let _third = slots.take("carol").unwrap();
        assert_eq!(slots.in_flight(), 2);
    }

    #[test]
    fn a_freed_slot_is_the_accounts_again_and_leaves_no_entry() {
        let slots = slots(2, 1);
        for _ in 0..3 {
            let held = slots.take("alice").unwrap();
            assert!(matches!(
                slots.take("alice"),
                Err(UploadRefusal::Account(_))
            ));
            drop(held);
            assert!(slots.counts().accounts.is_empty());
        }
    }
}
