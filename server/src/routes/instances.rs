use std::collections::{HashMap, HashSet};

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::{generate_password, random_token};
use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{
    check_rate_limit, default_page, default_page_size, log_activity, normalize_page, AdminUser,
    ConsoleUser, ReqCtx,
};
use crate::pve::types::PveVncTicket;
use crate::routes::store::list_enabled_images;
use crate::services::agent::ipv4_check::check_ipv4;
use crate::services::billing::reinstall_cooldown_check;
use crate::services::egress::{instance_egress, set_instance_egress};
use crate::services::gateway::{
    assert_domain_available, check_domain_dns, normalize_domain, sync_sites_safe,
};
use crate::services::invoices::{
    create_renew_invoice, create_traffic_reset_invoice, invoice_to_json,
};
use crate::services::market::assert_not_listed;
use crate::services::metrics::{get_live_state, get_metric_series};
use crate::services::models::{
    find_image_by_id, find_instance_by_id, find_node_by_id, find_plan_by_id, find_product_by_id,
    find_user_by_id, CouponRow, ImageRow, InstanceRow, InstanceTransferRow, NodeRow, PlanRow,
    PortMappingRow, SiteBindingRow, SnapshotRow, TaskRow, UserRow, VolumeRow, VpcRow,
};
use crate::services::node_switch::{request_switch, switch_info, SwitchRequest};
use crate::services::operations::sync_instance_hostname;
use crate::services::portmap::{add_port_mapping, remove_port_mapping, PortMappingInput};
use crate::services::serializers::{
    to_admin_instance, to_instance, to_port_mapping, to_site, to_snapshot, to_task,
    InstanceRelations,
};
use crate::services::spec::swap_value;
use crate::services::tasks::{enqueue_task, has_active_task, EnqueueOptions};
use crate::services::transfer::{
    check_transfer, resolve_reinstall_image, transfer_instance, transfer_spec, TransferOptions,
};
use crate::services::volumes::{add_volume, remove_volume, to_volume_json};
use crate::shared::{
    is_nat_type, is_vm_type, iso, money_str, node_allows_image, validate_hostname,
    validate_instance_password, validate_ssh_keys,
};
use crate::state::AppState;
use crate::ws::terminal::{check_ws_origin, serve_terminal};

// ───────── Shared Hydration Helpers (also used by routes/admin/instances.rs) ─────────

