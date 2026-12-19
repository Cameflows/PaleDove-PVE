use std::collections::{HashMap, HashSet};

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Datelike, Duration, TimeZone, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{
    check_rate_limit, default_page, default_page_size, log_activity, normalize_page, AuthUser,
    ConsoleUser, PageQuery, ReqCtx,
};
use crate::services::aff::{aff_logs, aff_summary, withdraw_aff};
use crate::services::billing::{redeem_code, PurchaseInput};
use crate::services::coupons::{quote_coupon_db, CouponTarget};
use crate::services::egress::{enabled_egresses_by_node, to_public_egress};
use crate::services::invoices::{
    create_purchase_invoice, expire_overdue_invoices_db, invoice_to_json,
};
use crate::services::models::{
    find_plan_by_id, find_product_by_id, AnnouncementRow, BalanceLogRow, ImageRow, InstanceRow,
    NodeRow, OrderRow, PlanRow, ProductRow, TaskRow,
};
use crate::services::node_architecture::resolve_node_arch;
use crate::services::oauth::ensure_oauth_bound;
use crate::services::serializers::{
    to_activity, to_announcement, to_balance_log, to_image, to_order, to_plan, to_product, to_task,
};
use crate::shared::{
    is_nat_type, iso, money_str, validate_hostname, validate_instance_password, validate_ssh_keys,
    BILLING_CYCLES,
};
use crate::state::AppState;

// ───────── Public/Store Shared Catalog Loaders ─────────

