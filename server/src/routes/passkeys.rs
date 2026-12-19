use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::random_bytes;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{
    check_rate_limit, log_activity, AuthUser, OwnSessionUser, ReqCtx, RequestContext,
};
use crate::routes::auth::finish_login;
use crate::services::models::{find_user_by_id, PasskeyRow};
use crate::services::passkeys::{
    build_authentication_options, build_registration_options, user_handle_b64,
    verify_authentication, verify_registration,
};
use crate::services::serializers::to_passkey;
use crate::shared::parse_user_agent;
use crate::state::AppState;

const MAX_PASSKEYS: usize = 20;
const CHALLENGE_TTL: u64 = 300;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/passkeys", get(list_passkeys).post(create_passkey))
        .route("/api/auth/passkeys/options", post(registration_options))
        .route("/api/auth/passkeys/{id}", patch(rename_passkey).delete(delete_passkey))
        .route("/api/auth/login/passkey/options", post(login_options))
        .route("/api/auth/login/passkey", post(login_passkey))
}

fn relying_party(state: &AppState, ctx: &RequestContext) -> Result<(String, String), AppError> {
    let raw = ctx.panel_url(state);
    let parsed = url::Url::parse(&raw).map_err(|_| AppError::internal("invalid panel url"))?;
    let rp_id = parsed.host_str().unwrap_or("localhost").to_string();
    let origin = parsed.origin().ascii_serialization();
    Ok((rp_id, origin))
}

async fn take_challenge(state: &AppState, key: &str) -> Result<String, AppError> {
    let ch = state.kv.get(key).await.ok().flatten();
    let deleted = state.kv.del_returning(key).await.unwrap_or(0);
    if deleted == 0 {
        return Err(AppError::bad_request(t("passkey.challengeExpired")));
    }
    ch.ok_or_else(|| AppError::bad_request(t("passkey.challengeExpired")))
}

async fn list_passkeys(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "Passkey" WHERE "userId" = $1 ORDER BY "id" ASC"#,
            db_params![user.id],
        )
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| to_passkey(&PasskeyRow::from_row(r)))
        .collect();
    Ok(Json(json!({ "items": items })))
}

async fn registration_options(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
) -> Result<Json<Value>, AppError> {
    let existing = state
        .db
        .query_all(
            r#"SELECT "credentialId", "transports" FROM "Passkey" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?;
    if existing.len() >= MAX_PASSKEYS {
        let n = MAX_PASSKEYS.to_string();
        return Err(AppError::conflict(t_vars("passkey.tooMany", &[("n", &n)])));
    }
    let (rp_id, _) = relying_party(&state, &ctx)?;
    let site = state.settings.site().await;
    let exclude: Vec<(String, Vec<String>)> = existing
        .iter()
        .map(|r| {
            let cid = r.str("credentialId");
            let tr: Vec<String> = serde_json::from_str(&r.str("transports")).unwrap_or_default();
            (cid, tr)
        })
        .collect();
    let display = user.name.as_deref().unwrap_or(&user.username);
    let uid_b64 = user_handle_b64(&state.config.app_secret, user.id);
    let (challenge, options) = build_registration_options(
        &site.site_name,
        &rp_id,
        &user.email,
        display,
        &uid_b64,
        &exclude,
    );
    let _ = state
        .kv
        .set_ex(&format!("passkey:reg:{}", user.id), &challenge, CHALLENGE_TTL)
        .await;
    Ok(Json(options))
}

#[derive(Deserialize)]
struct CreatePasskeyBody {
    response: Value,
    #[serde(default)]
    name: Option<String>,
}

async fn create_passkey(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Json(body): Json<CreatePasskeyBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "passkey-add", &ctx.ip, 20, 900).await?;
    if let Some(ref n) = body.name {
        let trimmed = n.trim();
        if trimmed.is_empty() {
            return Err(AppError::bad_request(t("passkey.nameRequired")));
        }
        if trimmed.chars().count() > 64 {
            return Err(AppError::bad_request(t("v.tooLong")));
        }
    }
    let expected = take_challenge(&state, &format!("passkey:reg:{}", user.id)).await?;
    let (rp_id, origin) = relying_party(&state, &ctx)?;
    let verified = verify_registration(&body.response, &expected, &origin, &rp_id).map_err(|e| {
        tracing::warn!("passkey registration rejected: {e}");
        AppError::bad_request(t("passkey.verifyFailed"))
    })?;
    let exists = state
        .db
        .query_opt(
            r#"SELECT "id" FROM "Passkey" WHERE "credentialId" = $1"#,
            db_params![verified.credential_id.clone()],
        )
        .await?
        .is_some();
    if exists {
        return Err(AppError::conflict(t("passkey.exists")));
    }
    let ua = parse_user_agent(Some(&ctx.user_agent));
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{} · {}", ua.os, ua.browser));
    let pk_b64 = URL_SAFE_NO_PAD.encode(&verified.public_key_cose);
    let tr_json = serde_json::to_string(&verified.transports).unwrap_or_else(|_| "[]".into());
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "Passkey" ("userId", "credentialId", "publicKey", "counter", "transports", "deviceType", "backedUp", "name", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               RETURNING *"#,
            db_params![
                user.id,
                verified.credential_id,
                pk_b64,
                verified.counter as i64,
                tr_json,
                verified.device_type,
                verified.backed_up,
                name.clone(),
                Utc::now()
            ],
        )
        .await?;
    let p = PasskeyRow::from_row(&row);
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.passkey_add", Some(&p.name)).await;
    Ok(Json(to_passkey(&p)))
}

