use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{
    check_rate_limit, default_page, default_page_size, log_activity, normalize_page, AdminUser,
    ConsoleUser, ReqCtx, RequestContext,
};
use crate::services::models::RealNameRow;
use crate::services::realname::{
    certify_config, certify_url, id_number_error, id_number_hash, initialize_certify, mask_id,
    mask_name, normalize_id, query_certify, real_name_error, refresh_certify, sign_params,
    CertifyConfig, CERTIFY_TTL_MS, REUSE_MS,
};
use crate::settings::{RealnameSettings, SettingKey};
use crate::shared::{iso, opt_iso};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/realname", get(get_realname).post(submit_realname))
        .route("/api/realname/check", post(check_realname))
        .route("/api/admin/realname", get(admin_list_realname))
        .route("/api/admin/realname/{id}", get(admin_get_realname))
        .route("/api/admin/realname/{id}/revoke", post(admin_revoke_realname))
        .route(
            "/api/admin/realname-settings",
            get(admin_get_settings).put(admin_put_settings),
        )
        .route("/api/admin/realname-settings/test", post(admin_test_settings))
}

fn unavailable() -> AppError {
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "REALNAME_UNAVAILABLE",
        t("realname.unavailable"),
    )
}

fn return_url(state: &AppState, ctx: &RequestContext) -> String {
    format!("{}/console/account?tab=realname", ctx.panel_url(state))
}

fn view_realname(v: Option<&RealNameRow>, cfg: Option<&CertifyConfig>) -> Value {
    let Some(v) = v else {
        return json!({ "status": "NONE", "available": cfg.is_some() });
    };
    let pending = v.status == "PENDING"
        && v.certify_id.is_some()
        && Utc::now().timestamp_millis() - v.submitted_at.timestamp_millis() < CERTIFY_TTL_MS;
    let url = if pending {
        cfg.and_then(|c| v.certify_id.as_deref().and_then(|cid| certify_url(c, cid)))
    } else {
        None
    };
    json!({
        "status": v.status,
        "nameMasked": v.name_masked,
        "idNumberMasked": v.id_number_masked,
        "reason": v.reason,
        "submittedAt": iso(v.submitted_at),
        "reviewedAt": opt_iso(v.reviewed_at),
        "available": cfg.is_some(),
        "certifyUrl": url,
    })
}

