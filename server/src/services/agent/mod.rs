pub mod binary;
pub mod guest_exec;
pub mod host_traffic;
pub mod install_script;
pub mod instance_ping;
pub mod instance_stats;
pub mod ipv4_check;
pub mod ping;

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crypto::{constant_time_eq, hmac_sha256_hex, random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::kv::KvStore;
use crate::services::models::{find_node_by_id, NodeRow};
use crate::services::node_architecture::cache_node_architecture;
use crate::services::spec::{vm_cpu_quota_usec, vm_cpu_weight};
use crate::state::AppState;

pub const AGENT_REPORT_INTERVAL: i64 = 10;
const REPORT_TTL_SEC: u64 = 7 * 86400;
const INSTALL_TOKEN_TTL_SEC: u64 = 30 * 60;
const SIGNATURE_WINDOW_MS: i64 = 5 * 60_000;
const NONCE_TTL_SEC: u64 = 15 * 60;

pub fn offline_after_sec(interval: i64) -> i64 {
    (interval * 3).max(60)
}

fn report_key(id: i32) -> String {
    format!("node:host:{id}")
}
fn install_key(token: &str) -> String {
    format!("agent:install:{}", sha256_hex(token))
}
fn node_install_key(node_id: i32) -> String {
    format!("agent:install:node:{node_id}")
}
fn install_lock(node_id: i32) -> String {
    format!("agent-install:{node_id}")
}

/// 生成新的 Agent 密钥；之前安装的 Agent 随即失效
pub async fn issue_agent_token(state: &AppState, node_id: i32) -> Result<String, AppError> {
    let token = random_token(32);
    let hash = sha256_hex(&token);
    let enc = state.crypto.encrypt(&token).map_err(AppError::internal)?;
    state
        .db
        .execute(
            r#"UPDATE "Node" SET "agentTokenHash" = $1, "agentTokenEnc" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
            db_params![hash, enc, Utc::now(), node_id],
        )
        .await?;
    Ok(token)
}

/// 每台宿主机只保留最新的一次性安装令牌；刷新命令不会中断正在运行的 Agent。
pub async fn issue_agent_install_token(
    state: &AppState,
    node_id: i32,
) -> Result<(String, DateTime<Utc>), AppError> {
    state
        .kv
        .with_app_lock(&install_lock(node_id), 30_000, || async {
            let cur_key = node_install_key(node_id);
            let prev = state.kv.get(&cur_key).await.ok().flatten();
            let token = format!("pdi_{}", random_token(24));
            let key = install_key(&token);
            let expires_at = Utc::now() + chrono::Duration::seconds(INSTALL_TOKEN_TTL_SEC as i64);
            if let Some(p) = prev {
                let _ = state.kv.del(&p).await;
            }
            state
                .kv
                .set_ex(&key, &node_id.to_string(), INSTALL_TOKEN_TTL_SEC)
                .await
                .map_err(AppError::internal)?;
            state
                .kv
                .set_ex(&cur_key, &key, INSTALL_TOKEN_TTL_SEC)
                .await
                .map_err(AppError::internal)?;
            Ok((token, expires_at))
        })
        .await
}

/// 使用一次性安装令牌：成功后令牌作废，并为宿主机生成新的 Agent 密钥
pub async fn consume_agent_install_token(
    state: &AppState,
    token: &str,
) -> Result<(NodeRow, String), AppError> {
    let key = install_key(token);
    let node_id = state
        .kv
        .get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|&id| id > 0)
        .ok_or_else(|| AppError::unauthorized(t("agent.installTokenInvalid")))?;
    state
        .kv
        .with_app_lock(&install_lock(node_id), 30_000, || async {
            let active = state.kv.get(&node_install_key(node_id)).await.ok().flatten();
            let exists = state.kv.get(&key).await.ok().flatten().is_some();
            if active.as_deref() != Some(key.as_str()) || !exists {
                return Err(AppError::unauthorized(t("agent.installTokenInvalid")));
            }
            let _ = state.kv.del(&key).await;
            let _ = state.kv.del(&node_install_key(node_id)).await;
            let node = find_node_by_id(&state.db, node_id)
                .await?
                .ok_or_else(|| AppError::unauthorized(t("agent.installTokenInvalid")))?;
            let secret = issue_agent_token(state, node.id).await?;
            Ok((node, secret))
        })
        .await
}

