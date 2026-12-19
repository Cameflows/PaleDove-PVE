use std::collections::HashSet;
use std::sync::OnceLock;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::random_token;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::pve::types::{PveConfig, PveInstance, PveRef};
use crate::services::instance_audit::{
    analyze_audit_data, build_audit_commands, encode_custom_rule_matches, load_audit_rule_library,
    parse_audit_connections, parse_audit_processes, parse_audit_startup_items,
    InstanceAuditRuleDTO,
};
use crate::services::models::{find_node_by_id, NodeRow};
use crate::services::node_ops::{list_host_instances, panel_id_of};
use crate::services::tasks::{enqueue_task, EnqueueOptions};
use crate::shared::iso;
use crate::state::AppState;
use crate::ws::terminal::{check_ws_origin, serve_terminal};

fn valid_inst_name(name: &str) -> Result<(), AppError> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if !RE
        .get_or_init(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,62}$").unwrap())
        .is_match(name)
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(())
}

async fn load_node(state: &AppState, id: i32) -> Result<NodeRow, AppError> {
    find_node_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))
}

fn remote_ref(inst: &PveInstance) -> PveRef {
    PveRef {
        vmid: Some(inst.vmid),
        name: inst.name.clone(),
        guest_type: Some(inst.guest_type),
    }
}

async fn unmanaged_instance(
    state: &AppState,
    node_id: i32,
    name: &str,
) -> Result<(NodeRow, PveInstance), AppError> {
    valid_inst_name(name)?;
    let node = load_node(state, node_id).await?;
    let pve = state.pve.get(&node.to_conn()).await;
    let inst = pve
        .get_instance(&PveRef::from_name(name))
        .await
        .map_err(|e| {
            if e.is_not_found() {
                AppError::not_found(t("ops.notOnNode"))
            } else {
                AppError::from(e)
            }
        })?;
    let pid = panel_id_of(Some(&inst.description));
    let rec = if let Some(panel_id) = pid {
        state
            .db
            .query_opt(
                r#"SELECT "hostname", "name", "vmid" FROM "Instance"
                   WHERE "nodeId" = $1 AND "status" <> 'DELETED'
                     AND ("name" = $2 OR "vmid" = $3 OR "id" = $4)
                   LIMIT 1"#,
                db_params![node.id, inst.name.clone(), inst.vmid, panel_id],
            )
            .await?
    } else {
        state
            .db
            .query_opt(
                r#"SELECT "hostname", "name", "vmid" FROM "Instance"
                   WHERE "nodeId" = $1 AND "status" <> 'DELETED'
                     AND ("name" = $2 OR "vmid" = $3)
                   LIMIT 1"#,
                db_params![node.id, inst.name.clone(), inst.vmid],
            )
            .await?
    };
    if let Some(r) = rec {
        if r.str("name") == inst.name || r.opt_i32("vmid") == Some(inst.vmid) {
            return Err(AppError::conflict(t_vars(
                "ops.managed",
                &[("hostname", &r.str("hostname"))],
            )));
        }
    }
    Ok((node, inst))
}

// ───────── Audit Rules ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuditRuleBody {
    name: Option<String>,
    category: Option<String>,
    risk: Option<String>,
    matches: Option<Vec<String>>,
    target_types: Option<Vec<String>>,
    match_type: Option<String>,
    pattern_text: Option<String>,
    case_sensitive: Option<bool>,
    description: Option<Option<String>>,
    recommendation: Option<Option<String>>,
    enabled: Option<bool>,
}

fn encode_rule_matches(body: &AuditRuleBody, cur: Option<&InstanceAuditRuleDTO>) -> Result<Value, AppError> {
    let target_types = body
        .target_types
        .clone()
        .or_else(|| cur.and_then(|c| c.target_types.clone()))
        .unwrap_or_else(|| vec!["process".to_string()]);
    let match_type = body
        .match_type
        .clone()
        .or_else(|| cur.and_then(|c| c.match_type.clone()))
        .unwrap_or_else(|| "contains".to_string());
    let raw_matches: Vec<String> = match &body.matches {
        Some(list) => {
            let mut seen = HashSet::new();
            let v: Vec<String> = list
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s.len() <= 80 && seen.insert(s.clone()))
                .collect();
            if v.len() > 50 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            v
        }
        None => cur.map(|c| c.matches.clone()).unwrap_or_default(),
    };
    let pattern_text = if match_type == "regex" {
        body.pattern_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| cur.and_then(|c| c.pattern_text.clone()).filter(|s| !s.trim().is_empty()))
            .or_else(|| raw_matches.first().cloned())
    } else {
        None
    };
    if match_type == "regex" {
        let Some(ref pat) = pattern_text else {
            return Err(AppError::bad_request(t("err.badRequest")));
        };
        if Regex::new(pat).is_err() {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    } else if raw_matches.is_empty() {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let case_sensitive = body
        .case_sensitive
        .or_else(|| cur.and_then(|c| c.case_sensitive))
        .unwrap_or(false);
    let description = match &body.description {
        Some(d) => d.clone(),
        None => cur.and_then(|c| c.description.clone()),
    };
    let recommendation = match &body.recommendation {
        Some(r) => r.clone(),
        None => cur.and_then(|c| c.recommendation.clone()),
    };
    Ok(json!(encode_custom_rule_matches(
        &raw_matches,
        Some(&target_types),
        Some(&match_type),
        pattern_text.as_deref(),
        Some(case_sensitive),
        description.as_deref(),
        recommendation.as_deref(),
    )))
}

async fn get_audit_rules(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(json!({ "rules": load_audit_rule_library(&st.db, true).await? })))
}