async fn get_realname(
    State(state): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "RealNameVerification" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .map(|r| RealNameRow::from_row(&r));
    let s = state.settings.realname().await;
    let cfg = certify_config(&state, &s);
    Ok(Json(view_realname(row.as_ref(), cfg.as_ref())))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmitBody {
    real_name: String,
    id_number: String,
}

async fn submit_realname(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<SubmitBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "realname-submit", &user.id.to_string(), 5, 86400).await?;
    let s = state.settings.realname().await;
    let cfg = certify_config(&state, &s).ok_or_else(unavailable)?;
    if body.real_name.chars().count() > 64 || body.id_number.chars().count() > 32 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    if let Some(err) = real_name_error(&body.real_name) {
        return Err(AppError::bad_request(err));
    }
    if let Some(err) = id_number_error(&body.id_number) {
        return Err(AppError::bad_request(err));
    }
    let id = normalize_id(&body.id_number);
    let name = body.real_name.trim().to_string();
    let hash = id_number_hash(&state.config.app_secret, &id);

    let prev = state
        .db
        .query_opt(
            r#"SELECT * FROM "RealNameVerification" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .map(|r| RealNameRow::from_row(&r));
    if let Some(ref p) = prev {
        if p.status == "APPROVED" {
            return Err(AppError::conflict(t("realname.alreadyApproved")));
        }
        if p.status == "PENDING"
            && p.certify_id.is_some()
            && p.id_number_hash == hash
            && state.crypto.decrypt(&p.real_name_enc).ok().as_deref() == Some(name.as_str())
            && Utc::now().timestamp_millis() - p.submitted_at.timestamp_millis() < REUSE_MS
        {
            return Ok(Json(view_realname(Some(p), Some(&cfg))));
        }
    }
    let taken = state
        .db
        .query_opt(
            r#"SELECT "id" FROM "RealNameVerification" WHERE "idNumberHash" = $1 AND "userId" <> $2 AND "status" = 'APPROVED' LIMIT 1"#,
            db_params![hash.clone(), user.id],
        )
        .await?
        .is_some();
    if taken {
        return Err(AppError::conflict(t("realname.idTakenSubmit")));
    }
    let rurl = return_url(&state, &ctx);
    let cid = initialize_certify(&state, &cfg, &name, &id, &rurl)
        .await
        .map_err(|e| AppError::bad_request(e.message))?;
    let name_enc = state.crypto.encrypt(&name).map_err(AppError::internal)?;
    let id_enc = state.crypto.encrypt(&id).map_err(AppError::internal)?;
    let nm = mask_name(&name);
    let im = mask_id(&id);
    let now = Utc::now();

    let row = if prev.is_some() {
        state
            .db
            .query_one(
                r#"UPDATE "RealNameVerification"
                   SET "realNameEnc" = $1, "idNumberEnc" = $2, "nameMasked" = $3, "idNumberMasked" = $4,
                       "idNumberHash" = $5, "status" = 'PENDING', "certifyId" = $6, "reason" = NULL,
                       "submittedAt" = $7, "reviewedAt" = NULL, "reviewerId" = NULL
                   WHERE "userId" = $8
                   RETURNING *"#,
                db_params![name_enc, id_enc, nm, im, hash, cid, now, user.id],
            )
            .await?
    } else {
        state
            .db
            .query_one(
                r#"INSERT INTO "RealNameVerification"
                   ("userId", "realNameEnc", "idNumberEnc", "nameMasked", "idNumberMasked", "idNumberHash", "status", "certifyId", "submittedAt")
                   VALUES ($1, $2, $3, $4, $5, $6, 'PENDING', $7, $8)
                   RETURNING *"#,
                db_params![user.id, name_enc, id_enc, nm, im, hash, cid, now],
            )
            .await?
    };
    let v = RealNameRow::from_row(&row);
    log_activity(&state, Some(&ctx.ip), Some(user.id), "realname.submit", Some(&v.name_masked)).await;
    Ok(Json(view_realname(Some(&v), Some(&cfg))))
}

async fn check_realname(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "realname-check", &user.id.to_string(), 60, 60).await?;
    let s = state.settings.realname().await;
    let cfg = certify_config(&state, &s).ok_or_else(unavailable)?;
    let before = state
        .db
        .query_opt(
            r#"SELECT "status" FROM "RealNameVerification" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .map(|r| r.str("status"));
    let v = refresh_certify(&state, user.id, &cfg).await?;
    if before.as_deref() == Some("PENDING") && v.as_ref().map(|x| x.status.as_str()) == Some("APPROVED") {
        let masked = v.as_ref().map(|x| x.name_masked.as_str());
        log_activity(&state, Some(&ctx.ip), Some(user.id), "realname.approved", masked).await;
    }
    Ok(Json(view_realname(v.as_ref(), Some(&cfg))))
}

// ───────── Admin Routes ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminListQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

async fn admin_list_realname(
    State(state): State<AppState>,
    AdminUser(_admin): AdminUser,
    Query(q): Query<AdminListQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut conds = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(ref st) = q.status {
        if !matches!(st.as_str(), "PENDING" | "APPROVED" | "REJECTED") {
            return Err(AppError::bad_request(t("err.validation")));
        }
        params.push(Param::from(st.clone()));
        conds.push(format!(r#"rv."status" = ${}"#, params.len()));
    }
    if let Some(ref search) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", search.to_ascii_lowercase())));
        conds.push(format!(r#"LOWER(u."email") LIKE ${}"#, params.len()));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let count_sql = format!(
        r#"SELECT COUNT(*) AS cnt FROM "RealNameVerification" rv JOIN "User" u ON u."id" = rv."userId" {where_sql}"#
    );
    let total = state.db.query_one(&count_sql, params.clone()).await?.i64("cnt");

    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let lim_idx = list_params.len();
    list_params.push(Param::from(offset));
    let off_idx = list_params.len();
    let list_sql = format!(
        r#"SELECT rv.*, u."email" AS "userEmail", u."username" AS "userUsername"
           FROM "RealNameVerification" rv
           JOIN "User" u ON u."id" = rv."userId"
           {where_sql}
           ORDER BY rv."submittedAt" DESC
           LIMIT ${lim_idx} OFFSET ${off_idx}"#
    );
    let rows = state.db.query_all(&list_sql, list_params).await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let v = RealNameRow::from_row(r);
            json!({
                "id": v.id,
                "userId": v.user_id,
                "nameMasked": v.name_masked,
                "idNumberMasked": v.id_number_masked,
                "status": v.status,
                "reason": v.reason,
                "submittedAt": iso(v.submitted_at),
                "reviewedAt": opt_iso(v.reviewed_at),
                "user": {
                    "id": v.user_id,
                    "email": r.str("userEmail"),
                    "username": r.str("userUsername"),
                },
            })
        })
        .collect();
    let count_rows = state
        .db
        .query_all(
            r#"SELECT "status", COUNT(*) AS cnt FROM "RealNameVerification" GROUP BY "status""#,
            db_params![],
        )
        .await?;
    let mut counts = serde_json::Map::new();
    for r in count_rows {
        counts.insert(r.str("status"), json!(r.i64("cnt")));
    }
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
        "counts": counts,
    })))
}

