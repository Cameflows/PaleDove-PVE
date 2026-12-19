use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::{
    constant_time_eq, generate_recovery_codes, generate_totp_secret, hash_password, hmac_sha256,
    otpauth_url, sha256_hex, verify_password, verify_totp,
};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{
    append_set_cookie, check_rate_limit, clear_session_cookie_header, create_session,
    destroy_session, destroy_user_session, destroy_user_sessions, list_user_sessions, log_activity,
    read_session, set_session_cookie_header, AuthUser, OwnSessionUser, ReqCtx, RequestContext,
};
use crate::services::mailer::{is_mail_configured, send_verification, verify_email_token};
use crate::services::models::{
    create_registered_user, find_user_by_id, resolve_referrer, NewUserInput, UserRow,
};
use crate::services::oauth::active_providers;
use crate::services::serializers::{has_password, to_me};
use crate::shared::{
    email_domain_allowed, email_domain_error, is_avatar_style, is_maintenance_exempt,
    is_valid_country, is_valid_email, is_valid_username, iso, maintenance_started_at,
    maintenance_state, opt_iso, parse_user_agent, validate_account_password, AVATAR_VARIANTS,
    LOCALES, THEME_PREFERENCES,
};
use crate::state::AppState;

const FAIL_WINDOW_SEC: u64 = 15 * 60;
const PASSWORD_FAIL_MAX: i64 = 10;
const TOTP_FAIL_MAX: i64 = 5;

fn password_fail_key(account: &str) -> String {
    let h = sha256_hex(account.as_bytes());
    format!("auth:fail:pw:{}", &h[..32])
}

fn totp_fail_key(user_id: i32) -> String {
    format!("auth:fail:2fa:{user_id}")
}

async fn assert_not_locked(state: &AppState, key: &str, max: i64) -> Result<(), AppError> {
    let cur: i64 = state
        .kv
        .get(key)
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if cur >= max {
        let mins = (FAIL_WINDOW_SEC / 60).to_string();
        return Err(AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "TOO_MANY_ATTEMPTS",
            t_vars("auth.tooManyAttempts", &[("minutes", &mins)]),
        ));
    }
    Ok(())
}

async fn record_failure(state: &AppState, key: &str) {
    let n = state.kv.incr(key).await.unwrap_or(0);
    if n == 1 {
        let _ = state.kv.expire(key, FAIL_WINDOW_SEC).await;
    }
}

pub fn sign_challenge(app_secret: &str, user_id: i32) -> String {
    let exp = Utc::now().timestamp_millis() + 5 * 60_000;
    let body = format!("{user_id}.{exp}");
    let mac = hmac_sha256(app_secret.as_bytes(), format!("2fa:{body}").as_bytes());
    format!("{body}.{}", URL_SAFE_NO_PAD.encode(mac))
}

