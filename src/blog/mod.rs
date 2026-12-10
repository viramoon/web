use crate::{AppState, ErrorBody, api_error};
use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    http::StatusCode,
    response::Response,
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

pub(crate) const POSTS: &str = "/api/v1/blog/posts";
pub(crate) const POST: &str = "/api/v1/blog/posts/{slug}";
const DEFAULT_LIMIT: u16 = 20;
const MAX_LIMIT: u16 = 100;
const MAX_OFFSET: u32 = 10_000;
const MAX_SLUG_LEN: usize = 80;

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
struct BlogListQuery {
    #[param(minimum = 1, maximum = 100, default = 20)]
    limit: Option<u16>,
    #[param(minimum = 0, maximum = 10000, default = 0)]
    offset: Option<u32>,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
struct BlogPostSummary {
    slug: String,
    title: String,
    summary: String,
    author: String,
    published_at: DateTime<Utc>,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
struct BlogPost {
    #[serde(flatten)]
    #[sqlx(flatten)]
    metadata: BlogPostSummary,
    /// Plain text. Display as text and preserve newlines.
    body: String,
}

#[derive(Serialize, ToSchema)]
struct BlogPostPage {
    items: Vec<BlogPostSummary>,
    #[schema(required = true, minimum = 0, maximum = 10000)]
    next_offset: Option<u32>,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(POSTS, get(list_blog_posts))
        .route(POST, get(get_blog_post))
}

fn unavailable(_: sqlx::Error) -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "blog_unavailable",
        "Blog is temporarily unavailable",
    )
}

fn not_found() -> Response {
    api_error(
        StatusCode::NOT_FOUND,
        "blog_post_not_found",
        "Blog post not found",
    )
}

fn invalid_pagination() -> Response {
    api_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_blog_pagination",
        "Invalid blog pagination",
    )
}

#[utoipa::path(get, path = "/api/v1/blog/posts", operation_id = "list_blog_posts", params(BlogListQuery),
    responses((status = 200, body = BlogPostPage), (status = 422, body = ErrorBody),
        (status = 503, body = ErrorBody), (status = 504, body = ErrorBody)))]
async fn list_blog_posts(
    State(state): State<AppState>,
    query: Result<Query<BlogListQuery>, QueryRejection>,
) -> Result<Json<BlogPostPage>, Response> {
    let Query(query) = query.map_err(|_| invalid_pagination())?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    let offset = query.offset.unwrap_or_default();
    if !(1..=MAX_LIMIT).contains(&limit) || offset > MAX_OFFSET {
        return Err(invalid_pagination());
    }

    let mut connection = state.db.connection().await.map_err(unavailable)?;
    let mut items = sqlx::query_as::<_, BlogPostSummary>(
        "SELECT slug, title, summary, author, published_at
         FROM blog.posts
         WHERE status = 'published' AND published_at <= CURRENT_TIMESTAMP
         ORDER BY published_at DESC, slug ASC
         LIMIT $1 OFFSET $2",
    )
    .bind(i64::from(limit) + 1)
    .bind(i64::from(offset))
    .fetch_all(&mut *connection)
    .await
    .map_err(unavailable)?;
    let next_offset = (items.len() > usize::from(limit))
        .then_some(offset + u32::from(limit))
        .filter(|offset| *offset <= MAX_OFFSET);
    items.truncate(usize::from(limit));
    Ok(Json(BlogPostPage { items, next_offset }))
}

fn valid_slug(slug: &str) -> bool {
    slug.len() <= MAX_SLUG_LEN
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

#[utoipa::path(get, path = "/api/v1/blog/posts/{slug}", operation_id = "get_blog_post",
    params(("slug" = String, Path, max_length = 80, pattern = "^[a-z0-9]+(-[a-z0-9]+)*$")),
    responses((status = 200, body = BlogPost), (status = 404, body = ErrorBody),
        (status = 503, body = ErrorBody), (status = 504, body = ErrorBody)))]
async fn get_blog_post(
    State(state): State<AppState>,
    slug: Result<Path<String>, PathRejection>,
) -> Result<Json<BlogPost>, Response> {
    let Path(slug) = slug.map_err(|_| not_found())?;
    if !valid_slug(&slug) {
        return Err(not_found());
    }

    let mut connection = state.db.connection().await.map_err(unavailable)?;
    sqlx::query_as::<_, BlogPost>(
        "SELECT slug, title, summary, author, published_at, body
         FROM blog.posts
         WHERE slug = $1 AND status = 'published' AND published_at <= CURRENT_TIMESTAMP",
    )
    .bind(slug)
    .fetch_optional(&mut *connection)
    .await
    .map_err(unavailable)?
    .map(Json)
    .ok_or_else(not_found)
}

#[derive(OpenApi)]
#[openapi(
    paths(list_blog_posts, get_blog_post),
    components(schemas(BlogPostSummary, BlogPost, BlogPostPage))
)]
pub(crate) struct BlogApi;
