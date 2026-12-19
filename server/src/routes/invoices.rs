use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{log_activity, ConsoleUser, ReqCtx};
use crate::services::invoices::{
    cancel_invoice, expire_overdue_invoices_db, invoice_detail_json, list_user_invoices,
    load_invoice_meta, pay_invoice,
};
use crate::state::AppState;

const INVOICE_STATUSES: &[&str] = &["PENDING", "PROCESSING", "PAID", "CANCELED", "EXPIRED"];
const INVOICE_TYPES: &[&str] = &["PURCHASE", "RENEW", "TRAFFIC_RESET"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListInvoicesQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    start_at: Option<String>,
    #[serde(default)]
    end_at: Option<String>,
}

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}

fn parse_opt_dt(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, AppError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(s)
        .map(|d| Some(d.with_timezone(&Utc)))
        .map_err(|_| AppError::bad_request(t("err.badRequest")))
}

async fn list_invoices(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(q): Query<ListInvoicesQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let status = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if INVOICE_STATUSES.contains(&s) => Some(s),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => None,
    };
    let inv_type = match q.r#type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if INVOICE_TYPES.contains(&s) => Some(s),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => None,
    };
    let start_at = parse_opt_dt(q.start_at.as_deref())?;
    let end_at = parse_opt_dt(q.end_at.as_deref())?;
    if let (Some(sa), Some(ea)) = (start_at, end_at) {
        if sa >= ea {
            return Err(AppError::bad_request(t("invoice.invalidDateRange")));
        }
    }
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if search.is_some_and(|s| s.chars().count() > 100) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let out = list_user_invoices(
        &st, user.id, page, page_size, status, inv_type, search, start_at, end_at,
    )
    .await?;
    Ok(Json(out))
}

async fn get_invoice(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    expire_overdue_invoices_db(&st.db, Some(user.id), Some(id), None, None).await?;
    let meta = load_invoice_meta(&st, id, Some(user.id)).await?;
    Ok(Json(invoice_detail_json(&st, &meta).await?))
}

async fn post_pay_invoice(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = pay_invoice(&st, id, user.id, false).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "billing.invoice_pay",
        Some(&row.inv.no),
    )
    .await;
    Ok(Json(invoice_detail_json(&st, &row).await?))
}

async fn post_cancel_invoice(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = cancel_invoice(&st, id, Some(user.id)).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "billing.invoice_cancel",
        Some(&row.inv.no),
    )
    .await;
    Ok(Json(invoice_detail_json(&st, &row).await?))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/invoices", get(list_invoices))
        .route("/api/invoices/{id}", get(get_invoice))
        .route("/api/invoices/{id}/pay", post(post_pay_invoice))
        .route("/api/invoices/{id}/cancel", post(post_cancel_invoice))
}
