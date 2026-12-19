use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

use crate::crypto::hash_password;
use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{
    append_set_cookie, create_session, default_page, default_page_size, destroy_user_session,
    destroy_user_sessions, list_user_sessions, log_activity, normalize_page, AdminUser,
    Impersonator, ReqCtx,
};
use crate::services::models::{
    change_balance_tx, find_user_by_id, PasskeyRow, UserRow,
};
use crate::services::night_market::{admin_user_night_market, reset_user_night_market};
use crate::services::oauth::{list_providers, ProviderInfo};
use crate::services::serializers::{has_password, to_admin_user, to_me, to_passkey};
use crate::shared::{
    is_valid_email, is_valid_username, iso, money_str, parse_ipv6_list, parse_user_agent,
};
use crate::state::AppState;

const ROLES: &[&str] = &["USER", "ADMIN"];
const USER_STATUSES: &[&str] = &["ACTIVE", "DISABLED"];

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn parse_decimal_val(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => s.trim().parse::<Decimal>().ok(),
        Value::Number(n) => n.to_string().parse::<Decimal>().ok(),
        _ => None,
    }
}

fn provider_view(providers: &[ProviderInfo], id: &str) -> Value {
    let p = providers.iter().find(|x| x.id == id);
    json!({
        "provider": id,
        "providerName": p.map(|x| x.name.as_str()).unwrap_or(id),
        "icon": p.and_then(|x| x.icon.as_deref()),
        "active": p.is_some_and(|x| x.active),
        "removed": p.is_none(),
    })
}

async fn load_user_aux(
    state: &AppState,
    user_ids: &[i32],
) -> Result<(HashMap<i32, i64>, HashMap<i32, Vec<String>>), AppError> {
    let mut inst_counts: HashMap<i32, i64> = HashMap::new();
    let mut oauth_by_user: HashMap<i32, Vec<String>> = HashMap::new();
    if user_ids.is_empty() {
        return Ok((inst_counts, oauth_by_user));
    }
    let placeholders: Vec<String> = (1..=user_ids.len()).map(|i| format!("${i}")).collect();
    let in_clause = placeholders.join(", ");
    let params: Vec<Param> = user_ids.iter().copied().map(Param::from).collect();

    let count_sql = format!(
        r#"SELECT "userId", COUNT(*) AS "cnt" FROM "Instance"
           WHERE "userId" IN ({in_clause}) AND "status" <> 'DELETED'
           GROUP BY "userId""#
    );
    for r in state.db.query_all(&count_sql, &params).await? {
        inst_counts.insert(r.i32("userId"), r.i64("cnt"));
    }

    let oauth_sql = format!(
        r#"SELECT "userId", "provider" FROM "OAuthAccount"
           WHERE "userId" IN ({in_clause})
           ORDER BY "createdAt" ASC"#
    );
    for r in state.db.query_all(&oauth_sql, &params).await? {
        oauth_by_user
            .entry(r.i32("userId"))
            .or_default()
            .push(r.str("provider"));
    }
    Ok((inst_counts, oauth_by_user))
}

async fn build_admin_user(
    state: &AppState,
    user: &UserRow,
    providers: &[ProviderInfo],
) -> Result<Value, AppError> {
    let (counts, oauth_map) = load_user_aux(state, &[user.id]).await?;
    let cnt = counts.get(&user.id).copied().unwrap_or(0);
    let oauth: Vec<Value> = oauth_map
        .get(&user.id)
        .map(|list| list.iter().map(|p| provider_view(providers, p)).collect())
        .unwrap_or_default();
    Ok(to_admin_user(user, cnt, oauth))
}

// ───────── Handlers ─────────

