use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::routes::store::load_sale_plans;
use crate::services::models::{
    find_image_by_id, find_plan_by_id, find_product_by_id, ImageRow, NodeRow, PlanRow, ProductRow,
};
use crate::services::plan_stock::{change_plan_stock, PlanStockChange};
use crate::services::serializers::{to_admin_image, to_admin_plan, to_admin_product};
use crate::services::spec::assert_disk_limits;
use crate::services::tasks::{enqueue_task, EnqueueOptions};
use crate::shared::{
    boot_options, is_nat_type, is_public_ipv4_mode, is_vm_type, IMAGE_ARCHES, IMAGE_PROTOCOLS,
    INSTANCE_TYPES, OVER_LIMIT_ACTIONS, TRAFFIC_MODES,
};
use crate::state::AppState;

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

fn clean_node_options(raw: Option<&Value>, node_ids: &[i32]) -> Value {
    let id_set: HashSet<i32> = node_ids.iter().copied().collect();
    let mut out = serde_json::Map::new();
    if let Some(obj) = raw.and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let Ok(nid) = k.parse::<i32>() else { continue };
            if !id_set.contains(&nid) {
                continue;
            }
            let sp = v
                .get("storagePool")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mult = v
                .get("trafficMultiplier")
                .and_then(|x| x.as_f64())
                .unwrap_or(1.0);
            if sp.is_some() || (mult - 1.0).abs() > f64::EPSILON {
                out.insert(
                    k.clone(),
                    json!({ "storagePool": sp, "trafficMultiplier": mult }),
                );
            }
        }
    }
    Value::Object(out)
}

async fn ensure_nodes_fit(state: &AppState, inst_type: &str, node_ids: &[i32]) -> Result<(), AppError> {
    if node_ids.is_empty() {
        return Ok(());
    }
    let id_set: HashSet<i32> = node_ids.iter().copied().collect();
    let rows = state
        .db
        .query_all(r#"SELECT "id", "name", "networkMode" FROM "Node""#, db_params![])
        .await?;
    for r in rows {
        if !id_set.contains(&r.i32("id")) {
            continue;
        }
        if is_public_ipv4_mode(&r.str("networkMode")) == is_nat_type(inst_type) {
            return Err(AppError::bad_request(t_vars(
                "product.nodeMismatch",
                &[("name", &r.str("name"))],
            )));
        }
    }
    Ok(())
}

async fn admin_products_list(state: &AppState, filter_id: Option<i32>) -> Result<Vec<Value>, AppError> {
    let rows: Vec<ProductRow> = if let Some(pid) = filter_id {
        state
            .db
            .query_all(r#"SELECT * FROM "Product" WHERE "id" = $1"#, db_params![pid])
            .await?
    } else {
        state
            .db
            .query_all(
                r#"SELECT * FROM "Product" ORDER BY "sortOrder" ASC, "id" ASC"#,
                db_params![],
            )
            .await?
    }
    .iter()
    .map(ProductRow::from_row)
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
            prod_nodes.entry(r.i32("productId")).or_default().push(n.clone());
        }
    }
    let plans = state
        .db
        .query_all(r#"SELECT "id", "productId" FROM "Plan""#, db_params![])
        .await?;
    let mut plan_to_prod: HashMap<i32, i32> = HashMap::new();
    let mut plan_count: HashMap<i32, usize> = HashMap::new();
    for r in plans {
        let pid = r.i32("productId");
        plan_to_prod.insert(r.i32("id"), pid);
        *plan_count.entry(pid).or_default() += 1;
    }
    let inst_counts = state
        .db
        .query_all(
            r#"SELECT "planId", COUNT(*) AS "cnt" FROM "Instance" WHERE "status" <> 'DELETED' AND "planId" IS NOT NULL GROUP BY "planId""#,
            db_params![],
        )
        .await?;
    let mut prod_active: HashMap<i32, i32> = HashMap::new();
    for r in inst_counts {
        if let Some(plid) = r.opt_i32("planId") {
            if let Some(&prid) = plan_to_prod.get(&plid) {
                *prod_active.entry(prid).or_default() += r.i64("cnt") as i32;
            }
        }
    }
    let sale = load_sale_plans(state).await?;
    let sale_prod_ids: HashSet<i32> = sale
        .iter()
        .filter_map(|p| p.get("productId").and_then(|v| v.as_i64()).map(|n| n as i32))
        .collect();

    Ok(rows
        .iter()
        .map(|p| {
            let ns = prod_nodes.get(&p.id).map(Vec::as_slice).unwrap_or(&[]);
            to_admin_product(
                p,
                ns,
                *plan_count.get(&p.id).unwrap_or(&0),
                *prod_active.get(&p.id).unwrap_or(&0),
                p.enabled && sale_prod_ids.contains(&p.id),
            )
        })
        .collect())
}

async fn plan_with_count(state: &AppState, id: i32) -> Result<Value, AppError> {
    let plan = find_plan_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.notFound")))?;
    let prod = find_product_by_id(&state.db, plan.product_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("product.notFound")))?;
    let nodes: Vec<NodeRow> = state
        .db
        .query_all(
            r#"SELECT n.* FROM "Node" n INNER JOIN "_NodeToProduct" np ON np."A" = n."id" WHERE np."B" = $1 ORDER BY n."id" ASC"#,
            db_params![prod.id],
        )
        .await?
        .iter()
        .map(NodeRow::from_row)
        .collect();
    let count = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "planId" = $1 AND "status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?
        .i64("cnt") as i32;
    Ok(to_admin_plan(&plan, &nodes, prod.node_options.as_ref(), count))
}

