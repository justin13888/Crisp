//! What OpenID Connect sign-in remembers, over real PostgreSQL, gated on
//! `CRISP_TEST_DATABASE_URL` like `tests/postgres.rs`: single use across
//! replicas, linking, and a logout winning at every stage of a sign-in.

mod common;
#[allow(dead_code)] // No session here comes from a key-only login.
mod pg;

use common::now;
use crisp_server::db::{account, session};
use crisp_server::storage::{
    InsertError, LinkError, LinkedSession, LinkedSubject, LogoutScope, NewCode, NewLogin,
    NewLogout, OidcStore, PgStorage, Storage, Validity,
};
use crisp_server::util::random_token;
use pg::{connect, fresh_identity};
use sea_orm::ActiveValue::Set;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

/// One test's store and names of its own, so tests share a database.
struct Fixture {
    db: DatabaseConnection,
    storage: PgStorage,
    /// An issuer no other test uses.
    issuer: String,
}

impl Fixture {
    /// A fixture, or `None` to skip.
    async fn start(test: &str) -> Option<Self> {
        let db = connect(test).await?;
        Some(Self {
            storage: PgStorage::new(db.clone()),
            db,
            issuer: format!("https://{}.example", random_token()),
        })
    }

    fn subject(&self, sub: &str, sid: Option<&str>) -> LinkedSubject {
        LinkedSubject {
            issuer: self.issuer.clone(),
            sub: sub.to_owned(),
            sid: sid.map(str::to_owned),
        }
    }

    /// Starts and returns from a login; its place in the order.
    async fn login(&self) -> i64 {
        let login = new_login(now() + 60);
        self.storage.begin_login(login.clone()).await.unwrap();
        let started = self.storage.take_login(&login.state).await.unwrap();
        started.expect("the login is there").seq
    }

    /// Issues a code for a login at `seq`, or `None` if a logout covers it.
    async fn code(&self, subject: &LinkedSubject, login_seq: i64) -> Option<String> {
        let code = random_token();
        let issued = self.storage.issue_code(NewCode {
            code: code.clone(),
            challenge: "challenge".to_owned(),
            subject: subject.clone(),
            login_seq,
            expires_at: now() + 60,
        });
        issued.await.unwrap().then_some(code)
    }

    /// Registers a fresh account for a fresh login by `subject`.
    async fn account(&self, subject: &LinkedSubject) -> String {
        let code = self.code(subject, self.login().await).await.expect("code");
        let (usr_id, row) = account_row();
        let created = self.storage.create_linked_account(row, &code).await;
        created.expect("the account is created");
        usr_id
    }

    /// Redeems `code` for a session of `usr_id`; its token on success.
    async fn redeem(&self, usr_id: &str, code: &str) -> Result<String, LinkedSession> {
        let token = random_token();
        let row = session_row(&token, usr_id);
        match self.storage.create_linked_session(row, code).await.unwrap() {
            LinkedSession::Created => Ok(token),
            refused => Err(refused),
        }
    }

    /// Signs `usr_id` in as `subject`, returning the session token.
    async fn sign_in(&self, usr_id: &str, subject: &LinkedSubject) -> String {
        let code = self.code(subject, self.login().await).await.expect("code");
        self.redeem(usr_id, &code).await.expect("a session")
    }

    async fn is_live(&self, token: &str) -> bool {
        let found = self.storage.valid_linked_session(token, from(&self.issuer));
        let found = found.await;
        found.unwrap().is_some()
    }

    async fn logout(&self, sub: Option<&str>, sid: Option<&str>) -> Option<u64> {
        self.storage
            .record_logout(self.new_logout(&random_token(), sub, sid))
            .await
            .unwrap()
    }

    fn new_logout(&self, jti: &str, sub: Option<&str>, sid: Option<&str>) -> NewLogout {
        NewLogout {
            issuer: self.issuer.clone(),
            jti: jti.to_owned(),
            scope: LogoutScope {
                sub: sub.map(str::to_owned),
                sid: sid.map(str::to_owned),
            },
            expires_at: now() + 60,
        }
    }

