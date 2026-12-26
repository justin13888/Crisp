//! The accounts of the server as its administrators see them: who each is
//! at the sign-in provider, when they last signed in, and whether they are
//! suspended.

use async_trait::async_trait;
use sea_orm::{ConnectionTrait, DbErr, QueryResult};

use super::PgStorage;
use super::oidc::statement;

/// The user of an OpenID Connect provider an account is linked to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderLogin {
    /// The provider's issuer URL.
    pub issuer: String,
    /// The user's id there.
    pub sub: String,
}

/// Why and since when an account is suspended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuspendedFor {
    /// The reason category.
    pub reason: String,
    /// When it was suspended (epoch seconds).
    pub since: i64,
}

/// An account in the administrators' list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedAccount {
    /// The `usr…` id.
    pub usr_id: String,
    /// The username.
    pub username: String,
    /// When its owner last signed in (epoch seconds), if that is on record.
    pub signed_in_at: Option<i64>,
    /// The provider user it is linked to, if any.
    pub login: Option<ProviderLogin>,
    /// Its suspension, if it is suspended.
    pub suspension: Option<SuspendedFor>,
}

/// The account-list half of [`Storage`](super::Storage).
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait AccountDirectory: Send + Sync {
    /// Records that the owner of `usr_id` signed in `at`; an earlier time
    /// than the one on record changes nothing.
    async fn record_sign_in(&self, usr_id: &str, at: i64) -> Result<(), DbErr>;
    /// Lists accounts by username, those linked to one provider user
    /// together at the first of their usernames.
    async fn accounts(&self, limit: u64, offset: u64) -> Result<Vec<ListedAccount>, DbErr>;
}

/// The [`ListedAccount`] in `row`.
fn listed(row: &QueryResult) -> Result<ListedAccount, DbErr> {
    let issuer: Option<String> = row.try_get("", "issuer")?;
    let sub: Option<String> = row.try_get("", "sub")?;
    let reason: Option<String> = row.try_get("", "reason")?;
    let since: Option<i64> = row.try_get("", "since")?;
    Ok(ListedAccount {
        usr_id: row.try_get("", "usr_id")?,
        username: row.try_get("", "username")?,
        signed_in_at: row.try_get("", "signed_in_at")?,
        login: (issuer.zip(sub)).map(|(issuer, sub)| ProviderLogin { issuer, sub }),
        suspension: (reason.zip(since)).map(|(reason, since)| SuspendedFor { reason, since }),
    })
}

#[async_trait]
impl AccountDirectory for PgStorage {
    #[tracing::instrument(level = "debug", skip(self))]
    async fn record_sign_in(&self, usr_id: &str, at: i64) -> Result<(), DbErr> {
        // Two sign-ins may be recorded out of order, or by replicas whose
        // clocks differ.
        let sql = "INSERT INTO sign_ins AS s (usr_id, signed_in_at) VALUES ($1, $2) \
                   ON CONFLICT (usr_id) DO UPDATE \
                   SET signed_in_at = GREATEST(s.signed_in_at, EXCLUDED.signed_in_at)";
        let values = [usr_id.into(), at.into()];
        self.db.execute_raw(statement(sql, values)).await?;
        Ok(())
    }

    #[tracing::instrument(level = "debug", skip(self))]
    async fn accounts(&self, limit: u64, offset: u64) -> Result<Vec<ListedAccount>, DbErr> {
        // Usernames are unique, so the first one of a login names its group.
        // An account linked to none is a group of its own.
        let sql = "SELECT a.usr_id, a.username, s.signed_in_at, i.issuer, i.sub, \
                          p.reason, p.created_at AS since \
                   FROM accounts a \
                   LEFT JOIN sign_ins s ON s.usr_id = a.usr_id \
                   LEFT JOIN oidc_identities i ON i.usr_id = a.usr_id \
                   LEFT JOIN suspensions p ON p.usr_id = a.usr_id \
                   ORDER BY MIN(a.username) OVER ( \
                       PARTITION BY i.issuer, i.sub, \
                           CASE WHEN i.usr_id IS NULL THEN a.usr_id END \
                   ), a.username \
                   LIMIT $1 OFFSET $2";
        let bound = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let values = [bound(limit).into(), bound(offset).into()];
        let rows = self.db.query_all_raw(statement(sql, values)).await?;
        rows.iter().map(listed).collect()
    }
}
