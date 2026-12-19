use axum::extract::{Path, State};
use axum::routing::{delete, get};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::{random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{log_activity, ConsoleUser, ReqCtx, API_TOKEN_PREFIX};
use crate::services::models::ApiTokenRow;
use crate::shared::{iso, opt_iso};
use crate::state::AppState;

const MAX_TOKENS: i64 = 20;

fn token_view(tok: &ApiTokenRow) -> Value {
    json!({
        "id": tok.id,
        "name": tok.name,
        "prefix": tok.prefix,
        "lastUsedAt": opt_iso(tok.last_used_at),
        "lastUsedIp": tok.last_used_ip,
        "expiresAt": opt_iso(tok.expires_at),
        "readOnly": tok.read_only,
        "createdAt": iso(tok.created_at),
    })
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/tokens", get(list_tokens).post(create_token))
        .route("/api/tokens/{id}", delete(delete_token))
}

async fn list_tokens(
    State(state): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "ApiToken" WHERE "userId" = $1 ORDER BY "createdAt" DESC"#,
            db_params![user.id],
        )
        .await?;
    let items: Vec<Value> = rows.iter().map(|r| token_view(&ApiTokenRow::from_row(r))).collect();
    Ok(Json(Value::Array(items)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTokenBody {
    name: String,
    #[serde(default = "default_days")]
    expires_in_days: Option<i64>,
    #[serde(default)]
    read_only: bool,
}

fn default_days() -> Option<i64> {
    Some(90)
}

async fn create_token(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<CreateTokenBody>,
) -> Result<Json<Value>, AppError> {
    if user.role != "USER" {
        return Err(AppError::forbidden(t("apiToken.adminForbidden")));
    }
    let name = body.name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request(t("apiToken.nameRequired")));
    }
    if name.chars().count() > 40 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    if let Some(d) = body.expires_in_days {
        if !matches!(d, 30 | 90 | 365) {
            return Err(AppError::bad_request(t("err.validation")));
        }
    }
    let cnt = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS cnt FROM "ApiToken" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    if cnt >= MAX_TOKENS {
        let n = MAX_TOKENS.to_string();
        return Err(AppError::conflict(t_vars("apiToken.limit", &[("n", &n)])));
    }
    let token = format!("{API_TOKEN_PREFIX}{}", random_token(30));
    let prefix: String = token.chars().take(10).collect();
    let now = Utc::now();
    let expires_at = body
        .expires_in_days
        .map(|d| now + chrono::Duration::days(d));
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "ApiToken" ("userId", "name", "tokenHash", "prefix", "readOnly", "expiresAt", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               RETURNING *"#,
            db_params![
                user.id,
                name,
                sha256_hex(token.as_bytes()),
                prefix,
                body.read_only,
                expires_at,
                now
            ],
        )
        .await?;
    let tok = ApiTokenRow::from_row(&row);
    let detail = if body.read_only {
        format!("{name} (read-only)")
    } else {
        name.to_string()
    };
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.api_token_create", Some(&detail)).await;
    let mut view = token_view(&tok);
    if let Some(obj) = view.as_object_mut() {
        obj.insert("token".into(), json!(token));
    }
    Ok(Json(view))
}

async fn delete_token(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "ApiToken" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![id, user.id],
        )
        .await?
        .map(|r| ApiTokenRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("apiToken.notFound")))?;
    state
        .db
        .execute(r#"DELETE FROM "ApiToken" WHERE "id" = $1"#, db_params![row.id])
        .await?;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.api_token_delete", Some(&row.name)).await;
    Ok(Json(json!({ "ok": true })))
}
