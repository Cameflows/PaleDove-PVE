use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::billing_report::{billing_change, billing_periods};
use crate::services::invoices::{
    cancel_invoice, expire_overdue_invoices_db, invoice_detail_json, load_invoice_meta,
    pay_invoice,
};
use crate::services::models::{BalanceLogRow, InvoiceRow, OrderRow};
use crate::services::payments::PAYMENT_TTL_SECS;
use crate::services::serializers::{to_balance_log, to_invoice, to_order};
use crate::shared::{iso, money_str, BILLING_CYCLES};
use crate::state::AppState;

const SERVICE_TYPES: &[&str] = &["PURCHASE", "RENEW", "REFUND", "TRANSFER", "TRAFFIC", "SWITCH"];
const RECHARGE_TYPES: &[&str] = &["RECHARGE", "REDEEM"];
const CHARGE_TYPES: &[&str] = &[
    "PURCHASE", "RENEW", "REFUND", "TRANSFER", "TRAFFIC", "SWITCH", "MARKET",
];
const BALANCE_LOG_TYPES: &[&str] = &[
    "RECHARGE", "REDEEM", "PURCHASE", "RENEW", "REFUND", "ADJUST", "TRANSFER", "MARKET",
    "TRAFFIC", "SWITCH", "AFF",
];
const INVOICE_STATUSES: &[&str] = &["PENDING", "PROCESSING", "PAID", "CANCELED", "EXPIRED"];
const INVOICE_TYPES: &[&str] = &["PURCHASE", "RENEW", "TRAFFIC_RESET"];

fn sql_in_str(items: &[&str]) -> String {
    items
        .iter()
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>()
        .join(",")
}

struct AmtCnt {
    amount: Decimal,
    count: i64,
}

async fn sum_logs(
    st: &AppState,
    types: &[&str],
    gte: Option<DateTime<Utc>>,
    lt: DateTime<Utc>,
) -> Result<AmtCnt, AppError> {
    let in_list = sql_in_str(types);
    let r = if let Some(start) = gte {
        st.db
            .query_one(
                &format!(
                    r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
                       FROM "BalanceLog"
                       WHERE "type" IN ({in_list}) AND "createdAt" >= $1 AND "createdAt" < $2"#
                ),
                db_params![start, lt],
            )
            .await?
    } else {
        st.db
            .query_one(
                &format!(
                    r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
                       FROM "BalanceLog"
                       WHERE "type" IN ({in_list}) AND "createdAt" < $1"#
                ),
                db_params![lt],
            )
            .await?
    };
    Ok(AmtCnt {
        amount: r.decimal("sum"),
        count: r.i64("cnt"),
    })
}

struct ServiceSum {
    amount: Decimal,
    gross: Decimal,
    refund: Decimal,
    charge_count: i64,
    refund_count: i64,
    purchase: Decimal,
    renew: Decimal,
    other: Decimal,
}

async fn service_summary(
    st: &AppState,
    gte: Option<DateTime<Utc>>,
    lt: DateTime<Utc>,
) -> Result<ServiceSum, AppError> {
    let mut gross = Decimal::ZERO;
    let mut charge_count = 0i64;
    let mut purchase = Decimal::ZERO;
    let mut renew = Decimal::ZERO;

    for &ty in SERVICE_TYPES {
        let r = if let Some(start) = gte {
            st.db
                .query_one(
                    r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
                       FROM "BalanceLog"
                       WHERE "type" = $1 AND "amount" < 0 AND "createdAt" >= $2 AND "createdAt" < $3"#,
                    db_params![ty, start, lt],
                )
                .await?
        } else {
            st.db
                .query_one(
                    r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
                       FROM "BalanceLog"
                       WHERE "type" = $1 AND "amount" < 0 AND "createdAt" < $2"#,
                    db_params![ty, lt],
                )
                .await?
        };
        let neg = -r.decimal("sum");
        gross += neg;
        charge_count += r.i64("cnt");
        if ty == "PURCHASE" {
            purchase = neg;
        } else if ty == "RENEW" {
            renew = neg;
        }
    }

    let in_list = sql_in_str(SERVICE_TYPES);
    let credits = if let Some(start) = gte {
        st.db
            .query_one(
                &format!(
                    r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
                       FROM "BalanceLog"
                       WHERE "type" IN ({in_list}) AND "amount" > 0 AND "createdAt" >= $1 AND "createdAt" < $2"#
                ),
                db_params![start, lt],
            )
            .await?
    } else {
        st.db
            .query_one(
                &format!(
                    r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
                       FROM "BalanceLog"
                       WHERE "type" IN ({in_list}) AND "amount" > 0 AND "createdAt" < $1"#
                ),
                db_params![lt],
            )
            .await?
    };
    let refund = credits.decimal("sum");
    let refund_count = credits.i64("cnt");
    Ok(ServiceSum {
        amount: gross - refund,
        gross,
        refund,
        charge_count,
        refund_count,
        purchase,
        renew,
        other: gross - purchase - renew,
    })
}

