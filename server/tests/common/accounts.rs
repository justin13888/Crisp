//! [`MockStorage`]'s account-list half, over the same accounts, provider
//! links, and suspensions.

use async_trait::async_trait;
use crisp_server::storage::{AccountDirectory, ListedAccount, ProviderLogin, SuspendedFor};
use sea_orm::DbErr;

use super::mock::MockStorage;

#[async_trait]
impl AccountDirectory for MockStorage {
    async fn record_sign_in(&self, usr_id: &str, at: i64) -> Result<(), DbErr> {
        self.check("record_sign_in")?;
        let mut inner = self.inner.lock().unwrap();
        let last = inner.sign_ins.entry(usr_id.to_owned()).or_insert(at);
        *last = at.max(*last);
        Ok(())
    }

    async fn accounts(&self, limit: u64, offset: u64) -> Result<Vec<ListedAccount>, DbErr> {
        self.check("accounts")?;
        let inner = self.inner.lock().unwrap();
        let login = |usr_id: &str| {
            let linked = inner.oidc.identities.iter().find(|(id, ..)| id == usr_id);
            linked.map(|(_, subject, _)| ProviderLogin {
                issuer: subject.issuer.clone(),
                sub: subject.sub.clone(),
            })
        };
        let suspension = |usr_id: &str| {
            let suspended = inner.suspensions.iter().find(|s| s.usr_id == usr_id);
            suspended.map(|s| SuspendedFor {
                reason: s.reason.clone(),
                since: s.created_at,
            })
        };
        let all: Vec<ListedAccount> = (inner.accounts.iter())
            .map(|a| ListedAccount {
                usr_id: a.usr_id.clone(),
                username: a.username.clone(),
                signed_in_at: inner.sign_ins.get(&a.usr_id).copied(),
                login: login(&a.usr_id),
                suspension: suspension(&a.usr_id),
            })
            .collect();
        let first = |account: &ListedAccount| {
            let same = |other: &&ListedAccount| {
                other.usr_id == account.usr_id
                    || (other.login.is_some() && other.login == account.login)
            };
            let group = all.iter().filter(same);
            group.map(|other| other.username.clone()).min()
        };
        let mut sorted = all.clone();
        sorted.sort_by_key(|account| (first(account), account.username.clone()));
        let page = sorted.into_iter().skip(offset as usize);
        Ok(page.take(limit as usize).collect())
    }
}