/// 旧版 bash 上报程序：Bearer 令牌
pub async fn node_by_agent_token(state: &AppState, token: &str) -> Result<NodeRow, AppError> {
    let hash = sha256_hex(token);
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Node" WHERE "agentTokenHash" = $1"#,
            db_params![hash],
        )
        .await?
        .ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    Ok(NodeRow::from_row(&row))
}

pub fn body_hash(body: &[u8]) -> String {
    sha256_hex(body)
}

pub fn signing_payload(method: &str, path: &str, timestamp: &str, nonce: &str, hash: &str) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        path,
        timestamp,
        nonce,
        hash.to_ascii_lowercase()
    )
}

pub fn hmac_hex(secret: &str, payload: &str) -> String {
    hmac_sha256_hex(secret.as_bytes(), payload.as_bytes())
}

pub struct SignedHeaders<'a> {
    pub node: Option<&'a str>,
    pub timestamp: Option<&'a str>,
    pub nonce: Option<&'a str>,
    pub signature: Option<&'a str>,
}

pub async fn verify_signed_request(
    state: &AppState,
    h: SignedHeaders<'_>,
    method: &str,
    path: &str,
    raw_body: &[u8],
) -> Result<(NodeRow, String), AppError> {
    static TS_RE: OnceLock<Regex> = OnceLock::new();
    static NONCE_RE: OnceLock<Regex> = OnceLock::new();
    static SIG_RE: OnceLock<Regex> = OnceLock::new();
    let ts_re = TS_RE.get_or_init(|| Regex::new(r"^\d{13}$").unwrap());
    let nonce_re = NONCE_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{16,64}$").unwrap());
    let sig_re = SIG_RE.get_or_init(|| Regex::new(r"^[0-9a-fA-F]{64}$").unwrap());

    let node_id: i32 = h
        .node
        .and_then(|s| s.parse().ok())
        .filter(|&id| id > 0)
        .ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let ts = h.timestamp.ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let nonce = h.nonce.ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let sig = h.signature.ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;

    if !ts_re.is_match(ts) {
        return Err(AppError::unauthorized(t("agent.clockSkew")));
    }
    let ts_ms: i64 = ts.parse().unwrap_or(0);
    if (Utc::now().timestamp_millis() - ts_ms).abs() > SIGNATURE_WINDOW_MS {
        return Err(AppError::unauthorized(t("agent.clockSkew")));
    }
    if !nonce_re.is_match(nonce) || !sig_re.is_match(sig) {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let node = find_node_by_id(&state.db, node_id)
        .await?
        .ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let enc = node
        .agent_token_enc
        .as_deref()
        .ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let secret = state
        .crypto
        .decrypt(enc)
        .map_err(|_| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let expected = hmac_hex(&secret, &signing_payload(method, path, ts, nonce, &body_hash(raw_body)));
    if !constant_time_eq(expected.as_bytes(), sig.to_ascii_lowercase().as_bytes()) {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let nonce_key = format!("agent:nonce:{node_id}:{nonce}");
    let inserted = state
        .kv
        .set_nx_ex(&nonce_key, "1", NONCE_TTL_SEC)
        .await
        .unwrap_or(false);
    if !inserted {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    Ok((node, secret))
}

pub fn sign_response(secret: &str, nonce: &str, body: &[u8]) -> String {
    hmac_hex(secret, &format!("RESPONSE\n{nonce}\n{}", body_hash(body)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostReportDTO {
    pub cpu: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<i32>,
    #[serde(default)]
    pub load: Vec<f64>,
    #[serde(default)]
    pub uptime: f64,
    #[serde(default = "default_ver")]
    pub version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disks: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pve: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_accounting: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ksm: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<i64>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(default)]
    pub reported_at: String,
    #[serde(default)]
    pub online: bool,
}

fn default_ver() -> i32 {
    1
}

pub async fn save_host_report(
    state: &AppState,
    node_id: i32,
    mut report: Value,
    ip: Option<&str>,
) -> Result<(), AppError> {
    if let Some(obj) = report.as_object_mut() {
        let cpu = obj.get("cpu").and_then(|v| v.as_f64()).unwrap_or(0.0);
        obj.insert("cpu".to_string(), serde_json::json!((cpu * 100.0).round() / 100.0));
        if !obj.contains_key("version") {
            obj.insert("version".to_string(), serde_json::json!(1));
        }
        if let Some(ip_str) = ip {
            obj.insert("ip".to_string(), serde_json::json!(ip_str));
        }
        obj.insert(
            "reportedAt".to_string(),
            serde_json::json!(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        );
    }
    let arch = report
        .get("arch")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let raw = serde_json::to_string(&report).map_err(AppError::internal)?;
    state
        .kv
        .set_ex(&report_key(node_id), &raw, REPORT_TTL_SEC)
        .await
        .map_err(AppError::internal)?;
    cache_node_architecture(&state.db, &state.kv, node_id, arch.as_deref(), false).await;
    Ok(())
}

pub async fn get_host_report(kv: &KvStore, node_id: i32) -> Option<HostReportDTO> {
    let raw = kv.get(&report_key(node_id)).await.ok()??;
    let mut rep: HostReportDTO = serde_json::from_str(&raw).ok()?;
    let reported_ms = DateTime::parse_from_rfc3339(&rep.reported_at)
        .map(|d| d.timestamp_millis())
        .unwrap_or(0);
    rep.online = Utc::now().timestamp_millis() - reported_ms <= offline_after_sec(AGENT_REPORT_INTERVAL) * 1000;
    Some(rep)
}

pub async fn get_host_report_json(kv: &KvStore, node_id: i32) -> Option<Value> {
    let raw = kv.get(&report_key(node_id)).await.ok()??;
    let mut v: Value = serde_json::from_str(&raw).ok()?;
    let reported_ms = v
        .get("reportedAt")
        .and_then(|x| x.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(0);
    let online = Utc::now().timestamp_millis() - reported_ms <= offline_after_sec(AGENT_REPORT_INTERVAL) * 1000;
    if let Some(obj) = v.as_object_mut() {
        obj.insert("online".to_string(), serde_json::json!(online));
    }
    Some(v)
}

pub async fn clear_host_report(kv: &KvStore, node_id: i32) {
    let _ = kv.del(&report_key(node_id)).await;
}

pub async fn vm_limits_text(state: &AppState, node: &NodeRow) -> Result<String, AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT "vmid", "type", "cpu", "cpuAllowance", "cpuPriority", "protectionState" FROM "Instance"
               WHERE "nodeId" = $1 AND "type" IN ('KVM_NAT', 'KVM_IPV4') AND "vmid" IS NOT NULL
                 AND "status" IN ('RUNNING', 'STOPPED', 'ERROR', 'REINSTALLING')
               ORDER BY "id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let pve_node = if node.pve_node.is_empty() {
        "pve"
    } else {
        node.pve_node.as_str()
    };
    let mut out = String::new();
    for r in rows {
        let Some(vmid) = r.opt_i32("vmid") else { continue };
        let ty = r.str("type");
        let cpu = r.i32("cpu");
        let protection = super::protection::ProtectionState::from_json(r.opt_json("protectionState"));
        let quota = vm_cpu_quota_usec(&ty, cpu, protection.cpu_allowance(r.opt_i32("cpuAllowance")));
        let weight = vm_cpu_weight(&ty, r.opt_i32("cpuPriority"));
        if quota.is_none() && weight.is_none() {
            continue;
        }
        let q = quota.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string());
        let w = weight.map(|v| v.to_string()).unwrap_or_else(|| "-".to_string());
        out.push_str(&format!("{pve_node} {vmid} {q} {w}\n"));
    }
    Ok(out)
}