fn read_challenge(app_secret: &str, token: &str) -> Result<i32, AppError> {
    let mut parts = token.split('.');
    let (Some(uid_s), Some(exp_s), Some(sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(AppError::bad_request(t("twofa.challengeExpired")));
    };
    let good = URL_SAFE_NO_PAD.encode(hmac_sha256(
        app_secret.as_bytes(),
        format!("2fa:{uid_s}.{exp_s}").as_bytes(),
    ));
    let exp: i64 = exp_s
        .parse()
        .map_err(|_| AppError::bad_request(t("twofa.challengeExpired")))?;
    let uid: i32 = uid_s
        .parse()
        .map_err(|_| AppError::bad_request(t("twofa.challengeExpired")))?;
    if !constant_time_eq(good.as_bytes(), sig.as_bytes()) || exp <= Utc::now().timestamp_millis() {
        return Err(AppError::bad_request(t("twofa.challengeExpired")));
    }
    Ok(uid)
}

async fn use_second_factor(state: &AppState, user: &UserRow, code: &str) -> Result<bool, AppError> {
    let input = code.trim();
    if input.len() == 6 && input.chars().all(|c| c.is_ascii_digit()) {
        if let Some(ref enc) = user.totp_secret_enc {
            let secret = state
                .crypto
                .decrypt(enc)
                .map_err(|_| AppError::internal("failed to decrypt totp secret"))?;
            let Some(step) = verify_totp(&secret, input, 1) else {
                return Ok(false);
            };
            let step_i32 = step as i32;
            if let Some(last) = user.totp_last_step {
                if step_i32 <= last {
                    return Ok(false);
                }
            }
            let updated = if let Some(last) = user.totp_last_step {
                state
                    .db
                    .execute(
                        r#"UPDATE "User" SET "totpLastStep" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "totpLastStep" = $4"#,
                        db_params![step_i32, Utc::now(), user.id, last],
                    )
                    .await?
            } else {
                state
                    .db
                    .execute(
                        r#"UPDATE "User" SET "totpLastStep" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "totpLastStep" IS NULL"#,
                        db_params![step_i32, Utc::now(), user.id],
                    )
                    .await?
            };
            return Ok(updated > 0);
        }
    }
    let clean: String = input
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let hash = sha256_hex(clean.as_bytes());
    let codes: Vec<String> = serde_json::from_str(&user.recovery_codes).unwrap_or_default();
    if !codes.iter().any(|c| c == &hash) {
        return Ok(false);
    }
    let remaining: Vec<String> = codes.into_iter().filter(|c| c != &hash).collect();
    let next_json = serde_json::to_string(&remaining).unwrap_or_else(|_| "[]".into());
    let updated = state
        .db
        .execute(
            r#"UPDATE "User" SET "recoveryCodes" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "recoveryCodes" = $4"#,
            db_params![next_json, Utc::now(), user.id, user.recovery_codes.clone()],
        )
        .await?;
    Ok(updated > 0)
}

pub async fn finish_login(
    state: &AppState,
    ctx: &RequestContext,
    user_id: i32,
    action: &str,
    detail: Option<&str>,
) -> Result<(HeaderMap, Value), AppError> {
    let account = find_user_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| AppError::unauthorized(t("err.unauthorized")))?;
    let site = state.settings.site().await;
    if account.role != "ADMIN" && account.email_verified_at.is_none() && site.require_email_verification {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "EMAIL_NOT_VERIFIED",
            t("auth.emailNotVerified"),
        ));
    }
    if let Some(ref old_tok) = ctx.session_token {
        destroy_session(state, old_tok).await;
    }
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"UPDATE "User" SET "lastLoginAt" = $1, "lastLoginIp" = $2, "updatedAt" = $3 WHERE "id" = $4 RETURNING *"#,
            db_params![now, ctx.ip.clone(), now, user_id],
        )
        .await?;
    let updated = UserRow::from_row(&row);
    let (_tok, cookie) = create_session(state, ctx, &updated, None).await?;
    log_activity(state, Some(&ctx.ip), Some(updated.id), action, detail).await;
    let mut headers = HeaderMap::new();
    append_set_cookie(&mut headers, cookie);
    Ok((headers, json!({ "user": to_me(&updated, None) })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/site/icon", get(get_site_icon))
        .route("/api/auth/login", post(login))
        .route("/api/auth/login/2fa", post(login_2fa))
        .route("/api/auth/register", post(register))
        .route("/api/auth/verify-email", post(verify_email))
        .route("/api/auth/resend-verification", post(resend_verification))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(get_me))
        .route("/api/auth/stop-impersonate", post(stop_impersonate))
        .route("/api/auth/password", put(change_password))
        .route("/api/auth/profile", put(update_profile))
        .route("/api/auth/sessions", get(list_sessions))
        .route("/api/auth/sessions/revoke-others", post(revoke_other_sessions))
        .route("/api/auth/sessions/{id}", delete(revoke_session))
        .route("/api/auth/2fa", get(get_2fa))
        .route("/api/auth/2fa/setup", post(setup_2fa))
        .route("/api/auth/2fa/enable", post(enable_2fa))
        .route("/api/auth/2fa/disable", post(disable_2fa))
        .route("/api/auth/2fa/recovery", post(regenerate_recovery))
}

