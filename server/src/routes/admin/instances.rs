use std::collections::BTreeMap;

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
use crate::i18n::{run_with_locale, t, t_vars, Locale};
use crate::middleware::{
    default_page, default_page_size, log_activity, normalize_page, AdminUser, ReqCtx,
};
use crate::routes::instances::{
    admin_del_one, admin_detail_router, admin_get_one, hydrate_instances_dto, load_instance_dto,
};
use crate::services::billing::{
    admin_create_instance, preview_refund_on_delete, AdminCreateInput, InstanceSpec,
};
use crate::services::lifecycle::reset_traffic;
use crate::services::mailer::{is_mail_configured, queue_mail, render_notice_mail, send_mail};
use crate::services::migration::assert_migratable;
use crate::services::models::{
    find_instance_by_id, find_node_by_id, find_user_by_id, InstanceRow, NodeRow, UserRow,
};
use crate::services::operations::{refresh_power_status, sync_instance_hostname};
use crate::services::serializers::to_task;
use crate::services::spec::{assert_disk_limits, parse_cpu_settings};
use crate::services::tasks::{enqueue_task, EnqueueOptions};
use crate::shared::{
    money_str, validate_hostname, validate_instance_password, validate_ssh_keys, BILLING_CYCLES,
    DELETE_REFUND_MODES, INSTANCE_TYPES, OVER_LIMIT_ACTIONS, TRAFFIC_MODES,
};
use crate::state::AppState;

fn delete_payload(refund: Option<bool>, refund_mode: Option<&str>, note: Option<&str>) -> Value {
    if let Some(m) = refund_mode.filter(|x| DELETE_REFUND_MODES.contains(x)) {
        json!({ "refundMode": m, "note": note })
    } else {
        json!({ "refund": refund.unwrap_or(true) })
    }
}

async fn migration_target(state: &AppState, id: Option<i32>) -> Result<NodeRow, AppError> {
    let tid = id.filter(|&x| x > 0).ok_or_else(|| AppError::bad_request(t("migrate.targetRequired")))?;
    find_node_by_id(&state.db, tid)
        .await?
        .ok_or_else(|| AppError::bad_request(t("migrate.targetRequired")))
}

