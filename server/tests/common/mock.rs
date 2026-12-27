//! The in-memory [`MockStorage`]: every [`Storage`] operation over plain
//! vectors behind a mutex, with per-operation fault injection.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use crisp_server::db::{
    account, bundle, challenge, moderation_action, recipe_index, report, session, suspension,
    takedown,
};
use crisp_server::quota::{Quota, Usage};
use crisp_server::storage::{
    BundleInsertError, InsertError, PurgeCounts, SearchQuery, Storage, Unpublish, session_digest,
    unpublish_outcome,
};
use sea_orm::DbErr;

use super::now;
use super::oidc::{OidcTables, cascade};
use super::rows::{account_model, session_model, taken, usage_of};

// ---------------------------------------------------------------------------
// In-memory mock storage
// ---------------------------------------------------------------------------

/// A failure a [`MockStorage`] operation can be told to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The operation fails with a generic database error (→ 500).
    Db,
    /// An insert fails as if a unique constraint rejected it — simulating a
    /// concurrent request that won the race.
    Duplicate,
    /// The operation panics, as a bug in a handler's call path would.
    Panic,
}

/// The panic message [`Fault::Panic`] raises; no response may carry it.
pub const PANIC_MESSAGE: &str = "injected panic: secret-bearing payload";

/// The mutable state behind [`MockStorage`].
#[derive(Default)]
pub struct Inner {
    pub accounts: Vec<account::Model>,
    pub challenges: Vec<challenge::Model>,
    pub sessions: Vec<session::Model>,
    pub bundles: Vec<bundle::Model>,
    pub recipes: Vec<recipe_index::Model>,
    pub reports: Vec<report::Model>,
    pub takedowns: Vec<takedown::Model>,
    pub revocations: Vec<crisp_server::db::revocation::Model>,
    pub suspensions: Vec<suspension::Model>,
    pub sign_ins: HashMap<String, i64>,
    pub actions: Vec<moderation_action::Model>,
    pub suggestions: Vec<crisp_server::db::ingredient_suggestion::Model>,
    pub oidc: OidcTables,
    pub(super) next_id: i64,
    faults: HashMap<&'static str, Fault>,
    /// How many times `purge_expired` ran.
    pub purges: u64,
    /// Every query `search` received, in order.
    pub searches: Vec<SearchQuery>,
}

impl Inner {
    /// The unexpired session for `token`, unless its account is suspended.
    pub(super) fn live_session(&self, token: &str) -> Option<session::Model> {
        let (now, digest) = (now(), session_digest(token));
        let suspended = |usr_id: &str| self.suspensions.iter().any(|s| s.usr_id == usr_id);
        (self.sessions.iter())
            .find(|s| s.token == digest && s.expires_at > now && !suspended(&s.usr_id))
            .cloned()
    }

    /// The latest bundle of `doc_id`; of a tie, the one stored last.
    fn latest(&self, doc_id: &str) -> Option<&bundle::Model> {
        let revisions = self.bundles.iter().filter(|b| b.doc_id == doc_id);
        revisions.max_by_key(|b| b.published_at)
    }

    /// A page of documents, newest first: the first row of each one's latest
    /// revision.
    fn listed(&self, limit: u64, offset: u64) -> Vec<recipe_index::Model> {
        let mut seen = HashSet::new();
        let mut rows: Vec<_> = (self.recipes.iter())
            .filter(|r| {
                let latest = self.latest(&r.doc_id);
                latest.is_some_and(|b| b.content_hash == r.bundle_hash) && seen.insert(&r.doc_id)
            })
            .cloned()
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.modified_at));
        let page = rows.into_iter().skip(offset as usize);
        page.take(limit as usize).collect()
    }
}

/// An in-memory [`Storage`] implementation for tests.
#[derive(Default)]
pub struct MockStorage {
    pub inner: Mutex<Inner>,
}

impl MockStorage {
    /// Makes `op` fail with `fault` from now on.
    pub fn inject(&self, op: &'static str, fault: Fault) {
        self.inner.lock().unwrap().faults.insert(op, fault);
    }

    /// Clears every injected fault.
    pub fn heal(&self) {
        self.inner.lock().unwrap().faults.clear();
    }