async fn get_site_icon(State(state): State<AppState>) -> Result<Response, AppError> {
    let icon = state.settings.site_icon().await;
    if icon.data.is_empty() {
        return Err(AppError::not_found(t("icon.empty")));
    }
    let bytes = STANDARD
        .decode(&icon.data)
        .map_err(|_| AppError::not_found(t("icon.empty")))?;
    let mut res = bytes.into_response();
    let h = res.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&icon.mime) {
        h.insert(CONTENT_TYPE, ct);
    }
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    h.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    Ok(res)
}

#[derive(Deserialize)]
struct LoginBody {
    account: String,
    password: String,
}

async fn login(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<LoginBody>,
) -> Result<(HeaderMap, Json<Value>), AppError> {
    check_rate_limit(&state, "login", &ctx.ip, 10, 60).await?;
    let account = body.account.trim().to_ascii_lowercase();
    if account.is_empty() {
        return Err(AppError::bad_request(t("v.accountRequired")));
    }
    if body.password.is_empty() {
        return Err(AppError::bad_request(t("v.passwordRequired")));
    }
    let fail_key = password_fail_key(&account);
    assert_not_locked(&state, &fail_key, PASSWORD_FAIL_MAX).await?;

    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "User" WHERE "email" = $1 OR "username" = $1 LIMIT 1"#,
            db_params![account.clone()],
        )
        .await?;
    let user = row.as_ref().map(UserRow::from_row);
    let pw_ok = user
        .as_ref()
        .map(|u| verify_password(&u.password_hash, &body.password))
        .unwrap_or(false);
    if !pw_ok {
        record_failure(&state, &fail_key).await;
        log_activity(
            &state,
            Some(&ctx.ip),
            user.as_ref().map(|u| u.id),
            "auth.login_failed",
            Some(&format!("account: {account}")),
        )
        .await;
        return Err(AppError::unauthorized(t("auth.invalidCredentials")));
    }
    let user = user.unwrap();
    let _ = state.kv.del(&fail_key).await;
    if user.status != "ACTIVE" {
        return Err(AppError::forbidden(t("auth.disabled")));
    }
    let site = state.settings.site().await;
    if user.role != "ADMIN" && user.email_verified_at.is_none() && site.require_email_verification {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "EMAIL_NOT_VERIFIED",
            t("auth.emailNotVerified"),
        ));
    }
    if user.totp_enabled_at.is_some() {
        return Ok((
            HeaderMap::new(),
            Json(json!({
                "needTotp": true,
                "challenge": sign_challenge(&state.config.app_secret, user.id),
            })),
        ));
    }
    let (headers, payload) = finish_login(&state, &ctx, user.id, "auth.login", None).await?;
    Ok((headers, Json(payload)))
}

#[derive(Deserialize)]
struct Login2faBody {
    challenge: String,
    code: String,
}

