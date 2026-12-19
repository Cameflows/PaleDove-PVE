use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::db::{Db, DbTx, Param};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{billing_cycle_label, current_locale, t, t_vars};
use crate::services::billing::{order_no, purchase, renew, PurchaseInput};
use crate::services::coupons::{quote_coupon_db, CouponTarget};
use crate::services::lifecycle::purchase_traffic_reset;
use crate::services::models::{
    find_image_by_id, find_instance_by_id, find_plan_by_id, find_product_by_id, find_user_by_id,
    CouponRow, InvoiceRow, NodeRow, PlanRow, ProductRow, UserRow,
};
use crate::services::night_market::{lock_night_market_tx, require_night_offer_tx};
use crate::services::serializers::{recurring_discount, to_invoice};
use crate::shared::{
    has_ipv6_mode, is_nat_type, is_public_ipv4_mode, is_vm_type, money_str, product_node_option,
    scale_traffic, BILLING_CYCLES,
};
use crate::state::AppState;

fn default_expires_at() -> DateTime<Utc> {
    Utc::now() + Duration::hours(24)
}

pub async fn expire_overdue_invoices_db(
    db: &Db,
    user_id: Option<i32>,
    invoice_id: Option<i32>,
    instance_id: Option<i32>,
    inv_type: Option<&str>,
) -> Result<u64, AppError> {
    let now = Utc::now();
    let mut conds = vec![
        r#""status" = 'PENDING'"#.to_string(),
        r#""expiresAt" IS NOT NULL"#.to_string(),
        r#""expiresAt" <= $1"#.to_string(),
    ];
    let mut params: Vec<Param> = vec![Param::from(now), Param::from(now)];
    let mut push = |p: Param| -> String {
        params.push(p);
        format!("${}", params.len())
    };
    if let Some(uid) = user_id {
        let p = push(Param::from(uid));
        conds.push(format!(r#""userId" = {p}"#));
    }
    if let Some(iid) = invoice_id {
        let p = push(Param::from(iid));
        conds.push(format!(r#""id" = {p}"#));
    }
    if let Some(inst) = instance_id {
        let p = push(Param::from(inst));
        conds.push(format!(r#""instanceId" = {p}"#));
    }
    if let Some(ty) = inv_type {
        let p = push(Param::from(ty.to_string()));
        conds.push(format!(r#""type" = {p}"#));
    }
    let sql = format!(
        r#"UPDATE "Invoice" SET "status" = 'EXPIRED', "updatedAt" = $2 WHERE {}"#,
        conds.join(" AND ")
    );
    Ok(db.execute(&sql, &params).await?)
}

pub async fn cancel_instance_pending_invoices_tx(tx: &mut DbTx<'_>, instance_id: i32) -> Result<(), AppError> {
    tx.execute(
        r#"UPDATE "Invoice" SET "status" = 'CANCELED', "updatedAt" = $1
           WHERE "instanceId" = $2 AND "status" = 'PENDING' AND "type" IN ('RENEW', 'TRAFFIC_RESET')"#,
        db_params![Utc::now(), instance_id],
    )
    .await?;
    Ok(())
}

fn purchase_config_json(
    plan: &PlanRow,
    product: &ProductRow,
    prod_nodes: &[NodeRow],
    hostname: &str,
    region: &str,
    cycle: &str,
    node_id: Option<i32>,
    image_name: Option<&str>,
    snapshot: bool,
) -> Value {
    let nodes: Vec<&NodeRow> = prod_nodes
        .iter()
        .filter(|n| {
            n.enabled
                && n.region == region
                && is_public_ipv4_mode(&n.network_mode) == !is_nat_type(&plan.r#type)
                && if plan.ipv6_count > 0 {
                    has_ipv6_mode(&n.network_mode)
                } else {
                    n.network_mode != "IPV6_ONLY"
                }
        })
        .collect();
    let chosen = match node_id {
        Some(nid) => nodes.iter().copied().find(|n| n.id == nid),
        None if nodes.len() == 1 => Some(nodes[0]),
        _ => None,
    };
    let mult_nodes: Vec<&NodeRow> = match chosen {
        Some(n) => vec![n],
        None => nodes,
    };
    let multipliers: Vec<f64> = mult_nodes
        .iter()
        .map(|n| product_node_option(product.node_options.as_ref(), n.id).traffic_multiplier)
        .collect();
    let min_mult = multipliers
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min);
    let min_mult = if min_mult.is_finite() { min_mult } else { 1.0 };
    let distinct_mult: HashSet<u64> = multipliers.iter().map(|m| m.to_bits()).collect();
    json!({
        "product": product.name,
        "plan": plan.name,
        "hostname": hostname,
        "region": region,
        "node": chosen.map(|n| n.name.as_str()),
        "image": image_name,
        "cycle": cycle,
        "type": plan.r#type,
        "cpu": plan.cpu,
        "cpuAllowance": plan.cpu_allowance,
        "memory": plan.memory,
        "swap": if is_vm_type(&plan.r#type) { 0 } else { plan.swap },
        "disk": plan.disk,
        "diskRead": plan.disk_read,
        "diskWrite": plan.disk_write,
        "diskReadIops": plan.disk_read_iops,
        "diskWriteIops": plan.disk_write_iops,
        "resourceProtection": plan.resource_protection,
        "bandwidthIn": plan.bandwidth_in,
        "bandwidthOut": plan.bandwidth_out,
        "traffic": scale_traffic(plan.traffic, min_mult),
        "trafficMode": plan.traffic_mode,
        "portLimit": if is_nat_type(&plan.r#type) { plan.port_limit } else { 0 },
        "siteLimit": if is_nat_type(&plan.r#type) { plan.site_limit } else { 0 },
        "snapshotLimit": plan.snapshot_limit,
        "ipv6Count": plan.ipv6_count,
        "snapshot": snapshot,
        "trafficIsEstimate": plan.traffic > 0 && distinct_mult.len() > 1,
    })
}

pub struct InvoiceWithMeta {
    pub inv: InvoiceRow,
    pub inst_hostname: Option<String>,
    pub inst_type: Option<String>,
    pub inst_cycle: Option<String>,
    pub plan_name: Option<String>,
    pub product_name: Option<String>,
}

pub fn invoice_to_json(m: &InvoiceWithMeta) -> Value {
    let instance = m
        .inst_hostname
        .as_deref()
        .zip(m.inst_type.as_deref())
        .map(|(h, t)| (h, t, m.inst_cycle.as_deref()));
    let plan = m.plan_name.as_deref().map(|p| (p, m.product_name.as_deref().unwrap_or("")));
    to_invoice(&m.inv, instance, plan, None)
}

pub async fn load_invoice_meta(state: &AppState, id: i32, user_id: Option<i32>) -> Result<InvoiceWithMeta, AppError> {
    let row = if let Some(uid) = user_id {
        state
            .db
            .query_opt(
                r#"SELECT inv.*, i."hostname" AS "instHostname", i."type" AS "instType", i."billingCycle" AS "instCycle",
                          pl."name" AS "planName", pr."name" AS "productName"
                   FROM "Invoice" inv
                   LEFT JOIN "Instance" i ON i."id" = inv."instanceId"
                   LEFT JOIN "Plan" pl ON pl."id" = inv."planId"
                   LEFT JOIN "Product" pr ON pr."id" = pl."productId"
                   WHERE inv."id" = $1 AND inv."userId" = $2"#,
                db_params![id, uid],
            )
            .await?
    } else {
        state
            .db
            .query_opt(
                r#"SELECT inv.*, i."hostname" AS "instHostname", i."type" AS "instType", i."billingCycle" AS "instCycle",
                          pl."name" AS "planName", pr."name" AS "productName"
                   FROM "Invoice" inv
                   LEFT JOIN "Instance" i ON i."id" = inv."instanceId"
                   LEFT JOIN "Plan" pl ON pl."id" = inv."planId"
                   LEFT JOIN "Product" pr ON pr."id" = pl."productId"
                   WHERE inv."id" = $1"#,
                db_params![id],
            )
            .await?
    }
    .ok_or_else(|| AppError::not_found(t("invoice.notFound")))?;

    Ok(InvoiceWithMeta {
        inv: InvoiceRow::from_row(&row),
        inst_hostname: row.opt_str("instHostname"),
        inst_type: row.opt_str("instType"),
        inst_cycle: row.opt_str("instCycle"),
        plan_name: row.opt_str("planName"),
        product_name: row.opt_str("productName"),
    })
}

pub async fn invoice_detail_json(state: &AppState, m: &InvoiceWithMeta) -> Result<Value, AppError> {
    let mut dto = invoice_to_json(m);
    if m.inv.r#type != "PURCHASE" || !dto["purchaseConfig"].is_null() || m.inv.plan_id.is_none() {
        return Ok(dto);
    }
    let payload = &m.inv.payload;
    let cycle = payload.get("cycle").and_then(|v| v.as_str()).unwrap_or("");
    let hostname = payload.get("hostname").and_then(|v| v.as_str()).unwrap_or("");
    let region = payload.get("region").and_then(|v| v.as_str()).unwrap_or("");
    if !BILLING_CYCLES.contains(&cycle) || hostname.is_empty() || region.is_empty() {
        return Ok(dto);
    }
    if let Some(plan) = find_plan_by_id(&state.db, m.inv.plan_id.unwrap()).await? {
        if let Some(prod) = find_product_by_id(&state.db, plan.product_id).await? {
            let prod_nodes: Vec<NodeRow> = state
                .db
                .query_all(
                    r#"SELECT n.* FROM "Node" n INNER JOIN "_NodeToProduct" np ON np."A" = n."id" WHERE np."B" = $1"#,
                    db_params![prod.id],
                )
                .await?
                .iter()
                .map(NodeRow::from_row)
                .collect();
            let img_name = match payload.get("imageId").and_then(|v| v.as_i64()) {
                Some(iid) => find_image_by_id(&state.db, iid as i32)
                    .await?
                    .map(|i| i.name),
                None => None,
            };
            let node_id = payload.get("nodeId").and_then(|v| v.as_i64()).map(|x| x as i32);
            dto["purchaseConfig"] = purchase_config_json(
                &plan,
                &prod,
                &prod_nodes,
                hostname,
                region,
                cycle,
                node_id,
                img_name.as_deref(),
                false,
            );
        }
    }
    Ok(dto)
}

pub async fn create_purchase_invoice(
    state: &AppState,
    user: &UserRow,
    input: PurchaseInput,
) -> Result<InvoiceWithMeta, AppError> {
    let plan = find_plan_by_id(&state.db, input.plan_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.unavailable")))?;
    let prod = find_product_by_id(&state.db, plan.product_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.unavailable")))?;
    if !plan.enabled || !prod.enabled {
        return Err(AppError::not_found(t("plan.unavailable")));
    }
    let price = plan.price_for_cycle(&input.cycle).ok_or_else(|| {
        AppError::bad_request(t_vars(
            "plan.cycleUnsupported",
            &[("cycle", billing_cycle_label(current_locale(), &input.cycle))],
        ))
    })?;
    if input.night_market_offer_id.is_some() && input.coupon_code.is_some() {
        return Err(AppError::bad_request(t("night.noStacking")));
    }
    let coupon = if let Some(ref code) = input.coupon_code {
        Some(
            quote_coupon_db(
                state,
                &state.db,
                code,
                &CouponTarget {
                    user_id: user.id,
                    kind: "NEW",
                    product_id: Some(plan.product_id),
                    plan_id: Some(plan.id),
                    cycle: &input.cycle,
                    amount: price,
                    periods: 1,
                },
            )
            .await?,
        )
    } else {
        None
    };
    let prod_nodes: Vec<NodeRow> = state
        .db
        .query_all(
            r#"SELECT n.* FROM "Node" n INNER JOIN "_NodeToProduct" np ON np."A" = n."id" WHERE np."B" = $1"#,
            db_params![prod.id],
        )
        .await?
        .iter()
        .map(NodeRow::from_row)
        .collect();
    let img_name = find_image_by_id(&state.db, input.image_id)
        .await?
        .map(|i| i.name);
    let pw_enc = match input.password.as_deref().filter(|s| !s.is_empty()) {
        Some(p) => Some(state.crypto.encrypt(p).map_err(AppError::internal)?),
        None => None,
    };
    let pcfg = purchase_config_json(
        &plan,
        &prod,
        &prod_nodes,
        &input.hostname,
        &input.region,
        &input.cycle,
        input.node_id,
        img_name.as_deref(),
        true,
    );
    let mut payload = json!({
        "planId": input.plan_id,
        "region": input.region,
        "imageId": input.image_id,
        "cycle": input.cycle,
        "hostname": input.hostname,
        "sshKeys": input.ssh_keys,
        "couponCode": input.coupon_code,
        "discountSource": if coupon.is_some() { Some("COUPON") } else { None::<&str> },
        "nightMarketOfferId": input.night_market_offer_id,
        "nodeId": input.node_id,
        "passwordEnc": pw_enc,
        "purchaseConfig": pcfg,
    });
    let desc = t_vars("order.newDesc", &[("plan", &plan.name), ("hostname", &input.hostname)]);

    if let Some(offer_id) = input.night_market_offer_id {
        let inv_id = state
            .kv
            .with_app_lock("night-market", 30_000, || async {
                let mut tx = state.db.begin().await?;
                lock_night_market_tx(&mut tx).await?;
                let v = require_night_offer_tx(
                    &mut tx,
                    user.id,
                    offer_id,
                    false,
                    Some(input.plan_id),
                    Some(&input.cycle),
                    None,
                )
                .await?;
                let now = Utc::now();
                if let Some((eid, ref st, exp)) = v.invoice {
                    if st == "PROCESSING" || (st == "PENDING" && exp.is_none_or(|e| e > now)) {
                        tx.commit().await?;
                        return Ok(eid);
                    }
                    if st == "PENDING" {
                        tx.execute(
                            r#"UPDATE "Invoice" SET "status" = 'EXPIRED', "updatedAt" = $1 WHERE "id" = $2"#,
                            db_params![now, eid],
                        )
                        .await?;
                    }
                }
                payload["discountSource"] = json!("NIGHT_MARKET");
                payload["nightMarket"] = json!({
                    "name": v.prize.name,
                    "quality": v.prize.quality,
                    "discountPercent": v.offer.discount_percent,
                    "discountMode": v.prize.discount_mode,
                    "periodId": v.period_id,
                });
                let exp = default_expires_at().min(v.closes_at);
                let discount = v.offer.original_price - v.offer.amount;
                let row = tx
                    .query_one(
                        r#"INSERT INTO "Invoice" ("no", "userId", "type", "status", "amount", "discount", "discountSource", "description", "payload", "planId", "expiresAt", "createdAt", "updatedAt")
                           VALUES ($1, $2, 'PURCHASE', 'PENDING', $3, $4, 'NIGHT_MARKET', $5, $6, $7, $8, $9, $10)
                           RETURNING "id""#,
                        db_params![
                            format!("INV{}", order_no()),
                            user.id,
                            v.offer.amount,
                            discount,
                            desc.clone(),
                            payload.clone(),
                            plan.id,
                            exp,
                            now,
                            now
                        ],
                    )
                    .await?;
                let new_id = row.i32("id");
                tx.execute(
                    r#"UPDATE "NightMarketOffer" SET "invoiceId" = $1 WHERE "id" = $2"#,
                    db_params![new_id, v.offer.id],
                )
                .await?;
                tx.commit().await?;
                Ok(new_id)
            })
            .await?;
        return load_invoice_meta(state, inv_id, Some(user.id)).await;
    }

    let discount = coupon.as_ref().map(|(_, d)| *d).unwrap_or(Decimal::ZERO);
    let amount = price - discount;
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "Invoice" ("no", "userId", "type", "status", "amount", "discount", "discountSource", "description", "payload", "planId", "expiresAt", "createdAt", "updatedAt")
               VALUES ($1, $2, 'PURCHASE', 'PENDING', $3, $4, $5, $6, $7, $8, $9, $10, $11)
               RETURNING "id""#,
            db_params![
                format!("INV{}", order_no()),
                user.id,
                amount,
                discount,
                if coupon.is_some() { Some("COUPON") } else { None::<&str> },
                desc,
                payload,
                plan.id,
                default_expires_at(),
                now,
                now
            ],
        )
        .await?;
    load_invoice_meta(state, row.i32("id"), Some(user.id)).await
}

pub async fn create_renew_invoice(
    state: &AppState,
    user_id: i32,
    instance_id: i32,
    periods: i32,
    coupon_code: Option<&str>,
) -> Result<InvoiceWithMeta, AppError> {
    if !(1..=36).contains(&periods) {
        return Err(AppError::bad_request(t("renew.invalidPeriods")));
    }
    let norm_code = coupon_code.map(str::trim).filter(|s| !s.is_empty());
    let inst = find_instance_by_id(&state.db, instance_id)
        .await?
        .filter(|i| i.user_id == user_id && !matches!(i.status.as_str(), "DELETED" | "DELETING"))
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    if inst.night_renew_price.is_some() && norm_code.is_some() {
        return Err(AppError::bad_request(t("night.noStacking")));
    }
    if inst.status == "CREATING" && inst.provisioned_at.is_none() {
        return Err(AppError::bad_request(t("renew.notProvisioned")));
    }

    expire_overdue_invoices_db(&state.db, Some(user_id), None, Some(instance_id), Some("RENEW")).await?;

    let original = inst.price * Decimal::from(periods);
    let product_id = match inst.plan_id {
        Some(pid) => find_plan_by_id(&state.db, pid).await?.map(|p| p.product_id),
        None => None,
    };
    let coupon = if let Some(code) = norm_code {
        Some(
            quote_coupon_db(
                state,
                &state.db,
                code,
                &CouponTarget {
                    user_id,
                    kind: "RENEW",
                    product_id,
                    plan_id: inst.plan_id,
                    cycle: &inst.billing_cycle,
                    amount: original,
                    periods,
                },
            )
            .await?,
        )
    } else {
        None
    };
    let bound = if coupon.is_none() {
        if let Some(cid) = inst.coupon_id {
            state
                .db
                .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![cid])
                .await?
                .as_ref()
                .map(CouponRow::from_row)
        } else {
            None
        }
    } else {
        None
    };
    let discount = if let Some(nrp) = inst.night_renew_price {
        original - nrp * Decimal::from(periods)
    } else if let Some((_, d)) = &coupon {
        *d
    } else if let Some(ref b) = bound {
        recurring_discount(&b.r#type, b.value, b.max_discount, inst.price, periods)
    } else {
        Decimal::ZERO
    };
    let amount = original - discount;
    let applied = if inst.night_renew_price.is_some() {
        None
    } else {
        coupon.as_ref().map(|(c, _)| c).or(bound.as_ref())
    };

    if let Some(ex_row) = state
        .db
        .query_opt(
            r#"SELECT * FROM "Invoice"
               WHERE "userId" = $1 AND "instanceId" = $2 AND "type" = 'RENEW' AND "status" IN ('PENDING', 'PROCESSING')
               ORDER BY "id" DESC LIMIT 1"#,
            db_params![user_id, instance_id],
        )
        .await?
    {
        let ex = InvoiceRow::from_row(&ex_row);
        if ex.status == "PROCESSING" {
            return load_invoice_meta(state, ex.id, Some(user_id)).await;
        }
        let ex_periods = ex.payload.get("periods").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let ex_code = ex.payload.get("couponCode").and_then(|v| v.as_str());
        if ex_periods == periods && ex_code == norm_code && ex.amount == amount && ex.discount == discount {
            return load_invoice_meta(state, ex.id, Some(user_id)).await;
        }
        state
            .db
            .execute(
                r#"UPDATE "Invoice" SET "status" = 'CANCELED', "updatedAt" = $1 WHERE "id" = $2 AND "status" = 'PENDING'"#,
                db_params![Utc::now(), ex.id],
            )
            .await?;
    }

    let discount_source = if inst.night_renew_price.is_some() {
        Some("NIGHT_MARKET")
    } else if applied.is_some() {
        Some("COUPON")
    } else {
        None
    };
    let payload = json!({
        "instanceId": instance_id,
        "periods": periods,
        "cycle": inst.billing_cycle,
        "couponCode": norm_code,
        "appliedCouponCode": applied.map(|c| c.code.as_str()),
        "discountSource": discount_source,
    });
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "Invoice" ("no", "userId", "type", "status", "amount", "discount", "discountSource", "description", "payload", "instanceId", "planId", "expiresAt", "createdAt", "updatedAt")
               VALUES ($1, $2, 'RENEW', 'PENDING', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
               RETURNING "id""#,
            db_params![
                format!("INV{}", order_no()),
                user_id,
                amount,
                discount,
                discount_source,
                t_vars(
                    "order.renewDesc",
                    &[("hostname", &inst.hostname), ("periods", &periods.to_string())]
                ),
                payload,
                instance_id,
                inst.plan_id,
                default_expires_at(),
                now,
                now
            ],
        )
        .await?;
    load_invoice_meta(state, row.i32("id"), Some(user_id)).await
}

pub async fn create_traffic_reset_invoice(
    state: &AppState,
    user_id: i32,
    instance_id: i32,
) -> Result<InvoiceWithMeta, AppError> {
    let inst = find_instance_by_id(&state.db, instance_id)
        .await?
        .filter(|i| i.user_id == user_id)
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let price = inst
        .traffic_reset_price
        .ok_or_else(|| AppError::bad_request(t("traffic.resetUnavailable")))?;
    if inst.traffic <= 0 {
        return Err(AppError::bad_request(t("traffic.unlimited")));
    }
    if matches!(inst.status.as_str(), "DELETED" | "DELETING" | "CREATING")
        || (inst.status == "SUSPENDED" && inst.suspend_reason.as_deref() != Some("TRAFFIC"))
    {
        return Err(AppError::bad_request(t("traffic.resetBadStatus")));
    }

    expire_overdue_invoices_db(&state.db, Some(user_id), None, Some(instance_id), Some("TRAFFIC_RESET")).await?;
    if let Some(ex_row) = state
        .db
        .query_opt(
            r#"SELECT * FROM "Invoice"
               WHERE "userId" = $1 AND "instanceId" = $2 AND "type" = 'TRAFFIC_RESET' AND "status" IN ('PENDING', 'PROCESSING')
               ORDER BY "id" DESC LIMIT 1"#,
            db_params![user_id, instance_id],
        )
        .await?
    {
        let ex = InvoiceRow::from_row(&ex_row);
        if ex.status == "PROCESSING" || ex.amount == price {
            return load_invoice_meta(state, ex.id, Some(user_id)).await;
        }
        state
            .db
            .execute(
                r#"UPDATE "Invoice" SET "status" = 'CANCELED', "updatedAt" = $1 WHERE "id" = $2 AND "status" = 'PENDING'"#,
                db_params![Utc::now(), ex.id],
            )
            .await?;
    }

    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "Invoice" ("no", "userId", "type", "status", "amount", "discount", "description", "payload", "instanceId", "planId", "expiresAt", "createdAt", "updatedAt")
               VALUES ($1, $2, 'TRAFFIC_RESET', 'PENDING', $3, $4, $5, $6, $7, $8, $9, $10, $11)
               RETURNING "id""#,
            db_params![
                format!("INV{}", order_no()),
                user_id,
                price,
                Decimal::ZERO,
                t_vars("log.trafficReset", &[("hostname", &inst.hostname)]),
                json!({ "instanceId": instance_id }),
                instance_id,
                inst.plan_id,
                default_expires_at(),
                now,
                now
            ],
        )
        .await?;
    load_invoice_meta(state, row.i32("id"), Some(user_id)).await
}

pub async fn cancel_invoice(state: &AppState, id: i32, user_id: Option<i32>) -> Result<InvoiceWithMeta, AppError> {
    expire_overdue_invoices_db(&state.db, user_id, Some(id), None, None).await?;
    let meta = load_invoice_meta(state, id, user_id).await?;
    let updated = state
        .db
        .execute(
            r#"UPDATE "Invoice" SET "status" = 'CANCELED', "updatedAt" = $1 WHERE "id" = $2 AND "status" = 'PENDING'"#,
            db_params![Utc::now(), meta.inv.id],
        )
        .await?;
    if updated == 0 {
        return Err(AppError::conflict(t("invoice.notPending")));
    }
    load_invoice_meta(state, id, user_id).await
}

pub async fn pay_invoice(
    state: &AppState,
    id: i32,
    user_id: i32,
    auto: bool,
) -> Result<InvoiceWithMeta, AppError> {
    let lock_key = format!("invoice-pay:{id}");
    state
        .kv
        .with_app_lock(&lock_key, 30_000, || async {
            let current = load_invoice_meta(state, id, Some(user_id)).await?;
            if current.inv.status == "PAID" {
                return Ok(current);
            }
            if current.inv.status != "PENDING" {
                return Err(AppError::conflict(t("invoice.notPending")));
            }
            let now = Utc::now();
            if current.inv.expires_at.is_some_and(|e| e <= now) {
                state
                    .db
                    .execute(
                        r#"UPDATE "Invoice" SET "status" = 'EXPIRED', "updatedAt" = $1 WHERE "id" = $2"#,
                        db_params![now, id],
                    )
                    .await?;
                return Err(AppError::conflict(t("invoice.expired")));
            }
            let claimed = state
                .db
                .execute(
                    r#"UPDATE "Invoice" SET "status" = 'PROCESSING', "updatedAt" = $1
                       WHERE "id" = $2 AND "userId" = $3 AND "status" = 'PENDING'"#,
                    db_params![now, id, user_id],
                )
                .await?;
            if claimed == 0 {
                return Err(AppError::conflict(t("invoice.processing")));
            }

            let settle_res: Result<(Option<i32>, Option<(i32, String)>, Option<(Decimal, Decimal)>), AppError> = async {
                let user = find_user_by_id(&state.db, user_id)
                    .await?
                    .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
                let p = &current.inv.payload;
                match current.inv.r#type.as_str() {
                    "PURCHASE" => {
                        let pw = p
                            .get("passwordEnc")
                            .and_then(|v| v.as_str())
                            .and_then(|enc| state.crypto.decrypt(enc).ok());
                        let ssh_keys: Vec<String> = p
                            .get("sshKeys")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(ToString::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let offer_id = p
                            .get("nightMarketOfferId")
                            .and_then(|v| v.as_i64())
                            .map(|x| x as i32);
                        if let Some(oid) = offer_id {
                            if let Some(done_row) = state
                                .db
                                .query_opt(
                                    r#"SELECT o."id" AS "oid", o."no" AS "ono", o."instanceId" AS "instId", o."amount" AS "oAmt", o."discount" AS "oDisc"
                                       FROM "NightMarketOffer" nmo
                                       INNER JOIN "NightMarketPool" pool ON pool."id" = nmo."poolId"
                                       INNER JOIN "Order" o ON o."id" = nmo."orderId"
                                       WHERE nmo."id" = $1 AND nmo."invoiceId" = $2 AND nmo."purchasedAt" IS NOT NULL AND pool."userId" = $3"#,
                                    db_params![oid, current.inv.id, user_id],
                                )
                                .await?
                            {
                                return Ok((
                                    done_row.opt_i32("instId"),
                                    Some((done_row.i32("oid"), done_row.str("ono"))),
                                    Some((done_row.decimal("oAmt"), done_row.decimal("oDisc"))),
                                ));
                            }
                        }
                        let input = PurchaseInput {
                            plan_id: p["planId"].as_i64().unwrap_or(0) as i32,
                            region: p["region"].as_str().unwrap_or("").to_string(),
                            image_id: p["imageId"].as_i64().unwrap_or(0) as i32,
                            cycle: p["cycle"].as_str().unwrap_or("MONTHLY").to_string(),
                            hostname: p["hostname"].as_str().unwrap_or("").to_string(),
                            password: pw,
                            ssh_keys,
                            coupon_code: p.get("couponCode").and_then(|v| v.as_str()).map(ToString::to_string),
                            night_market_offer_id: offer_id,
                            node_id: p.get("nodeId").and_then(|v| v.as_i64()).map(|x| x as i32),
                        };
                        let (inst, ord) = purchase(state, &user, input, Some(current.inv.id)).await?;
                        Ok((
                            Some(inst.id),
                            Some((ord.id, ord.no)),
                            Some((ord.amount, ord.discount.max(Decimal::ZERO))),
                        ))
                    }
                    "RENEW" => {
                        let inst_id = p["instanceId"].as_i64().unwrap_or(0) as i32;
                        let inst = find_instance_by_id(&state.db, inst_id)
                            .await?
                            .filter(|i| i.user_id == user_id)
                            .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
                        let periods = p["periods"].as_i64().unwrap_or(1) as i32;
                        let code = p.get("couponCode").and_then(|v| v.as_str());
                        let (_, ord) = renew(state, inst.id, periods, Some(user_id), auto, code).await?;
                        Ok((
                            None,
                            Some((ord.id, ord.no)),
                            Some((ord.amount, ord.discount.max(Decimal::ZERO))),
                        ))
                    }
                    _ => {
                        let inst_id = p["instanceId"].as_i64().unwrap_or(0) as i32;
                        let inst = find_instance_by_id(&state.db, inst_id)
                            .await?
                            .filter(|i| i.user_id == user_id)
                            .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
                        let price = purchase_traffic_reset(state, &inst).await?;
                        Ok((None, None, Some((price, Decimal::ZERO))))
                    }
                }
            }
            .await;

            match settle_res {
                Ok((created_inst_id, settled_order, settled_money)) => {
                    let mut next_payload = current.inv.payload.clone();
                    if let Some((oid, ono)) = settled_order {
                        if let Some(obj) = next_payload.as_object_mut() {
                            obj.insert("orderId".to_string(), json!(oid));
                            obj.insert("orderNo".to_string(), json!(ono));
                        }
                    }
                    let next_inst_id = created_inst_id.or(current.inv.instance_id);
                    let (next_amount, next_discount) =
                        settled_money.unwrap_or((current.inv.amount, current.inv.discount.max(Decimal::ZERO)));
                    let paid_now = Utc::now();
                    state
                        .db
                        .execute(
                            r#"UPDATE "Invoice" SET "status" = 'PAID', "paidAt" = $1, "instanceId" = $2, "amount" = $3, "discount" = $4, "payload" = $5, "updatedAt" = $6 WHERE "id" = $7"#,
                            db_params![
                                paid_now,
                                next_inst_id,
                                next_amount,
                                next_discount.max(Decimal::ZERO),
                                next_payload,
                                paid_now,
                                id
                            ],
                        )
                        .await?;
                    load_invoice_meta(state, id, Some(user_id)).await
                }
                Err(e) => {
                    let _ = state
                        .db
                        .execute(
                            r#"UPDATE "Invoice" SET "status" = 'PENDING', "updatedAt" = $1 WHERE "id" = $2 AND "status" = 'PROCESSING'"#,
                            db_params![Utc::now(), id],
                        )
                        .await;
                    Err(e)
                }
            }
        })
        .await
}

pub async fn list_user_invoices(
    state: &AppState,
    user_id: i32,
    page: i64,
    page_size: i64,
    status: Option<&str>,
    inv_type: Option<&str>,
    q: Option<&str>,
    start_at: Option<DateTime<Utc>>,
    end_at: Option<DateTime<Utc>>,
) -> Result<Value, AppError> {
    expire_overdue_invoices_db(&state.db, Some(user_id), None, None, None).await?;
    let mut conds = vec![r#"inv."userId" = $1"#.to_string()];
    let mut params: Vec<Param> = vec![Param::from(user_id)];
    let mut push = |p: Param| -> String {
        params.push(p);
        format!("${}", params.len())
    };
    if let Some(s) = status.filter(|x| !x.is_empty()) {
        let p = push(Param::from(s.to_string()));
        conds.push(format!(r#"inv."status" = {p}"#));
    }
    if let Some(ty) = inv_type.filter(|x| !x.is_empty()) {
        let p = push(Param::from(ty.to_string()));
        conds.push(format!(r#"inv."type" = {p}"#));
    }
    if let Some(qs) = q.filter(|x| !x.is_empty()) {
        let pat = format!("%{}%", qs.to_lowercase());
        let p = push(Param::from(pat));
        conds.push(format!(
            r#"(LOWER(inv."no") LIKE {p} OR LOWER(inv."description") LIKE {p} OR LOWER(COALESCE(i."hostname", '')) LIKE {p} OR LOWER(COALESCE(pl."name", '')) LIKE {p} OR LOWER(COALESCE(pr."name", '')) LIKE {p})"#
        ));
    }
    if let Some(sa) = start_at {
        let p = push(Param::from(sa));
        conds.push(format!(r#"inv."createdAt" >= {p}"#));
    }
    if let Some(ea) = end_at {
        let p = push(Param::from(ea));
        conds.push(format!(r#"inv."createdAt" < {p}"#));
    }
    let where_sql = conds.join(" AND ");
    let count_sql = format!(
        r#"SELECT COUNT(*) AS "cnt" FROM "Invoice" inv
           LEFT JOIN "Instance" i ON i."id" = inv."instanceId"
           LEFT JOIN "Plan" pl ON pl."id" = inv."planId"
           LEFT JOIN "Product" pr ON pr."id" = pl."productId"
           WHERE {where_sql}"#
    );
    let total = state.db.query_one(&count_sql, &params).await?.i64("cnt");
    let offset = (page - 1) * page_size;
    params.push(Param::from(page_size));
    let p_lim = format!("${}", params.len());
    params.push(Param::from(offset));
    let p_off = format!("${}", params.len());
    let list_sql = format!(
        r#"SELECT inv.*, i."hostname" AS "instHostname", i."type" AS "instType", i."billingCycle" AS "instCycle",
                  pl."name" AS "planName", pr."name" AS "productName"
           FROM "Invoice" inv
           LEFT JOIN "Instance" i ON i."id" = inv."instanceId"
           LEFT JOIN "Plan" pl ON pl."id" = inv."planId"
           LEFT JOIN "Product" pr ON pr."id" = pl."productId"
           WHERE {where_sql}
           ORDER BY inv."id" DESC
           LIMIT {p_lim} OFFSET {p_off}"#
    );
    let rows = state.db.query_all(&list_sql, &params).await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let m = InvoiceWithMeta {
                inv: InvoiceRow::from_row(r),
                inst_hostname: r.opt_str("instHostname"),
                inst_type: r.opt_str("instType"),
                inst_cycle: r.opt_str("instCycle"),
                plan_name: r.opt_str("planName"),
                product_name: r.opt_str("productName"),
            };
            invoice_to_json(&m)
        })
        .collect();

    let pend = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt", COALESCE(SUM("amount"), 0) AS "sum" FROM "Invoice" WHERE "userId" = $1 AND "status" = 'PENDING'"#,
            db_params![user_id],
        )
        .await?;
    let paid = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt", COALESCE(SUM("amount"), 0) AS "sum" FROM "Invoice" WHERE "userId" = $1 AND "status" = 'PAID'"#,
            db_params![user_id],
        )
        .await?;

    Ok(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
        "summary": {
            "pendingCount": pend.i64("cnt"),
            "pendingAmount": money_str(pend.decimal("sum")),
            "paidCount": paid.i64("cnt"),
            "paidAmount": money_str(paid.decimal("sum")),
        }
    }))
}
