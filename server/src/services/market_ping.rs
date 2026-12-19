use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rand::rngs::OsRng;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db_params;
use crate::error::AppError;
use crate::ip::is_ipv4;
use crate::services::agent::get_host_report;
use crate::services::agent::instance_ping::{instance_ping_job, InstancePingJob};
use crate::services::gateway::is_mock_node;
use crate::services::models::{InstanceRow, IpAddressRow, NodeRow};
use crate::services::ping_settings::{
    active_ping_targets, builtin_ping_targets, find_ping_target, get_ping_settings,
    market_ping_verdict, ping_region_needs_isp, MarketPingVerification, PingResultDTO, PingTarget,
    MARKET_PING_CONTROLS, PING_ISPS,
};
use crate::services::tasks::{enqueue_task, EnqueueOptions};
use crate::shared::iso;
use crate::state::AppState;

const RESULT_TIMEOUT_MS: i64 = 4 * 60_000;
const START_TIMEOUT_MS: i64 = 3 * 60_000;
const POLL_MS: u64 = 2_000;

fn jobs_key(node_id: i32) -> String {
    format!("market:ping:jobs:{node_id}")
}

fn flow_key(listing_id: i32) -> String {
    format!("market:ping:flow:{listing_id}")
}

fn is_dedicated(inst_type: &str) -> bool {
    inst_type == "KVM_IPV4"
}