async fn admin_get_realname(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let r = state
        .db
        .query_opt(
            r#"SELECT rv.*, u."email" AS "userEmail", u."username" AS "userUsername", u."createdAt" AS "userCreatedAt"
               FROM "RealNameVerification" rv
               JOIN "User" u ON u."id" = rv."userId"
               WHERE rv."id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("realname.notFound")))?;
    let v = RealNameRow::from_row(&r);
    let user_email = r.str("userEmail");
    log_activity(
        &state,
        Some(&ctx.ip),
        Some(admin.id),
        "admin.realname_view",
        Some(&user_email),
    )
    .await;
    Ok(Json(json!({
        "id": v.id,
        "userId": v.user_id,
        "nameMasked": v.name_masked,
        "idNumberMasked": v.id_number_masked,
        "status": v.status,
        "reason": v.reason,
        "submittedAt": iso(v.submitted_at),
        "reviewedAt": opt_iso(v.reviewed_at),
        "user": {
            "id": v.user_id,
            "email": user_email,
            "username": r.str("userUsername"),
            "createdAt": iso(r.datetime("userCreatedAt")),
        },
        "realName": state.crypto.decrypt(&v.real_name_enc).unwrap_or_default(),
        "idNumber": state.crypto.decrypt(&v.id_number_enc).unwrap_or_default(),
    })))
}

#[derive(Deserialize)]
struct RevokeBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn admin_revoke_realname(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<RevokeBody>,
) -> Result<Json<Value>, AppError> {
    let reason = body.reason.as_deref().map(str::trim).unwrap_or("");
    if reason.is_empty() {
        return Err(AppError::bad_request(t("realname.reasonRequired")));
    }
    if reason.chars().count() > 200 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    let row = state
        .db
        .query_opt(
            r#"SELECT rv."id", u."email" FROM "RealNameVerification" rv JOIN "User" u ON u."id" = rv."userId" WHERE rv."id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("realname.notFound")))?;
    let email = row.str("email");
    let updated = state
        .db
        .execute(
            r#"UPDATE "RealNameVerification" SET "status" = 'REJECTED', "reason" = $1, "reviewedAt" = $2, "reviewerId" = $3
               WHERE "id" = $4 AND "status" = 'APPROVED'"#,
            db_params![reason, Utc::now(), admin.id, id],
        )
        .await?;
    if updated == 0 {
        return Err(AppError::conflict(t("realname.revokeApprovedOnly")));
    }
    log_activity(
        &state,
        Some(&ctx.ip),
        Some(admin.id),
        "admin.realname_revoke",
        Some(&format!("{email}: {reason}")),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

fn public_settings(s: &RealnameSettings, state: &AppState, ctx: &RequestContext) -> Value {
    json!({
        "enabled": s.enabled,
        "appId": s.app_id,
        "alipayPublicKey": s.alipay_public_key,
        "gateway": s.gateway,
        "bizCode": s.biz_code,
        "hasPrivateKey": !s.private_key_enc.is_empty(),
        "returnUrl": return_url(state, ctx),
    })
}

async fn admin_get_settings(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    AdminUser(_admin): AdminUser,
) -> Json<Value> {
    let s = state.settings.realname().await;
    Json(public_settings(&s, &state, &ctx))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutSettingsBody {
    enabled: bool,
    app_id: String,
    #[serde(default)]
    private_key: Option<String>,
    alipay_public_key: String,
    gateway: String,
    biz_code: String,
}

async fn admin_put_settings(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<PutSettingsBody>,
) -> Result<Json<Value>, AppError> {
    let app_id = body.app_id.trim().to_string();
    if app_id.len() > 32 || !app_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::bad_request(t("realname.appIdDigits")));
    }
    let gateway = body.gateway.trim().to_string();
    let gw_ok = gateway.len() <= 255
        && url::Url::parse(&gateway)
            .ok()
            .is_some_and(|u| matches!(u.scheme(), "http" | "https"));
    if !gw_ok {
        return Err(AppError::bad_request(t("realname.gatewayInvalid")));
    }
    if !matches!(
        body.biz_code.as_str(),
        "FACE" | "CERT_PHOTO" | "CERT_PHOTO_FACE" | "SMART_FACE"
    ) {
        return Err(AppError::bad_request(t("err.validation")));
    }
    let pk_input = body.private_key.as_deref().map(str::trim).unwrap_or("");
    if pk_input.len() > 8192 || body.alipay_public_key.trim().len() > 4096 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    if !pk_input.is_empty() {
        let mut test_map = BTreeMap::new();
        test_map.insert("test".into(), "1".into());
        if sign_params(&test_map, pk_input).is_err() {
            return Err(AppError::bad_request(t("realname.privateKeyInvalid")));
        }
    }
    let prev = state.settings.realname().await;
    let private_key_enc = if !pk_input.is_empty() {
        state.crypto.encrypt(pk_input).map_err(AppError::internal)?
    } else {
        prev.private_key_enc
    };
    let pub_key = body.alipay_public_key.trim().to_string();
    if body.enabled && (app_id.is_empty() || private_key_enc.is_empty() || pub_key.is_empty()) {
        return Err(AppError::bad_request(t("realname.configIncomplete")));
    }
    let next = RealnameSettings {
        enabled: body.enabled,
        app_id: app_id.clone(),
        private_key_enc,
        alipay_public_key: pub_key,
        gateway,
        biz_code: body.biz_code,
    };
    state
        .settings
        .set_typed(SettingKey::Realname, &next)
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let detail = format!(
        "{} · APPID {}{}",
        if body.enabled { "on" } else { "off" },
        if app_id.is_empty() { "-" } else { &app_id },
        if !pk_input.is_empty() { " · private key updated" } else { "" }
    );
    log_activity(
        &state,
        Some(&ctx.ip),
        Some(admin.id),
        "admin.realname_settings",
        Some(&detail),
    )
    .await;
    Ok(Json(public_settings(&next, &state, &ctx)))
}

async fn admin_test_settings(
    State(state): State<AppState>,
    AdminUser(_admin): AdminUser,
) -> Result<Json<Value>, AppError> {
    let mut s = state.settings.realname().await;
    s.enabled = true;
    let cfg = certify_config(&state, &s).ok_or_else(|| AppError::bad_request(t("realname.saveFirst")))?;
    match query_certify(&state, &cfg, "paledove-config-test").await {
        Ok(_) => Ok(Json(json!({ "ok": true, "message": t("realname.testOk") }))),
        Err(e) => {
            if e.code == "40004" {
                return Ok(Json(json!({
                    "ok": true,
                    "message": t_vars("realname.testOkWith", &[("message", &e.message)]),
                })));
            }
            if e.sub_code == "isv.insufficient-isv-permissions" {
                return Err(AppError::bad_request(t("realname.noPermission")));
            }
            Err(AppError::bad_request(e.message))
        }
    }
}
