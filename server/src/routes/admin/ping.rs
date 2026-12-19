use std::sync::OnceLock;

use axum::extract::{Path, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::random_id;
use crate::error::AppError;
use crate::i18n::t;
use crate::ip::is_ipv4;
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::ping_settings::{
    admin_ping_settings, change_ping_object, ping_region_needs_isp, ping_target_isp,
    update_ping_settings, ManagedPingTarget, PING_EXTRA_REGIONS, PING_ISPS, PING_PROVINCES,
};
use crate::state::AppState;

fn valid_probe_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if is_ipv4(host) {
        return true;
    }
    static DIGITS_DOT: OnceLock<Regex> = OnceLock::new();
    if DIGITS_DOT
        .get_or_init(|| Regex::new(r"^[\d.]+$").unwrap())
        .is_match(host)
    {
        return false;
    }
    if !host.contains('.') {
        return false;
    }
    static LABEL_RE: OnceLock<Regex> = OnceLock::new();
    let label_re = LABEL_RE
        .get_or_init(|| Regex::new(r"(?i)^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$").unwrap());
    host.split('.').all(|p| label_re.is_match(p))
}

fn find_region_en(province: &str) -> Option<&'static str> {
    PING_PROVINCES
        .iter()
        .chain(PING_EXTRA_REGIONS.iter())
        .find(|(_, zh, _)| *zh == province)
        .map(|(_, _, en)| *en)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetBody {
    #[serde(default)]
    name: String,
    province: String,
    #[serde(default)]
    isp: Option<String>,
    host: String,
    port: i32,
    enabled: bool,
}

fn build_target(id: String, body: TargetBody) -> Result<ManagedPingTarget, AppError> {
    let name = body.name.trim().to_string();
    if name.chars().count() > 80 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let province_en = find_region_en(&body.province)
        .ok_or_else(|| AppError::bad_request(t("probe.invalidProvince")))?;
    let isp_clean = body
        .isp
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(i) = isp_clean {
        if !PING_ISPS.contains(&i) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    if ping_region_needs_isp(&body.province) && isp_clean.is_none() {
        return Err(AppError::bad_request(t("probe.ispRequired")));
    }
    let host = body.host.trim().to_ascii_lowercase();
    if !valid_probe_host(&host) {
        return Err(AppError::bad_request(t("probe.invalidHost")));
    }
    if !(1..=65535).contains(&body.port) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let isp = ping_target_isp(&body.province, isp_clean);
    Ok(ManagedPingTarget {
        id,
        name: if name.is_empty() { None } else { Some(name) },
        province: body.province,
        province_en: province_en.to_string(),
        isp,
        host,
        port: body.port as u16,
        enabled: body.enabled,
    })
}

async fn get_ping(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(admin_ping_settings(&st).await?))
}

async fn patch_ping(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    for k in obj.keys() {
        if !matches!(k.as_str(), "enabled" | "interval" | "count") {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let enabled = match obj.get("enabled") {
        None => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?,
        ),
    };
    let interval = match obj.get("interval") {
        None => None,
        Some(v) => {
            let n = v
                .as_i64()
                .filter(|&x| (600..=86400).contains(&x))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            Some(n as i32)
        }
    };
    let count = match obj.get("count") {
        None => None,
        Some(v) => {
            let n = v
                .as_i64()
                .filter(|&x| (1..=10).contains(&x))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            Some(n as i32)
        }
    };
    update_ping_settings(&st, |mut cur| {
        if let Some(e) = enabled {
            cur.enabled = e;
        }
        if let Some(i) = interval {
            cur.interval = i;
        }
        if let Some(c) = count {
            cur.count = c;
        }
        Ok(cur)
    })
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_settings",
        Some(&body.to_string()),
    )
    .await;
    Ok(Json(admin_ping_settings(&st).await?))
}

async fn post_target(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<TargetBody>,
) -> Result<Json<Value>, AppError> {
    let id = format!("custom-{}", random_id(16));
    let target = build_target(id, body)?;
    let target_clone = target.clone();
    update_ping_settings(&st, move |mut cur| {
        if cur.targets.len() >= 200 {
            return Err(AppError::bad_request(t("probe.targetLimit")));
        }
        if cur
            .targets
            .iter()
            .any(|item| item.host == target_clone.host && item.port == target_clone.port)
        {
            return Err(AppError::bad_request(t("probe.duplicateTarget")));
        }
        cur.targets.push(target_clone);
        Ok(cur)
    })
    .await?;
    let label = target.name.as_deref().unwrap_or(&target.host);
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_target_save",
        Some(label),
    )
    .await;
    Ok(Json(json!(target)))
}

async fn patch_target(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    Json(body): Json<TargetBody>,
) -> Result<Json<Value>, AppError> {
    if id.is_empty() || id.len() > 32 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let target = build_target(id.clone(), body)?;
    let target_clone = target.clone();
    update_ping_settings(&st, move |mut cur| {
        if cur.targets.iter().any(|item| {
            item.id != id && item.host == target_clone.host && item.port == target_clone.port
        }) {
            return Err(AppError::bad_request(t("probe.duplicateTarget")));
        }
        let pos = cur
            .targets
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| AppError::not_found(t("probe.targetMissing")))?;
        cur.targets[pos] = target_clone;
        Ok(cur)
    })
    .await?;
    let label = target.name.as_deref().unwrap_or(&target.host);
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_target_save",
        Some(label),
    )
    .await;
    Ok(Json(json!(target)))
}

async fn delete_target(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    if id.is_empty() || id.len() > 32 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let id_c = id.clone();
    update_ping_settings(&st, move |mut cur| {
        let before = cur.targets.len();
        cur.targets.retain(|item| item.id != id_c);
        if cur.targets.len() == before {
            return Err(AppError::not_found(t("probe.targetMissing")));
        }
        Ok(cur)
    })
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_target_delete",
        Some(&id),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddObjectBody {
    node_id: i32,
}

async fn post_object(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<AddObjectBody>,
) -> Result<Json<Value>, AppError> {
    if body.node_id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let name = change_ping_object(&st, body.node_id, "add").await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_object_add",
        Some(&name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ToggleObjectBody {
    enabled: bool,
}

async fn patch_object(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<ToggleObjectBody>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let name = change_ping_object(&st, id, if body.enabled { "enable" } else { "disable" }).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_object_toggle",
        Some(&format!("{name}: {}", body.enabled)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_object(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let name = change_ping_object(&st, id, "remove").await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ping_object_delete",
        Some(&name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/ping", get(get_ping).patch(patch_ping))
        .route("/api/admin/ping/targets", post(post_target))
        .route(
            "/api/admin/ping/targets/{id}",
            patch(patch_target).delete(delete_target),
        )
        .route("/api/admin/ping/objects", post(post_object))
        .route(
            "/api/admin/ping/objects/{id}",
            patch(patch_object).delete(delete_object),
        )
}