// ───────── Images ─────────

async fn list_images(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let out: Vec<Value> = st
        .db
        .query_all(
            r#"SELECT * FROM "Image" ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(ImageRow::from_row)
        .map(|i| to_admin_image(&i))
        .collect();
    Ok(Json(out))
}

async fn create_image(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::bad_request(t("v.nameRequired")))?;
    let alias = obj
        .get("alias")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::bad_request(t("v.aliasRequired")))?;
    let family = obj
        .get("family")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".to_string());
    let vm_source = obj
        .get("vmSource")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let server = obj
        .get("server")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("https://images.proxmox.com")
        .to_string();
    let protocol = obj
        .get("protocol")
        .and_then(|v| v.as_str())
        .filter(|p| IMAGE_PROTOCOLS.contains(p))
        .unwrap_or("pve-auto")
        .to_string();
    let for_container = obj.get("forContainer").and_then(|v| v.as_bool()).unwrap_or(true);
    let for_vm = obj.get("forVm").and_then(|v| v.as_bool()).unwrap_or(true);
    let arch = obj
        .get("arch")
        .and_then(|v| v.as_str())
        .filter(|a| IMAGE_ARCHES.contains(a))
        .unwrap_or("x86_64")
        .to_string();
    let cloud_init = obj
        .get("cloudInit")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    let sort_order = obj.get("sortOrder").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let row = st
        .db
        .query_one(
            r#"INSERT INTO "Image" ("name", "family", "alias", "vmSource", "server", "protocol", "forContainer", "forVm", "arch", "cloudInit", "enabled", "sortOrder", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) RETURNING *"#,
            db_params![
                name,
                family,
                alias,
                vm_source,
                server,
                protocol,
                for_container,
                for_vm,
                arch,
                cloud_init,
                enabled,
                sort_order,
                Utc::now()
            ],
        )
        .await?;
    let img = ImageRow::from_row(&row);
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.image_create",
        Some(&img.name),
    )
    .await;
    Ok(Json(to_admin_image(&img)))
}

async fn patch_image(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cur = find_image_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("image.notAvailable")))?;
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or(cur.name);
    let family = obj
        .get("family")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or(cur.family);
    let alias = obj
        .get("alias")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or(cur.alias);
    let vm_source = if obj.contains_key("vmSource") {
        obj.get("vmSource")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    } else {
        cur.vm_source
    };
    let server = obj
        .get("server")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or(cur.server);
    let protocol = obj
        .get("protocol")
        .and_then(|v| v.as_str())
        .filter(|p| IMAGE_PROTOCOLS.contains(p))
        .map(ToString::to_string)
        .unwrap_or(cur.protocol);
    let for_container = obj
        .get("forContainer")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.for_container);
    let for_vm = obj.get("forVm").and_then(|v| v.as_bool()).unwrap_or(cur.for_vm);
    let arch = obj
        .get("arch")
        .and_then(|v| v.as_str())
        .filter(|a| IMAGE_ARCHES.contains(a))
        .map(ToString::to_string)
        .unwrap_or(cur.arch);
    let cloud_init = if obj.contains_key("cloudInit") {
        obj.get("cloudInit")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
    } else {
        cur.cloud_init
    };
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(cur.enabled);
    let sort_order = obj
        .get("sortOrder")
        .and_then(|v| v.as_i64())
        .map(|n| n as i32)
        .unwrap_or(cur.sort_order);

    let row = st
        .db
        .query_one(
            r#"UPDATE "Image"
               SET "name" = $1, "family" = $2, "alias" = $3, "vmSource" = $4, "server" = $5,
                   "protocol" = $6, "forContainer" = $7, "forVm" = $8, "arch" = $9,
                   "cloudInit" = $10, "enabled" = $11, "sortOrder" = $12
               WHERE "id" = $13 RETURNING *"#,
            db_params![
                name,
                family,
                alias,
                vm_source,
                server,
                protocol,
                for_container,
                for_vm,
                arch,
                cloud_init,
                enabled,
                sort_order,
                id
            ],
        )
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    Ok(Json(to_admin_image(&ImageRow::from_row(&row))))
}