    /// Returns the injected fault for `op`, if any.
    fn fault(&self, op: &'static str) -> Option<Fault> {
        self.inner.lock().unwrap().faults.get(op).copied()
    }

    /// Fails with a database error if `op` has a fault injected, or panics
    /// for [`Fault::Panic`].
    pub(super) fn check(&self, op: &'static str) -> Result<(), DbErr> {
        match self.fault(op) {
            Some(Fault::Panic) => panic!("{PANIC_MESSAGE}"),
            Some(_) => Err(DbErr::Custom(format!("injected fault in {op}"))),
            None => Ok(()),
        }
    }

    /// Fails with the injected insert fault for `op`, if any.
    pub(super) fn check_insert(&self, op: &'static str) -> Result<(), InsertError> {
        match self.fault(op) {
            Some(Fault::Db) => Err(InsertError::Db(DbErr::Custom(format!(
                "injected fault in {op}"
            )))),
            Some(Fault::Duplicate) => Err(InsertError::Duplicate(format!("injected in {op}"))),
            Some(Fault::Panic) => panic!("{PANIC_MESSAGE}"),
            None => Ok(()),
        }
    }

    /// Inserts a session row directly (e.g. an already-expired one), keyed
    /// by the digest of `token` as [`Storage::create_session`] keys it.
    pub fn put_session(&self, token: &str, usr_id: &str, expires_at: i64) {
        self.inner.lock().unwrap().sessions.push(session::Model {
            token: session_digest(token),
            usr_id: usr_id.to_owned(),
            created_at: 0,
            expires_at,
        });
    }

    /// Removes the bundles `doomed` selects, and their index rows, as the
    /// `recipes_index` cascade does.
    /// Returns the removed content hashes.
    pub(super) fn remove_bundles(
        inner: &mut Inner,
        doomed: impl Fn(&bundle::Model) -> bool,
    ) -> Vec<String> {
        let hashes: Vec<String> = (inner.bundles.iter().filter(|b| doomed(b)))
            .map(|b| b.content_hash.clone())
            .collect();
        inner.bundles.retain(|b| !hashes.contains(&b.content_hash));
        inner.recipes.retain(|r| !hashes.contains(&r.bundle_hash));
        hashes
    }

    /// Whether a session with `token` is stored (expired or not).
    pub fn has_session(&self, token: &str) -> bool {
        let digest = session_digest(token);
        self.inner
            .lock()
            .unwrap()
            .sessions
            .iter()
            .any(|s| s.token == digest)
    }
}

#[async_trait]
impl Storage for MockStorage {
    async fn create_account(&self, account: account::ActiveModel) -> Result<(), InsertError> {
        self.check_insert("create_account")?;
        let model = account_model(account);
        let mut inner = self.inner.lock().unwrap();
        if inner
            .accounts
            .iter()
            .any(|a| a.usr_id == model.usr_id || a.username == model.username)
        {
            return Err(InsertError::Duplicate("accounts".into()));
        }
        inner.accounts.push(model);
        Ok(())
    }

    async fn account_by_username(&self, username: &str) -> Result<Option<account::Model>, DbErr> {
        self.check("account_by_username")?;
        Ok(self
            .inner
            .lock()
            .unwrap()
            .accounts
            .iter()
            .find(|a| a.username == username)
            .cloned())
    }

    async fn account_by_usr_id(&self, usr_id: &str) -> Result<Option<account::Model>, DbErr> {
        self.check("account_by_usr_id")?;
        Ok(self
            .inner
            .lock()
            .unwrap()
            .accounts
            .iter()
            .find(|a| a.usr_id == usr_id)
            .cloned())
    }

    async fn create_challenge(&self, challenge: challenge::ActiveModel) -> Result<(), DbErr> {
        self.check("create_challenge")?;
        let model = challenge::Model {
            nonce: taken(challenge.nonce),
            usr_id: taken(challenge.usr_id),
            created_at: taken(challenge.created_at),
            expires_at: taken(challenge.expires_at),
        };
        self.inner.lock().unwrap().challenges.push(model);
        Ok(())
    }

