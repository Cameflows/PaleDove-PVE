//! Resource abuse protection coordinator & legacy panel evaluator.
//!
//! - Nodes running an Agent with `resource-protection-v1` execute CPU and network
//!   abuse protection locally on the PVE host (`protectionMode = "agent"`).
//! - Legacy / agentless nodes continue to run CPU and network protection in the
//!   panel (`protectionMode = "panel"`).
//! - Disk protection is delegated only after a signed disk-capable Agent connects.
//!   Older Agents keep CPU/network ownership while the panel handles disk.
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::agent::{get_host_report, host_traffic};
use super::models::{find_node_by_id, InstanceRow, NodeRow};
use super::spec::{
    base_bandwidth_mbps, cpu_limit_value, disk_limits, format_rate, is_digest_conflict,
    is_volume_slot, nic_rate_mbs, verify_pve_guest,
};
use crate::crypto::{random_token, sha256_hex};
use crate::db::Db;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::pve::types::{
    detect_qemu_root_key, parse_pve_metadata, PveApi, PveConfig, PveGuestType, PveInstanceFull,
};
use crate::shared::{is_vm_type, iso, opt_iso, parse_ipv6_list};
use crate::state::AppState;

pub const CAPABILITY: &str = "resource-protection-v1";
pub const DISK_CAPABILITY: &str = "disk-protection-v1";

pub fn matches_local_pve(info: Option<&Value>, expected: &str) -> bool {
    info.is_some_and(|pve| {
        pve["available"] == true
            && pve["node"].as_str().is_some_and(|name| !name.is_empty() && (expected.is_empty() || name == expected))
    })
}

pub const DEFAULT_INTERVAL_SEC: i64 = 10;
pub const MAX_REPORT_BODY_BYTES: usize = 512 * 1024;
pub const MAX_REPORT_INSTANCES: usize = 200;
pub const MAX_REPORT_EVENTS: usize = 100;
const EVENT_RETENTION_DAYS: i64 = 30;
const EVENT_MAX_PER_NODE: i64 = 1000;
const STALE_REPORT_AFTER_MS: i64 = 90_000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rule {
    pub enabled: bool,
    pub threshold: i32,
    pub duration_minutes: i32,
    pub limit: i32,
    pub recovery_minutes: i32,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub cpu: Option<Rule>,
    pub disk: Option<Rule>,
    pub network: Option<Rule>,
}

