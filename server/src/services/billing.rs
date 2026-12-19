use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Utc};
use rand::rngs::OsRng;
use rand::Rng;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};

use crate::crypto::{generate_password, random_id, random_mac};
use crate::db::DbTx;
use crate::db_params;
use axum::http::StatusCode;
use crate::error::AppError;
use crate::i18n::{billing_cycle_label, current_locale, instance_type_label, t, t_vars};
use crate::services::aff::{award_commission_tx, revoke_commission_tx};
use crate::services::allocation::{
    allocate_ipv6_resources_tx, allocate_private_ip_tx, allocate_public_port_tx, allocate_vmid_tx,
    ensure_nat_network, host_private_ips, host_used_vmids, node_loads,
};
use crate::services::coupons::{
    calc_renewal_price, consume_coupon_tx, quote_coupon_tx, release_coupon_tx, CouponTarget,
};
use crate::services::mailer::send_business_notice;
use crate::services::models::{
    change_balance_tx, find_image_by_id, find_node_by_id, find_plan_by_id, find_product_by_id,
    find_user_by_id, CouponRow, InstanceRow, NodeRow, OrderRow, PlanRow,
    RedeemCodeRow, TaskRow, UserRow,
};
use crate::services::night_market::{lock_night_market_tx, require_night_offer_tx};
use crate::services::node_architecture::resolve_node_arch;
use crate::services::realname::is_real_name_approved;
use crate::services::serializers::recurring_discount;
use crate::services::tasks::{create_task_record_tx, dispatch_task, enqueue_task, EnqueueOptions};
use crate::shared::{
    has_ipv6_mode, is_nat_type, is_public_ipv4_mode, is_vm_type, money_str, node_allows_image,
    node_image_ids, product_node_option, scale_traffic,
};
use crate::state::AppState;
use crate::time::{add_cycle, add_months, cycle_months, next_traffic_reset};

pub fn order_no() -> String {
    let stamp = Utc::now().format("%Y%m%d%H%M%S");
    let n: u32 = OsRng.gen_range(0..1_000_000);
    format!("{stamp}{n:06}")
}

pub fn node_fits_ipv6(node: &NodeRow, ipv6_count: i32) -> bool {
    if ipv6_count > 0 {
        has_ipv6_mode(&node.network_mode) && !node.ipv6_subnet.is_empty()
    } else {
        node.network_mode != "IPV6_ONLY"
    }
}

