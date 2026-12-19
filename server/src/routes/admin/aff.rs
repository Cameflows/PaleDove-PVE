use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::AdminUser;
use crate::services::admin_aff::{admin_aff_logs, AdminAffFilters};
use crate::state::AppState;

const AFF_LOG_TYPES: &[&str] = &["EARN", "REVOKE", "WITHDRAW"];
const AFF_LOG_STATUSES: &[&str] = &["PENDING", "SETTLED", "CANCELED"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AffLogsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    status: Option<String>,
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

async fn get_aff_logs(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<AffLogsQuery>,
) -> Result<Json<Value>, AppError> {
    let log_type = match q.r#type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if AFF_LOG_TYPES.contains(&s) => Some(s.to_string()),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => None,
    };
    let status = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if AFF_LOG_STATUSES.contains(&s) => Some(s.to_string()),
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
    let search = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
    if search.as_ref().is_some_and(|s| s.chars().count() > 100) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let out = admin_aff_logs(
        &st,
        AdminAffFilters {
            page: q.page.max(1),
            page_size: q.page_size.clamp(1, 100),
            q: search,
            log_type,
            status,
            start_at,
            end_at,
        },
    )
    .await?;
    Ok(Json(out))
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/admin/aff/logs", get(get_aff_logs))
}