    /// How many rows of `table` satisfy `condition`.
    async fn count(&self, table: &str, condition: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) AS n FROM {table} WHERE {condition}");
        let statement = Statement::from_string(DbBackend::Postgres, sql);
        let row = self.db.query_one_raw(statement).await.unwrap().unwrap();
        row.try_get("", "n").unwrap()
    }
}

/// Sessions of `issuer`, with no device approval counting.
fn from(issuer: &str) -> Validity<'_> {
    Validity {
        issuer,
        signed_in_after: i64::MAX,
    }
}

fn new_login(expires_at: i64) -> NewLogin {
    NewLogin {
        state: random_token(),
        nonce: "nonce".to_owned(),
        pkce_verifier: "verifier".to_owned(),
        return_to: "https://crisp.example/settings".to_owned(),
        challenge: "challenge".to_owned(),
        expires_at,
    }
}

/// A fresh account row and its id.
fn account_row() -> (String, account::ActiveModel) {
    let (key, username) = fresh_identity();
    let keyset = key.public_keyset();
    let usr_id = key.user_id().unwrap().0;
    let row = account::ActiveModel {
        usr_id: Set(usr_id.clone()),
        username: Set(username),
        display_name: Set("PG".to_owned()),
        ed25519_pk: Set(keyset.ed25519),
        ml_dsa_65_pk: Set(keyset.ml_dsa_65),
        signed_profile: Set(vec![1]),
        created_at: Set(now()),
    };
    (usr_id, row)
}

fn session_row(token: &str, usr_id: &str) -> session::ActiveModel {
    session::ActiveModel {
        token: Set(token.to_owned()),
        usr_id: Set(usr_id.to_owned()),
        created_at: Set(now()),
        expires_at: Set(now() + 60),
    }
}

#[tokio::test]
async fn a_login_is_taken_once_and_not_after_it_expires() {
    let Some(fixture) = Fixture::start("oidc_login_once").await else {
        return;
    };
    let storage = &fixture.storage;
    let login = new_login(now() + 60);
    storage.begin_login(login.clone()).await.unwrap();
    // The state is a bearer secret: only its digest is at rest.
    let raw = format!("state = '{}'", login.state);
    assert_eq!(fixture.count("oidc_logins", &raw).await, 0);
    let (one, two) = tokio::join!(
        storage.take_login(&login.state),
        storage.take_login(&login.state)
    );
    let taken: Vec<_> = [one.unwrap(), two.unwrap()].into_iter().flatten().collect();
    assert_eq!(taken.len(), 1, "one replica gets the login");
    assert_eq!(taken[0].nonce, login.nonce);
    assert_eq!(taken[0].pkce_verifier, login.pkce_verifier);
    assert_eq!(taken[0].return_to, login.return_to);
    assert_eq!(taken[0].challenge, login.challenge);

    let expired = new_login(now());
    storage.begin_login(expired.clone()).await.unwrap();
    assert!(storage.take_login(&expired.state).await.unwrap().is_none());
}

#[tokio::test]
async fn a_code_registers_and_then_signs_in_exactly_once() {
    let Some(fixture) = Fixture::start("oidc_code_once").await else {
        return;
    };
    let ada = fixture.subject("ada", Some("s1"));
    let code = fixture.code(&ada, fixture.login().await).await.unwrap();
    let found = fixture.storage.sign_in_code(&code).await.unwrap().unwrap();
    assert_eq!(
        (found.subject, found.challenge.as_str()),
        (ada, "challenge")
    );

    let (usr_id, row) = account_row();
    let storage = &fixture.storage;
    let created = storage.create_linked_account(row.clone(), &code).await;
    created.unwrap();
    // A taken key is a duplicate, and an unknown code creates nothing.
    assert!(matches!(
        storage.create_linked_account(row, &code).await,
        Err(LinkError::Insert(InsertError::Duplicate(_)))
    ));
    let (stranger, row) = account_row();
    assert!(matches!(
        storage.create_linked_account(row, "unknown").await,
        Err(LinkError::CodeGone)
    ));
    let missing = fixture.storage.account_by_usr_id(&stranger).await.unwrap();
    assert!(missing.is_none());

    let (one, two) = tokio::join!(
        fixture.redeem(&usr_id, &code),
        fixture.redeem(&usr_id, &code)
    );
    let tokens: Vec<_> = [one, two].into_iter().filter_map(Result::ok).collect();
    assert_eq!(tokens.len(), 1, "one replica redeems the code");
    assert!(fixture.is_live(&tokens[0]).await);
    assert!(fixture.storage.sign_in_code(&code).await.unwrap().is_none());
}

