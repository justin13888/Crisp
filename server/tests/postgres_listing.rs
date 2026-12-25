//! Browse and search list each document once, by its latest revision. What
//! needs no text or facet match runs over `MockStorage` and PostgreSQL alike,
//! so the two cannot drift apart; the PostgreSQL half is gated on
//! `CRISP_TEST_DATABASE_URL` like `tests/postgres.rs`.

mod common;
mod pg;

use std::sync::Arc;

use common::{
    Harness, MockStorage, RecipeSpec, build_recipe_bundle_with, en_text, now, platform, test_config,
};
use crisp_core::author::{new_identity, open_draft, seal};
use crisp_core::model::book::{BookStructure, Chapter, Entry, Part};
use crisp_core::model::payload::{BundlePayload, Kind};
use crisp_core::model::primitives::Timestamp;
use crisp_core::sign::SecretKeySet;
use crisp_server::db::Migrator;
use crisp_server::search::RecipePage;
use crisp_server::state::App;
use crisp_server::storage::{NewTakedown, PgStorage, Storage, TakeDown};
use kynos::http::StatusCode;
use kynos::test::TestClient;
use pg::{connect, fresh_identity, log_in};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use sea_orm_migration::MigratorTrait;

/// A signed-in author and a cuisine tag no other run uses.
struct Author {
    client: TestClient<App>,
    storage: Arc<dyn Storage>,
    keys: SecretKeySet,
    token: String,
    tag: String,
}

impl Author {
    /// Registers a fresh author with the real router over `storage`.
    async fn over(storage: Arc<dyn Storage>) -> Self {
        let config = test_config();
        let router = crisp_server::router(&config.http);
        let app = App::new(storage.clone(), Arc::new(platform()), Arc::new(config));
        let service = router.build(app).expect("router builds");
        let client = TestClient::new(service);
        let (keys, username) = fresh_identity();
        let token = log_in(&client, &keys, &username).await;
        Self {
            client,
            storage,
            keys,
            token,
            tag: format!("cuisine-{username}"),
        }
    }

    /// A sealed recipe born as `title`, modified at `at`.
    fn recipe(&self, title: &str, at: u64) -> Vec<u8> {
        let spec = RecipeSpec {
            title: title.into(),
            cuisine: vec![self.tag.clone(), "first".into()],
            modified_at: at,
            ..RecipeSpec::default()
        };
        build_recipe_bundle_with(&self.keys, &spec).0
    }

    /// Seals `draft` at `at`, as an edit of `previous` when there is one.
    fn seal(&self, draft: &BundlePayload, at: u64, previous: Option<&[u8]>) -> Vec<u8> {
        seal(draft, &self.keys, "Tester", Timestamp(at), previous).expect("seal")
    }

    /// The recipe in `previous`, retitled, re-tagged and sealed at `at`.
    fn revised(&self, previous: &[u8], title: &str, at: u64) -> Vec<u8> {
        let mut draft = open_draft(previous).expect("open");
        draft.meta.title = en_text(title);
        draft.recipes[0].title = en_text(title);
        draft.recipes[0].cuisine = Some(vec![self.tag.clone(), "second".into()]);
        self.seal(&draft, at, Some(previous))
    }

    /// A book of the recipes in `bundles`, sealed at `at`.
    fn book(&self, bundles: &[Vec<u8>], at: u64) -> Vec<u8> {
        let mut book = open_draft(&bundles[0]).expect("open");
        let recipes = bundles.iter().map(|b| open_draft(b).expect("open"));
        book.recipes = recipes.flat_map(|b| b.recipes).collect();
        book.kind = Kind::Book;
        book.meta.title = en_text("Two dishes");
        let language = book.default_language.clone();
        let identity = new_identity("Two dishes", language, Timestamp(1_000));
        book.meta.identity = Some(identity.expect("identity"));
        let entries = (0..book.recipes.len() as u64).map(|recipe| Entry::Recipe { recipe });
        let chapter = Chapter {
            title: en_text("Chapter"),
            intro: None,
            entries: entries.collect(),
            ext: None,
        };
        book.book = Some(BookStructure {
            front_matter: None,
            parts: vec![Part {
                title: en_text("Part"),
                chapters: vec![chapter],
                ext: None,
            }],
            back_matter: None,
        });
        self.seal(&book, at, None)
    }

    /// Publishes `bytes`; returns the path of the revision stored.
    async fn publish(&self, bytes: &[u8]) -> String {
        let request = self.client.post("/api/v1/bundles").bearer(&self.token);
        let response = request
            .body("application/octet-stream", bytes.to_vec())
            .send()
            .await;
        response.assert_status(StatusCode::CREATED);
        let location = response.header("location").expect("a location");
        location.to_owned()
    }