fn parse_opt_price(v: Option<&Value>) -> Result<Option<Decimal>, AppError> {
    let Some(val) = v else { return Ok(None) };
    if val.is_null() {
        return Ok(None);
    }
    let s = match val {
        Value::String(s) if s.trim().is_empty() => return Ok(None),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return Err(AppError::bad_request(t("v.price"))),
    };
    let d = s
        .parse::<Decimal>()
        .map_err(|_| AppError::bad_request(t("v.price")))?;
    if d.is_sign_negative() {
        return Err(AppError::bad_request(t("v.price")));
    }
    Ok(Some(d))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminInstancesQuery {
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
    node_id: Option<i32>,
    #[serde(default)]
    user_id: Option<i32>,
    #[serde(default)]
    include_deleted: Option<String>,
}

async fn list_instances(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<AdminInstancesQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let inc_del = matches!(q.include_deleted.as_deref(), Some("true" | "1"));
    let mut params: Vec<Param> = Vec::new();
    let mut conds: Vec<String> = Vec::new();
    if let Some(s) = q.status.as_deref().filter(|s| !s.is_empty()) {
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"i."status" = ${}"#, params.len()));
    } else if !inc_del {
        conds.push(r#"i."status" <> 'DELETED'"#.to_string());
    }
    if let Some(ty) = q.r#type.as_deref().filter(|s| !s.is_empty()) {
        params.push(Param::from(ty.to_string()));
        conds.push(format!(r#"i."type" = ${}"#, params.len()));
    }
    if let Some(nid) = q.node_id.filter(|&x| x > 0) {
        params.push(Param::from(nid));
        conds.push(format!(r#"i."nodeId" = ${}"#, params.len()));
    }
    if let Some(uid) = q.user_id.filter(|&x| x > 0) {
        params.push(Param::from(uid));
        conds.push(format!(r#"i."userId" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let lp = params.len();
        if let Ok(num_id) = qs.parse::<i32>() {
            params.push(Param::from(num_id));
            let np = params.len();
            conds.push(format!(
                r#"(i."id" = ${np} OR LOWER(i."hostname") LIKE ${lp} OR LOWER(i."name") LIKE ${lp} OR LOWER(COALESCE(i."privateIp", '')) LIKE ${lp} OR LOWER(COALESCE(ip."address", '')) LIKE ${lp} OR LOWER(u."username") LIKE ${lp} OR LOWER(u."email") LIKE ${lp})"#
            ));
        } else {
            conds.push(format!(
                r#"(LOWER(i."hostname") LIKE ${lp} OR LOWER(i."name") LIKE ${lp} OR LOWER(COALESCE(i."privateIp", '')) LIKE ${lp} OR LOWER(COALESCE(ip."address", '')) LIKE ${lp} OR LOWER(u."username") LIKE ${lp} OR LOWER(u."email") LIKE ${lp})"#
            ));
        }
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let from_sql = r#"FROM "Instance" i INNER JOIN "User" u ON u."id" = i."userId" LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id""#;
    let total = st
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {from_sql} {where_sql}"#), &params)
        .await?
        .i64("cnt");
    params.push(Param::from(page_size));
    let lp = params.len();
    params.push(Param::from(offset));
    let op = params.len();
    let rows: Vec<InstanceRow> = st
        .db
        .query_all(
            &format!(r#"SELECT i.* {from_sql} {where_sql} ORDER BY i."id" DESC LIMIT ${lp} OFFSET ${op}"#),
            &params,
        )
        .await?
        .iter()
        .map(InstanceRow::from_row)
        .collect();
    let items = hydrate_instances_dto(&st, &rows, true).await?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn create_instance(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let user_id = obj.get("userId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let node_id = obj.get("nodeId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let plan_id = obj.get("planId").and_then(|v| v.as_i64()).map(|n| n as i32);
    let inst_type = obj
        .get("type")
        .and_then(|v| v.as_str())
        .filter(|x| INSTANCE_TYPES.contains(x))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
        .to_string();
    let image_id = obj.get("imageId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let hostname = obj
        .get("hostname")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    validate_hostname(&hostname)?;
    let password = obj
        .get("password")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| {
            validate_instance_password(s).map_err(AppError::bad_request)?;
            Ok::<String, AppError>(s.to_string())
        })
        .transpose()?;
    let ssh_keys: Vec<String> = obj
        .get("sshKeys")
        .map(crate::shared::parse_ssh_keys_value)
        .unwrap_or_default();
    validate_ssh_keys(&ssh_keys)?;

    let vm = crate::shared::is_vm_type(&inst_type);
    let plan = match plan_id {
        Some(id) => crate::services::models::find_plan_by_id(&st.db, id).await?,
        None => None,
    };
    let defaults = plan.as_ref().map(|p| (p.cpu, p.cpu_allowance, p.cpu_priority)).unwrap_or((1, None, None));
    let (cpu, cpu_allowance, cpu_priority) = parse_cpu_settings(obj, vm, defaults)?;
    let process_limit = obj.get("processLimit").and_then(|v| v.as_i64()).map(|n| n as i32);
    let memory = obj.get("memory").and_then(|v| v.as_i64()).unwrap_or(512).max(64) as i32;
    let swap = obj.get("swap").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, 65536) as i32;
    let disk = obj.get("disk").and_then(|v| v.as_i64()).unwrap_or(10).max(1) as i32;
    let disk_read = obj.get("diskRead").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let disk_write = obj.get("diskWrite").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let disk_read_iops = obj.get("diskReadIops").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let disk_write_iops = obj.get("diskWriteIops").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    assert_disk_limits(Some(disk_read), Some(disk_write), Some(disk_read_iops), Some(disk_write_iops))?;
    let bandwidth_in = obj.get("bandwidthIn").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let bandwidth_out = obj.get("bandwidthOut").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let inherited = plan.and_then(|p| p.resource_protection);
    let resource_protection = crate::services::protection::validate(
        obj.get("resourceProtection").or(inherited.as_ref()), crate::shared::is_vm_type(&inst_type), cpu, cpu_allowance,
        [disk_read, disk_write], [bandwidth_in, bandwidth_out],
    )?;
    let traffic = obj.get("traffic").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let traffic_mode = obj
        .get("trafficMode")
        .and_then(|v| v.as_str())
        .filter(|x| TRAFFIC_MODES.contains(x))
        .unwrap_or("OUT")
        .to_string();
    let over_limit_action = obj
        .get("overLimitAction")
        .and_then(|v| v.as_str())
        .filter(|x| OVER_LIMIT_ACTIONS.contains(x))
        .unwrap_or("THROTTLE")
        .to_string();
    let throttle_rate = obj.get("throttleRate").and_then(|v| v.as_i64()).unwrap_or(1).max(1) as i32;
    let traffic_reset_price = parse_opt_price(obj.get("trafficResetPrice"))?;
    let port_limit = obj.get("portLimit").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let site_limit = obj.get("siteLimit").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let snapshot_limit = obj.get("snapshotLimit").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let storage_pool = obj
        .get("storagePool")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let ipv6_count = obj.get("ipv6Count").and_then(|v| v.as_i64()).map(|n| n.clamp(0, 16) as i32);
    let privileged = obj.get("privileged").and_then(|v| v.as_bool()).unwrap_or(false);
    let nesting = obj.get("nesting").and_then(|v| v.as_bool()).unwrap_or(true);
    let billing_cycle = obj
        .get("billingCycle")
        .and_then(|v| v.as_str())
        .filter(|x| BILLING_CYCLES.contains(x))
        .unwrap_or("MONTHLY")
        .to_string();
    let price = parse_opt_price(obj.get("price"))?.unwrap_or(Decimal::ZERO);
    let expires_at: DateTime<Utc> = obj
        .get("expiresAt")
        .and_then(|v| v.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .filter(|&d| d > Utc::now())
        .ok_or_else(|| AppError::bad_request(t("adminCreate.expiresPast")))?;
    let auto_renew = obj.get("autoRenew").and_then(|v| v.as_bool()).unwrap_or(false);
    let remark = obj
        .get("remark")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(500).collect());
    let charge = obj.get("charge").and_then(|v| v.as_bool()).unwrap_or(false);

    let inst = admin_create_instance(
        &st,
        admin.id,
        AdminCreateInput {
            spec: InstanceSpec {
                hostname: hostname.clone(),
                user_id,
                plan_id,
                image_id: Some(image_id),
                r#type: inst_type,
                cpu,
                cpu_allowance,
                cpu_priority,
                process_limit,
                memory,
                swap,
                disk,
                disk_read,
                disk_write,
                disk_read_iops,
                disk_write_iops,
                resource_protection,
                bandwidth_in,
                bandwidth_out,
                traffic,
                traffic_mode,
                over_limit_action,
                throttle_rate,
                traffic_reset_price,
                port_limit,
                site_limit,
                snapshot_limit,
                storage_pool,
                privileged,
                nesting,
                boot: None,
                billing_cycle,
                price,
                night_renew_price: None,
                expires_at,
                auto_renew,
                coupon_id: None,
                remark,
            },
            node_id,
            ipv6_count,
            password,
            ssh_keys,
            charge,
        },
    )
    .await?;
    let charged = if charge {
        format!(" charge={price}")
    } else {
        String::new()
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.instance_create",
        Some(&format!(
            "#{} {} user={user_id} node={node_id}{charged}",
            inst.id, inst.hostname
        )),
    )
    .await;
    Ok(Json(json!({ "instanceId": inst.id })))
}

async fn apply_instance_patch(
    st: &AppState,
    before: &InstanceRow,
    obj: &serde_json::Map<String, Value>,
) -> Result<(Option<Value>, Option<String>), AppError> {
    let hostname_in = obj.get("hostname").and_then(|v| v.as_str()).map(ToString::to_string);
    if let Some(ref hn) = hostname_in {
        validate_hostname(hn)?;
        if matches!(before.status.as_str(), "DELETED" | "DELETING") {
            return Err(AppError::bad_request(t("instance.deleted")));
        }
    }
    let disk = obj.get("disk").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.disk);
    if disk < before.disk {
        return Err(AppError::bad_request(t("instance.diskShrink")));
    }
    let (cpu, cpu_allowance, cpu_priority) = parse_cpu_settings(
        obj, crate::shared::is_vm_type(&before.r#type), (before.cpu, before.cpu_allowance, before.cpu_priority),
    )?;
    let process_limit = if obj.contains_key("processLimit") {
        obj.get("processLimit").and_then(|v| v.as_i64()).map(|n| n as i32)
    } else {
        before.process_limit
    };
    let memory = obj.get("memory").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.memory);
    let swap = obj.get("swap").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.swap);
    let disk_read = obj.get("diskRead").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.disk_read);
    let disk_write = obj.get("diskWrite").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.disk_write);
    let disk_read_iops = obj.get("diskReadIops").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.disk_read_iops);
    let disk_write_iops = obj.get("diskWriteIops").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.disk_write_iops);
    assert_disk_limits(Some(disk_read), Some(disk_write), Some(disk_read_iops), Some(disk_write_iops))?;
    let bandwidth_in = obj.get("bandwidthIn").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.bandwidth_in);
    let bandwidth_out = obj.get("bandwidthOut").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.bandwidth_out);
    let resource_protection = crate::services::protection::validate(
        obj.get("resourceProtection").or(before.resource_protection.as_ref()), crate::shared::is_vm_type(&before.r#type), cpu, cpu_allowance,
        [disk_read, disk_write], [bandwidth_in, bandwidth_out],
    )?;
    let traffic = obj.get("traffic").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.traffic);
    let traffic_mode = obj
        .get("trafficMode")
        .and_then(|v| v.as_str())
        .filter(|x| TRAFFIC_MODES.contains(x))
        .map(ToString::to_string)
        .unwrap_or_else(|| before.traffic_mode.clone());
    let over_limit_action = obj
        .get("overLimitAction")
        .and_then(|v| v.as_str())
        .filter(|x| OVER_LIMIT_ACTIONS.contains(x))
        .map(ToString::to_string)
        .unwrap_or_else(|| before.over_limit_action.clone());
    let throttle_rate = obj.get("throttleRate").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.throttle_rate);
    let traffic_reset_price = if obj.contains_key("trafficResetPrice") {
        parse_opt_price(obj.get("trafficResetPrice"))?
    } else {
        before.traffic_reset_price
    };
    let port_limit = obj.get("portLimit").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.port_limit);
    let site_limit = obj.get("siteLimit").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.site_limit);
    let snapshot_limit = obj.get("snapshotLimit").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(before.snapshot_limit);
    let expires_at = obj
        .get("expiresAt")
        .and_then(|v| v.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(before.expires_at);
    let price = if obj.contains_key("price") {
        parse_opt_price(obj.get("price"))?.unwrap_or(before.price)
    } else {
        before.price
    };
    let auto_renew = obj.get("autoRenew").and_then(|v| v.as_bool()).unwrap_or(before.auto_renew);
    let remark = if obj.contains_key("remark") {
        obj.get("remark")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(500).collect())
    } else {
        before.remark.clone()
    };
    let user_id = match obj.get("userId").and_then(|v| v.as_i64()).map(|n| n as i32) {
        Some(uid) => {
            find_user_by_id(&st.db, uid)
                .await?
                .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
            uid
        }
        None => before.user_id,
    };
    let hostname = hostname_in.clone().unwrap_or_else(|| before.hostname.clone());

    let owner_changed = user_id != before.user_id;
    let mut tx = st.db.begin().await?;
    tx.execute(
        r#"UPDATE "Instance" SET
            "hostname" = $1, "cpu" = $2, "cpuAllowance" = $3, "cpuPriority" = $4, "processLimit" = $5,
            "memory" = $6, "swap" = $7, "disk" = $8, "diskRead" = $9, "diskWrite" = $10,
            "diskReadIops" = $11, "diskWriteIops" = $12, "bandwidthIn" = $13, "bandwidthOut" = $14,
            "traffic" = $15, "trafficMode" = $16, "overLimitAction" = $17, "throttleRate" = $18,
            "trafficResetPrice" = $19, "portLimit" = $20, "siteLimit" = $21, "snapshotLimit" = $22,
            "expiresAt" = $23, "price" = $24, "autoRenew" = $25, "remark" = $26, "userId" = $27, "updatedAt" = $28,
            "resourceProtection" = $29
           WHERE "id" = $30"#,
        db_params![
            hostname,
            cpu,
            cpu_allowance,
            cpu_priority,
            process_limit,
            memory,
            swap,
            disk,
            disk_read,
            disk_write,
            disk_read_iops,
            disk_write_iops,
            bandwidth_in,
            bandwidth_out,
            traffic,
            traffic_mode,
            over_limit_action,
            throttle_rate,
            traffic_reset_price,
            port_limit,
            site_limit,
            snapshot_limit,
            expires_at,
            price,
            if owner_changed { false } else { auto_renew },
            remark,
            user_id,
            Utc::now(),
            resource_protection.clone(),
            before.id
        ],
    )
    .await?;
    if owner_changed {
        crate::services::invoices::cancel_instance_pending_invoices_tx(&mut tx, before.id).await?;
        crate::services::market::close_listings_tx(&mut tx, before.id, "transferred").await?;
    }
    tx.commit().await?;
    if owner_changed && before.vpc_id.is_some() {
        if let Ok(Some(node)) = find_node_by_id(&st.db, before.node_id).await {
            let _ = crate::services::vpc::detach_instance(st, before, &node).await;
        }
    }

    let cpu_base_changed = cpu != before.cpu || cpu_allowance != before.cpu_allowance;
    let cpu_changed = cpu_base_changed || cpu_priority != before.cpu_priority;
    let net_changed = bandwidth_in != before.bandwidth_in
        || bandwidth_out != before.bandwidth_out
        || throttle_rate != before.throttle_rate;
    let protection_changed = resource_protection != before.resource_protection;
    let disk_changed = disk_read != before.disk_read || disk_write != before.disk_write;
    if cpu_base_changed || net_changed || disk_changed || protection_changed {
        crate::services::protection::bump_node_version(&st.db, before.node_id).await;
    }
    let other_changed = memory != before.memory
        || swap != before.swap
        || disk != before.disk
        || disk_read != before.disk_read
        || disk_write != before.disk_write
        || disk_read_iops != before.disk_read_iops
        || disk_write_iops != before.disk_write_iops
        || net_changed;
    let old_cpu_limit = crate::services::spec::cpu_limit_value(before.cpu, before.cpu_allowance);
    let old_net_rate = crate::services::spec::base_nic_rate_mbs(before);
    let limits = (cpu_changed || other_changed).then(|| {
        json!({
            "cpuOnly": !other_changed,
            "updateCores": cpu != before.cpu,
            "cpuChanged": cpu_base_changed,
            "netChanged": net_changed,
            "oldDiskRates": [before.disk_read, before.disk_write],
            "oldCpuLimit": old_cpu_limit,
            "oldNetRate": old_net_rate,
        })
    });
    Ok((limits, hostname_in))
}

