//! Agent devices over real PostgreSQL, gated on `CRISP_TEST_DATABASE_URL`
//! like `tests/postgres.rs`: the whole flow across two replicas, and the
//! races an approval, a sign-in, and a removal can run.

mod common;
#[allow(dead_code)] // No session here comes from a key-only login.
mod pg;
#[path = "oidc/support.rs"]
mod support;

use std::sync::Arc;

use common::{Harness, now};
use crisp_core::sign::SecretKeySet;
use crisp_server::db::session;
use crisp_server::storage::{
    DeviceRequest, DeviceSession, DeviceStore, OidcStore, PgStorage, Storage, Validity,
};
use crisp_server::util::random_token;
use kynos::http::StatusCode;
use pg::{connect, fresh_identity};
use sea_orm::ActiveValue::Set;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use serde_json::{Value, json};
use support::device::Agent;
use support::provider::{ISSUER, MockProvider};
use support::{World, oidc_config};

/// One user's account on a server of two replicas.
struct Fixture {
    db: DatabaseConnection,
    storage: PgStorage,
    one: World,
    two: World,
    key: SecretKeySet,
    username: String,
    usr_id: String,
    /// The provider's name for the user, of this run alone.
    sub: String,
    /// A web session.
    owner: String,
}

impl Fixture {
    /// A fixture whose user has signed up, or `None` to skip.
    async fn start(test: &str) -> Option<Self> {
        let db = connect(test).await?;
        let provider = Arc::new(MockProvider::default());
        let browser = Arc::default();
        let replica = || {
            let storage = Arc::new(PgStorage::new(db.clone()));
            let client = support::client(oidc_config(), storage, Arc::clone(&provider));
            World {
                harness: Harness {
                    client,
                    storage: Arc::default(),
                },
                provider: Arc::clone(&provider),
                browser: Arc::clone(&browser),
            }
        };
        let (one, two) = (replica(), replica());
        let (key, username) = fresh_identity();
        let sub = random_token();
        let owner = one.sign_up(&key, &username, &sub, Some(&sub)).await;
        Some(Self {
            storage: PgStorage::new(db.clone()),
            usr_id: key.user_id().unwrap().0,
            db,
            one,
            two,
            key,
            username,
            sub,
            owner,
        })
    }

    fn agent(&self, seed: u8) -> Agent<'_> {
        Agent::new(&self.key, &self.username, seed)
    }

    /// A request of device `id`, as `code`.
    fn request(&self, id: &str, code: &str, expires_at: i64) -> DeviceRequest {
        DeviceRequest {
            usr_id: self.usr_id.clone(),
            id: id.to_owned(),
            name: "laptop".to_owned(),
            code: code.to_owned(),
            expires_at,
        }
    }

    /// Approves the device `id` directly.
    async fn approve(&self, id: &str) {
        let request = self.request(id, "CODE", now() + 60);
        self.storage.request_device(request).await.unwrap();
        let approved = self.storage.approve_device(&self.usr_id, "CODE", id, now());
        assert!(approved.await.unwrap().is_some());
    }

    /// Issues a session to the device `id`; its token if there is one.
    async fn issue(&self, id: &str) -> (DeviceSession, String) {
        let token = random_token();
        let row = session::ActiveModel {
            token: Set(token.clone()),
            usr_id: Set(self.usr_id.clone()),
            created_at: Set(now()),
            expires_at: Set(now() + 60),
        };
        let issued = self.storage.create_device_session(row, id, validity(0));
        (issued.await.unwrap(), token)
    }

    /// Whether `token` is live while approvals count after `after`.
    async fn live_after(&self, token: &str, after: i64) -> Option<Option<String>> {
        let found = self.storage.valid_linked_session(token, validity(after));
        found.await.unwrap().map(|found| found.device)
    }

    async fn sql(&self, sql: &str) -> u64 {
        let statement = Statement::from_string(DbBackend::Postgres, sql);
        let done = self.db.execute_raw(statement).await.unwrap();
        done.rows_affected()
    }
}