    /// Takes down the one revision stored at `path`.
    async fn take_down(&self, path: &str) {
        let mut segments = path.rsplit('/').map(str::to_owned);
        let revision = segments.next();
        let takedown = NewTakedown {
            actor: "usr1admin".into(),
            doc_id: segments.next().expect("a document id"),
            revision,
            reason: "copyright".into(),
            report_id: None,
            at: now(),
        };
        let outcome = self.storage.take_down(takedown).await.expect("take down");
        assert!(matches!(outcome, TakeDown::Removed { .. }), "{outcome:?}");
    }

    /// The titles listed at `path`, in order.
    async fn titles(&self, path: &str) -> Vec<String> {
        let response = self.client.get(path).send().await;
        response.assert_status(StatusCode::OK);
        let page: RecipePage = response.json();
        page.recipes.into_iter().map(|r| r.title).collect()
    }

    /// The titles a search for this author's tag and `rest` lists.
    async fn search(&self, rest: &str) -> Vec<String> {
        let tag = &self.tag;
        self.titles(&format!("/api/v1/search?cuisine={tag}{rest}"))
            .await
    }
}

/// A recent modification time: endorsement rejects a future one.
fn recent() -> u64 {
    u64::try_from(now()).expect("positive clock") - 60
}

/// A revision takes its predecessor's place, pages count documents, and an
/// unpublished or taken-down revision gives the place back.
async fn each_document_is_listed_once(author: &Author) {
    let base = recent();
    let eggs = author.recipe("Soft-boiled eggs", base);
    author.publish(&eggs).await;
    author.publish(&author.recipe("Toast", base + 10)).await;
    assert_eq!(author.search("").await, ["Toast", "Soft-boiled eggs"]);

    // Published within a second or two of the first, so the order they were
    // stored in decides, not the clock.
    let jammy = author.revised(&eggs, "Jammy eggs", base + 20);
    let middle = author.publish(&jammy).await;
    let hard = author.revised(&jammy, "Hard eggs", base + 30);
    let latest = author.publish(&hard).await;
    assert_eq!(author.search("").await, ["Hard eggs", "Toast"]);

    assert_eq!(author.search("&limit=1").await, ["Hard eggs"]);
    assert_eq!(author.search("&limit=1&offset=1").await, ["Toast"]);
    assert!(author.search("&limit=1&offset=2").await.is_empty());

    let withdrawn = author.client.delete(&latest).bearer(&author.token);
    let response = withdrawn.send().await;
    response.assert_status(StatusCode::NO_CONTENT);
    assert_eq!(author.search("").await, ["Jammy eggs", "Toast"]);
    author.take_down(&middle).await;
    assert_eq!(author.search("").await, ["Toast", "Soft-boiled eggs"]);
    author.client.assert_conformance();
}

/// A book is one document, listed by its first recipe.
async fn a_book_is_listed_once(author: &Author) {
    let base = recent();
    let dishes = [author.recipe("Soup", base), author.recipe("Stew", base)];
    author.publish(&author.book(&dishes, base + 10)).await;
    author.publish(&author.recipe("Toast", base)).await;
    assert_eq!(author.search("").await, ["Soup", "Toast"]);
    assert_eq!(author.search("&limit=1&offset=1").await, ["Toast"]);
}

#[tokio::test]
async fn the_mock_lists_each_document_once() {
    each_document_is_listed_once(&Author::over(Arc::new(MockStorage::default())).await).await;
    a_book_is_listed_once(&Author::over(Arc::new(MockStorage::default())).await).await;
}

#[tokio::test]
async fn the_mock_browses_as_it_searches() {
    let author = Author::over(Harness::new().storage).await;
    let eggs = author.recipe("Soft-boiled eggs", recent());
    author.publish(&eggs).await;
    let jammy = author.revised(&eggs, "Jammy eggs", recent());
    author.publish(&jammy).await;
    assert_eq!(author.titles("/api/v1/recipes").await, ["Jammy eggs"]);
}

#[tokio::test]
async fn postgres_lists_each_document_once() {
    let Some(db) = connect("postgres_lists_each_document_once").await else {
        return;
    };
    let storage = || Arc::new(PgStorage::new(db.clone()));
    each_document_is_listed_once(&Author::over(storage()).await).await;
    a_book_is_listed_once(&Author::over(storage()).await).await;
}

