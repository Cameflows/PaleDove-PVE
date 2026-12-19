use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use chrono::{Duration, Utc};
use rand::rngs::OsRng;
use rand::Rng;
use regex::Regex;
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::db::{DbTx, Param};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_for, t_vars, t_vars_for};
use crate::services::aff::mask_name;
use crate::services::coupons::calc_renewal_price;
use crate::services::market_ping::{begin_listing_ping, can_retry, ping_detail, ping_summary};
use crate::services::models::{
    change_balance_tx, find_user_by_id, CouponRow, InstanceRow, IpAddressRow, MarketListingRow,
    NodeRow, PlanRow, ProductRow, UserRow,
};
use crate::services::realname::is_real_name_approved;
use crate::services::serializers::traffic_used_bytes;
use crate::services::tasks::{enqueue_task, has_active_task, EnqueueOptions};
use crate::services::transfer::{notify, resolve_reinstall_image, transfer_instance, TransferOptions};
use crate::shared::{decimal_round2, iso, money_str};
use crate::state::AppState;

const MARKET_SAFETY_MS: i64 = 5 * 60_000;
const DAY_MS: i64 = 24 * 3600_000;
const PRICE_MAX: i64 = 1_000_000;
const FEATURE_MS: i64 = 24 * 3600_000;

/// 将后台配置转换为实际门槛（毫秒），最小 5 分钟
pub fn market_min_left_ms(min_days: i32) -> i64 {
    let days = min_days.max(0) as i64;
    (days * DAY_MS).max(MARKET_SAFETY_MS)
}

/// 手续费：成交价 × 费率，四舍五入到分
pub fn market_fee(price: Decimal, rate: f64) -> Decimal {
    let r = Decimal::try_from(rate).unwrap_or(Decimal::ZERO);
    decimal_round2(price * r / Decimal::from(100))
}

#[derive(Debug, Clone)]
struct HydratedListing {
    row: MarketListingRow,
    inst: InstanceRow,
    node: NodeRow,
    coupon: Option<CouponRow>,
    image_name: Option<String>,
    ip_address: Option<IpAddressRow>,
    plan: Option<PlanRow>,
    product: Option<ProductRow>,
    seller_username: String,
    buyer_username: Option<String>,
    target_username: Option<String>,
}

