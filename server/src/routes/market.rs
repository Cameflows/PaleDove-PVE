use axum::extract::{Path, Query, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{check_rate_limit, log_activity, AdminUser, ConsoleUser, ReqCtx};
use crate::services::market::{
    admin_listings, admin_update_listing, buy_listing, cancel_listing, create_listing,
    featured_listing, list_market, listing_history, listing_ping, my_listings, my_purchases,
    remove_listing, retry_listing_ping, sellable_instances, update_listing, MarketQuery,
};
use crate::shared::INSTANCE_TYPES;
use crate::state::AppState;

const MARKET_SORTS: &[&str] = &["NEWEST", "PRICE_ASC", "PRICE_DESC", "EXPIRES_DESC"];
const MARKET_STATUSES: &[&str] = &["ACTIVE", "SOLD", "CANCELED", "REMOVED"];

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}
fn default_newest() -> String {
    "NEWEST".to_string()
}
fn default_all() -> String {
    "ALL".to_string()
}

fn parse_decimal(v: &Value) -> Result<Decimal, AppError> {
    let ok = match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .and_then(|_| n.to_string().parse::<Decimal>().ok()),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .and_then(|_| s.trim().parse::<Decimal>().ok()),
        _ => None,
    };
    ok.ok_or_else(|| AppError::bad_request(t("v.amount")))
}

// ───────── Public ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublicMarketQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default = "default_newest")]
    sort: String,
}

async fn get_public_market(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Query(q): Query<PublicMarketQuery>,
) -> Result<Json<Value>, AppError> {
    let inst_type = match q.r#type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if INSTANCE_TYPES.contains(&s) => Some(s.to_string()),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => None,
    };
    if !MARKET_SORTS.contains(&q.sort.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let region = q
        .region
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let search = q
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let viewer_id = ctx.0.user.as_ref().map(|u| u.id);
    let res = list_market(
        &st,
        MarketQuery {
            page: q.page.max(1),
            page_size: q.page_size.clamp(1, 100),
            region,
            q: search,
            inst_type,
            sort: q.sort,
        },
        viewer_id,
    )
    .await?;
    Ok(Json(res))
}

async fn get_featured_listing(State(st): State<AppState>) -> Result<Json<Value>, AppError> {
    Ok(Json(json!({ "listing": featured_listing(&st).await? })))
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default = "default_all")]
    kind: String,
}

async fn get_listing_history(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(id): Path<i32>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>, AppError> {
    if !matches!(q.kind.as_str(), "ALL" | "PUBLIC" | "TARGETED") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let viewer_id = ctx.0.user.as_ref().map(|u| u.id);
    Ok(Json(listing_history(&st, id, viewer_id, &q.kind).await?))
}

async fn get_listing_ping(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let viewer = ctx.0.user.as_ref().map(|u| (u.id, u.role.as_str()));
    Ok(Json(listing_ping(&st, id, viewer).await?))
}

// ───────── User ─────────

async fn get_sellable(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(sellable_instances(&st, user.id).await?))
}

async fn get_mine(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(my_listings(&st, user.id).await?))
}

async fn get_purchases(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(my_purchases(&st, user.id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateListingBody {
    instance_id: i32,
    price: Value,
    #[serde(default)]
    target: Option<String>,
}

async fn post_listing(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<CreateListingBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "market-list", &user.id.to_string(), 30, 60).await?;
    if body.instance_id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let price = parse_decimal(&body.price)?;
    let target = body
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if target.is_some_and(|s| s.len() > 128) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let listing = create_listing(&st, &user, body.instance_id, price, target).await?;
    let lid = listing.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let p_str = listing.get("price").and_then(|v| v.as_str()).unwrap_or("");
    let suffix = match target {
        Some(t_s) => format!(" → {t_s}"),
        None => String::new(),
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "market.list",
        Some(&format!("#{lid} instance #{} {p_str}{suffix}", body.instance_id)),
    )
    .await;
    Ok(Json(listing))
}

#[derive(Deserialize)]
struct UpdateListingBody {
    price: Value,
}

async fn patch_listing(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
    Json(body): Json<UpdateListingBody>,
) -> Result<Json<Value>, AppError> {
    let price = parse_decimal(&body.price)?;
    let listing = update_listing(&st, user.id, id, price).await?;
    let p_str = listing.get("price").and_then(|v| v.as_str()).unwrap_or("");
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "market.update",
        Some(&format!("#{id} {p_str}")),
    )
    .await;
    Ok(Json(listing))
}

async fn post_retry_ping(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "market-ping", &user.id.to_string(), 10, 60).await?;
    Ok(Json(retry_listing_ping(&st, user.id, id).await?))
}

async fn delete_listing(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    cancel_listing(&st, user.id, id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "market.cancel",
        Some(&format!("#{id}")),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn post_buy_listing(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "market-buy", &user.id.to_string(), 10, 60).await?;
    let inst_id = buy_listing(&st, id, &user).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "market.buy",
        Some(&format!("#{id} instance #{inst_id}")),
    )
    .await;
    Ok(Json(json!({ "instanceId": inst_id })))
}

// ───────── Admin ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminMarketQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn admin_get_market(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<AdminMarketQuery>,
) -> Result<Json<Value>, AppError> {
    let status = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if MARKET_STATUSES.contains(&s) => Some(s),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => None,
    };
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    Ok(Json(
        admin_listings(&st, q.page.max(1), q.page_size.clamp(1, 100), status, search).await?,
    ))
}

async fn admin_patch_market(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let price = match obj.get("price") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_decimal(v)?),
    };
    let target = obj
        .get("target")
        .and_then(|v| v.as_str())
        .map(str::trim);
    if target.is_some_and(|s| s.len() > 254) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let note = obj
        .get("note")
        .and_then(|v| v.as_str())
        .map(str::trim);
    if note.is_some_and(|s| s.len() > 500) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let listing = admin_update_listing(&st, id, price, target, note).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.market_update",
        Some(&format!("#{id} {body}")),
    )
    .await;
    Ok(Json(listing))
}

#[derive(Deserialize, Default)]
struct RemoveBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn admin_remove_market(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<RemoveBody>>,
) -> Result<Json<Value>, AppError> {
    let reason = body
        .and_then(|b| b.0.reason)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if reason.chars().count() > 500 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    remove_listing(&st, id, &reason).await?;
    let detail = if reason.is_empty() {
        format!("#{id}")
    } else {
        format!("#{id} {reason}")
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.market_remove",
        Some(&detail),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        // Public
        .route("/api/public/market", get(get_public_market))
        .route("/api/public/market/featured", get(get_featured_listing))
        .route("/api/public/market/{id}/history", get(get_listing_history))
        .route("/api/public/market/{id}/ping", get(get_listing_ping))
        // User
        .route("/api/market/sellable", get(get_sellable))
        .route("/api/market/mine", get(get_mine))
        .route("/api/market/purchases", get(get_purchases))
        .route("/api/market/listings", post(post_listing))
        .route(
            "/api/market/listings/{id}",
            patch(patch_listing).delete(delete_listing),
        )
        .route("/api/market/listings/{id}/ping", post(post_retry_ping))
        .route("/api/market/listings/{id}/buy", post(post_buy_listing))
        // Admin
        .route("/api/admin/market", get(admin_get_market))
        .route("/api/admin/market/{id}", patch(admin_patch_market))
        .route("/api/admin/market/{id}/remove", post(admin_remove_market))
}