pub async fn sale_nodes(
    state: &AppState,
    product_id: i32,
    region: &str,
) -> Result<Vec<Value>, AppError> {
    let Some(product) = find_product_by_id(&state.db, product_id).await? else {
        return Ok(Vec::new());
    };
    if !product.enabled {
        return Ok(Vec::new());
    }
    let node_rows = state
        .db
        .query_all(
            r#"SELECT n.* FROM "Node" n
               INNER JOIN "_NodeToProduct" np ON np."A" = n."id"
               WHERE np."B" = $1 AND n."enabled" = true AND n."region" = $2
               ORDER BY n."sortOrder" ASC, n."id" ASC"#,
            db_params![product_id, region],
        )
        .await?;
    let mut nodes: Vec<NodeRow> = node_rows.iter().map(NodeRow::from_row).collect();
    for n in &mut nodes {
        n.arch = resolve_node_arch(&state.db, &state.kv, n.id, n.arch.as_deref()).await;
    }
    let plan_rows = state
        .db
        .query_all(
            r#"SELECT * FROM "Plan" WHERE "productId" = $1 AND "enabled" = true"#,
            db_params![product_id],
        )
        .await?;
    let plans: Vec<PlanRow> = plan_rows.iter().map(PlanRow::from_row).collect();
    let img_rows = state
        .db
        .query_all(
            r#"SELECT "id", "arch" FROM "Image" WHERE "enabled" = true"#,
            db_params![],
        )
        .await?;
    let images: Vec<(i32, String)> = img_rows
        .iter()
        .map(|r| (r.i32("id"), r.str("arch")))
        .collect();
    let loads = node_loads(&state.db, nodes).await?;
    let egress_node_ids: std::collections::HashSet<i32> = if is_nat_type(&product.r#type) {
        loads
            .iter()
            .filter(|l| l.node.egress_enabled)
            .map(|l| l.node.id)
            .collect()
    } else {
        std::collections::HashSet::new()
    };
    let egress_by_node =
        crate::services::egress::enabled_egresses_by_node(&state.db, &egress_node_ids).await?;

    Ok(loads
        .into_iter()
        .map(|l| {
            let n = &l.node;
            let image_ids: Option<Vec<i32>> =
                if node_image_ids(n.image_ids.as_ref()).is_none() && n.arch.is_none() {
                    None
                } else {
                    Some(
                        images
                            .iter()
                            .filter(|(id, arch)| {
                                node_allows_image(n.image_ids.as_ref(), n.arch.as_deref(), *id, arch)
                            })
                            .map(|(id, _)| *id)
                            .collect(),
                    )
                };
            let opt = product_node_option(product.node_options.as_ref(), n.id);
            let avail_plans: Vec<i32> = plans
                .iter()
                .filter(|p| {
                    n.status != "OFFLINE"
                        && n.status != "PENDING"
                        && l.active < n.max_instances as i64
                        && is_public_ipv4_mode(&n.network_mode) == !is_nat_type(&p.r#type)
                        && node_fits_ipv6(n, p.ipv6_count)
                        && (p.r#type != "KVM_IPV4" || l.free_ips > 0)
                })
                .map(|p| p.id)
                .collect();
            let egresses: Vec<Value> = egress_by_node
                .get(&n.id)
                .map(|items| {
                    items
                        .iter()
                        .map(crate::services::egress::to_public_egress)
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "id": n.id,
                "name": n.name,
                "status": n.status,
                "trafficMultiplier": opt.traffic_multiplier,
                "imageIds": image_ids,
                "plans": avail_plans,
                "egresses": egresses,
            })
        })
        .collect())
}

pub async fn active_instance_count(state: &AppState, plan_id: i32) -> Result<i64, AppError> {
    let row = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "planId" = $1 AND "status" <> 'DELETED'"#,
            db_params![plan_id],
        )
        .await?;
    Ok(row.i64("cnt"))
}

#[derive(Debug, Clone)]
pub struct PurchaseInput {
    pub plan_id: i32,
    pub region: String,
    pub image_id: i32,
    pub cycle: String,
    pub hostname: String,
    pub password: Option<String>,
    pub ssh_keys: Vec<String>,
    pub coupon_code: Option<String>,
    pub night_market_offer_id: Option<i32>,
    pub node_id: Option<i32>,
}

pub struct InstanceSpec {
    pub hostname: String,
    pub user_id: i32,
    pub plan_id: Option<i32>,
    pub image_id: Option<i32>,
    pub r#type: String,
    pub cpu: i32,
    pub cpu_allowance: Option<i32>,
    pub cpu_priority: Option<i32>,
    pub process_limit: Option<i32>,
    pub memory: i32,
    pub swap: i32,
    pub disk: i32,
    pub disk_read: i32,
    pub disk_write: i32,
    pub disk_read_iops: i32,
    pub disk_write_iops: i32,
    pub resource_protection: Option<Value>,
    pub bandwidth_in: i32,
    pub bandwidth_out: i32,
    pub traffic: i32,
    pub traffic_mode: String,
    pub over_limit_action: String,
    pub throttle_rate: i32,
    pub traffic_reset_price: Option<Decimal>,
    pub port_limit: i32,
    pub site_limit: i32,
    pub snapshot_limit: i32,
    pub storage_pool: Option<String>,
    pub privileged: bool,
    pub nesting: bool,
    pub boot: Option<Value>,
    pub billing_cycle: String,
    pub price: Decimal,
    pub night_renew_price: Option<Decimal>,
    pub expires_at: DateTime<Utc>,
    pub auto_renew: bool,
    pub coupon_id: Option<i32>,
    pub remark: Option<String>,
}

async fn allocate_instance_tx(
    state: &AppState,
    tx: &mut DbTx<'_>,
    node: &NodeRow,
    spec: &InstanceSpec,
    password: &str,
    ssh_keys: &[String],
    task_user_id: i32,
    ipv6_count: i32,
    host_ips: &HashSet<String>,
    host_vmids: &HashSet<i32>,
) -> Result<(InstanceRow, TaskRow), AppError> {
    let mut ip_id: Option<i32> = None;
    if spec.r#type == "KVM_IPV4" {
        let ip_row = tx
            .query_opt(
                r#"SELECT "id" FROM "IpAddress" WHERE "nodeId" = $1 AND "instanceId" IS NULL AND "disabled" = false ORDER BY "id" ASC LIMIT 1"#,
                db_params![node.id],
            )
            .await?
            .ok_or_else(|| AppError::conflict(t("ip.soldOut")))?;
        ip_id = Some(ip_row.i32("id"));
    }

    let now = Utc::now();
    let anchor_day = now.day() as i32;
    let vmid = allocate_vmid_tx(tx, node.id, host_vmids, None, None).await?;
    let private_ip = if is_nat_type(&spec.r#type) {
        Some(allocate_private_ip_tx(tx, node, host_ips, None).await?)
    } else {
        None
    };
    let (public_ipv6, ipv6_prefixes) = if ipv6_count > 0 && has_ipv6_mode(&node.network_mode) {
        let alloc = allocate_ipv6_resources_tx(tx, node, ipv6_count).await?;
        (alloc.public_ipv6, alloc.ipv6_prefixes)
    } else {
        (None, None)
    };
    let inst_name = format!("pd-{}-{}", spec.user_id, random_id(8));
    let mac = random_mac();
    let root_pw_enc = state.crypto.encrypt(password).map_err(AppError::internal)?;
    let reset_at = next_traffic_reset(now, now);

    let inst_row = tx
        .query_one(
            r#"INSERT INTO "Instance" (
                "name", "vmid", "hostname", "userId", "planId", "nodeId", "imageId", "type", "status",
                "cpu", "cpuAllowance", "cpuPriority", "processLimit", "memory", "swap", "swapEnabled",
                "disk", "diskRead", "diskWrite", "diskReadIops", "diskWriteIops",
                "bandwidthIn", "bandwidthOut", "traffic", "trafficMode", "overLimitAction", "throttleRate",
                "trafficResetPrice", "portLimit", "siteLimit", "snapshotLimit", "storagePool",
                "privileged", "nesting", "boot", "privateIp", "publicIpv6", "ipv6Prefixes", "macAddress",
                "rootPassword", "trafficAnchorDay", "trafficResetAt",
                "billingCycle", "price", "nightRenewPrice", "expiresAt", "autoRenew", "couponId", "remark",
                "createdAt", "updatedAt", "resourceProtection"
            ) VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, 'CREATING',
                $9, $10, $11, $12, $13, $14, false,
                $15, $16, $17, $18, $19,
                $20, $21, $22, $23, $24, $25,
                $26, $27, $28, $29, $30,
                $31, $32, $33, $34, $35, $36, $37,
                $38, $39, $40,
                $41, $42, $43, $44, $45, $46, $47,
                $48, $49, $50
            ) RETURNING *"#,
            db_params![
                inst_name,
                vmid,
                spec.hostname.clone(),
                spec.user_id,
                spec.plan_id,
                node.id,
                spec.image_id,
                spec.r#type.clone(),
                spec.cpu,
                spec.cpu_allowance,
                spec.cpu_priority,
                spec.process_limit,
                spec.memory,
                spec.swap,
                spec.disk,
                spec.disk_read,
                spec.disk_write,
                spec.disk_read_iops,
                spec.disk_write_iops,
                spec.bandwidth_in,
                spec.bandwidth_out,
                spec.traffic,
                spec.traffic_mode.clone(),
                spec.over_limit_action.clone(),
                spec.throttle_rate,
                spec.traffic_reset_price,
                spec.port_limit,
                spec.site_limit,
                spec.snapshot_limit,
                spec.storage_pool.clone(),
                spec.privileged,
                spec.nesting,
                spec.boot.clone(),
                private_ip,
                public_ipv6,
                ipv6_prefixes,
                mac,
                root_pw_enc.clone(),
                anchor_day,
                reset_at,
                spec.billing_cycle.clone(),
                spec.price,
                spec.night_renew_price,
                spec.expires_at,
                spec.auto_renew,
                spec.coupon_id,
                spec.remark.clone(),
                now,
                now,
                spec.resource_protection.clone()
            ],
        )
        .await?;
    let mut inst = InstanceRow::from_row(&inst_row);

    if let Some(id) = ip_id {
        let updated = tx
            .execute(
                r#"UPDATE "IpAddress" SET "instanceId" = $1 WHERE "id" = $2 AND "instanceId" IS NULL"#,
                db_params![inst.id, id],
            )
            .await?;
        if updated == 0 {
            return Err(AppError::conflict(t("ip.conflict")));
        }
    }

    if is_nat_type(&spec.r#type) && node.network_mode != "IPV6_ONLY" {
        let ssh_port = allocate_public_port_tx(tx, node, None).await?;
        tx.execute(
            r#"INSERT INTO "PortMapping" ("instanceId", "nodeId", "protocol", "publicPort", "privatePort", "description", "system", "createdAt")
               VALUES ($1, $2, 'TCP', $3, 22, 'SSH', true, $4)"#,
            db_params![inst.id, node.id, ssh_port, now],
        )
        .await?;
        tx.execute(
            r#"UPDATE "Instance" SET "sshPort" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![ssh_port, now, inst.id],
        )
        .await?;
        inst.ssh_port = Some(ssh_port);
    }

    let task = create_task_record_tx(
        tx,
        &EnqueueOptions::new(inst.id, "CREATE")
            .with_user(Some(task_user_id))
            .with_payload(json!({
                "password": root_pw_enc,
                "sshKeys": ssh_keys,
            })),
    )
    .await?;
    Ok((inst, task))
}