async fn delete_image(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let img = find_image_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("image.notAvailable")))?;
    st.db
        .execute(r#"DELETE FROM "Image" WHERE "id" = $1"#, db_params![id])
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.image_delete",
        Some(&img.name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Products ─────────

async fn list_products(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(admin_products_list(&st, None).await?))
}

fn parse_tags(v: Option<&Value>) -> Value {
    let mut seen = HashSet::new();
    let list: Vec<String> = v
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.trim().chars().take(32).collect::<String>())
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .take(8)
                .collect()
        })
        .unwrap_or_default();
    json!(list)
}

async fn create_product(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::bad_request(t("v.productNameRequired")))?;
    let inst_type = obj
        .get("type")
        .and_then(|v| v.as_str())
        .filter(|x| INSTANCE_TYPES.contains(x))
        .unwrap_or("LXC_NAT");
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(2000).collect::<String>());
    let tags = parse_tags(obj.get("tags"));
    let privileged = obj.get("privileged").and_then(|v| v.as_bool()).unwrap_or(false);
    let nesting = obj.get("nesting").and_then(|v| v.as_bool()).unwrap_or(true);
    let boot = serde_json::to_value(boot_options(obj.get("boot"))).unwrap_or_else(|_| json!({}));
    let node_ids: Vec<i32> = obj
        .get("nodeIds")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_i64().map(|n| n as i32)).collect())
        .unwrap_or_default();
    ensure_nodes_fit(&st, inst_type, &node_ids).await?;
    let node_options = clean_node_options(obj.get("nodeOptions"), &node_ids);
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    let sort_order = obj.get("sortOrder").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let now = Utc::now();

    let mut tx = st.db.begin().await?;
    let row = tx
        .query_one(
            r#"INSERT INTO "Product" ("name", "type", "description", "tags", "privileged", "nesting", "boot", "nodeOptions", "enabled", "sortOrder", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) RETURNING *"#,
            db_params![
                name,
                inst_type,
                description,
                tags,
                privileged,
                nesting,
                boot,
                node_options,
                enabled,
                sort_order,
                now,
                now
            ],
        )
        .await?;
    let prod = ProductRow::from_row(&row);
    for &nid in &node_ids {
        tx.execute(
            r#"INSERT INTO "_NodeToProduct" ("A", "B") VALUES ($1, $2) ON CONFLICT DO NOTHING"#,
            db_params![nid, prod.id],
        )
        .await?;
    }
    tx.commit().await?;

    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.product_create",
        Some(&prod.name),
    )
    .await;
    let dto = admin_products_list(&st, Some(prod.id))
        .await?
        .into_iter()
        .next()
        .unwrap_or(Value::Null);
    Ok(Json(dto))
}

