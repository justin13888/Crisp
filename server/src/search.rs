//! Recipe browsing and full-text + faceted search (plan Stage 14).
//!
//! Both endpoints read only the denormalized `recipes_index` table and which
//! revision of a document is its latest, so a search never opens a stored
//! bundle. Each document is one result, by its latest revision.
//! `GET /api/v1/recipes` is a newest-first browse; `GET /api/v1/search` adds
//! a PostgreSQL `tsvector` text match and cuisine / course / diet /
//! allergen-free / language / ingredient facets.
//! The ingredient facet rolls up the embedded ingredient index's hierarchy
//! at query time ([`expand_ingredient`]).
//!
//! Multi-valued facets are comma-separated (`?diet=vegan,gluten-free`): a
//! query parameter is one name with one value in the OpenAPI contract.

use std::collections::BTreeSet;

use crisp_core::ingredients::IngredientIndex;
use kynos::http::forwarded::Forwarded;
use kynos::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::auth::Reader;
use crate::db::recipe_index;
use crate::error::{BadRequest, Internal};
use crate::index::AuthorRef;
use crate::limits::{Operation, Throttle, client_key};
use crate::operation_error;
use crate::state::Store;
use crate::storage::SearchQuery;

/// The default page size for browse and search.
pub const DEFAULT_LIMIT: u64 = 50;
/// The largest page a caller may request: the `limit` parameters' schema
/// `maximum`, and the bound a handler clamps to.
pub const MAX_LIMIT: u64 = 200;
/// The deepest offset a caller may request, enforced by the `offset`
/// parameters' schema `maximum`, which names it. `OFFSET` makes PostgreSQL
/// walk every skipped row, so an unbounded one is an unbounded scan per
/// request.
pub const MAX_OFFSET: u64 = 10_000;

operation_error! {
    /// What the browse and search operations can fail with.
    pub enum SearchError { BadRequest, TooManyRequests } throttled
}

/// The most ingredient slugs one search may name. Each is expanded through
/// the whole ingredient index, so the count bounds a request's CPU cost.
pub const MAX_INGREDIENTS: usize = 8;

/// A single recipe search/browse result row.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct RecipeSummary {
    /// The owning bundle's document id.
    pub doc_id: String,
    /// The recipe's `rcp…` id.
    pub recipe_id: String,
    /// The recipe's `rev…` revision id.
    pub recipe_revision: String,
    /// The recipe title, in the bundle default language.
    pub title: String,
    /// The recipe's identity language.
    pub language: String,
    /// An optional plain-text summary.
    pub summary: Option<String>,
    /// The bundle authors.
    pub authors: Vec<AuthorRef>,
    /// Keyword tags.
    pub tags: Vec<String>,
    /// Cuisine tags.
    pub cuisine: Vec<String>,
    /// Course classifications.
    pub course: Vec<String>,
    /// Diet classifications.
    pub diet: Vec<String>,
    /// Declared allergens.
    pub allergens: Vec<String>,
    /// The bundle license identifier.
    pub license: String,
    /// The recipe creation time (epoch seconds).
    pub created_at: i64,
    /// The recipe modification time (epoch seconds).
    pub modified_at: i64,
}

/// Decodes one JSONB column into its typed form.
fn column<T: DeserializeOwned>(
    name: &'static str,
    value: serde_json::Value,
) -> Result<T, Internal> {
    serde_json::from_value(value).map_err(|e| Internal::logged(name, &e))
}

impl TryFrom<recipe_index::Model> for RecipeSummary {
    type Error = Internal;

    fn try_from(model: recipe_index::Model) -> Result<Self, Internal> {
        Ok(Self {
            doc_id: model.doc_id,
            recipe_id: model.recipe_id,
            recipe_revision: model.recipe_revision,
            title: model.title,
            language: model.language,
            summary: model.summary,
            authors: column("recipes_index.authors", model.authors)?,
            tags: column("recipes_index.tags", model.tags)?,
            cuisine: column("recipes_index.cuisine", model.cuisine)?,
            course: column("recipes_index.course", model.course)?,
            diet: column("recipes_index.diet", model.diet)?,
            allergens: column("recipes_index.allergens", model.allergens)?,
            license: model.license,
            created_at: model.created_at,
            modified_at: model.modified_at,
        })
    }
}

/// A page of recipe results.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct RecipePage {
    /// The results, one per document.
    pub recipes: Vec<RecipeSummary>,
    /// The page size that was applied.
    pub limit: u64,
    /// The offset that was applied.
    pub offset: u64,
}

impl RecipePage {
    /// Converts storage rows into a page.
    fn from_rows(
        rows: Vec<recipe_index::Model>,
        limit: u64,
        offset: u64,
    ) -> Result<Self, Internal> {
        let recipes = rows
            .into_iter()
            .map(RecipeSummary::try_from)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            recipes,
            limit,
            offset,
        })
    }
}