async fn post_audit_rule(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<AuditRuleBody>,
) -> Result<Json<Value>, AppError> {
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 80)
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
        .to_string();
    let category = body
        .category
        .as_deref()
        .filter(|c| matches!(*c, "MINING" | "PACKET" | "SCANNER" | "DDOS" | "PROXY"))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let risk = body
        .risk
        .as_deref()
        .filter(|r| matches!(*r, "HIGH" | "MEDIUM" | "LOW"))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let matches_val = encode_rule_matches(&body, None)?;
    let enabled = body.enabled.unwrap_or(true);
    let rule_key = format!("custom.{}", random_token(10));
    let now = Utc::now();
    st.db
        .execute(
            r#"INSERT INTO "InstanceAuditRule" ("ruleKey", "name", "category", "risk", "matches", "enabled", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            db_params![rule_key.clone(), name, category, risk, matches_val, enabled, now, now],
        )
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.audit_rule_create",
        Some(&rule_key),
    )
    .await;
    Ok(Json(json!({ "rules": load_audit_rule_library(&st.db, true).await? })))
}

async fn patch_audit_rule(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<AuditRuleBody>,
) -> Result<Json<Value>, AppError> {
    let existing = st
        .db
        .query_opt(
            r#"SELECT * FROM "InstanceAuditRule" WHERE "id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("ops.auditRuleNotFound")))?;
    let all = load_audit_rule_library(&st.db, true).await?;
    let current = all.iter().find(|r| r.database_id == Some(id));
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| existing.str("name"));
    let category = match body.category.as_deref() {
        Some(c) if matches!(c, "MINING" | "PACKET" | "SCANNER" | "DDOS" | "PROXY") => c.to_string(),
        Some(_) => return Err(AppError::bad_request(t("err.badRequest"))),
        None => existing.str("category"),
    };
    let risk = body
        .risk
        .as_deref()
        .filter(|r| matches!(*r, "HIGH" | "MEDIUM" | "LOW"))
        .map(ToString::to_string)
        .unwrap_or_else(|| existing.str("risk"));
    let enabled = body.enabled.unwrap_or_else(|| existing.bool("enabled"));
    let matches_val = encode_rule_matches(&body, current)?;
    st.db
        .execute(
            r#"UPDATE "InstanceAuditRule" SET "name" = $1, "category" = $2, "risk" = $3, "matches" = $4, "enabled" = $5, "updatedAt" = $6 WHERE "id" = $7"#,
            db_params![name, category, risk, matches_val, enabled, Utc::now(), id],
        )
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.audit_rule_update",
        Some(&existing.str("ruleKey")),
    )
    .await;
    Ok(Json(json!({ "rules": load_audit_rule_library(&st.db, true).await? })))
}

async fn delete_audit_rule(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let existing = st
        .db
        .query_opt(
            r#"SELECT "ruleKey" FROM "InstanceAuditRule" WHERE "id" = $1"#,
            db_params![id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("ops.auditRuleNotFound")))?;
    st.db
        .execute(
            r#"DELETE FROM "InstanceAuditRule" WHERE "id" = $1"#,
            db_params![id],
        )
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.audit_rule_delete",
        Some(&existing.str("ruleKey")),
    )
    .await;
    Ok(Json(json!({ "rules": load_audit_rule_library(&st.db, true).await? })))
}

// ───────── Host Ops ─────────

async fn get_host_instances(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    Ok(Json(list_host_instances(&st, &node).await?))
}