pub fn parse_rules(raw: Option<&Value>) -> Rules {
    raw.and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

pub fn bandwidth([rx, tx]: [i32; 2]) -> i32 {
    if rx > 0 && tx > 0 {
        rx.min(tx)
    } else {
        rx.max(tx)
    }
}

/// Compute CPU usage percentage relative to the guest's effective available CPU quota.
///
/// - `effective_cores = allocated_cores * (base_allowance / 100)` (or `allocated_cores` if unset)
/// - `used_cores = pve_cpu_ratio * pve_allocated_cpus`
/// - `usage_pct = used_cores / effective_cores * 100`
pub fn cpu_usage_percent(
    cpu_ratio: f64,
    pve_cpus: Option<f64>,
    allocated_cores: i32,
    base_allowance: Option<i32>,
) -> f64 {
    if !cpu_ratio.is_finite() || cpu_ratio <= 0.0 || allocated_cores <= 0 {
        return 0.0;
    }
    let alloc = f64::from(allocated_cores);
    let effective_cores = match base_allowance.filter(|v| *v > 0) {
        Some(pct) => alloc * f64::from(pct.min(100)) / 100.0,
        None => alloc,
    };
    if effective_cores <= 0.0 {
        return 0.0;
    }
    let denom_cpus = pve_cpus
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(alloc);
    let used_cores = cpu_ratio * denom_cpus;
    (used_cores / effective_cores) * 100.0
}

pub fn validate(
    raw: Option<&Value>,
    vm: bool,
    cores: i32,
    allowance: Option<i32>,
    disk: [i32; 2],
    net: [i32; 2],
) -> Result<Option<Value>, AppError> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let invalid = || AppError::bad_request(t("limits.protectionInvalid"));
    let rules: Rules = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    for rule in [rules.cpu, rules.disk, rules.network].into_iter().flatten() {
        if !(1..=100).contains(&rule.threshold)
            || !(1..=10080).contains(&rule.duration_minutes)
            || !(1..=10080).contains(&rule.recovery_minutes)
            || rule.limit < 1
        {
            return Err(invalid());
        }
    }
    if let Some(r) = rules.cpu {
        if r.limit > 100 {
            return Err(invalid());
        }
        if vm && r.enabled && cpu_limit_value(cores, Some(r.limit)) > 128.0 {
            return Err(AppError::bad_request(t("limits.qemuCpu")));
        }
        if r.enabled {
            let base_pct = allowance.filter(|v| *v > 0).unwrap_or(100);
            // Temporary limit is expressed as % of allocated cores, while threshold is % of base available quota.
            // Temporary limit must be strictly below both base allowance and effective trigger level.
            if r.limit >= base_pct
                || i64::from(r.limit) * 100 >= i64::from(base_pct) * i64::from(r.threshold)
            {
                return Err(AppError::bad_request(t("limits.protectionCpu")));
            }
        }
    }
    if rules
        .disk
        .is_some_and(|r| r.enabled && (!vm || r.limit >= disk[0].max(disk[1])))
    {
        return Err(AppError::bad_request(t("limits.protectionDisk")));
    }
    if rules
        .network
        .is_some_and(|r| r.enabled && (bandwidth(net) <= 0 || r.limit >= bandwidth(net)))
    {
        return Err(AppError::bad_request(t("limits.protectionNetwork")));
    }
    Ok(Some(json!(rules)))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cap {
    pub limit: i32,
    pub until: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProtectionState {
    pub cpu: Option<Cap>,
    pub disk: Option<Cap>,
    pub network: Option<Cap>,
}

pub fn capped(base: i32, limit: i32) -> i32 {
    if base > 0 {
        base.min(limit)
    } else {
        limit
    }
}

impl ProtectionState {
    pub fn from_json(value: Option<Value>) -> Self {
        value
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }
    pub fn is_empty(&self) -> bool {
        self.cpu.is_none() && self.disk.is_none() && self.network.is_none()
    }
    pub fn cpu_allowance(&self, base: Option<i32>) -> Option<i32> {
        self.cpu
            .as_ref()
            .map(|cap| capped(base.unwrap_or(0), cap.limit))
            .or(base)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceRuntime {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_rates: Option<[f64; 2]>,
    pub status: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mbps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observing_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triggered_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_limit: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_limit: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionRuntime {
    #[serde(default)]
    pub generation: i64,
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub rule_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<ResourceRuntime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<ResourceRuntime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<ResourceRuntime>,
}

impl ProtectionRuntime {
    pub fn from_json(value: Option<&Value>) -> Self {
        value
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }
}

// ───────── Node Version, Wire Mode, Handover & Rule Sync ─────────

pub fn wire_mode(node: &NodeRow) -> &'static str {
    match node.protection_handover.as_str() {
        "TO_AGENT" => "takeover",
        "TO_PANEL" => "release",
        _ => {
            if node.protection_mode == "agent" {
                "agent"
            } else {
                "panel"
            }
        }
    }
}

pub fn heartbeat_hint(node: &NodeRow) -> Value {
    json!({
        "mode": wire_mode(node),
        "generation": node.protection_generation,
        "version": node.protection_rule_version,
        "interval": DEFAULT_INTERVAL_SEC,
    })
}

pub fn panel_identity(state: &AppState, node_id: i32) -> String {
    let base = state
        .config
        .panel_url
        .as_deref()
        .unwrap_or("paledove")
        .trim_end_matches('/');
    let raw = format!("{base}:node:{node_id}");
    sha256_hex(raw.as_bytes())[..24].to_string()
}

/// Increment the persisted monotonic protection rule version for a node.
pub async fn bump_node_version(db: &Db, node_id: i32) {
    let _ = db
        .execute(
            r#"UPDATE "Node" SET "protectionRuleVersion" = "protectionRuleVersion" + 1 WHERE "id" = $1"#,
            db_params![node_id],
        )
        .await;
}

/// Cancel pending Agent protection commands for an instance (e.g. on delete/reinstall/switch-node).
pub async fn cancel_instance_commands(db: &Db, instance_id: i32) {
    let _ = db
        .execute(
            r#"UPDATE "ProtectionCommand" SET "status" = 'CANCELLED', "completedAt" = $1
               WHERE "instanceId" = $2 AND "status" = 'PENDING'"#,
            db_params![Utc::now(), instance_id],
        )
        .await;
}

/// Clear instance protection state and cancel pending commands (e.g. on reinstall/switch-node/delete).
pub async fn clear_instance_protection(db: &Db, instance_id: i32) {
    cancel_instance_commands(db, instance_id).await;
    let _ = db
        .execute(
            r#"UPDATE "Instance" SET "protectionState" = NULL, "protectionRuntime" = NULL WHERE "id" = $1"#,
            db_params![instance_id],
        )
        .await;
}

/// Automatically start a safe `TO_AGENT` handover once when a node on default generation 1
/// first connects with a signed Agent advertising `resource-protection-v1`.
/// If an admin later explicitly switches the node back to `panel` (generation >= 3),
/// this function does not override the admin's choice.
pub async fn maybe_auto_initiate_takeover(state: &AppState, node: &NodeRow, disk: bool) -> NodeRow {
    // A node already using the CPU/network Agent can upgrade without resetting its timers.
    // Persist ownership across disconnects. A missing heartbeat never returns disk to the panel.
    if disk && node.protection_mode == "agent" && node.protection_handover == "NONE" && !node.protection_disk_agent {
        let _ = state.db.execute(
            r#"UPDATE "Node" SET "protectionDiskAgent" = TRUE,
                "protectionRuleVersion" = "protectionRuleVersion" + 1, "updatedAt" = $1
               WHERE "id" = $2 AND "protectionGeneration" = $3 AND "protectionMode" = 'agent'
                 AND "protectionHandover" = 'NONE' AND NOT "protectionDiskAgent""#,
            db_params![Utc::now(), node.id, node.protection_generation],
        ).await;
        return find_node_by_id(&state.db, node.id).await.ok().flatten().unwrap_or_else(|| node.clone());
    }
    if node.protection_mode != "panel"
        || node.protection_handover != "NONE"
        || node.protection_generation != 1
    {
        return node.clone();
    }
    let updated = state
        .db
        .execute(
            r#"UPDATE "Node"
               SET "protectionHandover" = 'TO_AGENT',
                   "protectionDiskAgent" = $3,
                   "protectionGeneration" = "protectionGeneration" + 1,
                   "protectionRuleVersion" = "protectionRuleVersion" + 1,
                   "protectionError" = NULL,
                   "updatedAt" = $1
               WHERE "id" = $2
                 AND "protectionMode" = 'panel'
                 AND "protectionHandover" = 'NONE'
                 AND "protectionGeneration" = 1"#,
            db_params![Utc::now(), node.id, disk],
        )
        .await
        .unwrap_or(0);
    if updated > 0 {
        record_event(
            &state.db,
            EventRecord {
                node_id: node.id,
                instance_id: None,
                instance_name: None,
                vmid: None,
                kind: "handover",
                action: "HANDOVER",
                source: "panel",
                limit_value: None,
                usage_percent: None,
                reason: Some("Initiated takeover to host Agent (resource-protection-v1)"),
                error: None,
                event_key: None,
                created_at: Utc::now(),
            },
        )
        .await;
        if let Ok(Some(fresh)) = find_node_by_id(&state.db, node.id).await {
            return fresh;
        }
    }
    node.clone()
}

pub async fn build_agent_rules(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "Instance"
               WHERE "nodeId" = $1
                 AND "status" NOT IN ('DELETED', 'DELETING')
                 AND "vmid" IS NOT NULL
               ORDER BY "id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let mut instances = Vec::with_capacity(rows.len());
    let mut last_seq = 0;
    for row in rows {
        let inst = InstanceRow::from_row(&row);
        let Some(vmid) = inst.vmid else { continue };
        let runtime = ProtectionRuntime::from_json(inst.protection_runtime.as_ref());
        if runtime.generation == node.protection_generation {
            last_seq = last_seq.max(runtime.seq);
        }
        let rules = parse_rules(inst.resource_protection.as_ref());
        let mut public_nics = vec!["net0"];
        if !parse_ipv6_list(inst.public_ipv6.as_deref()).is_empty() {
            public_nics.push("net1");
        }
        let guest_type = if is_vm_type(&inst.r#type) { "qemu" } else { "lxc" };
        let disk = node.agent_manages_disk() && guest_type == "qemu";
        instances.push(json!({
            "instanceId": inst.id,
            "name": inst.name,
            "vmid": vmid,
            "type": guest_type,
            "status": inst.status,
            "lastReinstallAt": inst.last_reinstall_at.map(|at| at.timestamp_millis()),
            "cores": inst.cpu,
            "cpuAllowance": inst.cpu_allowance,
            "diskRead": inst.disk_read,
            "diskWrite": inst.disk_write,
            "disk": rules.disk.filter(|_| disk),
            "bandwidthIn": inst.bandwidth_in,
            "bandwidthOut": inst.bandwidth_out,
            "trafficThrottled": inst.traffic_throttled,
            "throttleRate": inst.throttle_rate,
            "publicNics": public_nics,
            "cpu": rules.cpu,
            "network": rules.network,
            "initialCaps": {
                "cpu": inst.protection_state.cpu,
                "disk": inst.protection_state.disk.as_ref().filter(|_| disk),
                "network": inst.protection_state.network,
            },
        }));
    }

    let cmd_rows = state
        .db
        .query_all(
            r#"SELECT c."id", c."instanceId", c."vmid", c."instanceName", c."kind", c."action", c."createdAt",
                      i."type" AS "instType"
               FROM "ProtectionCommand" c
               INNER JOIN "Instance" i ON i."id" = c."instanceId"
               WHERE c."nodeId" = $1 AND c."status" = 'PENDING'
               ORDER BY c."createdAt" ASC
               LIMIT 100"#,
            db_params![node.id],
        )
        .await?;
    let commands: Vec<Value> = cmd_rows
        .into_iter()
        .map(|r| {
            let inst_type = r.str("instType");
            json!({
                "id": r.str("id"),
                "instanceId": r.i32("instanceId"),
                "vmid": r.opt_i32("vmid"),
                "name": r.str("instanceName"),
                "type": if is_vm_type(&inst_type) { "qemu" } else { "lxc" },
                "kind": r.str("kind"),
                "action": r.str("action"),
                "createdAt": r.datetime("createdAt").timestamp_millis(),
            })
        })
        .collect();

    let traffic_targets = if node.traffic_source == "agent" {
        host_traffic::traffic_targets(state, node.id, &node.pve_node)
            .await
            .ok()
    } else {
        None
    };

    Ok(json!({
        "panelId": panel_identity(state, node.id),
        "nodeId": node.id,
        "pveNode": node.pve_node,
        "mode": wire_mode(node),
        "generation": node.protection_generation,
        "version": node.protection_rule_version,
        "lastSeq": last_seq,
        "diskManaged": node.agent_manages_disk(),
        "interval": DEFAULT_INTERVAL_SEC,
        "trafficSource": node.traffic_source,
        "trafficTargets": traffic_targets,
        "instances": instances,
        "commands": commands,
    }))
}

// ───────── Agent State & Event Report Ingestion ─────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHandoverAck {
    pub action: String,
    pub generation: i64,
    #[serde(default)]
    pub rule_version: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCommandResult {
    pub id: String,
    pub instance_id: i32,
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub completed_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResourceStateItem {
    #[serde(default)]
    pub disk_rates: Option<[f64; 2]>,
    pub status: String,
    #[serde(default)]
    pub sampled_at: Option<i64>,
    #[serde(default)]
    pub effective_limit: Option<f64>,
    #[serde(default)]
    pub usage_percent: Option<f64>,
    #[serde(default)]
    pub current_mbps: Option<f64>,
    #[serde(default)]
    pub observing_since: Option<i64>,
    #[serde(default)]
    pub triggered_at: Option<i64>,
    #[serde(default)]
    pub until: Option<i64>,
    #[serde(default)]
    pub applied_limit: Option<i32>,
    #[serde(default)]
    pub normal_limit: Option<i32>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstanceStateItem {
    pub instance_id: i32,
    #[serde(default)]
    pub vmid: Option<i32>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub rule_version: i64,
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub sampled_at: Option<i64>,
    #[serde(default)]
    pub cpu: Option<AgentResourceStateItem>,
    #[serde(default)]
    pub disk: Option<AgentResourceStateItem>,
    #[serde(default)]
    pub network: Option<AgentResourceStateItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentEventItem {
    #[serde(default)]
    pub event_key: Option<String>,
    #[serde(default)]
    pub instance_id: Option<i32>,
    #[serde(default)]
    pub vmid: Option<i32>,
    #[serde(default)]
    pub name: Option<String>,
    pub kind: String,
    pub action: String,
    #[serde(default)]
    pub limit_value: Option<i32>,
    #[serde(default)]
    pub usage_percent: Option<f64>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub occurred_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProtectionStateReport {
    pub generation: i64,
    #[serde(default)]
    pub rule_version: i64,
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub reported_at: Option<i64>,
    #[serde(default)]
    pub node_error: Option<String>,
    #[serde(default)]
    pub handover_ack: Option<AgentHandoverAck>,
    #[serde(default)]
    pub command_results: Vec<AgentCommandResult>,
    #[serde(default)]
    pub instances: Vec<AgentInstanceStateItem>,
    #[serde(default)]
    pub events: Vec<AgentEventItem>,
}

fn sanitize_status(raw: &str) -> String {
    match raw {
        "NORMAL" | "OBSERVING" | "LIMITED" | "RESTORING" | "ERROR" => raw.to_string(),
        _ => "NORMAL".to_string(),
    }
}

fn truncate_opt(s: Option<String>, max_len: usize) -> Option<String> {
    s.map(|v| {
        let trimmed = v.trim();
        if trimmed.chars().count() <= max_len {
            trimmed.to_string()
        } else {
            trimmed.chars().take(max_len).collect()
        }
    })
    .filter(|v| !v.is_empty())
}

fn item_to_runtime(item: AgentResourceStateItem, sampled_at: Option<i64>) -> (ResourceRuntime, Option<Cap>) {
    let status = sanitize_status(&item.status);
    let cap = match (status.as_str(), item.applied_limit, item.until) {
        ("LIMITED" | "RESTORING" | "ERROR", Some(limit), Some(until)) if limit > 0 && until > 0 => {
            Some(Cap { limit, until })
        }
        _ => None,
    };
    let rt = ResourceRuntime {
        disk_rates: item.disk_rates.filter(|rates| rates.iter().all(|v| v.is_finite() && *v >= 0.0)),
        status,
        source: "agent".to_string(),
        usage_percent: item.usage_percent.filter(|v| v.is_finite() && *v >= 0.0),
        current_mbps: item.current_mbps.filter(|v| v.is_finite() && *v >= 0.0),
        observing_since: item.observing_since.filter(|v| *v > 0),
        triggered_at: item.triggered_at.filter(|v| *v > 0),
        until: item.until.filter(|v| *v > 0),
        applied_limit: item.applied_limit.filter(|v| *v > 0),
        effective_limit: item.effective_limit.filter(|v| v.is_finite() && *v > 0.0),
        normal_limit: item.normal_limit.filter(|v| *v >= 0),
        reason: truncate_opt(item.reason, 500),
        last_error: truncate_opt(item.last_error, 500),
        sampled_at: item.sampled_at.or(sampled_at.filter(|_| item.usage_percent.is_some())),
    };
    (rt, cap)
}

pub async fn ingest_agent_state(
    state: &AppState,
    node: &NodeRow,
    payload: AgentProtectionStateReport,
) -> Result<Value, AppError> {
    if payload.instances.len() > MAX_REPORT_INSTANCES || payload.events.len() > MAX_REPORT_EVENTS
        || payload.command_results.len() > MAX_REPORT_INSTANCES
    {
        return Err(AppError::bad_request(t("protection.reportTooLarge")));
    }

    // Reload fresh node row to validate generation & handover atomically.
    let fresh_node = find_node_by_id(&state.db, node.id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;

    let stale = || json!({
        "accepted": false,
        "stale": true,
        "generation": fresh_node.protection_generation,
        "version": fresh_node.protection_rule_version,
        "mode": wire_mode(&fresh_node),
    });
    if payload.generation < fresh_node.protection_generation
        || !fresh_node.agent_manages_protection()
        || payload.rule_version < fresh_node.protection_rule_version
    {
        return Ok(stale());
    }
    if payload.generation > fresh_node.protection_generation
        || payload.rule_version != fresh_node.protection_rule_version
        || payload.seq <= 0
    {
        return Err(AppError::bad_request(t("protection.invalidGeneration")));
    }
    if let Some(ack) = &payload.handover_ack {
        if ack.generation != payload.generation || ack.rule_version != payload.rule_version
            || !matches!((ack.action.as_str(), fresh_node.protection_handover.as_str()),
                         ("TAKEOVER", "TO_AGENT") | ("RELEASE", "TO_PANEL"))
        {
            return Ok(stale());
        }
    }

    let now = Utc::now();
    let now_ms = now.timestamp_millis();

    let node_err = truncate_opt(payload.node_error, 500);
    let synced_ver = Some(payload.rule_version);
    // Fence mode/version changes and concurrent batches until all state rows are merged.
    let mut tx = state.db.begin().await?;
    let updated = tx
        .execute(
            r#"UPDATE "Node"
               SET "protectionReportedAt" = $1,
                   "protectionSyncedVersion" = $2,
                   "protectionSyncedAt" = $3,
                   "protectionError" = $4
               WHERE "id" = $5 AND "protectionGeneration" = $6
                 AND "protectionRuleVersion" = $7 AND "protectionHandover" = $8
                 AND "protectionMode" = $9"#,
            db_params![now, synced_ver, now, node_err, fresh_node.id, payload.generation,
                       payload.rule_version, fresh_node.protection_handover.clone(), fresh_node.protection_mode.clone()],
        )
        .await?;
    if updated != 1 {
        tx.rollback().await?;
        return Ok(stale());
    }

    // Map valid instances owned by THIS node only.
    let ids: HashSet<i32> = payload.instances.iter().map(|i| i.instance_id)
        .chain(payload.events.iter().filter_map(|e| e.instance_id))
        .chain(payload.command_results.iter().map(|c| c.instance_id))
        .collect();
    let mut params = db_params![fresh_node.id];
    params.extend(ids.iter().copied().map(crate::db::Param::from));
    let placeholders = (2..=params.len()).map(|n| format!("${n}")).collect::<Vec<_>>().join(",");
    let filter = if ids.is_empty() { "FALSE".to_string() } else { format!(r#""id" IN ({placeholders})"#) };
    let lock = if tx.is_sqlite() { "" } else { " FOR UPDATE" };
    let sql = format!(r#"SELECT * FROM "Instance" WHERE "nodeId" = $1 AND {filter}
                         AND "status" NOT IN ('DELETING','DELETED','MIGRATING','REINSTALLING') ORDER BY "id"{lock}"#);
    let node_instances: HashMap<i32, InstanceRow> = tx
        .query_all(&sql, params)
        .await?
        .iter()
        .map(InstanceRow::from_row)
        .map(|i| (i.id, i))
        .collect();

    let mut applied_instances = 0usize;
    let mut ignored_instances = 0usize;
    let mut seen = HashSet::new();

    for item in payload.instances {
        let Some(inst) = node_instances.get(&item.instance_id) else {
            ignored_instances += 1;
            continue;
        };
        if item.vmid.is_none() || item.vmid != inst.vmid || item.name.as_deref() != Some(inst.name.as_str())
            || (item.rule_version != 0 && item.rule_version != payload.rule_version)
            || (item.seq != 0 && item.seq != payload.seq)
            || !seen.insert(item.instance_id)
        {
            ignored_instances += 1;
            continue;
        }
        let cur_rt = ProtectionRuntime::from_json(inst.protection_runtime.as_ref());
        let incoming_seq = if item.seq > 0 { item.seq } else { payload.seq };
        let incoming_order = (payload.generation, incoming_seq);
        let current_order = (cur_rt.generation, cur_rt.seq);
        if incoming_order <= current_order {
            ignored_instances += 1;
            continue;
        }

        let mut next_state = inst.protection_state.clone();
        let mut next_rt = cur_rt;
        next_rt.generation = payload.generation;
        next_rt.seq = incoming_seq;
        next_rt.rule_version = if item.rule_version > 0 {
            item.rule_version
        } else {
            payload.rule_version
        };
        next_rt.reported_at = Some(now_ms);

        if fresh_node.agent_manages_disk() && is_vm_type(&inst.r#type) {
            if let Some(disk_item) = item.disk {
                let (rt, cap) = item_to_runtime(disk_item, item.sampled_at);
                next_rt.disk = Some(rt);
                next_state.disk = cap;
            }
        }
        if let Some(cpu_item) = item.cpu {
            let (rt, cap) = item_to_runtime(cpu_item, item.sampled_at);
            next_rt.cpu = Some(rt);
            next_state.cpu = cap;
        }
        if let Some(net_item) = item.network {
            let (rt, cap) = item_to_runtime(net_item, item.sampled_at);
            next_rt.network = Some(rt);
            next_state.network = cap;
        }

        let state_val = (!next_state.is_empty()).then(|| json!(next_state));
        let rt_val = json!(next_rt);
        tx
            .execute(
                r#"UPDATE "Instance"
                   SET "protectionState" = $1, "protectionRuntime" = $2
                   WHERE "id" = $3 AND "nodeId" = $4 AND "vmid" = $5"#,
                db_params![state_val, rt_val, inst.id, fresh_node.id, inst.vmid],
            )
            .await?;
        applied_instances += 1;
    }

    // Process manual release command confirmations.
    let mut completed_commands = 0usize;
    for res in payload.command_results {
        let Some(inst) = node_instances.get(&res.instance_id) else { continue };
        let next_status = match res.status.as_str() {
            "SUCCEEDED" => "SUCCEEDED",
            "FAILED" => "FAILED",
            _ => continue,
        };
        let completed_at = res
            .completed_at
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or(now);
        let err_msg = truncate_opt(res.error, 500);
        let affected = tx
            .execute(
                r#"UPDATE "ProtectionCommand"
                   SET "status" = $1, "error" = $2, "completedAt" = $3
                   WHERE "id" = $4 AND "nodeId" = $5 AND "instanceId" = $6 AND "status" = 'PENDING'
                     AND "vmid" = $7 AND "instanceName" = $8"#,
                db_params![next_status, err_msg, completed_at, res.id, fresh_node.id, res.instance_id,
                           inst.vmid, inst.name.clone()],
            )
            .await?;
        if affected > 0 {
            completed_commands += 1;
        }
    }

    tx.commit().await?;

    // Record Agent events idempotently (filtering instanceId to this node).
    let mut recorded_events = 0usize;
    for ev in payload.events {
        if let Some(iid) = ev.instance_id {
            let Some(inst) = node_instances.get(&iid) else { continue };
            if ev.vmid != inst.vmid || ev.name.as_deref() != Some(inst.name.as_str()) {
                continue;
            }
        }
        let kind = match ev.kind.as_str() {
            "cpu" | "network" | "handover" => ev.kind.as_str(),
            "disk" if fresh_node.agent_manages_disk() && ev.instance_id
                .and_then(|id| node_instances.get(&id)).is_some_and(|i| is_vm_type(&i.r#type)) => "disk",
            _ => continue,
        };
        let action = match ev.action.as_str() {
            "TRIGGERED" | "RECOVERED" | "RELEASED" | "ERROR" | "HANDOVER" => ev.action.as_str(),
            _ => continue,
        };
        let occurred = ev
            .occurred_at
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or(now);
        let reason = truncate_opt(ev.reason, 500);
        let error = truncate_opt(ev.error, 500);
        let key = truncate_opt(ev.event_key, 128);
        let inserted = record_event(
            &state.db,
            EventRecord {
                node_id: fresh_node.id,
                instance_id: ev.instance_id,
                instance_name: ev.name.as_deref(),
                vmid: ev.vmid,
                kind,
                action,
                source: "agent",
                limit_value: ev.limit_value,
                usage_percent: ev.usage_percent.filter(|v| v.is_finite()),
                reason: reason.as_deref(),
                error: error.as_deref(),
                event_key: key.as_deref(),
                created_at: occurred,
            },
        )
        .await;
        if inserted {
            recorded_events += 1;
        }
    }
    if recorded_events > 0 {
        prune_old_events(&state.db, fresh_node.id).await;
    }

    // Process handover acknowledgement.
    let mut handover_completed: Option<&'static str> = None;
    if let Some(ack) = payload.handover_ack {
        if ack.generation == fresh_node.protection_generation {
            if ack.action == "TAKEOVER" && fresh_node.protection_handover == "TO_AGENT" {
                let ver = if ack.rule_version > 0 {
                    Some(ack.rule_version)
                } else {
                    synced_ver
                };
                let rows = state
                    .db
                    .execute(
                        r#"UPDATE "Node"
                           SET "protectionMode" = 'agent',
                               "protectionHandover" = 'NONE',
                               "protectionSyncedVersion" = $1,
                               "protectionSyncedAt" = $2,
                               "protectionError" = NULL,
                               "updatedAt" = $3
                           WHERE "id" = $4
                             AND "protectionHandover" = 'TO_AGENT'
                             AND "protectionGeneration" = $5 AND "protectionRuleVersion" = $6"#,
                        db_params![ver, now, now, fresh_node.id, ack.generation, ack.rule_version],
                    )
                    .await?;
                if rows > 0 {
                    handover_completed = Some("agent");
                    record_event(
                        &state.db,
                        EventRecord {
                            node_id: fresh_node.id,
                            instance_id: None,
                            instance_name: None,
                            vmid: None,
                            kind: "handover",
                            action: "HANDOVER",
                            source: "agent",
                            limit_value: None,
                            usage_percent: None,
                            reason: Some("Agent confirmed local protection takeover"),
                            error: None,
                            event_key: Some(&format!("handover-takeover-gen-{}", ack.generation)),
                            created_at: now,
                        },
                    )
                    .await;
                }
            } else if ack.action == "RELEASE" && fresh_node.protection_handover == "TO_PANEL" {
                let rows = state
                    .db
                    .execute(
                        r#"UPDATE "Node"
                           SET "protectionMode" = 'panel',
                               "protectionDiskAgent" = FALSE,
                               "protectionHandover" = 'NONE',
                               "protectionError" = NULL,
                               "updatedAt" = $1
                           WHERE "id" = $2
                             AND "protectionHandover" = 'TO_PANEL'
                             AND "protectionGeneration" = $3 AND "protectionRuleVersion" = $4"#,
                        db_params![now, fresh_node.id, ack.generation, ack.rule_version],
                    )
                    .await?;
                if rows > 0 {
                    handover_completed = Some("panel");
                    record_event(
                        &state.db,
                        EventRecord {
                            node_id: fresh_node.id,
                            instance_id: None,
                            instance_name: None,
                            vmid: None,
                            kind: "handover",
                            action: "HANDOVER",
                            source: "agent",
                            limit_value: None,
                            usage_percent: None,
                            reason: Some("Agent confirmed release back to panel compatibility mode"),
                            error: None,
                            event_key: Some(&format!("handover-release-gen-{}", ack.generation)),
                            created_at: now,
                        },
                    )
                    .await;
                }
            }
        }
    }

    let final_node = find_node_by_id(&state.db, fresh_node.id)
        .await?
        .unwrap_or(fresh_node);

    Ok(json!({
        "accepted": true,
        "stale": false,
        "generation": final_node.protection_generation,
        "version": final_node.protection_rule_version,
        "mode": wire_mode(&final_node),
        "appliedInstances": applied_instances,
        "ignoredInstances": ignored_instances,
        "completedCommands": completed_commands,
        "recordedEvents": recorded_events,
        "handoverCompleted": handover_completed,
    }))
}

// ───────── Protection Events History & Retention ─────────

pub struct EventRecord<'a> {
    pub node_id: i32,
    pub instance_id: Option<i32>,
    pub instance_name: Option<&'a str>,
    pub vmid: Option<i32>,
    pub kind: &'a str,
    pub action: &'a str,
    pub source: &'a str,
    pub limit_value: Option<i32>,
    pub usage_percent: Option<f64>,
    pub reason: Option<&'a str>,
    pub error: Option<&'a str>,
    pub event_key: Option<&'a str>,
    pub created_at: DateTime<Utc>,
}

pub async fn record_event(db: &Db, ev: EventRecord<'_>) -> bool {
    let sql = if db.is_sqlite() {
        r#"INSERT OR IGNORE INTO "ProtectionEvent"
           ("nodeId", "instanceId", "instanceName", "vmid", "kind", "action", "source",
            "limitValue", "usagePercent", "reason", "error", "eventKey", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"#
    } else {
        r#"INSERT INTO "ProtectionEvent"
           ("nodeId", "instanceId", "instanceName", "vmid", "kind", "action", "source",
            "limitValue", "usagePercent", "reason", "error", "eventKey", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
           ON CONFLICT ("nodeId", "eventKey") DO NOTHING"#
    };
    db.execute(
        sql,
        db_params![
            ev.node_id,
            ev.instance_id,
            ev.instance_name.map(ToString::to_string),
            ev.vmid,
            ev.kind.to_string(),
            ev.action.to_string(),
            ev.source.to_string(),
            ev.limit_value,
            ev.usage_percent,
            ev.reason.map(ToString::to_string),
            ev.error.map(ToString::to_string),
            ev.event_key.map(ToString::to_string),
            ev.created_at
        ],
    )
    .await
    .map(|n| n > 0)
    .unwrap_or(false)
}

pub async fn prune_old_events(db: &Db, node_id: i32) {
    let cutoff = Utc::now() - Duration::days(EVENT_RETENTION_DAYS);
    let _ = db
        .execute(
            r#"DELETE FROM "ProtectionEvent" WHERE "nodeId" = $1 AND "createdAt" < $2"#,
            db_params![node_id, cutoff],
        )
        .await;
    let _ = db
        .execute(
            r#"DELETE FROM "ProtectionEvent"
               WHERE "nodeId" = $1
                 AND "id" NOT IN (
                     SELECT "id" FROM "ProtectionEvent"
                     WHERE "nodeId" = $1
                     ORDER BY "createdAt" DESC, "id" DESC
                     LIMIT $2
                 )"#,
            db_params![node_id, EVENT_MAX_PER_NODE],
        )
        .await;
}

fn event_row_to_json(r: &crate::db::DbRow) -> Value {
    json!({
        "id": r.i32("id"),
        "nodeId": r.i32("nodeId"),
        "instanceId": r.opt_i32("instanceId"),
        "instanceName": r.opt_str("instanceName"),
        "vmid": r.opt_i32("vmid"),
        "kind": r.str("kind"),
        "action": r.str("action"),
        "source": r.str("source"),
        "limitValue": r.opt_i32("limitValue"),
        "usagePercent": r.opt_f64("usagePercent"),
        "reason": r.opt_str("reason"),
        "error": r.opt_str("error"),
        "createdAt": iso(r.datetime("createdAt")),
    })
}

// ───────── Admin Control APIs (Node Overview, Mode Switch, Manual Release) ─────────

pub async fn get_node_protection_overview(
    state: &AppState,
    node: &NodeRow,
) -> Result<Value, AppError> {
    let host = get_host_report(&state.kv, node.id).await;
    let agent_online = host.as_ref().is_some_and(|h| h.online);
    let agent_supported = host
        .as_ref()
        .is_some_and(|h| h.capabilities.iter().any(|c| c == CAPABILITY));
    let agent_signed = node.agent_token_enc.is_some();
    let agent_version = host.as_ref().and_then(|h| h.release.clone());
    let disk_agent_missing = node.agent_manages_disk() && agent_online
        && !host.as_ref().is_some_and(|h| h.capabilities.iter().any(|c| c == DISK_CAPABILITY));
    let agent_last_seen = host.as_ref().map(|h| h.reported_at.clone());

    let inst_rows = state
        .db
        .query_all(
            r#"SELECT "id", "resourceProtection", "protectionState", "protectionRuntime"
               FROM "Instance"
               WHERE "nodeId" = $1 AND "status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![node.id],
        )
        .await?;

    let mut protected_count = 0i64;
    let mut cpu_limited_count = 0i64;
    let mut network_limited_count = 0i64;
    let mut disk_limited_count = 0i64;
    let mut observing_count = 0i64;
    let mut error_count = 0i64;

    for r in inst_rows {
        let rules = parse_rules(r.opt_json("resourceProtection").as_ref());
        let st = ProtectionState::from_json(r.opt_json("protectionState"));
        let rt = ProtectionRuntime::from_json(r.opt_json("protectionRuntime").as_ref());
        if rules.cpu.is_some_and(|x| x.enabled)
            || rules.network.is_some_and(|x| x.enabled)
            || rules.disk.is_some_and(|x| x.enabled)
        {
            protected_count += 1;
        }
        if st.cpu.is_some() || rt.cpu.as_ref().is_some_and(|x| x.status == "LIMITED") {
            cpu_limited_count += 1;
        }
        if st.network.is_some() || rt.network.as_ref().is_some_and(|x| x.status == "LIMITED") {
            network_limited_count += 1;
        }
        if st.disk.is_some() {
            disk_limited_count += 1;
        }
        if rt.cpu.as_ref().is_some_and(|x| x.status == "OBSERVING")
            || rt.disk.as_ref().is_some_and(|x| x.status == "OBSERVING")
            || rt.network.as_ref().is_some_and(|x| x.status == "OBSERVING")
        {
            observing_count += 1;
        }
        if rt.cpu.as_ref().is_some_and(|x| x.status == "ERROR")
            || rt.disk.as_ref().is_some_and(|x| x.status == "ERROR" || x.last_error.is_some())
            || rt.network.as_ref().is_some_and(|x| x.status == "ERROR")
        {
            error_count += 1;
        }
    }

    let pending_commands = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "ProtectionCommand" WHERE "nodeId" = $1 AND "status" = 'PENDING'"#,
            db_params![node.id],
        )
        .await?
        .i64("cnt");

    let events: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT * FROM "ProtectionEvent" WHERE "nodeId" = $1 ORDER BY "createdAt" DESC, "id" DESC LIMIT 20"#,
            db_params![node.id],
        )
        .await?
        .iter()
        .map(event_row_to_json)
        .collect();

    let stale = node.agent_manages_protection()
        && (!agent_online || disk_agent_missing
            || node
                .protection_reported_at
                .map(|t| (Utc::now() - t).num_milliseconds() > STALE_REPORT_AFTER_MS)
                .unwrap_or(true));

    Ok(json!({
        "nodeId": node.id,
        "mode": node.protection_mode,
        "handover": node.protection_handover,
        "wireMode": wire_mode(node),
        "diskManaged": node.agent_manages_disk(),
        "diskAgentMissing": disk_agent_missing,
        "generation": node.protection_generation,
        "ruleVersion": node.protection_rule_version,
        "syncedVersion": node.protection_synced_version,
        "syncedAt": opt_iso(node.protection_synced_at),
        "reportedAt": opt_iso(node.protection_reported_at),
        "lastError": node.protection_error,
        "agentOnline": agent_online,
        "agentSupported": agent_supported && agent_signed
            && host.as_ref().is_some_and(|h| matches_local_pve(h.pve.as_ref(), &node.pve_node)),
        "agentSigned": agent_signed,
        "agentVersion": agent_version,
        "agentLastSeenAt": agent_last_seen,
        "stale": stale,
        "interval": DEFAULT_INTERVAL_SEC,
        "counts": {
            "protected": protected_count,
            "cpuLimited": cpu_limited_count,
            "networkLimited": network_limited_count,
            "diskLimited": disk_limited_count,
            "observing": observing_count,
            "errors": error_count,
            "pendingCommands": pending_commands,
        },
        "events": events,
    }))
}

pub async fn switch_node_protection_mode(
    state: &AppState,
    node: &NodeRow,
    target_mode: &str,
    force: bool,
) -> Result<Value, AppError> {
    if !matches!(target_mode, "agent" | "panel") {
        return Err(AppError::bad_request(t("protection.invalidMode")));
    }
    let host = get_host_report(&state.kv, node.id).await;
    let agent_online = host.as_ref().is_some_and(|h| h.online);
    let agent_supported = host
        .as_ref()
        .is_some_and(|h| h.capabilities.iter().any(|c| c == CAPABILITY));
    let agent_signed = node.agent_token_enc.is_some();
    let now = Utc::now();

    let force_panel = force && target_mode == "panel";
    if (node.protection_handover == "NONE" && node.protection_mode == target_mode)
        || (!force_panel && matches!((node.protection_handover.as_str(), target_mode),
            ("TO_AGENT", "agent") | ("TO_PANEL", "panel")))
    {
        return get_node_protection_overview(state, node).await;
    }
    if !force_panel && node.protection_handover != "NONE" {
        return Err(AppError::conflict(t("protection.busy")));
    }
    let (mode, handover, reason) = if target_mode == "agent" {
        if !agent_signed || !agent_online || !agent_supported
            || !host.as_ref().is_some_and(|h| matches_local_pve(h.pve.as_ref(), &node.pve_node))
        {
            return Err(AppError::conflict(t("protection.agentRequired")));
        }
        ("panel", "TO_AGENT", "Admin initiated handover to host Agent local protection")
    } else if force_panel {
        ("panel", "NONE", "Admin forced emergency fallback to panel compatibility mode")
    } else {
        if !agent_online || !agent_supported || !agent_signed {
            return Err(AppError::conflict(t("protection.agentOfflineRelease")));
        }
        ("agent", "TO_PANEL", "Admin requested graceful release from Agent back to panel mode")
    };

    let disk_agent = if target_mode == "agent" {
        host.as_ref().is_some_and(|h| h.capabilities.iter().any(|c| c == DISK_CAPABILITY))
    } else {
        !force_panel && node.agent_manages_disk()
    };
    let mut tx = state.db.begin().await?;
    let updated = tx.execute(
        r#"UPDATE "Node"
           SET "protectionMode" = $1, "protectionHandover" = $2,
               "protectionDiskAgent" = $8,
               "protectionGeneration" = "protectionGeneration" + 1,
               "protectionRuleVersion" = "protectionRuleVersion" + 1,
               "protectionError" = NULL, "updatedAt" = $3
           WHERE "id" = $4 AND "protectionGeneration" = $5
             AND "protectionHandover" = $6 AND "protectionMode" = $7"#,
        db_params![mode, handover, now, node.id, node.protection_generation,
                   node.protection_handover.clone(), node.protection_mode.clone(), disk_agent],
    ).await?;
    if updated != 1 {
        return Err(AppError::conflict(t("protection.busy")));
    }
    if force_panel {
        tx.execute(
            r#"UPDATE "ProtectionCommand" SET "status" = 'CANCELLED', "completedAt" = $1
               WHERE "nodeId" = $2 AND "status" = 'PENDING'"#,
            db_params![now, node.id],
        ).await?;
    } else if tx.query_opt(
        r#"SELECT "id" FROM "ProtectionCommand" WHERE "nodeId" = $1 AND "status" = 'PENDING' LIMIT 1"#,
        db_params![node.id],
    ).await?.is_some() {
        return Err(AppError::conflict(t("protection.busy")));
    }
    tx.commit().await?;
    record_event(
        &state.db,
        EventRecord {
            node_id: node.id, instance_id: None, instance_name: None, vmid: None,
            kind: "handover", action: "HANDOVER", source: "panel",
            limit_value: None, usage_percent: None, reason: Some(reason),
            error: None, event_key: None, created_at: now,
        },
    ).await;

    let fresh = find_node_by_id(&state.db, node.id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    get_node_protection_overview(state, &fresh).await
}

pub async fn get_instance_protection_detail(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
) -> Result<Value, AppError> {
    let host = get_host_report(&state.kv, node.id).await;
    let agent_online = host.as_ref().is_some_and(|h| h.online);
    let rules = parse_rules(inst.resource_protection.as_ref());
    let rt = ProtectionRuntime::from_json(inst.protection_runtime.as_ref());
    let disk_agent_missing = node.agent_manages_disk() && is_vm_type(&inst.r#type) && agent_online
        && !host.as_ref().is_some_and(|h| h.capabilities.iter().any(|c| c == DISK_CAPABILITY));

    let pending_cmds: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT "id", "kind", "action", "status", "error", "createdAt"
               FROM "ProtectionCommand"
               WHERE "instanceId" = $1 AND "status" = 'PENDING'
               ORDER BY "createdAt" DESC"#,
            db_params![inst.id],
        )
        .await?
        .into_iter()
        .map(|r| {
            json!({
                "id": r.str("id"),
                "kind": r.str("kind"),
                "action": r.str("action"),
                "status": r.str("status"),
                "error": r.opt_str("error"),
                "createdAt": iso(r.datetime("createdAt")),
            })
        })
        .collect();

    let events: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT * FROM "ProtectionEvent"
               WHERE "instanceId" = $1
               ORDER BY "createdAt" DESC, "id" DESC
               LIMIT 30"#,
            db_params![inst.id],
        )
        .await?
        .iter()
        .map(event_row_to_json)
        .collect();

    let agent_managed = node.agent_manages_protection();
    let last_reported_ms = rt.reported_at.or_else(|| {
        node.protection_reported_at
            .map(|t| t.timestamp_millis())
    });
    let stale = agent_managed
        && (!agent_online
            || last_reported_ms
                .map(|ms| Utc::now().timestamp_millis() - ms > STALE_REPORT_AFTER_MS)
                .unwrap_or(true));
    let waiting_sync = agent_managed
        && node.protection_synced_version.unwrap_or(0) < node.protection_rule_version;

    let build_res = |kind: &str,
                     rule: Option<Rule>,
                     cap: Option<&Cap>,
                     res_rt: Option<&ResourceRuntime>,
                     normal_limit: Option<i32>|
     -> Value {
        let local = if kind == "disk" {
            node.agent_manages_disk() && is_vm_type(&inst.r#type)
        } else {
            agent_managed
        };
        let pending_release = local && pending_cmds.iter().any(|c| {
            let k = c.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            k == kind || k == "all"
        });
        let status = if pending_release {
            "RESTORING".to_string()
        } else if waiting_sync && local && rule.is_some_and(|x| x.enabled) && cap.is_none() {
            "WAITING_SYNC".to_string()
        } else if let Some(r) = res_rt {
            r.status.clone()
        } else if cap.is_some() {
            "LIMITED".to_string()
        } else {
            "NORMAL".to_string()
        };
        json!({
            "enabled": rule.is_some_and(|x| x.enabled),
            "rule": rule,
            "status": status,
            "source": if local { "agent" } else { "panel" },
            "usagePercent": res_rt.and_then(|r| r.usage_percent),
            "currentMbps": res_rt.and_then(|r| r.current_mbps),
            "diskRates": res_rt.and_then(|r| r.disk_rates),
            "observingSince": res_rt.and_then(|r| r.observing_since),
            "triggeredAt": res_rt.and_then(|r| r.triggered_at),
            "until": cap.map(|c| c.until).or_else(|| res_rt.and_then(|r| r.until)),
            "appliedLimit": cap.map(|c| c.limit).or_else(|| res_rt.and_then(|r| r.applied_limit)),
            "effectiveLimit": res_rt.filter(|_| agent_managed && cap.is_some()).and_then(|r| r.effective_limit),
            "normalLimit": normal_limit,
            "reason": res_rt.and_then(|r| r.reason.as_deref()),
            "lastError": res_rt.and_then(|r| r.last_error.as_deref()),
            "sampledAt": res_rt.and_then(|r| r.sampled_at),
            "pendingRelease": pending_release,
        })
    };

    let base_bw = base_bandwidth_mbps(inst);
    Ok(json!({
        "instanceId": inst.id,
        "nodeId": node.id,
        "mode": node.protection_mode,
        "handover": node.protection_handover,
        "agentOnline": agent_online,
        "diskAgentMissing": disk_agent_missing,
        "stale": stale,
        "waitingSync": waiting_sync,
        "ruleVersion": node.protection_rule_version,
        "syncedVersion": node.protection_synced_version,
        "syncedAt": opt_iso(node.protection_synced_at),
        "reportedAt": last_reported_ms.and_then(DateTime::from_timestamp_millis).map(iso),
        "cpu": build_res("cpu", rules.cpu, inst.protection_state.cpu.as_ref(), rt.cpu.as_ref(), inst.cpu_allowance),
        "network": build_res("network", rules.network, inst.protection_state.network.as_ref(), rt.network.as_ref(), (base_bw > 0).then_some(base_bw)),
        "disk": build_res("disk", rules.disk, inst.protection_state.disk.as_ref(), rt.disk.as_ref(), (inst.disk_read.max(inst.disk_write) > 0).then_some(inst.disk_read.max(inst.disk_write))),
        "pendingCommands": pending_cmds,
        "events": events,
    }))
}

pub async fn request_manual_release(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    kind: &str,
    admin_id: i32,
) -> Result<Value, AppError> {
    if !matches!(kind, "cpu" | "network" | "disk" | "all") {
        return Err(AppError::bad_request(t("protection.invalidKind")));
    }
    let now = Utc::now();
    let agent_managed = node.agent_manages_protection();

    let disk_agent = node.agent_manages_disk() && is_vm_type(&inst.r#type);
    if agent_managed && (kind != "disk" || disk_agent) {
        if node.protection_handover != "NONE" {
            return Err(AppError::conflict(t("protection.busy")));
        }
        let host = get_host_report(&state.kv, node.id).await;
        if !host.as_ref().is_some_and(|h| h.online && h.capabilities.iter().any(|c| c == CAPABILITY)
            && (!disk_agent || !matches!(kind, "disk" | "all") || h.capabilities.iter().any(|c| c == DISK_CAPABILITY))) {
            return Err(AppError::conflict(t("protection.agentOfflineReleaseCmd")));
        }
    }
    let panel_release_disk = !disk_agent && matches!(kind, "disk" | "all") && inst.protection_state.disk.is_some();
    let panel_release_cpu = !agent_managed && matches!(kind, "cpu" | "all") && inst.protection_state.cpu.is_some();
    let panel_release_net = !agent_managed && matches!(kind, "network" | "all") && inst.protection_state.network.is_some();

    if panel_release_disk || panel_release_cpu || panel_release_net {
        let pve = state.pve.get(&node.to_conn()).await;
        let rf = inst.pve_ref();
        let mut last_err = None;
        for _ in 0..3 {
            let remote = pve.get_instance(&rf).await?;
            verify_pve_guest(inst, &remote)?;
            let mut next_state = inst.protection_state.clone();
            if panel_release_cpu {
                next_state.cpu = None;
            }
            if panel_release_net {
                next_state.network = None;
            }
            if panel_release_disk {
                next_state.disk = None;
            }
            let mut target = inst.clone();
            target.protection_state = next_state.clone();
            let changes = patch_selected(
                &target,
                &inst.protection_state,
                &remote.config,
                panel_release_cpu,
                panel_release_net,
                panel_release_disk,
            )?;
            if !changes.is_empty() {
                match pve.update_config(&rf, changes, &[]).await {
                    Ok(()) => {}
                    Err(e) if is_digest_conflict(&e) => {
                        last_err = Some(e);
                        continue;
                    }
                    Err(e) => return Err(AppError::from(e)),
                }
            }
            // Reload fresh row before persisting so we never clobber Agent-owned domains.
            let fresh_row = state
                .db
                .query_opt(r#"SELECT "protectionState", "protectionRuntime" FROM "Instance" WHERE "id" = $1"#, db_params![inst.id])
                .await?;
            let mut saved_state = fresh_row
                .as_ref()
                .map(|r| ProtectionState::from_json(r.opt_json("protectionState")))
                .unwrap_or_else(|| inst.protection_state.clone());
            let mut saved_rt = fresh_row
                .as_ref()
                .map(|r| ProtectionRuntime::from_json(r.opt_json("protectionRuntime").as_ref()))
                .unwrap_or_default();
            if panel_release_cpu {
                saved_state.cpu = None;
                saved_rt.cpu = Some(ResourceRuntime {
                    status: "NORMAL".into(),
                    source: "panel".into(),
                    normal_limit: inst.cpu_allowance,
                    reason: Some("Released manually by administrator".into()),
                    sampled_at: Some(now.timestamp_millis()),
                    ..Default::default()
                });
                record_event(
                    &state.db,
                    EventRecord {
                        node_id: node.id,
                        instance_id: Some(inst.id),
                        instance_name: Some(&inst.name),
                        vmid: inst.vmid,
                        kind: "cpu",
                        action: "RELEASED",
                        source: "panel",
                        limit_value: inst.cpu_allowance,
                        usage_percent: None,
                        reason: Some("Manual release by administrator"),
                        error: None,
                        event_key: None,
                        created_at: now,
                    },
                )
                .await;
            }
            if panel_release_net {
                saved_state.network = None;
                saved_rt.network = Some(ResourceRuntime {
                    status: "NORMAL".into(),
                    source: "panel".into(),
                    normal_limit: Some(base_bandwidth_mbps(inst)),
                    reason: Some("Released manually by administrator".into()),
                    sampled_at: Some(now.timestamp_millis()),
                    ..Default::default()
                });
                record_event(
                    &state.db,
                    EventRecord {
                        node_id: node.id,
                        instance_id: Some(inst.id),
                        instance_name: Some(&inst.name),
                        vmid: inst.vmid,
                        kind: "network",
                        action: "RELEASED",
                        source: "panel",
                        limit_value: Some(base_bandwidth_mbps(inst)),
                        usage_percent: None,
                        reason: Some("Manual release by administrator"),
                        error: None,
                        event_key: None,
                        created_at: now,
                    },
                )
                .await;
            }
            if panel_release_disk {
                saved_state.disk = None;
                saved_rt.disk = Some(ResourceRuntime {
                    status: "NORMAL".into(),
                    source: "panel".into(),
                    reason: Some("Released manually by administrator".into()),
                    sampled_at: Some(now.timestamp_millis()),
                    ..Default::default()
                });
                record_event(
                    &state.db,
                    EventRecord {
                        node_id: node.id,
                        instance_id: Some(inst.id),
                        instance_name: Some(&inst.name),
                        vmid: inst.vmid,
                        kind: "disk",
                        action: "RELEASED",
                        source: "panel",
                        limit_value: None,
                        usage_percent: None,
                        reason: Some("Manual release by administrator"),
                        error: None,
                        event_key: None,
                        created_at: now,
                    },
                )
                .await;
            }
            save_panel_state(state, inst, &saved_state, &saved_rt, !agent_managed).await?;
            last_err = None;
            break;
        }
        if let Some(e) = last_err {
            return Err(AppError::from(e));
        }
    }

    // For Agent-managed resources, wait for confirmation of the signed command.
    let agent_release_kind = if agent_managed {
        match kind {
            "cpu" => Some("cpu"),
            "network" => Some("network"),
            "disk" if disk_agent => Some("disk"),
            "all" => Some("all"),
            _ => None,
        }
    } else {
        None
    };

    if let Some(akind) = agent_release_kind {
        let mut tx = state.db.begin().await?;
        let updated = tx.execute(
            r#"UPDATE "Node" SET "protectionRuleVersion" = "protectionRuleVersion" + 1
               WHERE "id" = $1 AND "protectionGeneration" = $2 AND "protectionMode" = 'agent'
                 AND "protectionHandover" = 'NONE'"#,
            db_params![node.id, node.protection_generation],
        ).await?;
        if updated != 1 || tx.query_opt(
            r#"SELECT "id" FROM "ProtectionCommand" WHERE "nodeId" = $1 AND "instanceId" = $2
               AND "status" = 'PENDING' AND ("kind" = $3 OR "kind" = 'all' OR $3 = 'all') LIMIT 1"#,
            db_params![node.id, inst.id, akind],
        ).await?.is_some() {
            return Err(AppError::conflict(t("protection.busy")));
        }
        let cmd_id = format!("rel_{}", random_token(12));
        tx
            .execute(
                r#"INSERT INTO "ProtectionCommand"
                   ("id", "nodeId", "instanceId", "vmid", "instanceName", "kind", "action", "status", "requestedBy", "createdAt")
                   VALUES ($1, $2, $3, $4, $5, $6, 'RELEASE', 'PENDING', $7, $8)"#,
                db_params![
                    cmd_id.clone(),
                    node.id,
                    inst.id,
                    inst.vmid,
                    inst.name.clone(),
                    akind.to_string(),
                    admin_id,
                    now
                ],
            )
            .await?;
        tx.commit().await?;
        return Ok(json!({
            "status": "PENDING",
            "via": "agent",
            "commandId": cmd_id,
            "kind": akind,
        }));
    }

    Ok(json!({
        "status": "SUCCEEDED",
        "via": "panel",
        "kind": kind,
    }))
}

// ───────── Legacy Panel Evaluator & Disk Protection ─────────

#[derive(Debug, Default, Serialize, Deserialize)]
struct Sample {
    at: i64,
    uptime: Option<i64>,
    vmid: i32,
    node: i32,
    disk: [Option<i64>; 2],
    net: [Option<i64>; 2],
    rules: Rules,
    since: [Option<i64>; 3],
    bases: [i32; 3],
}

fn rate(now: Option<i64>, prev: Option<i64>, ms: i64) -> Option<f64> {
    let (cur, old) = (now?, prev?);
    (ms > 0 && cur >= old && old >= 0).then(|| (cur - old) as f64 * 1000.0 / ms as f64)
}

fn usage(bytes: Option<f64>, base: i32, scale: f64) -> f64 {
    if base <= 0 {
        return 0.0;
    }
    bytes.unwrap_or_default() * 100.0 / (base as f64 * scale)
}

fn step(
    rule: Option<Rule>,
    cap: &Option<Cap>,
    since: &mut Option<i64>,
    percent: f64,
    start: i64,
    now: i64,
) -> Option<Cap> {
    let Some(rule) = rule.filter(|r| r.enabled) else {
        *since = None;
        return None;
    };
    if let Some(active) = cap {
        *since = None;
        return (active.until > now).then_some(Cap {
            limit: rule.limit,
            until: active.until,
        });
    }
    if !percent.is_finite() || percent < rule.threshold as f64 {
        *since = None;
        return None;
    }
    if now - *since.get_or_insert(start) < i64::from(rule.duration_minutes) * 60_000 {
        return None;
    }
    *since = None;
    Some(Cap {
        limit: rule.limit,
        until: now + i64::from(rule.recovery_minutes) * 60_000,
    })
}

struct EvalOutput {
    state: ProtectionState,
    cpu_pct: f64,
    disk_pct: f64,
    net_pct: f64,
    net_mbps: f64,
}

impl Sample {
    fn evaluate(
        &mut self,
        previous: Option<&Self>,
        caps: &ProtectionState,
        cpu: f64,
        host: Option<[Option<f64>; 2]>,
        max_gap: i64,
    ) -> EvalOutput {
        let prev = previous.filter(|p| {
            self.at > p.at
                && self.at - p.at <= max_gap
                && self.vmid == p.vmid
                && self.node == p.node
                && self.uptime >= p.uptime
        });
        let (mut disk, mut net, mut net_bps) = (0.0_f64, 0.0_f64, 0.0_f64);
        let mut interval = self.at;
        if let Some(p) = prev {
            let dt = self.at - p.at;
            if self.rules.cpu == p.rules.cpu {
                self.since[0] = p.since[0]
            }
            if self.rules.disk == p.rules.disk && self.bases[..2] == p.bases[..2] {
                self.since[1] = p.since[1];
                for i in 0..2 {
                    disk = disk.max(usage(
                        rate(self.disk[i], p.disk[i], dt),
                        self.bases[i],
                        1_048_576.0,
                    ));
                }
            }
            if self.rules.network == p.rules.network && self.bases[2] == p.bases[2] {
                self.since[2] = p.since[2];
                for i in 0..2 {
                    let speed = match host {
                        Some(h) => h[i],
                        None => rate(self.net[i], p.net[i], dt),
                    };
                    if let Some(sp) = speed {
                        net_bps = net_bps.max(sp);
                    }
                    net = net.max(usage(speed, self.bases[2], 125_000.0));
                }
            }
            interval = p.at;
        }
        let state = ProtectionState {
            cpu: step(
                self.rules.cpu,
                &caps.cpu,
                &mut self.since[0],
                cpu,
                self.at,
                self.at,
            ),
            disk: step(
                self.rules.disk,
                &caps.disk,
                &mut self.since[1],
                disk,
                interval,
                self.at,
            ),
            network: step(
                self.rules.network,
                &caps.network,
                &mut self.since[2],
                net,
                if host.is_some() { self.at } else { interval },
                self.at,
            ),
        };
        EvalOutput {
            state,
            cpu_pct: cpu,
            disk_pct: disk,
            net_pct: net,
            net_mbps: net_bps * 8.0 / 1_000_000.0,
        }
    }
}

// PVE canonicalizes key order and numeric formatting when reading a config back.
fn same_rate(raw: &str, key: &str, target: Option<f64>) -> bool {
    let value = raw.split(',').find_map(|p| p.strip_prefix(key));
    match (value, target) {
        (None, None) => true,
        (Some(s), Some(rate)) => s.parse::<f64>().is_ok_and(|n| (n - rate).abs() < 1e-6),
        _ => false,
    }
}

// Preserve all unrelated PVE options, including MAC, bridge, VLAN, backup and IOPS.
fn patch_selected(
    inst: &InstanceRow,
    old: &ProtectionState,
    cfg: &PveConfig,
    include_cpu: bool,
    include_net: bool,
    include_disk: bool,
) -> Result<PveConfig, AppError> {
    let mut set = PveConfig::new();
    let caps = &inst.protection_state;
    if include_cpu && (old.cpu.is_some() || caps.cpu.is_some()) {
        let target = cpu_limit_value(inst.cpu, caps.cpu_allowance(inst.cpu_allowance));
        let current = cfg
            .get("cpulimit")
            .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
            .unwrap_or_default();
        if (target - current).abs() > 1e-6 {
            set.insert("cpulimit".into(), json!(target));
        }
    }
    let missing = || AppError::conflict("PVE resource configuration unavailable");
    if include_net && (old.network.is_some() || caps.network.is_some()) {
        let rate = format_rate(nic_rate_mbs(inst));
        let v6 = !parse_ipv6_list(inst.public_ipv6.as_deref()).is_empty();
        for key in ["net0", "net1"] {
            if key == "net1" && !v6 {
                continue;
            }
            let raw = cfg.get(key).and_then(Value::as_str).ok_or_else(missing)?;
            if same_rate(raw, "rate=", nic_rate_mbs(inst)) {
                continue;
            }
            let parts: Vec<_> = raw.split(',').filter(|s| !s.starts_with("rate=")).collect();
            let target = parts.join(",") + &rate;
            if target != raw {
                set.insert(key.into(), json!(target));
            }
        }
    }
    if include_disk && (old.disk.is_some() || caps.disk.is_some()) {
        let io = disk_limits(inst);
        let root = detect_qemu_root_key(cfg);
        if !cfg.contains_key(&root) {
            return Err(missing());
        }
        for (k, v) in cfg {
            if k != &root && !(k.starts_with("scsi") && is_volume_slot(k)) {
                continue;
            }
            let raw = v.as_str().ok_or_else(missing)?;
            if raw.contains("media=cdrom") || raw.contains(":cloudinit") {
                continue;
            }
            if same_rate(raw, "mbps_rd=", io.mbps_rd.map(f64::from))
                && same_rate(raw, "mbps_wr=", io.mbps_wr.map(f64::from))
            {
                continue;
            }
            let mut parts: Vec<String> = raw
                .split(',')
                .filter(|s| !s.starts_with("mbps_rd=") && !s.starts_with("mbps_wr="))
                .map(str::to_owned)
                .collect();
            if let Some(rd) = io.mbps_rd {
                parts.push(format!("mbps_rd={rd}"))
            }
            if let Some(wr) = io.mbps_wr {
                parts.push(format!("mbps_wr={wr}"))
            }
            let target = parts.join(",");
            if raw != target {
                set.insert(k.clone(), json!(target));
            }
        }
    }
    if !set.is_empty() {
        if let Some(digest) = cfg.get("digest") {
            set.insert("digest".into(), digest.clone());
        }
    }
    Ok(set)
}

async fn save_panel_state(
    state: &AppState,
    inst: &InstanceRow,
    caps: &ProtectionState,
    runtime: &ProtectionRuntime,
    panel_cpu_net: bool,
) -> Result<(), AppError> {
    let mut tx = state.db.begin().await?;
    // When Agent manages CPU/network, reload current DB state and ONLY update the disk slice
    // so concurrent Agent CPU/network reports are never clobbered.
    let (merged_caps, merged_rt) = if !panel_cpu_net {
        let lock = if tx.is_sqlite() { "" } else { " FOR UPDATE" };
        let fresh = tx
            .query_opt(
                &format!(r#"SELECT "protectionState", "protectionRuntime" FROM "Instance" WHERE "id" = $1 AND "nodeId" = $2 AND "vmid" = $3{lock}"#),
                db_params![inst.id, inst.node_id, inst.vmid],
            )
            .await?
            .ok_or_else(|| AppError::conflict("Instance moved during protection update"))?;
        let mut st = ProtectionState::from_json(fresh.opt_json("protectionState"));
        let mut rt = ProtectionRuntime::from_json(fresh.opt_json("protectionRuntime").as_ref());
        st.disk = caps.disk.clone();
        rt.disk = runtime.disk.clone();
        (st, rt)
    } else {
        (caps.clone(), runtime.clone())
    };
    let value = (!merged_caps.is_empty()).then(|| json!(merged_caps));
    let rt_val = json!(merged_rt);
    let affected = tx
        .execute(
            r#"UPDATE "Instance"
               SET "protectionState" = $1, "protectionRuntime" = $2
               WHERE "id" = $3 AND "nodeId" = $4 AND "vmid" = $5
                 AND EXISTS (SELECT 1 FROM "Node" WHERE "id" = $4
                      AND (("protectionMode" = 'panel' AND "protectionHandover" = 'NONE')
                        OR (NOT $6 AND NOT "protectionDiskAgent")))"#,
            db_params![value, rt_val, inst.id, inst.node_id, inst.vmid, panel_cpu_net],
        )
        .await?;
    if affected != 1 {
        return Err(AppError::conflict("Instance moved during protection update"));
    }
    tx.commit().await?;
    Ok(())
}

fn panel_resource_runtime(
    rule: Option<Rule>,
    cap: Option<&Cap>,
    old_cap: Option<&Cap>,
    since: Option<i64>,
    usage_pct: f64,
    current_mbps: Option<f64>,
    normal_limit: Option<i32>,
    now: i64,
) -> ResourceRuntime {
    let status = if cap.is_some() {
        "LIMITED"
    } else if since.is_some() && rule.is_some_and(|r| r.enabled) {
        "OBSERVING"
    } else {
        "NORMAL"
    };
    let triggered_at = match (old_cap, cap) {
        (None, Some(_)) => Some(now),
        (Some(_), Some(c)) => rule.map(|r| c.until - i64::from(r.recovery_minutes) * 60_000),
        _ => None,
    };
    ResourceRuntime {
        status: status.to_string(),
        disk_rates: None,
        source: "panel".to_string(),
        usage_percent: Some((usage_pct * 10.0).round() / 10.0),
        current_mbps: current_mbps.map(|v| (v * 100.0).round() / 100.0),
        observing_since: since,
        triggered_at,
        until: cap.map(|c| c.until),
        applied_limit: cap.map(|c| c.limit),
        effective_limit: None,
        normal_limit,
        reason: None,
        last_error: None,
        sampled_at: Some(now),
    }
}

pub(super) async fn collect(
    state: &AppState,
    node: &NodeRow,
    pve: &dyn PveApi,
    inst: &InstanceRow,
    remote: &PveInstanceFull,
    now: i64,
    host: Option<[Option<f64>; 2]>,
) -> Result<(), AppError> {
    let panel_cpu_net = node.panel_manages_cpu_net_protection();
    if node.agent_manages_disk() {
        return Ok(());
    }
    let old = &inst.protection_state;
    let raw_rules = parse_rules(inst.resource_protection.as_ref());
    // When Agent owns CPU/network (or during handover), panel MUST ONLY evaluate disk!
    let eval_rules = if panel_cpu_net {
        raw_rules.clone()
    } else {
        Rules {
            cpu: None,
            disk: raw_rules.disk,
            network: None,
        }
    };
    let key = format!("protection:sample:{}", inst.id);
    let active = [eval_rules.cpu, eval_rules.disk, eval_rules.network]
        .into_iter()
        .flatten()
        .any(|r| r.enabled);
    let panel_has_cap = if panel_cpu_net {
        !old.is_empty()
    } else {
        old.disk.is_some()
    };
    if !active && !panel_has_cap {
        let _ = state.kv.del(&key).await;
        return Ok(());
    }
    let rf = inst.pve_ref();
    let (id, name) = parse_pve_metadata(Some(&remote.description));
    if remote.template
        || rf.vmid != Some(remote.vmid)
        || rf.guest_type != Some(remote.guest_type)
        || id != Some(inst.id)
        || name.as_deref() != Some(inst.name.as_str())
    {
        let _ = state.kv.del(&key).await;
        return Err(AppError::conflict("PVE ownership mismatch"));
    }
    let st = remote
        .state
        .as_ref()
        .ok_or_else(|| AppError::conflict("Missing PVE metrics"))?;
    let running = inst.status == "RUNNING" && st.status == "Running";
    let prev: Option<Sample> = state
        .kv
        .get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok());
    let (rx, tx) = super::metrics::sum_counters(Some(st), inst.mac_address.as_deref());
    let mut sample = Sample {
        at: now,
        uptime: st.uptime,
        vmid: remote.vmid,
        node: inst.node_id,
        disk: [st.disk_read_bytes, st.disk_write_bytes],
        net: [Some(rx), Some(tx)],
        bases: [
            inst.disk_read,
            inst.disk_write,
            bandwidth([inst.bandwidth_in, inst.bandwidth_out]),
        ],
        rules: eval_rules.clone(),
        ..Sample::default()
    };
    let interval = state.config.metrics_interval_sec.max(10);
    let cpu = if running && panel_cpu_net {
        cpu_usage_percent(
            st.cpu_ratio.unwrap_or_default(),
            st.cpus,
            inst.cpu,
            inst.cpu_allowance,
        )
    } else {
        0.0
    };
    let eval_old = if panel_cpu_net {
        old.clone()
    } else {
        ProtectionState {
            cpu: None,
            disk: old.disk.clone(),
            network: None,
        }
    };
    let out = sample.evaluate(
        prev.as_ref().filter(|_| running),
        &eval_old,
        cpu,
        host,
        interval as i64 * 1500,
    );
    if running && active {
        let _ = state
            .kv
            .set_ex(&key, &json!(sample).to_string(), interval * 2)
            .await;
    } else {
        let _ = state.kv.del(&key).await;
    }

    let desired = if panel_cpu_net {
        out.state
    } else {
        // Strictly preserve Agent-reported cpu & network caps!
        ProtectionState {
            cpu: old.cpu.clone(),
            disk: out.state.disk,
            network: old.network.clone(),
        }
    };

    let mut next_rt = ProtectionRuntime::from_json(inst.protection_runtime.as_ref());
    if panel_cpu_net {
        next_rt.reported_at = Some(now);
        next_rt.cpu = eval_rules.cpu.is_some_and(|r| r.enabled).then(|| {
            panel_resource_runtime(
                eval_rules.cpu,
                desired.cpu.as_ref(),
                old.cpu.as_ref(),
                sample.since[0],
                out.cpu_pct,
                None,
                inst.cpu_allowance,
                now,
            )
        });
        next_rt.network = eval_rules.network.is_some_and(|r| r.enabled).then(|| {
            panel_resource_runtime(
                eval_rules.network,
                desired.network.as_ref(),
                old.network.as_ref(),
                sample.since[2],
                out.net_pct,
                Some(out.net_mbps),
                Some(bandwidth([inst.bandwidth_in, inst.bandwidth_out])),
                now,
            )
        });
    }
    if eval_rules.disk.is_some_and(|r| r.enabled) || old.disk.is_some() {
        next_rt.disk = Some(panel_resource_runtime(
            eval_rules.disk,
            desired.disk.as_ref(),
            old.disk.as_ref(),
            sample.since[1],
            out.disk_pct,
            None,
            Some(inst.disk_read.max(inst.disk_write)),
            now,
        ));
    }

    let disk_changed = desired.disk != old.disk;
    let cpu_net_changed = panel_cpu_net && (desired.cpu != old.cpu || desired.network != old.network);
    if !disk_changed && !cpu_net_changed && desired.is_empty() && old.is_empty() {
        // Update lightweight observing runtime when actively observing so UI reflects status.
        let observing_changed = sample.since.iter().any(|s| s.is_some())
            || inst.protection_runtime.as_ref().and_then(|v| v.get("cpu")).is_some();
        if observing_changed && (panel_cpu_net || eval_rules.disk.is_some_and(|r| r.enabled)) {
            let _ = save_panel_state(state, inst, &desired, &next_rt, panel_cpu_net).await;
        }
        return Ok(());
    }
    if (desired.disk.is_some() || old.disk.is_some()) && remote.guest_type != PveGuestType::Qemu {
        return Err(AppError::conflict("Unsupported PVE disk limits"));
    }

    let mut target = inst.clone();
    target.protection_state = desired.clone();
    let changes = patch_selected(
        &target,
        old,
        &remote.config,
        panel_cpu_net,
        panel_cpu_net,
        true,
    )?;

    // Record new limits before the PUT. Keep expired limits until restoration
    // succeeds, so a timeout or restart can be reconciled on the next sample.
    let pending = ProtectionState {
        cpu: if panel_cpu_net {
            desired.cpu.clone().or_else(|| old.cpu.clone())
        } else {
            old.cpu.clone()
        },
        disk: desired.disk.clone().or_else(|| old.disk.clone()),
        network: if panel_cpu_net {
            desired.network.clone().or_else(|| old.network.clone())
        } else {
            old.network.clone()
        },
    };
    if pending != *old {
        save_panel_state(state, inst, &pending, &next_rt, panel_cpu_net).await?;
    }
    if !changes.is_empty() {
        if !find_node_by_id(&state.db, node.id).await?.is_some_and(|n|
            !n.agent_manages_disk() && (!panel_cpu_net || n.panel_manages_cpu_net_protection())
                && n.protection_generation == node.protection_generation
        ) {
            return Ok(());
        }
        pve.update_config(&rf, changes, &[]).await?;
    }
    if desired != pending || disk_changed || cpu_net_changed {
        save_panel_state(state, inst, &desired, &next_rt, panel_cpu_net).await?;
    }
    if desired != *old {
        let now_dt = DateTime::from_timestamp_millis(now).unwrap_or_else(Utc::now);
        for (kind, prev_c, next_c, pct) in [
            ("cpu", &old.cpu, &desired.cpu, out.cpu_pct),
            ("network", &old.network, &desired.network, out.net_pct),
            ("disk", &old.disk, &desired.disk, out.disk_pct),
        ] {
            if kind != "disk" && !panel_cpu_net {
                continue;
            }
            match (prev_c, next_c) {
                (None, Some(c)) => {
                    record_event(
                        &state.db,
                        EventRecord {
                            node_id: node.id,
                            instance_id: Some(inst.id),
                            instance_name: Some(&inst.name),
                            vmid: inst.vmid,
                            kind,
                            action: "TRIGGERED",
                            source: "panel",
                            limit_value: Some(c.limit),
                            usage_percent: Some((pct * 10.0).round() / 10.0),
                            reason: Some("Sustained usage exceeded threshold"),
                            error: None,
                            event_key: None,
                            created_at: now_dt,
                        },
                    )
                    .await;
                }
                (Some(_), None) => {
                    record_event(
                        &state.db,
                        EventRecord {
                            node_id: node.id,
                            instance_id: Some(inst.id),
                            instance_name: Some(&inst.name),
                            vmid: inst.vmid,
                            kind,
                            action: "RECOVERED",
                            source: "panel",
                            limit_value: None,
                            usage_percent: Some((pct * 10.0).round() / 10.0),
                            reason: Some("Temporary limit expired or disabled"),
                            error: None,
                            event_key: None,
                            created_at: now_dt,
                        },
                    )
                    .await;
                }
                _ => {}
            }
        }
        prune_old_events(&state.db, node.id).await;
        tracing::info!(
            instance_id = inst.id,
            ?desired,
            "resource protection updated"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(limit: i32) -> Rule {
        Rule {
            enabled: true,
            threshold: 90,
            duration_minutes: 2,
            limit,
            recovery_minutes: 30,
        }
    }

    fn sample(minute: i64) -> Sample {
        Sample {
            at: minute * 60_000,
            rules: Rules {
                cpu: Some(rule(20)),
                disk: Some(rule(5)),
                network: Some(rule(10)),
            },
            bases: [100, 50, 100],
            disk: [None, Some(minute * 45 * 60 * 1_048_576)],
            net: [Some(minute * 90 * 60 * 125_000), None],
            ..Default::default()
        }
    }

    #[test]
    fn cpu_usage_ratio_scales_by_effective_quota() {
        // 4 cores, 50% base allowance => 2.0 effective cores.
        // Using 1.8 cores => PVE cpu=0.45, cpus=4 => usage = 1.8 / 2.0 = 90%.
        let pct = cpu_usage_percent(0.45, Some(4.0), 4, Some(50));
        assert!((pct - 90.0).abs() < 1e-6, "got {pct}");
        // Unset base allowance => 4.0 effective cores. cpu=0.9, cpus=4 => 90%.
        let pct2 = cpu_usage_percent(0.9, Some(4.0), 4, None);
        assert!((pct2 - 90.0).abs() < 1e-6, "got {pct2}");
        // 100% base allowance => 4.0 effective cores.
        let pct3 = cpu_usage_percent(0.5, Some(4.0), 4, Some(100));
        assert!((pct3 - 50.0).abs() < 1e-6, "got {pct3}");
    }

    #[test]
    fn sustained_usage_expires_independently_and_cannot_extend_its_own_cap() {
        let empty = ProtectionState::default();
        let mut a = sample(0);
        assert_eq!(a.evaluate(None, &empty, 94.0, None, 90000).state, empty);
        let mut b = sample(1);
        assert_eq!(b.evaluate(Some(&a), &empty, 99.0, None, 90000).state, empty);
        let mut c = sample(2);
        let limited = c.evaluate(Some(&b), &empty, 90.0, None, 90000).state;
        assert_eq!(limited.disk.as_ref().unwrap().limit, 5);
        assert_eq!(limited.network.as_ref().unwrap().limit, 10);
        assert_eq!(limited.cpu.as_ref().unwrap().until, 32 * 60000);
        let mut d = sample(3);
        d.rules.network = None;
        let during = d.evaluate(Some(&c), &limited, 0.0, None, 90000).state;
        assert!(during.network.is_none());
        assert_eq!(during.disk, limited.disk);
        assert_eq!(during.cpu, limited.cpu);
        assert_eq!(
            sample(32).evaluate(None, &during, 100.0, None, 90000).state,
            empty
        );
    }

    #[test]
    fn discontinuous_or_reset_counters_cannot_trigger() {
        let empty = ProtectionState::default();
        let mut a = sample(0);
        a.evaluate(None, &empty, 95.0, None, 90000);
        let mut b = sample(1);
        b.evaluate(Some(&a), &empty, 95.0, None, 90000);
        assert_eq!(
            sample(3).evaluate(Some(&b), &empty, 95.0, None, 90000).state,
            empty
        );
        let mut reset = sample(2);
        reset.disk = [None, Some(1)];
        reset.net = [Some(1), None];
        assert_eq!(reset.evaluate(Some(&b), &empty, 89.0, None, 90000).state, empty);
        assert_eq!(
            sample(3).evaluate(Some(&reset), &empty, 100.0, None, 90000).state,
            empty
        );
        let mut changed = sample(2);
        changed.rules.cpu.as_mut().unwrap().threshold = 91;
        changed.bases = [0; 3];
        assert_eq!(changed.evaluate(Some(&b), &empty, 95.0, None, 90000).state, empty);
    }

    #[test]
    fn unsupported_or_ineffective_rules_are_rejected() {
        assert!(validate(Some(&json!({"cpu":rule(60)})), true, 256, None, [0; 2], [0; 2]).is_err());
        let disk = json!({"disk":rule(5)});
        assert!(validate(Some(&disk), false, 2, None, [20, 20], [0, 0]).is_err());
        assert!(validate(Some(&disk), true, 2, None, [0, 0], [0, 0]).is_err());
        assert!(validate(Some(&disk), true, 2, None, [10, 0], [0, 0]).is_ok());
        // Network with no base bandwidth must be rejected.
        assert!(validate(Some(&json!({"network":rule(10)})), true, 2, None, [0, 0], [0, 0]).is_err());
        assert!(validate(
            Some(&json!({"network":rule(10)})),
            true,
            2,
            None,
            [0, 0],
            [10, 100]
        )
        .is_err());
        // CPU temporary limit must be strictly below base allowance and effective trigger level.
        assert!(validate(
            Some(&json!({"cpu":rule(20)})),
            true,
            2,
            Some(15),
            [0, 0],
            [0, 0]
        )
        .is_err());
        // 50% allowance * 90% threshold = 45% effective trigger => limit 45% must be rejected, 40% allowed.
        assert!(validate(
            Some(&json!({"cpu":rule(45)})),
            true,
            4,
            Some(50),
            [0, 0],
            [0, 0]
        )
        .is_err());
        assert!(validate(
            Some(&json!({"cpu":rule(40)})),
            true,
            4,
            Some(50),
            [0, 0],
            [0, 0]
        )
        .is_ok());
        assert!(validate(
            Some(&json!({"cpu":{"enabled":true}})),
            true,
            2,
            None,
            [0, 0],
            [0, 0]
        )
        .is_err());
    }
}
