use std::collections::HashMap;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::services::agent::get_host_report;
use crate::services::agent::instance_ping::{instance_ping_job, InstancePingJob};
use crate::services::models::{find_instance_by_id, find_node_by_id, InstanceRow, IpAddressRow, NodeRow};
use crate::services::ping_settings::{builtin_ping_target, valid_ping_result, PingResultDTO};
use crate::state::AppState;

const TARGET_IDS: &[&str] = &["bj-ct", "bj-cu", "sh-cu", "sh-cm", "gd-ct", "gd-cm"];
const TIMEOUT_MS: i64 = 90_000;
const CACHE_SEC: u64 = 600;

fn key(id: i32) -> String {
    format!("switch:ipv4:v3:{id}")
}
fn jobs_key(node_id: i32) -> String {
    format!("switch:ipv4:jobs:{node_id}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceIpv4CheckDTO {
    pub status: String,
    pub method: Option<String>,
    pub reason: Option<String>,
    pub ipv4: Option<String>,
    pub reachable: usize,
    pub total: usize,
    pub requested_at: String,
    pub checked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeTarget {
    pub id: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeJob {
    #[serde(flatten)]
    pub base: InstancePingJob,
    pub request_id: String,
    pub targets: Vec<ProbeTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCheck {
    node_id: i32,
    signature: String,
    deadline: i64,
    job: ProbeJob,
    result: InstanceIpv4CheckDTO,
}

async fn load_inst(state: &AppState, id: i32) -> Result<(InstanceRow, NodeRow, Option<IpAddressRow>), AppError> {
    let inst = find_instance_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&state.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let ip_row = state
        .db
        .query_opt(r#"SELECT * FROM "IpAddress" WHERE "instanceId" = $1"#, db_params![id])
        .await?;
    Ok((inst, node, ip_row.as_ref().map(IpAddressRow::from_row)))
}

fn signature(inst: &InstanceRow, node: &NodeRow, ip_addr: Option<&IpAddressRow>) -> String {
    let base = instance_ping_job(inst.id, inst, node, ip_addr);
    let running = if inst.r#type == "KVM_IPV4" {
        Some(inst.status == "RUNNING")
    } else {
        None
    };
    json!({
        "base": base,
        "nodeId": node.id,
        "networkMode": node.network_mode,
        "running": running,
    })
    .to_string()
}

pub async fn check_ipv4(
    state: &AppState,
    instance_id: i32,
    fresh: bool,
) -> Result<InstanceIpv4CheckDTO, AppError> {
    let lock_key = format!("switch-ipv4:{instance_id}");
    state
        .kv
        .with_app_lock(&lock_key, 10_000, || async {
            let (inst, node, ip_addr) = load_inst(state, instance_id).await?;
            let fp = signature(&inst, &node, ip_addr.as_ref());
            let now_ms = Utc::now().timestamp_millis();
            if let Some(mut cached) = state
                .kv
                .get(&key(instance_id))
                .await
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<StoredCheck>(&s).ok())
            {
                if cached.signature == fp {
                    if cached.result.status == "pending" && cached.deadline > now_ms {
                        return Ok(cached.result);
                    }
                    if cached.result.status == "pending" {
                        cached.result.status = "unknown".to_string();
                        cached.result.reason = Some("timeout".to_string());
                        cached.result.checked_at = Some(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                        let _ = state.kv.hdel(&jobs_key(cached.node_id), &instance_id.to_string()).await;
                        if let Ok(raw) = serde_json::to_string(&cached) {
                            let _ = state.kv.set_ex(&key(instance_id), &raw, CACHE_SEC).await;
                        }
                    }
                    if !fresh {
                        return Ok(cached.result);
                    }
                }
            }

            let base = instance_ping_job(instance_id, &inst, &node, ip_addr.as_ref());
            let targets: Vec<ProbeTarget> = TARGET_IDS
                .iter()
                .filter_map(|id| builtin_ping_target(id))
                .map(|t| ProbeTarget {
                    id: t.id,
                    host: t.host,
                    port: t.port,
                })
                .collect();
            let job = ProbeJob {
                base: base.clone(),
                request_id: Uuid::new_v4().to_string(),
                targets,
            };
            let now_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let mut result = InstanceIpv4CheckDTO {
                status: "unknown".to_string(),
                method: None,
                reason: None,
                ipv4: if base.ip.is_empty() { None } else { Some(base.ip.clone()) },
                reachable: 0,
                total: 0,
                requested_at: now_iso.clone(),
                checked_at: Some(now_iso),
            };
            if (base.kind == "nat" && node.network_mode == "IPV6_ONLY")
                || (base.kind == "dedicated" && ip_addr.is_none())
            {
                result.reason = Some("noIpv4".to_string());
            } else {
                let report = get_host_report(&state.kv, inst.node_id).await;
                if !report.as_ref().is_some_and(|r| r.online) {
                    result.reason = Some("agentOffline".to_string());
                } else if !report
                    .as_ref()
                    .is_some_and(|r| r.capabilities.iter().any(|c| c == "ipv4-check"))
                {
                    result.reason = Some("agentUpgrade".to_string());
                } else {
                    result.status = "pending".to_string();
                    result.checked_at = None;
                }
            }

            let deadline = now_ms + TIMEOUT_MS;
            let check = StoredCheck {
                node_id: inst.node_id,
                signature: fp,
                deadline,
                job: job.clone(),
                result: result.clone(),
            };
            if let Ok(raw) = serde_json::to_string(&check) {
                let _ = state.kv.set_ex(&key(instance_id), &raw, CACHE_SEC).await;
            }
            if result.status == "pending" {
                let entry = json!({ "requestId": job.request_id, "deadline": deadline }).to_string();
                let _ = state
                    .kv
                    .hset(&jobs_key(inst.node_id), &instance_id.to_string(), &entry)
                    .await;
                let _ = state.kv.expire(&jobs_key(inst.node_id), CACHE_SEC).await;
            }
            Ok(result)
        })
        .await
}

pub async fn agent_ipv4_checks(state: &AppState, node_id: i32) -> Vec<ProbeJob> {
    let jobs = state.kv.hgetall(&jobs_key(node_id)).await.unwrap_or_default();
    let mut out = Vec::new();
    for id_str in jobs.keys() {
        let Ok(id) = id_str.parse::<i32>() else { continue };
        let lock_key = format!("switch-ipv4:{id}");
        let item = state
            .kv
            .with_app_lock(&lock_key, 10_000, || async {
                let Some(raw) = state.kv.hget(&jobs_key(node_id), id_str).await.ok().flatten() else {
                    return Ok(None);
                };
                let queued: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                let q_req = queued.get("requestId").and_then(|v| v.as_str()).unwrap_or("");
                let q_dl = queued.get("deadline").and_then(|v| v.as_i64()).unwrap_or(0);
                let check = state
                    .kv
                    .get(&key(id))
                    .await
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str::<StoredCheck>(&s).ok());
                let inst_pack = load_inst(state, id).await.ok();
                let valid = match (check, inst_pack) {
                    (Some(c), Some((inst, node, ip))) => {
                        inst.node_id == node_id
                            && c.signature == signature(&inst, &node, ip.as_ref())
                            && c.result.status == "pending"
                            && q_req == c.job.request_id
                            && q_dl > Utc::now().timestamp_millis()
                    }
                    _ => false,
                };
                if !valid {
                    let _ = state.kv.hdel(&jobs_key(node_id), id_str).await;
                    return Ok(None);
                }
                let c: StoredCheck = serde_json::from_str(
                    &state.kv.get(&key(id)).await.ok().flatten().unwrap_or_default(),
                )
                .map_err(AppError::internal)?;
                Ok(Some(c.job))
            })
            .await
            .ok()
            .flatten();
        if let Some(j) = item {
            out.push(j);
            if out.len() >= 5 {
                break;
            }
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIpv4CheckInput {
    pub id: i32,
    pub request_id: String,
    pub method: Option<String>,
    pub via: Option<String>,
    pub results: Option<Vec<PingResultDTO>>,
    pub error: Option<String>,
}

pub async fn save_agent_ipv4_check(
    state: &AppState,
    node_id: i32,
    input: AgentIpv4CheckInput,
) -> bool {
    let lock_key = format!("switch-ipv4:{}", input.id);
    state
        .kv
        .with_app_lock(&lock_key, 10_000, || async {
            let Some(mut check) = state
                .kv
                .get(&key(input.id))
                .await
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<StoredCheck>(&s).ok())
            else {
                return Ok(false);
            };
            if check.node_id != node_id
                || check.job.request_id != input.request_id
                || check.result.status != "pending"
                || check.deadline <= Utc::now().timestamp_millis()
            {
                return Ok(false);
            }
            let (inst, node, ip) = load_inst(state, input.id).await?;
            if inst.node_id != node_id || check.signature != signature(&inst, &node, ip.as_ref()) {
                return Ok(false);
            }

            let mut unique: HashMap<String, Option<PingResultDTO>> = HashMap::new();
            for r in input.results.unwrap_or_default() {
                if !TARGET_IDS.contains(&r.id.as_str()) {
                    continue;
                }
                if unique.contains_key(&r.id) {
                    unique.insert(r.id.clone(), None);
                } else if valid_ping_result(&r) {
                    unique.insert(r.id.clone(), Some(r));
                } else {
                    unique.insert(r.id.clone(), None);
                }
            }
            let results: Vec<PingResultDTO> = unique.into_values().flatten().collect();
            let reachable = results
                .iter()
                .filter(|r| r.latency.is_some() && r.loss < 100.0)
                .count();
            let valid_source = check.job.base.kind != "dedicated"
                || matches!(input.via.as_deref(), Some("local" | "default" | "spoof" | "spoof-l2"));
            let valid = input.error.as_deref().unwrap_or("").is_empty()
                && input.method.as_deref() == Some("icmp")
                && valid_source
                && results.len() == TARGET_IDS.len();
            let stopped = check.job.base.kind == "dedicated" && inst.status != "RUNNING";
            let status = if valid && reachable > 0 { "ok" } else { "unknown" };
            check.result.status = status.to_string();
            check.result.method = if valid { Some("icmp".to_string()) } else { None };
            check.result.reason = if status == "unknown" {
                Some(if !valid {
                    "error"
                } else if stopped {
                    "notRunning"
                } else {
                    "icmpOnly"
                }
                .to_string())
            } else {
                None
            };
            check.result.reachable = if valid { reachable } else { 0 };
            check.result.total = if valid { results.len() } else { 0 };
            check.result.checked_at = Some(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            if let Ok(raw) = serde_json::to_string(&check) {
                let _ = state.kv.set_ex(&key(input.id), &raw, CACHE_SEC).await;
            }
            let _ = state.kv.hdel(&jobs_key(node_id), &input.id.to_string()).await;
            Ok(true)
        })
        .await
        .unwrap_or(false)
}
