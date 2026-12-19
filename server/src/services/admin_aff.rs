use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use crate::db::Param;
use crate::error::AppError;
use crate::services::models::AffLogRow;
use crate::shared::{iso, money_str, opt_iso};
use crate::state::AppState;

pub struct AdminAffFilters {
    pub page: i64,
    pub page_size: i64,
    pub q: Option<String>,
    pub log_type: Option<String>,
    pub status: Option<String>,
    pub start_at: Option<DateTime<Utc>>,
    pub end_at: Option<DateTime<Utc>>,
}

pub async fn admin_aff_logs(state: &AppState, filters: AdminAffFilters) -> Result<Value, AppError> {
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    let mut push = |p: Param| -> String {
        params.push(p);
        format!("${}", params.len())
    };
    if let Some(t) = filters.log_type.filter(|s| !s.is_empty()) {
        let p = push(Param::from(t));
        conds.push(format!(r#"a."type" = {p}"#));
    }
    if let Some(s) = filters.status.filter(|s| !s.is_empty()) {
        let p = push(Param::from(s));
        conds.push(format!(r#"a."status" = {p}"#));
    }
    if let Some(q) = filters.q.filter(|s| !s.is_empty()) {
        let pat = format!("%{}%", q.to_lowercase());
        let p = push(Param::from(pat));
        conds.push(format!(
            r#"(LOWER(u."username") LIKE {p} OR LOWER(u."email") LIKE {p} OR LOWER(COALESCE(inv."username", '')) LIKE {p} OR LOWER(COALESCE(inv."email", '')) LIKE {p} OR LOWER(COALESCE(o."no", '')) LIKE {p})"#
        ));
    }
    if let Some(sa) = filters.start_at {
        let p = push(Param::from(sa));
        conds.push(format!(r#"a."createdAt" >= {p}"#));
    }
    if let Some(ea) = filters.end_at {
        let p = push(Param::from(ea));
        conds.push(format!(r#"a."createdAt" < {p}"#));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };

    let count_sql = format!(
        r#"SELECT COUNT(*) AS "cnt"
           FROM "AffLog" a
           INNER JOIN "User" u ON u."id" = a."userId"
           LEFT JOIN "User" inv ON inv."id" = a."inviteeId"
           LEFT JOIN "Order" o ON o."id" = a."orderId"
           {where_sql}"#
    );
    let total = state.db.query_one(&count_sql, &params).await?.i64("cnt");

    let offset = (filters.page - 1) * filters.page_size;
    params.push(Param::from(filters.page_size));
    let p_lim = format!("${}", params.len());
    params.push(Param::from(offset));
    let p_off = format!("${}", params.len());
    let list_sql = format!(
        r#"SELECT a.*, u."username" AS "uUsername",
                  inv."username" AS "invUsername",
                  o."no" AS "oNo", o."type" AS "oType", o."amount" AS "oAmount", o."status" AS "oStatus"
           FROM "AffLog" a
           INNER JOIN "User" u ON u."id" = a."userId"
           LEFT JOIN "User" inv ON inv."id" = a."inviteeId"
           LEFT JOIN "Order" o ON o."id" = a."orderId"
           {where_sql}
           ORDER BY a."createdAt" DESC, a."id" DESC
           LIMIT {p_lim} OFFSET {p_off}"#
    );
    let rows = state.db.query_all(&list_sql, &params).await?;

    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let l = AffLogRow::from_row(r);
            let invitee = l.invitee_id.and_then(|id| {
                r.opt_str("invUsername")
                    .map(|un| json!({ "id": id, "username": un }))
            });
            let order = l.order_id.and_then(|id| {
                r.opt_str("oNo").map(|no| {
                    json!({
                        "id": id,
                        "no": no,
                        "type": r.str("oType"),
                        "amount": money_str(r.decimal("oAmount")),
                        "status": r.str("oStatus"),
                    })
                })
            });
            json!({
                "id": l.id,
                "type": l.r#type,
                "status": l.status,
                "user": { "id": l.user_id, "username": r.str("uUsername") },
                "invitee": invitee,
                "order": order,
                "amount": money_str(l.amount),
                "balanceAfter": if l.status == "SETTLED" { Some(money_str(l.balance_after)) } else { None },
                "orderAmount": l.order_amount.map(money_str),
                "rate": l.rate.map(|x| x.normalize().to_string()),
                "createdAt": iso(l.created_at),
                "effectiveAt": opt_iso(l.effective_at),
            })
        })
        .collect();

    Ok(json!({
        "items": items,
        "total": total,
        "page": filters.page,
        "pageSize": filters.page_size,
    }))
}