async fn patch_product(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cur = find_product_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("product.notFound")))?;
    let cur_nids: Vec<i32> = st
        .db
        .query_all(
            r#"SELECT "A" AS "nodeId" FROM "_NodeToProduct" WHERE "B" = $1"#,
            db_params![id],
        )
        .await?
        .into_iter()
        .map(|r| r.i32("nodeId"))
        .collect();
    let new_nids = obj.get("nodeIds").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_i64().map(|n| n as i32))
            .collect::<Vec<_>>()
    });
    let bound = new_nids.as_deref().unwrap_or(&cur_nids);
    let inst_type = obj
        .get("type")
        .and_then(|v| v.as_str())
        .filter(|x| INSTANCE_TYPES.contains(x))
        .unwrap_or(&cur.r#type)
        .to_string();
    ensure_nodes_fit(&st, &inst_type, bound).await?;

    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| cur.name.clone());
    let description = if obj.contains_key("description") {
        obj.get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(2000).collect())
    } else {
        cur.description.clone()
    };
    let tags = if obj.contains_key("tags") {
        parse_tags(obj.get("tags"))
    } else {
        cur.tags.clone().unwrap_or_else(|| json!([]))
    };
    let privileged = obj
        .get("privileged")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.privileged);
    let nesting = obj
        .get("nesting")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.nesting);
    let next_boot = obj
        .get("boot")
        .map(|b| serde_json::to_value(boot_options(Some(b))).unwrap_or_else(|_| json!({})));
    let boot_val = next_boot.clone().or(cur.boot.clone());
    let opts_src = obj.get("nodeOptions").or(cur.node_options.as_ref());
    let node_options = clean_node_options(opts_src, bound);
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(cur.enabled);
    let sort_order = obj
        .get("sortOrder")
        .and_then(|v| v.as_i64())
        .map(|n| n as i32)
        .unwrap_or(cur.sort_order);
    let now = Utc::now();

    let mut tx = st.db.begin().await?;
    tx.execute(
        r#"UPDATE "Product"
           SET "name" = $1, "type" = $2, "description" = $3, "tags" = $4, "privileged" = $5,
               "nesting" = $6, "boot" = $7, "nodeOptions" = $8, "enabled" = $9, "sortOrder" = $10, "updatedAt" = $11
           WHERE "id" = $12"#,
        db_params![
            name.clone(),
            inst_type.clone(),
            description,
            tags,
            privileged,
            nesting,
            boot_val,
            node_options,
            enabled,
            sort_order,
            now,
            id
        ],
    )
    .await?;
    if let Some(ref nids) = new_nids {
        tx.execute(
            r#"DELETE FROM "_NodeToProduct" WHERE "B" = $1"#,
            db_params![id],
        )
        .await?;
        for &nid in nids {
            tx.execute(
                r#"INSERT INTO "_NodeToProduct" ("A", "B") VALUES ($1, $2) ON CONFLICT DO NOTHING"#,
                db_params![nid, id],
            )
            .await?;
        }
    }
    if inst_type != cur.r#type {
        if inst_type == "KVM_IPV4" {
            tx.execute(
                r#"UPDATE "Plan" SET "type" = $1, "portLimit" = 0, "siteLimit" = 0, "processLimit" = NULL, "swap" = 0, "updatedAt" = $2 WHERE "productId" = $3"#,
                db_params![inst_type.clone(), now, id],
            )
            .await?;
        } else if is_vm_type(&inst_type) {
            tx.execute(
                r#"UPDATE "Plan" SET "type" = $1, "processLimit" = NULL, "swap" = 0, "updatedAt" = $2 WHERE "productId" = $3"#,
                db_params![inst_type.clone(), now, id],
            )
            .await?;
        } else {
            tx.execute(
                r#"UPDATE "Plan" SET "type" = $1, "updatedAt" = $2 WHERE "productId" = $3"#,
                db_params![inst_type.clone(), now, id],
            )
            .await?;
        }
    }
    tx.commit().await?;

    if let Some(ref nb) = next_boot {
        let old_b = serde_json::to_string(&boot_options(cur.boot.as_ref())).unwrap_or_default();
        let new_b = serde_json::to_string(&boot_options(Some(nb))).unwrap_or_default();
        if old_b != new_b {
            st.db
                .execute(
                    r#"UPDATE "Instance" SET "boot" = $1, "updatedAt" = $2
                       WHERE "planId" IN (SELECT "id" FROM "Plan" WHERE "productId" = $3) AND "status" <> 'DELETED'"#,
                    db_params![nb.clone(), now, id],
                )
                .await?;
            let active = st
                .db
                .query_all(
                    r#"SELECT "id" FROM "Instance"
                       WHERE "planId" IN (SELECT "id" FROM "Plan" WHERE "productId" = $1)
                         AND "status" IN ('RUNNING', 'STOPPED', 'SUSPENDED', 'ERROR', 'REINSTALLING')
                         AND "provisionedAt" IS NOT NULL"#,
                    db_params![id],
                )
                .await?;
            for r in active {
                let _ = enqueue_task(
                    &st,
                    EnqueueOptions::new(r.i32("id"), "APPLY_LIMITS")
                        .with_user(Some(admin.id))
                        .non_exclusive(),
                )
                .await;
            }
        }
    }

    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.product_update",
        Some(&name),
    )
    .await;
    let dto = admin_products_list(&st, Some(id))
        .await?
        .into_iter()
        .next()
        .unwrap_or(Value::Null);
    Ok(Json(dto))
}