#[tokio::test]
async fn a_match_on_a_superseded_revision_is_not_a_hit() {
    let Some(db) = connect("a_match_on_a_superseded_revision_is_not_a_hit").await else {
        return;
    };
    let author = Author::over(Arc::new(PgStorage::new(db))).await;
    let eggs = author.recipe("Soft-boiled eggs", recent());
    author.publish(&eggs).await;
    assert_eq!(author.search("&q=boiled").await, ["Soft-boiled eggs"]);
    assert_eq!(author.search(",first").await, ["Soft-boiled eggs"]);

    let jammy = author.revised(&eggs, "Jammy eggs", recent());
    let path = author.publish(&jammy).await;
    assert!(author.search("&q=boiled").await.is_empty());
    assert!(author.search(",first").await.is_empty());
    assert_eq!(author.search("&q=eggs").await, ["Jammy eggs"]);
    assert_eq!(author.search(",second").await, ["Jammy eggs"]);

    // Browse lists the shared database, so only this document is checked.
    let response = author.client.get("/api/v1/recipes?limit=200").send().await;
    let page: RecipePage = response.json();
    let listed = page.recipes.iter().filter(|r| path.contains(&r.doc_id));
    let titles: Vec<&str> = listed.map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["Jammy eggs"]);
}

#[tokio::test]
async fn a_book_is_listed_by_the_recipe_that_matches() {
    let Some(db) = connect("a_book_is_listed_by_the_recipe_that_matches").await else {
        return;
    };
    let author = Author::over(Arc::new(PgStorage::new(db))).await;
    let base = recent();
    let dishes = [author.recipe("Soup", base), author.recipe("Stew", base)];
    author.publish(&author.book(&dishes, base)).await;
    assert_eq!(author.search("&q=stew").await, ["Stew"]);
}

/// Runs `sql` and reads its one text column.
async fn column(db: &DatabaseConnection, sql: &str) -> Vec<String> {
    let statement = Statement::from_string(DbBackend::Postgres, sql.to_owned());
    let rows = db.query_all_raw(statement).await.expect("query");
    let read = |row: &sea_orm::QueryResult| row.try_get_by_index(0).expect("text");
    rows.iter().map(read).collect()
}

#[tokio::test]
async fn the_bundle_order_migration_numbers_what_is_stored() {
    let Some(db) = connect("the_bundle_order_migration_numbers_what_is_stored").await else {
        return;
    };
    // A schema of its own, so reverting leaves the shared one alone.
    let schema = format!("migration_{}", hex::encode(rand::random::<[u8; 6]>()));
    db.execute_unprepared(&format!("CREATE SCHEMA {schema}"))
        .await
        .expect("create schema");
    let url = std::env::var("CRISP_TEST_DATABASE_URL").expect("connect checked it");
    let mut options = sea_orm::ConnectOptions::new(url);
    options
        .max_connections(1)
        .set_schema_search_path(schema.clone());
    let scoped = sea_orm::Database::connect(options).await.expect("connect");

    let before = Migrator::migrations()
        .iter()
        .position(|m| m.name().ends_with("bundle_order"))
        .expect("the migration is registered");
    Migrator::up(&scoped, Some(before as u32))
        .await
        .expect("up");
    let store = |hash: &str, at: i64| {
        format!(
            "INSERT INTO bundles (content_hash, doc_id, revision, kind, format_version, raw, \
                 size_bytes, published_by, published_at, endorsed_at) \
             VALUES ('{hash}', 'doc', '{hash}', 'recipe', 1, '', 0, 'usr', {at}, {at});"
        )
    };
    let index = |hash: &str| {
        format!(
            "INSERT INTO recipes_index (bundle_hash, doc_id, recipe_id, recipe_revision, title, \
                 language, authors, tags, cuisine, course, diet, allergens, license, created_at, \
                 modified_at, search_text) \
             VALUES ('{hash}', 'doc', 'doc', '{hash}', '{hash}', 'en', '[]', '[]', '[]', '[]', \
                 '[]', '[]', 'x', 1, 1, '');"
        )
    };
    // `z` and `a` share a second; `z` was indexed, so stored, first.
    let rows = [
        "INSERT INTO accounts VALUES ('usr', 'u', 'U', '', '', '', 1);".to_owned(),
        store("newest", 9),
        store("a", 5),
        store("z", 5),
        index("z"),
        index("a"),
        index("newest"),
    ];
    let seeded = scoped.execute_unprepared(&rows.concat()).await;
    seeded.expect("seed");

    let order = "SELECT content_hash FROM bundles ORDER BY seq";
    for _ in 0..2 {
        Migrator::up(&scoped, None).await.expect("apply");
        assert_eq!(column(&scoped, order).await, ["z", "a", "newest"]);
        Migrator::down(&scoped, Some(1)).await.expect("revert");
    }
    Migrator::up(&scoped, None).await.expect("reapply");
    // What is stored next is numbered after everything already there.
    let stored = scoped.execute_unprepared(&store("next", 9)).await;
    stored.expect("store after the migration");
    assert_eq!(column(&scoped, order).await, ["z", "a", "newest", "next"]);
    let latest = PgStorage::new(scoped).bundle_latest("doc").await;
    let latest = latest.expect("latest").expect("a bundle");
    assert_eq!(latest.content_hash, "next");

    db.execute_unprepared(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .expect("drop schema");
}