fn amt_cnt_json(a: &AmtCnt) -> Value {
    json!({ "amount": money_str(a.amount), "count": a.count })
}

async fn billing_overview(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    let now = Utc::now();
    let p = billing_periods(now);
    let as_of = p.as_of;
    let soon = as_of + Duration::days(7);
    let trend_start_date = (as_of - Duration::days(29)).date_naive();
    let trend_start = trend_start_date
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();

    let income_total = service_summary(&st, None, as_of).await?;
    let income_today = -sum_logs(&st, SERVICE_TYPES, Some(p.today_start), as_of).await?.amount;
    let income_month = service_summary(&st, Some(p.month_start), as_of).await?;
    let income_last_month =
        -sum_logs(&st, SERVICE_TYPES, Some(p.last_month_start), p.month_start).await?.amount;
    let income_last_mtd =
        -sum_logs(&st, SERVICE_TYPES, Some(p.last_month_start), p.last_month_end).await?.amount;

    let recharge_total = sum_logs(&st, RECHARGE_TYPES, None, as_of).await?;
    let recharge_month = sum_logs(&st, RECHARGE_TYPES, Some(p.month_start), as_of).await?;
    let recharge_today = sum_logs(&st, RECHARGE_TYPES, Some(p.today_start), as_of).await?;
    let recharge_last_month =
        sum_logs(&st, RECHARGE_TYPES, Some(p.last_month_start), p.month_start).await?;
    let recharge_last_mtd =
        sum_logs(&st, RECHARGE_TYPES, Some(p.last_month_start), p.last_month_end).await?;
    let month_online = sum_logs(&st, &["RECHARGE"], Some(p.month_start), as_of).await?;
    let month_redeem = sum_logs(&st, &["REDEEM"], Some(p.month_start), as_of).await?;
    let online = sum_logs(&st, &["RECHARGE"], None, as_of).await?;
    let redeem = sum_logs(&st, &["REDEEM"], None, as_of).await?;
    let adjust = sum_logs(&st, &["ADJUST"], None, as_of).await?;

    let bal_row = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("balance"), 0) AS "sum", COUNT(*) AS "cnt" FROM "User" WHERE "balance" > 0"#,
            db_params![],
        )
        .await?;

    let inst_total = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![],
        )
        .await?
        .i64("cnt");
    let inst_expired = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "status" NOT IN ('DELETED', 'DELETING') AND "expiresAt" <= $1"#,
            db_params![as_of],
        )
        .await?
        .i64("cnt");
    let inst_suspended = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "status" = 'SUSPENDED' AND "expiresAt" > $1"#,
            db_params![as_of],
        )
        .await?
        .i64("cnt");
    let inst_free = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "status" NOT IN ('DELETED', 'DELETING') AND "price" = 0"#,
            db_params![],
        )
        .await?
        .i64("cnt");
    let inst_auto_renew = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "status" NOT IN ('DELETED', 'DELETING') AND "autoRenew" = true"#,
            db_params![],
        )
        .await?
        .i64("cnt");
    let inst_expiring_soon = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "status" NOT IN ('DELETED', 'DELETING') AND "expiresAt" > $1 AND "expiresAt" <= $2"#,
            db_params![as_of, soon],
        )
        .await?
        .i64("cnt");

    // Orders by plan -> product
    let by_plan_rows = st
        .db
        .query_all(
            r#"SELECT o."planId" AS "planId", pr."id" AS "prodId", pr."name" AS "prodName",
                      COALESCE(SUM(o."amount"), 0) AS "sum", COUNT(*) AS "cnt"
               FROM "Order" o
               LEFT JOIN "Plan" pl ON pl."id" = o."planId"
               LEFT JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE o."status" = 'PAID' AND o."createdAt" < $1
               GROUP BY o."planId", pr."id", pr."name""#,
            db_params![as_of],
        )
        .await?;
    let mut prod_map: HashMap<String, (Option<i32>, String, Decimal, i64)> = HashMap::new();
    for r in by_plan_rows {
        let pid = r.opt_i32("prodId");
        let key = pid
            .map(|x| x.to_string())
            .unwrap_or_else(|| "custom".to_string());
        let name = r
            .opt_str("prodName")
            .unwrap_or_else(|| t("billing.customInstance"));
        let e = prod_map
            .entry(key)
            .or_insert_with(|| (pid, name, Decimal::ZERO, 0));
        e.2 += r.decimal("sum");
        e.3 += r.i64("cnt");
    }
    let mut by_product: Vec<_> = prod_map.into_values().collect();
    by_product.sort_by(|a, b| b.2.cmp(&a.2));
    let income_by_product: Vec<Value> = by_product
        .into_iter()
        .map(|(pid, name, amt, cnt)| {
            json!({
                "productId": pid,
                "name": name,
                "amount": money_str(amt),
                "count": cnt,
            })
        })
        .collect();

    let total_disc = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("discount"), 0) AS "sum", COUNT(*) AS "cnt" FROM "Order" WHERE "status" = 'PAID' AND "discount" > 0 AND "createdAt" < $1"#,
            db_params![as_of],
        )
        .await?;
    let night_disc = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("discount"), 0) AS "sum", COUNT(*) AS "cnt" FROM "Order" WHERE "status" = 'PAID' AND "discount" > 0 AND "discountSource" = 'NIGHT_MARKET' AND "createdAt" < $1"#,
            db_params![as_of],
        )
        .await?;
    let coupon_disc = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("discount"), 0) AS "sum", COUNT(*) AS "cnt" FROM "Order"
               WHERE "status" = 'PAID' AND "discount" > 0 AND "createdAt" < $1
                 AND ("discountSource" = 'COUPON' OR ("discountSource" IS NULL AND "couponCode" IS NOT NULL))"#,
            db_params![as_of],
        )
        .await?;

    let m_new = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "amt", COALESCE(SUM("discount"), 0) AS "disc", COUNT(*) AS "cnt"
               FROM "Order" WHERE "status" = 'PAID' AND "type" = 'NEW' AND "createdAt" >= $1 AND "createdAt" < $2"#,
            db_params![p.month_start, as_of],
        )
        .await?;
    let m_renew = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "amt", COALESCE(SUM("discount"), 0) AS "disc", COUNT(*) AS "cnt"
               FROM "Order" WHERE "status" = 'PAID' AND "type" = 'RENEW' AND "createdAt" >= $1 AND "createdAt" < $2"#,
            db_params![p.month_start, as_of],
        )
        .await?;
    let month_discounted = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Order" WHERE "status" = 'PAID' AND "discount" > 0 AND "createdAt" >= $1 AND "createdAt" < $2"#,
            db_params![p.month_start, as_of],
        )
        .await?
        .i64("cnt");

    let pend_inv = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
               FROM "Invoice"
               WHERE "status" = 'PENDING' AND "createdAt" < $1 AND ("expiresAt" IS NULL OR "expiresAt" > $2)"#,
            db_params![as_of, as_of],
        )
        .await?;
    let pay_cutoff = as_of - Duration::seconds(PAYMENT_TTL_SECS);
    let pend_pay = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "sum", COUNT(*) AS "cnt"
               FROM "Payment"
               WHERE "status" = 'PENDING' AND "createdAt" >= $1 AND "createdAt" < $2"#,
            db_params![pay_cutoff, as_of],
        )
        .await?;

    // 30-day daily trend
    let mut daily: BTreeMap<String, (Decimal, Decimal, i64)> = BTreeMap::new();
    for i in 0..30 {
        let day = (trend_start + Duration::days(i)).format("%Y-%m-%d").to_string();
        daily.insert(day, (Decimal::ZERO, Decimal::ZERO, 0));
    }
    let trend_types = [SERVICE_TYPES, RECHARGE_TYPES].concat();
    let trend_logs = st
        .db
        .query_all(
            &format!(
                r#"SELECT "type", "amount", "createdAt" FROM "BalanceLog"
                   WHERE "type" IN ({}) AND "createdAt" >= $1 AND "createdAt" < $2"#,
                sql_in_str(&trend_types)
            ),
            db_params![trend_start, as_of],
        )
        .await?;
    for r in trend_logs {
        let day = r.datetime("createdAt").format("%Y-%m-%d").to_string();
        if let Some(b) = daily.get_mut(&day) {
            let ty = r.str("type");
            let amt = r.decimal("amount");
            if SERVICE_TYPES.contains(&ty.as_str()) {
                b.0 -= amt;
            } else {
                b.1 += amt;
            }
        }
    }
    let trend_orders = st
        .db
        .query_all(
            r#"SELECT "createdAt" FROM "Order" WHERE "status" = 'PAID' AND "createdAt" >= $1 AND "createdAt" < $2"#,
            db_params![trend_start, as_of],
        )
        .await?;
    for r in trend_orders {
        let day = r.datetime("createdAt").format("%Y-%m-%d").to_string();
        if let Some(b) = daily.get_mut(&day) {
            b.2 += 1;
        }
    }
    let daily_trend: Vec<Value> = daily
        .into_iter()
        .map(|(date, (inc, rec, ord))| {
            json!({
                "date": date,
                "income": inc.round_dp(2).to_string().parse::<f64>().unwrap_or(0.0),
                "recharge": rec.round_dp(2).to_string().parse::<f64>().unwrap_or(0.0),
                "orders": ord,
            })
        })
        .collect();

    let tot_d_amt = total_disc.decimal("sum");
    let night_d_amt = night_disc.decimal("sum");
    let coup_d_amt = coupon_disc.decimal("sum");
    let tot_d_cnt = total_disc.i64("cnt");
    let night_d_cnt = night_disc.i64("cnt");
    let coup_d_cnt = coupon_disc.i64("cnt");

    Ok(Json(json!({
        "period": {
            "asOf": iso(as_of),
            "monthStart": iso(p.month_start),
            "lastMonthStart": iso(p.last_month_start),
            "lastMonthToDateEnd": iso(p.last_month_end),
        },
        "income": {
            "total": money_str(income_total.amount),
            "gross": money_str(income_total.gross),
            "refund": money_str(income_total.refund),
            "today": money_str(income_today),
            "month": money_str(income_month.amount),
            "lastMonth": money_str(income_last_month),
            "lastMonthToDate": money_str(income_last_mtd),
            "change": billing_change(income_month.amount, income_last_mtd),
            "monthCharges": { "amount": money_str(income_month.gross), "count": income_month.charge_count },
            "monthRefunds": { "amount": money_str(income_month.refund), "count": income_month.refund_count },
        },
        "recharge": {
            "total": amt_cnt_json(&recharge_total),
            "month": amt_cnt_json(&recharge_month),
            "today": amt_cnt_json(&recharge_today),
            "online": money_str(online.amount),
            "redeem": money_str(redeem.amount),
            "lastMonth": amt_cnt_json(&recharge_last_month),
            "lastMonthToDate": amt_cnt_json(&recharge_last_mtd),
            "change": billing_change(recharge_month.amount, recharge_last_mtd.amount),
            "monthOnline": amt_cnt_json(&month_online),
            "monthRedeem": amt_cnt_json(&month_redeem),
        },
        "monthOrders": {
            "amount": money_str(m_new.decimal("amt") + m_renew.decimal("amt")),
            "count": m_new.i64("cnt") + m_renew.i64("cnt"),
            "newCount": m_new.i64("cnt"),
            "renewCount": m_renew.i64("cnt"),
            "discount": money_str(m_new.decimal("disc") + m_renew.decimal("disc")),
            "discountedCount": month_discounted,
        },
        "adjust": money_str(adjust.amount),
        "coupons": { "amount": money_str(coup_d_amt), "count": coup_d_cnt },
        "discounts": {
            "total": { "amount": money_str(tot_d_amt), "count": tot_d_cnt },
            "nightMarket": { "amount": money_str(night_d_amt), "count": night_d_cnt },
            "coupon": { "amount": money_str(coup_d_amt), "count": coup_d_cnt },
            "other": {
                "amount": money_str(tot_d_amt - night_d_amt - coup_d_amt),
                "count": tot_d_cnt - night_d_cnt - coup_d_cnt,
            },
        },
        "balance": { "total": money_str(bal_row.decimal("sum")), "users": bal_row.i64("cnt") },
        "incomeByType": {
            "purchase": money_str(income_total.purchase),
            "renew": money_str(income_total.renew),
            "other": money_str(income_total.other),
            "refund": money_str(income_total.refund),
        },
        "monthIncomeByType": {
            "purchase": money_str(income_month.purchase),
            "renew": money_str(income_month.renew),
            "other": money_str(income_month.other),
        },
        "incomeByProduct": income_by_product,
        "instances": {
            "total": inst_total,
            "active": inst_total - inst_expired - inst_suspended,
            "expired": inst_expired,
            "suspended": inst_suspended,
            "paid": inst_total - inst_free,
            "free": inst_free,
            "autoRenew": inst_auto_renew,
            "expiringSoon": inst_expiring_soon,
        },
        "pendingInvoices": { "amount": money_str(pend_inv.decimal("sum")), "count": pend_inv.i64("cnt") },
        "pendingPayments": { "amount": money_str(pend_pay.decimal("sum")), "count": pend_pay.i64("cnt") },
        "dailyTrend": daily_trend,
    })))
}