async fn delete_product(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let prod = find_product_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("product.notFound")))?;
    let plans = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Plan" WHERE "productId" = $1"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    if plans > 0 {
        return Err(AppError::conflict(t_vars(
            "product.hasPlans",
            &[("count", &plans.to_string())],
        )));
    }
    st.db
        .execute(r#"DELETE FROM "Product" WHERE "id" = $1"#, db_params![id])
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.product_delete",
        Some(&prod.name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Plans ─────────

async fn list_plans(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let plans: Vec<PlanRow> = st
        .db
        .query_all(
            r#"SELECT * FROM "Plan" ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(PlanRow::from_row)
        .collect();
    let prods: HashMap<i32, ProductRow> = st
        .db
        .query_all(r#"SELECT * FROM "Product""#, db_params![])
        .await?
        .iter()
        .map(ProductRow::from_row)
        .map(|p| (p.id, p))
        .collect();
    let all_nodes: HashMap<i32, NodeRow> = st
        .db
        .query_all(r#"SELECT * FROM "Node""#, db_params![])
        .await?
        .iter()
        .map(NodeRow::from_row)
        .map(|n| (n.id, n))
        .collect();
    let links = st
        .db
        .query_all(r#"SELECT "A" AS "nodeId", "B" AS "productId" FROM "_NodeToProduct""#, db_params![])
        .await?;
    let mut prod_nodes: HashMap<i32, Vec<NodeRow>> = HashMap::new();
    for r in links {
        if let Some(n) = all_nodes.get(&r.i32("nodeId")) {
            prod_nodes.entry(r.i32("productId")).or_default().push(n.clone());
        }
    }
    let counts: HashMap<i32, i32> = st
        .db
        .query_all(
            r#"SELECT "planId", COUNT(*) AS "cnt" FROM "Instance" WHERE "status" <> 'DELETED' AND "planId" IS NOT NULL GROUP BY "planId""#,
            db_params![],
        )
        .await?
        .into_iter()
        .filter_map(|r| Some((r.opt_i32("planId")?, r.i64("cnt") as i32)))
        .collect();
    let out: Vec<Value> = plans
        .iter()
        .map(|p| {
            let ns = prod_nodes.get(&p.product_id).map(Vec::as_slice).unwrap_or(&[]);
            let opts = prods.get(&p.product_id).and_then(|pr| pr.node_options.as_ref());
            to_admin_plan(p, ns, opts, *counts.get(&p.id).unwrap_or(&0))
        })
        .collect();
    Ok(Json(out))
}

async fn get_plan(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    Ok(Json(plan_with_count(&st, id).await?))
}

async fn create_plan(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let product_id = obj
        .get("productId")
        .and_then(|v| v.as_i64())
        .filter(|&x| x > 0)
        .ok_or_else(|| AppError::bad_request(t("v.productRequired")))? as i32;
    let product = find_product_by_id(&st.db, product_id)
        .await?
        .ok_or_else(|| AppError::bad_request(t("product.notFound")))?;
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::bad_request(t("v.planNameRequired")))?;
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let cpu = obj.get("cpu").and_then(|v| v.as_i64()).unwrap_or(1).clamp(1, 256) as i32;
    let cpu_allowance = obj.get("cpuAllowance").and_then(|v| v.as_i64()).map(|n| n as i32);
    let cpu_priority = obj.get("cpuPriority").and_then(|v| v.as_i64()).map(|n| n as i32);
    let vm = is_vm_type(&product.r#type);
    let process_limit = if vm {
        None
    } else {
        obj.get("processLimit").and_then(|v| v.as_i64()).map(|n| n as i32)
    };
    let memory = obj.get("memory").and_then(|v| v.as_i64()).unwrap_or(512).max(64) as i32;
    let swap = if vm {
        0
    } else {
        obj.get("swap").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, 65536) as i32
    };
    let disk = obj.get("disk").and_then(|v| v.as_i64()).unwrap_or(10).max(1) as i32;
    let disk_read = obj.get("diskRead").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let disk_write = obj.get("diskWrite").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let disk_read_iops = obj.get("diskReadIops").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let disk_write_iops = obj.get("diskWriteIops").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    assert_disk_limits(Some(disk_read), Some(disk_write), Some(disk_read_iops), Some(disk_write_iops))?;
    let bandwidth_in = obj.get("bandwidthIn").and_then(|v| v.as_i64()).unwrap_or(100).max(0) as i32;
    let bandwidth_out = obj.get("bandwidthOut").and_then(|v| v.as_i64()).unwrap_or(100).max(0) as i32;
    let resource_protection = crate::services::protection::validate(
        obj.get("resourceProtection"), vm, cpu_allowance,
        [disk_read, disk_write], [bandwidth_in, bandwidth_out],
    )?;
    let traffic = obj.get("traffic").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32;
    let traffic_mode = obj
        .get("trafficMode")
        .and_then(|v| v.as_str())
        .filter(|x| TRAFFIC_MODES.contains(x))
        .unwrap_or("OUT");
    let over_limit_action = obj
        .get("overLimitAction")
        .and_then(|v| v.as_str())
        .filter(|x| OVER_LIMIT_ACTIONS.contains(x))
        .unwrap_or("THROTTLE");
    let throttle_rate = obj.get("throttleRate").and_then(|v| v.as_i64()).unwrap_or(1).max(1) as i32;
    let traffic_reset_price = parse_opt_price(obj.get("trafficResetPrice"))?;
    let port_limit = if product.r#type == "KVM_IPV4" {
        0
    } else {
        obj.get("portLimit").and_then(|v| v.as_i64()).unwrap_or(10).max(0) as i32
    };
    let site_limit = if product.r#type == "KVM_IPV4" {
        0
    } else {
        obj.get("siteLimit").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as i32
    };
    let snapshot_limit = obj.get("snapshotLimit").and_then(|v| v.as_i64()).unwrap_or(1).max(0) as i32;
    let ipv6_count = obj.get("ipv6Count").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, 16) as i32;
    let storage_pool = obj
        .get("storagePool")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let price_monthly = parse_opt_price(obj.get("priceMonthly"))?;
    let price_quarterly = parse_opt_price(obj.get("priceQuarterly"))?;
    let price_semiannual = parse_opt_price(obj.get("priceSemiannual"))?;
    let price_annual = parse_opt_price(obj.get("priceAnnual"))?;
    let stock = obj.get("stock").and_then(|v| v.as_i64()).map(|n| n.max(0) as i32);
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    let sort_order = obj.get("sortOrder").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let now = Utc::now();

    let row = st
        .db
        .query_one(
            r#"INSERT INTO "Plan" (
                "productId", "name", "description", "type", "cpu", "cpuAllowance", "cpuPriority", "processLimit",
                "memory", "swap", "disk", "diskRead", "diskWrite", "diskReadIops", "diskWriteIops",
                "bandwidthIn", "bandwidthOut", "traffic", "trafficMode", "overLimitAction", "throttleRate",
                "trafficResetPrice", "portLimit", "siteLimit", "snapshotLimit", "ipv6Count", "storagePool",
                "priceMonthly", "priceQuarterly", "priceSemiannual", "priceAnnual", "stock",
                "enabled", "sortOrder", "createdAt", "updatedAt", "resourceProtection"
            ) VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8,
                $9, $10, $11, $12, $13, $14, $15,
                $16, $17, $18, $19, $20, $21,
                $22, $23, $24, $25, $26, $27,
                $28, $29, $30, $31, $32,
                $33, $34, $35, $36, $37
            ) RETURNING "id""#,
            db_params![
                product_id,
                name,
                description,
                product.r#type.clone(),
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
                ipv6_count,
                storage_pool,
                price_monthly,
                price_quarterly,
                price_semiannual,
                price_annual,
                stock,
                enabled,
                sort_order,
                now,
                now,
                resource_protection
            ],
        )
        .await?;
    let plan_id = row.i32("id");
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.plan_create",
        Some(name),
    )
    .await;
    Ok(Json(plan_with_count(&st, plan_id).await?))
}