async fn login_2fa(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<Login2faBody>,
) -> Result<(HeaderMap, Json<Value>), AppError> {
    check_rate_limit(&state, "login2fa", &ctx.ip, 10, 60).await?;
    let code = body.code.trim();
    if body.challenge.len() < 10 || body.challenge.len() > 512 {
        return Err(AppError::bad_request(t("twofa.challengeExpired")));
    }
    if code.len() < 6 || code.len() > 16 {
        return Err(AppError::bad_request(t("twofa.codeRequired")));
    }
    let user_id = read_challenge(&state.config.app_secret, &body.challenge)?;
    let Some(user) = find_user_by_id(&state.db, user_id).await? else {
        return Err(AppError::bad_request(t("twofa.challengeExpired")));
    };
    if user.status != "ACTIVE" || user.totp_enabled_at.is_none() {
        return Err(AppError::bad_request(t("twofa.challengeExpired")));
    }
    let fk = totp_fail_key(user.id);
    assert_not_locked(&state, &fk, TOTP_FAIL_MAX).await?;
    if !use_second_factor(&state, &user, code).await? {
        record_failure(&state, &fk).await;
        log_activity(&state, Some(&ctx.ip), Some(user.id), "auth.login_failed", Some("2fa")).await;
        return Err(AppError::bad_request(t("twofa.invalidCode")));
    }
    let _ = state.kv.del(&fk).await;
    let (headers, payload) = finish_login(&state, &ctx, user.id, "auth.login", None).await?;
    Ok((headers, Json(payload)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterBody {
    email: String,
    username: String,
    password: String,
    #[serde(default)]
    agree_terms: Option<bool>,
    #[serde(default)]
    aff: Option<String>,
}

async fn register(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<RegisterBody>,
) -> Result<(HeaderMap, Json<Value>), AppError> {
    check_rate_limit(&state, "register", &ctx.ip, 5, 3600).await?;
    let settings = state.settings.site().await;
    if !settings.allow_register {
        return Err(AppError::forbidden(t("auth.registerClosed")));
    }
    let email = body.email.trim().to_ascii_lowercase();
    let username = body.username.trim().to_ascii_lowercase();
    if !is_valid_email(&email) {
        return Err(AppError::bad_request(t("v.email")));
    }
    if !is_valid_username(&username) {
        return Err(AppError::bad_request(t("v.username")));
    }
    validate_account_password(&body.password).map_err(AppError::bad_request)?;
    if !email_domain_allowed(&email, &settings.email_domain_mode, &settings.email_domains) {
        return Err(AppError::bad_request(email_domain_error(&settings)));
    }
    let legal = state.settings.legal().await;
    if legal.require_agree && body.agree_terms != Some(true) {
        return Err(AppError::bad_request(t("legal.agreeRequired")));
    }
    if let Some(exists) = state
        .db
        .query_opt(
            r#"SELECT "email" FROM "User" WHERE "email" = $1 OR "username" = $2 LIMIT 1"#,
            db_params![email.clone(), username.clone()],
        )
        .await?
    {
        let msg = if exists.str("email") == email {
            t("auth.emailTaken")
        } else {
            t("auth.usernameTaken")
        };
        return Err(AppError::conflict(msg));
    }
    let pw_hash = hash_password(&body.password).map_err(AppError::internal)?;
    let referrer_id = resolve_referrer(&state.db, body.aff.as_deref()).await?;
    let user = create_registered_user(
        &state.db,
        NewUserInput {
            email,
            username,
            name: None,
            password_hash: pw_hash,
            email_verified_at: if settings.require_email_verification {
                None
            } else {
                Some(Utc::now())
            },
            oauth_bind: None,
        },
        &settings,
        referrer_id,
    )
    .await?;

    let detail = if body.agree_terms == Some(true) {
        Some(format!(
            "terms:{}/privacy:{}",
            if legal.terms.updated_at.is_empty() { "-" } else { &legal.terms.updated_at },
            if legal.privacy.updated_at.is_empty() { "-" } else { &legal.privacy.updated_at }
        ))
    } else {
        None
    };
    log_activity(&state, Some(&ctx.ip), Some(user.id), "auth.register", detail.as_deref()).await;

    if settings.require_email_verification {
        let mail_sent = match ctx.mail_base_url(&state) {
            Ok(base) => send_verification(&state, &user, &base)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!("verification email failed: {}", e.message);
                    false
                }),
            Err(e) => {
                tracing::error!("verification email skipped: {}", e.message);
                false
            }
        };
        return Ok((
            HeaderMap::new(),
            Json(json!({ "needVerify": true, "mailSent": mail_sent })),
        ));
    }
    let (_tok, cookie) = create_session(&state, &ctx, &user, None).await?;
    let mut headers = HeaderMap::new();
    append_set_cookie(&mut headers, cookie);
    Ok((
        headers,
        Json(json!({ "needVerify": false, "user": to_me(&user, None) })),
    ))
}

#[derive(Deserialize)]
struct VerifyEmailBody {
    token: String,
}

async fn verify_email(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<VerifyEmailBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "verify-email", &ctx.ip, 10, 60).await?;
    if body.token.len() < 16 || body.token.len() > 128 {
        return Err(AppError::bad_request(t("auth.verifyExpired")));
    }
    verify_email_token(&state, &body.token).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ResendBody {
    email: String,
}

async fn resend_verification(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Json(body): Json<ResendBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "resend-verify", &ctx.ip, 3, 60).await?;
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
        if user.email_verified_at.is_none() && user.status == "ACTIVE" {
            let last = state
                .db
                .query_opt(
                    r#"SELECT "createdAt" FROM "EmailVerificationToken" WHERE "userId" = $1 ORDER BY "createdAt" DESC LIMIT 1"#,
                    db_params![user.id],
                )
                .await?;
            let ok_to_send = last
                .map(|r| (Utc::now() - r.datetime("createdAt")).num_milliseconds() >= 60_000)
                .unwrap_or(true);
            if ok_to_send {
                if let Ok(base) = ctx.mail_base_url(&state) {
                    if let Err(e) = send_verification(&state, &user, &base).await {
                        tracing::error!("verification resend failed: {}", e.message);
                    }
                }
            }
        }
    }
    Ok(Json(json!({ "ok": true })))
}