pub async fn hydrate_instances_dto(
    state: &AppState,
    insts: &[InstanceRow],
    is_admin: bool,
) -> Result<Vec<Value>, AppError> {
    if insts.is_empty() {
        return Ok(Vec::new());
    }
    let inst_ids: HashSet<i32> = insts.iter().map(|i| i.id).collect();
    let node_ids: HashSet<i32> = insts.iter().map(|i| i.node_id).collect();
    let nodes: HashMap<i32, NodeRow> = state
        .db
        .query_all(r#"SELECT * FROM "Node""#, db_params![])
        .await?
        .iter()
        .map(NodeRow::from_row)
        .filter(|n| node_ids.contains(&n.id))
        .map(|n| (n.id, n))
        .collect();

    let plans: HashMap<i32, PlanRow> = state
        .db
        .query_all(r#"SELECT * FROM "Plan""#, db_params![])
        .await?
        .iter()
        .map(PlanRow::from_row)
        .map(|p| (p.id, p))
        .collect();

    let images: HashMap<i32, ImageRow> = state
        .db
        .query_all(r#"SELECT * FROM "Image""#, db_params![])
        .await?
        .iter()
        .map(ImageRow::from_row)
        .map(|i| (i.id, i))
        .collect();

    let ips: HashMap<i32, String> = state
        .db
        .query_all(
            r#"SELECT "instanceId", "address" FROM "IpAddress" WHERE "instanceId" IS NOT NULL"#,
            db_params![],
        )
        .await?
        .into_iter()
        .filter_map(|r| {
            let iid = r.opt_i32("instanceId")?;
            inst_ids.contains(&iid).then(|| (iid, r.str("address")))
        })
        .collect();

    let coupons: HashMap<i32, CouponRow> = state
        .db
        .query_all(r#"SELECT * FROM "Coupon""#, db_params![])
        .await?
        .iter()
        .map(CouponRow::from_row)
        .map(|c| (c.id, c))
        .collect();

    let vpcs: HashMap<i32, VpcRow> = state
        .db
        .query_all(r#"SELECT * FROM "Vpc""#, db_params![])
        .await?
        .iter()
        .map(VpcRow::from_row)
        .map(|v| (v.id, v))
        .collect();

    let listings: HashMap<i32, (i32, Decimal)> = state
        .db
        .query_all(
            r#"SELECT "id", "instanceId", "price" FROM "MarketListing" WHERE "status" = 'ACTIVE'"#,
            db_params![],
        )
        .await?
        .into_iter()
        .filter(|r| inst_ids.contains(&r.i32("instanceId")))
        .map(|r| (r.i32("instanceId"), (r.i32("id"), r.decimal("price"))))
        .collect();

    let active_tasks: HashMap<i32, TaskRow> = state
        .db
        .query_all(
            r#"SELECT * FROM "Task" WHERE "status" IN ('QUEUED', 'RUNNING') ORDER BY "id" DESC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(TaskRow::from_row)
        .filter_map(|t| {
            let iid = t.instance_id?;
            inst_ids.contains(&iid).then_some((iid, t))
        })
        .fold(HashMap::new(), |mut acc, (iid, t)| {
            acc.entry(iid).or_insert(t);
            acc
        });

    let users: HashMap<i32, (String, String)> = if is_admin {
        let uids: HashSet<i32> = insts.iter().map(|i| i.user_id).collect();
        state
            .db
            .query_all(r#"SELECT "id", "username", "email" FROM "User""#, db_params![])
            .await?
            .into_iter()
            .filter(|r| uids.contains(&r.i32("id")))
            .map(|r| (r.i32("id"), (r.str("username"), r.str("email"))))
            .collect()
    } else {
        HashMap::new()
    };

    let count_map = |rows: Vec<crate::db::DbRow>| -> HashMap<i32, i64> {
        rows.into_iter()
            .map(|r| (r.i32("instanceId"), r.i64("cnt")))
            .collect()
    };
    let port_counts = count_map(
        state
            .db
            .query_all(
                r#"SELECT "instanceId", COUNT(*) AS "cnt" FROM "PortMapping" GROUP BY "instanceId""#,
                db_params![],
            )
            .await?,
    );
    let site_counts = count_map(
        state
            .db
            .query_all(
                r#"SELECT "instanceId", COUNT(*) AS "cnt" FROM "SiteBinding" GROUP BY "instanceId""#,
                db_params![],
            )
            .await?,
    );
    let snap_counts = count_map(
        state
            .db
            .query_all(
                r#"SELECT "instanceId", COUNT(*) AS "cnt" FROM "Snapshot" GROUP BY "instanceId""#,
                db_params![],
            )
            .await?,
    );
    let vol_counts = count_map(
        state
            .db
            .query_all(
                r#"SELECT "instanceId", COUNT(*) AS "cnt" FROM "Volume" GROUP BY "instanceId""#,
                db_params![],
            )
            .await?,
    );

    let mut out = Vec::with_capacity(insts.len());
    for inst in insts {
        let Some(node) = nodes.get(&inst.node_id) else {
            continue;
        };
        let plan = inst
            .plan_id
            .and_then(|pid| plans.get(&pid))
            .map(|p| (p.id, p.name.as_str()));
        let image = inst
            .image_id
            .and_then(|iid| images.get(&iid))
            .map(|i| (i.id, i.name.as_str(), i.family.as_str()));
        let ip_address = ips.get(&inst.id).map(String::as_str);
        let coupon = inst.coupon_id.and_then(|cid| coupons.get(&cid)).map(|c| {
            (
                c.code.as_str(),
                c.name.as_deref(),
                c.r#type.as_str(),
                c.value,
                c.max_discount,
            )
        });
        let vpc = inst
            .vpc_id
            .and_then(|vid| vpcs.get(&vid))
            .map(|v| (v.id, v.name.as_str()));
        let market_listing = listings.get(&inst.id).copied();
        let active_task = active_tasks.get(&inst.id);
        let user = if is_admin {
            users
                .get(&inst.user_id)
                .map(|(un, em)| (inst.user_id, un.as_str(), em.as_str()))
        } else {
            None
        };
        let rel = InstanceRelations {
            node,
            plan,
            image,
            ip_address,
            coupon,
            vpc,
            market_listing,
            active_task,
            user,
            port_mappings_count: *port_counts.get(&inst.id).unwrap_or(&0),
            sites_count: *site_counts.get(&inst.id).unwrap_or(&0),
            snapshots_count: *snap_counts.get(&inst.id).unwrap_or(&0),
            volumes_count: *vol_counts.get(&inst.id).unwrap_or(&0),
        };
        out.push(if is_admin {
            to_admin_instance(inst, &rel)
        } else {
            to_instance(inst, &rel)
        });
    }
    Ok(out)
}

pub async fn load_instance_dto(state: &AppState, id: i32, is_admin: bool) -> Result<Value, AppError> {
    let inst = find_instance_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let mut list = hydrate_instances_dto(state, &[inst], is_admin).await?;
    list.pop()
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))
}

async fn load_inst_for(
    state: &AppState,
    user: &UserRow,
    id: i32,
) -> Result<(InstanceRow, NodeRow, bool), AppError> {
    let is_admin = user.role == "ADMIN";
    let inst = find_instance_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    if !is_admin && (inst.user_id != user.id || inst.status == "DELETED") {
        return Err(AppError::not_found(t("instance.notFound")));
    }
    let node = find_node_by_id(&state.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    Ok((inst, node, is_admin))
}

fn suspend_reason_label(reason: &str) -> String {
    match reason {
        "EXPIRED" => t("reason.expired"),
        "TRAFFIC" => t("reason.traffic"),
        "ADMIN" => t("reason.admin"),
        _ => t("reason.unknown"),
    }
}

fn assert_operable(inst: &InstanceRow, is_admin: bool) -> Result<(), AppError> {
    if matches!(inst.status.as_str(), "DELETED" | "DELETING") {
        return Err(AppError::bad_request(t("instance.deleted")));
    }
    if inst.status == "CREATING" {
        return Err(AppError::bad_request(t("instance.creating")));
    }
    if inst.status == "SUSPENDED" && !is_admin {
        let reason = inst
            .suspend_note
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                inst.suspend_reason
                    .as_deref()
                    .map(suspend_reason_label)
                    .unwrap_or_else(|| t("reason.unknown"))
            });
        return Err(AppError::forbidden(t_vars(
            "instance.suspended",
            &[("reason", &reason)],
        )));
    }
    if inst.status == "REINSTALLING" {
        return Err(AppError::bad_request(t("instance.reinstalling")));
    }
    if inst.status == "MIGRATING" {
        return Err(AppError::bad_request(t("instance.migrating")));
    }
    Ok(())
}

// ───────── User-only List & Cross-Instance Summaries ─────────

async fn list_user_instances(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows: Vec<InstanceRow> = st
        .db
        .query_all(
            r#"SELECT * FROM "Instance" WHERE "userId" = $1 AND "status" <> 'DELETED' ORDER BY "id" DESC LIMIT 500"#,
            db_params![user.id],
        )
        .await?
        .iter()
        .map(InstanceRow::from_row)
        .collect();
    Ok(Json(hydrate_instances_dto(&st, &rows, false).await?))
}

async fn list_user_transfers(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = st
        .db
        .query_all(
            r#"SELECT t.*, fu."username" AS "fromName", tu."username" AS "toName"
               FROM "InstanceTransfer" t
               INNER JOIN "User" fu ON fu."id" = t."fromUserId"
               INNER JOIN "User" tu ON tu."id" = t."toUserId"
               WHERE t."fromUserId" = $1 OR t."toUserId" = $1
               ORDER BY t."id" DESC LIMIT 200"#,
            db_params![user.id],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let tr = InstanceTransferRow::from_row(&r);
        let from_name = r.str("fromName");
        let to_name = r.str("toName");
        let direction = if tr.to_user_id == user.id { "IN" } else { "OUT" };
        let counterpart = if tr.by_admin {
            None
        } else if direction == "IN" {
            Some(from_name)
        } else {
            Some(to_name)
        };
        let inst = find_instance_by_id(&st.db, tr.instance_id).await?;
        let accessible = inst
            .as_ref()
            .is_some_and(|i| i.user_id == user.id && i.status != "DELETED");
        let spec = match tr.spec {
            Some(s) => s,
            None => {
                if let Some(ref i) = inst {
                    let node = find_node_by_id(&st.db, i.node_id).await?;
                    let img = match i.image_id {
                        Some(iid) => find_image_by_id(&st.db, iid).await?.map(|x| x.name),
                        None => None,
                    };
                    let (pn, prn) = match i.plan_id {
                        Some(pid) => match find_plan_by_id(&st.db, pid).await? {
                            Some(pl) => {
                                let pr = find_product_by_id(&st.db, pl.product_id)
                                    .await?
                                    .map(|p| p.name);
                                (Some(pl.name), pr)
                            }
                            None => (None, None),
                        },
                        None => (None, None),
                    };
                    if let Some(ref n) = node {
                        transfer_spec(i, n, img.as_deref(), prn.as_deref(), pn.as_deref())
                    } else {
                        json!({})
                    }
                } else {
                    json!({})
                }
            }
        };
        out.push(json!({
            "id": tr.id,
            "instanceId": tr.instance_id,
            "hostname": tr.hostname,
            "direction": direction,
            "counterpart": counterpart,
            "mode": tr.mode,
            "byAdmin": tr.by_admin,
            "accessible": accessible,
            "remark": tr.remark,
            "fee": if direction == "OUT" { money_str(tr.fee) } else { "0.00".to_string() },
            "spec": spec,
            "createdAt": iso(tr.created_at),
        }));
    }
    Ok(Json(out))
}

fn instance_ref_from_row(r: &crate::db::DbRow) -> Value {
    let ty = r.str("iType");
    let pub_ip = if is_nat_type(&ty) {
        Some(r.str("nPublicIp"))
    } else {
        r.opt_str("ipAddr")
    };
    json!({
        "id": r.i32("iId"),
        "name": r.str("iName"),
        "hostname": r.str("iHostname"),
        "type": ty,
        "status": r.str("iStatus"),
        "publicIp": pub_ip,
        "privateIp": r.opt_str("iPrivateIp"),
    })
}

async fn list_user_ports(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = st
        .db
        .query_all(
            r#"SELECT pm.*, i."id" AS "iId", i."name" AS "iName", i."hostname" AS "iHostname",
                      i."type" AS "iType", i."status" AS "iStatus", i."privateIp" AS "iPrivateIp",
                      n."publicIp" AS "nPublicIp", ip."address" AS "ipAddr"
               FROM "PortMapping" pm
               INNER JOIN "Instance" i ON i."id" = pm."instanceId"
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id"
               WHERE i."userId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING')
               ORDER BY pm."instanceId" DESC, pm."system" DESC, pm."id" ASC
               LIMIT 1000"#,
            db_params![user.id],
        )
        .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = to_port_mapping(&PortMappingRow::from_row(r));
            if let Some(m) = v.as_object_mut() {
                m.insert("instance".to_string(), instance_ref_from_row(r));
            }
            v
        })
        .collect();
    Ok(Json(out))
}

async fn list_user_sites(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = st
        .db
        .query_all(
            r#"SELECT s.*, i."id" AS "iId", i."name" AS "iName", i."hostname" AS "iHostname",
                      i."type" AS "iType", i."status" AS "iStatus", i."privateIp" AS "iPrivateIp",
                      n."publicIp" AS "nPublicIp", ip."address" AS "ipAddr"
               FROM "SiteBinding" s
               INNER JOIN "Instance" i ON i."id" = s."instanceId"
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id"
               WHERE i."userId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING')
               ORDER BY s."id" DESC LIMIT 1000"#,
            db_params![user.id],
        )
        .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = to_site(&SiteBindingRow::from_row(r));
            if let Some(m) = v.as_object_mut() {
                m.insert("instance".to_string(), instance_ref_from_row(r));
            }
            v
        })
        .collect();
    Ok(Json(out))
}