async fn patch_plan(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cur = find_plan_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.notFound")))?;
    let product_id = obj
        .get("productId")
        .and_then(|v| v.as_i64())
        .map(|n| n as i32)
        .unwrap_or(cur.product_id);
    let inst_type = if product_id != cur.product_id {
        find_product_by_id(&st.db, product_id)
            .await?
            .ok_or_else(|| AppError::bad_request(t("product.notFound")))?
            .r#type
    } else {
        cur.r#type.clone()
    };
    let vm = is_vm_type(&inst_type);
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or(cur.name);
    let description = if obj.contains_key("description") {
        obj.get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    } else {
        cur.description
    };
    let cpu = obj.get("cpu").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.cpu);
    let cpu_allowance = if obj.contains_key("cpuAllowance") {
        obj.get("cpuAllowance").and_then(|v| v.as_i64()).map(|n| n as i32)
    } else {
        cur.cpu_allowance
    };
    let cpu_priority = if obj.contains_key("cpuPriority") {
        obj.get("cpuPriority").and_then(|v| v.as_i64()).map(|n| n as i32)
    } else {
        cur.cpu_priority
    };
    let process_limit = if vm {
        None
    } else if obj.contains_key("processLimit") {
        obj.get("processLimit").and_then(|v| v.as_i64()).map(|n| n as i32)
    } else {
        cur.process_limit
    };
    let memory = obj.get("memory").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.memory);
    let swap = if vm {
        0
    } else {
        obj.get("swap").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.swap)
    };
    let disk = obj.get("disk").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.disk);
    let disk_read = obj.get("diskRead").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.disk_read);
    let disk_write = obj.get("diskWrite").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.disk_write);
    let disk_read_iops = obj.get("diskReadIops").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.disk_read_iops);
    let disk_write_iops = obj.get("diskWriteIops").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.disk_write_iops);
    assert_disk_limits(Some(disk_read), Some(disk_write), Some(disk_read_iops), Some(disk_write_iops))?;
    let bandwidth_in = obj.get("bandwidthIn").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.bandwidth_in);
    let bandwidth_out = obj.get("bandwidthOut").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.bandwidth_out);
    let resource_protection = crate::services::protection::validate(
        obj.get("resourceProtection").or(cur.resource_protection.as_ref()), vm, cpu_allowance,
        [disk_read, disk_write], [bandwidth_in, bandwidth_out],
    )?;
    let traffic = obj.get("traffic").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.traffic);
    let traffic_mode = obj
        .get("trafficMode")
        .and_then(|v| v.as_str())
        .filter(|x| TRAFFIC_MODES.contains(x))
        .map(ToString::to_string)
        .unwrap_or(cur.traffic_mode);
    let over_limit_action = obj
        .get("overLimitAction")
        .and_then(|v| v.as_str())
        .filter(|x| OVER_LIMIT_ACTIONS.contains(x))
        .map(ToString::to_string)
        .unwrap_or(cur.over_limit_action);
    let throttle_rate = obj.get("throttleRate").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.throttle_rate);
    let traffic_reset_price = if obj.contains_key("trafficResetPrice") {
        parse_opt_price(obj.get("trafficResetPrice"))?
    } else {
        cur.traffic_reset_price
    };
    let port_limit = if inst_type == "KVM_IPV4" {
        0
    } else {
        obj.get("portLimit").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.port_limit)
    };
    let site_limit = if inst_type == "KVM_IPV4" {
        0
    } else {
        obj.get("siteLimit").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.site_limit)
    };
    let snapshot_limit = obj.get("snapshotLimit").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.snapshot_limit);
    let ipv6_count = obj.get("ipv6Count").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.ipv6_count);
    let storage_pool = if obj.contains_key("storagePool") {
        obj.get("storagePool").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
    } else {
        cur.storage_pool
    };
    let price_monthly = if obj.contains_key("priceMonthly") { parse_opt_price(obj.get("priceMonthly"))? } else { cur.price_monthly };
    let price_quarterly = if obj.contains_key("priceQuarterly") { parse_opt_price(obj.get("priceQuarterly"))? } else { cur.price_quarterly };
    let price_semiannual = if obj.contains_key("priceSemiannual") { parse_opt_price(obj.get("priceSemiannual"))? } else { cur.price_semiannual };
    let price_annual = if obj.contains_key("priceAnnual") { parse_opt_price(obj.get("priceAnnual"))? } else { cur.price_annual };
    let stock = if obj.contains_key("stock") {
        obj.get("stock").and_then(|v| v.as_i64()).map(|n| n.max(0) as i32)
    } else {
        cur.stock
    };
    let enabled = obj.get("enabled").and_then(|v| v.as_bool()).unwrap_or(cur.enabled);
    let sort_order = obj.get("sortOrder").and_then(|v| v.as_i64()).map(|n| n as i32).unwrap_or(cur.sort_order);

    st.db
        .execute(
            r#"UPDATE "Plan" SET
                "productId" = $1, "name" = $2, "description" = $3, "type" = $4, "cpu" = $5,
                "cpuAllowance" = $6, "cpuPriority" = $7, "processLimit" = $8, "memory" = $9, "swap" = $10,
                "disk" = $11, "diskRead" = $12, "diskWrite" = $13, "diskReadIops" = $14, "diskWriteIops" = $15,
                "bandwidthIn" = $16, "bandwidthOut" = $17, "traffic" = $18, "trafficMode" = $19,
                "overLimitAction" = $20, "throttleRate" = $21, "trafficResetPrice" = $22,
                "portLimit" = $23, "siteLimit" = $24, "snapshotLimit" = $25, "ipv6Count" = $26,
                "storagePool" = $27, "priceMonthly" = $28, "priceQuarterly" = $29, "priceSemiannual" = $30,
                "priceAnnual" = $31, "stock" = $32, "enabled" = $33, "sortOrder" = $34, "updatedAt" = $35,
                "resourceProtection" = $36
               WHERE "id" = $37"#,
            db_params![
                product_id,
                name.clone(),
                description,
                inst_type,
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
                ipv6_count,
                storage_pool,
                price_monthly,
                price_quarterly,
                price_semiannual,
                price_annual,
                stock,
                enabled,
                sort_order,
                Utc::now(),
                resource_protection,
                id
            ],
        )
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.plan_update",
        Some(&name),
    )
    .await;
    Ok(Json(plan_with_count(&st, id).await?))
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "lowercase")]
enum StockChangeBody {
    Adjust { delta: i32 },
    Set {
        stock: Option<i32>,
        #[serde(rename = "expectedStock")]
        expected_stock: Option<i32>,
    },
}