    async fn take_challenge(&self, nonce: &str) -> Result<Option<challenge::Model>, DbErr> {
        self.check("take_challenge")?;
        // Find-and-remove under one lock: atomic, like the SQL `DELETE … RETURNING`.
        let mut inner = self.inner.lock().unwrap();
        Ok(inner
            .challenges
            .iter()
            .position(|c| c.nonce == nonce)
            .map(|pos| inner.challenges.remove(pos)))
    }

    async fn create_session(&self, session: session::ActiveModel) -> Result<(), DbErr> {
        self.check("create_session")?;
        let mut inner = self.inner.lock().unwrap();
        inner.sessions.push(session_model(session));
        Ok(())
    }

    async fn valid_session(&self, token: &str) -> Result<Option<session::Model>, DbErr> {
        self.check("valid_session")?;
        Ok(self.inner.lock().unwrap().live_session(token))
    }

    async fn delete_session(&self, token: &str) -> Result<(), DbErr> {
        self.check("delete_session")?;
        let digest = session_digest(token);
        self.inner
            .lock()
            .unwrap()
            .sessions
            .retain(|s| s.token != digest);
        Ok(())
    }

    async fn delete_sessions_for(&self, usr_id: &str) -> Result<u64, DbErr> {
        self.check("delete_sessions_for")?;
        let mut inner = self.inner.lock().unwrap();
        let before = inner.sessions.len();
        inner.sessions.retain(|s| s.usr_id != usr_id);
        Ok((before - inner.sessions.len()) as u64)
    }

    async fn sessions_for(&self, usr_id: &str) -> Result<Vec<session::Model>, DbErr> {
        self.check("sessions_for")?;
        let now = now();
        let mut live: Vec<session::Model> = (self.inner.lock().unwrap().sessions.iter())
            .filter(|s| s.usr_id == usr_id && s.expires_at > now)
            .cloned()
            .collect();
        live.sort_by(|a, b| (b.created_at, &a.token).cmp(&(a.created_at, &b.token)));
        Ok(live)
    }

    async fn purge_expired(&self, now: i64) -> Result<PurgeCounts, DbErr> {
        self.check("purge_expired")?;
        let mut inner = self.inner.lock().unwrap();
        inner.purges += 1;
        let (sessions, challenges) = (inner.sessions.len(), inner.challenges.len());
        inner.sessions.retain(|s| s.expires_at > now);
        inner.challenges.retain(|c| c.expires_at > now);
        inner.oidc.purge(now);
        Ok(PurgeCounts {
            sessions: (sessions - inner.sessions.len()) as u64,
            challenges: (challenges - inner.challenges.len()) as u64,
        })
    }

    async fn insert_bundle(
        &self,
        bundle: bundle::ActiveModel,
        index_rows: Vec<recipe_index::ActiveModel>,
        quota: &Quota,
    ) -> Result<(), BundleInsertError> {
        self.check_insert("insert_bundle")?;
        let model = bundle::Model {
            content_hash: taken(bundle.content_hash),
            doc_id: taken(bundle.doc_id),
            revision: taken(bundle.revision),
            kind: taken(bundle.kind),
            format_version: taken(bundle.format_version),
            raw: taken(bundle.raw),
            size_bytes: taken(bundle.size_bytes),
            published_by: taken(bundle.published_by),
            published_at: taken(bundle.published_at),
            endorsed_at: taken(bundle.endorsed_at),
        };
        // One lock covers the check and the insert, as the row lock does in
        // PostgreSQL, so racing inserts are checked one after another.
        let mut inner = self.inner.lock().unwrap();
        let total = inner.bundles.iter().map(|b| b.size_bytes as u64).sum();
        quota.check(
            usage_of(&inner.bundles, &model.published_by),
            Some(total),
            model.size_bytes as u64,
        )?;
        // Mirror the schema's PRIMARY KEY and UNIQUE (doc_id, revision).
        if inner.bundles.iter().any(|b| {
            b.content_hash == model.content_hash
                || (b.doc_id == model.doc_id && b.revision == model.revision)
        }) {
            return Err(InsertError::Duplicate("bundles".into()).into());
        }
        inner.bundles.push(model);
        for row in index_rows {
            inner.next_id += 1;
            let id = inner.next_id;
            inner.recipes.push(recipe_index::Model {
                id,
                bundle_hash: taken(row.bundle_hash),
                doc_id: taken(row.doc_id),
                recipe_id: taken(row.recipe_id),
                recipe_revision: taken(row.recipe_revision),
                title: taken(row.title),
                language: taken(row.language),
                summary: taken(row.summary),
                authors: taken(row.authors),
                tags: taken(row.tags),
                cuisine: taken(row.cuisine),
                course: taken(row.course),
                diet: taken(row.diet),
                allergens: taken(row.allergens),
                ingredient_codes: taken(row.ingredient_codes),
                license: taken(row.license),
                created_at: taken(row.created_at),
                modified_at: taken(row.modified_at),
                search_text: taken(row.search_text),
            });
        }
        Ok(())
    }