async fn logout(State(state): State<AppState>, ReqCtx(ctx): ReqCtx) -> (HeaderMap, Json<Value>) {
    if let Some(ref tok) = ctx.session_token {
        destroy_session(&state, tok).await;
    }
    let mut headers = HeaderMap::new();
    append_set_cookie(
        &mut headers,
        clear_session_cookie_header(state.config.cookie_secure),
    );
    (headers, Json(json!({ "ok": true })))
}

async fn get_me(ReqCtx(ctx): ReqCtx) -> Json<Value> {
    let Some(ref u) = ctx.user else {
        return Json(json!({ "user": null }));
    };
    let imp = ctx
        .session
        .as_ref()
        .and_then(|s| s.impersonator.as_ref())
        .map(|i| (i.id, i.username.as_str()));
    Json(json!({ "user": to_me(u, imp) }))
}

async fn stop_impersonate(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    AuthUser(_user): AuthUser,
) -> Result<Response, AppError> {
    let imp = ctx
        .session
        .as_ref()
        .and_then(|s| s.impersonator.clone())
        .ok_or_else(|| AppError::bad_request(t("auth.notImpersonating")))?;
    let admin_sess = read_session(&state, &imp.token).await;
    if let Some(ref tok) = ctx.session_token {
        destroy_session(&state, tok).await;
    }
    let admin = if admin_sess.is_some() {
        find_user_by_id(&state.db, imp.id)
            .await?
            .filter(|a| a.status == "ACTIVE" && a.role == "ADMIN")
    } else {
        None
    };
    let Some(admin) = admin else {
        let mut res = AppError::unauthorized(t("auth.adminSessionExpired")).into_response();
        append_set_cookie(
            res.headers_mut(),
            clear_session_cookie_header(state.config.cookie_secure),
        );
        return Ok(res);
    };
    let mut headers = HeaderMap::new();
    append_set_cookie(&mut headers, set_session_cookie_header(&state, &imp.token));
    Ok((headers, Json(json!({ "user": to_me(&admin, None) }))).into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePasswordBody {
    #[serde(default)]
    old_password: Option<String>,
    new_password: String,
}

async fn change_password(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Json(body): Json<ChangePasswordBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "change-pw", &ctx.ip, 10, 900).await?;
    let own = has_password(&user);
    if own {
        let old = body.old_password.as_deref().unwrap_or("");
        if old.is_empty() {
            return Err(AppError::bad_request(t("v.passwordRequired")));
        }
        if !verify_password(&user.password_hash, old) {
            return Err(AppError::bad_request(t("auth.wrongOldPassword")));
        }
    }
    validate_account_password(&body.new_password).map_err(AppError::bad_request)?;
    let hash = hash_password(&body.new_password).map_err(AppError::internal)?;
    state
        .db
        .execute(
            r#"UPDATE "User" SET "passwordHash" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![hash, Utc::now(), user.id],
        )
        .await?;
    destroy_user_sessions(&state, user.id, ctx.session_token.as_deref()).await;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.password", None).await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProfileBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    announce_email: Option<bool>,
    #[serde(default)]
    balance_alert: Option<bool>,
    #[serde(default)]
    alert_email: Option<bool>,
    #[serde(default)]
    avatar_style: Option<String>,
    #[serde(default)]
    avatar_variant: Option<i32>,
}

async fn update_profile(
    State(state): State<AppState>,
    AuthUser(mut user): AuthUser,
    Json(body): Json<UpdateProfileBody>,
) -> Result<Json<Value>, AppError> {
    if let Some(ref name) = body.name {
        let trimmed = name.trim();
        if trimmed.chars().count() > 32 {
            return Err(AppError::bad_request(t("v.tooLong")));
        }
        user.name = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
    }
    if let Some(ref l) = body.locale {
        if !LOCALES.contains(&l.as_str()) {
            return Err(AppError::bad_request(t("err.validation")));
        }
        user.locale = Some(l.clone());
    }
    if let Some(ref c) = body.country {
        if !is_valid_country(c) {
            return Err(AppError::bad_request(t("v.country")));
        }
        user.country = Some(c.clone());
    }
    if let Some(ref th) = body.theme {
        if !THEME_PREFERENCES.contains(&th.as_str()) {
            return Err(AppError::bad_request(t("err.validation")));
        }
        user.theme = Some(th.clone());
    }
    if let Some(v) = body.announce_email {
        user.announce_email = v;
    }
    if let Some(v) = body.balance_alert {
        user.balance_alert = v;
    }
    if let Some(v) = body.alert_email {
        user.alert_email = v;
    }
    if let Some(ref st) = body.avatar_style {
        if !is_avatar_style(st) {
            return Err(AppError::bad_request(t("err.validation")));
        }
        user.avatar_style = st.clone();
    }
    if let Some(v) = body.avatar_variant {
        if v < 0 || v >= AVATAR_VARIANTS {
            return Err(AppError::bad_request(t("err.validation")));
        }
        user.avatar_variant = v;
    }
    let row = state
        .db
        .query_one(
            r#"UPDATE "User"
               SET "name" = $1, "locale" = $2, "country" = $3, "theme" = $4,
                   "announceEmail" = $5, "balanceAlert" = $6, "alertEmail" = $7,
                   "avatarStyle" = $8, "avatarVariant" = $9, "updatedAt" = $10
               WHERE "id" = $11
               RETURNING *"#,
            db_params![
                user.name,
                user.locale,
                user.country,
                user.theme,
                user.announce_email,
                user.balance_alert,
                user.alert_email,
                user.avatar_style,
                user.avatar_variant,
                Utc::now(),
                user.id
            ],
        )
        .await?;
    let updated = UserRow::from_row(&row);
    Ok(Json(json!({ "user": to_me(&updated, None) })))
}

async fn list_sessions(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
) -> Json<Value> {
    let current = ctx
        .session_token
        .as_deref()
        .map(|tok| sha256_hex(tok.as_bytes()));
    let rows = list_user_sessions(&state, user.id).await;
    let items: Vec<Value> = rows
        .into_iter()
        .filter(|(_, s)| s.impersonator.is_none())
        .map(|(id, s)| {
            let ua = parse_user_agent(Some(&s.user_agent));
            let created = chrono::DateTime::from_timestamp_millis(s.created_at)
                .unwrap_or_else(Utc::now);
            let last_active = chrono::DateTime::from_timestamp_millis(s.last_active_at.unwrap_or(s.created_at))
                .unwrap_or(created);
            json!({
                "id": id,
                "os": ua.os,
                "browser": ua.browser,
                "device": ua.device,
                "ip": if s.ip.is_empty() { Value::Null } else { json!(s.ip) },
                "createdAt": iso(created),
                "lastActiveAt": iso(last_active),
                "current": current.as_deref() == Some(id.as_str()),
            })
        })
        .collect();
    Json(json!({ "items": items }))
}

async fn revoke_other_sessions(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
) -> Json<Value> {
    destroy_user_sessions(&state, user.id, ctx.session_token.as_deref()).await;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.session_revoke_all", None).await;
    Json(json!({ "ok": true }))
}

async fn revoke_session(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    if id.len() != 64 || !id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(AppError::bad_request(t("err.validation")));
    }
    if let Some(ref tok) = ctx.session_token {
        if id == sha256_hex(tok.as_bytes()) {
            return Err(AppError::bad_request(t("account.cannotRevokeCurrent")));
        }
    }
    if !destroy_user_session(&state, user.id, &id).await {
        return Err(AppError::not_found(t("account.sessionNotFound")));
    }
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.session_revoke", None).await;
    Ok(Json(json!({ "ok": true })))
}