fn mock_delay_ms() -> u64 {
    if cfg!(test) || std::env::var("NODE_ENV").as_deref() == Ok("test") {
        0
    } else {
        3_000
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPing {
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    requested_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tested_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    results: Option<Vec<PingResultDTO>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<PingTarget>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verification: Option<MarketPingVerification>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListingJobTarget {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub mainland: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListingJobControl {
    pub id: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAgentJob {
    #[serde(flatten)]
    base: InstancePingJob,
    request_id: String,
    targets: Vec<AgentListingJobTarget>,
    controls: Vec<AgentListingJobControl>,
    count: i32,
    exp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListingJobWire {
    #[serde(flatten)]
    pub base: InstancePingJob,
    pub request_id: String,
    pub targets: Vec<AgentListingJobTarget>,
    pub controls: Vec<AgentListingJobControl>,
    pub count: i32,
}

fn read_ping(v: Option<&Value>) -> Option<StoredPing> {
    let val = v?;
    let mut p: StoredPing = serde_json::from_value(val.clone()).ok()?;
    if p.status.is_empty() || p.requested_at.is_empty() {
        return None;
    }
    if p.status == "PENDING" {
        if let Ok(req_at) = DateTime::parse_from_rfc3339(&p.requested_at) {
            if Utc::now().timestamp_millis() - req_at.timestamp_millis()
                > START_TIMEOUT_MS + RESULT_TIMEOUT_MS + 60_000
            {
                p.status = "FAILED".to_string();
                p.reason = Some("timeout".to_string());
            }
        }
    }
    Some(p)
}

fn summary_value(p: &StoredPing) -> Value {
    let results = if p.status == "DONE" {
        p.results.as_deref().unwrap_or(&[])
    } else {
        &[]
    };
    let verdict_obj = if p.status == "DONE" {
        let verif = if p.method.as_deref() == Some("icmp") && p.via.as_deref() != Some("mock") {
            p.verification.as_ref()
        } else {
            None
        };
        let fallback_targets;
        let targets_slice: &[PingTarget] = match p.targets.as_deref() {
            Some(t) => t,
            None => {
                fallback_targets = builtin_ping_targets();
                &fallback_targets
            }
        };
        let mut v = market_ping_verdict(results, targets_slice, verif);
        if p.method.as_deref() != Some("icmp") {
            v.verdict = "UNKNOWN".to_string();
        }
        Some(v)
    } else {
        None
    };

    let mut fastest = Vec::new();
    for isp in ["CT", "CM", "CU"] {
        let mut best: Option<(String, String, f64)> = None;
        for r in results {
            let Some(lat) = r.latency else { continue };
            let Some(target) = find_ping_target(&r.id, p.targets.as_deref()) else {
                continue;
            };
            if target.isp.as_deref() != Some(isp) {
                continue;
            }
            if best.as_ref().is_none_or(|b| lat < b.2) {
                best = Some((target.province, target.province_en, lat));
            }
        }
        if let Some((province, province_en, latency)) = best {
            fastest.push(json!({
                "isp": isp,
                "province": province,
                "provinceEn": province_en,
                "latency": latency,
            }));
        }
    }

    json!({
        "status": p.status,
        "reason": if p.status == "FAILED" { Some(p.reason.clone().unwrap_or_else(|| "error".to_string())) } else { None },
        "requestedAt": p.requested_at,
        "testedAt": p.tested_at,
        "verdict": verdict_obj.as_ref().map(|v| v.verdict.as_str()),
        "reachable": verdict_obj.as_ref().map(|v| v.reachable).unwrap_or(0),
        "total": verdict_obj.as_ref().map(|v| v.total).unwrap_or(0),
        "failedProvinces": verdict_obj.as_ref().map(|v| v.failed_provinces.len()).unwrap_or(0),
        "fastest": fastest,
    })
}

/// 商品卡片上的拨测摘要
pub fn ping_summary(v: Option<&Value>) -> Option<Value> {
    read_ping(v).map(|p| summary_value(&p))
}

/// 拨测快照详情
pub fn ping_detail(v: Option<&Value>, inst_type: &str) -> Option<Value> {
    let p = read_ping(v)?;
    let mut obj = summary_value(&p);
    if let Some(m) = obj.as_object_mut() {
        m.insert("method".to_string(), json!(p.method));
        m.insert("via".to_string(), json!(p.via));
        m.insert(
            "ipv4".to_string(),
            json!(if is_dedicated(inst_type) {
                "DEDICATED"
            } else {
                "NAT"
            }),
        );
        m.insert(
            "results".to_string(),
            json!(if p.status == "DONE" {
                p.results.unwrap_or_default()
            } else {
                Vec::new()
            }),
        );
        if let Some(targets) = p.targets {
            m.insert("targets".to_string(), json!(targets));
        }
    }
    Some(obj)
}

async fn save_ping(state: &AppState, listing_id: i32, ping: &StoredPing) -> Result<(), AppError> {
    let val = serde_json::to_value(ping).map_err(AppError::internal)?;
    let now = Utc::now();
    if ping.status == "DONE" {
        state
            .db
            .execute(
                r#"UPDATE "MarketListing" SET "ping" = $1, "published" = true, "updatedAt" = $2
                   WHERE "id" = $3 AND "status" = 'ACTIVE'"#,
                db_params![val, now, listing_id],
            )
            .await?;
    } else {
        state
            .db
            .execute(
                r#"UPDATE "MarketListing" SET "ping" = $1, "updatedAt" = $2
                   WHERE "id" = $3 AND "status" = 'ACTIVE'"#,
                db_params![val, now, listing_id],
            )
            .await?;
    }
    Ok(())
}

async fn current_ping(state: &AppState, listing_id: i32) -> Option<StoredPing> {
    let row = state
        .db
        .query_opt(
            r#"SELECT "ping" FROM "MarketListing" WHERE "id" = $1"#,
            db_params![listing_id],
        )
        .await
        .ok()??;
    let v = row.opt_json("ping");
    read_ping(v.as_ref())
}

pub fn can_retry(status: &str, published: bool, ping: Option<&Value>) -> bool {
    if status != "ACTIVE" || published {
        return false;
    }
    match read_ping(ping) {
        None => true,
        Some(p) => p.status == "FAILED",
    }
}

fn mock_results(targets: &[PingTarget]) -> Vec<PingResultDTO> {
    let mut rng = OsRng;
    let base: f64 = 120.0 + rng.r#gen::<f64>() * 60.0;
    targets
        .iter()
        .map(|t| {
            let isp_idx = t
                .isp
                .as_deref()
                .and_then(|s| PING_ISPS.iter().position(|&x| x == s))
                .map(|i| (i as f64) * 8.0)
                .unwrap_or(0.0);
            let lat = ((base + isp_idx + rng.r#gen::<f64>() * 40.0) * 10.0).round() / 10.0;
            PingResultDTO {
                id: t.id.clone(),
                latency: Some(lat),
                loss: 0.0,
                target_ip: None,
                error: None,
            }
        })
        .collect()
}

/// 上架（或重新拨测）时开始拨测，不等待结果；返回 defer_stop
pub async fn begin_listing_ping(
    state: &AppState,
    listing_id: i32,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    user_id: i32,
) -> bool {
    match start_ping(state, listing_id, inst, node, ip_addr, user_id).await {
        Ok(defer_stop) => defer_stop,
        Err(err) => {
            let _ = save_ping(
                state,
                listing_id,
                &StoredPing {
                    status: "FAILED".to_string(),
                    reason: Some("error".to_string()),
                    requested_at: iso(Utc::now()),
                    tested_at: None,
                    method: None,
                    via: None,
                    results: None,
                    targets: None,
                    request_id: None,
                    verification: None,
                    error: Some(err.message.chars().take(300).collect()),
                },
            )
            .await;
            false
        }
    }
}

async fn start_ping(
    state: &AppState,
    listing_id: i32,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    user_id: i32,
) -> Result<bool, AppError> {
    let now = iso(Utc::now());
    let fail = |reason: &str| {
        let ping = StoredPing {
            status: "FAILED".to_string(),
            reason: Some(reason.to_string()),
            requested_at: now.clone(),
            tested_at: None,
            method: None,
            via: None,
            results: None,
            targets: None,
            request_id: None,
            verification: None,
            error: None,
        };
        async move {
            save_ping(state, listing_id, &ping).await?;
            Ok::<bool, AppError>(false)
        }
    };
    let dedicated = is_dedicated(&inst.r#type);
    let base_job = instance_ping_job(listing_id, inst, node, ip_addr);
    if (!dedicated && node.network_mode == "IPV6_ONLY") || !is_ipv4(&base_job.ip) {
        return fail("noIpv4").await;
    }
    let settings = get_ping_settings(state, false).await;
    let targets = active_ping_targets(&settings);
    if targets.is_empty() {
        return fail("error").await;
    }

    if is_mock_node(node) {
        let delay = mock_delay_ms();
        let mock_ping = StoredPing {
            status: "DONE".to_string(),
            reason: None,
            requested_at: now.clone(),
            tested_at: Some(iso(Utc::now())),
            method: Some("icmp".to_string()),
            via: Some("mock".to_string()),
            results: Some(mock_results(&targets)),
            targets: Some(targets),
            request_id: None,
            verification: None,
            error: None,
        };
        if delay == 0 {
            save_ping(state, listing_id, &mock_ping).await?;
        } else {
            save_ping(
                state,
                listing_id,
                &StoredPing {
                    status: "PENDING".to_string(),
                    reason: None,
                    requested_at: now,
                    tested_at: None,
                    method: None,
                    via: None,
                    results: None,
                    targets: None,
                    request_id: None,
                    verification: None,
                    error: None,
                },
            )
            .await?;
            let st = state.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let mut done = mock_ping;
                done.tested_at = Some(iso(Utc::now()));
                let _ = save_ping(&st, listing_id, &done).await;
            });
        }
        return Ok(false);
    }

    let report = get_host_report(&state.kv, node.id).await;
    let ok_agent = report
        .as_ref()
        .is_some_and(|r| r.online && r.capabilities.iter().any(|c| c == "listing-ping-v2"));
    if !ok_agent {
        return fail("agent").await;
    }

    let request_id = Uuid::new_v4().to_string();
    save_ping(
        state,
        listing_id,
        &StoredPing {
            status: "PENDING".to_string(),
            reason: None,
            requested_at: now,
            tested_at: None,
            method: None,
            via: None,
            results: None,
            targets: Some(targets.clone()),
            request_id: Some(request_id.clone()),
            verification: None,
            error: None,
        },
    )
    .await?;

    let st = state.clone();
    let inst_c = inst.clone();
    let node_c = node.clone();
    let ip_c = ip_addr.cloned();
    let count = settings.count.clamp(2, 4);
    tokio::spawn(async move {
        if let Err(e) = run_flow(
            &st,
            listing_id,
            &inst_c,
            &node_c,
            ip_c.as_ref(),
            user_id,
            &request_id,
            targets,
            count,
        )
        .await
        {
            if let Some(mut cur) = current_ping(&st, listing_id).await {
                if cur.request_id.as_deref() == Some(&request_id) && cur.status == "PENDING" {
                    cur.status = "FAILED".to_string();
                    cur.reason = Some("error".to_string());
                    cur.error = Some(e.message.chars().take(300).collect());
                    let _ = save_ping(&st, listing_id, &cur).await;
                }
            }
        }
    });

    Ok(dedicated)
}

#[allow(clippy::too_many_arguments)]
async fn run_flow(
    state: &AppState,
    listing_id: i32,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    user_id: i32,
    request_id: &str,
    targets: Vec<PingTarget>,
    count: i32,
) -> Result<(), AppError> {
    let fk = flow_key(listing_id);
    let ttl_secs = ((START_TIMEOUT_MS + RESULT_TIMEOUT_MS + 60_000) / 1000) as u64;
    let mut locked = false;
    for _ in 0..6 {
        if state
            .kv
            .set_nx_ex(&fk, request_id, ttl_secs)
            .await
            .unwrap_or(false)
        {
            locked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
    }
    if !locked {
        if let Some(mut p) = current_ping(state, listing_id).await {
            if p.request_id.as_deref() == Some(request_id) {
                p.status = "FAILED".to_string();
                p.reason = Some("timeout".to_string());
                let _ = save_ping(state, listing_id, &p).await;
            }
        }
        return Ok(());
    }
    let dedicated = is_dedicated(&inst.r#type);
    let Some(pending) = current_ping(state, listing_id).await else {
        let _ = state.kv.del(&fk).await;
        return Ok(());
    };
    if pending.request_id.as_deref() != Some(request_id) || pending.status != "PENDING" {
        let _ = state.kv.del(&fk).await;
        return Ok(());
    }

    let body_res: Result<(), AppError> = async {
        if dedicated && inst.status != "RUNNING" {
            enqueue_task(
                state,
                EnqueueOptions::new(inst.id, "START")
                    .with_user(Some(user_id))
                    .non_exclusive(),
            )
            .await?;
            if !wait_running(state, inst.id).await {
                let mut failed = pending.clone();
                failed.status = "FAILED".to_string();
                failed.reason = Some("start".to_string());
                save_ping(state, listing_id, &failed).await?;
                return Ok(());
            }
        }
        let active = state
            .db
            .query_opt(
                r#"SELECT "status" FROM "MarketListing" WHERE "id" = $1"#,
                db_params![listing_id],
            )
            .await?
            .map(|r| r.str("status"));
        if active.as_deref() != Some("ACTIVE") {
            return Ok(());
        }
        let job = StoredAgentJob {
            base: instance_ping_job(listing_id, inst, node, ip_addr),
            request_id: request_id.to_string(),
            targets: targets
                .iter()
                .map(|t| AgentListingJobTarget {
                    id: t.id.clone(),
                    host: t.host.clone(),
                    port: t.port,
                    mainland: ping_region_needs_isp(&t.province),
                })
                .collect(),
            controls: MARKET_PING_CONTROLS
                .iter()
                .map(|&(id, host, port)| AgentListingJobControl {
                    id: id.to_string(),
                    host: host.to_string(),
                    port,
                })
                .collect(),
            count,
            exp: Utc::now().timestamp_millis() + RESULT_TIMEOUT_MS,
        };
        let raw = serde_json::to_string(&job).map_err(AppError::internal)?;
        state
            .kv
            .hset(&jobs_key(node.id), &listing_id.to_string(), &raw)
            .await
            .map_err(AppError::internal)?;

        let deadline = Utc::now().timestamp_millis() + RESULT_TIMEOUT_MS;
        while Utc::now().timestamp_millis() < deadline {
            tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
            let Some(p) = current_ping(state, listing_id).await else {
                return Ok(());
            };
            if p.status != "PENDING" || p.request_id.as_deref() != Some(request_id) {
                return Ok(());
            }
            let st = state
                .db
                .query_opt(
                    r#"SELECT "status" FROM "MarketListing" WHERE "id" = $1"#,
                    db_params![listing_id],
                )
                .await?
                .map(|r| r.str("status"));
            if st.as_deref() != Some("ACTIVE") {
                return Ok(());
            }
        }
        let _ = state
            .kv
            .hdel(&jobs_key(node.id), &listing_id.to_string())
            .await;
        let mut failed = pending.clone();
        failed.status = "FAILED".to_string();
        failed.reason = Some("timeout".to_string());
        save_ping(state, listing_id, &failed).await?;
        Ok(())
    }
    .await;

    if let Err(e) = body_res {
        if let Some(cur) = current_ping(state, listing_id).await {
            if cur.request_id.as_deref() == Some(request_id) && cur.status == "PENDING" {
                let mut failed = pending.clone();
                failed.status = "FAILED".to_string();
                failed.reason = Some("error".to_string());
                failed.error = Some(e.message.chars().take(300).collect());
                let _ = save_ping(state, listing_id, &failed).await;
            }
        }
    }

    // cleanup
    if let Ok(all) = state.kv.hgetall(&jobs_key(node.id)).await {
        if let Some(raw) = all.get(&listing_id.to_string()) {
            if let Ok(job) = serde_json::from_str::<StoredAgentJob>(raw) {
                if job.request_id == request_id {
                    let _ = state
                        .kv
                        .hdel(&jobs_key(node.id), &listing_id.to_string())
                        .await;
                }
            }
        }
    }
    if dedicated
        && current_ping(state, listing_id)
            .await
            .and_then(|p| p.request_id)
            .as_deref()
            == Some(request_id)
    {
        stop_if_listed(state, listing_id, inst.id, user_id).await;
    }
    let _ = state.kv.del(&fk).await;
    Ok(())
}

async fn wait_running(state: &AppState, instance_id: i32) -> bool {
    let deadline = Utc::now().timestamp_millis() + START_TIMEOUT_MS;
    while Utc::now().timestamp_millis() < deadline {
        tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
        let Ok(Some(r)) = state
            .db
            .query_opt(
                r#"SELECT "status" FROM "Instance" WHERE "id" = $1"#,
                db_params![instance_id],
            )
            .await
        else {
            return false;
        };
        let st = r.str("status");
        if st == "RUNNING" {
            return true;
        }
        if st == "ERROR" {
            return false;
        }
    }
    false
}

async fn stop_if_listed(state: &AppState, listing_id: i32, instance_id: i32, user_id: i32) {
    let Ok(Some(r)) = state
        .db
        .query_opt(
            r#"SELECT m."status" AS "mStatus", i."status" AS "iStatus"
               FROM "MarketListing" m
               INNER JOIN "Instance" i ON i."id" = m."instanceId"
               WHERE m."id" = $1"#,
            db_params![listing_id],
        )
        .await
    else {
        return;
    };
    if r.str("mStatus") != "ACTIVE" || r.str("iStatus") == "STOPPED" {
        return;
    }
    let _ = enqueue_task(
        state,
        EnqueueOptions::new(instance_id, "STOP")
            .with_user(Some(user_id))
            .non_exclusive(),
    )
    .await;
}

/// 面板启动时恢复中断的拨测
pub async fn recover_listing_pings(state: &AppState) -> Result<(), AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT m."id", m."sellerId", m."ping", i."id" AS "instId", i."type" AS "instType"
               FROM "MarketListing" m
               INNER JOIN "Instance" i ON i."id" = m."instanceId"
               WHERE m."status" = 'ACTIVE'"#,
            db_params![],
        )
        .await?;
    for r in rows {
        let Some(ping_val) = r.opt_json("ping") else {
            continue;
        };
        let Ok(p) = serde_json::from_value::<StoredPing>(ping_val) else {
            continue;
        };
        if p.status != "PENDING" || p.requested_at.is_empty() {
            continue;
        }
        let listing_id = r.i32("id");
        let seller_id = r.i32("sellerId");
        let inst_id = r.i32("instId");
        let inst_type = r.str("instType");
        let requested_at = p.requested_at.clone();
        let req_id = p.request_id.clone();
        let st = state.clone();
        tokio::spawn(async move {
            let fk = flow_key(listing_id);
            let ttl = ((START_TIMEOUT_MS + RESULT_TIMEOUT_MS + 60_000) / 1000) as u64;
            if !st
                .kv
                .set_nx_ex(&fk, req_id.as_deref().unwrap_or("legacy"), ttl)
                .await
                .unwrap_or(false)
            {
                return;
            }
            let start_ms = DateTime::parse_from_rfc3339(&requested_at)
                .map(|d| d.timestamp_millis())
                .unwrap_or(0);
            let deadline = start_ms + START_TIMEOUT_MS + RESULT_TIMEOUT_MS;
            while Utc::now().timestamp_millis() < deadline {
                let Some(cur) = current_ping(&st, listing_id).await else {
                    break;
                };
                if cur.status != "PENDING"
                    || cur.request_id != req_id
                    || cur.requested_at != requested_at
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(POLL_MS * 2)).await;
            }
            if let Some(mut cur) = current_ping(&st, listing_id).await {
                if cur.request_id == req_id && cur.requested_at == requested_at {
                    if cur.status == "PENDING" {
                        cur.status = "FAILED".to_string();
                        cur.reason = Some("timeout".to_string());
                        let _ = save_ping(&st, listing_id, &cur).await;
                    }
                    if is_dedicated(&inst_type) {
                        stop_if_listed(&st, listing_id, inst_id, seller_id).await;
                    }
                }
            }
            let _ = st.kv.del(&fk).await;
        });
    }
    Ok(())
}

/// 上报回复里下发的拨测任务（只发未过期的，顺便清理过期任务）
pub async fn agent_listing_jobs(state: &AppState, node_id: i32) -> Vec<AgentListingJobWire> {
    let Ok(all) = state.kv.hgetall(&jobs_key(node_id)).await else {
        return Vec::new();
    };
    let now_ms = Utc::now().timestamp_millis();
    let mut out = Vec::new();
    for (id, raw) in all {
        let parsed = serde_json::from_str::<StoredAgentJob>(&raw).ok();
        let Some(job) = parsed else {
            let _ = state.kv.hdel(&jobs_key(node_id), &id).await;
            continue;
        };
        if job.exp < now_ms {
            let _ = state.kv.hdel(&jobs_key(node_id), &id).await;
            continue;
        }
        if job.request_id.is_empty() {
            continue;
        }
        out.push(AgentListingJobWire {
            base: job.base,
            request_id: job.request_id,
            targets: job.targets,
            controls: job.controls,
            count: job.count,
        });
    }
    out.truncate(5);
    out
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawPingRow {
    pub id: String,
    pub latency: Option<f64>,
    pub loss: f64,
    #[serde(default)]
    pub target_ip: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawVerification {
    #[serde(default)]
    pub results: Vec<RawPingRow>,
    #[serde(default)]
    pub controls: Vec<RawPingRow>,
    #[serde(default)]
    pub confirmation_controls: Vec<RawPingRow>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListingPingInput {
    pub id: i32,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub ip: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub via: Option<String>,
    #[serde(default)]
    pub results: Option<Vec<RawPingRow>>,
    #[serde(default)]
    pub verification: Option<RawVerification>,
    #[serde(default)]
    pub error: Option<String>,
}

fn normalize_rows(rows: &[RawPingRow], expected_ids: &HashSet<&str>) -> Vec<PingResultDTO> {
    let mut map: HashMap<String, Option<PingResultDTO>> = HashMap::new();
    for r in rows {
        if !expected_ids.contains(r.id.as_str()) {
            continue;
        }
        let valid = !map.contains_key(&r.id)
            && r.error.as_deref().unwrap_or("").is_empty()
            && r.target_ip.as_deref().is_none_or(is_ipv4)
            && r.loss.is_finite()
            && r.loss >= 0.0
            && r.loss <= 100.0
            && match r.latency {
                None => r.loss == 100.0,
                Some(lat) => lat.is_finite() && lat >= 0.0 && r.loss < 100.0,
            };
        let val = if valid {
            Some(PingResultDTO {
                id: r.id.clone(),
                latency: r.latency.map(|l| (l * 10.0).round() / 10.0),
                loss: r.loss,
                target_ip: r.target_ip.clone().filter(|s| !s.is_empty()),
                error: None,
            })
        } else {
            None
        };
        map.insert(r.id.clone(), val);
    }
    map.into_values().flatten().collect()
}

/// 保存 Agent 回传的拨测结果；不是这台宿主机的任务时返回 false
pub async fn save_agent_listing_ping(
    state: &AppState,
    node_id: i32,
    input: AgentListingPingInput,
) -> Result<bool, AppError> {
    let lock_key = format!("market-ping-result:{}", input.id);
    state
        .kv
        .with_app_lock(&lock_key, 15_000, || async {
            let all = state
                .kv
                .hgetall(&jobs_key(node_id))
                .await
                .unwrap_or_default();
            let Some(raw) = all.get(&input.id.to_string()) else {
                return Ok(false);
            };
            let Ok(job) = serde_json::from_str::<StoredAgentJob>(raw) else {
                return Ok(false);
            };
            if job.request_id.is_empty()
                || input.request_id.as_deref() != Some(job.request_id.as_str())
                || job.exp <= Utc::now().timestamp_millis()
            {
                return Ok(false);
            }
            let Some(cur) = current_ping(state, input.id).await else {
                return Ok(false);
            };
            if cur.status != "PENDING" || cur.request_id.as_deref() != Some(job.request_id.as_str())
            {
                return Ok(false);
            }
            let Some(listing_row) = state
                .db
                .query_opt(
                    r#"SELECT "status", "instanceId" FROM "MarketListing" WHERE "id" = $1"#,
                    db_params![input.id],
                )
                .await?
            else {
                return Ok(false);
            };
            if listing_row.str("status") != "ACTIVE" {
                return Ok(false);
            }
            let inst_id = listing_row.i32("instanceId");
            let Some(inst_row) = state
                .db
                .query_opt(
                    r#"SELECT * FROM "Instance" WHERE "id" = $1"#,
                    db_params![inst_id],
                )
                .await?
            else {
                return Ok(false);
            };
            let inst = InstanceRow::from_row(&inst_row);
            if inst.node_id != node_id {
                return Ok(false);
            }
            let Some(node_row) = state
                .db
                .query_opt(
                    r#"SELECT * FROM "Node" WHERE "id" = $1"#,
                    db_params![inst.node_id],
                )
                .await?
            else {
                return Ok(false);
            };
            let node = NodeRow::from_row(&node_row);
            let ip_row = state
                .db
                .query_opt(
                    r#"SELECT * FROM "IpAddress" WHERE "instanceId" = $1"#,
                    db_params![inst.id],
                )
                .await?
                .as_ref()
                .map(IpAddressRow::from_row);
            let source = instance_ping_job(input.id, &inst, &node, ip_row.as_ref());
            let via = input.via.as_deref().unwrap_or("");
            let valid_source = input.ip.as_deref() == Some(job.base.ip.as_str())
                && source.ip == job.base.ip
                && source.kind == job.base.kind
                && source.mac == job.base.mac
                && source.gateway == job.base.gateway
                && source.bridge == job.base.bridge
                && if job.base.kind == "nat" {
                    matches!(via, "local" | "default")
                } else {
                    inst.status == "RUNNING"
                        && if job.base.bridge.is_some() {
                            matches!(via, "local" | "spoof-l2")
                        } else {
                            matches!(via, "local" | "spoof")
                        }
                };

            let target_ids: HashSet<&str> = job.targets.iter().map(|t| t.id.as_str()).collect();
            let control_ids: HashSet<&str> = job.controls.iter().map(|c| c.id.as_str()).collect();
            let results = normalize_rows(input.results.as_deref().unwrap_or(&[]), &target_ids);
            let _ = state
                .kv
                .hdel(&jobs_key(node_id), &input.id.to_string())
                .await;

            if input.error.as_deref().is_some_and(|e| !e.is_empty())
                || input.method.as_deref() != Some("icmp")
                || !valid_source
                || results.len() != job.targets.len()
            {
                let mut failed = cur;
                failed.status = "FAILED".to_string();
                failed.reason = Some("error".to_string());
                failed.error = Some(
                    input
                        .error
                        .as_deref()
                        .unwrap_or("incomplete ICMP results or invalid source")
                        .chars()
                        .take(300)
                        .collect(),
                );
                save_ping(state, input.id, &failed).await?;
                return Ok(true);
            }

            let verification = input.verification.map(|v| MarketPingVerification {
                results: normalize_rows(&v.results, &target_ids),
                controls: normalize_rows(&v.controls, &control_ids),
                confirmation_controls: normalize_rows(&v.confirmation_controls, &control_ids),
            });
            let merged: Vec<PingResultDTO> = results
                .into_iter()
                .map(|r| {
                    if let Some(ref v) = verification {
                        if let Some(next) = v
                            .results
                            .iter()
                            .find(|n| n.id == r.id && n.latency.is_some())
                        {
                            return next.clone();
                        }
                    }
                    r
                })
                .collect();

            let mut done = cur;
            done.status = "DONE".to_string();
            done.tested_at = Some(iso(Utc::now()));
            done.method = Some("icmp".to_string());
            done.via = input.via;
            done.results = Some(merged);
            done.verification = verification;
            save_ping(state, input.id, &done).await?;
            Ok(true)
        })
        .await
}