// ───────── Admin Invoices ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminInvoicesQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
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

async fn admin_invoice_detail(st: &AppState, id: i32) -> Result<Value, AppError> {
    let meta = load_invoice_meta(st, id, None).await?;
    let u = st
        .db
        .query_one(
            r#"SELECT "id", "username", "email", "balance" FROM "User" WHERE "id" = $1"#,
            db_params![meta.inv.user_id],
        )
        .await?;
    let mut dto = invoice_detail_json(st, &meta).await?;
    if let Some(obj) = dto.as_object_mut() {
        obj.insert(
            "user".to_string(),
            json!({
                "id": u.i32("id"),
                "username": u.str("username"),
                "email": u.str("email"),
                "balance": money_str(u.decimal("balance")),
            }),
        );
    }
    Ok(dto)
}

async fn list_admin_invoices(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<AdminInvoicesQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let start_at = parse_opt_dt(q.start_at.as_deref())?;
    let end_at = parse_opt_dt(q.end_at.as_deref())?;
    if let (Some(sa), Some(ea)) = (start_at, end_at) {
        if sa >= ea {
            return Err(AppError::bad_request(t("invoice.invalidDateRange")));
        }
    }
    expire_overdue_invoices_db(&st.db, None, None, None, None).await?;

    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(s) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !INVOICE_STATUSES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"inv."status" = ${}"#, params.len()));
    }
    if let Some(ty) = q.r#type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !INVOICE_TYPES.contains(&ty) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(ty.to_string()));
        conds.push(format!(r#"inv."type" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = format!("${}", params.len());
        conds.push(format!(
            r#"(LOWER(inv."no") LIKE {p} OR LOWER(inv."description") LIKE {p} OR LOWER(u."username") LIKE {p} OR LOWER(u."email") LIKE {p} OR LOWER(COALESCE(pl."name", '')) LIKE {p} OR LOWER(COALESCE(pr."name", '')) LIKE {p} OR LOWER(COALESCE(i."hostname", '')) LIKE {p})"#
        ));
    }
    if let Some(sa) = start_at {
        params.push(Param::from(sa));
        conds.push(format!(r#"inv."createdAt" >= ${}"#, params.len()));
    }
    if let Some(ea) = end_at {
        params.push(Param::from(ea));
        conds.push(format!(r#"inv."createdAt" < ${}"#, params.len()));
    }
    let base_from = r#"FROM "Invoice" inv
                       INNER JOIN "User" u ON u."id" = inv."userId"
                       LEFT JOIN "Instance" i ON i."id" = inv."instanceId"
                       LEFT JOIN "Plan" pl ON pl."id" = inv."planId"
                       LEFT JOIN "Product" pr ON pr."id" = pl."productId""#;
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let and_prefix = if conds.is_empty() { "WHERE" } else { "AND" };

    let total = st
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {base_from} {where_sql}"#), &params)
        .await?
        .i64("cnt");
    let pending = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(inv."amount"), 0) AS "sum", COUNT(*) AS "cnt"
                   {base_from} {where_sql} {and_prefix} inv."status" = 'PENDING'"#
            ),
            &params,
        )
        .await?;
    let paid = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(inv."amount"), 0) AS "sum", COUNT(*) AS "cnt"
                   {base_from} {where_sql} {and_prefix} inv."status" = 'PAID'"#
            ),
            &params,
        )
        .await?;
    let disc_total = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(inv."discount"), 0) AS "sum"
                   {base_from} {where_sql} {and_prefix} inv."status" = 'PAID' AND inv."discount" > 0"#
            ),
            &params,
        )
        .await?
        .decimal("sum");
    let disc_night = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(inv."discount"), 0) AS "sum"
                   {base_from} {where_sql} {and_prefix} inv."status" = 'PAID' AND inv."discount" > 0 AND inv."discountSource" = 'NIGHT_MARKET'"#
            ),
            &params,
        )
        .await?
        .decimal("sum");
    let disc_coupon = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(inv."discount"), 0) AS "sum"
                   {base_from} {where_sql} {and_prefix} inv."status" = 'PAID' AND inv."discount" > 0 AND inv."discountSource" = 'COUPON'"#
            ),
            &params,
        )
        .await?
        .decimal("sum");

    let offset = (page - 1) * page_size;
    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let p_lim = format!("${}", list_params.len());
    list_params.push(Param::from(offset));
    let p_off = format!("${}", list_params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT inv.*,
                          u."username" AS "uName", u."email" AS "uEmail", u."balance" AS "uBal",
                          i."hostname" AS "iHost", i."type" AS "iType", i."billingCycle" AS "iCycle",
                          pl."name" AS "plName", pr."name" AS "prName"
                   {base_from} {where_sql}
                   ORDER BY inv."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &list_params,
        )
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let inv = InvoiceRow::from_row(r);
            let ih = r.opt_str("iHost");
            let it = r.opt_str("iType");
            let ic = r.opt_str("iCycle");
            let inst_t = ih.as_deref().zip(it.as_deref()).map(|(h, t)| (h, t, ic.as_deref()));
            let pl = r.opt_str("plName");
            let pr = r.opt_str("prName");
            let plan_t = pl.as_deref().zip(pr.as_deref());
            let un = r.str("uName");
            let ue = r.str("uEmail");
            let ub = r.decimal("uBal");
            to_invoice(&inv, inst_t, plan_t, Some((inv.user_id, &un, &ue, Some(ub))))
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
        "pending": { "amount": money_str(pending.decimal("sum")), "count": pending.i64("cnt") },
        "paid": { "amount": money_str(paid.decimal("sum")), "count": paid.i64("cnt") },
        "discounts": {
            "total": money_str(disc_total),
            "nightMarket": money_str(disc_night),
            "coupon": money_str(disc_coupon),
            "other": money_str(disc_total - disc_night - disc_coupon),
        },
    })))
}

