use axum::extract::{Path, Query, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{DbRow, Param};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::caddy::parse_upstream;
use crate::services::gateway::{
    assert_domain_available, normalize_domain, sync_sites, sync_sites_safe,
};
use crate::services::models::{find_node_by_id, ProxySiteRow, SiteBindingRow};
use crate::services::serializers::{to_proxy_site, to_site};
use crate::state::AppState;

const SITE_STATUSES: &[&str] = &["PENDING", "ACTIVE", "ERROR"];

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxySitesQuery {
    #[serde(default)]
    node_id: Option<i32>,
}

async fn load_proxy_site_dto(st: &AppState, id: i32) -> Result<Value, AppError> {
    let row = st
        .db
        .query_opt(
            r#"SELECT p.*, n."name" AS "nodeName"
               FROM "ProxySite" p
               INNER JOIN "Node" n ON n."id" = p."nodeId"
               WHERE p."id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    let p = ProxySiteRow::from_row(&row);
    Ok(to_proxy_site(&p, &row.str("nodeName")))
}

async fn list_proxy_sites(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<ProxySitesQuery>,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = if let Some(nid) = q.node_id {
        st.db
            .query_all(
                r#"SELECT p.*, n."name" AS "nodeName"
                   FROM "ProxySite" p
                   INNER JOIN "Node" n ON n."id" = p."nodeId"
                   WHERE p."nodeId" = $1
                   ORDER BY p."id" DESC"#,
                db_params![nid],
            )
            .await?
    } else {
        st.db
            .query_all(
                r#"SELECT p.*, n."name" AS "nodeName"
                   FROM "ProxySite" p
                   INNER JOIN "Node" n ON n."id" = p."nodeId"
                   ORDER BY p."id" DESC"#,
                db_params![],
            )
            .await?
    };
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            let p = ProxySiteRow::from_row(r);
            to_proxy_site(&p, &r.str("nodeName"))
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProxyBody {
    node_id: i32,
    domain: String,
    upstream: String,
    #[serde(default = "default_true")]
    https: bool,
    #[serde(default)]
    remark: Option<String>,
}

fn default_true() -> bool {
    true
}

async fn post_proxy_site(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<CreateProxyBody>,
) -> Result<Json<Value>, AppError> {
    if body.node_id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if body.domain.trim().is_empty() {
        return Err(AppError::bad_request(t("v.domainRequired")));
    }
    let upstream = body.upstream.trim();
    if upstream.is_empty() {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    find_node_by_id(&st.db, body.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let domain = normalize_domain(&body.domain)?;
    parse_upstream(upstream)?;
    assert_domain_available(&st, &domain, None, None).await?;
    let remark = body
        .remark
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>());
    let now = Utc::now();
    let row = st
        .db
        .query_one(
            r#"INSERT INTO "ProxySite" ("nodeId", "domain", "upstream", "https", "remark", "status", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, 'PENDING', $6, $7)
               RETURNING "id""#,
            db_params![
                body.node_id,
                domain.clone(),
                upstream.to_string(),
                body.https,
                remark,
                now,
                now
            ],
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
    let id = row.i32("id");
    sync_sites_safe(&st, body.node_id).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.proxy_create",
        Some(&format!("{domain} -> {upstream}")),
    )
    .await;
    Ok(Json(load_proxy_site_dto(&st, id).await?))
}

async fn patch_proxy_site(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cur = st
        .db
        .query_opt(r#"SELECT * FROM "ProxySite" WHERE "id" = $1"#, db_params![id])
        .await?
        .map(|r| ProxySiteRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;

    let domain = if let Some(d) = obj.get("domain").and_then(|v| v.as_str()) {
        if d.trim().is_empty() {
            return Err(AppError::bad_request(t("v.domainRequired")));
        }
        let norm = normalize_domain(d)?;
        if norm != cur.domain {
            assert_domain_available(&st, &norm, None, Some(id)).await?;
        }
        norm
    } else {
        cur.domain.clone()
    };
    let upstream = if let Some(u) = obj.get("upstream").and_then(|v| v.as_str()) {
        let trimmed = u.trim();
        if trimmed.is_empty() {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        parse_upstream(trimmed)?;
        trimmed.to_string()
    } else {
        cur.upstream.clone()
    };
    let https = obj
        .get("https")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.https);
    let remark = if obj.contains_key("remark") {
        obj.get("remark")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(200).collect::<String>())
    } else {
        cur.remark.clone()
    };

    st.db
        .execute(
            r#"UPDATE "ProxySite"
               SET "domain" = $1, "upstream" = $2, "https" = $3, "remark" = $4, "status" = 'PENDING', "updatedAt" = $5
               WHERE "id" = $6"#,
            db_params![domain, upstream, https, remark, Utc::now(), id],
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
    sync_sites_safe(&st, cur.node_id).await;
    Ok(Json(load_proxy_site_dto(&st, id).await?))
}

async fn delete_proxy_site(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let cur = st
        .db
        .query_opt(r#"SELECT * FROM "ProxySite" WHERE "id" = $1"#, db_params![id])
        .await?
        .map(|r| ProxySiteRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    st.db
        .execute(r#"DELETE FROM "ProxySite" WHERE "id" = $1"#, db_params![id])
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("UNIQUE") || msg.contains("duplicate key") || msg.contains("23505") {
                AppError::conflict(t("site.domainTaken"))
            } else {
                AppError::from(e)
            }
        })?;
    sync_sites_safe(&st, cur.node_id).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.proxy_delete",
        Some(&cur.domain),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SyncSitesBody {
    #[serde(default)]
    node_id: Option<i32>,
}

async fn post_sync_sites(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    body: Option<Json<SyncSitesBody>>,
) -> Result<Json<Value>, AppError> {
    let node_id = body.and_then(|b| b.0.node_id);
    let nodes = if let Some(nid) = node_id {
        if nid <= 0 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        st.db
            .query_all(
                r#"SELECT "id", "name" FROM "Node" WHERE "id" = $1 ORDER BY "id" ASC"#,
                db_params![nid],
            )
            .await?
    } else {
        st.db
            .query_all(
                r#"SELECT "id", "name" FROM "Node" WHERE "caddyStatus" <> 'NONE' ORDER BY "id" ASC"#,
                db_params![],
            )
            .await?
    };
    if node_id.is_some() && nodes.is_empty() {
        return Err(AppError::not_found(t("node.notFound")));
    }
    let mut ok = 0usize;
    let mut failed = Vec::new();
    for r in &nodes {
        let nid = r.i32("id");
        let name = r.str("name");
        match sync_sites(&st, nid).await {
            Ok(()) => ok += 1,
            Err(e) => failed.push(json!({ "id": nid, "name": name, "message": e.message })),
        }
    }
    let detail = match node_id {
        Some(nid) => format!("node={nid}"),
        None => format!("all {ok}/{}", nodes.len()),
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.sites_sync",
        Some(&detail),
    )
    .await;
    Ok(Json(json!({ "ok": ok, "failed": failed })))
}

// ───────── User Site Bindings ─────────

fn admin_binding_dto(r: &DbRow) -> Value {
    let s = SiteBindingRow::from_row(r);
    let mut v = to_site(&s);
    let priv_ip = r.opt_str("instPrivateIp").unwrap_or_else(|| "-".to_string());
    if let Some(obj) = v.as_object_mut() {
        obj.insert(
            "upstream".into(),
            json!(format!("{priv_ip}:{}", s.target_port)),
        );
        obj.insert(
            "instance".into(),
            json!({
                "id": s.instance_id,
                "hostname": r.str("instHostname"),
                "status": r.str("instStatus"),
            }),
        );
        obj.insert(
            "node".into(),
            json!({ "id": r.i32("nodeId"), "name": r.str("nodeName") }),
        );
        obj.insert(
            "user".into(),
            json!({
                "id": r.i32("uId"),
                "username": r.str("uUsername"),
                "email": r.str("uEmail"),
            }),
        );
    }
    v
}

async fn load_admin_binding(st: &AppState, id: i32) -> Result<Value, AppError> {
    let row = st
        .db
        .query_opt(
            r#"SELECT s.*,
                      i."hostname" AS "instHostname", i."status" AS "instStatus", i."privateIp" AS "instPrivateIp",
                      n."id" AS "nodeId", n."name" AS "nodeName",
                      u."id" AS "uId", u."username" AS "uUsername", u."email" AS "uEmail"
               FROM "SiteBinding" s
               INNER JOIN "Instance" i ON i."id" = s."instanceId"
               INNER JOIN "Node" n ON n."id" = i."nodeId"
               INNER JOIN "User" u ON u."id" = i."userId"
               WHERE s."id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    Ok(admin_binding_dto(&row))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SiteBindingsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    node_id: Option<i32>,
    #[serde(default)]
    status: Option<String>,
}

async fn list_site_bindings(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<SiteBindingsQuery>,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(s) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !SITE_STATUSES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"s."status" = ${}"#, params.len()));
    }
    if let Some(nid) = q.node_id {
        if nid <= 0 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(nid));
        conds.push(format!(r#"i."nodeId" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = format!("${}", params.len());
        conds.push(format!(
            r#"(LOWER(s."domain") LIKE {p} OR LOWER(i."hostname") LIKE {p} OR LOWER(u."username") LIKE {p} OR LOWER(u."email") LIKE {p})"#
        ));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let base_from = r#"FROM "SiteBinding" s
                       INNER JOIN "Instance" i ON i."id" = s."instanceId"
                       INNER JOIN "Node" n ON n."id" = i."nodeId"
                       INNER JOIN "User" u ON u."id" = i."userId""#;
    let total = st
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {base_from} {where_sql}"#), &params)
        .await?
        .i64("cnt");
    let offset = (page - 1) * page_size;
    params.push(Param::from(page_size));
    let p_lim = format!("${}", params.len());
    params.push(Param::from(offset));
    let p_off = format!("${}", params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT s.*,
                          i."hostname" AS "instHostname", i."status" AS "instStatus", i."privateIp" AS "instPrivateIp",
                          n."id" AS "nodeId", n."name" AS "nodeName",
                          u."id" AS "uId", u."username" AS "uUsername", u."email" AS "uEmail"
                   {base_from} {where_sql}
                   ORDER BY s."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &params,
        )
        .await?;
    let items: Vec<Value> = rows.iter().map(admin_binding_dto).collect();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn patch_site_binding(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let row = st
        .db
        .query_opt(
            r#"SELECT s.*, i."nodeId" AS "nodeId"
               FROM "SiteBinding" s
               INNER JOIN "Instance" i ON i."id" = s."instanceId"
               WHERE s."id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    let cur = SiteBindingRow::from_row(&row);
    let node_id = row.i32("nodeId");

    let domain = if let Some(d) = obj.get("domain").and_then(|v| v.as_str()) {
        if d.trim().is_empty() {
            return Err(AppError::bad_request(t("v.domainRequired")));
        }
        let norm = normalize_domain(d)?;
        if norm != cur.domain {
            assert_domain_available(&st, &norm, Some(id), None).await?;
        }
        norm
    } else {
        cur.domain.clone()
    };
    let target_port = if let Some(p) = obj.get("targetPort").and_then(|v| v.as_i64()) {
        if !(1..=65535).contains(&p) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        p as i32
    } else {
        cur.target_port
    };
    let https = obj
        .get("https")
        .and_then(|v| v.as_bool())
        .unwrap_or(cur.https);

    st.db
        .execute(
            r#"UPDATE "SiteBinding"
               SET "domain" = $1, "targetPort" = $2, "https" = $3, "status" = 'PENDING', "lastError" = NULL, "updatedAt" = $4
               WHERE "id" = $5"#,
            db_params![domain, target_port, https, Utc::now(), id],
        )
        .await?;
    sync_sites_safe(&st, node_id).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.site_update",
        Some(&format!("{} {}", cur.domain, body)),
    )
    .await;
    Ok(Json(load_admin_binding(&st, id).await?))
}

async fn delete_site_binding(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = st
        .db
        .query_opt(
            r#"SELECT s."domain", i."nodeId" AS "nodeId"
               FROM "SiteBinding" s
               INNER JOIN "Instance" i ON i."id" = s."instanceId"
               WHERE s."id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("site.notFound")))?;
    let domain = row.str("domain");
    let node_id = row.i32("nodeId");
    st.db
        .execute(r#"DELETE FROM "SiteBinding" WHERE "id" = $1"#, db_params![id])
        .await?;
    sync_sites_safe(&st, node_id).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.site_delete",
        Some(&domain),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/admin/proxy-sites",
            get(list_proxy_sites).post(post_proxy_site),
        )
        .route(
            "/api/admin/proxy-sites/{id}",
            patch(patch_proxy_site).delete(delete_proxy_site),
        )
        .route("/api/admin/proxy-sites/sync", post(post_sync_sites))
        .route("/api/admin/site-bindings", get(list_site_bindings))
        .route(
            "/api/admin/site-bindings/{id}",
            patch(patch_site_binding).delete(delete_site_binding),
        )
}