async fn get_2fa(AuthUser(user): AuthUser) -> Json<Value> {
    let codes: Vec<String> = serde_json::from_str(&user.recovery_codes).unwrap_or_default();
    Json(json!({
        "enabled": user.totp_enabled_at.is_some(),
        "enabledAt": opt_iso(user.totp_enabled_at),
        "recoveryRemaining": codes.len(),
    }))
}

async fn setup_2fa(
    State(state): State<AppState>,
    OwnSessionUser(user): OwnSessionUser,
) -> Result<Json<Value>, AppError> {
    if user.totp_enabled_at.is_some() {
        return Err(AppError::conflict(t("twofa.alreadyEnabled")));
    }
    let site = state.settings.site().await;
    let secret = generate_totp_secret();
    let enc = state.crypto.encrypt(&secret).map_err(AppError::internal)?;
    state
        .db
        .execute(
            r#"UPDATE "User" SET "totpSecretEnc" = $1, "totpLastStep" = NULL, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![enc, Utc::now(), user.id],
        )
        .await?;
    Ok(Json(json!({
        "secret": secret,
        "otpauthUrl": otpauth_url(&secret, &user.email, &site.site_name),
    })))
}

#[derive(Deserialize)]
struct Enable2faBody {
    code: String,
}

async fn enable_2fa(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Json(body): Json<Enable2faBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "2fa-enable", &ctx.ip, 20, 900).await?;
    let code = body.code.trim();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::bad_request(t("twofa.codeSix")));
    }
    if user.totp_enabled_at.is_some() {
        return Err(AppError::conflict(t("twofa.alreadyEnabled")));
    }
    let enc = user
        .totp_secret_enc
        .as_deref()
        .ok_or_else(|| AppError::bad_request(t("twofa.setupFirst")))?;
    let secret = state.crypto.decrypt(enc).map_err(AppError::internal)?;
    let Some(step) = verify_totp(&secret, code, 1) else {
        return Err(AppError::bad_request(t("twofa.enableWrongCode")));
    };
    let recovery = generate_recovery_codes(8);
    let hashes: Vec<String> = recovery
        .iter()
        .map(|c| sha256_hex(c.as_bytes()))
        .collect();
    let hashes_json = serde_json::to_string(&hashes).unwrap_or_else(|_| "[]".into());
    let now = Utc::now();
    state
        .db
        .execute(
            r#"UPDATE "User" SET "totpEnabledAt" = $1, "totpLastStep" = $2, "recoveryCodes" = $3, "updatedAt" = $4 WHERE "id" = $5"#,
            db_params![now, step as i32, hashes_json, now, user.id],
        )
        .await?;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.2fa_enable", None).await;
    Ok(Json(json!({ "recoveryCodes": recovery })))
}

