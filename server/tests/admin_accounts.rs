//! The administrators' account list over the real router: what it says of
//! each account, how a sign-in is recorded, and who is refused.

mod common;
mod tour;

use common::{Fault, Harness, now};
use crisp_server::db::account;
use crisp_server::moderation::accounts::{AccountList, AccountSummary};
use kynos::http::StatusCode;
use serde_json::json;
use tour::moderation::{admin_config, admin_key, get, post, post_empty};
use tour::support::device::Agent;
use tour::support::{World, key, oidc_config};

/// The accounts `path` lists to `admin`.
async fn list(h: &Harness, admin: &str, path: &str) -> Vec<AccountSummary> {
    let response = get(h, admin, path).await;
    response.assert_status(StatusCode::OK);
    response.json::<AccountList>().accounts
}

/// The usernames of `accounts`, in order.
fn names(accounts: &[AccountSummary]) -> Vec<&str> {
    accounts.iter().map(|a| a.username.as_str()).collect()
}

/// A stored account nobody has signed in to.
fn put_account(h: &Harness, username: &str) {
    (h.storage.inner.lock().unwrap().accounts).push(account::Model {
        usr_id: format!("usr1{username}"),
        username: username.to_owned(),
        display_name: String::new(),
        ed25519_pk: Vec::new(),
        ml_dsa_65_pk: Vec::new(),
        signed_profile: Vec::new(),
        created_at: 1,
    });
}

#[tokio::test]
async fn an_administrator_sees_each_account_with_its_sign_in_and_suspension() {
    let h = Harness::with_config(admin_config());
    let before = now();
    let admin = h.register_and_login(&admin_key(), "admin").await;
    let cook = h.register_and_login(&key(1), "cook").await;
    put_account(&h, "absent");

    let accounts = list(&h, &admin, "/admin/accounts").await;
    assert_eq!(names(&accounts), ["absent", "admin", "cook"]);
    assert_eq!(accounts[0].last_sign_in_at, None);
    assert_eq!(accounts[2].usr_id, key(1).user_id().unwrap().0);
    assert!((before..=now()).contains(&accounts[2].last_sign_in_at.unwrap()));
    assert_eq!(
        (&accounts[2].login, &accounts[2].suspension),
        (&None, &None)
    );

    let path = format!("/admin/accounts/{}", accounts[2].usr_id);
    let suspended = post(
        &h,
        &admin,
        &format!("{path}/suspend"),
        &json!({ "reason": "harassment" }),
    )
    .await;
    suspended.assert_status(StatusCode::OK);
    get(&h, &cook, "/account/usage")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    let suspension = list(&h, &admin, "/admin/accounts").await[2]
        .suspension
        .clone();
    let suspension = suspension.expect("suspended");
    assert_eq!(suspension.reason.as_str(), "harassment");
    assert!((before..=now()).contains(&suspension.since));
    post_empty(&h, &admin, &format!("{path}/unsuspend"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    let accounts = list(&h, &admin, "/admin/accounts").await;
    assert_eq!(accounts[2].suspension, None);
    h.client.assert_conformance();
}

#[tokio::test]
async fn the_list_is_read_in_pages() {
    let h = Harness::with_config(admin_config());
    let admin = h.register_and_login(&admin_key(), "admin").await;
    for n in 0..60 {
        put_account(&h, &format!("cook{n:02}"));
    }
    let first = list(&h, &admin, "/admin/accounts").await;
    assert_eq!(first.len(), 50);
    let page = list(&h, &admin, "/admin/accounts?limit=2&offset=59").await;
    assert_eq!(names(&page), ["cook58", "cook59"]);
}

#[tokio::test]
async fn a_sign_in_stands_when_its_time_cannot_be_recorded() {
    let h = Harness::with_config(admin_config());
    h.storage.inject("record_sign_in", Fault::Db);
    let admin = h.register_and_login(&admin_key(), "admin").await;
    let accounts = list(&h, &admin, "/admin/accounts").await;
    assert_eq!(accounts[0].last_sign_in_at, None);
}

#[tokio::test]
async fn accounts_of_one_provider_user_stand_together_and_agents_do_not_count() {
    let mut config = oidc_config();
    let admins = &mut config.moderation.admins;
    admins.insert(admin_key().user_id().unwrap().0);
    let world = World::with_config(config);
    let before = now();
    let owner = admin_key();
    let admin = world.sign_up(&owner, "admin", "boss", None).await;
    world.sign_up(&key(2), "ann", "ada", None).await;
    world.sign_up(&key(3), "bob", "bob", None).await;
    world.sign_up(&key(4), "zoe", "ada", None).await;

    let h = &world.harness;
    let accounts = list(h, &admin, "/admin/accounts").await;
    assert_eq!(names(&accounts), ["admin", "ann", "zoe", "bob"]);
    assert_eq!(accounts[1].login, accounts[2].login);
    assert_eq!(accounts[1].login.as_ref().unwrap().subject, "ada");
    assert!(accounts[3].last_sign_in_at.unwrap() >= before);

    // An agent of the administrator is no administrator, and its sign-in is
    // not its owner's.
    h.storage.inner.lock().unwrap().sign_ins.clear();
    let agent = Agent::new(&owner, "admin", 9);
    let agent = agent.approved(&world, &admin).await;
    get(h, &agent, "/admin/accounts")
        .await
        .assert_status(StatusCode::FORBIDDEN);
    let accounts = list(h, &admin, "/admin/accounts").await;
    assert_eq!(accounts[0].last_sign_in_at, None);
}
