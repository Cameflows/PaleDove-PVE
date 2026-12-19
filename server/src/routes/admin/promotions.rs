use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use axum::extract::{Path, Query, State};
use axum::routing::{delete, get};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use regex::Regex;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::billing::generate_redeem_code;
use crate::services::coupons::{
    generate_coupon_code, normalize_coupon_code, to_coupon_usage_json,
};
use crate::services::models::{CouponRow, RedeemCodeRow};
use crate::services::serializers::{to_coupon, to_redeem_code};
use crate::shared::{money_str, BILLING_CYCLES};
use crate::state::AppState;

const COUPON_TYPES: &[&str] = &["PERCENT", "AMOUNT"];
const COUPON_SCOPES: &[&str] = &["NEW", "RENEW", "ALL"];
const COUPON_MODES: &[&str] = &["ONCE", "RECURRING"];

fn valid_code(code: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Z0-9_-]{3,32}$").unwrap())
        .is_match(code)
}

fn parse_pos_decimal(v: &Value) -> Result<Decimal, AppError> {
    let d = match v {
        Value::String(s) => s.trim().parse::<Decimal>().ok(),
        Value::Number(n) => n.to_string().parse::<Decimal>().ok(),
        _ => None,
    }
    .ok_or_else(|| AppError::bad_request(t("v.amountPositive")))?;
    if d <= Decimal::ZERO {
        return Err(AppError::bad_request(t("v.amountPositive")));
    }
    Ok(d)
}

fn parse_opt_pos_decimal(v: Option<&Value>) -> Result<Option<Decimal>, AppError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(other) => Ok(Some(parse_pos_decimal(other)?)),
    }
}

fn parse_opt_count(v: Option<&Value>) -> Result<Option<i32>, AppError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(x) => {
            let n = x
                .as_i64()
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            if !(1..=1_000_000).contains(&n) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            Ok(Some(n as i32))
        }
    }
}

fn parse_opt_date(v: Option<&Value>) -> Result<Option<DateTime<Utc>>, AppError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => DateTime::parse_from_rfc3339(s.trim())
            .map(|d| Some(d.with_timezone(&Utc)))
            .map_err(|_| AppError::bad_request(t("err.badRequest"))),
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(DateTime::<Utc>::from_timestamp_millis)
            .map(Some)
            .ok_or_else(|| AppError::bad_request(t("err.badRequest"))),
        _ => Err(AppError::bad_request(t("err.badRequest"))),
    }
}

fn parse_id_list(v: Option<&Value>) -> Result<Option<Value>, AppError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            if arr.len() > 500 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for x in arr {
                let n = x
                    .as_i64()
                    .filter(|&k| k > 0 && k <= i32::MAX as i64)
                    .ok_or_else(|| AppError::bad_request(t("err.badRequest")))? as i32;
                if seen.insert(n) {
                    out.push(n);
                }
            }
            if out.is_empty() {
                Ok(None)
            } else {
                Ok(Some(json!(out)))
            }
        }
        _ => Err(AppError::bad_request(t("err.badRequest"))),
    }
}

fn parse_cycle_list(v: Option<&Value>) -> Result<Option<Value>, AppError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for x in arr {
                let s = x
                    .as_str()
                    .filter(|c| BILLING_CYCLES.contains(c))
                    .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
                if seen.insert(s.to_string()) {
                    out.push(s.to_string());
                }
            }
            if out.is_empty() {
                Ok(None)
            } else {
                Ok(Some(json!(out)))
            }
        }
        _ => Err(AppError::bad_request(t("err.badRequest"))),
    }
}

fn check_coupon(
    ty: &str,
    val: Decimal,
    starts_at: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
) -> Result<(), AppError> {
    if ty == "PERCENT" && val > Decimal::from(100) {
        return Err(AppError::bad_request(t("coupon.percentMax")));
    }
    if let (Some(s), Some(e)) = (starts_at, expires_at) {
        if e <= s {
            return Err(AppError::bad_request(t("coupon.timeRange")));
        }
    }
    Ok(())
}

async fn with_totals(st: &AppState, rows: &[CouponRow]) -> Result<Vec<Value>, AppError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = rows.iter().map(|r| r.id.to_string()).collect();
    let sql = format!(
        r#"SELECT "couponId", COALESCE(SUM("discount"), 0) AS "sum"
           FROM "Order"
           WHERE "status" = 'PAID' AND "couponId" IN ({})
           GROUP BY "couponId""#,
        ids.join(",")
    );
    let mut map: HashMap<i32, Decimal> = HashMap::new();
    for r in st.db.query_all(&sql, db_params![]).await? {
        if let Some(cid) = r.opt_i32("couponId") {
            map.insert(cid, r.decimal("sum"));
        }
    }
    Ok(rows
        .iter()
        .map(|r| to_coupon(r, map.get(&r.id).copied()))
        .collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CouponsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default = "default_all")]
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageOnlyQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedeemQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default = "default_all")]
    used: String,
}

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}
fn default_all() -> String {
    "all".to_string()
}