#[derive(Deserialize)]
struct RenameBody {
    name: String,
}

async fn rename_passkey(
    State(state): State<AppState>,
    OwnSessionUser(user): OwnSessionUser,
    Path(id): Path<i32>,
    Json(body): Json<RenameBody>,
) -> Result<Json<Value>, AppError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request(t("passkey.nameRequired")));
    }
    if name.chars().count() > 64 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    let updated = state
        .db
        .execute(
            r#"UPDATE "Passkey" SET "name" = $1 WHERE "id" = $2 AND "userId" = $3"#,
            db_params![name, id, user.id],
        )
        .await?;
    if updated == 0 {
        return Err(AppError::not_found(t("passkey.notFound")));
    }
    let row = state
        .db
        .query_one(r#"SELECT * FROM "Passkey" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(Json(to_passkey(&PasskeyRow::from_row(&row))))
}

async fn delete_passkey(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Passkey" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![id, user.id],
        )
        .await?
        .map(|r| PasskeyRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("passkey.notFound")))?;
    state
        .db
        .execute(r#"DELETE FROM "Passkey" WHERE "id" = $1"#, db_params![id])
        .await?;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.passkey_remove", Some(&row.name)).await;
    Ok(Json(json!({ "ok": true })))
}

async fn login_options(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "passkey-login-opts", &ctx.ip, 20, 60).await?;
    let (rp_id, _) = relying_party(&state, &ctx)?;
    let (challenge, options) = build_authentication_options(&rp_id);
    let challenge_id = URL_SAFE_NO_PAD.encode(random_bytes(16));
    let _ = state
        .kv
        .set_ex(&format!("passkey:auth:{challenge_id}"), &challenge, CHALLENGE_TTL)
        .await;
    Ok(Json(json!({ "challengeId": challenge_id, "options": options })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginPasskeyBody {
    challenge_id: String,
    response: Value,
}

async fn login_passkey(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<LoginPasskeyBody>,
) -> Result<(HeaderMap, Json<Value>), AppError> {
    check_rate_limit(&state, "passkey-login", &ctx.ip, 10, 60).await?;
    if body.challenge_id.len() < 16 || body.challenge_id.len() > 64 {
        return Err(AppError::bad_request(t("passkey.challengeExpired")));
    }
    let expected = take_challenge(&state, &format!("passkey:auth:{}", body.challenge_id)).await?;
    let cred_id = body
        .response
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .ok_or_else(|| AppError::bad_request(t("passkey.unknown")))?;
    let passkey = state
        .db
        .query_opt(
            r#"SELECT * FROM "Passkey" WHERE "credentialId" = $1"#,
            db_params![cred_id],
        )
        .await?
        .map(|r| PasskeyRow::from_row(&r))
        .ok_or_else(|| AppError::bad_request(t("passkey.unknown")))?;
    let user = find_user_by_id(&state.db, passkey.user_id)
        .await?
        .ok_or_else(|| AppError::bad_request(t("passkey.unknown")))?;
    if user.status != "ACTIVE" {
        return Err(AppError::forbidden(t("auth.disabled")));
    }
    let (rp_id, origin) = relying_party(&state, &ctx)?;
    let verified = verify_authentication(
        &body.response,
        &expected,
        &origin,
        &rp_id,
        &passkey.public_key,
        passkey.counter as u32,
    );
    let Ok(v) = verified else {
        log_activity(&state, Some(&ctx.ip), Some(passkey.user_id), "auth.login_failed", Some("passkey")).await;
        return Err(AppError::bad_request(t("passkey.verifyFailed")));
    };
    state
        .db
        .execute(
            r#"UPDATE "Passkey" SET "counter" = $1, "backedUp" = $2, "lastUsedAt" = $3 WHERE "id" = $4"#,
            db_params![v.new_counter as i64, v.backed_up, Utc::now(), passkey.id],
        )
        .await?;
    let detail = format!("passkey: {}", passkey.name);
    let (headers, payload) = finish_login(&state, &ctx, passkey.user_id, "auth.login", Some(&detail)).await?;
    Ok((headers, Json(payload)))
}
