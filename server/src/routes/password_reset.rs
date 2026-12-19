use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::{hash_password, random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{check_rate_limit, destroy_user_sessions, log_activity, ReqCtx};
use crate::services::mailer::{is_mail_configured, send_reset_email};
use crate::services::models::UserRow;
use crate::shared::{is_valid_email, validate_account_password};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/forgot-password", post(forgot_password))
        .route("/api/auth/reset-password", post(reset_password))
}

#[derive(Deserialize)]
struct ForgotBody {
    email: String,
}

async fn forgot_password(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<ForgotBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "forgot-pw", &ctx.ip, 5, 3600).await?;
    let email = body.email.trim().to_ascii_lowercase();
    if !is_valid_email(&email) {
        return Err(AppError::bad_request(t("v.email")));
    }
    if let Some(row) = state
        .db
        .query_opt(
            r#"SELECT * FROM "User" WHERE "email" = $1"#,
            db_params![email],
        )
        .await?
    {
        let user = UserRow::from_row(&row);
        if user.status == "ACTIVE" && is_mail_configured(&state.settings.mail().await) {
            let lock_key = format!("password-reset:{}", user.id);
            let _ = state
                .kv
                .with_app_lock(&lock_key, 30_000, || async {
                    let last = state
                        .db
                        .query_opt(
                            r#"SELECT "createdAt" FROM "PasswordResetToken" WHERE "userId" = $1 ORDER BY "id" DESC LIMIT 1"#,
                            db_params![user.id],
                        )
                        .await?;
                    if let Some(r) = last {
                        if (Utc::now() - r.datetime("createdAt")).num_milliseconds() < 60_000 {
                            return Ok::<(), AppError>(());
                        }
                    }
                    let token = random_token(32);
                    let now = Utc::now();
                    let expires = now + chrono::Duration::minutes(30);
                    let mut tx = state.db.begin().await?;
                    tx.execute(
                        r#"UPDATE "PasswordResetToken" SET "usedAt" = $1 WHERE "userId" = $2 AND "usedAt" IS NULL"#,
                        db_params![now, user.id],
                    )
                    .await?;
                    tx.execute(
                        r#"INSERT INTO "PasswordResetToken" ("userId", "tokenHash", "expiresAt", "createdAt") VALUES ($1, $2, $3, $4)"#,
                        db_params![user.id, sha256_hex(token.as_bytes()), expires, now],
                    )
                    .await?;
                    tx.commit().await?;
                    let base = ctx.mail_base_url(&state)?;
                    let _ = send_reset_email(&state, &user, &token, &base).await?;
                    Ok(())
                })
                .await
                .map_err(|e| {
                    tracing::error!("password reset email failed: {e}");
                });
        }
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ResetBody {
    token: String,
    password: String,
}

async fn reset_password(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<ResetBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "reset-pw", &ctx.ip, 10, 60).await?;
    if body.token.len() < 16 || body.token.len() > 128 {
        return Err(AppError::bad_request(t("mail.resetExpired")));
    }
    validate_account_password(&body.password).map_err(AppError::bad_request)?;
    let pw_hash = hash_password(&body.password).map_err(AppError::internal)?;
    let token_hash = sha256_hex(body.token.as_bytes());
    let now = Utc::now();

    let mut tx = state.db.begin().await?;
    let row = tx
        .query_opt(
            r#"SELECT prt."id", prt."userId", prt."usedAt", prt."expiresAt", u."status"
               FROM "PasswordResetToken" prt
               JOIN "User" u ON u."id" = prt."userId"
               WHERE prt."tokenHash" = $1"#,
            db_params![token_hash],
        )
        .await?;
    let Some(r) = row else {
        return Err(AppError::bad_request(t("mail.resetExpired")));
    };
    if r.opt_datetime("usedAt").is_some()
        || r.datetime("expiresAt") <= now
        || r.str("status") != "ACTIVE"
    {
        return Err(AppError::bad_request(t("mail.resetExpired")));
    }
    let tid = r.i32("id");
    let uid = r.i32("userId");
    let used = tx
        .execute(
            r#"UPDATE "PasswordResetToken" SET "usedAt" = $1 WHERE "id" = $2 AND "usedAt" IS NULL AND "expiresAt" > $3"#,
            db_params![now, tid, now],
        )
        .await?;
    if used == 0 {
        return Err(AppError::bad_request(t("mail.resetExpired")));
    }
    tx.execute(
        r#"UPDATE "User" SET "passwordHash" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
        db_params![pw_hash, now, uid],
    )
    .await?;
    tx.execute(
        r#"UPDATE "PasswordResetToken" SET "usedAt" = $1 WHERE "userId" = $2 AND "usedAt" IS NULL"#,
        db_params![now, uid],
    )
    .await?;
    tx.commit().await?;

    destroy_user_sessions(&state, uid, None).await;
    let _ = state
        .db
        .execute(r#"DELETE FROM "ApiToken" WHERE "userId" = $1"#, db_params![uid])
        .await;
    log_activity(&state, Some(&ctx.ip), Some(uid), "auth.password_reset", None).await;
    Ok(Json(json!({ "ok": true })))
}