pub async fn purchase(
    state: &AppState,
    user: &UserRow,
    input: PurchaseInput,
    invoice_id: Option<i32>,
) -> Result<(InstanceRow, OrderRow), AppError> {
    if input.night_market_offer_id.is_some() && invoice_id.is_none() {
        return Err(AppError::bad_request(t("night.invoiceMismatch")));
    }
    if input.night_market_offer_id.is_some() && input.coupon_code.is_some() {
        return Err(AppError::bad_request(t("night.noStacking")));
    }
    let plan = find_plan_by_id(&state.db, input.plan_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.unavailable")))?;
    let product = find_product_by_id(&state.db, plan.product_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.unavailable")))?;
    if !plan.enabled || !product.enabled {
        return Err(AppError::not_found(t("plan.unavailable")));
    }
    let locale = current_locale();
    let price = plan.price_for_cycle(&input.cycle).ok_or_else(|| {
        AppError::bad_request(t_vars(
            "plan.cycleUnsupported",
            &[("cycle", billing_cycle_label(locale, &input.cycle))],
        ))
    })?;

    let image = find_image_by_id(&state.db, input.image_id)
        .await?
        .ok_or_else(|| AppError::bad_request(t("image.unavailable")))?;
    if !image.enabled {
        return Err(AppError::bad_request(t("image.unavailable")));
    }
    if is_vm_type(&plan.r#type) && !image.for_vm || !is_vm_type(&plan.r#type) && !image.for_container {
        return Err(AppError::bad_request(t("image.typeMismatch")));
    }
    if let Some(stock) = plan.stock {
        if active_instance_count(state, plan.id).await? >= stock as i64 {
            return Err(AppError::conflict(t("plan.soldOut")));
        }
    }

    let prod_nodes: Vec<NodeRow> = state
        .db
        .query_all(
            r#"SELECT n.* FROM "Node" n INNER JOIN "_NodeToProduct" np ON np."A" = n."id" WHERE np."B" = $1"#,
            db_params![product.id],
        )
        .await?
        .iter()
        .map(NodeRow::from_row)
        .collect();

    if let Some(nid) = input.node_id {
        if let Some(picked) = prod_nodes
            .iter()
            .find(|n| n.id == nid && n.enabled && n.region == input.region)
        {
            if picked.status == "PENDING" {
                return Err(AppError::conflict(t("adminCreate.nodePending")));
            }
        }
    }

    let candidates: Vec<NodeRow> = prod_nodes
        .into_iter()
        .filter(|n| {
            n.enabled
                && n.region == input.region
                && n.status != "OFFLINE"
                && n.status != "PENDING"
                && is_public_ipv4_mode(&n.network_mode) == !is_nat_type(&plan.r#type)
                && node_fits_ipv6(n, plan.ipv6_count)
        })
        .collect();

    let with_image: Vec<NodeRow> = candidates
        .iter()
        .filter(|n| node_allows_image(n.image_ids.as_ref(), n.arch.as_deref(), image.id, &image.arch))
        .cloned()
        .collect();
    if !candidates.is_empty() && with_image.is_empty() {
        return Err(AppError::bad_request(t("image.notInRegion")));
    }
    let verified = if with_image.iter().any(|n| n.require_real_name) {
        is_real_name_approved(state, user.id).await?
    } else {
        true
    };
    let allowed: Vec<NodeRow> = if verified {
        with_image.clone()
    } else {
        with_image.iter().filter(|n| !n.require_real_name).cloned().collect()
    };
    if !with_image.is_empty() && allowed.is_empty() {
        return Err(AppError::new(StatusCode::FORBIDDEN, "REALNAME_REQUIRED", t("realname.requiredToBuy")));
    }

    let mut loads: Vec<_> = node_loads(&state.db, allowed)
        .await?
        .into_iter()
        .filter(|l| {
            l.active < l.node.max_instances as i64 && (plan.r#type != "KVM_IPV4" || l.free_ips > 0)
        })
        .collect();
    loads.sort_by(|a, b| {
        let ra = a.active as f64 / a.node.max_instances.max(1) as f64;
        let rb = b.active as f64 / b.node.max_instances.max(1) as f64;
        ra.total_cmp(&rb)
    });
    if loads.is_empty() {
        return Err(AppError::conflict(t("region.noStock")));
    }
    let chosen = match input.node_id {
        Some(nid) => loads
            .into_iter()
            .find(|l| l.node.id == nid)
            .ok_or_else(|| AppError::conflict(t("store.nodeUnavailable")))?,
        None => loads.into_iter().next().unwrap(),
    };
    let mut node = chosen.node;
    if is_nat_type(&plan.r#type) {
        node = ensure_nat_network(state, &node).await?;
    }
    let node_opt = product_node_option(product.node_options.as_ref(), node.id);
    let password = input
        .password
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| generate_password(16));

    let alloc_lock = format!("node-alloc:{}", node.id);
    let port_lock = format!("node-ports:{}", node.id);
    let run_alloc = || async {
        state
            .kv
            .with_app_lock(&alloc_lock, 60_000, || async {
                let host_ips = if is_nat_type(&plan.r#type) {
                    host_private_ips(state, &node, None).await?
                } else {
                    HashSet::new()
                };
                let host_vmids = host_used_vmids(state, &node, None, None).await?;
                state
                    .kv
                    .with_app_lock(&port_lock, 20_000, || async {
                        let mut tx = state.db.begin().await?;
                        if let Some(stock) = plan.stock {
                            let used_cnt = tx
                                .query_one(
                                    r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "planId" = $1 AND "status" NOT IN ('DELETED', 'DELETING')"#,
                                    db_params![plan.id],
                                )
                                .await?
                                .i64("cnt");
                            if used_cnt >= stock as i64 {
                                return Err(AppError::conflict(t("plan.soldOut")));
                            }
                        }
                        let no = order_no();
                        let now = Utc::now();
                        let night = if let Some(oid) = input.night_market_offer_id {
                            lock_night_market_tx(&mut tx).await?;
                            Some(
                                require_night_offer_tx(
                                    &mut tx,
                                user.id,
                                oid,
                                false,
                                Some(input.plan_id),
                                Some(&input.cycle),
                                invoice_id,
                            )
                            .await?,
                        )
                    } else {
                        None
                    };
                    let night_recurring = night
                        .as_ref()
                        .is_some_and(|n| n.prize.discount_mode == "RECURRING");
                    let coupon = if let Some(ref code) = input.coupon_code {
                        Some(
                            quote_coupon_tx(
                                state,
                                &mut tx,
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
                    let pay = if let Some(ref n) = night {
                        n.offer.amount
                    } else if let Some((_, d)) = &coupon {
                        price - *d
                    } else {
                        price
                    };
                    let desc = t_vars(
                        "log.purchase",
                        &[
                            ("hostname", &input.hostname),
                            ("plan", &plan.name),
                            ("type", instance_type_label(locale, &plan.r#type)),
                            ("cycle", billing_cycle_label(locale, &input.cycle)),
                            ("no", &no),
                        ],
                    );
                    if pay > Decimal::ZERO {
                        change_balance_tx(&mut tx, user.id, -pay, "PURCHASE", &desc).await?;
                    }
                    let spec = InstanceSpec {
                        hostname: input.hostname.clone(),
                        user_id: user.id,
                        plan_id: Some(plan.id),
                        image_id: Some(image.id),
                        r#type: plan.r#type.clone(),
                        cpu: plan.cpu,
                        cpu_allowance: plan.cpu_allowance,
                        cpu_priority: plan.cpu_priority,
                        process_limit: plan.process_limit,
                        memory: plan.memory,
                        swap: if is_vm_type(&plan.r#type) { 0 } else { plan.swap },
                        disk: plan.disk,
                        disk_read: plan.disk_read,
                        disk_write: plan.disk_write,
                        disk_read_iops: plan.disk_read_iops,
                        disk_write_iops: plan.disk_write_iops,
                        resource_protection: plan.resource_protection.clone(),
                        bandwidth_in: plan.bandwidth_in,
                        bandwidth_out: plan.bandwidth_out,
                        traffic: scale_traffic(plan.traffic, node_opt.traffic_multiplier),
                        traffic_mode: plan.traffic_mode.clone(),
                        over_limit_action: plan.over_limit_action.clone(),
                        throttle_rate: plan.throttle_rate,
                        traffic_reset_price: plan.traffic_reset_price,
                        port_limit: plan.port_limit,
                        site_limit: plan.site_limit,
                        snapshot_limit: plan.snapshot_limit,
                        storage_pool: node_opt.storage_pool.clone().or(plan.storage_pool.clone()),
                        privileged: product.privileged,
                        nesting: product.nesting,
                        boot: product.boot.clone(),
                        billing_cycle: input.cycle.clone(),
                        price: if night_recurring {
                            night.as_ref().unwrap().offer.original_price
                        } else {
                            price
                        },
                        night_renew_price: if night_recurring {
                            Some(night.as_ref().unwrap().offer.amount)
                        } else {
                            None
                        },
                        expires_at: add_cycle(now, &input.cycle, None),
                        auto_renew: false,
                        coupon_id: coupon
                            .as_ref()
                            .filter(|(c, _)| c.mode == "RECURRING")
                            .map(|(c, _)| c.id),
                        remark: None,
                    };
                    let (inst, task) = allocate_instance_tx(
                        state,
                        &mut tx,
                        &node,
                        &spec,
                        &password,
                        &input.ssh_keys,
                        user.id,
                        plan.ipv6_count,
                        &host_ips,
                        &host_vmids,
                    )
                    .await?;

                    let discount = if let Some(ref n) = night {
                        n.offer.original_price - n.offer.amount
                    } else if let Some((_, d)) = &coupon {
                        *d
                    } else {
                        Decimal::ZERO
                    };
                    let discount_source = if night.is_some() {
                        Some("NIGHT_MARKET")
                    } else if coupon.is_some() {
                        Some("COUPON")
                    } else {
                        None
                    };
                    let ord_desc = t_vars(
                        "order.newDesc",
                        &[("plan", &plan.name), ("hostname", &input.hostname)],
                    );
                    let ord_row = tx
                        .query_one(
                            r#"INSERT INTO "Order" ("no", "userId", "instanceId", "planId", "type", "cycle", "amount", "discount", "discountSource", "couponCode", "couponId", "status", "description", "createdAt")
                               VALUES ($1, $2, $3, $4, 'NEW', $5, $6, $7, $8, $9, $10, 'PAID', $11, $12)
                               RETURNING *"#,
                            db_params![
                                no,
                                user.id,
                                inst.id,
                                plan.id,
                                input.cycle.clone(),
                                pay,
                                discount,
                                discount_source,
                                coupon.as_ref().map(|(c, _)| c.code.clone()),
                                coupon.as_ref().map(|(c, _)| c.id),
                                ord_desc,
                                now
                            ],
                        )
                        .await?;
                    let order = OrderRow::from_row(&ord_row);
                    if let Some((ref c, d)) = coupon {
                        consume_coupon_tx(&mut tx, c, order.id, user.id, price, d).await?;
                    }
                    if let Some(ref n) = night {
                        let inv_id = invoice_id.unwrap();
                        let claimed = tx
                            .execute(
                                r#"UPDATE "NightMarketOffer" SET "purchasedAt" = $1, "orderId" = $2
                                   WHERE "id" = $3 AND "purchasedAt" IS NULL AND "invoiceId" = $4"#,
                                db_params![now, order.id, n.offer.id, inv_id],
                            )
                            .await?;
                        if claimed == 0 {
                            return Err(AppError::conflict(t("night.purchased")));
                        }
                        tx.execute(
                            r#"UPDATE "Invoice" SET "status" = 'PAID', "paidAt" = $1, "instanceId" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                            db_params![now, inst.id, now, inv_id],
                        )
                        .await?;
                    }
                    award_commission_tx(state, &mut tx, &order).await?;
                    tx.commit().await?;
                    Ok((inst, task, order))
                })
                .await
            })
            .await
    };
    let (instance, task, order) = if plan.stock.is_some() {
        let stock_lock = format!("plan-stock:{}", plan.id);
        state.kv.with_app_lock(&stock_lock, 60_000, run_alloc).await?
    } else {
        run_alloc().await?
    };

    dispatch_task(state, task.id);
    Ok((instance, order))
}

pub struct AdminCreateInput {
    pub spec: InstanceSpec,
    pub node_id: i32,
    pub ipv6_count: Option<i32>,
    pub password: Option<String>,
    pub ssh_keys: Vec<String>,
    pub charge: bool,
}

pub async fn admin_create_instance(
    state: &AppState,
    admin_id: i32,
    mut input: AdminCreateInput,
) -> Result<InstanceRow, AppError> {
    let user = find_user_by_id(&state.db, input.spec.user_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let mut node = find_node_by_id(&state.db, input.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    if node.status == "PENDING" {
        return Err(AppError::bad_request(t("adminCreate.nodePending")));
    }
    if is_public_ipv4_mode(&node.network_mode) == is_nat_type(&input.spec.r#type) {
        return Err(AppError::bad_request(t("adminCreate.typeMismatch")));
    }
    if has_ipv6_mode(&node.network_mode) && node.ipv6_subnet.is_empty() {
        return Err(AppError::bad_request(t("adminCreate.noIpv6Subnet")));
    }
    let ipv6_count = input
        .ipv6_count
        .unwrap_or_else(|| if has_ipv6_mode(&node.network_mode) { 1 } else { 0 });
    if !node_fits_ipv6(&node, ipv6_count) {
        return Err(AppError::bad_request(t(if ipv6_count > 0 {
            "adminCreate.noIpv6Mode"
        } else {
            "adminCreate.ipv6OnlyNeedsIpv6"
        })));
    }
    let img_id = input
        .spec
        .image_id
        .ok_or_else(|| AppError::bad_request(t("image.unavailable")))?;
    let image = find_image_by_id(&state.db, img_id)
        .await?
        .ok_or_else(|| AppError::bad_request(t("image.unavailable")))?;
    if is_vm_type(&input.spec.r#type) && !image.for_vm
        || !is_vm_type(&input.spec.r#type) && !image.for_container
    {
        return Err(AppError::bad_request(t("image.typeMismatch")));
    }
    if !node_allows_image(node.image_ids.as_ref(), node.arch.as_deref(), image.id, &image.arch) {
        return Err(AppError::bad_request(t("adminCreate.imageNotOnNode")));
    }
    if let Some(pid) = input.spec.plan_id {
        let plan = find_plan_by_id(&state.db, pid)
            .await?
            .ok_or_else(|| AppError::not_found(t("plan.notFound")))?;
        if let Some(prod) = find_product_by_id(&state.db, plan.product_id).await? {
            if prod.boot.is_some() {
                input.spec.boot = prod.boot;
            }
        }
    }
    if is_nat_type(&input.spec.r#type) {
        node = ensure_nat_network(state, &node).await?;
    }
    let password = input
        .password
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| generate_password(16));

    let alloc_lock = format!("node-alloc:{}", node.id);
    let port_lock = format!("node-ports:{}", node.id);
    let (instance, task) = state
        .kv
        .with_app_lock(&alloc_lock, 60_000, || async {
            let host_ips = if is_nat_type(&input.spec.r#type) {
                host_private_ips(state, &node, None).await?
            } else {
                HashSet::new()
            };
            let host_vmids = host_used_vmids(state, &node, None, None).await?;
            state
                .kv
                .with_app_lock(&port_lock, 20_000, || async {
                    let mut tx = state.db.begin().await?;
                    let (inst, task) = allocate_instance_tx(
                        state,
                        &mut tx,
                        &node,
                        &input.spec,
                        &password,
                        &input.ssh_keys,
                        admin_id,
                        ipv6_count,
                        &host_ips,
                        &host_vmids,
                    )
                    .await?;
                    if input.charge && input.spec.price > Decimal::ZERO {
                        let no = order_no();
                        let now = Utc::now();
                        change_balance_tx(
                            &mut tx,
                            user.id,
                            -input.spec.price,
                            "PURCHASE",
                            &t_vars(
                                "log.adminCreate",
                                &[("hostname", &input.spec.hostname), ("no", &no)],
                            ),
                        )
                        .await?;
                        let ord_row = tx
                            .query_one(
                                r#"INSERT INTO "Order" ("no", "userId", "instanceId", "planId", "type", "cycle", "amount", "discount", "status", "description", "createdAt")
                                   VALUES ($1, $2, $3, $4, 'NEW', $5, $6, $7, 'PAID', $8, $9)
                                   RETURNING *"#,
                                db_params![
                                    no,
                                    user.id,
                                    inst.id,
                                    input.spec.plan_id,
                                    input.spec.billing_cycle.clone(),
                                    input.spec.price,
                                    Decimal::ZERO,
                                    t_vars("order.adminCreateDesc", &[("hostname", &input.spec.hostname)]),
                                    now
                                ],
                            )
                            .await?;
                        let order = OrderRow::from_row(&ord_row);
                        award_commission_tx(state, &mut tx, &order).await?;
                    }
                    tx.commit().await?;
                    Ok((inst, task))
                })
                .await
        })
        .await?;
    dispatch_task(state, task.id);
    Ok(instance)
}

pub async fn renew(
    state: &AppState,
    instance_id: i32,
    periods: i32,
    actor_user_id: Option<i32>,
    auto: bool,
    coupon_code: Option<&str>,
) -> Result<(InstanceRow, OrderRow), AppError> {
    if !(1..=36).contains(&periods) {
        return Err(AppError::bad_request(t("renew.invalidPeriods")));
    }
    let locale = current_locale();
    let mut tx = state.db.begin().await?;
    let inst_row = tx
        .query_opt(r#"SELECT * FROM "Instance" WHERE "id" = $1"#, db_params![instance_id])
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let inst = InstanceRow::from_row(&inst_row);
    if matches!(inst.status.as_str(), "DELETED" | "DELETING") {
        return Err(AppError::bad_request(t("renew.deleted")));
    }
    if inst.status == "CREATING" && inst.provisioned_at.is_none() {
        return Err(AppError::bad_request(t("renew.notProvisioned")));
    }
    if inst.night_renew_price.is_some() && coupon_code.is_some() {
        return Err(AppError::bad_request(t("night.noStacking")));
    }

    let amount = inst.price * Decimal::from(periods);
    let no = order_no();
    let product_id = match inst.plan_id {
        Some(pid) => tx
            .query_opt(r#"SELECT "productId" FROM "Plan" WHERE "id" = $1"#, db_params![pid])
            .await?
            .map(|r| r.i32("productId")),
        None => None,
    };
    let coupon = if let Some(code) = coupon_code {
        Some(
            quote_coupon_tx(
                state,
                &mut tx,
                code,
                &CouponTarget {
                    user_id: inst.user_id,
                    kind: "RENEW",
                    product_id,
                    plan_id: inst.plan_id,
                    cycle: &inst.billing_cycle,
                    amount,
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
            tx.query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![cid])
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
        (amount - nrp * Decimal::from(periods)).max(Decimal::ZERO).min(amount)
    } else if let Some((_, d)) = &coupon {
        (*d).max(Decimal::ZERO).min(amount)
    } else if let Some(ref b) = bound {
        recurring_discount(&b.r#type, b.value, b.max_discount, inst.price, periods)
            .max(Decimal::ZERO)
            .min(amount)
    } else {
        Decimal::ZERO
    };
    let applied = if inst.night_renew_price.is_some() {
        None
    } else {
        coupon.as_ref().map(|(c, _)| c).or(bound.as_ref())
    };
    let pay = amount - discount;
    let desc = t_vars(
        if auto { "log.autoRenew" } else { "log.renew" },
        &[
            ("hostname", &inst.hostname),
            ("cycle", billing_cycle_label(locale, &inst.billing_cycle)),
            ("periods", &periods.to_string()),
            ("no", &no),
        ],
    );
    if pay > Decimal::ZERO {
        change_balance_tx(&mut tx, inst.user_id, -pay, "RENEW", &desc).await?;
    }
    let now = Utc::now();
    let mut expires_at = if inst.expires_at > now { inst.expires_at } else { now };
    let anchor = inst.created_at.day();
    for _ in 0..periods {
        expires_at = add_cycle(expires_at, &inst.billing_cycle, Some(anchor));
    }
    let discount_source = if inst.night_renew_price.is_some() {
        Some("NIGHT_MARKET")
    } else if applied.is_some() {
        Some("COUPON")
    } else {
        None
    };
    let ord_row = tx
        .query_one(
            r#"INSERT INTO "Order" ("no", "userId", "instanceId", "planId", "type", "cycle", "amount", "discount", "discountSource", "couponCode", "couponId", "status", "description", "createdAt")
               VALUES ($1, $2, $3, $4, 'RENEW', $5, $6, $7, $8, $9, $10, 'PAID', $11, $12)
               RETURNING *"#,
            db_params![
                no,
                inst.user_id,
                inst.id,
                inst.plan_id,
                inst.billing_cycle.clone(),
                pay,
                discount,
                discount_source,
                applied.map(|c| c.code.clone()),
                applied.map(|c| c.id),
                t_vars(
                    if auto { "order.autoRenewDesc" } else { "order.renewDesc" },
                    &[("hostname", &inst.hostname), ("periods", &periods.to_string())]
                ),
                now
            ],
        )
        .await?;
    let order = OrderRow::from_row(&ord_row);
    if let Some((ref c, d)) = coupon {
        consume_coupon_tx(&mut tx, c, order.id, inst.user_id, amount, d).await?;
    }
    award_commission_tx(state, &mut tx, &order).await?;

    let next_coupon_id = match &coupon {
        Some((c, _)) if c.mode == "RECURRING" => Some(c.id),
        _ => inst.coupon_id,
    };
    let updated_row = tx
        .query_one(
            r#"UPDATE "Instance" SET "expiresAt" = $1, "couponId" = $2, "updatedAt" = $3 WHERE "id" = $4 RETURNING *"#,
            db_params![expires_at, next_coupon_id, now, inst.id],
        )
        .await?;
    let updated = InstanceRow::from_row(&updated_row);
    tx.commit().await?;

    if updated.status == "SUSPENDED" && updated.suspend_reason.as_deref() == Some("EXPIRED") {
        let _ = enqueue_task(
            state,
            EnqueueOptions::new(updated.id, "UNSUSPEND")
                .with_user(actor_user_id)
                .non_exclusive(),
        )
        .await;
    }
    if auto {
        let st = state.clone();
        let uid = updated.user_id;
        let hn = updated.hostname.clone();
        let exp = crate::shared::iso(updated.expires_at);
        let dedupe = format!("{}:{exp}", updated.id);
        tokio::spawn(async move {
            let _ = send_business_notice(&st, uid, "renewed", &[("name", &hn), ("time", &exp)], &dedupe, 7 * 86400).await;
        });
    }
    Ok((updated, order))
}

pub async fn refund_unprovisioned_tx(tx: &mut DbTx<'_>, inst: &InstanceRow) -> Result<Decimal, AppError> {
    if inst.provisioned_at.is_some() {
        return Ok(Decimal::ZERO);
    }
    let Some(ord_row) = tx
        .query_opt(
            r#"SELECT * FROM "Order" WHERE "instanceId" = $1 AND "type" = 'NEW' AND "status" = 'PAID' LIMIT 1"#,
            db_params![inst.id],
        )
        .await?
    else {
        return Ok(Decimal::ZERO);
    };
    let ord = OrderRow::from_row(&ord_row);
    tx.execute(
        r#"UPDATE "Order" SET "status" = 'REFUNDED' WHERE "id" = $1"#,
        db_params![ord.id],
    )
    .await?;
    tx.execute(
        r#"UPDATE "NightMarketOffer" SET "purchasedAt" = NULL, "orderId" = NULL WHERE "orderId" = $1"#,
        db_params![ord.id],
    )
    .await?;
    release_coupon_tx(tx, ord.id).await?;
    revoke_commission_tx(tx, ord.id).await?;
    if ord.amount > Decimal::ZERO {
        change_balance_tx(
            tx,
            inst.user_id,
            ord.amount,
            "REFUND",
            &t_vars(
                "log.refundUnprovisioned",
                &[("hostname", &inst.hostname), ("no", &ord.no)],
            ),
        )
        .await?;
    }
    Ok(ord.amount)
}

pub fn remaining_value(inst: &InstanceRow, coupon: Option<&CouponRow>, now: DateTime<Utc>) -> Decimal {
    let left_ms = inst.expires_at.timestamp_millis() - now.timestamp_millis();
    if left_ms <= 0 {
        return Decimal::ZERO;
    }
    let prev = add_months(inst.expires_at, -cycle_months(&inst.billing_cycle), None);
    let cycle_ms = (inst.expires_at.timestamp_millis() - prev.timestamp_millis()).max(1);
    let renew_p = calc_renewal_price(inst.price, inst.night_renew_price, coupon);
    (renew_p * Decimal::from(left_ms) / Decimal::from(cycle_ms))
        .round_dp_with_strategy(2, RoundingStrategy::ToZero)
}

pub async fn refund_on_delete_tx(
    tx: &mut DbTx<'_>,
    inst: &InstanceRow,
    mode: &str,
) -> Result<Decimal, AppError> {
    if mode == "NONE" {
        return Ok(Decimal::ZERO);
    }
    if inst.provisioned_at.is_none() {
        return refund_unprovisioned_tx(tx, inst).await;
    }
    if mode == "FULL" {
        let rows = tx
            .query_all(
                r#"SELECT * FROM "Order" WHERE "instanceId" = $1 AND "status" = 'PAID'"#,
                db_params![inst.id],
            )
            .await?;
        let mut total = Decimal::ZERO;
        for r in rows {
            let ord = OrderRow::from_row(&r);
            tx.execute(
                r#"UPDATE "Order" SET "status" = 'REFUNDED' WHERE "id" = $1"#,
                db_params![ord.id],
            )
            .await?;
            revoke_commission_tx(tx, ord.id).await?;
            total += ord.amount;
        }
        if total > Decimal::ZERO {
            change_balance_tx(
                tx,
                inst.user_id,
                total,
                "REFUND",
                &t_vars("log.refundDeleteFull", &[("hostname", &inst.hostname)]),
            )
            .await?;
        }
        return Ok(total);
    }
    let paid_sum = tx
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "sum" FROM "Order" WHERE "instanceId" = $1 AND "status" = 'PAID'"#,
            db_params![inst.id],
        )
        .await?
        .decimal("sum");
    let coupon = match inst.coupon_id {
        Some(cid) => tx
            .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![cid])
            .await?
            .as_ref()
            .map(CouponRow::from_row),
        None => None,
    };
    let val = remaining_value(inst, coupon.as_ref(), Utc::now()).min(paid_sum.max(Decimal::ZERO));
    if val > Decimal::ZERO {
        change_balance_tx(
            tx,
            inst.user_id,
            val,
            "REFUND",
            &t_vars("log.refundDeleteRemaining", &[("hostname", &inst.hostname)]),
        )
        .await?;
    }
    Ok(val)
}

pub async fn preview_refund_on_delete(
    state: &AppState,
    inst: &InstanceRow,
) -> Result<HashMap<&'static str, Decimal>, AppError> {
    let mut out = HashMap::new();
    out.insert("NONE", Decimal::ZERO);
    if inst.provisioned_at.is_none() {
        let amt = state
            .db
            .query_opt(
                r#"SELECT "amount" FROM "Order" WHERE "instanceId" = $1 AND "type" = 'NEW' AND "status" = 'PAID' LIMIT 1"#,
                db_params![inst.id],
            )
            .await?
            .map(|r| r.decimal("amount"))
            .unwrap_or(Decimal::ZERO);
        out.insert("REMAINING", amt);
        out.insert("FULL", amt);
        return Ok(out);
    }
    let sum = state
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "sum" FROM "Order" WHERE "instanceId" = $1 AND "status" = 'PAID'"#,
            db_params![inst.id],
        )
        .await?
        .decimal("sum");
    let coupon = match inst.coupon_id {
        Some(cid) => state
            .db
            .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![cid])
            .await?
            .as_ref()
            .map(CouponRow::from_row),
        None => None,
    };
    out.insert(
        "REMAINING",
        remaining_value(inst, coupon.as_ref(), Utc::now()).min(sum.max(Decimal::ZERO)),
    );
    out.insert("FULL", sum);
    Ok(out)
}

pub async fn redeem_code(state: &AppState, user_id: i32, raw_code: &str) -> Result<Decimal, AppError> {
    let code = raw_code.trim().to_ascii_uppercase();
    let mut tx = state.db.begin().await?;
    let row = tx
        .query_opt(r#"SELECT * FROM "RedeemCode" WHERE "code" = $1"#, db_params![code.clone()])
        .await?
        .ok_or_else(|| AppError::bad_request(t("redeem.notFound")))?;
    let rc = RedeemCodeRow::from_row(&row);
    let now = Utc::now();
    if rc.expires_at.is_some_and(|e| e < now) {
        return Err(AppError::bad_request(t("redeem.expired")));
    }
    let already = tx
        .query_opt(
            r#"SELECT "id" FROM "RedeemUsage" WHERE "codeId" = $1 AND "userId" = $2"#,
            db_params![rc.id, user_id],
        )
        .await?;
    if already.is_some() {
        return Err(AppError::bad_request(t("redeem.alreadyRedeemed")));
    }
    if rc.used_count >= rc.max_uses {
        return Err(AppError::bad_request(t("redeem.used")));
    }
    let claimed = tx
        .execute(
            r#"UPDATE "RedeemCode" SET "usedCount" = "usedCount" + 1, "usedById" = $1, "usedAt" = $2
               WHERE "id" = $3 AND "usedCount" < "maxUses""#,
            db_params![user_id, now, rc.id],
        )
        .await?;
    if claimed == 0 {
        return Err(AppError::bad_request(t("redeem.used")));
    }
    tx.execute(
        r#"INSERT INTO "RedeemUsage" ("codeId", "userId", "createdAt") VALUES ($1, $2, $3)"#,
        db_params![rc.id, user_id, now],
    )
    .await
    .map_err(|_| AppError::bad_request(t("redeem.alreadyRedeemed")))?;
    let prefix: String = code.chars().take(4).collect();
    let bal = change_balance_tx(
        &mut tx,
        user_id,
        rc.amount,
        "REDEEM",
        &t_vars("log.redeem", &[("code", &format!("{prefix}****"))]),
    )
    .await?;
    tx.commit().await?;
    Ok(bal)
}

pub fn generate_redeem_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = OsRng;
    (0..4)
        .map(|_| {
            (0..4)
                .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-")
}

pub async fn reinstall_cooldown_check(state: &AppState, inst: &InstanceRow) -> Result<(), AppError> {
    let site = state.settings.site().await;
    if site.reinstall_cooldown_minutes <= 0 {
        return Ok(());
    }
    let Some(last) = inst.last_reinstall_at else {
        return Ok(());
    };
    let next = last.timestamp_millis() + (site.reinstall_cooldown_minutes as i64) * 60_000;
    let now = Utc::now().timestamp_millis();
    if next > now {
        let mins = ((next - now) + 59_999) / 60_000;
        return Err(AppError::bad_request(t_vars(
            "reinstall.cooldown",
            &[("minutes", &mins.to_string())],
        )));
    }
    Ok(())
}

/// 批量为 BalanceLogDTO 填充关联的 `order` 与 `payment` 详情
pub async fn hydrate_balance_logs(state: &AppState, items: &mut [Value]) {
    let mut order_nos: Vec<String> = Vec::new();
    let mut payment_nos: Vec<String> = Vec::new();
    for item in items.iter() {
        let Some(ref_no) = item.get("ref").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let ty = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if ty == "RECHARGE" || (ref_no.starts_with('P') && !ref_no.starts_with("PD")) {
            if !payment_nos.iter().any(|x| x == ref_no) {
                payment_nos.push(ref_no.to_string());
            }
        } else if !order_nos.iter().any(|x| x == ref_no) {
            order_nos.push(ref_no.to_string());
        }
    }

    let mut order_map: HashMap<String, Value> = HashMap::new();
    if !order_nos.is_empty() {
        let ph: String = (1..=order_nos.len())
            .map(|i| format!("${i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let params: Vec<crate::db::Param> = order_nos.iter().cloned().map(crate::db::Param::from).collect();
        let sql = format!(
            r#"SELECT o.*, i."hostname" AS "iHost", i."type" AS "iType",
                      pl."name" AS "plName", pr."name" AS "prName"
               FROM "Order" o
               LEFT JOIN "Instance" i ON i."id" = o."instanceId"
               LEFT JOIN "Plan" pl ON pl."id" = o."planId"
               LEFT JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE o."no" IN ({ph})"#
        );
        if let Ok(rows) = state.db.query_all(&sql, &params).await {
            for r in rows {
                let o = OrderRow::from_row(&r);
                let plan_label = match (r.opt_str("prName"), r.opt_str("plName")) {
                    (Some(pr), Some(pl)) => Some(format!("{pr} · {pl}")),
                    (_, Some(pl)) => Some(pl),
                    _ => None,
                };
                let ds = crate::services::serializers::discount_source(
                    o.discount,
                    o.discount_source.as_deref(),
                    o.coupon_code.as_deref(),
                );
                order_map.insert(
                    o.no.clone(),
                    json!({
                        "hostname": r.opt_str("iHost"),
                        "plan": plan_label,
                        "cycle": o.cycle,
                        "type": r.opt_str("iType"),
                        "amount": money_str(o.amount),
                        "discount": money_str(o.discount),
                        "discountSource": ds,
                        "couponCode": o.coupon_code,
                    }),
                );
            }
        }
    }

    let mut payment_map: HashMap<String, Value> = HashMap::new();
    if !payment_nos.is_empty() {
        let ph: String = (1..=payment_nos.len())
            .map(|i| format!("${i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let params: Vec<crate::db::Param> = payment_nos.iter().cloned().map(crate::db::Param::from).collect();
        let sql = format!(r#"SELECT * FROM "Payment" WHERE "no" IN ({ph})"#);
        if let Ok(rows) = state.db.query_all(&sql, &params).await {
            for r in rows {
                let p = crate::services::models::PaymentRow::from_row(&r);
                let (method_name, channel_name) =
                    crate::services::payments::payment_name_lookup(state, &p).await;
                payment_map.insert(
                    p.no.clone(),
                    json!({
                        "methodName": method_name,
                        "channelName": channel_name,
                        "amount": money_str(p.amount),
                        "fee": money_str(p.fee),
                        "payAmount": money_str(p.pay_amount),
                        "currency": p.currency,
                        "status": p.status,
                    }),
                );
            }
        }
    }

    for item in items.iter_mut() {
        let Some(obj) = item.as_object_mut() else { continue };
        let Some(ref_no) = obj.get("ref").and_then(|v| v.as_str()).map(ToString::to_string) else {
            continue;
        };
        if let Some(o) = order_map.get(&ref_no) {
            obj.insert("order".to_string(), o.clone());
        } else if let Some(p) = payment_map.get(&ref_no) {
            obj.insert("payment".to_string(), p.clone());
        }
    }
}