async fn get_admin_invoice(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    expire_overdue_invoices_db(&st.db, None, Some(id), None, None).await?;
    Ok(Json(admin_invoice_detail(&st, id).await?))
}

async fn post_admin_cancel_invoice(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let updated = cancel_invoice(&st, id, None).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.invoice_cancel",
        Some(&updated.inv.no),
    )
    .await;
    Ok(Json(admin_invoice_detail(&st, id).await?))
}

async fn post_admin_pay_invoice(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let meta = load_invoice_meta(&st, id, None).await?;
    let updated = pay_invoice(&st, id, meta.inv.user_id, false).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.invoice_pay",
        Some(&updated.inv.no),
    )
    .await;
    Ok(Json(admin_invoice_detail(&st, id).await?))
}

// ───────── Billing Records ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default = "default_recharge")]
    kind: String,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

fn default_recharge() -> String {
    "recharge".to_string()
}

async fn list_billing_records(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<RecordsQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    if !matches!(q.kind.as_str(), "all" | "recharge" | "charge") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let filter_type = match q.r#type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if BALANCE_LOG_TYPES.contains(&s) => Some(s),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => None,
    };

    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    match q.kind.as_str() {
        "all" => {
            if let Some(ty) = filter_type {
                params.push(Param::from(ty.to_string()));
                conds.push(format!(r#"b."type" = ${}"#, params.len()));
            }
        }
        kind => {
            let base = if kind == "recharge" {
                RECHARGE_TYPES
            } else {
                CHARGE_TYPES
            };
            let adj_cmp = if kind == "recharge" { ">" } else { "<" };
            match filter_type {
                Some("ADJUST") => conds.push(format!(r#"(b."type" = 'ADJUST' AND b."amount" {adj_cmp} 0)"#)),
                Some(ty) if base.contains(&ty) => {
                    params.push(Param::from(ty.to_string()));
                    conds.push(format!(r#"b."type" = ${}"#, params.len()));
                }
                Some(_) => conds.push("1 = 0".to_string()),
                None => conds.push(format!(
                    r#"(b."type" IN ({}) OR (b."type" = 'ADJUST' AND b."amount" {adj_cmp} 0))"#,
                    sql_in_str(base)
                )),
            }
        }
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = format!("${}", params.len());
        conds.push(format!(
            r#"(LOWER(u."username") LIKE {p} OR LOWER(u."email") LIKE {p} OR LOWER(COALESCE(b."description", '')) LIKE {p})"#
        ));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let and_prefix = if conds.is_empty() { "WHERE" } else { "AND" };
    let base_from = r#"FROM "BalanceLog" b INNER JOIN "User" u ON u."id" = b."userId""#;

    let agg = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt", COALESCE(SUM(b."amount"), 0) AS "sum" {base_from} {where_sql}"#),
            &params,
        )
        .await?;
    let debits = st
        .db
        .query_one(
            &format!(r#"SELECT COALESCE(SUM(b."amount"), 0) AS "sum" {base_from} {where_sql} {and_prefix} b."amount" < 0"#),
            &params,
        )
        .await?
        .decimal("sum");
    let credits = st
        .db
        .query_one(
            &format!(r#"SELECT COALESCE(SUM(b."amount"), 0) AS "sum" {base_from} {where_sql} {and_prefix} b."amount" > 0"#),
            &params,
        )
        .await?
        .decimal("sum");

    let offset = (page - 1) * page_size;
    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let p_lim = format!("${}", list_params.len());
    list_params.push(Param::from(offset));
    let p_off = format!("${}", list_params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT b.*, u."username" AS "uName"
                   {base_from} {where_sql}
                   ORDER BY b."createdAt" DESC, b."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &list_params,
        )
        .await?;
    let mut items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let l = BalanceLogRow::from_row(r);
            let un = r.str("uName");
            to_balance_log(&l, Some((l.user_id, &un)))
        })
        .collect();
    crate::services::billing::hydrate_balance_logs(&st, &mut items).await;

    Ok(Json(json!({
        "items": items,
        "total": agg.i64("cnt"),
        "page": page,
        "pageSize": page_size,
        "sum": money_str(agg.decimal("sum")),
        "debitTotal": money_str(-debits),
        "creditTotal": money_str(credits),
    })))
}

// ───────── Orders & Balance Logs ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrdersQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    user_id: Option<i32>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    cycle: Option<String>,
}

async fn list_admin_orders(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<OrdersQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(uid) = q.user_id {
        params.push(Param::from(uid));
        conds.push(format!(r#"o."userId" = ${}"#, params.len()));
    }
    if let Some(s) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !matches!(s, "PAID" | "REFUNDED") {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"o."status" = ${}"#, params.len()));
    }
    if let Some(ty) = q.r#type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !matches!(ty, "NEW" | "RENEW") {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(ty.to_string()));
        conds.push(format!(r#"o."type" = ${}"#, params.len()));
    }
    if let Some(c) = q.cycle.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !BILLING_CYCLES.contains(&c) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(c.to_string()));
        conds.push(format!(r#"o."cycle" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = format!("${}", params.len());
        conds.push(format!(
            r#"(LOWER(o."no") LIKE {p} OR LOWER(u."username") LIKE {p} OR LOWER(u."email") LIKE {p} OR LOWER(COALESCE(o."couponCode", '')) LIKE {p} OR LOWER(COALESCE(pl."name", '')) LIKE {p} OR LOWER(COALESCE(pr."name", '')) LIKE {p} OR LOWER(COALESCE(i."hostname", '')) LIKE {p} OR LOWER(COALESCE(o."description", '')) LIKE {p})"#
        ));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let and_prefix = if conds.is_empty() { "WHERE" } else { "AND" };
    let base_from = r#"FROM "Order" o
                       INNER JOIN "User" u ON u."id" = o."userId"
                       LEFT JOIN "Instance" i ON i."id" = o."instanceId"
                       LEFT JOIN "Plan" pl ON pl."id" = o."planId"
                       LEFT JOIN "Product" pr ON pr."id" = pl."productId""#;

    let sums = st
        .db
        .query_one(
            &format!(
                r#"SELECT COUNT(*) AS "cnt", COALESCE(SUM(o."amount"), 0) AS "amt", COALESCE(SUM(o."discount"), 0) AS "disc"
                   {base_from} {where_sql}"#
            ),
            &params,
        )
        .await?;
    let refunded = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(o."amount"), 0) AS "amt"
                   {base_from} {where_sql} {and_prefix} o."status" = 'REFUNDED'"#
            ),
            &params,
        )
        .await?
        .decimal("amt");

    let offset = (page - 1) * page_size;
    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let p_lim = format!("${}", list_params.len());
    list_params.push(Param::from(offset));
    let p_off = format!("${}", list_params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT o.*, u."username" AS "uName",
                          i."hostname" AS "iHost", i."type" AS "iType",
                          pl."name" AS "plName", pr."name" AS "prName"
                   {base_from} {where_sql}
                   ORDER BY o."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &list_params,
        )
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let o = OrderRow::from_row(r);
            let un = r.str("uName");
            let ih = r.opt_str("iHost");
            let it = r.opt_str("iType");
            let pl = r.opt_str("plName");
            let pr = r.opt_str("prName");
            to_order(
                &o,
                Some((o.user_id, &un)),
                ih.as_deref().zip(it.as_deref()),
                pl.as_deref().zip(pr.as_deref()),
            )
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "total": sums.i64("cnt"),
        "page": page,
        "pageSize": page_size,
        "amountTotal": money_str(sums.decimal("amt")),
        "discountTotal": money_str(sums.decimal("disc")),
        "refundedTotal": money_str(refunded),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BalanceLogsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    user_id: Option<i32>,
}

async fn list_admin_balance_logs(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<BalanceLogsQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut params: Vec<Param> = Vec::new();
    let where_sql = if let Some(uid) = q.user_id {
        params.push(Param::from(uid));
        r#"WHERE b."userId" = $1"#
    } else {
        ""
    };
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "BalanceLog" b {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");
    let offset = (page - 1) * page_size;
    params.push(Param::from(page_size));
    let p_lim = format!("${}", params.len());
    params.push(Param::from(offset));
    let p_off = format!("${}", params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT b.*, u."username" AS "uName"
                   FROM "BalanceLog" b
                   INNER JOIN "User" u ON u."id" = b."userId"
                   {where_sql}
                   ORDER BY b."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &params,
        )
        .await?;
    let mut items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let l = BalanceLogRow::from_row(r);
            let un = r.str("uName");
            to_balance_log(&l, Some((l.user_id, &un)))
        })
        .collect();
    crate::services::billing::hydrate_balance_logs(&st, &mut items).await;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/billing/overview", get(billing_overview))
        .route("/api/admin/billing/invoices", get(list_admin_invoices))
        .route("/api/admin/billing/invoices/{id}", get(get_admin_invoice))
        .route(
            "/api/admin/billing/invoices/{id}/cancel",
            post(post_admin_cancel_invoice),
        )
        .route(
            "/api/admin/billing/invoices/{id}/pay",
            post(post_admin_pay_invoice),
        )
        .route("/api/admin/billing/records", get(list_billing_records))
        .route("/api/admin/orders", get(list_admin_orders))
        .route("/api/admin/balance-logs", get(list_admin_balance_logs))
}