fn validity(signed_in_after: i64) -> Validity<'static> {
    Validity {
        issuer: ISSUER,
        signed_in_after,
    }
}

#[tokio::test]
async fn an_approval_and_a_removal_hold_across_replicas() {
    let test = "an_approval_and_a_removal_hold_across_replicas";
    let Some(f) = Fixture::start(test).await else {
        return;
    };
    let agent = f.agent(50);
    let code = agent.code(&f.one).await;
    assert_eq!(agent.code(&f.two).await, code);
    let review = f.two.review(&f.owner, &code).await;
    review.assert_status(StatusCode::OK);
    let approved = f.two.approve(&f.owner, &code, &agent.id()).await;
    approved.assert_status(StatusCode::OK);
    let token = agent.token(&f.one).await;
    let body = agent.body(&f.one).await;
    let first = f.one.post("/auth/devices/login", &body).await;
    first.assert_status(StatusCode::OK);
    let replay = f.two.post("/auth/devices/login", &body).await;
    replay.assert_status(StatusCode::UNAUTHORIZED);

    // The provider's logout ends the web session and not the device's.
    f.one.log_out(None, Some(&f.sub)).await;
    assert!(!f.two.is_live(&f.owner).await);
    assert!(f.two.is_live(&token).await);

    let code = f.two.code(&f.sub, None).await;
    let owner = f.two.token(&f.key, &f.username, &code).await;
    let listed: Value = f.one.devices(&owner).await.json();
    assert_eq!(listed["devices"][0]["id"], json!(agent.id()));
    assert!(listed["devices"][0]["last_used_at"].is_i64());
    let removed = f.two.remove(&owner, &agent.id()).await;
    removed.assert_status(StatusCode::NO_CONTENT);
    assert!(!f.one.is_live(&token).await);
    assert!(f.one.is_live(&owner).await);
    agent.code(&f.one).await;
}

#[tokio::test]
async fn an_approval_counts_from_the_owners_last_sign_in_through_the_provider() {
    let test = "an_approval_counts_from_the_owners_last_sign_in";
    let Some(f) = Fixture::start(test).await else {
        return;
    };
    let agent = f.agent(50);
    let token = agent.approved(&f.one, &f.owner).await;
    let age = |secs| {
        format!(
            "UPDATE oidc_identities SET signed_in_at = {} WHERE usr_id = '{}'",
            now() - secs,
            f.usr_id
        )
    };
    assert_eq!(f.sql(&age(2_592_000 - 60)).await, 1);
    assert!(f.one.is_live(&token).await);
    f.sql(&age(2_592_001)).await;
    assert!(!f.one.is_live(&token).await);
    assert!(f.one.is_live(&f.owner).await, "a web session has its own");
    let refused = agent.sign_in(&f.one).await;
    refused.assert_status(StatusCode::FORBIDDEN);

    let code = f.one.code(&f.sub, None).await;
    f.one.token(&f.key, &f.username, &code).await;
    assert!(f.one.is_live(&token).await);
    agent.token(&f.two).await;
    // An account of another issuer has no approved devices.
    let elsewhere = Validity {
        issuer: "https://other.example",
        signed_in_after: 0,
    };
    let found = f.storage.valid_linked_session(&token, elsewhere).await;
    assert!(found.unwrap().is_none());
}

#[tokio::test]
async fn a_session_names_the_device_it_was_issued_to() {
    let Some(f) = Fixture::start("a_session_names_its_device").await else {
        return;
    };
    f.approve("aa").await;
    let (issued, token) = f.issue("aa").await;
    assert_eq!(issued, DeviceSession::Created);
    let device = Some(Some("aa".to_owned()));
    assert_eq!(f.live_after(&token, 0).await, device);
    assert_eq!(f.live_after(&token, now() + 1).await, None);
    assert_eq!(f.live_after(&f.owner, now() + 1).await, Some(None));
    let (issued, token) = f.issue("bb").await;
    assert_eq!(issued, DeviceSession::Unknown);
    assert_eq!(f.live_after(&token, 0).await, None);
}