pub async fn load_sale_plans(state: &AppState) -> Result<Vec<Value>, AppError> {
    let plan_rows: Vec<PlanRow> = state
        .db
        .query_all(
            r#"SELECT pl.* FROM "Plan" pl
               INNER JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE pl."enabled" = true AND pr."enabled" = true
               ORDER BY pl."sortOrder" ASC, pl."id" ASC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(PlanRow::from_row)
        .collect();
    if plan_rows.is_empty() {
        return Ok(Vec::new());
    }

    let prod_rows: HashMap<i32, ProductRow> = state
        .db
        .query_all(r#"SELECT * FROM "Product" WHERE "enabled" = true"#, db_params![])
        .await?
        .iter()
        .map(ProductRow::from_row)
        .map(|p| (p.id, p))
        .collect();

    let node_rows = state
        .db
        .query_all(r#"SELECT * FROM "Node""#, db_params![])
        .await?;
    let mut nodes_by_id: HashMap<i32, NodeRow> = node_rows
        .iter()
        .map(NodeRow::from_row)
        .map(|n| (n.id, n))
        .collect();

    let link_rows = state
        .db
        .query_all(r#"SELECT "A" AS "nodeId", "B" AS "productId" FROM "_NodeToProduct""#, db_params![])
        .await?;
    let mut prod_node_ids: HashMap<i32, Vec<i32>> = HashMap::new();
    let mut needed_nodes = HashSet::new();
    for r in link_rows {
        let nid = r.i32("nodeId");
        let pid = r.i32("productId");
        if prod_rows.contains_key(&pid) {
            prod_node_ids.entry(pid).or_default().push(nid);
            needed_nodes.insert(nid);
        }
    }
    for nid in needed_nodes {
        if let Some(n) = nodes_by_id.get_mut(&nid) {
            n.arch = resolve_node_arch(&state.db, &state.kv, n.id, n.arch.as_deref()).await;
        }
    }

    let images: Vec<ImageRow> = state
        .db
        .query_all(r#"SELECT * FROM "Image" WHERE "enabled" = true"#, db_params![])
        .await?
        .iter()
        .map(ImageRow::from_row)
        .collect();

    let count_rows = state
        .db
        .query_all(
            r#"SELECT "planId", COUNT(*) AS "cnt" FROM "Instance"
               WHERE "planId" IS NOT NULL AND "status" <> 'DELETED'
               GROUP BY "planId""#,
            db_params![],
        )
        .await?;
    let mut counts: HashMap<i32, i32> = HashMap::new();
    for r in count_rows {
        if let Some(pid) = r.opt_i32("planId") {
            counts.insert(pid, r.i64("cnt") as i32);
        }
    }

    let mut out = Vec::new();
    for plan in &plan_rows {
        let Some(prod) = prod_rows.get(&plan.product_id) else {
            continue;
        };
        let pnodes: Vec<NodeRow> = prod_node_ids
            .get(&plan.product_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| nodes_by_id.get(id).cloned())
                    .collect()
            })
            .unwrap_or_default();
        let active = *counts.get(&plan.id).unwrap_or(&0);
        let dto = to_plan(
            plan,
            &pnodes,
            prod.node_options.as_ref(),
            active,
            Some(&images),
        );
        let has_regions = dto
            .get("regions")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        let has_prices = dto
            .get("prices")
            .and_then(|v| v.as_object())
            .is_some_and(|o| !o.is_empty());
        if has_regions && has_prices {
            out.push(dto);
        }
    }
    Ok(out)
}

pub async fn list_sale_plans(state: &AppState) -> Result<Vec<Value>, AppError> {
    if let Some(hit) = state.kv.cache_get_json::<Vec<Value>>("catalog", "sale-plans").await {
        return Ok(hit);
    }
    let val = load_sale_plans(state).await?;
    state.kv.cache_set_json("catalog", "sale-plans", 15, &val).await;
    Ok(val)
}

pub async fn list_sale_products(state: &AppState) -> Result<Vec<Value>, AppError> {
    if let Some(hit) = state
        .kv
        .cache_get_json::<Vec<Value>>("catalog", "sale-products")
        .await
    {
        return Ok(hit);
    }
    let plans = list_sale_plans(state).await?;
    let ids: HashSet<i32> = plans
        .iter()
        .filter_map(|p| p.get("productId").and_then(|v| v.as_i64()).map(|n| n as i32))
        .collect();
    if ids.is_empty() {
        let empty: Vec<Value> = Vec::new();
        state.kv.cache_set_json("catalog", "sale-products", 15, &empty).await;
        return Ok(empty);
    }
    let prods: Vec<ProductRow> = state
        .db
        .query_all(
            r#"SELECT * FROM "Product" WHERE "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(ProductRow::from_row)
        .filter(|p| ids.contains(&p.id))
        .collect();
    let all_nodes: HashMap<i32, NodeRow> = state
        .db
        .query_all(r#"SELECT * FROM "Node" ORDER BY "id" ASC"#, db_params![])
        .await?
        .iter()
        .map(NodeRow::from_row)
        .map(|n| (n.id, n))
        .collect();
    let links = state
        .db
        .query_all(
            r#"SELECT "A" AS "nodeId", "B" AS "productId" FROM "_NodeToProduct" ORDER BY "A" ASC"#,
            db_params![],
        )
        .await?;
    let mut prod_nodes: HashMap<i32, Vec<NodeRow>> = HashMap::new();
    for r in links {
        if let Some(n) = all_nodes.get(&r.i32("nodeId")) {
            prod_nodes
                .entry(r.i32("productId"))
                .or_default()
                .push(n.clone());
        }
    }
    let egress_node_ids: HashSet<i32> = all_nodes
        .values()
        .filter(|n| n.enabled && n.egress_enabled)
        .map(|n| n.id)
        .collect();
    let egress_by_node = enabled_egresses_by_node(&state.db, &egress_node_ids).await?;
    let out: Vec<Value> = prods
        .iter()
        .map(|p| {
            let ns = prod_nodes.get(&p.id).map(Vec::as_slice).unwrap_or(&[]);
            let mut dto = to_product(p, ns);
            if let Some(obj) = dto.as_object_mut() {
                let mut by_region: serde_json::Map<String, Value> = serde_json::Map::new();
                if is_nat_type(&p.r#type) {
                    let mut seen_per_region: HashMap<String, HashSet<(Option<String>, String)>> =
                        HashMap::new();
                    let mut lists: HashMap<String, Vec<Value>> = HashMap::new();
                    for n in ns {
                        if !n.enabled || !n.egress_enabled {
                            continue;
                        }
                        if let Some(items) = egress_by_node.get(&n.id) {
                            let seen = seen_per_region.entry(n.region.clone()).or_default();
                            let list = lists.entry(n.region.clone()).or_default();
                            for e in items {
                                let key = (e.country.clone(), e.name.clone());
                                if seen.insert(key) {
                                    list.push(to_public_egress(e));
                                }
                            }
                        }
                    }
                    for (reg, list) in lists {
                        if !list.is_empty() {
                            by_region.insert(reg, Value::Array(list));
                        }
                    }
                }
                obj.insert("regionEgress".into(), Value::Object(by_region));
            }
            dto
        })
        .collect();
    state.kv.cache_set_json("catalog", "sale-products", 15, &out).await;
    Ok(out)
}

pub async fn list_enabled_images(state: &AppState) -> Result<Vec<Value>, AppError> {
    if let Some(hit) = state.kv.cache_get_json::<Vec<Value>>("catalog", "images").await {
        return Ok(hit);
    }
    let out: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT * FROM "Image" WHERE "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(ImageRow::from_row)
        .map(|img| to_image(&img))
        .collect();
    state.kv.cache_set_json("catalog", "images", 300, &out).await;
    Ok(out)
}

// ───────── Store Handlers ─────────

async fn get_plans(State(st): State<AppState>, ConsoleUser(_): ConsoleUser) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(list_sale_plans(&st).await?))
}

async fn get_products(State(st): State<AppState>, ConsoleUser(_): ConsoleUser) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(list_sale_products(&st).await?))
}

async fn get_images(State(st): State<AppState>, ConsoleUser(_): ConsoleUser) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(list_enabled_images(&st).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateOrderBody {
    plan_id: i32,
    region: String,
    image_id: i32,
    cycle: String,
    hostname: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_ssh_keys")]
    ssh_keys: Vec<String>,
    #[serde(default)]
    coupon_code: Option<String>,
    #[serde(default)]
    node_id: Option<i32>,
    #[serde(default)]
    night_market_offer_id: Option<i32>,
}

async fn post_orders(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<CreateOrderBody>,
) -> Result<Json<Value>, AppError> {
    if body.plan_id <= 0 {
        return Err(AppError::bad_request(t("plan.unavailable")));
    }
    if body.region.is_empty() {
        return Err(AppError::bad_request(t("v.regionRequired")));
    }
    if body.image_id <= 0 {
        return Err(AppError::bad_request(t("v.imageRequired")));
    }
    if !BILLING_CYCLES.contains(&body.cycle.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    validate_hostname(&body.hostname)?;
    let password = body
        .password
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| {
            validate_instance_password(s).map_err(AppError::bad_request)?;
            Ok::<String, AppError>(s.to_string())
        })
        .transpose()?;
    validate_ssh_keys(&body.ssh_keys)?;
    let coupon_code = body
        .coupon_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    ensure_oauth_bound(&st, user.id, Some(&user.role)).await?;
    let meta = create_purchase_invoice(
        &st,
        &user,
        PurchaseInput {
            plan_id: body.plan_id,
            region: body.region,
            image_id: body.image_id,
            cycle: body.cycle,
            hostname: body.hostname,
            password,
            ssh_keys: body.ssh_keys,
            coupon_code,
            node_id: body.node_id,
            night_market_offer_id: body.night_market_offer_id,
        },
    )
    .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "billing.invoice_create",
        Some(&meta.inv.no),
    )
    .await;
    Ok(Json(json!({ "invoice": invoice_to_json(&meta) })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CouponQuoteBody {
    kind: String,
    code: String,
    #[serde(default)]
    plan_id: Option<i32>,
    #[serde(default)]
    cycle: Option<String>,
    #[serde(default)]
    instance_id: Option<i32>,
    #[serde(default = "default_one")]
    periods: i32,
}

fn default_one() -> i32 {
    1
}

async fn post_coupon_quote(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<CouponQuoteBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "store-coupon", &user.id.to_string(), 30, 60).await?;
    let code = body.code.trim();
    if code.is_empty() || code.chars().count() > 32 {
        return Err(AppError::bad_request(t("coupon.codeRequired")));
    }
    let (product_id, plan_id, cycle, amount, periods) = match body.kind.as_str() {
        "NEW" => {
            let pid = body
                .plan_id
                .filter(|&x| x > 0)
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            let cyc = body
                .cycle
                .as_deref()
                .filter(|c| BILLING_CYCLES.contains(c))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            let plan = find_plan_by_id(&st.db, pid)
                .await?
                .filter(|p| p.enabled)
                .ok_or_else(|| AppError::not_found(t("plan.unavailable")))?;
            let prod = find_product_by_id(&st.db, plan.product_id)
                .await?
                .filter(|p| p.enabled)
                .ok_or_else(|| AppError::not_found(t("plan.unavailable")))?;
            let price = plan
                .price_for_cycle(cyc)
                .ok_or_else(|| AppError::bad_request(t("coupon.freeOrder")))?;
            (Some(prod.id), Some(plan.id), cyc.to_string(), price, 1)
        }
        "RENEW" => {
            let iid = body
                .instance_id
                .filter(|&x| x > 0)
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            let periods = body.periods.clamp(1, 36);
            let row = st
                .db
                .query_opt(
                    r#"SELECT * FROM "Instance" WHERE "id" = $1 AND "userId" = $2 AND "status" NOT IN ('DELETED', 'DELETING')"#,
                    db_params![iid, user.id],
                )
                .await?
                .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
            let inst = InstanceRow::from_row(&row);
            if inst.night_renew_price.is_some() {
                return Err(AppError::bad_request(t("night.noStacking")));
            }
            let prod_id = match inst.plan_id {
                Some(pid) => find_plan_by_id(&st.db, pid).await?.map(|p| p.product_id),
                None => None,
            };
            (
                prod_id,
                inst.plan_id,
                inst.billing_cycle,
                inst.price * Decimal::from(periods),
                periods,
            )
        }
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    };

    let (coupon, discount) = quote_coupon_db(
        &st,
        &st.db,
        code,
        &CouponTarget {
            user_id: user.id,
            kind: &body.kind,
            product_id,
            plan_id,
            cycle: &cycle,
            amount,
            periods,
        },
    )
    .await?;
    Ok(Json(json!({
        "code": coupon.code,
        "name": coupon.name,
        "mode": if coupon.mode == "RECURRING" { "RECURRING" } else { "ONCE" },
        "type": if coupon.r#type == "AMOUNT" { "AMOUNT" } else { "PERCENT" },
        "value": money_str(coupon.value),
        "amount": money_str(amount),
        "discount": money_str(discount),
        "total": money_str(amount - discount),
    })))
}

async fn get_dashboard(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    let now = Utc::now();
    let soon = now + Duration::days(7);
    let total = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "userId" = $1 AND "status" <> 'DELETED'"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let running = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "userId" = $1 AND "status" = 'RUNNING'"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let expiring_soon = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "userId" = $1 AND "status" <> 'DELETED' AND "expiresAt" <= $2"#,
            db_params![user.id, soon],
        )
        .await?
        .i64("cnt");
    let ann_rows: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "Announcement"
               WHERE "published" = true AND ("expiresAt" IS NULL OR "expiresAt" > $1)
               ORDER BY "pinned" DESC, "id" DESC LIMIT 5"#,
            db_params![now],
        )
        .await?
        .iter()
        .map(AnnouncementRow::from_row)
        .map(|a| to_announcement(&a))
        .collect();
    let task_rows: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT t.*, i."name" AS "instName"
               FROM "Task" t
               INNER JOIN "Instance" i ON i."id" = t."instanceId"
               WHERE i."userId" = $1
               ORDER BY t."id" DESC LIMIT 8"#,
            db_params![user.id],
        )
        .await?
        .into_iter()
        .map(|r| {
            let task = TaskRow::from_row(&r);
            let iname = r.opt_str("instName");
            to_task(&task, iname.as_deref(), None)
        })
        .collect();
    Ok(Json(json!({
        "balance": money_str(user.balance),
        "instances": { "total": total, "running": running, "expiringSoon": expiring_soon },
        "announcements": ann_rows,
        "recentTasks": task_rows,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BalanceLogQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default = "default_all")]
    kind: String,
    #[serde(default)]
    r#type: Option<String>,
}

fn default_all() -> String {
    "all".to_string()
}

async fn get_billing_logs(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(q): Query<BalanceLogQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    const ALLOWED_LOG_TYPES: &[&str] = &[
        "RECHARGE", "REDEEM", "PURCHASE", "RENEW", "REFUND", "ADJUST", "TRANSFER", "MARKET",
        "TRAFFIC", "SWITCH", "AFF",
    ];
    let mut params: Vec<Param> = vec![Param::from(user.id)];
    let mut conds = vec![r#""userId" = $1"#.to_string()];
    match q.kind.as_str() {
        "all" | "" => {}
        "recharge" => conds.push(
            r#"("type" IN ('RECHARGE', 'REDEEM') OR ("type" = 'ADJUST' AND "amount" > 0))"#.to_string(),
        ),
        "charge" => conds.push(
            r#"("type" IN ('PURCHASE', 'RENEW', 'REFUND', 'TRANSFER', 'TRAFFIC', 'SWITCH', 'MARKET') OR ("type" = 'ADJUST' AND "amount" < 0))"#
                .to_string(),
        ),
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    }
    if let Some(ref ty) = q.r#type.as_deref().filter(|s| !s.is_empty()) {
        if !ALLOWED_LOG_TYPES.contains(ty) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from((*ty).to_string()));
        conds.push(format!(r#""type" = ${}"#, params.len()));
    }
    let where_sql = conds.join(" AND ");
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "BalanceLog" WHERE {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");
    params.push(Param::from(page_size));
    let lp = params.len();
    params.push(Param::from(offset));
    let op = params.len();
    let mut items: Vec<Value> = st
        .db
        .query_all(
            &format!(
                r#"SELECT * FROM "BalanceLog" WHERE {where_sql} ORDER BY "id" DESC LIMIT ${lp} OFFSET ${op}"#
            ),
            &params,
        )
        .await?
        .iter()
        .map(BalanceLogRow::from_row)
        .map(|l| to_balance_log(&l, None))
        .collect();
    crate::services::billing::hydrate_balance_logs(&st, &mut items).await;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn get_billing_summary(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    expire_overdue_invoices_db(&st.db, Some(user.id), None, None, None).await?;
    let now = Utc::now();
    let month_start = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .unwrap();
    let spend_m = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "s" FROM "BalanceLog"
               WHERE "userId" = $1 AND "type" IN ('PURCHASE', 'RENEW', 'REFUND', 'TRANSFER', 'TRAFFIC', 'MARKET', 'SWITCH')
                 AND "createdAt" >= $2"#,
            db_params![user.id, month_start],
        )
        .await?
        .decimal("s");
    let spend_t = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "s" FROM "BalanceLog"
               WHERE "userId" = $1 AND "type" IN ('PURCHASE', 'RENEW', 'REFUND', 'TRANSFER', 'TRAFFIC', 'MARKET', 'SWITCH')"#,
            db_params![user.id],
        )
        .await?
        .decimal("s");
    let rech_m = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "s" FROM "BalanceLog"
               WHERE "userId" = $1 AND "type" IN ('RECHARGE', 'REDEEM') AND "createdAt" >= $2"#,
            db_params![user.id, month_start],
        )
        .await?
        .decimal("s");
    let rech_t = st
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "s" FROM "BalanceLog"
               WHERE "userId" = $1 AND "type" IN ('RECHARGE', 'REDEEM')"#,
            db_params![user.id],
        )
        .await?
        .decimal("s");
    let active = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "userId" = $1 AND "status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let pend = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt", COALESCE(SUM("amount"), 0) AS "s" FROM "Invoice" WHERE "userId" = $1 AND "status" = 'PENDING'"#,
            db_params![user.id],
        )
        .await?;
    Ok(Json(json!({
        "balance": money_str(user.balance),
        "monthSpend": money_str(if spend_m.is_sign_negative() { -spend_m } else { Decimal::ZERO }),
        "totalSpend": money_str(if spend_t.is_sign_negative() { -spend_t } else { Decimal::ZERO }),
        "monthRecharge": money_str(rech_m),
        "totalRecharge": money_str(rech_t),
        "activeInstances": active,
        "pendingInvoicesCount": pend.i64("cnt"),
        "pendingInvoicesAmount": money_str(pend.decimal("s")),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrdersQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
}

async fn get_billing_orders(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(q): Query<OrdersQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut params: Vec<Param> = vec![Param::from(user.id)];
    let mut conds = vec![r#"o."userId" = $1"#.to_string()];
    if let Some(s) = q.status.as_deref().filter(|s| !s.is_empty()) {
        if !matches!(s, "PAID" | "REFUNDED") {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"o."status" = ${}"#, params.len()));
    }
    if let Some(ty) = q.r#type.as_deref().filter(|s| !s.is_empty()) {
        if !matches!(ty, "NEW" | "RENEW") {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(ty.to_string()));
        conds.push(format!(r#"o."type" = ${}"#, params.len()));
    }
    let where_sql = conds.join(" AND ");
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "Order" o WHERE {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");
    params.push(Param::from(page_size));
    let lp = params.len();
    params.push(Param::from(offset));
    let op = params.len();
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT o.*, i."hostname" AS "instHostname", i."type" AS "instType",
                          pl."name" AS "planName", pr."name" AS "prodName"
                   FROM "Order" o
                   LEFT JOIN "Instance" i ON i."id" = o."instanceId"
                   LEFT JOIN "Plan" pl ON pl."id" = o."planId"
                   LEFT JOIN "Product" pr ON pr."id" = pl."productId"
                   WHERE {where_sql}
                   ORDER BY o."id" DESC LIMIT ${lp} OFFSET ${op}"#
            ),
            &params,
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let ord = OrderRow::from_row(&r);
            let ih = r.opt_str("instHostname");
            let it = r.opt_str("instType");
            let pn = r.opt_str("planName");
            let prn = r.opt_str("prodName");
            let inst_t = ih.as_deref().zip(it.as_deref());
            let plan_t = pn.as_deref().map(|n| (n, prn.as_deref().unwrap_or("")));
            to_order(&ord, None, inst_t, plan_t)
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

#[derive(Deserialize)]
struct RedeemBody {
    code: String,
}

async fn post_redeem(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<RedeemBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "billing-redeem", &user.id.to_string(), 10, 60).await?;
    let code = body.code.trim();
    if code.len() < 4 || code.len() > 64 {
        return Err(AppError::bad_request(t("v.redeemRequired")));
    }
    let bal = redeem_code(&st, user.id, code).await?;
    log_activity(&st, Some(&ctx.0.ip), Some(user.id), "billing.redeem", None).await;
    Ok(Json(json!({ "balance": money_str(bal) })))
}

async fn get_aff(State(st): State<AppState>, ConsoleUser(user): ConsoleUser) -> Result<Json<Value>, AppError> {
    Ok(Json(aff_summary(&st, &user).await?))
}

async fn get_aff_logs(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(pg): Query<PageQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, _) = pg.normalized();
    let (items, total) = aff_logs(&st, user.id, page, page_size).await?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn post_aff_withdraw(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "aff-withdraw", &user.id.to_string(), 10, 60).await?;
    let (amount, balance) = withdraw_aff(&st, user.id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "billing.aff_withdraw",
        Some(&money_str(amount)),
    )
    .await;
    Ok(Json(json!({
        "amount": money_str(amount),
        "balance": money_str(balance),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserLogsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    module: Option<String>,
}

async fn get_user_logs(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(q): Query<UserLogsQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut params: Vec<Param> = vec![Param::from(user.id)];
    let mut conds = vec![r#"a."userId" = $1"#.to_string()];
    if let Some(m) = q.module.as_deref().filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("{m}.%")));
        conds.push(format!(r#"a."action" LIKE ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = params.len();
        conds.push(format!(
            r#"(LOWER(a."action") LIKE ${p} OR LOWER(COALESCE(a."detail", '')) LIKE ${p} OR LOWER(COALESCE(a."ip", '')) LIKE ${p})"#
        ));
    }
    let where_sql = conds.join(" AND ");
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "ActivityLog" a WHERE {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");
    params.push(Param::from(page_size));
    let lp = params.len();
    params.push(Param::from(offset));
    let op = params.len();
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT a.*, u."username" AS "uName"
                   FROM "ActivityLog" a
                   LEFT JOIN "User" u ON u."id" = a."userId"
                   WHERE {where_sql}
                   ORDER BY a."id" DESC LIMIT ${lp} OFFSET ${op}"#
            ),
            &params,
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let uid = r.opt_i32("userId");
            let uname = r.opt_str("uName");
            let user_t = uid.zip(uname.as_deref());
            to_activity(
                r.i32("id"),
                &r.str("action"),
                r.opt_str("detail").as_deref(),
                r.opt_str("ip").as_deref(),
                r.datetime("createdAt"),
                user_t,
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

// ───────── Notifications (AuthUser: both user & admin) ─────────

async fn get_announcements(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let now = Utc::now();
    let rows = st
        .db
        .query_all(
            r#"SELECT * FROM "Announcement"
               WHERE "published" = true AND ("expiresAt" IS NULL OR "expiresAt" > $1)
               ORDER BY "pinned" DESC, "id" DESC LIMIT 50"#,
            db_params![now],
        )
        .await?;
    let read_ids: HashSet<i32> = st
        .db
        .query_all(
            r#"SELECT "announcementId" FROM "AnnouncementRead" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .into_iter()
        .map(|r| r.i32("announcementId"))
        .collect();
    let out: Vec<Value> = rows
        .iter()
        .map(AnnouncementRow::from_row)
        .map(|a| {
            let mut v = to_announcement(&a);
            if let Some(m) = v.as_object_mut() {
                m.insert(
                    "read".to_string(),
                    json!(read_ids.contains(&a.id) || a.created_at < user.created_at),
                );
            }
            v
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize, Default)]
struct IdsBody {
    #[serde(default)]
    ids: Option<Vec<i32>>,
}

async fn post_announcements_read(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
    body: Option<Json<IdsBody>>,
) -> Result<Json<Value>, AppError> {
    let filter_ids: Option<HashSet<i32>> = body
        .and_then(|b| b.0.ids)
        .map(|v| v.into_iter().take(200).collect());
    let visible: Vec<i32> = st
        .db
        .query_all(
            r#"SELECT "id" FROM "Announcement" WHERE "published" = true AND ("expiresAt" IS NULL OR "expiresAt" > $1)"#,
            db_params![Utc::now()],
        )
        .await?
        .into_iter()
        .map(|r| r.i32("id"))
        .filter(|id| filter_ids.as_ref().is_none_or(|s| s.contains(id)))
        .collect();
    let done: HashSet<i32> = st
        .db
        .query_all(
            r#"SELECT "announcementId" FROM "AnnouncementRead" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .into_iter()
        .map(|r| r.i32("announcementId"))
        .collect();
    let mut marked = 0usize;
    let now = Utc::now();
    for aid in visible {
        if !done.contains(&aid) {
            let _ = st
                .db
                .execute(
                    r#"INSERT INTO "AnnouncementRead" ("userId", "announcementId", "readAt") VALUES ($1, $2, $3) ON CONFLICT DO NOTHING"#,
                    db_params![user.id, aid, now],
                )
                .await;
            marked += 1;
        }
    }
    Ok(Json(json!({ "ok": true, "marked": marked })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagesQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    unread: Option<String>,
}

async fn get_messages(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
    Query(q): Query<MessagesQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let unread_only = matches!(q.unread.as_deref(), Some("true" | "1"));
    let where_sql = if unread_only {
        r#""userId" = $1 AND "readAt" IS NULL"#
    } else {
        r#""userId" = $1"#
    };
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "Message" WHERE {where_sql}"#),
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let unread = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Message" WHERE "userId" = $1 AND "readAt" IS NULL"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT * FROM "Message" WHERE {where_sql} ORDER BY "id" DESC LIMIT $2 OFFSET $3"#
            ),
            db_params![user.id, page_size, offset],
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.i32("id"),
                "title": r.str("title"),
                "content": r.str("content"),
                "read": r.opt_datetime("readAt").is_some(),
                "createdAt": iso(r.datetime("createdAt")),
            })
        })
        .collect();
    Ok(Json(json!({
        "unread": unread,
        "total": total,
        "page": page,
        "pageSize": page_size,
        "items": items,
    })))
}

async fn post_messages_read(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
    body: Option<Json<IdsBody>>,
) -> Result<Json<Value>, AppError> {
    let now = Utc::now();
    if let Some(ids) = body.and_then(|b| b.0.ids) {
        for id in ids.into_iter().take(500) {
            st.db
                .execute(
                    r#"UPDATE "Message" SET "readAt" = $1 WHERE "id" = $2 AND "userId" = $3 AND "readAt" IS NULL"#,
                    db_params![now, id, user.id],
                )
                .await?;
        }
    } else {
        st.db
            .execute(
                r#"UPDATE "Message" SET "readAt" = $1 WHERE "userId" = $2 AND "readAt" IS NULL"#,
                db_params![now, user.id],
            )
            .await?;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn post_messages_delete(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
    body: Option<Json<IdsBody>>,
) -> Result<Json<Value>, AppError> {
    let mut deleted: u64 = 0;
    if let Some(ids) = body.and_then(|b| b.0.ids) {
        for id in ids.into_iter().take(500) {
            deleted += st
                .db
                .execute(
                    r#"DELETE FROM "Message" WHERE "id" = $1 AND "userId" = $2"#,
                    db_params![id, user.id],
                )
                .await?;
        }
    } else {
        deleted = st
            .db
            .execute(
                r#"DELETE FROM "Message" WHERE "userId" = $1 AND "readAt" IS NOT NULL"#,
                db_params![user.id],
            )
            .await?;
    }
    Ok(Json(json!({ "deleted": deleted })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/store/plans", get(get_plans))
        .route("/api/store/products", get(get_products))
        .route("/api/store/images", get(get_images))
        .route("/api/store/orders", post(post_orders))
        .route("/api/store/coupon", post(post_coupon_quote))
        .route("/api/dashboard", get(get_dashboard))
        .route("/api/billing/logs", get(get_billing_logs))
        .route("/api/billing/summary", get(get_billing_summary))
        .route("/api/billing/orders", get(get_billing_orders))
        .route("/api/billing/redeem", post(post_redeem))
        .route("/api/aff", get(get_aff))
        .route("/api/aff/logs", get(get_aff_logs))
        .route("/api/aff/withdraw", post(post_aff_withdraw))
        .route("/api/logs", get(get_user_logs))
        .route("/api/announcements", get(get_announcements))
        .route("/api/announcements/read", post(post_announcements_read))
        .route("/api/messages", get(get_messages))
        .route("/api/messages/read", post(post_messages_read))
        .route("/api/messages/delete", post(post_messages_delete))
}