async fn verify_email(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let n = st
        .db
        .execute(
            r#"UPDATE "User" SET "emailVerifiedAt" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![Utc::now(), Utc::now(), id],
        )
        .await?;
    if n == 0 {
        return Err(AppError::not_found(t("user.notFound")));
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_verify_email",
        Some(&id.to_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListUsersQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

async fn list_users(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<ListUsersQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();

    if let Some(ref role) = q.role {
        if !role.is_empty() {
            if !ROLES.contains(&role.as_str()) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            params.push(Param::from(role.clone()));
            conds.push(format!(r#""role" = ${}"#, params.len()));
        }
    }
    if let Some(ref status) = q.status {
        if !status.is_empty() {
            if !USER_STATUSES.contains(&status.as_str()) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            params.push(Param::from(status.clone()));
            conds.push(format!(r#""status" = ${}"#, params.len()));
        }
    }
    if let Some(ref raw_q) = q.q {
        let search = raw_q.trim();
        if !search.is_empty() {
            let pat = format!("%{}%", search.to_ascii_lowercase());
            params.push(Param::from(pat));
            let p_idx = params.len();
            if search.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(uid) = search.parse::<i32>() {
                    params.push(Param::from(uid));
                    let id_idx = params.len();
                    conds.push(format!(
                        r#"(LOWER("username") LIKE ${p_idx} OR LOWER("email") LIKE ${p_idx} OR LOWER(COALESCE("name", '')) LIKE ${p_idx} OR "id" = ${id_idx})"#
                    ));
                } else {
                    conds.push(format!(
                        r#"(LOWER("username") LIKE ${p_idx} OR LOWER("email") LIKE ${p_idx} OR LOWER(COALESCE("name", '')) LIKE ${p_idx})"#
                    ));
                }
            } else {
                conds.push(format!(
                    r#"(LOWER("username") LIKE ${p_idx} OR LOWER("email") LIKE ${p_idx} OR LOWER(COALESCE("name", '')) LIKE ${p_idx})"#
                ));
            }
        }
    }

    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "User" {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");

    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let lim_idx = list_params.len();
    list_params.push(Param::from(offset));
    let off_idx = list_params.len();
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT * FROM "User" {where_sql} ORDER BY "id" DESC LIMIT ${lim_idx} OFFSET ${off_idx}"#
            ),
            &list_params,
        )
        .await?;
    let users: Vec<UserRow> = rows.iter().map(UserRow::from_row).collect();
    let user_ids: Vec<i32> = users.iter().map(|u| u.id).collect();
    let (counts, oauth_map) = load_user_aux(&st, &user_ids).await?;
    let providers = list_providers(&st.settings.oauth().await);

    let items: Vec<Value> = users
        .iter()
        .map(|u| {
            let cnt = counts.get(&u.id).copied().unwrap_or(0);
            let oauth: Vec<Value> = oauth_map
                .get(&u.id)
                .map(|list| list.iter().map(|p| provider_view(&providers, p)).collect())
                .unwrap_or_default();
            to_admin_user(u, cnt, oauth)
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn get_user_detail(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let providers = list_providers(&st.settings.oauth().await);
    let user_dto = build_admin_user(&st, &user, &providers).await?;

    let specs = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt", COALESCE(SUM("cpu"), 0) AS "cpu",
                      COALESCE(SUM("memory"), 0) AS "memory", COALESCE(SUM("disk"), 0) AS "disk"
               FROM "Instance" WHERE "userId" = $1 AND "status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?;
    let running = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "userId" = $1 AND "status" = 'RUNNING'"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    let ports = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "PortMapping" pm
               INNER JOIN "Instance" i ON i."id" = pm."instanceId"
               WHERE i."userId" = $1 AND i."status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    let sites = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "SiteBinding" sb
               INNER JOIN "Instance" i ON i."id" = sb."instanceId"
               WHERE i."userId" = $1 AND i."status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    let snapshots = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Snapshot" s
               INNER JOIN "Instance" i ON i."id" = s."instanceId"
               WHERE i."userId" = $1 AND i."status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    let spending = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "total" FROM "BalanceLog"
               WHERE "userId" = $1 AND "type" IN ('PURCHASE', 'RENEW', 'REFUND', 'TRANSFER', 'TRAFFIC', 'MARKET', 'SWITCH')"#,
            db_params![id],
        )
        .await?
        .opt_decimal("total");
    let recharge = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "total" FROM "BalanceLog"
               WHERE "userId" = $1 AND "type" IN ('RECHARGE', 'REDEEM')"#,
            db_params![id],
        )
        .await?
        .opt_decimal("total");
    let reg_ip = st
        .db
        .query_opt(
            r#"SELECT "ip" FROM "ActivityLog"
               WHERE "userId" = $1 AND "action" = 'auth.register'
               ORDER BY "createdAt" ASC, "id" ASC LIMIT 1"#,
            db_params![id],
        )
        .await?
        .and_then(|r| r.opt_str("ip"));

    let total_spend = spending
        .filter(|d| d.is_sign_negative())
        .map(|d| d.abs())
        .unwrap_or(Decimal::ZERO);

    Ok(Json(json!({
        "user": user_dto,
        "billing": {
            "totalSpend": money_str(total_spend),
            "totalRecharge": money_str(recharge.unwrap_or(Decimal::ZERO)),
        },
        "profile": {
            "registrationIp": reg_ip,
            "locale": user.locale,
            "country": user.country,
        },
        "usage": {
            "instances": specs.i64("cnt"),
            "running": running,
            "ports": ports,
            "sites": sites,
            "snapshots": snapshots,
            "cpu": specs.i64("cpu"),
            "memory": specs.i64("memory"),
            "disk": specs.i64("disk"),
        },
        "hasPassword": has_password(&user),
    })))
}

async fn get_user_instances(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let rows = st
        .db
        .query_all(
            r#"SELECT i."id", i."name", i."hostname", i."type", i."status", i."suspendReason",
                      i."publicIpv6", i."cpu", i."memory", i."disk", i."expiresAt", i."createdAt",
                      n."name" AS "nodeName",
                      pl."name" AS "planName",
                      img."name" AS "imageName", img."family" AS "imageFamily",
                      ip."address" AS "ipAddress"
               FROM "Instance" i
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               LEFT JOIN "Plan" pl ON pl."id" = i."planId"
               LEFT JOIN "Image" img ON img."id" = i."imageId"
               LEFT JOIN "IpAddress" ip ON ip."id" = i."ipAddressId"
               WHERE i."userId" = $1 AND i."status" <> 'DELETED'
               ORDER BY i."id" DESC"#,
            db_params![id],
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let v6s = parse_ipv6_list(r.opt_str("publicIpv6").as_deref());
            let ip = r.opt_str("ipAddress").or_else(|| v6s.into_iter().next());
            json!({
                "id": r.i32("id"),
                "name": r.str("name"),
                "hostname": r.str("hostname"),
                "type": r.str("type"),
                "status": r.str("status"),
                "suspendReason": r.opt_str("suspendReason"),
                "nodeName": r.str("nodeName"),
                "planName": r.opt_str("planName"),
                "imageName": r.opt_str("imageName"),
                "family": r.opt_str("imageFamily"),
                "ip": ip,
                "cpu": r.i32("cpu"),
                "memory": r.i32("memory"),
                "disk": r.i32("disk"),
                "expiresAt": iso(r.datetime("expiresAt")),
                "createdAt": iso(r.datetime("createdAt")),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

async fn get_user_night_market(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Json(admin_user_night_market(&st, id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResetNightMarketBody {
    period_id: i32,
    offer_ids: Vec<i32>,
}

async fn post_user_night_market_reset(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<ResetNightMarketBody>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 || body.period_id <= 0 || body.offer_ids.len() > 6 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let uniq: HashSet<i32> = body.offer_ids.iter().copied().collect();
    if uniq.len() != body.offer_ids.len() || body.offer_ids.iter().any(|&x| x <= 0) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let result = reset_user_night_market(&st, id, body.period_id, &body.offer_ids).await?;
    let retained = result["retainedOffers"].as_u64().unwrap_or(0);
    let canceled = result["canceledInvoices"].as_u64().unwrap_or(0);
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_night_market_reset",
        Some(&format!(
            "user #{id}; period #{}; retained={retained}; canceledInvoices={canceled}",
            body.period_id
        )),
    )
    .await;
    Ok(Json(result))
}

async fn get_user_sessions(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let rows = list_user_sessions(&st, id).await;
    let mut items: Vec<(String, Value)> = rows
        .into_iter()
        .map(|(sid, s)| {
            let ua = parse_user_agent(Some(&s.user_agent));
            let created = chrono::DateTime::from_timestamp_millis(s.created_at)
                .map(iso)
                .unwrap_or_default();
            let last_active = chrono::DateTime::from_timestamp_millis(
                s.last_active_at.unwrap_or(s.created_at),
            )
            .map(iso)
            .unwrap_or_default();
            let dto = json!({
                "id": sid,
                "browser": ua.browser,
                "os": ua.os,
                "device": ua.device,
                "ip": if s.ip.is_empty() { None } else { Some(s.ip) },
                "createdAt": created,
                "lastActiveAt": last_active,
                "impersonatedBy": s.impersonator.map(|imp| imp.username),
            });
            (last_active, dto)
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    let out: Vec<Value> = items.into_iter().map(|(_, v)| v).collect();
    Ok(Json(json!({ "items": out })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RevokeSessionsBody {
    session_id: Option<String>,
}

async fn revoke_user_sessions(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<RevokeSessionsBody>>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let body = body.map(|b| b.0).unwrap_or_default();
    if let Some(ref sid) = body.session_id {
        if sid.len() != 64 || !sid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let count = if let Some(ref sid) = body.session_id {
        if destroy_user_session(&st, id, sid).await { 1 } else { 0 }
    } else {
        let is_self = id == admin.id;
        let current_len = list_user_sessions(&st, id).await.len();
        let cnt = current_len.saturating_sub(if is_self { 1 } else { 0 });
        destroy_user_sessions(
            &st,
            id,
            if is_self { ctx.0.session_token.as_deref() } else { None },
        )
        .await;
        cnt
    };
    let action = if body.session_id.is_some() {
        "admin.user_session_revoke"
    } else {
        "admin.user_sessions_revoke"
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        action,
        Some(&format!("{} {count}", user.username)),
    )
    .await;
    Ok(Json(json!({ "count": count })))
}

async fn get_user_security(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let passkeys: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "Passkey" WHERE "userId" = $1 ORDER BY "id" ASC"#,
            db_params![id],
        )
        .await?
        .iter()
        .map(PasskeyRow::from_row)
        .map(|p| to_passkey(&p))
        .collect();
    let recovery: Vec<String> = serde_json::from_str(&user.recovery_codes).unwrap_or_default();
    Ok(Json(json!({
        "twofa": {
            "enabled": user.totp_enabled_at.is_some(),
            "enabledAt": user.totp_enabled_at.map(iso),
            "recoveryRemaining": recovery.len(),
        },
        "passkeys": passkeys,
    })))
}

async fn disable_user_2fa(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    if user.totp_enabled_at.is_none() && user.totp_secret_enc.is_none() {
        return Err(AppError::bad_request(t("twofa.notEnabled")));
    }
    st.db
        .execute(
            r#"UPDATE "User"
               SET "totpEnabledAt" = NULL, "totpSecretEnc" = NULL, "totpLastStep" = NULL,
                   "recoveryCodes" = '[]', "updatedAt" = $1
               WHERE "id" = $2"#,
            db_params![Utc::now(), id],
        )
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_2fa_disable",
        Some(&user.username),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_user_passkeys(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let count = st
        .db
        .execute(r#"DELETE FROM "Passkey" WHERE "userId" = $1"#, db_params![id])
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_passkeys_remove",
        Some(&format!("{} {count}", user.username)),
    )
    .await;
    Ok(Json(json!({ "count": count })))
}

async fn delete_user_passkey(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, pid)): Path<(i32, i32)>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 || pid <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let row = st
        .db
        .query_opt(
            r#"SELECT "id", "name" FROM "Passkey" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![pid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("passkey.notFound")))?;
    let name = row.str("name");
    st.db
        .execute(r#"DELETE FROM "Passkey" WHERE "id" = $1"#, db_params![pid])
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_passkey_remove",
        Some(&format!("{} {name}", user.username)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn get_user_oauth(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let providers = list_providers(&st.settings.oauth().await);
    let rows = st
        .db
        .query_all(
            r#"SELECT "id", "provider", "providerId", "email", "name", "createdAt"
               FROM "OAuthAccount" WHERE "userId" = $1 ORDER BY "createdAt" ASC"#,
            db_params![id],
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let prov = r.str("provider");
            let mut v = provider_view(&providers, &prov);
            if let Some(obj) = v.as_object_mut() {
                obj.insert("id".into(), json!(r.i32("id")));
                obj.insert("providerId".into(), json!(r.str("providerId")));
                obj.insert("email".into(), json!(r.opt_str("email")));
                obj.insert("name".into(), json!(r.opt_str("name")));
                obj.insert("createdAt".into(), json!(iso(r.datetime("createdAt"))));
            }
            v
        })
        .collect();
    Ok(Json(json!({
        "hasPassword": has_password(&user),
        "items": items,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateUserBody {
    email: String,
    username: String,
    password: String,
    #[serde(default = "default_role")]
    role: String,
    balance: Option<Value>,
    remark: Option<String>,
}

fn default_role() -> String {
    "USER".to_string()
}

async fn create_user(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<CreateUserBody>,
) -> Result<Json<Value>, AppError> {
    let email = body.email.trim().to_ascii_lowercase();
    let username = body.username.trim().to_ascii_lowercase();
    if !is_valid_email(&email) {
        return Err(AppError::bad_request(t("v.email")));
    }
    if !is_valid_username(&username) {
        return Err(AppError::bad_request(t("v.username")));
    }
    if body.password.len() < 8 {
        return Err(AppError::bad_request(t("v.passwordMin")));
    }
    if !ROLES.contains(&body.role.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let remark = body
        .remark
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if remark.as_ref().is_some_and(|s| s.chars().count() > 200) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let opening_bal = match &body.balance {
        Some(v) if !v.is_null() => {
            let d = parse_decimal_val(v)
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            if d > Decimal::ZERO { Some(d) } else { None }
        }
        _ => None,
    };

    let exists = st
        .db
        .query_opt(
            r#"SELECT "id" FROM "User" WHERE "email" = $1 OR "username" = $2 LIMIT 1"#,
            db_params![email.clone(), username.clone()],
        )
        .await?;
    if exists.is_some() {
        return Err(AppError::conflict(t("user.exists")));
    }

    let pw_hash = hash_password(&body.password).map_err(AppError::internal)?;
    let now = Utc::now();
    let mut tx = st.db.begin().await?;
    let row = tx
        .query_one(
            r#"INSERT INTO "User" ("email", "username", "passwordHash", "emailVerifiedAt", "role", "remark", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               RETURNING *"#,
            db_params![email, username, pw_hash, now, body.role, remark, now, now],
        )
        .await?;
    let mut user = UserRow::from_row(&row);
    if let Some(bal) = opening_bal {
        let new_bal = change_balance_tx(&mut tx, user.id, bal, "ADJUST", &t("log.openingBonus")).await?;
        user.balance = new_bal;
    }
    tx.commit().await?;

    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_create",
        Some(&user.username),
    )
    .await;
    let providers = list_providers(&st.settings.oauth().await);
    Ok(Json(build_admin_user(&st, &user, &providers).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchUserBody {
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    name: Option<Option<String>>,
    email_verified: Option<bool>,
    role: Option<String>,
    status: Option<String>,
    password: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    remark: Option<Option<String>>,
}

async fn patch_user(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<PatchUserBody>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let email = match &body.email {
        Some(e) => {
            let norm = e.trim().to_ascii_lowercase();
            if !is_valid_email(&norm) {
                return Err(AppError::bad_request(t("v.email")));
            }
            Some(norm)
        }
        None => None,
    };
    if let Some(ref r) = body.role {
        if !ROLES.contains(&r.as_str()) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    if let Some(ref s) = body.status {
        if !USER_STATUSES.contains(&s.as_str()) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let password = match body.password.as_deref() {
        Some("") | None => None,
        Some(pw) => {
            if pw.len() < 8 {
                return Err(AppError::bad_request(t("v.passwordMin")));
            }
            Some(pw.to_string())
        }
    };
    let name_opt = match &body.name {
        Some(Some(s)) => {
            let trimmed = s.trim().to_string();
            if trimmed.chars().count() > 32 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            Some(if trimmed.is_empty() { None } else { Some(trimmed) })
        }
        Some(None) => Some(None),
        None => None,
    };
    let remark_opt = match &body.remark {
        Some(Some(s)) => {
            let trimmed = s.trim().to_string();
            if trimmed.chars().count() > 200 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            Some(if trimmed.is_empty() { None } else { Some(trimmed) })
        }
        Some(None) => Some(None),
        None => None,
    };

    if id == admin.id
        && (body.role.as_deref() == Some("USER") || body.status.as_deref() == Some("DISABLED"))
    {
        return Err(AppError::bad_request(t("user.cannotDemoteSelf")));
    }
    let current = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    if let Some(ref em) = email {
        if em != &current.email {
            let dup = st
                .db
                .query_opt(r#"SELECT "id" FROM "User" WHERE "email" = $1"#, db_params![em.clone()])
                .await?;
            if dup.is_some() {
                return Err(AppError::conflict(t("user.exists")));
            }
        }
    }

    let next_email = email.clone().unwrap_or_else(|| current.email.clone());
    let next_name = match name_opt {
        Some(v) => v,
        None => current.name.clone(),
    };
    let next_verified = match body.email_verified {
        Some(true) => Some(current.email_verified_at.unwrap_or_else(Utc::now)),
        Some(false) => None,
        None => current.email_verified_at,
    };
    let next_role = body.role.clone().unwrap_or_else(|| current.role.clone());
    let next_status = body.status.clone().unwrap_or_else(|| current.status.clone());
    let next_pw = match &password {
        Some(pw) => hash_password(pw).map_err(AppError::internal)?,
        None => current.password_hash.clone(),
    };
    let next_remark = match remark_opt {
        Some(v) => v,
        None => current.remark.clone(),
    };

    let row = st
        .db
        .query_one(
            r#"UPDATE "User"
               SET "email" = $1, "name" = $2, "emailVerifiedAt" = $3, "role" = $4,
                   "status" = $5, "passwordHash" = $6, "remark" = $7, "updatedAt" = $8
               WHERE "id" = $9
               RETURNING *"#,
            db_params![
                next_email,
                next_name,
                next_verified,
                next_role.clone(),
                next_status.clone(),
                next_pw,
                next_remark,
                Utc::now(),
                id
            ],
        )
        .await?;
    let user = UserRow::from_row(&row);

    let role_changed = body.role.as_deref().is_some_and(|r| r != current.role);
    if password.is_some() || body.status.as_deref() == Some("DISABLED") || role_changed {
        destroy_user_sessions(
            &st,
            id,
            if id == admin.id { ctx.0.session_token.as_deref() } else { None },
        )
        .await;
    }

    let detail_json = json!({
        "email": email,
        "name": body.name,
        "emailVerified": body.email_verified,
        "role": body.role,
        "status": body.status,
        "remark": body.remark,
        "password": password.as_ref().map(|_| "***"),
    });
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_update",
        Some(&format!("{} {detail_json}", user.username)),
    )
    .await;

    let providers = list_providers(&st.settings.oauth().await);
    Ok(Json(build_admin_user(&st, &user, &providers).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BalanceBody {
    amount: Value,
    #[serde(rename = "type", default = "default_recharge")]
    kind: String,
    description: Option<String>,
}

fn default_recharge() -> String {
    "RECHARGE".to_string()
}

async fn adjust_balance(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<BalanceBody>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let amount = parse_decimal_val(&body.amount)
        .filter(|d| !d.is_zero())
        .ok_or_else(|| AppError::bad_request(t("v.amountNonZero")))?;
    if !matches!(body.kind.as_str(), "RECHARGE" | "ADJUST") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let desc = body
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if desc.as_ref().is_some_and(|s| s.chars().count() > 200) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let default_desc = if body.kind == "RECHARGE" {
        t("log.adminRecharge")
    } else {
        t("log.adminAdjust")
    };
    let final_desc = desc.as_deref().unwrap_or(&default_desc);

    let mut tx = st.db.begin().await?;
    let balance = crate::services::models::change_balance_tx_allow_negative(
        &mut tx,
        id,
        amount,
        &body.kind,
        final_desc,
    )
    .await?;
    tx.commit().await?;

    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_balance",
        Some(&format!("#{id} {}", money_str(amount))),
    )
    .await;
    Ok(Json(json!({ "balance": money_str(balance) })))
}

async fn impersonate_user(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<(HeaderMap, Json<Value>), AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if ctx
        .0
        .session
        .as_ref()
        .and_then(|s| s.impersonator.as_ref())
        .is_some()
    {
        return Err(AppError::bad_request(t("user.alreadyImpersonating")));
    }
    let target = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    if target.id == admin.id {
        return Err(AppError::bad_request(t("user.cannotImpersonateSelf")));
    }
    let orig_token = ctx
        .0
        .session_token
        .clone()
        .ok_or_else(|| AppError::unauthorized(t("err.unauthorized")))?;
    let (_tok, cookie) = create_session(
        &st,
        &ctx.0,
        &target,
        Some(Impersonator {
            id: admin.id,
            username: admin.username.clone(),
            token: orig_token,
        }),
    )
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.impersonate",
        Some(&target.username),
    )
    .await;
    let mut headers = HeaderMap::new();
    append_set_cookie(&mut headers, cookie);
    Ok((
        headers,
        Json(json!({
            "user": to_me(&target, Some((admin.id, &admin.username))),
        })),
    ))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/users", get(list_users).post(create_user))
        .route("/api/admin/users/{id}", get(get_user_detail).patch(patch_user))
        .route("/api/admin/users/{id}/verify-email", post(verify_email))
        .route("/api/admin/users/{id}/instances", get(get_user_instances))
        .route("/api/admin/users/{id}/night-market", get(get_user_night_market))
        .route(
            "/api/admin/users/{id}/night-market/reset",
            post(post_user_night_market_reset),
        )
        .route("/api/admin/users/{id}/sessions", get(get_user_sessions))
        .route("/api/admin/users/{id}/sessions/revoke", post(revoke_user_sessions))
        .route("/api/admin/users/{id}/security", get(get_user_security))
        .route("/api/admin/users/{id}/2fa/disable", post(disable_user_2fa))
        .route("/api/admin/users/{id}/passkeys", delete(delete_user_passkeys))
        .route("/api/admin/users/{id}/passkeys/{pid}", delete(delete_user_passkey))
        .route("/api/admin/users/{id}/oauth", get(get_user_oauth))
        .route("/api/admin/users/{id}/balance", post(adjust_balance))
        .route("/api/admin/users/{id}/impersonate", post(impersonate_user))
}