async fn post_plan_stock(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<StockChangeBody>,
) -> Result<Json<Value>, AppError> {
    let change = match &body {
        StockChangeBody::Adjust { delta } => {
            if *delta == 0 {
                return Err(AppError::bad_request(t("v.stockDelta")));
            }
            PlanStockChange::Adjust { delta: *delta }
        }
        StockChangeBody::Set {
            stock,
            expected_stock,
        } => {
            if stock.is_some_and(|s| s < 0) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            PlanStockChange::Set {
                stock: *stock,
                expected_stock: *expected_stock,
            }
        }
    };
    change_plan_stock(&st.db, id, change).await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    let plan = plan_with_count(&st, id).await?;
    let pname = plan.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let detail = match body {
        StockChangeBody::Adjust { delta } => {
            let d = if delta > 0 {
                format!("+{delta}")
            } else {
                delta.to_string()
            };
            t_vars("log.planStockAdjust", &[("name", pname), ("delta", &d)])
        }
        StockChangeBody::Set { stock, .. } => {
            let s = stock.map(|x| x.to_string()).unwrap_or_else(|| "∞".to_string());
            t_vars("log.planStockSet", &[("name", pname), ("stock", &s)])
        }
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.plan_update",
        Some(&detail),
    )
    .await;
    Ok(Json(plan))
}

async fn delete_plan(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let plan = find_plan_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.notFound")))?;
    let active = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "planId" = $1 AND "status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    if active > 0 {
        return Err(AppError::conflict(t_vars(
            "plan.hasInstances",
            &[("count", &active.to_string())],
        )));
    }
    st.db
        .execute(r#"DELETE FROM "Plan" WHERE "id" = $1"#, db_params![id])
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.plan_delete",
        Some(&plan.name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/images", get(list_images).post(create_image))
        .route("/api/admin/images/{id}", patch(patch_image).delete(delete_image))
        .route("/api/admin/products", get(list_products).post(create_product))
        .route(
            "/api/admin/products/{id}",
            patch(patch_product).delete(delete_product),
        )
        .route("/api/admin/plans", get(list_plans).post(create_plan))
        .route(
            "/api/admin/plans/{id}",
            get(get_plan).patch(patch_plan).delete(delete_plan),
        )
        .route("/api/admin/plans/{id}/stock", post(post_plan_stock))
}