async fn get_host_instance_raw(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path((id, name)): Path<(i32, String)>,
) -> Result<Json<Value>, AppError> {
    valid_inst_name(&name)?;
    let node = load_node(&st, id).await?;
    let pve = st.pve.get(&node.to_conn()).await;
    let inst = pve
        .get_instance(&PveRef::from_name(&name))
        .await
        .map_err(|e| {
            if e.is_not_found() {
                AppError::not_found(t("ops.notOnNode"))
            } else {
                AppError::from(e)
            }
        })?;
    Ok(Json(json!({
        "vmid": inst.vmid,
        "guestType": inst.guest_type.as_str(),
        "description": inst.description,
        "config": inst.config,
        "devices": {},
        "profiles": [],
        "expandedConfig": inst.config,
        "expandedDevices": null,
    })))
}

async fn get_node_audit_rules(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    load_node(&st, id).await?;
    Ok(Json(json!({ "rules": load_audit_rule_library(&st.db, true).await? })))
}

#[derive(Deserialize)]
struct AuditBody {
    names: Vec<String>,
}

async fn post_node_audit(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<AuditBody>,
) -> Result<Json<Value>, AppError> {
    if body.names.is_empty() || body.names.len() > 100 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for n in &body.names {
        valid_inst_name(n)?;
        if seen.insert(n.clone()) {
            unique.push(n.clone());
        }
    }
    let node = load_node(&st, id).await?;
    let pve = st.pve.get(&node.to_conn()).await;
    let audit_rules = load_audit_rule_library(&st.db, false).await?;
    let checked_at = iso(Utc::now());
    let cmds = build_audit_commands();
    let unsup_re = Regex::new(r"(?i)agent|not supported|not running|not available|failed to connect|fallback").unwrap();

    let mut results = Vec::with_capacity(unique.len());
    for name in unique {
        match pve.get_instance(&PveRef::from_name(&name)).await {
            Ok(inst) => {
                if inst.status != "Running" {
                    results.push(json!({
                        "name": name,
                        "type": inst.kind,
                        "status": "STOPPED",
                        "message": t("ops.auditStopped"),
                        "findings": [],
                        "checkedAt": checked_at,
                    }));
                    continue;
                }
                let rf = remote_ref(&inst);
                let c_proc = vec!["/bin/sh".into(), "-c".into(), format!("LC_ALL=C {}", cmds.process)];
                let c_net = vec!["/bin/sh".into(), "-c".into(), format!("LC_ALL=C {}", cmds.network)];
                let c_start = vec!["/bin/sh".into(), "-c".into(), format!("LC_ALL=C {}", cmds.startup)];
                let (r_proc, r_net, r_start) = tokio::join!(
                    pve.exec(&rf, &c_proc, None, 20),
                    pve.exec(&rf, &c_net, None, 20),
                    pve.exec(&rf, &c_start, None, 20),
                );
                match (r_proc, r_net, r_start) {
                    (Ok(pe), Ok(ne), Ok(se)) => {
                        if pe.exit_code != 0 {
                            results.push(json!({
                                "name": name,
                                "type": inst.kind,
                                "status": "ERROR",
                                "message": t("ops.auditExecFailed"),
                                "findings": [],
                                "checkedAt": checked_at,
                            }));
                            continue;
                        }
                        let mut procs = parse_audit_processes(&pe.stdout, 100);
                        let mut conns = if ne.exit_code == 0 {
                            parse_audit_connections(&ne.stdout, 100)
                        } else {
                            Vec::new()
                        };
                        let mut startups = if se.exit_code == 0 {
                            parse_audit_startup_items(&se.stdout, 100)
                        } else {
                            Vec::new()
                        };
                        let (findings, summary) =
                            analyze_audit_data(&mut procs, &mut conns, &mut startups, &audit_rules);
                        results.push(json!({
                            "name": name,
                            "type": inst.kind,
                            "status": if findings.is_empty() { "CLEAN" } else { "SUSPICIOUS" },
                            "findings": findings,
                            "processes": procs,
                            "connections": conns,
                            "startupItems": startups,
                            "summary": summary,
                            "checkedAt": checked_at,
                        }));
                    }
                    (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                        let unsup = unsup_re.is_match(&e.message);
                        results.push(json!({
                            "name": name,
                            "type": inst.kind,
                            "status": if unsup { "UNSUPPORTED" } else { "ERROR" },
                            "message": if unsup { t("ops.auditUnsupported") } else { t("ops.auditExecFailed") },
                            "findings": [],
                            "checkedAt": checked_at,
                        }));
                    }
                }
            }
            Err(e) => {
                let msg = if e.is_not_found() {
                    t("ops.notOnNode")
                } else {
                    t("ops.auditExecFailed")
                };
                results.push(json!({
                    "name": name,
                    "type": "container",
                    "status": "ERROR",
                    "message": msg,
                    "findings": [],
                    "checkedAt": checked_at,
                }));
            }
        }
    }
    let suspicious = results
        .iter()
        .filter(|r| r.get("status").and_then(|v| v.as_str()) == Some("SUSPICIOUS"))
        .count();
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_ops_audit",
        Some(&format!("{} {} checked, {} suspicious", node.name, results.len(), suspicious)),
    )
    .await;
    Ok(Json(json!({
        "results": results,
        "rules": audit_rules,
        "checkedAt": checked_at,
    })))
}