async fn patch_instance(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let before = find_instance_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&st.db, before.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let (limits, hostname_in) = apply_instance_patch(&st, &before, obj).await?;
    sync_instance_hostname(st.clone(), before.clone(), node, hostname_in);
    if let Some(payload) = limits.filter(|_| !matches!(before.status.as_str(), "CREATING" | "DELETED" | "DELETING")) {
        enqueue_task(
            &st,
            EnqueueOptions::new(id, "APPLY_LIMITS")
                .with_payload(payload)
                .with_user(Some(admin.id))
                .non_exclusive(),
        )
        .await?;
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.instance_update",
        Some(&format!("#{id} {raw}")),
    )
    .await;
    Ok(Json(load_instance_dto(&st, id, true).await?))
}

#[derive(Deserialize)]
struct RefundPreviewBody {
    ids: Vec<i32>,
}

async fn post_refund_preview(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Json(body): Json<RefundPreviewBody>,
) -> Result<Json<Value>, AppError> {
    if body.ids.is_empty() || body.ids.len() > 200 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let mut tot_rem = Decimal::ZERO;
    let mut tot_full = Decimal::ZERO;
    let mut tot_none = Decimal::ZERO;
    let mut items = Vec::new();
    for id in &body.ids {
        let Some(row) = st
            .db
            .query_opt(
                r#"SELECT i.*, u."username" AS "uName"
                   FROM "Instance" i INNER JOIN "User" u ON u."id" = i."userId"
                   WHERE i."id" = $1 AND i."status" <> 'DELETED'"#,
                db_params![*id],
            )
            .await?
        else {
            continue;
        };
        let inst = InstanceRow::from_row(&row);
        let uname = row.str("uName");
        let r = preview_refund_on_delete(&st, &inst).await?;
        let rem = *r.get("REMAINING").unwrap_or(&Decimal::ZERO);
        let full = *r.get("FULL").unwrap_or(&Decimal::ZERO);
        let none = *r.get("NONE").unwrap_or(&Decimal::ZERO);
        tot_rem += rem;
        tot_full += full;
        tot_none += none;
        items.push(json!({
            "id": inst.id,
            "hostname": inst.hostname,
            "username": uname,
            "refund": {
                "REMAINING": money_str(rem),
                "FULL": money_str(full),
                "NONE": money_str(none),
            },
        }));
    }
    Ok(Json(json!({
        "items": items,
        "total": {
            "REMAINING": money_str(tot_rem),
            "FULL": money_str(tot_full),
            "NONE": money_str(tot_none),
        },
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchBody {
    ids: Vec<i32>,
    action: String,
    #[serde(default)]
    target_node_id: Option<i32>,
    #[serde(default)]
    refund: Option<bool>,
    #[serde(default)]
    days: Option<i64>,
    #[serde(default)]
    config: Option<Value>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    email: Option<bool>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    refund_mode: Option<String>,
}

async fn post_batch(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<BatchBody>,
) -> Result<Json<Value>, AppError> {
    if body.ids.is_empty() || body.ids.len() > 200 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let note = body.note.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if body.action == "extend" && body.days.is_none_or(|d| !(1..=3650).contains(&d)) {
        return Err(AppError::bad_request(t("batch.daysRequired")));
    }
    if body.action == "config"
        && body
            .config
            .as_ref()
            .and_then(|v| v.as_object())
            .is_none_or(|m| m.is_empty())
    {
        return Err(AppError::bad_request(t("batch.configRequired")));
    }
    if body.action == "notify"
        && (body.title.as_deref().map(str::trim).unwrap_or("").is_empty()
            || body.content.as_deref().map(str::trim).unwrap_or("").is_empty())
    {
        return Err(AppError::bad_request(t("batch.messageRequired")));
    }
    let target = if body.action == "migrate" {
        Some(migration_target(&st, body.target_node_id).await?)
    } else {
        None
    };

    let mut instances = Vec::new();
    for &id in &body.ids {
        if let Some(inst) = find_instance_by_id(&st.db, id).await? {
            if let Some(node) = find_node_by_id(&st.db, inst.node_id).await? {
                instances.push((inst, node));
            }
        }
    }

    if body.action == "notify" {
        let send_email = body.email == Some(true);
        if send_email && !is_mail_configured(&st.settings.mail().await) {
            return Err(AppError::bad_request(t("batch.mailOff")));
        }
        let title = body.title.as_deref().unwrap_or("").trim();
        let content = body.content.as_deref().unwrap_or("").trim();
        let mut by_user: BTreeMap<i32, Vec<String>> = BTreeMap::new();
        for (inst, _) in &instances {
            by_user
                .entry(inst.user_id)
                .or_default()
                .push(inst.hostname.clone());
        }
        let now = Utc::now();
        for (&uid, hosts) in &by_user {
            let related = t_vars("batch.relatedInstances", &[("list", &hosts.join("、"))]);
            let full_content = format!("{content}\n\n{related}");
            st.db
                .execute(
                    r#"INSERT INTO "Message" ("userId", "title", "content", "createdAt") VALUES ($1, $2, $3, $4)"#,
                    db_params![uid, title, full_content, now],
                )
                .await?;
        }
        let mut mail_sent = 0usize;
        let mut mail_queued = 0usize;
        if send_email {
            let mut active_users: Vec<UserRow> = Vec::new();
            for &uid in by_user.keys() {
                if let Some(u) = find_user_by_id(&st.db, uid).await? {
                    if u.status == "ACTIVE" && !u.email.is_empty() {
                        active_users.push(u);
                    }
                }
            }
            let single = active_users.len() == 1;
            for u in active_users {
                let hosts = by_user.get(&u.id).cloned().unwrap_or_default();
                let loc = u
                    .locale
                    .as_deref()
                    .and_then(Locale::normalize)
                    .unwrap_or(Locale::ZhCn);
                let (subj, html) = run_with_locale(loc, false, async {
                    let related = t_vars("batch.relatedInstances", &[("list", &hosts.join("、"))]);
                    render_notice_mail(&st, &u, title, content, &related).await
                })
                .await;
                if single {
                    if send_mail(&st, &u.email, &subj, &html, None).await.unwrap_or(false) {
                        mail_sent += 1;
                    }
                } else {
                    queue_mail(&st, &u.email, &subj, &html).await;
                    mail_queued += 1;
                }
            }
        }
        log_activity(
            &st,
            Some(&ctx.0.ip),
            Some(admin.id),
            "admin.instance_batch_notify",
            Some(&format!(
                "{} users / {} instances{}: {title}",
                by_user.len(),
                instances.len(),
                if send_email { " +email" } else { "" }
            )),
        )
        .await;
        return Ok(Json(json!({
            "ok": instances.len(),
            "failed": [],
            "notified": {
                "users": by_user.len(),
                "mailSent": mail_sent,
                "mailQueued": mail_queued,
            },
        })));
    }

    let mut ok = 0usize;
    let mut failed = Vec::new();
    for (inst, node) in &instances {
        let res: Result<(), AppError> = async {
            match body.action.as_str() {
                "sync" => {
                    refresh_power_status(&st, inst, node).await;
                }
                "suspend" => {
                    if inst.status == "SUSPENDED" {
                        return Err(AppError::bad_request(t("instance.alreadySuspended")));
                    }
                    if inst.status == "DELETED" {
                        return Err(AppError::bad_request(t("instance.deleted")));
                    }
                    enqueue_task(
                        &st,
                        EnqueueOptions::new(inst.id, "SUSPEND")
                            .with_user(Some(admin.id))
                            .with_payload(json!({ "reason": "ADMIN", "note": note })),
                    )
                    .await?;
                }
                "unsuspend" => {
                    if inst.status != "SUSPENDED" {
                        return Err(AppError::bad_request(t("instance.notSuspended")));
                    }
                    enqueue_task(
                        &st,
                        EnqueueOptions::new(inst.id, "UNSUSPEND").with_user(Some(admin.id)),
                    )
                    .await?;
                }
                "delete" => {
                    if matches!(inst.status.as_str(), "DELETED" | "DELETING") {
                        return Err(AppError::bad_request(t("instance.deleted")));
                    }
                    enqueue_task(
                        &st,
                        EnqueueOptions::new(inst.id, "DELETE")
                            .with_user(Some(admin.id))
                            .with_payload(delete_payload(
                                body.refund,
                                body.refund_mode.as_deref(),
                                note,
                            ))
                            .non_exclusive(),
                    )
                    .await?;
                }
                "extend" => {
                    if inst.status == "DELETED" {
                        return Err(AppError::bad_request(t("instance.deleted")));
                    }
                    let now = Utc::now();
                    let base = if inst.expires_at > now { inst.expires_at } else { now };
                    let next = base + Duration::days(body.days.unwrap_or(1));
                    st.db
                        .execute(
                            r#"UPDATE "Instance" SET "expiresAt" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                            db_params![next, now, inst.id],
                        )
                        .await?;
                    if inst.status == "SUSPENDED" && inst.suspend_reason.as_deref() == Some("EXPIRED")
                    {
                        enqueue_task(
                            &st,
                            EnqueueOptions::new(inst.id, "UNSUSPEND").with_user(Some(admin.id)),
                        )
                        .await?;
                    }
                }
                "migrate" => {
                    let tnode = target.as_ref().unwrap();
                    assert_migratable(&st, inst, node, tnode).await?;
                    enqueue_task(
                        &st,
                        EnqueueOptions::new(inst.id, "MIGRATE")
                            .with_user(Some(admin.id))
                            .with_payload(json!({ "targetNodeId": tnode.id })),
                    )
                    .await?;
                }
                "config" => {
                    if inst.status == "DELETED" {
                        return Err(AppError::bad_request(t("instance.deleted")));
                    }
                    let cfg_obj = body.config.as_ref().and_then(|v| v.as_object()).unwrap();
                    let (limits, _) = apply_instance_patch(&st, inst, cfg_obj).await?;
                    if let Some(payload) = limits.filter(|_| !matches!(inst.status.as_str(), "CREATING" | "DELETING")) {
                        enqueue_task(
                            &st,
                            EnqueueOptions::new(inst.id, "APPLY_LIMITS")
                                .with_payload(payload)
                                .with_user(Some(admin.id))
                                .non_exclusive(),
                        )
                        .await?;
                    }
                }
                _ => return Err(AppError::bad_request(t("err.badRequest"))),
            }
            Ok(())
        }
        .await;
        match res {
            Ok(()) => ok += 1,
            Err(e) => failed.push(json!({ "id": inst.id, "hostname": inst.hostname, "message": e.message })),
        }
    }
    let ids_str: Vec<String> = body.ids.iter().map(|i| i.to_string()).collect();
    let mut extra_parts = Vec::new();
    if body.action == "delete" {
        if let Some(ref rm) = body.refund_mode {
            extra_parts.push(format!("refund={rm}"));
        }
    }
    if let Some(n) = note {
        extra_parts.push(n.to_string());
    }
    let detail = if extra_parts.is_empty() {
        format!("{ok}/{} {}", instances.len(), ids_str.join(","))
    } else {
        format!(
            "{ok}/{} {} {}",
            instances.len(),
            ids_str.join(","),
            extra_parts.join(" ")
        )
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        &format!("admin.instance_batch_{}", body.action),
        Some(&detail),
    )
    .await;
    Ok(Json(json!({ "ok": ok, "failed": failed })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionBody {
    action: String,
    #[serde(default)]
    refund: Option<bool>,
    #[serde(default)]
    target_node_id: Option<i32>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    refund_mode: Option<String>,
}

async fn post_action(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<ActionBody>,
) -> Result<Json<Value>, AppError> {
    let inst = find_instance_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&st.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let note = body.note.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if matches!(inst.status.as_str(), "DELETED" | "DELETING") {
        return Err(AppError::bad_request(t("instance.deleted")));
    }
    let mut task = None;
    match body.action.as_str() {
        "suspend" => {
            if inst.status == "SUSPENDED" {
                return Err(AppError::bad_request(t("instance.alreadySuspended")));
            }
            task = Some(
                enqueue_task(
                    &st,
                    EnqueueOptions::new(id, "SUSPEND")
                        .with_user(Some(admin.id))
                        .with_payload(json!({ "reason": "ADMIN", "note": note })),
                )
                .await?,
            );
        }
        "unsuspend" => {
            if inst.status != "SUSPENDED" {
                return Err(AppError::bad_request(t("instance.notSuspended")));
            }
            task = Some(
                enqueue_task(&st, EnqueueOptions::new(id, "UNSUSPEND").with_user(Some(admin.id)))
                    .await?,
            );
        }
        "reset_traffic" => {
            reset_traffic(&st, id, false).await?;
        }
        "retry_create" => {
            if inst.status != "ERROR" || inst.provisioned_at.is_some() {
                return Err(AppError::bad_request(t("instance.retryOnlyFailed")));
            }
            task = Some(
                enqueue_task(&st, EnqueueOptions::new(id, "CREATE").with_user(Some(admin.id)))
                    .await?,
            );
        }
        "apply_limits" => {
            task = Some(
                enqueue_task(&st, EnqueueOptions::new(id, "APPLY_LIMITS").with_user(Some(admin.id)))
                    .await?,
            );
        }
        "delete" => {
            if matches!(inst.status.as_str(), "DELETED" | "DELETING") {
                return Err(AppError::bad_request(t("instance.deleted")));
            }
            task = Some(
                enqueue_task(
                    &st,
                    EnqueueOptions::new(id, "DELETE")
                        .with_user(Some(admin.id))
                        .with_payload(delete_payload(
                            body.refund,
                            body.refund_mode.as_deref(),
                            note,
                        ))
                        .non_exclusive(),
                )
                .await?,
            );
        }
        "sync" => {
            refresh_power_status(&st, &inst, &node).await;
        }
        "migrate" => {
            let target = migration_target(&st, body.target_node_id).await?;
            assert_migratable(&st, &inst, &node, &target).await?;
            task = Some(
                enqueue_task(
                    &st,
                    EnqueueOptions::new(id, "MIGRATE")
                        .with_user(Some(admin.id))
                        .with_payload(json!({ "targetNodeId": target.id })),
                )
                .await?,
            );
        }
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    }
    let extra = if body.action == "migrate" {
        format!(" → node #{}", body.target_node_id.unwrap_or(0))
    } else if body.action == "delete" {
        body.refund_mode
            .as_deref()
            .map(|rm| format!(" refund={rm}"))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let note_s = note.map(|n| format!(" {n}")).unwrap_or_default();
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        &format!("admin.instance_{}", body.action),
        Some(&format!("#{id}{extra}{note_s}")),
    )
    .await;
    Ok(Json(json!({
        "task": task.as_ref().map(|tk| to_task(tk, None, None)),
    })))
}

#[derive(Deserialize)]
struct GuestKsmRequest {
    allow: bool,
}

// Store only in the PVE guest config. An absent allow-ksm uses PVE's default (on).
async fn guest_ksm(st: &AppState, id: i32, change: Option<bool>) -> Result<Value, AppError> {
    let inst = find_instance_by_id(&st.db, id).await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    if !crate::shared::is_vm_type(&inst.r#type) || inst.vmid.is_none()
        || !matches!(inst.status.as_str(), "RUNNING" | "STOPPED" | "SUSPENDED")
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if change.is_some() && crate::services::tasks::has_active_task(&st.db, id).await? {
        return Err(AppError::conflict(t("task.busy")));
    }
    let node = find_node_by_id(&st.db, inst.node_id).await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let pve = st.pve.get(&node.to_conn()).await;
    let rf = inst.pve_ref();
    let remote = pve.get_instance(&rf).await?;
    crate::services::spec::verify_pve_guest(&inst, &remote)?;
    let current = match remote.config.get("allow-ksm") {
        Some(v) => match crate::pve::types::value_to_string(v).as_str() {
            "1" | "true" | "on" => true,
            "0" | "false" | "off" => false,
            _ => return Err(AppError::conflict(t("err.badRequest"))),
        },
        None => true,
    };
    if let Some(allow) = change.filter(|value| *value != current) {
        let mut set = crate::pve::types::PveConfig::new();
        set.insert("allow-ksm".into(), json!(i32::from(allow)));
        if let Some(digest) = remote.config.get("digest") {
            set.insert("digest".into(), digest.clone());
        }
        pve.update_config(&rf, set, &[]).await?;
    }
    Ok(json!({"allow": change.unwrap_or(current)}))
}

async fn get_guest_ksm(
    State(st): State<AppState>, AdminUser(_): AdminUser, Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(guest_ksm(&st, id, None).await?))
}

async fn put_guest_ksm(
    State(st): State<AppState>, ctx: ReqCtx, AdminUser(admin): AdminUser,
    Path(id): Path<i32>, Json(body): Json<GuestKsmRequest>,
) -> Result<Json<Value>, AppError> {
    let result = st.kv.with_app_lock(&format!("task-enqueue:{id}"), 30_000,
        || guest_ksm(&st, id, Some(body.allow))).await?;
    log_activity(&st, Some(&ctx.0.ip), Some(admin.id), "admin.instance_ksm",
        Some(&format!("#{id} allow={}", body.allow))).await;
    Ok(Json(result))
}

async fn get_instance_protection(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let inst = find_instance_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&st.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    Ok(Json(
        crate::services::protection::get_instance_protection_detail(&st, &inst, &node).await?,
    ))
}

#[derive(Deserialize)]
struct ProtectionReleaseRequest {
    kind: String,
}

async fn post_instance_protection_release(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<ProtectionReleaseRequest>,
) -> Result<Json<Value>, AppError> {
    let inst = find_instance_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&st.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let res = crate::services::protection::request_manual_release(
        &st,
        &inst,
        &node,
        body.kind.trim(),
        admin.id,
    )
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.instance_protection_release",
        Some(&format!("#{id} kind={}", body.kind.trim())),
    )
    .await;
    Ok(Json(res))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/instances", get(list_instances).post(create_instance))
        .route("/api/admin/instances/refund-preview", post(post_refund_preview))
        .route("/api/admin/instances/batch", post(post_batch))
        .route(
            "/api/admin/instances/{id}",
            get(admin_get_one)
                .patch(patch_instance)
                .delete(admin_del_one),
        )
        .route("/api/admin/instances/{id}/actions", post(post_action))
        .route("/api/admin/instances/{id}/ksm", get(get_guest_ksm).put(put_guest_ksm))
        .route("/api/admin/instances/{id}/protection", get(get_instance_protection))
        .route("/api/admin/instances/{id}/protection/release", post(post_instance_protection_release))
        .merge(admin_detail_router())
}
