use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::crypto::generate_password;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::pve::types::{PveApi, PveRef};
use crate::services::agent::ipv4_check::check_ipv4;
use crate::services::allocation::{ensure_nat_network, node_loads};
use crate::services::billing::node_fits_ipv6;
use crate::services::gateway::sync_sites_safe;
use crate::services::market::assert_not_listed;
use crate::services::metrics::enforce_traffic_limit;
use crate::services::migration::{current_placement, load_migrating_instance, place, Placement};
use crate::services::models::{
    change_balance_tx, find_image_by_id, find_instance_by_id, find_node_by_id, find_plan_by_id,
    find_product_by_id, InstanceRow, NodeRow, PlanRow, ProductRow, UserRow,
};
use crate::services::portmap::bump_portmap_version;
use crate::services::serializers::traffic_used_bytes;
use crate::services::spec::{build_create_request, CloudInitVars};
use crate::services::tasks::{enqueue_task, has_active_task, EnqueueOptions};
use crate::services::vpc::detach_instance;
use crate::shared::{
    is_nat_type, is_public_ipv4_mode, iso, money_str, node_allows_image, product_node_option,
};
use crate::state::AppState;

pub const FREE_SWITCH_DAYS: i64 = 30;
pub const SWITCH_COOLDOWN_MS: i64 = 2 * 3600_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchTargetDTO {
    pub id: i32,
    pub name: String,
    pub region: String,
    pub country: String,
    pub available: bool,
    pub traffic_multiplier: f64,
    pub traffic: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchCurrentDTO {
    pub id: i32,
    pub name: String,
    pub region: String,
    pub country: String,
    pub traffic_multiplier: f64,
    pub traffic: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchInfoDTO {
    pub current: SwitchCurrentDTO,
    pub targets: Vec<SwitchTargetDTO>,
    pub free: bool,
    pub next_free_at: Option<String>,
    pub fee: String,
    pub cooldown_until: Option<String>,
    pub blocked: Option<String>,
}

struct SwitchContext {
    inst: InstanceRow,
    node: NodeRow,
    plan: Option<PlanRow>,
    product: Option<ProductRow>,
}

/// 切换后的流量额度：按源、目标宿主机在产品中的流量倍率等比换算，不限流量（0）保持不限
pub fn switch_traffic(traffic: i32, from: f64, to: f64) -> i32 {
    if traffic <= 0 || (from - to).abs() < f64::EPSILON || from <= 0.0 {
        return traffic;
    }
    (((traffic as f64) * to / from).round() as i32).max(1)
}

fn multiplier_of(product: Option<&ProductRow>, node_id: i32) -> f64 {
    product
        .map(|p| product_node_option(p.node_options.as_ref(), node_id).traffic_multiplier)
        .unwrap_or(1.0)
}

fn free_state(free_switch_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> (bool, Option<String>) {
    let Some(last) = free_switch_at else {
        return (true, None);
    };
    let next = last + Duration::days(FREE_SWITCH_DAYS);
    if next <= now {
        (true, None)
    } else {
        (false, Some(iso(next)))
    }
}

async fn load_switch_ctx(state: &AppState, id: i32) -> Result<SwitchContext, AppError> {
    let inst = find_instance_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&state.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let plan = match inst.plan_id {
        Some(pid) => find_plan_by_id(&state.db, pid).await?,
        None => None,
    };
    let product = match plan.as_ref() {
        Some(p) => find_product_by_id(&state.db, p.product_id).await?,
        None => None,
    };
    Ok(SwitchContext {
        inst,
        node,
        plan,
        product,
    })
}

async fn switch_targets(state: &AppState, ctx: &SwitchContext) -> Result<Vec<SwitchTargetDTO>, AppError> {
    let Some(ref plan) = ctx.plan else {
        return Ok(Vec::new());
    };
    let nodes: Vec<NodeRow> = state
        .db
        .query_all(
            r#"SELECT n.* FROM "Node" n
               INNER JOIN "_NodeToProduct" np ON np."A" = n."id"
               WHERE np."B" = $1 AND n."id" <> $2 AND n."enabled" = true
               ORDER BY n."region" ASC, n."sortOrder" ASC, n."id" ASC"#,
            db_params![plan.product_id, ctx.inst.node_id],
        )
        .await?
        .iter()
        .map(NodeRow::from_row)
        .collect();
    let loads = node_loads(&state.db, nodes).await?;
    let from = multiplier_of(ctx.product.as_ref(), ctx.inst.node_id);
    Ok(loads
        .into_iter()
        .map(|l| {
            let mult = multiplier_of(ctx.product.as_ref(), l.node.id);
            let available = l.node.status != "OFFLINE"
                && l.node.status != "PENDING"
                && !l.node.endpoint.is_empty()
                && l.active < l.node.max_instances as i64
                && is_public_ipv4_mode(&l.node.network_mode) == !is_nat_type(&ctx.inst.r#type)
                && (l.node.network_mode == "IPV6_ONLY") == (ctx.node.network_mode == "IPV6_ONLY")
                && node_fits_ipv6(&l.node, plan.ipv6_count)
                && (ctx.inst.r#type != "KVM_IPV4" || l.free_ips > 0);
            SwitchTargetDTO {
                id: l.node.id,
                name: l.node.name,
                region: l.node.region,
                country: l.node.country,
                available,
                traffic_multiplier: mult,
                traffic: switch_traffic(ctx.inst.traffic, from, mult),
            }
        })
        .collect())
}

async fn blocked_reason(state: &AppState, ctx: &SwitchContext) -> Result<Option<String>, AppError> {
    if !matches!(ctx.inst.status.as_str(), "RUNNING" | "STOPPED") {
        return Ok(Some(t("switch.badStatus")));
    }
    if ctx.plan.is_none() {
        return Ok(Some(t("switch.noPlan")));
    }
    let listed = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "MarketListing" WHERE "instanceId" = $1 AND "status" = 'ACTIVE'"#,
            db_params![ctx.inst.id],
        )
        .await?
        .i64("cnt");
    if listed > 0 {
        return Ok(Some(t("switch.listed")));
    }
    let vols = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Volume" WHERE "instanceId" = $1"#,
            db_params![ctx.inst.id],
        )
        .await?
        .i64("cnt");
    if vols > 0 {
        return Ok(Some(t("switch.hasVolumes")));
    }
    if has_active_task(&state.db, ctx.inst.id).await? {
        return Ok(Some(t("switch.busy")));
    }
    Ok(None)
}

pub async fn switch_info(state: &AppState, instance_id: i32) -> Result<SwitchInfoDTO, AppError> {
    let ctx = load_switch_ctx(state, instance_id).await?;
    let now = Utc::now();
    let (free, next_free_at) = free_state(ctx.inst.free_switch_at, now);
    let cooldown_until = ctx.inst.node_switched_at.and_then(|t| {
        let end = t + Duration::milliseconds(SWITCH_COOLDOWN_MS);
        (end > now).then(|| iso(end))
    });
    let site = state.settings.site().await;
    let fee = Decimal::try_from(site.node_switch_fee).unwrap_or(Decimal::ZERO);
    Ok(SwitchInfoDTO {
        current: SwitchCurrentDTO {
            id: ctx.node.id,
            name: ctx.node.name.clone(),
            region: ctx.node.region.clone(),
            country: ctx.node.country.clone(),
            traffic_multiplier: multiplier_of(ctx.product.as_ref(), ctx.inst.node_id),
            traffic: ctx.inst.traffic,
        },
        targets: switch_targets(state, &ctx).await?,
        free,
        next_free_at,
        fee: money_str(fee),
        cooldown_until,
        blocked: blocked_reason(state, &ctx).await?,
    })
}

pub struct SwitchRequest {
    pub target_node_id: i32,
    pub image_id: i32,
    pub password: Option<String>,
    pub ssh_keys: Vec<String>,
}

pub async fn request_switch(
    state: &AppState,
    user: &UserRow,
    instance_id: i32,
    req: SwitchRequest,
) -> Result<Value, AppError> {
    let ctx = load_switch_ctx(state, instance_id).await?;
    assert_not_listed(state, ctx.inst.id).await?;
    if let Some(blocked) = blocked_reason(state, &ctx).await? {
        return Err(AppError::bad_request(blocked));
    }
    if let Some(last) = ctx.inst.node_switched_at {
        if last + Duration::milliseconds(SWITCH_COOLDOWN_MS) > Utc::now() {
            return Err(AppError::conflict(t("switch.cooldown")));
        }
    }
    let targets = switch_targets(state, &ctx).await?;
    let target = targets
        .iter()
        .find(|n| n.id == req.target_node_id)
        .ok_or_else(|| AppError::bad_request(t("switch.targetInvalid")))?;
    if !target.available {
        return Err(AppError::conflict(t("switch.targetFull")));
    }
    let target_node = find_node_by_id(&state.db, target.id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let image = find_image_by_id(&state.db, req.image_id)
        .await?
        .filter(|img| {
            img.enabled
                && if ctx.inst.r#type.starts_with("KVM") {
                    img.for_vm
                } else {
                    img.for_container
                }
        })
        .ok_or_else(|| AppError::bad_request(t("image.unavailable")))?;
    if !node_allows_image(
        target_node.image_ids.as_ref(),
        target_node.arch.as_deref(),
        image.id,
        &image.arch,
    ) {
        return Err(AppError::bad_request(t("switch.imageNotOnTarget")));
    }

    let ipv4 = check_ipv4(state, ctx.inst.id, false).await?;
    if ipv4.status == "pending" {
        return Err(AppError::conflict(t("switch.ipPending")));
    }
    if ipv4.status == "blocked" {
        return Err(AppError::conflict(t("switch.ipBlocked")));
    }

    let (free, _) = free_state(ctx.inst.free_switch_at, Utc::now());
    let site = state.settings.site().await;
    let fee = if free {
        Decimal::ZERO
    } else {
        Decimal::try_from(site.node_switch_fee).unwrap_or(Decimal::ZERO)
    };
    if !free && fee <= Decimal::ZERO {
        return Err(AppError::conflict(t("switch.freeUsed")));
    }
    let password = req
        .password
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| generate_password(16));
    if fee > Decimal::ZERO {
        let mut tx = state.db.begin().await?;
        change_balance_tx(
            &mut tx,
            user.id,
            -fee,
            "SWITCH",
            &t_vars(
                "log.switchNode",
                &[
                    ("hostname", &ctx.inst.hostname),
                    ("from", &ctx.node.name),
                    ("to", &target_node.name),
                ],
            ),
        )
        .await?;
        tx.commit().await?;
    }
    let fee_str = money_str(fee);
    let pw_enc = match state.crypto.encrypt(&password) {
        Ok(v) => v,
        Err(e) => {
            let _ = refund_fee(state, &ctx.inst, &fee_str).await;
            return Err(AppError::internal(e));
        }
    };
    let task = match enqueue_task(
        state,
        EnqueueOptions::new(ctx.inst.id, "SWITCH_NODE")
            .with_user(Some(user.id))
            .with_payload(json!({
                "targetNodeId": target_node.id,
                "imageId": image.id,
                "password": pw_enc,
                "sshKeys": req.ssh_keys,
                "free": free,
                "fee": fee_str,
            })),
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            let _ = refund_fee(state, &ctx.inst, &fee_str).await;
            return Err(e);
        }
    };
    Ok(json!({
        "password": password,
        "free": free,
        "fee": fee_str,
        "taskId": task.id,
    }))
}

async fn refund_fee(state: &AppState, inst: &InstanceRow, fee_str: &str) -> Result<(), AppError> {
    let fee = fee_str.parse::<Decimal>().unwrap_or(Decimal::ZERO);
    if fee <= Decimal::ZERO {
        return Ok(());
    }
    let mut tx = state.db.begin().await?;
    change_balance_tx(
        &mut tx,
        inst.user_id,
        fee,
        "SWITCH",
        &t_vars("log.switchNodeRefund", &[("hostname", &inst.hostname)]),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// 后台任务：在目标宿主机上全新创建实例
pub async fn run_switch(
    state: &AppState,
    instance_id: i32,
    payload: &Value,
    source_pve: &dyn PveApi,
    password: &str,
) -> Result<(), AppError> {
    let mut m = load_migrating_instance(state, instance_id).await?;
    let plan = match m.inst.plan_id {
        Some(pid) => find_plan_by_id(&state.db, pid).await?,
        None => None,
    };
    let product = match plan.as_ref() {
        Some(p) => find_product_by_id(&state.db, p.product_id).await?,
        None => None,
    };
    let fee_str = payload
        .get("fee")
        .and_then(|v| v.as_str())
        .unwrap_or("0")
        .to_string();
    let free = payload.get("free").and_then(|v| v.as_bool()) == Some(true);
    let target_node_id = payload
        .get("targetNodeId")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let image_id = payload
        .get("imageId")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32;
    let ssh_keys: Vec<String> = payload
        .get("sshKeys")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();

    let source = m.node.clone();
    let source_ref = m.inst.pve_ref();
    let mut target = find_node_by_id(&state.db, target_node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let image = find_image_by_id(&state.db, image_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("image.notAvailable")))?;
    let prev_status = m.inst.status.clone();
    let prev_pool = m.inst.storage_pool.clone();
    let prev_traffic = m.inst.traffic;
    let prev_throttled = m.inst.traffic_throttled;

    if m.inst.vpc_id.is_some() {
        detach_instance(state, &m.inst, &source).await?;
        m = load_migrating_instance(state, instance_id).await?;
    }
    if is_nat_type(&m.inst.r#type) {
        target = ensure_nat_network(state, &target).await?;
    }
    let target_pve = state.pve.get(&target.to_conn()).await;
    let before = current_placement(&m);
    let pool = product
        .as_ref()
        .and_then(|p| product_node_option(p.node_options.as_ref(), target.id).storage_pool)
        .or_else(|| plan.as_ref().and_then(|p| p.storage_pool.clone()));
    let traffic = switch_traffic(
        m.inst.traffic,
        multiplier_of(product.as_ref(), source.id),
        multiplier_of(product.as_ref(), target.id),
    );
    let used_bytes = traffic_used_bytes(m.inst.traffic_in, m.inst.traffic_out, &m.inst.traffic_mode);
    let throttled =
        m.inst.traffic_throttled && traffic > 0 && used_bytes >= (traffic as i64) * 1024 * 1024 * 1024;

    state
        .db
        .execute(
            r#"UPDATE "Instance" SET "status" = 'MIGRATING', "lastError" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
            db_params![Utc::now(), m.inst.id],
        )
        .await?;

    let mut placed = false;
    let mut create_started = false;
    let mut target_ref: Option<PveRef> = None;
    let sw_res: Result<(), AppError> = async {
        let pref = Placement {
            ports: before.ports.clone(),
            ..Default::default()
        };
        place(state, &m.inst, &target, &pref, true).await?;
        placed = true;
        state
            .db
            .execute(
                r#"UPDATE "Instance" SET "storagePool" = $1, "traffic" = $2, "trafficThrottled" = $3, "updatedAt" = $4 WHERE "id" = $5"#,
                db_params![pool, traffic, throttled, Utc::now(), m.inst.id],
            )
            .await?;
        let moved = load_migrating_instance(state, m.inst.id).await?;
        target_ref = Some(moved.inst.pve_ref());
        let req = build_create_request(
            &moved.inst,
            &target,
            &image,
            moved.ip_address.as_ref(),
            CloudInitVars {
                hostname: moved.inst.hostname.clone(),
                password: password.to_string(),
                ssh_keys,
            },
        )?;
        create_started = true;
        target_pve.create_instance(req).await?;
        Ok(())
    }
    .await;

    if let Err(err) = sw_res {
        let reason = err.message;
        let rb_res: Result<(), AppError> = async {
            if create_started {
                if let Some(ref tref) = target_ref {
                    if target_pve.instance_exists(tref).await.unwrap_or(false) {
                        let _ = target_pve.set_state(tref, "stop", true, 30).await;
                        let _ = target_pve.delete_instance(tref, true, &[]).await;
                    }
                }
            }
            if placed {
                place(state, &m.inst, &source, &before, false).await?;
            }
            if is_nat_type(&m.inst.r#type) {
                bump_portmap_version(&state.kv, source.id).await;
                bump_portmap_version(&state.kv, target.id).await;
            }
            crate::services::protection::bump_node_version(&state.db, source.id).await;
            crate::services::protection::bump_node_version(&state.db, target.id).await;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = $1, "storagePool" = $2, "traffic" = $3, "trafficThrottled" = $4, "updatedAt" = $5 WHERE "id" = $6"#,
                    db_params![prev_status, prev_pool, prev_traffic, prev_throttled, Utc::now(), m.inst.id],
                )
                .await?;
            refund_fee(state, &m.inst, &fee_str).await?;
            Ok(())
        }
        .await;
        if let Err(rb_err) = rb_res {
            let msg = t_vars("switch.rollbackFailed", &[("message", &rb_err.message)]);
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![msg, Utc::now(), m.inst.id],
                )
                .await;
            let combined = format!("{reason}；{}", rb_err.message);
            return Err(AppError::internal(t_vars(
                "switch.rollbackFailed",
                &[("message", &combined)],
            )));
        }
        return Err(AppError::internal(t_vars(
            "switch.failed",
            &[("message", &reason)],
        )));
    }

    let mut warning: Option<String> = None;
    match source_pve.instance_exists(&source_ref).await {
        Ok(true) => {
            let _ = source_pve.set_state(&source_ref, "stop", true, 30).await;
            if let Err(e) = source_pve.delete_instance(&source_ref, true, &[]).await {
                if !e.is_not_found() {
                    warning = Some(t_vars(
                        "switch.sourceLeft",
                        &[("node", &source.name), ("message", &e.message)],
                    ));
                }
            }
        }
        Ok(false) => {}
        Err(e) => {
            if !e.is_not_found() {
                warning = Some(t_vars(
                    "switch.sourceLeft",
                    &[("node", &source.name), ("message", &e.message)],
                ));
            }
        }
    }

    let now = Utc::now();
    let pw_enc = state.crypto.encrypt(password).map_err(AppError::internal)?;
    let next_free_at = if free {
        Some(now)
    } else {
        m.inst.free_switch_at
    };
    let mut tx = state.db.begin().await?;
    tx.execute(
        r#"DELETE FROM "Snapshot" WHERE "instanceId" = $1"#,
        db_params![m.inst.id],
    )
    .await?;
    tx.execute(
        r#"UPDATE "Instance"
           SET "status" = 'RUNNING', "imageId" = $1, "rootPassword" = $2,
               "lastReinstallAt" = $3, "nodeSwitchedAt" = $4, "freeSwitchAt" = $5,
               "lastError" = $6, "updatedAt" = $7
           WHERE "id" = $8"#,
        db_params![image.id, pw_enc, now, now, next_free_at, warning, now, m.inst.id],
    )
    .await?;
    tx.commit().await?;

    sync_sites_safe(state, source.id).await;
    sync_sites_safe(state, target.id).await;
    if is_nat_type(&m.inst.r#type) {
        bump_portmap_version(&state.kv, source.id).await;
        bump_portmap_version(&state.kv, target.id).await;
    }
    crate::services::protection::clear_instance_protection(&state.db, m.inst.id).await;
    crate::services::protection::bump_node_version(&state.db, source.id).await;
    crate::services::protection::bump_node_version(&state.db, target.id).await;
    if let Some(fresh) = find_instance_by_id(&state.db, m.inst.id).await? {
        enforce_traffic_limit(state, &fresh).await;
    }
    Ok(())
}