#[derive(Deserialize)]
struct Confirm2faBody {
    password: String,
    code: String,
}

async fn confirm_sensitive(
    state: &AppState,
    user: &UserRow,
    body: &Confirm2faBody,
) -> Result<(), AppError> {
    let code = body.code.trim();
    if body.password.is_empty() {
        return Err(AppError::bad_request(t("v.passwordRequired")));
    }
    if code.len() < 6 || code.len() > 16 {
        return Err(AppError::bad_request(t("twofa.codeRequired")));
    }
    if user.totp_enabled_at.is_none() {
        return Err(AppError::bad_request(t("twofa.notEnabled")));
    }
    if !verify_password(&user.password_hash, &body.password) {
        return Err(AppError::bad_request(t("twofa.wrongPassword")));
    }
    if !use_second_factor(state, user, code).await? {
        return Err(AppError::bad_request(t("twofa.invalidCode")));
    }
    Ok(())
}

async fn disable_2fa(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Json(body): Json<Confirm2faBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "2fa-disable", &ctx.ip, 20, 900).await?;
    confirm_sensitive(&state, &user, &body).await?;
    state
        .db
        .execute(
            r#"UPDATE "User" SET "totpEnabledAt" = NULL, "totpSecretEnc" = NULL, "totpLastStep" = NULL, "recoveryCodes" = '[]', "updatedAt" = $1 WHERE "id" = $2"#,
            db_params![Utc::now(), user.id],
        )
        .await?;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.2fa_disable", None).await;
    Ok(Json(json!({ "ok": true })))
}

