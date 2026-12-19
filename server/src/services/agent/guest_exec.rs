use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::pve::types::{ExecResult, PveGuestType};
use crate::services::agent::get_host_report;
use crate::services::models::InstanceRow;
use crate::shared::{is_vm_type, parse_ipv6_list};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuestJob {
    pub request_id: String,
    pub id: i32,
    pub name: String,
    pub vmid: i32,
    pub guest_type: PveGuestType,
    pub pve_node: String,
    pub host: String,
    pub password: String,
    pub command: Vec<String>,
    pub env: HashMap<String, String>,
    pub timeout: u64,
    pub deadline: i64,
    pub trust_epoch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredGuestJob {
    node_id: i32,
    deadline: i64,
    encrypted: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuestExecReply {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    #[serde(default)]
    pub error: bool,
}

fn queue_key(node_id: i32) -> String {
    format!("agent:guest-jobs:{node_id}")
}

fn result_key(request_id: &str) -> String {
    format!("agent:guest-result:{request_id}")
}

pub fn guest_agent_unavailable(message: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:agent.*(?:not.*running|isn't|unavailable|offline|connect|configured)|(?:connect|contact).*agent|not available for LXC|No QEMU guest agent)").unwrap()
    })
    .is_match(message)
}

pub async fn exec_via_host(
    state: &AppState,
    node_id: i32,
    name: &str,
    command: &[String],
    env: Option<&HashMap<String, String>>,
    timeout_sec: u64,
) -> Result<ExecResult, AppError> {
    exec_via_host_parts(&state.db, &state.kv, &state.crypto, node_id, name, command, env, timeout_sec).await
}

#[allow(clippy::too_many_arguments)]
pub async fn exec_via_host_parts(
    db: &crate::db::Db,
    kv: &crate::kv::KvStore,
    crypto: &crate::crypto::Crypto,
    node_id: i32,
    name: &str,
    command: &[String],
    env: Option<&HashMap<String, String>>,
    timeout_sec: u64,
) -> Result<ExecResult, AppError> {
    let numeric_vmid = name.parse::<i32>().ok();
    let row = if let Some(vmid) = numeric_vmid {
        db
            .query_opt(
                r#"SELECT i.*, n."pveNode" AS "nodePveNode", ip."address" AS "publicIpAddr"
                   FROM "Instance" i
                   INNER JOIN "Node" n ON n."id" = i."nodeId"
                   LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id"
                   WHERE i."nodeId" = $1 AND (i."name" = $2 OR i."vmid" = $3) AND i."status" = 'RUNNING'
                   LIMIT 1"#,
                db_params![node_id, name, vmid],
            )
            .await?
    } else {
        db
            .query_opt(
                r#"SELECT i.*, n."pveNode" AS "nodePveNode", ip."address" AS "publicIpAddr"
                   FROM "Instance" i
                   INNER JOIN "Node" n ON n."id" = i."nodeId"
                   LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id"
                   WHERE i."nodeId" = $1 AND i."name" = $2 AND i."status" = 'RUNNING'
                   LIMIT 1"#,
                db_params![node_id, name],
            )
            .await?
    };
    let report = get_host_report(kv, node_id).await;
    let Some(r) = row else {
        return Err(AppError::internal(t("guest.fallbackUnavailable")));
    };
    let inst = InstanceRow::from_row(&r);
    let pve_node = r.opt_str("nodePveNode").filter(|s| !s.is_empty()).unwrap_or_else(|| "pve".to_string());
    let public_ip = r.opt_str("publicIpAddr");
    let Some(vmid) = inst.vmid else {
        return Err(AppError::internal(t("guest.fallbackUnavailable")));
    };
    let cap_ok = report
        .as_ref()
        .is_some_and(|rep| rep.online && rep.capabilities.iter().any(|c| c == "guest-exec"));
    if !cap_ok {
        return Err(AppError::internal(t("guest.fallbackUnavailable")));
    }

    let vm = is_vm_type(&inst.r#type);
    let host = inst
        .private_ip
        .clone()
        .or(public_ip)
        .or_else(|| parse_ipv6_list(inst.public_ipv6.as_deref()).into_iter().next())
        .unwrap_or_default();
    if vm && (inst.root_password.is_none() || host.is_empty()) {
        return Err(AppError::internal(t("guest.fallbackUnavailable")));
    }
    let password = if vm {
        inst.root_password
            .as_deref()
            .and_then(|enc| crypto.decrypt(enc).ok())
            .unwrap_or_default()
    } else {
        String::new()
    };

    let deadline = Utc::now().timestamp_millis() + 100_000;
    let req_id = Uuid::new_v4().to_string();
    let job = GuestJob {
        request_id: req_id.clone(),
        id: inst.id,
        name: inst.name.clone(),
        vmid,
        guest_type: if vm { PveGuestType::Qemu } else { PveGuestType::Lxc },
        pve_node,
        host,
        password,
        command: command.to_vec(),
        env: env.cloned().unwrap_or_default(),
        timeout: timeout_sec.clamp(1, 60),
        deadline,
        trust_epoch: inst
            .last_reinstall_at
            .unwrap_or(inst.created_at)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    };
    let enc_job = crypto
        .encrypt(&serde_json::to_string(&job).map_err(AppError::internal)?)
        .map_err(AppError::internal)?;
    let stored = StoredGuestJob {
        node_id,
        deadline,
        encrypted: enc_job,
    };
    let stored_raw = serde_json::to_string(&stored).map_err(AppError::internal)?;
    kv
        .hset(&queue_key(node_id), &req_id, &stored_raw)
        .await
        .map_err(AppError::internal)?;
    let _ = kv.expire(&queue_key(node_id), 120).await;

    let res = async {
        while Utc::now().timestamp_millis() < deadline {
            if let Ok(Some(raw)) = kv.get(&result_key(&req_id)).await {
                let plain = crypto.decrypt(&raw).map_err(AppError::internal)?;
                let reply: GuestExecReply =
                    serde_json::from_str(&plain).map_err(AppError::internal)?;
                if reply.error {
                    return Err(AppError::internal(t("guest.failed")));
                }
                return Ok(ExecResult {
                    exit_code: reply.exit_code,
                    stdout: reply.stdout,
                    stderr: reply.stderr,
                });
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(AppError::internal(t("guest.failed")))
    }
    .await;

    let _ = kv.hdel(&queue_key(node_id), &req_id).await;
    let _ = kv.del(&result_key(&req_id)).await;
    res
}

pub async fn guest_jobs(state: &AppState, node_id: i32) -> Vec<GuestJob> {
    let all = state.kv.hgetall(&queue_key(node_id)).await.unwrap_or_default();
    let now = Utc::now().timestamp_millis();
    let mut jobs = Vec::new();
    for (id, raw) in all {
        let Ok(stored) = serde_json::from_str::<StoredGuestJob>(&raw) else { continue };
        if stored.deadline <= now {
            let _ = state.kv.hdel(&queue_key(node_id), &id).await;
            continue;
        }
        let Ok(plain) = state.crypto.decrypt(&stored.encrypted) else { continue };
        let Ok(job) = serde_json::from_str::<GuestJob>(&plain) else { continue };
        let inst_ok = state
            .db
            .query_opt(
                r#"SELECT "id" FROM "Instance" WHERE "id" = $1 AND "nodeId" = $2 AND "name" = $3 AND "status" = 'RUNNING'"#,
                db_params![job.id, node_id, job.name.clone()],
            )
            .await
            .ok()
            .flatten()
            .is_some();
        let has_result = state.kv.get(&result_key(&id)).await.ok().flatten().is_some();
        if inst_ok && !has_result {
            jobs.push(job);
            if jobs.len() == 2 {
                break;
            }
        }
    }
    jobs
}

pub async fn save_guest_result(
    state: &AppState,
    node_id: i32,
    request_id: &str,
    result: GuestExecReply,
) -> bool {
    let lock_key = format!("guest-result:{request_id}");
    state
        .kv
        .with_app_lock(&lock_key, 5_000, || async {
            let Some(raw) = state.kv.hget(&queue_key(node_id), request_id).await.ok().flatten() else {
                return Ok(false);
            };
            let Ok(stored) = serde_json::from_str::<StoredGuestJob>(&raw) else {
                return Ok(false);
            };
            if stored.node_id != node_id || stored.deadline <= Utc::now().timestamp_millis() {
                return Ok(false);
            }
            let payload = serde_json::to_string(&result).map_err(AppError::internal)?;
            let enc = state.crypto.encrypt(&payload).map_err(AppError::internal)?;
            let _ = state.kv.set_nx_ex(&result_key(request_id), &enc, 120).await;
            Ok(true)
        })
        .await
        .unwrap_or(false)
}