async fn hydrate_listings(
    state: &AppState,
    rows: Vec<MarketListingRow>,
) -> Result<Vec<HydratedListing>, AppError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let inst_ids: Vec<i32> = rows.iter().map(|r| r.instance_id).collect();
    let inst_map: HashMap<i32, InstanceRow> = state
        .db
        .query_all(r#"SELECT * FROM "Instance""#, db_params![])
        .await?
        .into_iter()
        .map(|r| InstanceRow::from_row(&r))
        .filter(|i| inst_ids.contains(&i.id))
        .map(|i| (i.id, i))
        .collect();

    let node_ids: HashSet<i32> = inst_map.values().map(|i| i.node_id).collect();
    let node_map: HashMap<i32, NodeRow> = state
        .db
        .query_all(r#"SELECT * FROM "Node""#, db_params![])
        .await?
        .into_iter()
        .map(|r| NodeRow::from_row(&r))
        .filter(|n| node_ids.contains(&n.id))
        .map(|n| (n.id, n))
        .collect();

    let coupon_ids: HashSet<i32> = inst_map.values().filter_map(|i| i.coupon_id).collect();
    let coupon_map: HashMap<i32, CouponRow> = if coupon_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .db
            .query_all(r#"SELECT * FROM "Coupon""#, db_params![])
            .await?
            .into_iter()
            .map(|r| CouponRow::from_row(&r))
            .filter(|c| coupon_ids.contains(&c.id))
            .map(|c| (c.id, c))
            .collect()
    };

    let image_ids: HashSet<i32> = inst_map.values().filter_map(|i| i.image_id).collect();
    let image_map: HashMap<i32, String> = if image_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .db
            .query_all(r#"SELECT "id", "name" FROM "Image""#, db_params![])
            .await?
            .into_iter()
            .filter(|r| image_ids.contains(&r.i32("id")))
            .map(|r| (r.i32("id"), r.str("name")))
            .collect()
    };

    let ip_map: HashMap<i32, IpAddressRow> = state
        .db
        .query_all(
            r#"SELECT * FROM "IpAddress" WHERE "instanceId" IS NOT NULL"#,
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| IpAddressRow::from_row(&r))
        .filter_map(|ip| {
            let iid = ip.instance_id?;
            inst_ids.contains(&iid).then_some((iid, ip))
        })
        .collect();

    let plan_ids: HashSet<i32> = inst_map.values().filter_map(|i| i.plan_id).collect();
    let plan_map: HashMap<i32, PlanRow> = if plan_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .db
            .query_all(r#"SELECT * FROM "Plan""#, db_params![])
            .await?
            .into_iter()
            .map(|r| PlanRow::from_row(&r))
            .filter(|p| plan_ids.contains(&p.id))
            .map(|p| (p.id, p))
            .collect()
    };

    let prod_ids: HashSet<i32> = plan_map.values().map(|p| p.product_id).collect();
    let prod_map: HashMap<i32, ProductRow> = if prod_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .db
            .query_all(r#"SELECT * FROM "Product""#, db_params![])
            .await?
            .into_iter()
            .map(|r| ProductRow::from_row(&r))
            .filter(|p| prod_ids.contains(&p.id))
            .map(|p| (p.id, p))
            .collect()
    };

    let mut user_ids = HashSet::new();
    for r in &rows {
        user_ids.insert(r.seller_id);
        if let Some(b) = r.buyer_id {
            user_ids.insert(b);
        }
        if let Some(t) = r.target_user_id {
            user_ids.insert(t);
        }
    }
    let user_map: HashMap<i32, String> = state
        .db
        .query_all(r#"SELECT "id", "username" FROM "User""#, db_params![])
        .await?
        .into_iter()
        .filter(|r| user_ids.contains(&r.i32("id")))
        .map(|r| (r.i32("id"), r.str("username")))
        .collect();

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(inst) = inst_map.get(&row.instance_id).cloned() else {
            continue;
        };
        let Some(node) = node_map.get(&inst.node_id).cloned() else {
            continue;
        };
        let coupon = inst.coupon_id.and_then(|id| coupon_map.get(&id).cloned());
        let image_name = inst.image_id.and_then(|id| image_map.get(&id).cloned());
        let ip_address = ip_map.get(&inst.id).cloned();
        let plan = inst.plan_id.and_then(|id| plan_map.get(&id).cloned());
        let product = plan
            .as_ref()
            .and_then(|p| prod_map.get(&p.product_id).cloned());
        let seller_username = user_map
            .get(&row.seller_id)
            .cloned()
            .unwrap_or_default();
        let buyer_username = row.buyer_id.and_then(|id| user_map.get(&id).cloned());
        let target_username = row.target_user_id.and_then(|id| user_map.get(&id).cloned());
        out.push(HydratedListing {
            row,
            inst,
            node,
            coupon,
            image_name,
            ip_address,
            plan,
            product,
            seller_username,
            buyer_username,
            target_username,
        });
    }
    Ok(out)
}

async fn load_hydrated_by_id(
    state: &AppState,
    id: i32,
) -> Result<Option<HydratedListing>, AppError> {
    let Some(r) = state
        .db
        .query_opt(
            r#"SELECT * FROM "MarketListing" WHERE "id" = $1"#,
            db_params![id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut list = hydrate_listings(state, vec![MarketListingRow::from_row(&r)]).await?;
    Ok(list.pop())
}

fn json_tags(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn valid_sale_snapshot(row: &MarketListingRow) -> Option<&Value> {
    let s = row.snapshot.as_ref()?;
    let obj = s.as_object()?;
    if obj.get("instanceName").and_then(|v| v.as_str()).is_some()
        && obj.get("hostname").and_then(|v| v.as_str()).is_some()
    {
        Some(s)
    } else {
        None
    }
}

fn snapshot_for(row: &MarketListingRow, viewer_id: Option<i32>) -> Option<Value> {
    let snap = valid_sale_snapshot(row)?.clone();
    if viewer_id.is_none() {
        return Some(snap);
    }
    let mut out = snap;
    if let Some(buyer) = out.get_mut("buyer").and_then(|b| b.as_object_mut()) {
        let uname = buyer
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        buyer.insert("id".to_string(), json!(0));
        buyer.insert("username".to_string(), json!(mask_name(&uname)));
    }
    Some(out)
}

fn build_sale_snapshot(h: &HydratedListing, buyer: &UserRow, fee: Decimal) -> Value {
    let inst = &h.inst;
    let renew = calc_renewal_price(inst.price, inst.night_renew_price, h.coupon.as_ref());
    let pub_ip = if inst.r#type == "KVM_IPV4" {
        h.ip_address.as_ref().map(|a| a.address.clone())
    } else if h.node.public_ip.is_empty() {
        None
    } else {
        Some(h.node.public_ip.clone())
    };
    let ipv6: Vec<String> = inst
        .public_ipv6
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    json!({
        "takenAt": iso(Utc::now()),
        "instanceId": inst.id,
        "instanceName": inst.name,
        "hostname": inst.hostname,
        "nodeId": h.node.id,
        "nodeName": h.node.name,
        "region": h.node.region,
        "country": h.node.country,
        "product": h.product.as_ref().map(|p| p.name.as_str()),
        "plan": h.plan.as_ref().map(|p| p.name.as_str()),
        "type": inst.r#type,
        "cpu": inst.cpu,
        "memory": inst.memory,
        "disk": inst.disk,
        "bandwidthIn": inst.bandwidth_in,
        "bandwidthOut": inst.bandwidth_out,
        "traffic": inst.traffic,
        "trafficUsed": traffic_used_bytes(inst.traffic_in, inst.traffic_out, &inst.traffic_mode),
        "trafficMode": inst.traffic_mode,
        "publicIp": pub_ip,
        "privateIp": inst.private_ip,
        "ipv6": ipv6,
        "image": h.image_name,
        "instanceStatus": inst.status,
        "createdAt": iso(inst.created_at),
        "expiresAt": iso(inst.expires_at),
        "billingCycle": inst.billing_cycle,
        "renewPrice": money_str(renew),
        "seller": { "id": h.row.seller_id, "username": h.seller_username },
        "buyer": { "id": buyer.id, "username": buyer.username },
        "price": money_str(h.row.price),
        "fee": money_str(fee),
        "income": money_str(h.row.price - fee),
        "mode": h.row.mode,
    })
}

fn to_listing_json(h: &HydratedListing, viewer_id: Option<i32>) -> Value {
    let inst = &h.inst;
    let renew = calc_renewal_price(inst.price, inst.night_renew_price, h.coupon.as_ref());
    let ipv6_cnt = inst
        .public_ipv6
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .count();
    let product_json = h.product.as_ref().map(|p| {
        json!({
            "name": p.name,
            "tags": json_tags(p.tags.as_ref()),
            "description": p.description,
        })
    });
    let mut base = json!({
        "id": h.row.id,
        "mine": viewer_id.is_some_and(|v| v == h.row.seller_id),
        "targeted": h.row.target_user_id.is_some(),
        "status": h.row.status,
        "price": money_str(h.row.price),
        "mode": h.row.mode,
        "createdAt": iso(h.row.created_at),
        "region": h.node.region,
        "country": h.node.country,
        "product": product_json,
        "plan": h.plan.as_ref().map(|p| p.name.as_str()),
        "type": inst.r#type,
        "cpu": inst.cpu,
        "memory": inst.memory,
        "disk": inst.disk,
        "bandwidthIn": inst.bandwidth_in,
        "bandwidthOut": inst.bandwidth_out,
        "traffic": inst.traffic,
        "trafficUsed": traffic_used_bytes(inst.traffic_in, inst.traffic_out, &inst.traffic_mode),
        "trafficMode": inst.traffic_mode,
        "overLimitAction": inst.over_limit_action,
        "throttleRate": inst.throttle_rate,
        "ipv4": if inst.r#type == "KVM_IPV4" { "DEDICATED" } else { "NAT" },
        "ipv6Count": ipv6_cnt,
        "image": h.image_name,
        "renewPrice": money_str(renew),
        "billingCycle": inst.billing_cycle,
        "trafficResetPrice": inst.traffic_reset_price.map(money_str),
        "expiresAt": iso(inst.expires_at),
        "instanceStatus": inst.status,
        "seller": mask_name(&h.seller_username),
        "ping": ping_summary(h.row.ping.as_ref()),
        "published": h.row.published,
    });
    if let Some(snap) = valid_sale_snapshot(&h.row) {
        if let (Some(bm), Some(sm)) = (base.as_object_mut(), snap.as_object()) {
            for k in [
                "region",
                "country",
                "plan",
                "type",
                "cpu",
                "memory",
                "disk",
                "bandwidthIn",
                "bandwidthOut",
                "traffic",
                "trafficUsed",
                "trafficMode",
                "image",
                "renewPrice",
                "billingCycle",
                "expiresAt",
                "instanceStatus",
            ] {
                if let Some(v) = sm.get(k) {
                    bm.insert(k.to_string(), v.clone());
                }
            }
            let stype = sm.get("type").and_then(|v| v.as_str()).unwrap_or("");
            bm.insert(
                "ipv4".to_string(),
                json!(if stype == "KVM_IPV4" { "DEDICATED" } else { "NAT" }),
            );
            let v6len = sm
                .get("ipv6")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            bm.insert("ipv6Count".to_string(), json!(v6len));
        }
    }
    base
}

fn to_mine_json(h: &HydratedListing, viewer_id: Option<i32>, fee_rate: f64) -> Value {
    let fee = if h.row.status == "SOLD" {
        h.row.fee
    } else {
        market_fee(h.row.price, fee_rate)
    };
    let mut base = to_listing_json(h, viewer_id);
    let snap_hostname = valid_sale_snapshot(&h.row)
        .and_then(|s| s.get("hostname"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    if let Some(m) = base.as_object_mut() {
        m.insert("instanceId".to_string(), json!(h.row.instance_id));
        m.insert(
            "hostname".to_string(),
            json!(snap_hostname.unwrap_or_else(|| h.inst.hostname.clone())),
        );
        m.insert("snapshot".to_string(), json!(snapshot_for(&h.row, viewer_id)));
        m.insert("fee".to_string(), json!(money_str(fee)));
        m.insert("income".to_string(), json!(money_str(h.row.price - fee)));
        m.insert("soldAt".to_string(), json!(h.row.sold_at.map(iso)));
        m.insert(
            "buyer".to_string(),
            json!(h.buyer_username.as_deref().map(mask_name)),
        );
        m.insert("target".to_string(), json!(h.target_username));
        m.insert("endReason".to_string(), json!(h.row.end_reason));
    }
    base
}

fn to_admin_json(h: &HydratedListing, fee_rate: f64) -> Value {
    let mut base = to_mine_json(h, None, fee_rate);
    if let Some(m) = base.as_object_mut() {
        m.insert("sellerId".to_string(), json!(h.row.seller_id));
        m.insert("sellerName".to_string(), json!(h.seller_username));
        m.insert("buyerId".to_string(), json!(h.row.buyer_id));
        m.insert("buyer".to_string(), json!(h.buyer_username));
    }
    base
}

/// 实例当前不能挂牌的原因（可以挂牌时返回 None）
pub async fn sell_blocker(
    state: &AppState,
    inst: &InstanceRow,
    min_days: i32,
) -> Result<Option<String>, AppError> {
    if inst.provisioned_at.is_none() || !matches!(inst.status.as_str(), "RUNNING" | "STOPPED") {
        return Ok(Some(t("market.blocker.status")));
    }
    if inst.image_id.is_none() {
        return Ok(Some(t("market.blocker.noImage")));
    }
    let left_ms = inst.expires_at.timestamp_millis() - Utc::now().timestamp_millis();
    if left_ms < market_min_left_ms(min_days) {
        return Ok(Some(if min_days > 0 {
            t_vars(
                "market.blocker.expiresSoon",
                &[("days", &min_days.to_string())],
            )
        } else {
            t("market.blocker.expiresSoonNoDays")
        }));
    }
    if has_active_task(&state.db, inst.id).await? {
        return Ok(Some(t("market.blocker.busy")));
    }
    let listed = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "MarketListing" WHERE "instanceId" = $1 AND "status" = 'ACTIVE'"#,
            db_params![inst.id],
        )
        .await?
        .i64("cnt");
    if listed > 0 {
        return Ok(Some(t("market.blocker.listed")));
    }
    Ok(None)
}

pub async fn assert_not_listed(state: &AppState, instance_id: i32) -> Result<(), AppError> {
    let listed = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "MarketListing" WHERE "instanceId" = $1 AND "status" = 'ACTIVE'"#,
            db_params![instance_id],
        )
        .await?
        .i64("cnt");
    if listed > 0 {
        return Err(AppError::conflict(t("market.instanceListed")));
    }
    Ok(())
}

pub async fn close_listings_db(
    state: &AppState,
    instance_id: i32,
    reason: &str,
) -> Result<(), AppError> {
    state
        .db
        .execute(
            r#"UPDATE "MarketListing" SET "status" = 'REMOVED', "endReason" = $1, "updatedAt" = $2
               WHERE "instanceId" = $3 AND "status" = 'ACTIVE'"#,
            db_params![reason, Utc::now(), instance_id],
        )
        .await?;
    Ok(())
}

pub async fn close_listings_tx(
    tx: &mut DbTx<'_>,
    instance_id: i32,
    reason: &str,
) -> Result<(), AppError> {
    tx.execute(
        r#"UPDATE "MarketListing" SET "status" = 'REMOVED', "endReason" = $1, "updatedAt" = $2
           WHERE "instanceId" = $3 AND "status" = 'ACTIVE'"#,
        db_params![reason, Utc::now(), instance_id],
    )
    .await?;
    Ok(())
}

pub struct MarketQuery {
    pub page: i64,
    pub page_size: i64,
    pub region: Option<String>,
    pub q: Option<String>,
    pub inst_type: Option<String>,
    pub sort: String,
}

pub async fn list_market(
    state: &AppState,
    q: MarketQuery,
    viewer_id: Option<i32>,
) -> Result<Value, AppError> {
    let site = state.settings.site().await;
    if !site.market_enabled {
        return Ok(json!({
            "items": [],
            "total": 0,
            "page": q.page,
            "pageSize": q.page_size,
            "regions": [],
        }));
    }
    let cutoff = Utc::now() + Duration::milliseconds(market_min_left_ms(site.market_min_days));
    let mut base_params: Vec<Param> = vec![Param::from(cutoff)];
    let target_cond = if let Some(vid) = viewer_id {
        base_params.push(Param::from(vid));
        let p = base_params.len();
        format!(r#"(m."targetUserId" IS NULL OR m."targetUserId" = ${p} OR m."sellerId" = ${p})"#)
    } else {
        r#"m."targetUserId" IS NULL"#.to_string()
    };
    let base_where = format!(
        r#"m."status" = 'ACTIVE' AND m."published" = true
           AND i."status" IN ('RUNNING', 'STOPPED') AND i."expiresAt" > $1
           AND {target_cond}"#
    );

    let region_rows = state
        .db
        .query_all(
            &format!(
                r#"SELECT DISTINCT n."region"
                   FROM "MarketListing" m
                   INNER JOIN "Instance" i ON i."id" = m."instanceId"
                   INNER JOIN "Node" n ON n."id" = i."nodeId"
                   WHERE {base_where}"#
            ),
            &base_params,
        )
        .await?;
    let regions: Vec<String> = region_rows
        .into_iter()
        .map(|r| r.str("region"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut params = base_params;
    let mut conds = vec![base_where];
    if let Some(ref region) = q.region {
        params.push(Param::from(region.clone()));
        conds.push(format!(r#"n."region" = ${}"#, params.len()));
    }
    if let Some(ref ty) = q.inst_type {
        params.push(Param::from(ty.clone()));
        conds.push(format!(r#"i."type" = ${}"#, params.len()));
    }
    if let Some(ref query) = q.q {
        static ID_RE: OnceLock<Regex> = OnceLock::new();
        let re = ID_RE.get_or_init(|| Regex::new(r"^#?(\d{1,9})$").unwrap());
        let like = format!("%{}%", query.to_ascii_lowercase());
        params.push(Param::from(like));
        let lp = params.len();
        let name_cond = format!(r#"(LOWER(pl."name") LIKE ${lp} OR LOWER(pr."name") LIKE ${lp})"#);
        if let Some(id_val) = re
            .captures(query)
            .and_then(|c| c.get(1)?.as_str().parse::<i32>().ok())
        {
            params.push(Param::from(id_val));
            let ip = params.len();
            conds.push(format!(r#"(m."id" = ${ip} OR {name_cond})"#));
        } else {
            conds.push(name_cond);
        }
    }
    let where_sql = conds.join(" AND ");
    let order_sql = match q.sort.as_str() {
        "PRICE_ASC" => r#"m."price" ASC, m."id" DESC"#,
        "PRICE_DESC" => r#"m."price" DESC, m."id" DESC"#,
        "EXPIRES_DESC" => r#"i."expiresAt" DESC, m."id" DESC"#,
        _ => r#"m."id" DESC"#,
    };
    let from_sql = r#"FROM "MarketListing" m
        INNER JOIN "Instance" i ON i."id" = m."instanceId"
        INNER JOIN "Node" n ON n."id" = i."nodeId"
        LEFT JOIN "Plan" pl ON pl."id" = i."planId"
        LEFT JOIN "Product" pr ON pr."id" = pl."productId""#;

    let total = state
        .db
        .query_one(&format!("SELECT COUNT(*) AS \"cnt\" {from_sql} WHERE {where_sql}"), &params)
        .await?
        .i64("cnt");

    let offset = (q.page - 1).max(0) * q.page_size;
    params.push(Param::from(q.page_size));
    let lim_p = params.len();
    params.push(Param::from(offset));
    let off_p = params.len();
    let rows: Vec<MarketListingRow> = state
        .db
        .query_all(
            &format!(
                r#"SELECT m.* {from_sql} WHERE {where_sql} ORDER BY {order_sql} LIMIT ${lim_p} OFFSET ${off_p}"#
            ),
            &params,
        )
        .await?
        .iter()
        .map(MarketListingRow::from_row)
        .collect();
    let hydrated = hydrate_listings(state, rows).await?;
    let items: Vec<Value> = hydrated
        .iter()
        .map(|h| to_listing_json(h, viewer_id))
        .collect();
    Ok(json!({
        "items": items,
        "total": total,
        "page": q.page,
        "pageSize": q.page_size,
        "regions": regions,
    }))
}

/// 首页「市场资源」推荐
pub async fn featured_listing(state: &AppState) -> Result<Option<Value>, AppError> {
    let site = state.settings.site().await;
    if !site.market_enabled {
        return Ok(None);
    }
    let cutoff = Utc::now() + Duration::milliseconds(market_min_left_ms(site.market_min_days));
    let check_current = || async {
        let cur = state.settings.get_json("marketFeatured").await;
        let lid = cur
            .as_ref()
            .and_then(|v| v.get("listingId"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let until = cur
            .as_ref()
            .and_then(|v| v.get("until"))
            .and_then(|v| v.as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        if lid <= 0 || until.is_none_or(|u| u.timestamp_millis() <= Utc::now().timestamp_millis()) {
            return Ok::<Option<HydratedListing>, AppError>(None);
        }
        let row = state
            .db
            .query_opt(
                r#"SELECT m.* FROM "MarketListing" m
                   INNER JOIN "Instance" i ON i."id" = m."instanceId"
                   WHERE m."id" = $1 AND m."status" = 'ACTIVE' AND m."published" = true
                     AND m."targetUserId" IS NULL
                     AND i."status" IN ('RUNNING', 'STOPPED') AND i."expiresAt" > $2"#,
                db_params![lid, cutoff],
            )
            .await?;
        match row {
            Some(r) => Ok(hydrate_listings(state, vec![MarketListingRow::from_row(&r)])
                .await?
                .pop()),
            None => Ok(None),
        }
    };
    if let Some(hit) = check_current().await? {
        return Ok(Some(to_listing_json(&hit, None)));
    }
    state
        .kv
        .with_app_lock("market:featured", 10_000, || async {
            if let Some(again) = check_current().await? {
                return Ok(Some(to_listing_json(&again, None)));
            }
            let rows = state
                .db
                .query_all(
                    r#"SELECT m."id", m."sellerId" FROM "MarketListing" m
                       INNER JOIN "Instance" i ON i."id" = m."instanceId"
                       WHERE m."status" = 'ACTIVE' AND m."published" = true
                         AND m."targetUserId" IS NULL
                         AND i."status" IN ('RUNNING', 'STOPPED') AND i."expiresAt" > $1"#,
                    db_params![cutoff],
                )
                .await?;
            if rows.is_empty() {
                let _ = state
                    .settings
                    .set_setting("marketFeatured", json!({ "listingId": 0, "until": "" }))
                    .await;
                return Ok(None);
            }
            let pairs: Vec<(i32, i32)> = rows
                .into_iter()
                .map(|r| (r.i32("id"), r.i32("sellerId")))
                .collect();
            let sellers: Vec<i32> = pairs
                .iter()
                .map(|&(_, s)| s)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut rng = OsRng;
            let seller = sellers[rng.gen_range(0..sellers.len())];
            let own: Vec<i32> = pairs
                .into_iter()
                .filter(|&(_, s)| s == seller)
                .map(|(id, _)| id)
                .collect();
            let pick_id = own[rng.gen_range(0..own.len())];
            let until = iso(Utc::now() + Duration::milliseconds(FEATURE_MS));
            let _ = state
                .settings
                .set_setting("marketFeatured", json!({ "listingId": pick_id, "until": until }))
                .await;
            let h = load_hydrated_by_id(state, pick_id).await?;
            Ok(h.map(|x| to_listing_json(&x, None)))
        })
        .await
}

pub async fn sellable_instances(state: &AppState, user_id: i32) -> Result<Vec<Value>, AppError> {
    let site = state.settings.site().await;
    let rows = state
        .db
        .query_all(
            r#"SELECT i.*, n."region" AS "nodeRegion", pl."name" AS "planName"
               FROM "Instance" i
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               LEFT JOIN "Plan" pl ON pl."id" = i."planId"
               WHERE i."userId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING')
               ORDER BY i."id" DESC"#,
            db_params![user_id],
        )
        .await?;
    let coupon_rows = state
        .db
        .query_all(r#"SELECT * FROM "Coupon""#, db_params![])
        .await?;
    let coupons: HashMap<i32, CouponRow> = coupon_rows
        .iter()
        .map(CouponRow::from_row)
        .map(|c| (c.id, c))
        .collect();

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let inst = InstanceRow::from_row(&r);
        let region = r.str("nodeRegion");
        let plan_name = r.opt_str("planName");
        let coupon = inst.coupon_id.and_then(|cid| coupons.get(&cid));
        let renew = calc_renewal_price(inst.price, inst.night_renew_price, coupon);
        let blocker = sell_blocker(state, &inst, site.market_min_days).await?;
        out.push(json!({
            "id": inst.id,
            "hostname": inst.hostname,
            "region": region,
            "plan": plan_name,
            "type": inst.r#type,
            "cpu": inst.cpu,
            "memory": inst.memory,
            "disk": inst.disk,
            "renewPrice": money_str(renew),
            "billingCycle": inst.billing_cycle,
            "expiresAt": iso(inst.expires_at),
            "status": inst.status,
            "hasImage": inst.image_id.is_some(),
            "blocker": blocker,
        }));
    }
    Ok(out)
}

pub async fn my_listings(state: &AppState, user_id: i32) -> Result<Vec<Value>, AppError> {
    let site = state.settings.site().await;
    let rows: Vec<MarketListingRow> = state
        .db
        .query_all(
            r#"SELECT * FROM "MarketListing" WHERE "sellerId" = $1 ORDER BY "id" DESC LIMIT 200"#,
            db_params![user_id],
        )
        .await?
        .iter()
        .map(MarketListingRow::from_row)
        .collect();
    let hydrated = hydrate_listings(state, rows).await?;
    Ok(hydrated
        .iter()
        .map(|h| to_mine_json(h, Some(user_id), site.market_fee_rate))
        .collect())
}

pub async fn my_purchases(state: &AppState, user_id: i32) -> Result<Vec<Value>, AppError> {
    let site = state.settings.site().await;
    let rows: Vec<MarketListingRow> = state
        .db
        .query_all(
            r#"SELECT * FROM "MarketListing" WHERE "buyerId" = $1 AND "status" = 'SOLD' ORDER BY "soldAt" DESC LIMIT 200"#,
            db_params![user_id],
        )
        .await?
        .iter()
        .map(MarketListingRow::from_row)
        .collect();
    let hydrated = hydrate_listings(state, rows).await?;
    Ok(hydrated
        .iter()
        .map(|h| {
            let mut m = to_mine_json(h, Some(user_id), site.market_fee_rate);
            if let Some(obj) = m.as_object_mut() {
                let price = obj
                    .get("price")
                    .cloned()
                    .unwrap_or_else(|| json!("0.00"));
                obj.insert("fee".to_string(), json!("0.00"));
                obj.insert("income".to_string(), price);
                obj.insert("buyer".to_string(), Value::Null);
                obj.insert("target".to_string(), Value::Null);
            }
            m
        })
        .collect())
}

pub async fn listing_ping(
    state: &AppState,
    id: i32,
    viewer: Option<(i32, &str)>,
) -> Result<Value, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT m."status", m."published", m."sellerId", m."buyerId", m."targetUserId", m."ping", i."type" AS "instType"
               FROM "MarketListing" m
               INNER JOIN "Instance" i ON i."id" = m."instanceId"
               WHERE m."id" = $1"#,
            db_params![id],
        )
        .await?;
    let Some(r) = row else {
        return Err(AppError::not_found(t("market.notFound")));
    };
    let uid = viewer.map(|(id, _)| id);
    let is_admin = viewer.is_some_and(|(_, role)| role == "ADMIN");
    let seller_id = r.i32("sellerId");
    let buyer_id = r.opt_i32("buyerId");
    let target_id = r.opt_i32("targetUserId");
    let party = uid.is_some_and(|u| u == seller_id || buyer_id == Some(u));
    let visible = is_admin
        || party
        || (r.str("status") == "ACTIVE"
            && r.bool("published")
            && (target_id.is_none() || target_id == uid));
    if !visible {
        return Err(AppError::not_found(t("market.notFound")));
    }
    let ping_val = r.opt_json("ping");
    ping_detail(ping_val.as_ref(), &r.str("instType"))
        .ok_or_else(|| AppError::not_found(t("market.pingNone")))
}

async fn find_target(
    state: &AppState,
    account: &str,
    seller_id: i32,
) -> Result<UserRow, AppError> {
    let value = account.trim();
    let lower = value.to_ascii_lowercase();
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "User" WHERE "username" = $1 OR "email" = $2 LIMIT 1"#,
            db_params![value, lower],
        )
        .await?;
    let user = row
        .as_ref()
        .map(UserRow::from_row)
        .filter(|u| u.role == "USER")
        .ok_or_else(|| AppError::not_found(t("transfer.targetNotFound")))?;
    if user.status != "ACTIVE" {
        return Err(AppError::bad_request(t("transfer.targetDisabled")));
    }
    if user.id == seller_id {
        return Err(AppError::bad_request(t("transfer.sameOwner")));
    }
    Ok(user)
}

fn parse_price(raw: Decimal) -> Result<Decimal, AppError> {
    if raw <= Decimal::ZERO || raw > Decimal::from(PRICE_MAX) {
        return Err(AppError::bad_request(t_vars(
            "market.priceInvalid",
            &[("max", &PRICE_MAX.to_string())],
        )));
    }
    Ok(decimal_round2(raw))
}

async fn require_enabled(state: &AppState) -> Result<crate::settings::SiteSettings, AppError> {
    let site = state.settings.site().await;
    if !site.market_enabled {
        return Err(AppError::bad_request(t("market.disabled")));
    }
    Ok(site)
}

pub async fn create_listing(
    state: &AppState,
    user: &UserRow,
    instance_id: i32,
    price_raw: Decimal,
    target_account: Option<&str>,
) -> Result<Value, AppError> {
    let site = require_enabled(state).await?;
    let price = parse_price(price_raw)?;
    let inst_row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Instance" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![instance_id, user.id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let inst = InstanceRow::from_row(&inst_row);
    let node_row = state
        .db
        .query_one(
            r#"SELECT * FROM "Node" WHERE "id" = $1"#,
            db_params![inst.node_id],
        )
        .await?;
    let node = NodeRow::from_row(&node_row);
    let ip_row = state
        .db
        .query_opt(
            r#"SELECT * FROM "IpAddress" WHERE "instanceId" = $1"#,
            db_params![inst.id],
        )
        .await?
        .as_ref()
        .map(IpAddressRow::from_row);
    let target = match target_account.map(str::trim).filter(|s| !s.is_empty()) {
        Some(acc) => Some(find_target(state, acc, user.id).await?),
        None => None,
    };
    resolve_reinstall_image(state, &inst, inst.image_id.unwrap_or(0)).await?;

    let lock_key = format!("market-list:{}", inst.id);
    let created_id: i32 = state
        .kv
        .with_app_lock(&lock_key, 20_000, || async {
            if let Some(blocker) = sell_blocker(state, &inst, site.market_min_days).await? {
                return Err(AppError::bad_request(blocker));
            }
            let now = Utc::now();
            let row = state
                .db
                .query_one(
                    r#"INSERT INTO "MarketListing" ("instanceId", "sellerId", "planId", "price", "mode", "targetUserId", "published", "status", "fee", "createdAt", "updatedAt")
                       VALUES ($1, $2, $3, $4, 'REINSTALL', $5, false, 'ACTIVE', 0, $6, $7)
                       RETURNING "id""#,
                    db_params![
                        inst.id,
                        user.id,
                        inst.plan_id,
                        price,
                        target.as_ref().map(|t| t.id),
                        now,
                        now
                    ],
                )
                .await?;
            Ok(row.i32("id"))
        })
        .await?;

    let defer_stop =
        begin_listing_ping(state, created_id, &inst, &node, ip_row.as_ref(), user.id).await;
    if inst.status == "RUNNING" && !defer_stop {
        let _ = enqueue_task(
            state,
            EnqueueOptions::new(inst.id, "STOP").with_user(Some(user.id)),
        )
        .await;
    }
    let fresh = load_hydrated_by_id(state, created_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    Ok(to_mine_json(&fresh, Some(user.id), site.market_fee_rate))
}

async fn own_listing(
    state: &AppState,
    user_id: i32,
    id: i32,
) -> Result<HydratedListing, AppError> {
    let h = load_hydrated_by_id(state, id)
        .await?
        .filter(|x| x.row.seller_id == user_id)
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    if h.row.status != "ACTIVE" {
        return Err(AppError::conflict(t("market.unavailable")));
    }
    Ok(h)
}

pub async fn retry_listing_ping(
    state: &AppState,
    user_id: i32,
    id: i32,
) -> Result<Value, AppError> {
    let site = require_enabled(state).await?;
    let h = own_listing(state, user_id, id).await?;
    if !can_retry(&h.row.status, h.row.published, h.row.ping.as_ref()) {
        return Err(AppError::conflict(t("market.pingNoRetry")));
    }
    begin_listing_ping(
        state,
        h.row.id,
        &h.inst,
        &h.node,
        h.ip_address.as_ref(),
        user_id,
    )
    .await;
    let fresh = load_hydrated_by_id(state, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    Ok(to_mine_json(&fresh, Some(user_id), site.market_fee_rate))
}

pub async fn update_listing(
    state: &AppState,
    user_id: i32,
    id: i32,
    price_raw: Decimal,
) -> Result<Value, AppError> {
    let site = state.settings.site().await;
    own_listing(state, user_id, id).await?;
    let price = parse_price(price_raw)?;
    state
        .db
        .execute(
            r#"UPDATE "MarketListing" SET "price" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![price, Utc::now(), id],
        )
        .await?;
    let fresh = load_hydrated_by_id(state, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    Ok(to_mine_json(&fresh, Some(user_id), site.market_fee_rate))
}

pub async fn cancel_listing(state: &AppState, user_id: i32, id: i32) -> Result<(), AppError> {
    own_listing(state, user_id, id).await?;
    state
        .db
        .execute(
            r#"UPDATE "MarketListing" SET "status" = 'CANCELED', "updatedAt" = $1 WHERE "id" = $2 AND "status" = 'ACTIVE'"#,
            db_params![Utc::now(), id],
        )
        .await?;
    Ok(())
}

async fn reverse_sale(
    state: &AppState,
    h: &HydratedListing,
    buyer_id: i32,
    income: Decimal,
) -> Result<(), AppError> {
    let mut tx = state.db.begin().await?;
    let now = Utc::now();
    let desc = t_vars("log.marketRefund", &[("id", &h.row.id.to_string())]);
    change_balance_tx(&mut tx, buyer_id, h.row.price, "MARKET", &desc).await?;
    if income > Decimal::ZERO {
        let row = tx
            .query_one(
                r#"UPDATE "User" SET "balance" = "balance" - $1, "updatedAt" = $2 WHERE "id" = $3 RETURNING "balance""#,
                db_params![income, now, h.row.seller_id],
            )
            .await?;
        let bal_after = row.decimal("balance");
        tx.execute(
            r#"INSERT INTO "BalanceLog" ("userId", "type", "amount", "balanceAfter", "description", "createdAt")
               VALUES ($1, 'MARKET', $2, $3, $4, $5)"#,
            db_params![h.row.seller_id, -income, bal_after, desc, now],
        )
        .await?;
    }
    tx.execute(
        r#"UPDATE "MarketListing" SET "status" = 'ACTIVE', "buyerId" = NULL, "fee" = 0, "soldAt" = NULL, "snapshot" = NULL, "updatedAt" = $1
           WHERE "id" = $2"#,
        db_params![now, h.row.id],
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn buy_listing(state: &AppState, id: i32, buyer: &UserRow) -> Result<i32, AppError> {
    let site = require_enabled(state).await?;
    if buyer.role != "USER" || buyer.status != "ACTIVE" {
        return Err(AppError::forbidden(t("err.forbidden")));
    }
    let lock_key = format!("market-buy:{id}");
    state
        .kv
        .with_app_lock(&lock_key, 120_000, || async {
            let listing = load_hydrated_by_id(state, id).await?;
            let Some(h) = listing else {
                return Err(AppError::conflict(t("market.unavailable")));
            };
            if h.row.status != "ACTIVE" {
                return Err(AppError::conflict(t("market.unavailable")));
            }
            if !h.row.published {
                return Err(AppError::conflict(t("market.pingPending")));
            }
            if h.row.seller_id == buyer.id {
                return Err(AppError::bad_request(t("market.ownListing")));
            }
            if h.row.target_user_id.is_some_and(|tid| tid != buyer.id) {
                return Err(AppError::not_found(t("market.notFound")));
            }
            let inst = &h.inst;
            let left_ms = inst.expires_at.timestamp_millis() - Utc::now().timestamp_millis();
            if inst.user_id != h.row.seller_id
                || !matches!(inst.status.as_str(), "RUNNING" | "STOPPED")
                || left_ms < market_min_left_ms(site.market_min_days)
            {
                return Err(AppError::conflict(t("market.unavailable")));
            }
            if has_active_task(&state.db, inst.id).await? {
                return Err(AppError::conflict(t("market.blocker.busy")));
            }
            if h.node.require_real_name && !is_real_name_approved(state, buyer.id).await? {
                return Err(AppError::bad_request(t("transfer.targetRealName")));
            }

            let fee = market_fee(h.row.price, site.market_fee_rate);
            let income = h.row.price - fee;
            let snap = build_sale_snapshot(&h, buyer, fee);
            let label = h
                .plan
                .as_ref()
                .map(|p| p.name.as_str())
                .unwrap_or(&inst.hostname);

            let mut tx = state.db.begin().await?;
            let now = Utc::now();
            let claimed = tx
                .execute(
                    r#"UPDATE "MarketListing"
                       SET "status" = 'SOLD', "buyerId" = $1, "fee" = $2, "soldAt" = $3, "snapshot" = $4, "updatedAt" = $5
                       WHERE "id" = $6 AND "status" = 'ACTIVE' AND "published" = true"#,
                    db_params![buyer.id, fee, now, snap, now, id],
                )
                .await?;
            if claimed == 0 {
                return Err(AppError::conflict(t("market.unavailable")));
            }
            change_balance_tx(
                &mut tx,
                buyer.id,
                -h.row.price,
                "MARKET",
                &t_vars("log.marketBuy", &[("id", &id.to_string()), ("plan", label)]),
            )
            .await?;
            if income > Decimal::ZERO {
                change_balance_tx(
                    &mut tx,
                    h.row.seller_id,
                    income,
                    "MARKET",
                    &t_vars(
                        "log.marketSell",
                        &[
                            ("id", &id.to_string()),
                            ("plan", label),
                            ("fee", &money_str(fee)),
                        ],
                    ),
                )
                .await?;
            }
            crate::services::invoices::cancel_instance_pending_invoices_tx(&mut tx, inst.id).await?;
            tx.commit().await?;

            let remark = t_vars("market.transferRemark", &[("id", &id.to_string())]);
            let transfer_res = transfer_instance(
                state,
                inst,
                &h.node,
                TransferOptions {
                    actor_id: buyer.id,
                    by_admin: false,
                    target: &buyer.username,
                    mode: "REINSTALL",
                    image_id: inst.image_id,
                    remark: Some(&remark),
                    market: true,
                },
            )
            .await;
            if let Err(err) = transfer_res {
                let _ = reverse_sale(state, &h, buyer.id, income).await;
                return Err(err);
            }

            if let Some(seller) = find_user_by_id(&state.db, h.row.seller_id).await? {
                let price_s = format!("{}{}", site.currency, money_str(h.row.price));
                let fee_s = format!("{}{}", site.currency, money_str(fee));
                let inc_s = format!("{}{}", site.currency, money_str(income));
                let _ = notify(state, seller.id, seller.locale.as_deref(), |l| {
                    let title = t_vars_for(l, "market.msgSoldTitle", &[("plan", label)]);
                    let content = [
                        t_vars_for(
                            l,
                            "market.msgSold",
                            &[("id", &id.to_string()), ("plan", label), ("price", &price_s)],
                        ),
                        t_vars_for(
                            l,
                            "market.msgSoldIncome",
                            &[("fee", &fee_s), ("income", &inc_s)],
                        ),
                    ]
                    .join("\n");
                    (title, content)
                })
                .await;
            }
            let price_s = format!("{}{}", site.currency, money_str(h.row.price));
            let _ = notify(state, buyer.id, buyer.locale.as_deref(), |l| {
                let title = t_vars_for(l, "market.msgBoughtTitle", &[("plan", label)]);
                let content = [
                    t_vars_for(
                        l,
                        "market.msgBought",
                        &[
                            ("id", &id.to_string()),
                            ("host", &inst.hostname),
                            ("price", &price_s),
                        ],
                    ),
                    t_for(l, "market.msgBoughtReinstall"),
                    t_for(l, "transfer.msgAutoRenew"),
                ]
                .join("\n");
                (title, content)
            })
            .await;

            Ok(inst.id)
        })
        .await
}

pub async fn listing_history(
    state: &AppState,
    id: i32,
    viewer_id: Option<i32>,
    kind: &str,
) -> Result<Value, AppError> {
    let site = state.settings.site().await;
    let h = load_hydrated_by_id(state, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    let min_left = market_min_left_ms(site.market_min_days);
    let left_ms = h.inst.expires_at.timestamp_millis() - Utc::now().timestamp_millis();
    let is_party = viewer_id.is_some_and(|v| v == h.row.seller_id || h.row.buyer_id == Some(v));
    let is_visible = h.row.status == "ACTIVE"
        && h.row.published
        && matches!(h.inst.status.as_str(), "RUNNING" | "STOPPED")
        && left_ms > min_left
        && (h.row.target_user_id.is_none()
            || viewer_id.is_some_and(|v| h.row.target_user_id == Some(v) || h.row.seller_id == v));
    if !is_visible && !is_party {
        return Err(AppError::not_found(t("market.notFound")));
    }
    let to = Utc::now();
    let from = to - Duration::days(30);
    let sold = if let Some(plan_id) = h.row.plan_id {
        let extra = match kind {
            "PUBLIC" => r#" AND "targetUserId" IS NULL"#,
            "TARGETED" => r#" AND "targetUserId" IS NOT NULL"#,
            _ => "",
        };
        state
            .db
            .query_all(
                &format!(
                    r#"SELECT "price", "soldAt", "targetUserId" FROM "MarketListing"
                       WHERE "planId" = $1 AND "status" = 'SOLD' AND "soldAt" >= $2 {extra}
                       ORDER BY "soldAt" ASC LIMIT 300"#
                ),
                db_params![plan_id, from],
            )
            .await?
    } else {
        Vec::new()
    };
    let prices: Vec<Decimal> = sold.iter().map(|r| r.decimal("price")).collect();
    let sum: Decimal = prices.iter().copied().sum();
    let avg = if !prices.is_empty() {
        Some(money_str(sum / Decimal::from(prices.len())))
    } else {
        None
    };
    let min = prices.iter().copied().min().map(money_str);
    let max = prices.iter().copied().max().map(money_str);
    let renew = calc_renewal_price(h.inst.price, h.inst.night_renew_price, h.coupon.as_ref());
    let points: Vec<Value> = sold
        .into_iter()
        .filter_map(|r| {
            let sold_at = r.opt_datetime("soldAt")?;
            Some(json!({
                "t": iso(sold_at),
                "price": money_str(r.decimal("price")),
                "targeted": r.opt_i32("targetUserId").is_some(),
            }))
        })
        .collect();
    Ok(json!({
        "plan": h.plan.as_ref().map(|p| p.name.as_str()),
        "renewPrice": money_str(renew),
        "currentPrice": money_str(h.row.price),
        "average": avg,
        "min": min,
        "max": max,
        "count": prices.len(),
        "from": iso(from),
        "to": iso(to),
        "points": points,
    }))
}

pub async fn admin_listings(
    state: &AppState,
    page: i64,
    page_size: i64,
    status: Option<&str>,
    q: Option<&str>,
) -> Result<Value, AppError> {
    let site = state.settings.site().await;
    let mut params: Vec<Param> = Vec::new();
    let mut conds: Vec<String> = Vec::new();
    if let Some(st) = status.filter(|s| !s.is_empty()) {
        params.push(Param::from(st.to_string()));
        conds.push(format!(r#"m."status" = ${}"#, params.len()));
    }
    if let Some(query) = q.map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", query.to_ascii_lowercase())));
        let p = params.len();
        conds.push(format!(
            r#"(LOWER(u."username") LIKE ${p} OR LOWER(i."hostname") LIKE ${p} OR LOWER(pl."name") LIKE ${p})"#
        ));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let from_sql = r#"FROM "MarketListing" m
        INNER JOIN "User" u ON u."id" = m."sellerId"
        INNER JOIN "Instance" i ON i."id" = m."instanceId"
        LEFT JOIN "Plan" pl ON pl."id" = i."planId""#;
    let total = state
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {from_sql} {where_sql}"#), &params)
        .await?
        .i64("cnt");
    let offset = (page - 1).max(0) * page_size;
    params.push(Param::from(page_size));
    let lp = params.len();
    params.push(Param::from(offset));
    let op = params.len();
    let rows: Vec<MarketListingRow> = state
        .db
        .query_all(
            &format!(r#"SELECT m.* {from_sql} {where_sql} ORDER BY m."id" DESC LIMIT ${lp} OFFSET ${op}"#),
            &params,
        )
        .await?
        .iter()
        .map(MarketListingRow::from_row)
        .collect();
    let hydrated = hydrate_listings(state, rows).await?;
    let items: Vec<Value> = hydrated
        .iter()
        .map(|h| to_admin_json(h, site.market_fee_rate))
        .collect();
    Ok(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    }))
}

pub async fn admin_update_listing(
    state: &AppState,
    id: i32,
    price_in: Option<Decimal>,
    target_in: Option<&str>,
    note: Option<&str>,
) -> Result<Value, AppError> {
    let site = state.settings.site().await;
    let h = load_hydrated_by_id(state, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    if h.row.status != "ACTIVE" {
        return Err(AppError::conflict(t("market.unavailable")));
    }
    let mut new_price = h.row.price;
    let mut new_target = h.row.target_user_id;
    let mut price_changed: Option<(String, String)> = None;
    let mut target_changed: Option<Option<String>> = None;

    if let Some(p) = price_in {
        let parsed = parse_price(p)?;
        if parsed != h.row.price {
            price_changed = Some((
                format!("{}{}", site.currency, money_str(h.row.price)),
                format!("{}{}", site.currency, money_str(parsed)),
            ));
            new_price = parsed;
        }
    }
    if let Some(t_acc) = target_in {
        let target = if t_acc.trim().is_empty() {
            None
        } else {
            Some(find_target(state, t_acc, h.row.seller_id).await?)
        };
        let next_tid = target.as_ref().map(|u| u.id);
        if next_tid != h.row.target_user_id {
            new_target = next_tid;
            target_changed = Some(target.map(|u| u.username));
        }
    }
    if price_changed.is_some() || target_changed.is_some() {
        state
            .db
            .execute(
                r#"UPDATE "MarketListing" SET "price" = $1, "targetUserId" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                db_params![new_price, new_target, Utc::now(), id],
            )
            .await?;
        if let Some(seller) = find_user_by_id(&state.db, h.row.seller_id).await? {
            let note_trim = note.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
            let _ = notify(state, seller.id, seller.locale.as_deref(), |l| {
                let title = t_vars_for(l, "market.msgEditedTitle", &[("host", &h.inst.hostname)]);
                let mut lines = vec![t_vars_for(
                    l,
                    "market.msgEdited",
                    &[("id", &id.to_string()), ("host", &h.inst.hostname)],
                )];
                if let Some((ref from_p, ref to_p)) = price_changed {
                    lines.push(t_vars_for(
                        l,
                        "market.msgEditedPrice",
                        &[("from", from_p), ("to", to_p)],
                    ));
                }
                if let Some(ref tc) = target_changed {
                    match tc {
                        Some(name) => lines.push(t_vars_for(
                            l,
                            "market.msgEditedTarget",
                            &[("name", name)],
                        )),
                        None => lines.push(t_for(l, "market.msgEditedPublic")),
                    }
                }
                if let Some(ref n) = note_trim {
                    lines.push(t_vars_for(l, "market.msgRemovedReason", &[("reason", n)]));
                }
                (title, lines.join("\n"))
            })
            .await;
        }
    }
    let fresh = load_hydrated_by_id(state, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    Ok(to_admin_json(&fresh, site.market_fee_rate))
}

pub async fn remove_listing(state: &AppState, id: i32, reason: &str) -> Result<(), AppError> {
    let h = load_hydrated_by_id(state, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("market.notFound")))?;
    if h.row.status != "ACTIVE" {
        return Err(AppError::conflict(t("market.unavailable")));
    }
    let end_reason = if reason.is_empty() {
        None
    } else {
        Some(reason.to_string())
    };
    state
        .db
        .execute(
            r#"UPDATE "MarketListing" SET "status" = 'REMOVED', "endReason" = $1, "updatedAt" = $2
               WHERE "id" = $3 AND "status" = 'ACTIVE'"#,
            db_params![end_reason, Utc::now(), id],
        )
        .await?;
    if let Some(seller) = find_user_by_id(&state.db, h.row.seller_id).await? {
        let _ = notify(state, seller.id, seller.locale.as_deref(), |l| {
            let title = t_vars_for(l, "market.msgRemovedTitle", &[("host", &h.inst.hostname)]);
            let mut lines = vec![t_vars_for(
                l,
                "market.msgRemoved",
                &[("id", &id.to_string()), ("host", &h.inst.hostname)],
            )];
            if !reason.is_empty() {
                lines.push(t_vars_for(
                    l,
                    "market.msgRemovedReason",
                    &[("reason", reason)],
                ));
            }
            (title, lines.join("\n"))
        })
        .await;
    }
    Ok(())
}