#[derive(Deserialize, Default)]
struct TermQuery {
    #[serde(default)]
    cols: Option<u16>,
    #[serde(default)]
    rows: Option<u16>,
}

async fn ws_ops_terminal(
    State(st): State<AppState>,
    ctx: ReqCtx,
    headers: HeaderMap,
    AdminUser(admin): AdminUser,
    Path((id, name)): Path<(i32, String)>,
    Query(q): Query<TermQuery>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, AppError> {
    if let Err(msg) = check_ws_origin(&headers, false) {
        return Err(AppError::forbidden(msg));
    }
    valid_inst_name(&name)?;
    let node = load_node(&st, id).await?;
    let cols = q.cols.unwrap_or(80).clamp(10, 500);
    let rows = q.rows.unwrap_or(24).clamp(5, 200);
    Ok(ws.on_upgrade(move |socket| async move {
        let pve = st.pve.get(&node.to_conn()).await;
        let opened = match pve.get_instance(&PveRef::from_name(&name)).await {
            Ok(inst) if inst.status != "Running" => Ok(Err(t("terminal.notRunning"))),
            Ok(inst) => match pve.open_terminal(&remote_ref(&inst), cols, rows).await {
                Ok(h) => {
                    log_activity(
                        &st,
                        Some(&ctx.0.ip),
                        Some(admin.id),
                        "admin.node_ops_terminal",
                        Some(&format!("{} {}", node.name, inst.name)),
                    )
                    .await;
                    Ok(Ok(h))
                }
                Err(e) => Err(e.message),
            },
            Err(e) => Err(if e.is_not_found() { t("ops.notOnNode") } else { e.message }),
        };
        serve_terminal(socket, opened, false).await;
    }))
}

#[derive(Deserialize)]
struct StateBody {
    action: String,
}

async fn post_unmanaged_state(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, name)): Path<(i32, String)>,
    Json(body): Json<StateBody>,
) -> Result<Json<Value>, AppError> {
    let (node, inst) = unmanaged_instance(&st, id, &name).await?;
    let pve = st.pve.get(&node.to_conn()).await;
    let rf = remote_ref(&inst);
    match body.action.as_str() {
        "start" => pve.set_state(&rf, "start", false, 30).await?,
        "restart" => pve.set_state(&rf, "restart", false, 60).await?,
        "stop" => pve.set_state(&rf, "stop", false, 90).await?,
        "force_stop" => pve.set_state(&rf, "stop", true, 30).await?,
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        &format!("admin.node_ops_{}", body.action),
        Some(&format!("{} {}", node.name, inst.name)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn patch_unmanaged(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, name)): Path<(i32, String)>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let (node, inst) = unmanaged_instance(&st, id, &name).await?;
    let pve = st.pve.get(&node.to_conn()).await;
    let mut set = PveConfig::new();
    let mut del = Vec::new();
    if let Some(v) = obj.get("cpu") {
        if v.is_null() {
            del.push("cores".to_string());
        } else if let Some(n) = v.as_i64().filter(|&n| (1..=1024).contains(&n)) {
            set.insert("cores".to_string(), json!(n));
        } else {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    if let Some(v) = obj.get("memory") {
        if v.is_null() {
            del.push("memory".to_string());
        } else if let Some(n) = v.as_i64().filter(|&n| n >= 64) {
            set.insert("memory".to_string(), json!(n));
        } else {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    if let Some(b) = obj.get("autostart").and_then(|v| v.as_bool()) {
        set.insert("onboot".to_string(), json!(if b { 1 } else { 0 }));
    }
    if let Some(d) = obj.get("description").and_then(|v| v.as_str()) {
        set.insert("description".to_string(), json!(d.trim().chars().take(255).collect::<String>()));
    }
    if !set.is_empty() || !del.is_empty() {
        pve.update_config(&remote_ref(&inst), set, &del).await?;
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_ops_update",
        Some(&format!("{} {} {}", node.name, inst.name, raw)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_unmanaged(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, name)): Path<(i32, String)>,
) -> Result<Json<Value>, AppError> {
    let (node, inst) = unmanaged_instance(&st, id, &name).await?;
    let pve = st.pve.get(&node.to_conn()).await;
    let rf = remote_ref(&inst);
    if inst.status == "Running" {
        pve.set_state(&rf, "stop", true, 30).await?;
    }
    pve.delete_instance(&rf, true, &[]).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_ops_delete",
        Some(&format!("{} {}", node.name, inst.name)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
struct OpsBatchBody {
    #[serde(default)]
    ids: Option<Vec<i32>>,
    #[serde(default)]
    restart: bool,
}

async fn run_ops_batch(
    st: &AppState,
    ctx: &ReqCtx,
    admin_id: i32,
    node_id: i32,
    task_type: &str,
    ids: Option<Vec<i32>>,
    payload: Value,
) -> Result<Json<Value>, AppError> {
    let node = load_node(st, node_id).await?;
    let rows = st
        .db
        .query_all(
            r#"SELECT "id", "name", "vmid", "type", "hostname" FROM "Instance"
               WHERE "nodeId" = $1
                 AND "status" IN ('RUNNING', 'STOPPED', 'SUSPENDED', 'ERROR')
                 AND "provisionedAt" IS NOT NULL
               ORDER BY "id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let filter: Option<HashSet<i32>> = ids.map(|v| v.into_iter().collect());
    let list: Vec<_> = rows
        .into_iter()
        .filter(|r| filter.as_ref().is_none_or(|s| s.contains(&r.i32("id"))))
        .collect();
    if list.is_empty() {
        return Err(AppError::bad_request(t("ops.noInstances")));
    }
    let pve = st.pve.get(&node.to_conn()).await;
    let mut ok = 0usize;
    let mut failed = Vec::new();
    for r in &list {
        let iid = r.i32("id");
        let hostname = r.str("hostname");
        let rf = PveRef::from_instance(r.opt_i32("vmid"), r.str("name"), &r.str("type"));
        let res: Result<(), AppError> = async {
            if !pve.instance_exists(&rf).await? {
                return Err(AppError::not_found(t("ops.notOnNode")));
            }
            enqueue_task(
                st,
                EnqueueOptions::new(iid, task_type)
                    .with_user(Some(admin_id))
                    .with_payload(payload.clone()),
            )
            .await?;
            Ok(())
        }
        .await;
        match res {
            Ok(()) => ok += 1,
            Err(e) => failed.push(json!({ "id": iid, "hostname": hostname, "message": e.message })),
        }
    }
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(admin_id),
        &format!("admin.node_ops_{}", task_type.to_lowercase()),
        Some(&format!("{} {ok}/{}", node.name, list.len())),
    )
    .await;
    Ok(Json(json!({ "ok": ok, "failed": failed })))
}

async fn post_sync_baseline(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<OpsBatchBody>>,
) -> Result<Json<Value>, AppError> {
    let ids = body.and_then(|b| b.0.ids);
    run_ops_batch(&st, &ctx, admin.id, id, "SYNC_BASELINE", ids, json!({})).await
}

async fn post_repair_network(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<OpsBatchBody>>,
) -> Result<Json<Value>, AppError> {
    let b = body.map(|x| x.0).unwrap_or_default();
    run_ops_batch(
        &st,
        &ctx,
        admin.id,
        id,
        "REPAIR_NETWORK",
        b.ids,
        json!({ "restart": b.restart }),
    )
    .await
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/audit-rules", get(get_audit_rules).post(post_audit_rule))
        .route(
            "/api/admin/audit-rules/{id}",
            patch(patch_audit_rule).delete(delete_audit_rule),
        )
        .route("/api/admin/nodes/{id}/ops/instances", get(get_host_instances))
        .route(
            "/api/admin/nodes/{id}/ops/instances/{name}",
            get(get_host_instance_raw)
                .patch(patch_unmanaged)
                .delete(delete_unmanaged),
        )
        .route("/api/admin/nodes/{id}/ops/audit-rules", get(get_node_audit_rules))
        .route("/api/admin/nodes/{id}/ops/audit", post(post_node_audit))
        .route(
            "/api/admin/nodes/{id}/ops/instances/{name}/terminal",
            get(ws_ops_terminal),
        )
        .route(
            "/api/admin/nodes/{id}/ops/instances/{name}/state",
            post(post_unmanaged_state),
        )
        .route("/api/admin/nodes/{id}/ops/sync-baseline", post(post_sync_baseline))
        .route("/api/admin/nodes/{id}/ops/repair-network", post(post_repair_network))
}