#[tokio::test]
async fn racing_requests_share_a_code_and_racing_approvals_spend_it_once() {
    let Some(f) = Fixture::start("racing_device_requests").await else {
        return;
    };
    let (one, two) = tokio::join!(
        f.storage.request_device(f.request("aa", "ONE", now() + 60)),
        f.storage.request_device(f.request("aa", "TWO", now() + 60)),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one, two);
    let code = one.code.as_str();
    let waiting = f.storage.waiting_device(&f.usr_id, "aa").await.unwrap();
    assert_eq!(waiting.as_ref(), Some(&one));
    let found = f.storage.device_request(&f.usr_id, code).await.unwrap();
    assert_eq!(found, Some(two));
    let other = f.storage.approve_device(&f.usr_id, code, "bb", now());
    assert!(other.await.unwrap().is_none(), "the code is another's");
    let approve = || f.storage.approve_device(&f.usr_id, code, "aa", now());
    let (one, two) = tokio::join!(approve(), approve());
    let approved = [one.unwrap(), two.unwrap()].into_iter().flatten().count();
    assert_eq!(approved, 1);

    // An expired request gives way to a new one, and approves nothing.
    let expired = f.request("cc", "OLD", now());
    f.storage.request_device(expired).await.unwrap();
    let waiting = f.storage.waiting_device(&f.usr_id, "cc").await.unwrap();
    assert_eq!(waiting, None);
    let old = f.storage.approve_device(&f.usr_id, "OLD", "cc", now());
    assert!(old.await.unwrap().is_none());
    let fresh = f.request("cc", "NEW", now() + 60);
    let standing = f.storage.request_device(fresh.clone()).await.unwrap();
    assert_eq!(standing, fresh);
}

#[tokio::test]
async fn a_removal_racing_a_sign_in_leaves_no_session() {
    let Some(f) = Fixture::start("a_removal_racing_a_sign_in").await else {
        return;
    };
    for round in 0..8 {
        f.approve("aa").await;
        let ((issued, token), removed) =
            tokio::join!(f.issue("aa"), f.storage.remove_device(&f.usr_id, "aa"));
        let ended = removed.unwrap().expect("it was approved");
        let expected = u64::from(issued == DeviceSession::Created);
        assert_eq!(ended, expected, "round {round}");
        assert_eq!(f.live_after(&token, 0).await, None, "round {round}");
    }
    let gone = f.storage.remove_device(&f.usr_id, "aa").await.unwrap();
    assert_eq!(gone, None);
}

#[tokio::test]
async fn the_purge_and_a_deletion_leave_nothing_behind() {
    let Some(f) = Fixture::start("device_purge_and_deletion").await else {
        return;
    };
    f.approve("aa").await;
    f.issue("aa").await;
    let live = f.request("bb", "LIVE", now() + 60);
    f.storage.request_device(live).await.unwrap();
    let old = f.request("cc", "OLD", now() - 1);
    f.storage.request_device(old).await.unwrap();
    f.storage.purge_expired(now()).await.unwrap();
    let count = |table: &str| {
        let sql = format!(
            "SELECT COUNT(*) AS n FROM {table} WHERE usr_id = '{}'",
            f.usr_id
        );
        let db = f.db.clone();
        async move {
            let statement = Statement::from_string(DbBackend::Postgres, sql);
            let row = db.query_one_raw(statement).await.unwrap().unwrap();
            row.try_get::<i64>("", "n").unwrap()
        }
    };
    let tables = ["device_requests", "devices", "device_sessions"];
    for table in tables {
        assert_eq!(count(table).await, 1, "{table}");
    }
    let deleted = f.storage.delete_account(&f.usr_id).await.unwrap();
    assert!(deleted.is_some());
    for table in tables {
        assert_eq!(count(table).await, 0, "{table}");
    }
}
