use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{
    check_rate_limit, log_activity, AdminUser, ConsoleUser, ReqCtx,
};
use crate::services::models::{find_node_by_id, find_user_by_id, InstanceRow, NodeRow, VpcRow};
use crate::services::vpc::{attach_instance, create_vpc, delete_vpc, detach_instance, to_vpc_json};
use crate::state::AppState;

async fn load_vpc(state: &AppState, user_id: i32, id: i32) -> Result<(VpcRow, NodeRow), AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Vpc" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![id, user_id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("vpc.notFound")))?;
    let vpc = VpcRow::from_row(&row);
    let node = find_node_by_id(&state.db, vpc.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    Ok((vpc, node))
}

async fn vpc_dto(state: &AppState, id: i32) -> Result<Value, AppError> {
    let row = state
        .db
        .query_one(
            r#"SELECT v.*, n."region" AS "nRegion", n."country" AS "nCountry"
               FROM "Vpc" v
               INNER JOIN "Node" n ON n."id" = v."nodeId"
               WHERE v."id" = $1"#,
            db_params![id],
        )
        .await?;
    let vpc = VpcRow::from_row(&row);
    let region = row.str("nRegion");
    let country = row.str("nCountry");
    let members: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT "id", "name", "hostname", "vpcIp", "status" FROM "Instance"
               WHERE "vpcId" = $1 AND "status" NOT IN ('DELETED', 'DELETING')
               ORDER BY "id" ASC"#,
            db_params![id],
        )
        .await?
        .into_iter()
        .map(|r| {
            json!({
                "instanceId": r.i32("id"),
                "name": r.str("name"),
                "hostname": r.str("hostname"),
                "ip": r.opt_str("vpcIp").unwrap_or_default(),
                "status": r.str("status"),
            })
        })
        .collect();
    Ok(to_vpc_json(&vpc, &region, &country, members))
}