async fn regenerate_recovery(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    OwnSessionUser(user): OwnSessionUser,
    Json(body): Json<Confirm2faBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "2fa-recovery", &ctx.ip, 20, 900).await?;
    confirm_sensitive(&state, &user, &body).await?;
    let recovery = generate_recovery_codes(8);
    let hashes: Vec<String> = recovery.iter().map(|c| sha256_hex(c.as_bytes())).collect();
    let hashes_json = serde_json::to_string(&hashes).unwrap_or_else(|_| "[]".into());
    state
        .db
        .execute(
            r#"UPDATE "User" SET "recoveryCodes" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![hashes_json, Utc::now(), user.id],
        )
        .await?;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.2fa_recovery", None).await;
    Ok(Json(json!({ "recoveryCodes": recovery })))
}

/// Helper used by public/config route (augmented with theme/popup/night-market helpers)
pub async fn build_base_public_config(state: &AppState, user_email: Option<&str>) -> Value {
    let site = state.settings.site().await;
    let icon = state.settings.site_icon().await;
    let icon_url = if icon.data.is_empty() {
        None
    } else {
        let ts = chrono::DateTime::parse_from_rfc3339(&icon.updated_at)
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        Some(format!("/api/site/icon?v={ts}"))
    };
    let mail = state.settings.mail().await;
    let legal = state.settings.legal().await;
    let oauth = active_providers(state).await;
    let maint = state.settings.maintenance().await;
    let mstate = maintenance_state(&maint, Utc::now().timestamp_millis());
    let maintenance_val = if mstate == "off" {
        Value::Null
    } else {
        json!({
            "enabled": maint.enabled,
            "title": maint.title,
            "message": maint.message,
            "scope": maint.scope,
            "startAt": maint.start_at,
            "endAt": maint.end_at,
            "startedAt": maintenance_started_at(&maint),
            "updates": maint.updates,
            "autoSchedule": maint.auto_schedule,
            "previewHours": maint.preview_hours,
            "state": mstate,
            "exempt": is_maintenance_exempt(&maint, user_email),
        })
    };
    let nm = state.settings.night_market().await;
    let night_market_enabled = nm.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
    json!({
        "nightMarketEnabled": night_market_enabled,
        "siteName": site.site_name,
        "icon": icon_url,
        "avatarApiBase": site.avatar_api_base,
        "nodeSwitchFee": site.node_switch_fee,
        "allowRegister": site.allow_register,
        "requireEmailVerification": site.require_email_verification,
        "allowTickets": site.allow_tickets,
        "signupBonus": site.signup_bonus,
        "emailDomainMode": site.email_domain_mode,
        "emailDomains": if site.email_domain_mode == "OFF" { Vec::<String>::new() } else { site.email_domains },
        "mailEnabled": is_mail_configured(&mail),
        "currency": site.currency,
        "footer": site.footer,
        "oauth": oauth,
        "legalRequireAgree": legal.require_agree,
        "affEnabled": site.aff_enabled,
        "affRateNew": site.aff_rate_new,
        "affRateRenew": site.aff_rate_renew,
        "marketEnabled": site.market_enabled,
        "marketFeeRate": site.market_fee_rate,
        "marketMinDays": site.market_min_days,
        "maintenance": maintenance_val,
    })
}
