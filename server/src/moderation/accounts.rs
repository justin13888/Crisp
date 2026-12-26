//! The accounts of the server, listed for its administrators, and suspension
//! (`docs/public-server-policy.md` §4.4): an administrator blocks an
//! account's key.
//!
//! A suspended account's sessions and login challenges are deleted at
//! suspension, its agent devices' included, it cannot sign in (403
//! `account_suspended`), not from an approved device either, and its key
//! cannot register again. The suspension is keyed by the `usr…` id, not tied
//! to the account row, so it outlives the account's deletion.

use kynos::prelude::*;
use serde::{Deserialize, Serialize};

use super::{Category, log_action};
use crate::auth::{AccountPath, AdminSession};
use crate::error::{Conflict, Internal, NotFound};
use crate::operation_error;
use crate::search::{DEFAULT_LIMIT, MAX_LIMIT};
use crate::state::Store;
use crate::storage::{ListedAccount, NewSuspension, Suspend};
use crate::util::now_epoch;

/// The user of the server's sign-in provider an account is linked to.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct AccountLogin {
    /// The provider's issuer URL.
    pub issuer: String,
    /// The user's id there (`sub`).
    pub subject: String,
}

/// That an account is suspended.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct AccountSuspension {
    /// Why.
    pub reason: Category,
    /// Since when (epoch seconds).
    pub since: i64,
}

/// An account, as administrators see it.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct AccountSummary {
    /// The `usr…` account id.
    pub usr_id: String,
    /// Its username.
    pub username: String,
    /// When its owner last signed in (epoch seconds), or `null` when no
    /// sign-in is on record. An agent device's own sign-ins do not count.
    pub last_sign_in_at: Option<i64>,
    /// The provider user it is linked to, if any. Accounts with the same one
    /// belong to one person, and each needs suspending.
    pub login: Option<AccountLogin>,
    /// Its suspension, if it is suspended.
    pub suspension: Option<AccountSuspension>,
}

impl TryFrom<ListedAccount> for AccountSummary {
    type Error = Internal;

    fn try_from(account: ListedAccount) -> Result<Self, Internal> {
        let suspension = match account.suspension {
            Some(suspended) => Some(AccountSuspension {
                reason: Category::stored(&suspended.reason)?,
                since: suspended.since,
            }),
            None => None,
        };
        Ok(Self {
            usr_id: account.usr_id,
            username: account.username,
            last_sign_in_at: account.signed_in_at,
            login: account.login.map(|login| AccountLogin {
                issuer: login.issuer,
                subject: login.sub,
            }),
            suspension,
        })
    }
}

/// The `GET /admin/accounts` response body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct AccountList {
    /// The accounts by username, except that those linked to one provider
    /// user stand together, at the first of their usernames.
    pub accounts: Vec<AccountSummary>,
}

/// The pagination of `GET /admin/accounts`.
#[derive(Debug, Default, Schema, QueryParams)]
pub struct AccountQuery {
    /// How many accounts to return (default 50).
    #[schema(minimum = 1, maximum = MAX_LIMIT)]
    pub limit: Option<u64>,
    /// How many accounts to skip (default 0).
    pub offset: Option<u64>,
}

/// The `POST /admin/accounts/{usr_id}/suspend` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct SuspendRequest {
    /// Why the account is suspended.
    pub reason: Category,
    /// Whether to take down, in the same action, every document the account
    /// published (default `false`).
    pub take_down_all: Option<bool>,
}

/// What a suspension did.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct SuspensionView {
    /// The suspended account.
    pub usr_id: String,
    /// Why it was suspended.
    pub reason: Category,
    /// How many of its sessions were ended.
    pub sessions_ended: u64,
    /// The documents taken down with it.
    pub taken_down: Vec<String>,
}

operation_error! {
    /// What `GET /admin/accounts` can fail with.
    pub enum ListAccountsError {}
}

operation_error! {
    /// What `POST /admin/accounts/{usr_id}/suspend` can fail with.
    pub enum SuspendError { NotFound, Conflict }
}

operation_error! {
    /// What `POST /admin/accounts/{usr_id}/unsuspend` can fail with.
    pub enum UnsuspendError { NotFound }
}

/// Lists the server's accounts for administrators, with when each last signed
/// in and whether it is suspended.
///
/// A suspension whose account was deleted is not listed.
#[kynos::get("/admin/accounts")]
#[tracing::instrument(level = "debug", skip_all)]
pub async fn list_accounts(
    admin: AdminSession,
    Inject(storage): Inject<Store>,
    Query(query): Query<AccountQuery>,
) -> Result<Json<AccountList>, ListAccountsError> {
    let caller = admin.into_inner();
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = query.offset.unwrap_or(0);
    let rows = storage.accounts(limit, offset).await?;
    tracing::info!(
        actor = %caller.account.usr_id,
        limit,
        offset,
        rows = rows.len(),
        "listed accounts"
    );
    let accounts = rows
        .into_iter()
        .map(AccountSummary::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(AccountList { accounts }))
}

/// Suspends an account, ends its sessions, and, with `take_down_all`, takes
/// down every document it published (each with its own tombstone and audit
/// row).
///
/// Refused 404 for an unknown account and 409 for one already suspended.
#[kynos::post("/admin/accounts/{usr_id}/suspend")]
#[tracing::instrument(level = "info", skip_all, fields(usr_id = %path.usr_id))]
pub async fn suspend(
    admin: AdminSession,
    Inject(storage): Inject<Store>,
    Path(path): Path<AccountPath>,
    Json(request): Json<SuspendRequest>,
) -> Result<Json<SuspensionView>, SuspendError> {
    let caller = admin.into_inner();
    let suspension = NewSuspension {
        actor: caller.account.usr_id,
        usr_id: path.usr_id.clone(),
        reason: request.reason.as_str().to_owned(),
        take_down_all: request.take_down_all.unwrap_or(false),
        at: now_epoch(),
    };
    match storage.suspend(suspension).await? {
        Suspend::Suspended {
            sessions,
            takedowns,
            audit,
        } => {
            audit.iter().for_each(log_action);
            Ok(Json(SuspensionView {
                usr_id: path.usr_id,
                reason: request.reason,
                sessions_ended: sessions,
                taken_down: takedowns.into_iter().map(|t| t.doc_id).collect(),
            }))
        }
        Suspend::Absent => Err(NotFound::new("no account with that id").into()),
        Suspend::AlreadySuspended => Err(Conflict::new("the account is already suspended").into()),
    }
}

/// Lifts an account's suspension: it may sign in again. Documents taken
/// down with it stay down until each takedown is lifted.
///
/// Refused 404 when the account is not suspended.
#[kynos::post("/admin/accounts/{usr_id}/unsuspend")]
#[tracing::instrument(level = "info", skip_all, fields(usr_id = %path.usr_id))]
pub async fn unsuspend(
    admin: AdminSession,
    Inject(storage): Inject<Store>,
    Path(path): Path<AccountPath>,
) -> Result<NoContent, UnsuspendError> {
    let caller = admin.into_inner();
    let lifted = storage
        .unsuspend(&path.usr_id, &caller.account.usr_id, now_epoch())
        .await?;
    match lifted {
        Some(audit) => {
            log_action(&audit);
            Ok(NoContent)
        }
        None => Err(NotFound::new("that account is not suspended").into()),
    }
}