#[tokio::test]
async fn an_account_belongs_to_one_subject_and_a_subject_to_many_accounts() {
    let Some(fixture) = Fixture::start("oidc_linking").await else {
        return;
    };
    let (ada, bob) = (fixture.subject("ada", None), fixture.subject("bob", None));
    let first = fixture.account(&ada).await;
    let second = fixture.account(&ada).await;
    for usr_id in [&first, &second] {
        let token = fixture.sign_in(usr_id, &ada).await;
        assert!(fixture.is_live(&token).await);
    }
    let code = fixture.code(&bob, fixture.login().await).await.unwrap();
    assert_eq!(
        fixture.redeem(&first, &code).await,
        Err(LinkedSession::LinkedElsewhere)
    );
    // The refusal spent nothing: the code still signs Bob's own key in.
    let (unlinked, row) = account_row();
    fixture.storage.create_account(row).await.unwrap();
    assert!(fixture.redeem(&unlinked, &code).await.is_ok());
    let code = fixture.code(&ada, fixture.login().await).await.unwrap();
    assert_eq!(
        fixture.redeem(&unlinked, &code).await,
        Err(LinkedSession::LinkedElsewhere),
        "the first sign-in linked the key"
    );

    // Deleting the account forgets the link and the sessions.
    fixture.storage.delete_account(&unlinked).await.unwrap();
    let link = format!("usr_id = '{unlinked}'");
    assert_eq!(fixture.count("oidc_identities", &link).await, 0);
    let issuer = format!("issuer = '{}'", fixture.issuer);
    assert_eq!(fixture.count("oidc_sessions", &issuer).await, 2);
}

#[tokio::test]
async fn only_sessions_from_the_issuer_authenticate() {
    let Some(fixture) = Fixture::start("oidc_issuer_sessions").await else {
        return;
    };
    let ada = fixture.subject("ada", None);
    let usr_id = fixture.account(&ada).await;
    let token = fixture.sign_in(&usr_id, &ada).await;
    let storage = &fixture.storage;
    let elsewhere = storage.valid_linked_session(&token, from("https://other.example"));
    assert!(elsewhere.await.unwrap().is_none());

    let key_only = random_token();
    storage
        .create_session(session_row(&key_only, &usr_id))
        .await
        .unwrap();
    assert!(storage.valid_session(&key_only).await.unwrap().is_some());
    assert!(!fixture.is_live(&key_only).await);
}

#[tokio::test]
async fn a_logout_ends_sessions_by_sid_or_by_sub() {
    let Some(fixture) = Fixture::start("oidc_logout_sessions").await else {
        return;
    };
    let laptop = fixture.subject("ada", Some("laptop"));
    let phone = fixture.subject("ada", Some("phone"));
    let bob = fixture.subject("bob", Some("desk"));
    let ada_account = fixture.account(&laptop).await;
    let bob_account = fixture.account(&bob).await;
    let tokens = [
        fixture.sign_in(&ada_account, &laptop).await,
        fixture.sign_in(&ada_account, &phone).await,
        fixture.sign_in(&bob_account, &bob).await,
    ];
    let live = || async {
        let mut live = Vec::new();
        for token in &tokens {
            live.push(fixture.is_live(token).await);
        }
        live
    };
    assert_eq!(fixture.logout(Some("ada"), Some("laptop")).await, Some(1));
    assert_eq!(live().await, [false, true, true]);
    assert_eq!(fixture.logout(None, Some("nowhere")).await, Some(0));
    assert_eq!(fixture.logout(Some("ada"), None).await, Some(1));
    assert_eq!(live().await, [false, false, true]);
    assert_eq!(fixture.logout(None, Some("desk")).await, Some(1));
    assert_eq!(live().await, [false; 3]);
}

