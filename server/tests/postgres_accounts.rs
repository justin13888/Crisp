//! The administrators' account list over real PostgreSQL, gated on
//! `CRISP_TEST_DATABASE_URL` like `tests/postgres.rs`: its order, its pages,
//! and the recorded sign-in times.

mod common;
#[allow(dead_code)] // No account here signs in through the handlers.
mod pg;

use common::now;
use crisp_server::storage::{
    AccountDirectory, ListedAccount, Moderation, NewSuspension, PgStorage, ProviderLogin, Storage,
    SuspendedFor,
};
use pg::connect;
use sea_orm::{ConnectionTrait, DatabaseConnection};

/// Stores the accounts `{prefix}{name}`, each linked to the provider user
/// beside it, if any.
async fn put_accounts(db: &DatabaseConnection, prefix: &str, accounts: &[(&str, Option<&str>)]) {
    for (name, sub) in accounts {
        let id = format!("{prefix}{name}");
        db.execute_unprepared(&format!(
            "INSERT INTO accounts VALUES ('{id}', '{id}', '', '', '', '', 1)"
        ))
        .await
        .unwrap();
        if let Some(sub) = sub {
            db.execute_unprepared(&format!(
                "INSERT INTO oidc_identities (usr_id, issuer, sub, linked_at) \
                 VALUES ('{id}', 'https://{prefix}.example', '{sub}', 1)"
            ))
            .await
            .unwrap();
        }
    }
}

/// Every account whose username starts with `prefix`, without the prefix.
/// Read in one page: other tests add accounts to this database meanwhile.
async fn listed(storage: &PgStorage, prefix: &str) -> Vec<ListedAccount> {
    let mut all = storage.accounts(u64::MAX, 0).await.unwrap();
    all.retain(|account| account.username.starts_with(prefix));
    for account in &mut all {
        assert_eq!(account.usr_id, account.username);
        account.username.drain(..prefix.len());
    }
    all
}

#[tokio::test]
async fn accounts_are_listed_by_name_with_one_logins_accounts_together() {
    let Some(db) = connect("accounts_are_listed_by_name").await else {
        return;
    };
    let storage = PgStorage::new(db.clone());
    let prefix = format!("list{}", hex::encode(rand::random::<[u8; 6]>()));
    let accounts = [
        ("d", None),
        ("a", None),
        ("e", Some("ada")),
        ("b", Some("ada")),
        ("c", Some("bob")),
    ];
    put_accounts(&db, &prefix, &accounts).await;
    let id = |name: &str| format!("{prefix}{name}");
    let at = now();
    storage.record_sign_in(&id("a"), at).await.unwrap();
    let suspension = NewSuspension {
        actor: "usr1admin".to_owned(),
        usr_id: id("b"),
        reason: "spam".to_owned(),
        take_down_all: false,
        at,
    };
    storage.suspend(suspension).await.unwrap();

    let all = listed(&storage, &prefix).await;
    let names: Vec<&str> = all.iter().map(|a| a.username.as_str()).collect();
    assert_eq!(names, ["a", "b", "e", "c", "d"]);
    assert_eq!((all[0].signed_in_at, &all[0].login), (Some(at), &None));
    let ada = ProviderLogin {
        issuer: format!("https://{prefix}.example"),
        sub: "ada".to_owned(),
    };
    assert_eq!(all[1].login.as_ref(), Some(&ada));
    assert_eq!(all[2].login.as_ref(), Some(&ada));
    let spam = SuspendedFor {
        reason: "spam".to_owned(),
        since: at,
    };
    assert_eq!(all[1].suspension.as_ref(), Some(&spam));
    assert_eq!((all[2].signed_in_at, &all[2].suspension), (None, &None));

    let page = storage.accounts(1, 0).await.unwrap();
    assert_eq!(page.len(), 1);
    assert!(storage.accounts(1, u64::MAX).await.unwrap().is_empty());
}

#[tokio::test]
async fn the_latest_sign_in_is_kept_until_the_account_goes() {
    let Some(db) = connect("the_latest_sign_in_is_kept").await else {
        return;
    };
    let storage = PgStorage::new(db.clone());
    let prefix = format!("seen{}", hex::encode(rand::random::<[u8; 6]>()));
    put_accounts(&db, &prefix, &[("a", None)]).await;
    let id = format!("{prefix}a");
    for (at, kept) in [(20, 20), (30, 30), (10, 30)] {
        storage.record_sign_in(&id, at).await.unwrap();
        let all = listed(&storage, &prefix).await;
        assert_eq!(all[0].signed_in_at, Some(kept));
    }
    storage.delete_account(&id).await.unwrap();
    assert!(storage.record_sign_in(&id, 40).await.is_err());
    assert!(listed(&storage, &prefix).await.is_empty());
}