/// Pagination for `GET /recipes`.
#[derive(Debug, Default, Schema, QueryParams)]
pub struct BrowseParams {
    /// How many documents to return (default 50).
    #[schema(minimum = 1, maximum = MAX_LIMIT)]
    pub limit: Option<u64>,
    /// How many documents to skip (default 0, at most 10 000).
    #[schema(maximum = MAX_OFFSET)]
    pub offset: Option<u64>,
}

/// Text, facets, and pagination for `GET /search`.
#[derive(Debug, Default, Schema, QueryParams)]
pub struct SearchParams {
    /// Free text matched against title, summary, ingredients (with the
    /// ingredient index's names for coded ones), and tags.
    pub q: Option<String>,
    /// Comma-separated cuisine tags; every one must match.
    pub cuisine: Option<String>,
    /// Comma-separated course codes; every one must match.
    pub course: Option<String>,
    /// Comma-separated diet codes; every one must match.
    pub diet: Option<String>,
    /// Comma-separated allergen codes; none may be declared.
    pub allergen_free: Option<String>,
    /// An exact identity-language tag, e.g. `en`.
    pub language: Option<String>,
    /// Comma-separated ingredient-index slugs, at most 8; every one must
    /// match (more than 8 is a 400). A slug
    /// also matches its descendants and the slugs merged into it, so
    /// `kimchi` finds a recipe coded `kimchi-aged`.
    pub ingredient: Option<String>,
    /// How many documents to return (default 50).
    #[schema(minimum = 1, maximum = MAX_LIMIT)]
    pub limit: Option<u64>,
    /// How many documents to skip (default 0, at most 10 000).
    #[schema(maximum = MAX_OFFSET)]
    pub offset: Option<u64>,
}

/// The codes a requested ingredient slug matches: the slug itself, its
/// current entry when it was merged, and every descendant `index` knows
/// (sorted, each once). A slug the index does not know matches only itself.
#[must_use]
pub fn expand_ingredient(slug: &str, index: Option<&IngredientIndex>) -> Vec<String> {
    let mut codes = BTreeSet::from([slug.to_owned()]);
    if let Some(index) = index {
        if let Some(current) = index.resolve(slug) {
            codes.insert(current.slug.clone());
        }
        codes.extend(index.descendants(slug).into_iter().map(|e| e.slug.clone()));
    }
    codes.into_iter().collect()
}