async fn list_user_snapshots(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = st
        .db
        .query_all(
            r#"SELECT s.*, i."id" AS "iId", i."name" AS "iName", i."hostname" AS "iHostname",
                      i."type" AS "iType", i."status" AS "iStatus", i."privateIp" AS "iPrivateIp",
                      n."publicIp" AS "nPublicIp", ip."address" AS "ipAddr"
               FROM "Snapshot" s
               INNER JOIN "Instance" i ON i."id" = s."instanceId"
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id"
               WHERE i."userId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING')
               ORDER BY s."id" DESC LIMIT 1000"#,
            db_params![user.id],
        )
        .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut v = to_snapshot(&SnapshotRow::from_row(r));
            if let Some(m) = v.as_object_mut() {
                m.insert("instance".to_string(), instance_ref_from_row(r));
            }
            v
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TasksQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn list_user_tasks(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(q): Query<TasksQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut params: Vec<Param> = vec![Param::from(user.id)];
    let mut conds = vec![r#"i."userId" = $1"#.to_string()];
    if let Some(s) = q.status.as_deref().filter(|s| !s.is_empty()) {
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"t."status" = ${}"#, params.len()));
    }
    if let Some(ty) = q.r#type.as_deref().filter(|s| !s.is_empty()) {
        params.push(Param::from(ty.to_string()));
        conds.push(format!(r#"t."type" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = params.len();
        conds.push(format!(
            r#"(LOWER(i."name") LIKE ${p} OR LOWER(i."hostname") LIKE ${p} OR LOWER(COALESCE(t."error", '')) LIKE ${p})"#
        ));
    }
    let where_sql = conds.join(" AND ");
    let from_sql = r#"FROM "Task" t INNER JOIN "Instance" i ON i."id" = t."instanceId" LEFT JOIN "User" u ON u."id" = t."userId""#;
    let total = st
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {from_sql} WHERE {where_sql}"#), &params)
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
                r#"SELECT t.*, i."name" AS "instName", u."username" AS "uName"
                   {from_sql} WHERE {where_sql}
                   ORDER BY t."id" DESC LIMIT ${lp} OFFSET ${op}"#
            ),
            &params,
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let task = TaskRow::from_row(&r);
            let iname = r.opt_str("instName");
            let un = r.opt_str("uName");
            let u_t = task.user_id.zip(un.as_deref());
            to_task(&task, iname.as_deref(), u_t)
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

// ───────── Shared Detail Implementations (called by both User & Admin routes) ─────────

async fn impl_get_one(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Value>, AppError> {
    let (_, _, is_admin) = load_inst_for(st, user, id).await?;
    Ok(Json(load_instance_dto(st, id, is_admin).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserPatchBody {
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default)]
    auto_renew: Option<bool>,
}

async fn user_patch_instance(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
    Json(body): Json<UserPatchBody>,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(&st, &user, id).await?;
    if body.hostname.is_some() && !is_admin {
        assert_not_listed(&st, id).await?;
    }
    if inst.status == "DELETED" {
        return Err(AppError::bad_request(t("instance.deleted")));
    }
    if let Some(ref hn) = body.hostname {
        validate_hostname(hn)?;
    }
    let next_hn = body.hostname.as_deref().unwrap_or(&inst.hostname);
    let next_ar = body.auto_renew.unwrap_or(inst.auto_renew);
    st.db
        .execute(
            r#"UPDATE "Instance" SET "hostname" = $1, "autoRenew" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
            db_params![next_hn, next_ar, Utc::now(), id],
        )
        .await?;
    sync_instance_hostname(st.clone(), inst, node, body.hostname.clone());
    let detail = json!({ "hostname": body.hostname, "autoRenew": body.auto_renew }).to_string();
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.update",
        Some(&format!("#{id} {detail}")),
    )
    .await;
    Ok(Json(load_instance_dto(&st, id, is_admin).await?))
}

#[derive(Deserialize)]
pub struct ConfirmBody {
    confirm: String,
}

async fn impl_delete(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: ConfirmBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    if body.confirm != inst.hostname {
        return Err(AppError::bad_request(t("instance.confirmMismatch")));
    }
    if matches!(inst.status.as_str(), "DELETED" | "DELETING") {
        return Err(AppError::bad_request(t("instance.deleted")));
    }
    enqueue_task(st, EnqueueOptions::new(id, "DELETE").with_user(Some(user.id))).await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.delete",
        Some(&format!("#{id} {}", inst.hostname)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SwapBody {
    enabled: bool,
}

async fn impl_swap(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: SwapBody,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    check_rate_limit(st, "inst-swap", &user.id.to_string(), 20, 60).await?;
    assert_operable(&inst, is_admin)?;
    if is_vm_type(&inst.r#type) || inst.swap <= 0 {
        return Err(AppError::bad_request(t("swap.unavailable")));
    }
    if inst.swap_enabled != body.enabled {
        let mut next = inst.clone();
        next.swap_enabled = body.enabled;
        let pve = st.pve.get(&node.to_conn()).await;
        let mut set = HashMap::new();
        set.insert(
            "swap".to_string(),
            json!(swap_value(&next.r#type, next.swap, next.swap_enabled).unwrap_or(0)),
        );
        pve.update_config(&inst.pve_ref(), set, &[]).await?;
        st.db
            .execute(
                r#"UPDATE "Instance" SET "swapEnabled" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                db_params![body.enabled, Utc::now(), id],
            )
            .await?;
        log_activity(
            st,
            Some(&ctx.0.ip),
            Some(user.id),
            "instance.swap",
            Some(&format!("#{id} {}", if body.enabled { "on" } else { "off" })),
        )
        .await;
    }
    Ok(Json(load_instance_dto(st, id, is_admin).await?))
}

async fn impl_get_egress(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Value>, AppError> {
    let (inst, node, _) = load_inst_for(st, user, id).await?;
    Ok(Json(instance_egress(st, &inst, &node).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetEgressBody {
    egress_id: Option<i32>,
}

async fn impl_put_egress(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: SetEgressBody,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    check_rate_limit(st, "inst-egress", &user.id.to_string(), 20, 60).await?;
    assert_operable(&inst, is_admin)?;
    set_instance_egress(st, &inst, &node, body.egress_id).await?;
    let label = body
        .egress_id
        .map(|x| x.to_string())
        .unwrap_or_else(|| "direct".to_string());
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.egress",
        Some(&format!("#{id} → {label}")),
    )
    .await;
    let fresh = find_instance_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    Ok(Json(instance_egress(st, &fresh, &node).await?))
}

async fn impl_get_switch_node(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Value>, AppError> {
    load_inst_for(st, user, id).await?;
    let info = switch_info(st, id).await?;
    Ok(Json(serde_json::to_value(info).map_err(AppError::internal)?))
}

#[derive(Deserialize, Default)]
struct FreshQuery {
    #[serde(default)]
    fresh: Option<String>,
}

async fn impl_check_switch_node(
    st: &AppState,
    user: &UserRow,
    id: i32,
    q: FreshQuery,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(st, "switch-check", &user.id.to_string(), 60, 60).await?;
    load_inst_for(st, user, id).await?;
    let res = check_ipv4(st, id, q.fresh.as_deref() == Some("1")).await?;
    Ok(Json(serde_json::to_value(res).map_err(AppError::internal)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwitchBody {
    target_node_id: i32,
    image_id: i32,
    #[serde(default)]
    password: Option<String>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_ssh_keys")]
    ssh_keys: Vec<String>,
}

async fn impl_post_switch_node(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: SwitchBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    check_rate_limit(st, "switch-post", &user.id.to_string(), 5, 60).await?;
    assert_operable(&inst, is_admin)?;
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
    let owner = if is_admin {
        find_user_by_id(&st.db, inst.user_id)
            .await?
            .ok_or_else(|| AppError::not_found(t("user.notFound")))?
    } else {
        user.clone()
    };
    let res = request_switch(
        st,
        &owner,
        id,
        SwitchRequest {
            target_node_id: body.target_node_id,
            image_id: body.image_id,
            password,
            ssh_keys: body.ssh_keys,
        },
    )
    .await?;
    let free = res.get("free").and_then(|v| v.as_bool()).unwrap_or(false);
    let fee = res.get("fee").and_then(|v| v.as_str()).unwrap_or("0.00");
    let detail = format!(
        "#{id} {} → node #{}{}",
        inst.hostname,
        body.target_node_id,
        if free {
            " free".to_string()
        } else {
            format!(" fee={fee}")
        }
    );
    log_activity(st, Some(&ctx.0.ip), Some(user.id), "instance.switch_node", Some(&detail)).await;
    Ok(Json(json!({
        "password": res.get("password"),
        "free": free,
        "fee": fee,
    })))
}

async fn impl_vnc_ticket(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    check_rate_limit(st, "vnc-ticket", &user.id.to_string(), 30, 60).await?;
    assert_operable(&inst, is_admin)?;
    if inst.status != "RUNNING" {
        return Err(AppError::bad_request(t("terminal.notRunning")));
    }
    if !is_vm_type(&inst.r#type) {
        return Err(AppError::bad_request(t("terminal.vgaVmOnly")));
    }
    let pve = st.pve.get(&node.to_conn()).await;
    let ticket = pve.create_vnc_ticket(&inst.pve_ref()).await?;
    let token = random_token(24);
    let raw = serde_json::to_string(&json!({
        "instanceId": inst.id,
        "userId": user.id,
        "ticket": ticket,
    }))
    .map_err(AppError::internal)?;
    st.kv
        .set_ex(&format!("vnc:ticket:{token}"), &raw, 45)
        .await
        .map_err(AppError::internal)?;
    Ok(Json(json!({
        "token": token,
        "password": ticket.password,
    })))
}

#[derive(Deserialize, Default)]
struct WsQuery {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}

async fn impl_ws_console(
    st: AppState,
    ctx: ReqCtx,
    headers: HeaderMap,
    user: UserRow,
    id: i32,
    q: WsQuery,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, AppError> {
    let vga = q.kind.as_deref() == Some("vga");
    if let Err(msg) = check_ws_origin(&headers, vga) {
        return Err(AppError::forbidden(msg));
    }
    let (inst, node, is_admin) = load_inst_for(&st, &user, id).await?;
    if !is_admin {
        assert_not_listed(&st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let cols = q.cols.unwrap_or(80).clamp(10, 500);
    let rows = q.rows.unwrap_or(24).clamp(5, 200);
    Ok(ws.on_upgrade(move |socket| async move {
        let opened = if inst.status != "RUNNING" {
            Ok(Err(t("terminal.notRunning")))
        } else if vga && !is_vm_type(&inst.r#type) {
            Ok(Err(t("terminal.vgaVmOnly")))
        } else {
            let mut ticket: Option<PveVncTicket> = None;
            if vga {
                if let Some(ref tok) = q.token {
                    let key = format!("vnc:ticket:{tok}");
                    if let Ok(Some(raw)) = st.kv.get(&key).await {
                        if st.kv.del_returning(&key).await.unwrap_or(0) > 0 {
                            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                                if v.get("instanceId").and_then(|x| x.as_i64()) == Some(inst.id as i64)
                                    && v.get("userId").and_then(|x| x.as_i64()) == Some(user.id as i64)
                                {
                                    ticket = v
                                        .get("ticket")
                                        .and_then(|t| serde_json::from_value(t.clone()).ok());
                                }
                            }
                        }
                    }
                }
            }
            if vga && ticket.is_none() {
                Ok(Err(t("terminal.forbiddenOrigin")))
            } else {
                let pve = st.pve.get(&node.to_conn()).await;
                match pve
                    .open_console(
                        &inst.pve_ref(),
                        if vga { "vga" } else { "console" },
                        cols,
                        rows,
                        ticket,
                    )
                    .await
                {
                    Ok(h) => {
                        log_activity(
                            &st,
                            Some(&ctx.0.ip),
                            Some(user.id),
                            "instance.console",
                            Some(&format!("#{id} {}", if vga { "vga" } else { "serial" })),
                        )
                        .await;
                        Ok(Ok(h))
                    }
                    Err(e) => Err(e.message),
                }
            }
        };
        serve_terminal(socket, opened, vga).await;
    }))
}

async fn impl_ws_terminal(
    st: AppState,
    ctx: ReqCtx,
    headers: HeaderMap,
    user: UserRow,
    id: i32,
    q: WsQuery,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, AppError> {
    if let Err(msg) = check_ws_origin(&headers, false) {
        return Err(AppError::forbidden(msg));
    }
    let (inst, node, is_admin) = load_inst_for(&st, &user, id).await?;
    if !is_admin {
        assert_not_listed(&st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let cols = q.cols.unwrap_or(80).clamp(10, 500);
    let rows = q.rows.unwrap_or(24).clamp(5, 200);
    Ok(ws.on_upgrade(move |socket| async move {
        let opened = if inst.status != "RUNNING" {
            Ok(Err(t("terminal.notRunning")))
        } else {
            let pve = st.pve.get(&node.to_conn()).await;
            match pve.open_terminal(&inst.pve_ref(), cols, rows).await {
                Ok(h) => {
                    log_activity(
                        &st,
                        Some(&ctx.0.ip),
                        Some(user.id),
                        "instance.terminal",
                        Some(&format!("#{id} {}", inst.hostname)),
                    )
                    .await;
                    Ok(Ok(h))
                }
                Err(e) => Err(e.message),
            }
        };
        serve_terminal(socket, opened, false).await;
    }))
}

async fn impl_get_state(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Value>, AppError> {
    let (inst, node, _) = load_inst_for(st, user, id).await?;
    if matches!(inst.status.as_str(), "CREATING" | "DELETING" | "DELETED") {
        return Err(AppError::conflict(t("instance.stateUnavailable")));
    }
    let live = get_live_state(st, &inst, &node).await?;
    if inst.status == "RUNNING" || inst.status == "STOPPED" {
        let actual = match live.get("status").and_then(|v| v.as_str()) {
            Some("Running") => Some("RUNNING"),
            Some("Stopped") => Some("STOPPED"),
            _ => None,
        };
        if let Some(act) = actual {
            if act != inst.status && !has_active_task(&st.db, inst.id).await? {
                let _ = st
                    .db
                    .execute(
                        r#"UPDATE "Instance" SET "status" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "status" = $4"#,
                        db_params![act, Utc::now(), inst.id, inst.status],
                    )
                    .await;
            }
        }
    }
    Ok(Json(live))
}

#[derive(Deserialize)]
struct MetricsQuery {
    #[serde(default = "default_60")]
    minutes: i64,
}
fn default_60() -> i64 {
    60
}

async fn impl_get_metrics(
    st: &AppState,
    user: &UserRow,
    id: i32,
    q: MetricsQuery,
) -> Result<Json<Value>, AppError> {
    load_inst_for(st, user, id).await?;
    let mins = q.minutes.clamp(5, 1440);
    let pts = get_metric_series(st, id, mins).await;
    Ok(Json(serde_json::to_value(pts).map_err(AppError::internal)?))
}

async fn impl_get_traffic(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    load_inst_for(st, user, id).await?;
    let since = (Utc::now() - Duration::days(30))
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    let rows = st
        .db
        .query_all(
            r#"SELECT "date", "rx", "tx" FROM "TrafficDaily" WHERE "instanceId" = $1 AND "date" >= $2 ORDER BY "date" ASC"#,
            db_params![id, since],
        )
        .await?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "date": r.datetime("date").format("%Y-%m-%d").to_string(),
                "rx": r.i64("rx"),
                "tx": r.i64("tx"),
            })
        })
        .collect();
    Ok(Json(out))
}

async fn impl_get_credentials(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
) -> Result<Json<Value>, AppError> {
    let (inst, node, _) = load_inst_for(st, user, id).await?;
    let nat = is_nat_type(&inst.r#type);
    let ipv6_only = nat && node.network_mode == "IPV6_ONLY";
    let ip = if ipv6_only {
        inst.public_ipv6
            .as_deref()
            .and_then(|raw| raw.split(',').map(str::trim).find(|s| !s.is_empty()))
            .map(ToString::to_string)
            .or_else(|| inst.ipv6.clone())
    } else if nat {
        (!node.public_ip.is_empty()).then_some(node.public_ip)
    } else {
        st.db
            .query_opt(
                r#"SELECT "address" FROM "IpAddress" WHERE "instanceId" = $1"#,
                db_params![id],
            )
            .await?
            .map(|r| r.str("address"))
    };
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.credentials",
        Some(&format!("#{id}")),
    )
    .await;
    let password = inst
        .root_password
        .as_deref()
        .and_then(|enc| st.crypto.decrypt(enc).ok());
    Ok(Json(json!({
        "username": "root",
        "password": password,
        "host": ip,
        "port": if nat && !ipv6_only { inst.ssh_port.unwrap_or(22) } else { 22 },
    })))
}

async fn impl_get_tasks(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    load_inst_for(st, user, id).await?;
    let rows = st
        .db
        .query_all(
            r#"SELECT t.*, u."username" AS "uName"
               FROM "Task" t
               LEFT JOIN "User" u ON u."id" = t."userId"
               WHERE t."instanceId" = $1
               ORDER BY t."id" DESC LIMIT 50"#,
            db_params![id],
        )
        .await?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let task = TaskRow::from_row(&r);
            let un = r.opt_str("uName");
            let u_t = task.user_id.zip(un.as_deref());
            to_task(&task, None, u_t)
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct PowerBody {
    action: String,
}

async fn impl_power(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: PowerBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    let task_type = match body.action.as_str() {
        "start" => "START",
        "stop" => "STOP",
        "restart" => "RESTART",
        "force_stop" => "FORCE_STOP",
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    };
    assert_operable(&inst, is_admin)?;
    if inst.status == "SUSPENDED" {
        return Err(AppError::bad_request(t("instance.unsuspendFirst")));
    }
    let task = enqueue_task(st, EnqueueOptions::new(id, task_type).with_user(Some(user.id))).await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        &format!("instance.{}", body.action),
        Some(&format!("#{id}")),
    )
    .await;
    Ok(Json(to_task(&task, None, None)))
}

async fn impl_get_images(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    let (inst, node, _) = load_inst_for(st, user, id).await?;
    let images = list_enabled_images(st).await?;
    let vm = is_vm_type(&inst.r#type);
    let filtered: Vec<Value> = images
        .into_iter()
        .filter(|img| {
            let ok_type = if vm {
                img.get("forVm").and_then(|v| v.as_bool()) == Some(true)
            } else {
                img.get("forContainer").and_then(|v| v.as_bool()) == Some(true)
            };
            let iid = img.get("id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let arch = img.get("arch").and_then(|v| v.as_str()).unwrap_or("x86_64");
            ok_type && node_allows_image(node.image_ids.as_ref(), node.arch.as_deref(), iid, arch)
        })
        .collect();
    Ok(Json(filtered))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReinstallBody {
    image_id: i32,
    #[serde(default)]
    password: Option<String>,
    #[serde(default, deserialize_with = "crate::shared::deserialize_ssh_keys")]
    ssh_keys: Vec<String>,
}

async fn impl_reinstall(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: ReinstallBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    if inst.status != "ERROR" || !is_admin {
        assert_operable(&inst, is_admin)?;
    }
    if !is_admin {
        reinstall_cooldown_check(st, &inst).await?;
    }
    let pw = match body.password.as_deref().filter(|s| !s.is_empty()) {
        Some(p) => {
            validate_instance_password(p).map_err(AppError::bad_request)?;
            p.to_string()
        }
        None => generate_password(16),
    };
    validate_ssh_keys(&body.ssh_keys)?;
    let image = resolve_reinstall_image(st, &inst, body.image_id).await?;
    let pw_enc = st.crypto.encrypt(&pw).map_err(AppError::internal)?;
    let task = enqueue_task(
        st,
        EnqueueOptions::new(id, "REINSTALL")
            .with_user(Some(user.id))
            .with_payload(json!({
                "imageId": image.id,
                "password": pw_enc,
                "sshKeys": body.ssh_keys,
            })),
    )
    .await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.reinstall",
        Some(&format!("#{id} → {}", image.name)),
    )
    .await;
    Ok(Json(json!({
        "task": to_task(&task, None, None),
        "password": pw,
    })))
}

#[derive(Deserialize, Default)]
struct TargetQuery {
    #[serde(default)]
    target: Option<String>,
}

async fn impl_transfer_check(
    st: &AppState,
    user: &UserRow,
    id: i32,
    q: TargetQuery,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(st, "transfer-check", &user.id.to_string(), 60, 60).await?;
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    Ok(Json(
        check_transfer(st, &inst, &node, q.target.as_deref(), is_admin).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransferBody {
    target: String,
    mode: String,
    #[serde(default)]
    image_id: Option<i32>,
    #[serde(default)]
    remark: Option<String>,
    confirm: String,
}

async fn impl_transfer(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: TransferBody,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    let target = body.target.trim();
    if target.is_empty() || target.len() > 128 {
        return Err(AppError::bad_request(t("transfer.targetRequired")));
    }
    if !matches!(body.mode.as_str(), "KEEP" | "REINSTALL") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if body.remark.as_deref().is_some_and(|r| r.chars().count() > 200) {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    if body.confirm != inst.hostname {
        return Err(AppError::bad_request(t("instance.confirmMismatch")));
    }
    assert_operable(&inst, is_admin)?;
    let recipient = transfer_instance(
        st,
        &inst,
        &node,
        TransferOptions {
            actor_id: user.id,
            by_admin: is_admin,
            target,
            mode: &body.mode,
            image_id: body.image_id,
            remark: body.remark.as_deref(),
            market: false,
        },
    )
    .await?;
    let detail = format!("#{id} {} {}", inst.hostname, body.mode);
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.transfer_out",
        Some(&format!("{detail} → {}", recipient.username)),
    )
    .await;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(recipient.id),
        "instance.transfer_in",
        Some(&format!(
            "{detail} ← {}",
            if is_admin { "admin" } else { &user.username }
        )),
    )
    .await;
    Ok(Json(json!({
        "ok": true,
        "target": { "id": recipient.id, "username": recipient.username },
    })))
}

async fn user_reset_traffic(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "reset-traffic", &user.id.to_string(), 10, 60).await?;
    let (inst, _, _) = load_inst_for(&st, &user, id).await?;
    if inst.user_id != user.id {
        return Err(AppError::forbidden(t("instance.notFound")));
    }
    assert_not_listed(&st, id).await?;
    let meta = create_traffic_reset_invoice(&st, user.id, id).await?;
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

#[derive(Deserialize, Default)]
struct ResetPasswordBody {
    #[serde(default)]
    password: Option<String>,
}

async fn impl_reset_password(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: ResetPasswordBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    if inst.status != "RUNNING" {
        return Err(AppError::bad_request(t("instance.mustBeRunning")));
    }
    let pw = match body.password.as_deref().filter(|s| !s.is_empty()) {
        Some(p) => {
            validate_instance_password(p).map_err(AppError::bad_request)?;
            p.to_string()
        }
        None => generate_password(16),
    };
    let pw_enc = st.crypto.encrypt(&pw).map_err(AppError::internal)?;
    let task = enqueue_task(
        st,
        EnqueueOptions::new(id, "RESET_PASSWORD")
            .with_user(Some(user.id))
            .with_payload(json!({ "password": pw_enc })),
    )
    .await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.reset_password",
        Some(&format!("#{id}")),
    )
    .await;
    Ok(Json(json!({
        "task": to_task(&task, None, None),
        "password": pw,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewBody {
    #[serde(default = "default_one")]
    periods: i32,
    #[serde(default)]
    coupon_code: Option<String>,
}
fn default_one() -> i32 {
    1
}

async fn user_renew(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
    Json(body): Json<RenewBody>,
) -> Result<Json<Value>, AppError> {
    load_inst_for(&st, &user, id).await?;
    let periods = body.periods.clamp(1, 36);
    let code = body
        .coupon_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let meta = create_renew_invoice(&st, user.id, id, periods, code).await?;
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

// ───────── Ports ─────────

async fn impl_list_ports(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    load_inst_for(st, user, id).await?;
    let rows: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "PortMapping" WHERE "instanceId" = $1 ORDER BY "system" DESC, "id" ASC"#,
            db_params![id],
        )
        .await?
        .iter()
        .map(PortMappingRow::from_row)
        .map(|m| to_port_mapping(&m))
        .collect();
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddPortBody {
    #[serde(default = "default_tcp_udp")]
    protocol: String,
    private_port: i32,
    #[serde(default)]
    public_port: Option<i32>,
    #[serde(default)]
    description: Option<String>,
}
fn default_tcp_udp() -> String {
    "TCP_UDP".to_string()
}

async fn impl_add_port(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: AddPortBody,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    if !matches!(body.protocol.as_str(), "TCP" | "UDP" | "TCP_UDP") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !(1..=65535).contains(&body.private_port) {
        return Err(AppError::bad_request(t("v.portRange")));
    }
    if let Some(pp) = body.public_port {
        if !(1..=65535).contains(&pp) {
            return Err(AppError::bad_request(t("v.portRange")));
        }
    }
    let mapping = add_port_mapping(
        st,
        &inst,
        &node,
        PortMappingInput {
            protocol: body.protocol,
            private_port: body.private_port,
            public_port: body.public_port,
            description: body.description.map(|s| s.trim().chars().take(64).collect()),
        },
        false,
    )
    .await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.port_add",
        Some(&format!(
            "#{id} {} → {}/{}",
            mapping.public_port, mapping.private_port, mapping.protocol
        )),
    )
    .await;
    Ok(Json(to_port_mapping(&mapping)))
}

#[derive(Deserialize)]
struct PatchPortBody {
    description: Option<String>,
}

async fn impl_patch_port(
    st: &AppState,
    user: &UserRow,
    id: i32,
    mid: i32,
    body: PatchPortBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    st.db
        .query_opt(
            r#"SELECT "id" FROM "PortMapping" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![mid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("port.notFound")))?;
    let desc = body
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let updated = st
        .db
        .query_one(
            r#"UPDATE "PortMapping" SET "description" = $1 WHERE "id" = $2 RETURNING *"#,
            db_params![desc, mid],
        )
        .await?;
    Ok(Json(to_port_mapping(&PortMappingRow::from_row(&updated))))
}

async fn impl_delete_port(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    mid: i32,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let row = st
        .db
        .query_opt(
            r#"SELECT * FROM "PortMapping" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![mid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("port.notFound")))?;
    let mapping = PortMappingRow::from_row(&row);
    remove_port_mapping(st, &inst, &mapping, is_admin).await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.port_remove",
        Some(&format!("#{id} {}", mapping.public_port)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Sites ─────────

async fn impl_list_sites(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    load_inst_for(st, user, id).await?;
    let rows: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "SiteBinding" WHERE "instanceId" = $1 ORDER BY "id" ASC"#,
            db_params![id],
        )
        .await?
        .iter()
        .map(SiteBindingRow::from_row)
        .map(|s| to_site(&s))
        .collect();
    Ok(Json(rows))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddSiteBody {
    domain: String,
    #[serde(default = "default_80")]
    target_port: i32,
    #[serde(default = "default_true")]
    https: bool,
}
fn default_80() -> i32 { 80 }
fn default_true() -> bool { true }

async fn impl_add_site(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: AddSiteBody,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    if !is_nat_type(&inst.r#type) {
        return Err(AppError::bad_request(t("site.ipv4Direct")));
    }
    if node.network_mode == "IPV6_ONLY" {
        return Err(AppError::bad_request(t("site.ipv6Only")));
    }
    if body.domain.trim().is_empty() {
        return Err(AppError::bad_request(t("v.domainRequired")));
    }
    if !(1..=65535).contains(&body.target_port) {
        return Err(AppError::bad_request(t("v.portRange")));
    }
    let domain = normalize_domain(&body.domain)?;
    let site_cfg = st.settings.site().await;
    if site_cfg.require_dns_check && !is_admin {
        check_domain_dns(&domain, &node.public_ip).await?;
    }
    let lock_key = format!("instance-sites:{id}");
    let sid = st
        .kv
        .with_app_lock(&lock_key, 15_000, || async {
            let count = st
                .db
                .query_one(
                    r#"SELECT COUNT(*) AS "cnt" FROM "SiteBinding" WHERE "instanceId" = $1"#,
                    db_params![id],
                )
                .await?
                .i64("cnt");
            if count >= inst.site_limit as i64 {
                return Err(AppError::bad_request(t_vars(
                    "site.limit",
                    &[("limit", &inst.site_limit.to_string())],
                )));
            }
            assert_domain_available(st, &domain, None, None).await?;
            let now = Utc::now();
            let created = st
                .db
                .query_one(
                    r#"INSERT INTO "SiteBinding" ("instanceId", "domain", "targetPort", "https", "status", "createdAt", "updatedAt")
                       VALUES ($1, $2, $3, $4, 'PENDING', $5, $6)
                       RETURNING *"#,
                    db_params![id, domain.clone(), body.target_port, body.https, now, now],
                )
                .await
                .map_err(|e| {
                    let msg = e.to_string();
                    if msg.contains("UNIQUE") || msg.contains("duplicate key") || msg.contains("23505") {
                        AppError::conflict(t("site.domainTaken"))
                    } else {
                        AppError::from(e)
                    }
                })?;
            Ok(created.i32("id"))
        })
        .await?;
    sync_sites_safe(st, inst.node_id).await;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.site_add",
        Some(&format!("#{id} {domain}")),
    )
    .await;
    let fresh = st
        .db
        .query_one(r#"SELECT * FROM "SiteBinding" WHERE "id" = $1"#, db_params![sid])
        .await?;
    Ok(Json(to_site(&SiteBindingRow::from_row(&fresh))))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchSiteBody {
    #[serde(default)]
    target_port: Option<i32>,
    #[serde(default)]
    https: Option<bool>,
}

async fn impl_patch_site(
    st: &AppState,
    user: &UserRow,
    id: i32,
    sid: i32,
    body: PatchSiteBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let row = st
        .db
        .query_opt(
            r#"SELECT * FROM "SiteBinding" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![sid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    let cur = SiteBindingRow::from_row(&row);
    let tp = body.target_port.unwrap_or(cur.target_port);
    if !(1..=65535).contains(&tp) {
        return Err(AppError::bad_request(t("v.portRange")));
    }
    let https = body.https.unwrap_or(cur.https);
    st.db
        .execute(
            r#"UPDATE "SiteBinding" SET "targetPort" = $1, "https" = $2, "status" = 'PENDING', "updatedAt" = $3 WHERE "id" = $4"#,
            db_params![tp, https, Utc::now(), sid],
        )
        .await?;
    sync_sites_safe(st, inst.node_id).await;
    let fresh = st
        .db
        .query_one(r#"SELECT * FROM "SiteBinding" WHERE "id" = $1"#, db_params![sid])
        .await?;
    Ok(Json(to_site(&SiteBindingRow::from_row(&fresh))))
}

async fn impl_delete_site(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    sid: i32,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    let row = st
        .db
        .query_opt(
            r#"SELECT * FROM "SiteBinding" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![sid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    let site = SiteBindingRow::from_row(&row);
    st.db
        .execute(r#"DELETE FROM "SiteBinding" WHERE "id" = $1"#, db_params![sid])
        .await?;
    sync_sites_safe(st, inst.node_id).await;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.site_remove",
        Some(&format!("#{id} {}", site.domain)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Volumes ─────────

async fn impl_list_volumes(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    load_inst_for(st, user, id).await?;
    let rows: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "Volume" WHERE "instanceId" = $1 ORDER BY "id" ASC"#,
            db_params![id],
        )
        .await?
        .iter()
        .map(VolumeRow::from_row)
        .map(|v| to_volume_json(&v))
        .collect();
    Ok(Json(rows))
}

#[derive(Deserialize)]
struct AddVolumeBody {
    pool: String,
    size: i32,
    #[serde(default)]
    path: Option<String>,
}

async fn impl_add_volume(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: AddVolumeBody,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        return Err(AppError::forbidden(t("err.forbidden")));
    }
    if body.pool.trim().is_empty() || !(1..=16384).contains(&body.size) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let vol = add_volume(st, &inst, &node, body.pool.trim(), body.size, body.path.as_deref()).await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "admin.volume_add",
        Some(&format!("#{id} {}/{} {}GiB", vol.pool, vol.name, vol.size)),
    )
    .await;
    Ok(Json(to_volume_json(&vol)))
}

async fn impl_delete_volume(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    vid: i32,
) -> Result<Json<Value>, AppError> {
    let (inst, node, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        return Err(AppError::forbidden(t("err.forbidden")));
    }
    remove_volume(st, &inst, &node, vid).await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "admin.volume_remove",
        Some(&format!("#{id} volume {vid}")),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Snapshots ─────────

async fn impl_list_snapshots(st: &AppState, user: &UserRow, id: i32) -> Result<Json<Vec<Value>>, AppError> {
    load_inst_for(st, user, id).await?;
    let rows: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "Snapshot" WHERE "instanceId" = $1 ORDER BY "id" DESC"#,
            db_params![id],
        )
        .await?
        .iter()
        .map(SnapshotRow::from_row)
        .map(|s| to_snapshot(&s))
        .collect();
    Ok(Json(rows))
}

#[derive(Deserialize, Default)]
struct AddSnapshotBody {
    #[serde(default)]
    description: Option<String>,
}

async fn impl_add_snapshot(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: AddSnapshotBody,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let count = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Snapshot" WHERE "instanceId" = $1"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    if count >= inst.snapshot_limit as i64 {
        return Err(AppError::bad_request(t_vars(
            "snapshot.limit",
            &[("limit", &inst.snapshot_limit.to_string())],
        )));
    }
    let name = format!("snap-{}", Utc::now().format("%Y%m%d-%H%M%S"));
    let desc: String = body
        .description
        .as_deref()
        .unwrap_or("")
        .trim()
        .chars()
        .take(100)
        .collect();
    let task = enqueue_task(
        st,
        EnqueueOptions::new(id, "SNAPSHOT_CREATE")
            .with_user(Some(user.id))
            .with_payload(json!({ "name": name, "description": desc })),
    )
    .await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.snapshot_create",
        Some(&format!("#{id} {name}")),
    )
    .await;
    Ok(Json(to_task(&task, None, None)))
}

async fn impl_restore_snapshot(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    sid: i32,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let row = st
        .db
        .query_opt(
            r#"SELECT * FROM "Snapshot" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![sid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("snapshot.notFound")))?;
    let snap = SnapshotRow::from_row(&row);
    let task = enqueue_task(
        st,
        EnqueueOptions::new(id, "SNAPSHOT_RESTORE")
            .with_user(Some(user.id))
            .with_payload(json!({ "snapshotId": sid })),
    )
    .await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.snapshot_restore",
        Some(&format!("#{id} {}", snap.name)),
    )
    .await;
    Ok(Json(to_task(&task, None, None)))
}

async fn impl_delete_snapshot(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    sid: i32,
) -> Result<Json<Value>, AppError> {
    let (inst, _, is_admin) = load_inst_for(st, user, id).await?;
    if !is_admin {
        assert_not_listed(st, id).await?;
    }
    assert_operable(&inst, is_admin)?;
    let row = st
        .db
        .query_opt(
            r#"SELECT * FROM "Snapshot" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![sid, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("snapshot.notFound")))?;
    let snap = SnapshotRow::from_row(&row);
    let task = enqueue_task(
        st,
        EnqueueOptions::new(id, "SNAPSHOT_DELETE")
            .with_user(Some(user.id))
            .with_payload(json!({ "snapshotId": sid })),
    )
    .await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "instance.snapshot_delete",
        Some(&format!("#{id} {}", snap.name)),
    )
    .await;
    Ok(Json(to_task(&task, None, None)))
}

// ───────── Scoped Route Builders (ConsoleUser for /api/instances, AdminUser for /api/admin/instances) ─────────

macro_rules! scoped_handlers {
    ($mod_name:ident, $guard:ident) => {
        mod $mod_name {
            use super::*;

            pub async fn get_one(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
                impl_get_one(&st, &u, id).await
            }
            pub async fn del_one(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<ConfirmBody>) -> Result<Json<Value>, AppError> {
                impl_delete(&st, &ctx, &u, id, b).await
            }
            pub async fn swap(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<SwapBody>) -> Result<Json<Value>, AppError> {
                impl_swap(&st, &ctx, &u, id, b).await
            }
            pub async fn get_egress(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
                impl_get_egress(&st, &u, id).await
            }
            pub async fn put_egress(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<SetEgressBody>) -> Result<Json<Value>, AppError> {
                impl_put_egress(&st, &ctx, &u, id, b).await
            }
            pub async fn get_switch(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
                impl_get_switch_node(&st, &u, id).await
            }
            pub async fn check_switch(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>, Query(q): Query<FreshQuery>) -> Result<Json<Value>, AppError> {
                impl_check_switch_node(&st, &u, id, q).await
            }
            pub async fn post_switch(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<SwitchBody>) -> Result<Json<Value>, AppError> {
                impl_post_switch_node(&st, &ctx, &u, id, b).await
            }
            pub async fn vnc(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
                impl_vnc_ticket(&st, &u, id).await
            }
            pub async fn console(State(st): State<AppState>, ctx: ReqCtx, headers: HeaderMap, $guard(u): $guard, Path(id): Path<i32>, Query(q): Query<WsQuery>, ws: WebSocketUpgrade) -> Result<impl IntoResponse, AppError> {
                impl_ws_console(st, ctx, headers, u, id, q, ws).await
            }
            pub async fn terminal(State(st): State<AppState>, ctx: ReqCtx, headers: HeaderMap, $guard(u): $guard, Path(id): Path<i32>, Query(q): Query<WsQuery>, ws: WebSocketUpgrade) -> Result<impl IntoResponse, AppError> {
                impl_ws_terminal(st, ctx, headers, u, id, q, ws).await
            }
            pub async fn state(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
                impl_get_state(&st, &u, id).await
            }
            pub async fn metrics(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>, Query(q): Query<MetricsQuery>) -> Result<Json<Value>, AppError> {
                impl_get_metrics(&st, &u, id, q).await
            }
            pub async fn traffic(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_get_traffic(&st, &u, id).await
            }
            pub async fn credentials(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
                impl_get_credentials(&st, &ctx, &u, id).await
            }
            pub async fn tasks(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_get_tasks(&st, &u, id).await
            }
            pub async fn power(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<PowerBody>) -> Result<Json<Value>, AppError> {
                impl_power(&st, &ctx, &u, id, b).await
            }
            pub async fn images(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_get_images(&st, &u, id).await
            }
            pub async fn reinstall(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<ReinstallBody>) -> Result<Json<Value>, AppError> {
                impl_reinstall(&st, &ctx, &u, id, b).await
            }
            pub async fn transfer_check(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>, Query(q): Query<TargetQuery>) -> Result<Json<Value>, AppError> {
                impl_transfer_check(&st, &u, id, q).await
            }
            pub async fn transfer(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<TransferBody>) -> Result<Json<Value>, AppError> {
                impl_transfer(&st, &ctx, &u, id, b).await
            }
            pub async fn reset_pw(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, b: Option<Json<ResetPasswordBody>>) -> Result<Json<Value>, AppError> {
                impl_reset_password(&st, &ctx, &u, id, b.map(|x| x.0).unwrap_or_default()).await
            }
            pub async fn list_ports(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_list_ports(&st, &u, id).await
            }
            pub async fn add_port(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<AddPortBody>) -> Result<Json<Value>, AppError> {
                impl_add_port(&st, &ctx, &u, id, b).await
            }
            pub async fn patch_port(State(st): State<AppState>, $guard(u): $guard, Path((id, mid)): Path<(i32, i32)>, Json(b): Json<PatchPortBody>) -> Result<Json<Value>, AppError> {
                impl_patch_port(&st, &u, id, mid, b).await
            }
            pub async fn del_port(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path((id, mid)): Path<(i32, i32)>) -> Result<Json<Value>, AppError> {
                impl_delete_port(&st, &ctx, &u, id, mid).await
            }
            pub async fn list_sites(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_list_sites(&st, &u, id).await
            }
            pub async fn add_site(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<AddSiteBody>) -> Result<Json<Value>, AppError> {
                impl_add_site(&st, &ctx, &u, id, b).await
            }
            pub async fn patch_site(State(st): State<AppState>, $guard(u): $guard, Path((id, sid)): Path<(i32, i32)>, Json(b): Json<PatchSiteBody>) -> Result<Json<Value>, AppError> {
                impl_patch_site(&st, &u, id, sid, b).await
            }
            pub async fn del_site(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path((id, sid)): Path<(i32, i32)>) -> Result<Json<Value>, AppError> {
                impl_delete_site(&st, &ctx, &u, id, sid).await
            }
            pub async fn list_vols(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_list_volumes(&st, &u, id).await
            }
            pub async fn add_vol(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, Json(b): Json<AddVolumeBody>) -> Result<Json<Value>, AppError> {
                impl_add_volume(&st, &ctx, &u, id, b).await
            }
            pub async fn del_vol(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path((id, vid)): Path<(i32, i32)>) -> Result<Json<Value>, AppError> {
                impl_delete_volume(&st, &ctx, &u, id, vid).await
            }
            pub async fn list_snaps(State(st): State<AppState>, $guard(u): $guard, Path(id): Path<i32>) -> Result<Json<Vec<Value>>, AppError> {
                impl_list_snapshots(&st, &u, id).await
            }
            pub async fn add_snap(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path(id): Path<i32>, b: Option<Json<AddSnapshotBody>>) -> Result<Json<Value>, AppError> {
                impl_add_snapshot(&st, &ctx, &u, id, b.map(|x| x.0).unwrap_or_default()).await
            }
            pub async fn restore_snap(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path((id, sid)): Path<(i32, i32)>) -> Result<Json<Value>, AppError> {
                impl_restore_snapshot(&st, &ctx, &u, id, sid).await
            }
            pub async fn del_snap(State(st): State<AppState>, ctx: ReqCtx, $guard(u): $guard, Path((id, sid)): Path<(i32, i32)>) -> Result<Json<Value>, AppError> {
                impl_delete_snapshot(&st, &ctx, &u, id, sid).await
            }

            pub fn detail_subroutes(prefix: &str) -> Router<AppState> {
                Router::new()
                    .route(&format!("{prefix}/{{id}}/swap"), post(swap))
                    .route(&format!("{prefix}/{{id}}/egress"), get(get_egress).put(put_egress))
                    .route(&format!("{prefix}/{{id}}/switch-node"), get(get_switch).post(post_switch))
                    .route(&format!("{prefix}/{{id}}/switch-node/check"), get(check_switch))
                    .route(&format!("{prefix}/{{id}}/console/vnc"), post(vnc))
                    .route(&format!("{prefix}/{{id}}/console"), get(console))
                    .route(&format!("{prefix}/{{id}}/terminal"), get(terminal))
                    .route(&format!("{prefix}/{{id}}/state"), get(state))
                    .route(&format!("{prefix}/{{id}}/metrics"), get(metrics))
                    .route(&format!("{prefix}/{{id}}/traffic"), get(traffic))
                    .route(&format!("{prefix}/{{id}}/credentials"), get(credentials))
                    .route(&format!("{prefix}/{{id}}/tasks"), get(tasks))
                    .route(&format!("{prefix}/{{id}}/power"), post(power))
                    .route(&format!("{prefix}/{{id}}/images"), get(images))
                    .route(&format!("{prefix}/{{id}}/reinstall"), post(reinstall))
                    .route(&format!("{prefix}/{{id}}/transfer/check"), get(transfer_check))
                    .route(&format!("{prefix}/{{id}}/transfer"), post(transfer))
                    .route(&format!("{prefix}/{{id}}/reset-password"), post(reset_pw))
                    .route(&format!("{prefix}/{{id}}/ports"), get(list_ports).post(add_port))
                    .route(&format!("{prefix}/{{id}}/ports/{{mid}}"), patch(patch_port).delete(del_port))
                    .route(&format!("{prefix}/{{id}}/sites"), get(list_sites).post(add_site))
                    .route(&format!("{prefix}/{{id}}/sites/{{sid}}"), patch(patch_site).delete(del_site))
                    .route(&format!("{prefix}/{{id}}/volumes"), get(list_vols).post(add_vol))
                    .route(&format!("{prefix}/{{id}}/volumes/{{vid}}"), delete(del_vol))
                    .route(&format!("{prefix}/{{id}}/snapshots"), get(list_snaps).post(add_snap))
                    .route(&format!("{prefix}/{{id}}/snapshots/{{sid}}/restore"), post(restore_snap))
                    .route(&format!("{prefix}/{{id}}/snapshots/{{sid}}"), delete(del_snap))
            }
        }
    };
}

scoped_handlers!(user_scope, ConsoleUser);
scoped_handlers!(admin_scope, AdminUser);

pub async fn admin_get_one(
    st: State<AppState>,
    u: AdminUser,
    id: Path<i32>,
) -> Result<Json<Value>, AppError> {
    admin_scope::get_one(st, u, id).await
}

pub async fn admin_del_one(
    st: State<AppState>,
    ctx: ReqCtx,
    u: AdminUser,
    id: Path<i32>,
    b: Json<ConfirmBody>,
) -> Result<Json<Value>, AppError> {
    admin_scope::del_one(st, ctx, u, id, b).await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/instances", get(list_user_instances))
        .route("/api/transfers", get(list_user_transfers))
        .route("/api/ports", get(list_user_ports))
        .route("/api/sites", get(list_user_sites))
        .route("/api/snapshots", get(list_user_snapshots))
        .route("/api/tasks", get(list_user_tasks))
        .route(
            "/api/instances/{id}",
            get(user_scope::get_one)
                .patch(user_patch_instance)
                .delete(user_scope::del_one),
        )
        .route("/api/instances/{id}/reset-traffic", post(user_reset_traffic))
        .route("/api/instances/{id}/renew", post(user_renew))
        .merge(user_scope::detail_subroutes("/api/instances"))
}

pub fn admin_detail_router() -> Router<AppState> {
    admin_scope::detail_subroutes("/api/admin/instances")
}