async fn list_vpcs_for(state: &AppState, user_id: i32) -> Result<Value, AppError> {
    let vpcs = state
        .db
        .query_all(
            r#"SELECT "id" FROM "Vpc" WHERE "userId" = $1 ORDER BY "id" ASC"#,
            db_params![user_id],
        )
        .await?;
    let mut items = Vec::with_capacity(vpcs.len());
    for r in vpcs {
        items.push(vpc_dto(state, r.i32("id")).await?);
    }
    let inst_rows = state
        .db
        .query_all(
            r#"SELECT i."id", i."name", i."hostname", i."vpcId", i."nodeId", n."region", n."country"
               FROM "Instance" i
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               WHERE i."userId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING')
               ORDER BY i."id" ASC"#,
            db_params![user_id],
        )
        .await?;
    let mut locs: BTreeMap<i32, (String, String, Vec<Value>)> = BTreeMap::new();
    for r in inst_rows {
        let nid = r.i32("nodeId");
        let entry = locs
            .entry(nid)
            .or_insert_with(|| (r.str("region"), r.str("country"), Vec::new()));
        entry.2.push(json!({
            "id": r.i32("id"),
            "name": r.str("name"),
            "hostname": r.str("hostname"),
            "vpcId": r.opt_i32("vpcId"),
        }));
    }
    let locations: Vec<Value> = locs
        .into_iter()
        .map(|(node_id, (region, country, instances))| {
            json!({
                "nodeId": node_id,
                "region": region,
                "country": country,
                "instances": instances,
            })
        })
        .collect();
    let site = state.settings.site().await;
    Ok(json!({
        "items": items,
        "locations": locations,
        "limit": site.vpc_limit,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateVpcBody {
    name: String,
    #[serde(default)]
    cidr: Option<String>,
    node_id: i32,
}

#[derive(Deserialize)]
struct RenameVpcBody {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachBody {
    instance_id: i32,
    #[serde(default)]
    ip: Option<String>,
}

fn validate_name(raw: &str) -> Result<String, AppError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(AppError::bad_request(t("vpc.nameRequired")));
    }
    if s.chars().count() > 32 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    Ok(s.to_string())
}

async fn log_vpc(
    state: &AppState,
    ip: &str,
    actor_id: i32,
    owner_id: i32,
    admin: bool,
    action: &str,
    detail: &str,
) {
    let act = if admin {
        format!("admin.{}", action.trim_start_matches("instance."))
    } else {
        action.to_string()
    };
    let det = if admin {
        format!("user #{owner_id} {detail}")
    } else {
        detail.to_string()
    };
    log_activity(state, Some(ip), Some(actor_id), &act, Some(&det)).await;
}

async fn do_create_vpc(
    state: &AppState,
    ctx: &ReqCtx,
    actor_id: i32,
    owner_id: i32,
    admin: bool,
    body: CreateVpcBody,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(state, "vpc-create", &actor_id.to_string(), 10, 60).await?;
    let name = validate_name(&body.name)?;
    if body.node_id <= 0 {
        return Err(AppError::bad_request(t("vpc.badLocation")));
    }
    let cidr = body.cidr.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let vpc = create_vpc(state, owner_id, &name, cidr, body.node_id, admin).await?;
    log_vpc(
        state,
        &ctx.0.ip,
        actor_id,
        owner_id,
        admin,
        "instance.vpc_create",
        &format!("{} {}", vpc.name, vpc.cidr),
    )
    .await;
    Ok(Json(vpc_dto(state, vpc.id).await?))
}

async fn do_rename_vpc(
    state: &AppState,
    owner_id: i32,
    id: i32,
    body: RenameVpcBody,
) -> Result<Json<Value>, AppError> {
    let name = validate_name(&body.name)?;
    load_vpc(state, owner_id, id).await?;
    state
        .db
        .execute(
            r#"UPDATE "Vpc" SET "name" = $1 WHERE "id" = $2"#,
            db_params![name, id],
        )
        .await?;
    Ok(Json(vpc_dto(state, id).await?))
}

async fn do_delete_vpc(
    state: &AppState,
    ctx: &ReqCtx,
    actor_id: i32,
    owner_id: i32,
    admin: bool,
    id: i32,
) -> Result<Json<Value>, AppError> {
    let (vpc, node) = load_vpc(state, owner_id, id).await?;
    delete_vpc(state, &vpc, &node).await?;
    log_vpc(
        state,
        &ctx.0.ip,
        actor_id,
        owner_id,
        admin,
        "instance.vpc_delete",
        &vpc.name,
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn do_attach(
    state: &AppState,
    ctx: &ReqCtx,
    actor_id: i32,
    owner_id: i32,
    admin: bool,
    id: i32,
    body: AttachBody,
) -> Result<Json<Value>, AppError> {
    let (vpc, node) = load_vpc(state, owner_id, id).await?;
    let inst_row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Instance" WHERE "id" = $1 AND "userId" = $2 AND "status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![body.instance_id, owner_id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let inst = InstanceRow::from_row(&inst_row);
    if !admin {
        crate::services::market::assert_not_listed(state, inst.id).await?;
    }
    let ip_opt = body.ip.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let (ip, configured) = attach_instance(state, &vpc, &inst, &node, ip_opt).await?;
    log_vpc(
        state,
        &ctx.0.ip,
        actor_id,
        owner_id,
        admin,
        "instance.vpc_attach",
        &format!("#{} → {} {ip}", inst.id, vpc.name),
    )
    .await;
    Ok(Json(json!({
        "ip": ip,
        "configured": configured,
        "vpc": vpc_dto(state, id).await?,
    })))
}

async fn do_detach(
    state: &AppState,
    ctx: &ReqCtx,
    actor_id: i32,
    owner_id: i32,
    admin: bool,
    id: i32,
    instance_id: i32,
) -> Result<Json<Value>, AppError> {
    let (_, node) = load_vpc(state, owner_id, id).await?;
    let inst_row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Instance" WHERE "id" = $1 AND "userId" = $2 AND "vpcId" = $3"#,
            db_params![instance_id, owner_id, id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("vpc.notMember")))?;
    let inst = InstanceRow::from_row(&inst_row);
    if !admin {
        crate::services::market::assert_not_listed(state, inst.id).await?;
    }
    if matches!(
        inst.status.as_str(),
        "CREATING" | "DELETING" | "DELETED" | "REINSTALLING" | "MIGRATING"
    ) {
        return Err(AppError::bad_request(t("vpc.instanceBusy")));
    }
    detach_instance(state, &inst, &node).await?;
    log_vpc(
        state,
        &ctx.0.ip,
        actor_id,
        owner_id,
        admin,
        "instance.vpc_detach",
        &format!("#{} ← {id}", inst.id),
    )
    .await;
    Ok(Json(vpc_dto(state, id).await?))
}

async fn ensure_owner(state: &AppState, uid: i32) -> Result<i32, AppError> {
    find_user_by_id(&state.db, uid)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    Ok(uid)
}

// ───────── User handlers ─────────

async fn user_list(State(st): State<AppState>, ConsoleUser(u): ConsoleUser) -> Result<Json<Value>, AppError> {
    Ok(Json(list_vpcs_for(&st, u.id).await?))
}

async fn user_create(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(u): ConsoleUser,
    Json(body): Json<CreateVpcBody>,
) -> Result<Json<Value>, AppError> {
    do_create_vpc(&st, &ctx, u.id, u.id, false, body).await
}

async fn user_rename(
    State(st): State<AppState>,
    ConsoleUser(u): ConsoleUser,
    Path(id): Path<i32>,
    Json(body): Json<RenameVpcBody>,
) -> Result<Json<Value>, AppError> {
    do_rename_vpc(&st, u.id, id, body).await
}

async fn user_delete(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(u): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    do_delete_vpc(&st, &ctx, u.id, u.id, false, id).await
}

async fn user_attach(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(u): ConsoleUser,
    Path(id): Path<i32>,
    Json(body): Json<AttachBody>,
) -> Result<Json<Value>, AppError> {
    do_attach(&st, &ctx, u.id, u.id, false, id, body).await
}

async fn user_detach(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(u): ConsoleUser,
    Path((id, instance_id)): Path<(i32, i32)>,
) -> Result<Json<Value>, AppError> {
    do_detach(&st, &ctx, u.id, u.id, false, id, instance_id).await
}

// ───────── Admin handlers ─────────

async fn admin_list(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(uid): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let owner = ensure_owner(&st, uid).await?;
    Ok(Json(list_vpcs_for(&st, owner).await?))
}

async fn admin_create(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(a): AdminUser,
    Path(uid): Path<i32>,
    Json(body): Json<CreateVpcBody>,
) -> Result<Json<Value>, AppError> {
    let owner = ensure_owner(&st, uid).await?;
    do_create_vpc(&st, &ctx, a.id, owner, true, body).await
}

async fn admin_rename(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path((uid, id)): Path<(i32, i32)>,
    Json(body): Json<RenameVpcBody>,
) -> Result<Json<Value>, AppError> {
    let owner = ensure_owner(&st, uid).await?;
    do_rename_vpc(&st, owner, id, body).await
}

async fn admin_delete(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(a): AdminUser,
    Path((uid, id)): Path<(i32, i32)>,
) -> Result<Json<Value>, AppError> {
    let owner = ensure_owner(&st, uid).await?;
    do_delete_vpc(&st, &ctx, a.id, owner, true, id).await
}

async fn admin_attach(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(a): AdminUser,
    Path((uid, id)): Path<(i32, i32)>,
    Json(body): Json<AttachBody>,
) -> Result<Json<Value>, AppError> {
    let owner = ensure_owner(&st, uid).await?;
    do_attach(&st, &ctx, a.id, owner, true, id, body).await
}

async fn admin_detach(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(a): AdminUser,
    Path((uid, id, instance_id)): Path<(i32, i32, i32)>,
) -> Result<Json<Value>, AppError> {
    let owner = ensure_owner(&st, uid).await?;
    do_detach(&st, &ctx, a.id, owner, true, id, instance_id).await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/vpcs", get(user_list).post(user_create))
        .route("/api/vpcs/{id}", patch(user_rename).delete(user_delete))
        .route("/api/vpcs/{id}/instances", post(user_attach))
        .route("/api/vpcs/{id}/instances/{instance_id}", delete(user_detach))
        .route("/api/admin/users/{uid}/vpcs", get(admin_list).post(admin_create))
        .route(
            "/api/admin/users/{uid}/vpcs/{id}",
            patch(admin_rename).delete(admin_delete),
        )
        .route("/api/admin/users/{uid}/vpcs/{id}/instances", post(admin_attach))
        .route(
            "/api/admin/users/{uid}/vpcs/{id}/instances/{instance_id}",
            delete(admin_detach),
        )
}