/// Splits a comma-separated facet list, dropping empty entries.
fn facet_list(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Trims an optional free-text parameter, treating blank as absent.
fn non_blank(raw: Option<String>) -> Option<String> {
    raw.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl SearchParams {
    /// Normalizes the raw parameters into a storage [`SearchQuery`],
    /// expanding ingredient slugs through the embedded ingredient index.
    #[must_use]
    pub fn into_query(self) -> SearchQuery {
        self.into_query_with(crisp_core::ingredients::index().ok())
    }

    /// Normalizes the raw parameters into a storage [`SearchQuery`],
    /// expanding ingredient slugs through `index` (each slug only itself
    /// without one).
    #[must_use]
    pub fn into_query_with(self, index: Option<&IngredientIndex>) -> SearchQuery {
        SearchQuery {
            cuisine: facet_list(self.cuisine.as_deref()),
            course: facet_list(self.course.as_deref()),
            diet: facet_list(self.diet.as_deref()),
            allergen_free: facet_list(self.allergen_free.as_deref()),
            ingredients: facet_list(self.ingredient.as_deref())
                .iter()
                .map(|slug| expand_ingredient(slug, index))
                .collect(),
            text: non_blank(self.q),
            language: non_blank(self.language),
            limit: self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
            offset: self.offset.unwrap_or(0),
        }
    }
}

/// Lists published recipes, newest first.
///
/// Each document is listed once, by its latest revision; a book by its first
/// recipe.
///
/// Shares the query budget with search, per client address (see
/// [`crate::limits`]).
///
/// Public unless `CRISP_READ_ACCESS=accounts`, which asks for a session.
#[kynos::get("/recipes")]
#[tracing::instrument(level = "debug", skip(_reader, storage, throttle))]
pub async fn browse(
    _reader: Reader,
    Inject(storage): Inject<Store>,
    Inject(throttle): Inject<Throttle>,
    origin: Forwarded,
    Query(params): Query<BrowseParams>,
) -> Result<Json<RecipePage>, SearchError> {
    throttle
        .check(Operation::Query, &client_key(&origin))
        .await?;
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = params.offset.unwrap_or(0);
    let rows = storage.browse(limit, offset).await?;
    tracing::debug!(rows = rows.len(), "browse served");
    Ok(Json(RecipePage::from_rows(rows, limit, offset)?))
}

/// Full-text and faceted recipe search.
///
/// Only the latest revision of each document is searched, and each document
/// is one result; a book is listed by its first matching recipe.
///
/// Shares the query budget with browse, per client address (see
/// [`crate::limits`]).
///
/// Public unless `CRISP_READ_ACCESS=accounts`, which asks for a session.
#[kynos::get("/search")]
#[tracing::instrument(level = "debug", skip(_reader, storage, throttle))]
pub async fn search(
    _reader: Reader,
    Inject(storage): Inject<Store>,
    Inject(throttle): Inject<Throttle>,
    origin: Forwarded,
    Query(params): Query<SearchParams>,
) -> Result<Json<RecipePage>, SearchError> {
    throttle
        .check(Operation::Query, &client_key(&origin))
        .await?;
    let named = facet_list(params.ingredient.as_deref()).len();
    if named > MAX_INGREDIENTS {
        tracing::debug!(named, "search names too many ingredients");
        return Err(BadRequest::new(format!(
            "a search may name at most {MAX_INGREDIENTS} ingredients, not {named}"
        ))
        .into());
    }
    let query = params.into_query();
    let rows = storage.search(&query).await?;
    tracing::debug!(rows = rows.len(), "search served");
    Ok(Json(RecipePage::from_rows(
        rows,
        query.limit,
        query.offset,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facets_are_comma_separated_lists() {
        let params = SearchParams {
            q: Some("  chocolate cake ".into()),
            diet: Some("vegan, gluten-free,,".into()),
            allergen_free: Some("peanuts".into()),
            language: Some("  ".into()),
            limit: Some(10),
            ..SearchParams::default()
        };
        let query = params.into_query();
        assert_eq!(query.text.as_deref(), Some("chocolate cake"));
        assert_eq!(query.diet, vec!["vegan", "gluten-free"]);
        assert_eq!(query.allergen_free, vec!["peanuts"]);
        assert!(query.cuisine.is_empty());
        assert_eq!(query.language, None);
        assert_eq!(query.limit, 10);
        assert_eq!(query.offset, 0);
    }

    #[test]
    fn limit_defaults_and_is_clamped() {
        assert_eq!(SearchParams::default().into_query().limit, DEFAULT_LIMIT);
        let huge = SearchParams {
            limit: Some(9_999),
            ..SearchParams::default()
        };
        assert_eq!(huge.into_query().limit, MAX_LIMIT);
    }

    fn index() -> &'static IngredientIndex {
        crisp_core::ingredients::index().expect("the embedded index loads")
    }

    #[test]
    fn an_ingredient_rolls_up_its_descendants() {
        let kimchi = expand_ingredient("kimchi", Some(index()));
        assert!(kimchi.contains(&"kimchi".to_owned()));
        assert!(kimchi.contains(&"kimchi-aged".to_owned()));
        // The most specific entry matches only itself and what is below it.
        let aged = expand_ingredient("kimchi-aged", Some(index()));
        assert!(aged.contains(&"kimchi-aged".to_owned()));
        assert!(!aged.contains(&"kimchi".to_owned()));
    }

    #[test]
    fn an_unknown_or_unindexed_slug_matches_only_itself() {
        assert_eq!(
            expand_ingredient("no-such-ingredient-x", Some(index())),
            vec!["no-such-ingredient-x"]
        );
        assert_eq!(expand_ingredient("kimchi", None), vec!["kimchi"]);
    }

    #[test]
    fn a_merge_is_found_from_either_slug() {
        let fixture = crate::index::tests::fixture();
        let tree = vec!["kimchee", "kimchi", "kimchi-aged"];
        // The successor finds bundles coded with the merged slug ...
        assert_eq!(expand_ingredient("kimchi", Some(&fixture)), tree);
        // ... and the merged slug answers for its successor's whole tree.
        assert_eq!(expand_ingredient("kimchee", Some(&fixture)), tree);
        assert_eq!(
            expand_ingredient("kimchi-aged", Some(&fixture)),
            vec!["kimchi-aged"]
        );
    }

    #[test]
    fn ingredient_facets_expand_each_slug_separately() {
        let params = SearchParams {
            ingredient: Some(" kimchi , ,tofu".into()),
            ..SearchParams::default()
        };
        let query = params.into_query_with(None);
        assert_eq!(query.ingredients, vec![vec!["kimchi"], vec!["tofu"]]);
        assert!(SearchParams::default().into_query().ingredients.is_empty());
    }

    #[test]
    fn malformed_jsonb_columns_become_internal_errors() {
        let bad: Result<Vec<String>, Internal> = column("x", serde_json::json!({"not": "a list"}));
        assert!(bad.is_err());
    }
}