    async fn account_usage(&self, usr_id: &str) -> Result<Usage, DbErr> {
        self.check("account_usage")?;
        Ok(usage_of(&self.inner.lock().unwrap().bundles, usr_id))
    }

    async fn unpublish(
        &self,
        usr_id: &str,
        doc_id: &str,
        revision: Option<&str>,
    ) -> Result<Unpublish, DbErr> {
        self.check("unpublish")?;
        let mut inner = self.inner.lock().unwrap();
        let matches =
            |b: &bundle::Model| b.doc_id == doc_id && revision.is_none_or(|r| b.revision == r);
        let rows: Vec<(String, i64)> = (inner.bundles.iter().filter(|b| matches(b)))
            .map(|b| (b.published_by.clone(), b.size_bytes))
            .collect();
        let outcome = unpublish_outcome(&rows, usr_id);
        if let Unpublish::Removed(_) = outcome {
            Self::remove_bundles(&mut inner, |b| matches(b) && b.published_by == usr_id);
        }
        Ok(outcome)
    }

    /// Removes the account and, as the schema's cascades do, its sessions,
    /// challenges, bundles, and their index rows; its reports and
    /// suggestions stay, with no author, and its suspension and audit rows
    /// stay as they are.
    async fn delete_account(&self, usr_id: &str) -> Result<Option<Usage>, DbErr> {
        self.check("delete_account")?;
        let mut inner = self.inner.lock().unwrap();
        if !inner.accounts.iter().any(|a| a.usr_id == usr_id) {
            return Ok(None);
        }
        let removed = usage_of(&inner.bundles, usr_id);
        inner.accounts.retain(|a| a.usr_id != usr_id);
        inner.sign_ins.remove(usr_id);
        cascade(&mut inner);
        inner.sessions.retain(|s| s.usr_id != usr_id);
        inner.challenges.retain(|c| c.usr_id != usr_id);
        Self::remove_bundles(&mut inner, |b| b.published_by == usr_id);
        super::suggestions::orphan(&mut inner, usr_id);
        Ok(Some(removed))
    }

    async fn bundle_latest(&self, doc_id: &str) -> Result<Option<bundle::Model>, DbErr> {
        self.check("bundle_latest")?;
        Ok(self.inner.lock().unwrap().latest(doc_id).cloned())
    }

    async fn bundle_exact(
        &self,
        doc_id: &str,
        revision: &str,
    ) -> Result<Option<bundle::Model>, DbErr> {
        self.check("bundle_exact")?;
        Ok(self
            .inner
            .lock()
            .unwrap()
            .bundles
            .iter()
            .find(|b| b.doc_id == doc_id && b.revision == revision)
            .cloned())
    }

    async fn bundle_published(&self, doc_id: &str, revision: Option<&str>) -> Result<bool, DbErr> {
        self.check("bundle_published")?;
        Ok((self.inner.lock().unwrap().bundles.iter())
            .any(|b| b.doc_id == doc_id && revision.is_none_or(|r| b.revision == r)))
    }

    async fn browse(&self, limit: u64, offset: u64) -> Result<Vec<recipe_index::Model>, DbErr> {
        self.check("browse")?;
        Ok(self.inner.lock().unwrap().listed(limit, offset))
    }

    /// Records the query and lists as [`Storage::browse`] does, unfiltered
    /// (the SQL matches).
    async fn search(&self, query: &SearchQuery) -> Result<Vec<recipe_index::Model>, DbErr> {
        self.check("search")?;
        let mut inner = self.inner.lock().unwrap();
        inner.searches.push(query.clone());
        Ok(inner.listed(query.limit, query.offset))
    }
}