async fn list_coupons(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<CouponsQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(s) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", s.to_lowercase())));
        let p = format!("${}", params.len());
        conds.push(format!(
            r#"(LOWER("code") LIKE {p} OR LOWER(COALESCE("name", '')) LIKE {p} OR LOWER(COALESCE("remark", '')) LIKE {p})"#
        ));
    }
    match q.status.as_str() {
        "active" => conds.push(r#""enabled" = true"#.to_string()),
        "disabled" => conds.push(r#""enabled" = false"#.to_string()),
        "all" => {}
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "Coupon" {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");
    let offset = (page - 1) * page_size;
    params.push(Param::from(page_size));
    let p_lim = format!("${}", params.len());
    params.push(Param::from(offset));
    let p_off = format!("${}", params.len());
    let rows: Vec<CouponRow> = st
        .db
        .query_all(
            &format!(
                r#"SELECT * FROM "Coupon" {where_sql} ORDER BY "id" DESC LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &params,
        )
        .await?
        .iter()
        .map(CouponRow::from_row)
        .collect();
    Ok(Json(json!({
        "items": with_totals(&st, &rows).await?,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn get_coupon(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = st
        .db
        .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![id])
        .await?
        .map(|r| CouponRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("coupon.notFound")))?;
    let mut items = with_totals(&st, &[row]).await?;
    Ok(Json(items.pop().unwrap_or(Value::Null)))
}

async fn post_coupon(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let raw_code = obj
        .get("code")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_coupon_code)
        .unwrap_or_else(generate_coupon_code);
    if !valid_code(&raw_code) {
        return Err(AppError::bad_request(t("coupon.codeFormat")));
    }
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.chars().count() > 64 {
                Err(AppError::bad_request(t("err.badRequest")))
            } else {
                Ok(s.to_string())
            }
        })
        .transpose()?;
    let ty = obj
        .get("type")
        .and_then(|v| v.as_str())
        .filter(|s| COUPON_TYPES.contains(s))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let val = parse_pos_decimal(
        obj.get("value")
            .ok_or_else(|| AppError::bad_request(t("v.amountPositive")))?,
    )?;
    let scope = obj
        .get("scope")
        .and_then(|v| v.as_str())
        .unwrap_or("NEW");
    if !COUPON_SCOPES.contains(&scope) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let product_ids = parse_id_list(obj.get("productIds"))?;
    let plan_ids = parse_id_list(obj.get("planIds"))?;
    let cycles = parse_cycle_list(obj.get("cycles"))?;
    let min_amount = parse_opt_pos_decimal(obj.get("minAmount"))?;
    let max_discount = parse_opt_pos_decimal(obj.get("maxDiscount"))?;
    let max_uses = parse_opt_count(obj.get("maxUses"))?;
    let per_user = if obj.contains_key("perUser") {
        parse_opt_count(obj.get("perUser"))?
    } else {
        Some(1)
    };
    let mode = obj.get("mode").and_then(|v| v.as_str()).unwrap_or("ONCE");
    if !COUPON_MODES.contains(&mode) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let new_user_only = obj
        .get("newUserOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let starts_at = parse_opt_date(obj.get("startsAt"))?;
    let expires_at = parse_opt_date(obj.get("expiresAt"))?;
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    let remark = obj
        .get("remark")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>());
    check_coupon(ty, val, starts_at, expires_at)?;

    if st
        .db
        .query_opt(r#"SELECT "id" FROM "Coupon" WHERE "code" = $1"#, db_params![raw_code.clone()])
        .await?
        .is_some()
    {
        return Err(AppError::conflict(t("coupon.codeTaken")));
    }
    let now = Utc::now();
    let row = st
        .db
        .query_one(
            r#"INSERT INTO "Coupon" ("code", "name", "type", "value", "scope", "productIds", "planIds", "cycles", "minAmount", "maxDiscount", "maxUses", "perUser", "mode", "newUserOnly", "usedCount", "startsAt", "expiresAt", "enabled", "remark", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, 0, $15, $16, $17, $18, $19, $20)
               RETURNING *"#,
            db_params![
                raw_code.clone(),
                name,
                ty,
                val,
                scope,
                product_ids,
                plan_ids,
                cycles,
                min_amount,
                max_discount,
                max_uses,
                per_user,
                mode,
                new_user_only,
                starts_at,
                expires_at,
                enabled,
                remark,
                now,
                now
            ],
        )
        .await?;
    let c = CouponRow::from_row(&row);
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.coupon_create",
        Some(&c.code),
    )
    .await;
    Ok(Json(to_coupon(&c, None)))
}

async fn patch_coupon(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cur = st
        .db
        .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![id])
        .await?
        .map(|r| CouponRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("coupon.notFound")))?;

    let code = if let Some(v) = obj.get("code").and_then(|x| x.as_str()) {
        let norm = normalize_coupon_code(v);
        if !valid_code(&norm) {
            return Err(AppError::bad_request(t("coupon.codeFormat")));
        }
        if norm != cur.code
            && st
                .db
                .query_opt(r#"SELECT "id" FROM "Coupon" WHERE "code" = $1"#, db_params![norm.clone()])
                .await?
                .is_some()
        {
            return Err(AppError::conflict(t("coupon.codeTaken")));
        }
        norm
    } else {
        cur.code.clone()
    };
    let name = if obj.contains_key("name") {
        obj.get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
    } else {
        cur.name.clone()
    };
    let ty = if let Some(s) = obj.get("type").and_then(|v| v.as_str()) {
        if !COUPON_TYPES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        s.to_string()
    } else {
        cur.r#type.clone()
    };
    let val = if let Some(v) = obj.get("value") {
        parse_pos_decimal(v)?
    } else {
        cur.value
    };
    let scope = if let Some(s) = obj.get("scope").and_then(|v| v.as_str()) {
        if !COUPON_SCOPES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        s.to_string()
    } else {
        cur.scope.clone()
    };
    let product_ids = if obj.contains_key("productIds") {
        parse_id_list(obj.get("productIds"))?
    } else {
        cur.product_ids.clone()
    };
    let plan_ids = if obj.contains_key("planIds") {
        parse_id_list(obj.get("planIds"))?
    } else {
        cur.plan_ids.clone()
    };
    let cycles = if obj.contains_key("cycles") {
        parse_cycle_list(obj.get("cycles"))?
    } else {
        cur.cycles.clone()
    };
    let min_amount = if obj.contains_key("minAmount") {
        parse_opt_pos_decimal(obj.get("minAmount"))?
    } else {
        cur.min_amount
    };
    let max_discount = if obj.contains_key("maxDiscount") {
        parse_opt_pos_decimal(obj.get("maxDiscount"))?
    } else {
        cur.max_discount
    };
    let max_uses = if obj.contains_key("maxUses") {
        parse_opt_count(obj.get("maxUses"))?
    } else {
        cur.max_uses
    };
    let per_user = if obj.contains_key("perUser") {
        parse_opt_count(obj.get("perUser"))?
    } else {
        cur.per_user
    };
    let mode = if let Some(s) = obj.get("mode").and_then(|v| v.as_str()) {
        if !COUPON_MODES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        s.to_string()
    } else {
        cur.mode.clone()
    };
    let new_user_only = obj
        .get("newUserOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.new_user_only);
    let starts_at = if obj.contains_key("startsAt") {
        parse_opt_date(obj.get("startsAt"))?
    } else {
        cur.starts_at
    };
    let expires_at = if obj.contains_key("expiresAt") {
        parse_opt_date(obj.get("expiresAt"))?
    } else {
        cur.expires_at
    };
    let enabled = obj
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.enabled);
    let remark = if obj.contains_key("remark") {
        obj.get("remark")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(200).collect::<String>())
    } else {
        cur.remark.clone()
    };
    check_coupon(&ty, val, starts_at, expires_at)?;

    let row = st
        .db
        .query_one(
            r#"UPDATE "Coupon"
               SET "code" = $1, "name" = $2, "type" = $3, "value" = $4, "scope" = $5,
                   "productIds" = $6, "planIds" = $7, "cycles" = $8,
                   "minAmount" = $9, "maxDiscount" = $10, "maxUses" = $11, "perUser" = $12,
                   "mode" = $13, "newUserOnly" = $14, "startsAt" = $15, "expiresAt" = $16,
                   "enabled" = $17, "remark" = $18, "updatedAt" = $19
               WHERE "id" = $20
               RETURNING *"#,
            db_params![
                code,
                name,
                ty,
                val,
                scope,
                product_ids,
                plan_ids,
                cycles,
                min_amount,
                max_discount,
                max_uses,
                per_user,
                mode,
                new_user_only,
                starts_at,
                expires_at,
                enabled,
                remark,
                Utc::now(),
                id
            ],
        )
        .await?;
    let updated = CouponRow::from_row(&row);
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.coupon_update",
        Some(&updated.code),
    )
    .await;
    let mut items = with_totals(&st, &[updated]).await?;
    Ok(Json(items.pop().unwrap_or(Value::Null)))
}

async fn delete_coupon(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = st
        .db
        .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![id])
        .await?
        .map(|r| CouponRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("coupon.notFound")))?;
    let uses = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "CouponUsage" WHERE "couponId" = $1"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    if uses > 0 {
        return Err(AppError::conflict(t("coupon.usedCannotDelete")));
    }
    st.db
        .execute(r#"DELETE FROM "Coupon" WHERE "id" = $1"#, db_params![id])
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.coupon_delete",
        Some(&row.code),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn get_coupon_usages(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    Query(q): Query<PageOnlyQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let total = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "CouponUsage" WHERE "couponId" = $1"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    let offset = (page - 1) * page_size;
    let rows = st
        .db
        .query_all(
            r#"SELECT cu.*, u."username" AS "uUsername", o."no" AS "oNo", o."type" AS "oType"
               FROM "CouponUsage" cu
               INNER JOIN "User" u ON u."id" = cu."userId"
               INNER JOIN "Order" o ON o."id" = cu."orderId"
               WHERE cu."couponId" = $1
               ORDER BY cu."id" DESC
               LIMIT $2 OFFSET $3"#,
            db_params![id, page_size, offset],
        )
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            to_coupon_usage_json(
                r.i32("id"),
                r.i32("userId"),
                &r.str("uUsername"),
                &r.str("oNo"),
                &r.str("oType"),
                r.decimal("amount"),
                r.decimal("discount"),
                r.datetime("createdAt"),
            )
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

// ───────── Redeem Codes ─────────

async fn list_redeem_codes(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<RedeemQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let where_sql = match q.used.as_str() {
        "used" => r#"WHERE rc."usedCount" >= rc."maxUses""#,
        "unused" => r#"WHERE rc."usedCount" < rc."maxUses""#,
        "all" => "",
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    };
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "RedeemCode" rc {where_sql}"#),
            db_params![],
        )
        .await?
        .i64("cnt");
    let offset = (page - 1) * page_size;
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT rc.*, u."username" AS "uUsername"
                   FROM "RedeemCode" rc
                   LEFT JOIN "User" u ON u."id" = rc."usedById"
                   {where_sql}
                   ORDER BY rc."id" DESC
                   LIMIT $1 OFFSET $2"#
            ),
            db_params![page_size, offset],
        )
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let rc = RedeemCodeRow::from_row(r);
            let un = r.opt_str("uUsername");
            let used_by = rc.used_by_id.zip(un.as_deref());
            to_redeem_code(&rc, used_by)
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn post_redeem_codes(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let amount = parse_pos_decimal(
        obj.get("amount")
            .ok_or_else(|| AppError::bad_request(t("v.amountPositive")))?,
    )?;
    let count = obj.get("count").and_then(|v| v.as_i64()).unwrap_or(1);
    if !(1..=500).contains(&count) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let max_uses = obj.get("maxUses").and_then(|v| v.as_i64()).unwrap_or(1);
    if !(1..=100_000).contains(&max_uses) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let expires_at = parse_opt_date(obj.get("expiresAt"))?;
    let remark = obj
        .get("remark")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(100).collect::<String>());

    let now = Utc::now();
    let mut codes = Vec::with_capacity(count as usize);
    let max_attempts = (count as usize).saturating_mul(5).max(10);
    let mut attempts = 0usize;
    while codes.len() < count as usize && attempts < max_attempts {
        attempts += 1;
        let code = generate_redeem_code();
        let inserted = st
            .db
            .execute(
                r#"INSERT INTO "RedeemCode" ("code", "amount", "maxUses", "usedCount", "expiresAt", "remark", "createdAt")
                   VALUES ($1, $2, $3, 0, $4, $5, $6)
                   ON CONFLICT ("code") DO NOTHING"#,
                db_params![
                    code.clone(),
                    amount,
                    max_uses as i32,
                    expires_at,
                    remark.clone(),
                    now
                ],
            )
            .await?;
        if inserted > 0 {
            codes.push(code);
        }
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.redeem_create",
        Some(&format!("{count} × {}", money_str(amount))),
    )
    .await;
    Ok(Json(json!({ "codes": codes })))
}

async fn delete_redeem_code(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let deleted = st
        .db
        .execute(
            r#"DELETE FROM "RedeemCode" WHERE "id" = $1 AND "usedCount" = 0"#,
            db_params![id],
        )
        .await?;
    if deleted == 0 {
        return Err(AppError::conflict(t("redeem.usedCannotDelete")));
    }
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/coupons", get(list_coupons).post(post_coupon))
        .route(
            "/api/admin/coupons/{id}",
            get(get_coupon).patch(patch_coupon).delete(delete_coupon),
        )
        .route("/api/admin/coupons/{id}/usages", get(get_coupon_usages))
        .route(
            "/api/admin/redeem-codes",
            get(list_redeem_codes).post(post_redeem_codes),
        )
        .route("/api/admin/redeem-codes/{id}", delete(delete_redeem_code))
}