#[tokio::test]
async fn a_replayed_logout_is_refused_once_accepted() {
    let Some(fixture) = Fixture::start("oidc_logout_replay").await else {
        return;
    };
    let logout = fixture.new_logout("jti", Some("ada"), None);
    let storage = &fixture.storage;
    let (one, two) = tokio::join!(
        storage.record_logout(logout.clone()),
        storage.record_logout(logout.clone())
    );
    let mut outcomes = [one.unwrap(), two.unwrap()];
    outcomes.sort();
    assert_eq!(outcomes, [None, Some(0)]);
    // The id is unique per issuer.
    let elsewhere = NewLogout {
        issuer: format!("{}/other", fixture.issuer),
        ..logout
    };
    assert_eq!(storage.record_logout(elsewhere).await.unwrap(), Some(0));
}

#[tokio::test]
async fn a_logout_wins_at_every_stage_of_a_sign_in() {
    let Some(fixture) = Fixture::start("oidc_logout_races").await else {
        return;
    };
    let ada = fixture.subject("ada", Some("s1"));
    let usr_id = fixture.account(&ada).await;

    // While the browser is at the provider.
    let before = fixture.login().await;
    fixture.logout(Some("ada"), None).await;
    assert_eq!(fixture.code(&ada, before).await, None);
    // The user signs in again afterwards.
    let after = fixture.login().await;
    let code = fixture.code(&ada, after).await.expect("a newer login");

    // Between the callback and the redemption.
    fixture.logout(None, Some("s1")).await;
    assert_eq!(
        fixture.redeem(&usr_id, &code).await,
        Err(LinkedSession::CodeGone)
    );
    let (_, row) = account_row();
    let registered = fixture.storage.create_linked_account(row, &code).await;
    assert!(matches!(registered, Err(LinkError::CodeGone)));

    // That provider session is over for good; a new one is not.
    let login = fixture.login().await;
    assert_eq!(fixture.code(&ada, login).await, None);
    let fresh = fixture.subject("ada", Some("s2"));
    assert!(fixture.code(&fresh, login).await.is_some());
    // A user-wide logout covers sign-ins whose session is unnamed too.
    let login = fixture.login().await;
    fixture.logout(Some("ada"), Some("s9")).await;
    let unnamed = fixture.subject("ada", None);
    assert_eq!(fixture.code(&unnamed, login).await, None);
}

#[tokio::test]
async fn concurrent_logouts_and_redemptions_never_leave_a_session() {
    let Some(fixture) = Fixture::start("oidc_logout_concurrent").await else {
        return;
    };
    for round in 0..8 {
        let ada = fixture.subject("ada", Some(&format!("s{round}")));
        let usr_id = fixture.account(&ada).await;
        let code = fixture.code(&ada, fixture.login().await).await.unwrap();
        let sid = ada.sid.clone();
        let (token, _) = tokio::join!(
            fixture.redeem(&usr_id, &code),
            fixture.logout(None, sid.as_deref())
        );
        if let Ok(token) = token {
            assert!(!fixture.is_live(&token).await, "round {round}");
        }
    }
}

#[tokio::test]
async fn the_purge_removes_expired_rows_only() {
    let Some(fixture) = Fixture::start("oidc_purge").await else {
        return;
    };
    let storage = &fixture.storage;
    let (old, new) = (new_login(now() - 1), new_login(now() + 60));
    storage.begin_login(old).await.unwrap();
    storage.begin_login(new.clone()).await.unwrap();
    let mut logout = fixture.new_logout("old", Some("ada"), None);
    logout.expires_at = now() - 1;
    storage.record_logout(logout).await.unwrap();
    fixture.logout(Some("ada"), None).await;
    storage.purge_expired(now()).await.unwrap();

    let expired = format!("expires_at <= {}", now() - 1);
    assert_eq!(fixture.count("oidc_logins", &expired).await, 0);
    assert!(storage.take_login(&new.state).await.unwrap().is_some());
    let issuer = format!("issuer = '{}'", fixture.issuer);
    assert_eq!(fixture.count("oidc_logouts", &issuer).await, 1);
}
