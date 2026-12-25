//! The SQL behind browse and search: each document listed once, by its
//! latest revision.
//!
//! `recipes_index` holds a row per recipe of every stored revision. A page is
//! read in one statement: the rows of superseded revisions are dropped
//! first, then the filters apply, then the first matching row stands for its
//! document, so `limit` and `offset` count documents.

use sea_orm::sea_query::{Alias, Expr, ExprTrait, Order, SubQueryStatement};
use sea_orm::{
    ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    QueryTrait, Select,
};
use serde_json::json;

use super::SearchQuery;
use crate::db::{bundle, recipe_index};

/// Orders bundles latest first: by publication time, then, within the same
/// second, by the order they were stored in (`bundles.seq`). This is the one
/// definition of a document's latest revision.
fn latest_first(bundles: Select<bundle::Entity>) -> Select<bundle::Entity> {
    bundles
        .order_by_desc(bundle::Column::PublishedAt)
        .order_by(Expr::col((bundle::Entity, Alias::new("seq"))), Order::Desc)
}

/// The latest bundle of `doc_id`.
pub(super) async fn latest(
    db: &DatabaseConnection,
    doc_id: &str,
) -> Result<Option<bundle::Model>, DbErr> {
    latest_first(bundle::Entity::find().filter(bundle::Column::DocId.eq(doc_id)))
        .one(db)
        .await
}

/// The index rows of every document's latest revision.
fn current() -> Select<recipe_index::Entity> {
    let document = Expr::col((recipe_index::Entity, recipe_index::Column::DocId));
    let latest = latest_first(
        bundle::Entity::find()
            .select_only()
            .column(bundle::Column::ContentHash)
            .filter(Expr::col((bundle::Entity, bundle::Column::DocId)).eq(document)),
    )
    .limit(1)
    .into_query();
    let owner = Expr::col((recipe_index::Entity, recipe_index::Column::BundleHash));
    recipe_index::Entity::find().filter(owner.eq(SubQueryStatement::SelectStatement(latest)))
}

/// Reads a page of the documents `matching` holds rows of, newest first. A
/// document with several matching rows, as a book may have, is listed by the
/// first of them.
async fn page(
    db: &DatabaseConnection,
    matching: Select<recipe_index::Entity>,
    limit: u64,
    offset: u64,
) -> Result<Vec<recipe_index::Model>, DbErr> {
    let first = matching
        .select_only()
        .column_as(recipe_index::Column::Id.min(), "id")
        .group_by(recipe_index::Column::DocId)
        .into_query();
    recipe_index::Entity::find()
        .filter(recipe_index::Column::Id.in_subquery(first))
        .order_by_desc(recipe_index::Column::ModifiedAt)
        .order_by_asc(recipe_index::Column::Id)
        .limit(limit)
        .offset(offset)
        .all(db)
        .await
}

/// Lists every document.
pub(super) async fn browse(
    db: &DatabaseConnection,
    limit: u64,
    offset: u64,
) -> Result<Vec<recipe_index::Model>, DbErr> {
    page(db, current(), limit, offset).await
}

/// Builds the JSONB array literal used with the PostgreSQL `@>` containment
/// operator for a single faceted value.
fn contains(value: &str) -> serde_json::Value {
    json!([value])
}

/// Lists the documents whose latest revision matches `query`.
pub(super) async fn search(
    db: &DatabaseConnection,
    query: &SearchQuery,
) -> Result<Vec<recipe_index::Model>, DbErr> {
    let mut select = current();

    if let Some(text) = &query.text {
        select = select.filter(Expr::cust_with_values(
            "search_vector @@ plainto_tsquery('simple', $1)",
            [text.clone()],
        ));
    }
    for cuisine in &query.cuisine {
        select = select.filter(Expr::cust_with_values(
            "cuisine @> $1::jsonb",
            [contains(cuisine)],
        ));
    }
    for course in &query.course {
        select = select.filter(Expr::cust_with_values(
            "course @> $1::jsonb",
            [contains(course)],
        ));
    }
    for diet in &query.diet {
        select = select.filter(Expr::cust_with_values(
            "diet @> $1::jsonb",
            [contains(diet)],
        ));
    }
    for allergen in &query.allergen_free {
        select = select.filter(Expr::cust_with_values(
            "NOT (allergens @> $1::jsonb)",
            [contains(allergen)],
        ));
    }
    for any_of in &query.ingredients {
        // `?|` (any of these keys) is served by the column's GIN index.
        select = select.filter(Expr::cust_with_values(
            "ingredient_codes ?| ARRAY(SELECT jsonb_array_elements_text($1::jsonb))",
            [json!(any_of)],
        ));
    }
    if let Some(language) = &query.language {
        select = select.filter(recipe_index::Column::Language.eq(language));
    }

    page(db, select, query.limit, query.offset).await
}
