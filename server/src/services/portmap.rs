use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::kv::KvStore;
use crate::services::allocation::allocate_public_port_db;
use crate::services::models::{InstanceRow, NodeRow, PortMappingRow};
use crate::services::spec::{build_portmap_rules, AgentPortmapRule};
use crate::shared::{is_nat_type, port_quota_cost};
use crate::state::AppState;

fn version_key(node_id: i32) -> String {
    format!("portmap:ver:{node_id}")
}

fn status_key(node_id: i32) -> String {
    format!("portmap:status:{node_id}")
}

/// 端口映射发生变更时递增版本号，宿主机 Agent 下次心跳即拉取并原子更新 nftables DNAT 规则
pub async fn bump_portmap_version(kv: &KvStore, node_id: i32) -> i64 {
    kv.incr(&version_key(node_id)).await.unwrap_or(1)
}

pub async fn portmap_version(kv: &KvStore, node_id: i32) -> i64 {
    kv.get(&version_key(node_id))
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPortmapConfig {
    pub version: i64,
    pub nat_bridge: String,
    pub nat_cidr: String,
    pub rules: Vec<AgentPortmapRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPortmapStatus {
    pub version: i64,
    pub ok: bool,
    pub applied_count: i32,
    pub error: Option<String>,
    pub updated_at: Option<String>,
}

/// 宿主机 Agent 拉取节点全部有效端口映射规则（签名下发）
pub async fn agent_portmap_config(state: &AppState, node: &NodeRow) -> Result<AgentPortmapConfig, AppError> {
    let version = portmap_version(&state.kv, node.id).await;
    let rows = state
        .db
        .query_all(
            r#"SELECT pm.*, i."name" AS "instName", i."vmid" AS "instVmid", i."type" AS "instType", i."privateIp" AS "instPrivateIp"
               FROM "PortMapping" pm
               INNER JOIN "Instance" i ON i."id" = pm."instanceId"
               WHERE pm."nodeId" = $1
                 AND i."status" NOT IN ('DELETED', 'DELETING')
                 AND i."privateIp" IS NOT NULL
               ORDER BY pm."id" ASC"#,
            db_params![node.id],
        )
        .await?;

    let mut rules = Vec::new();
    let has_listen = !node.public_ip.is_empty()
        || (!node.nat_listen_address.is_empty() && node.nat_listen_address != "0.0.0.0");
    if has_listen {
        for r in rows {
            let mapping = PortMappingRow::from_row(&r);
            let inst_type = r.str("instType");
            let priv_ip = r.opt_str("instPrivateIp");
            if !is_nat_type(&inst_type) || priv_ip.is_none() {
                continue;
            }
            let inst_name = r.str("instName");
            let inst_vmid = r.opt_i32("instVmid");
            if let Ok(mut part) = build_portmap_rules(
                node,
                mapping.instance_id,
                &inst_name,
                inst_vmid,
                priv_ip.as_deref(),
                &mapping,
            ) {
                rules.append(&mut part);
            }
        }
    }
    Ok(AgentPortmapConfig {
        version,
        nat_bridge: node.nat_network.clone(),
        nat_cidr: node
            .nat_cidr
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| node.nat_cidr_install.clone()),
        rules,
    })
}

pub async fn save_portmap_status(kv: &KvStore, node_id: i32, mut status: AgentPortmapStatus) {
    status.updated_at = Some(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    if let Ok(raw) = serde_json::to_string(&status) {
        let _ = kv.set_ex(&status_key(node_id), &raw, 7 * 86400).await;
    }
}

pub async fn get_portmap_status(kv: &KvStore, node_id: i32) -> Option<AgentPortmapStatus> {
    let raw = kv.get(&status_key(node_id)).await.ok()??;
    serde_json::from_str(&raw).ok()
}

pub struct PortMappingInput {
    pub protocol: String,
    pub private_port: i32,
    pub public_port: Option<i32>,
    pub description: Option<String>,
}

pub async fn add_port_mapping(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    input: PortMappingInput,
    system: bool,
) -> Result<PortMappingRow, AppError> {
    if !is_nat_type(&inst.r#type) {
        return Err(AppError::bad_request(t("port.natOnly")));
    }
    if node.network_mode == "IPV6_ONLY" {
        return Err(AppError::bad_request(t("port.ipv6Only")));
    }
    if inst.private_ip.is_none() {
        return Err(AppError::bad_request(t("port.noPrivateIp")));
    }
    let lock_key = format!("node-ports:{}", inst.node_id);
    let mapping = state
        .kv
        .with_app_lock(&lock_key, 10_000, || async {
            if !system {
                let existing = state
                    .db
                    .query_all(
                        r#"SELECT "protocol" FROM "PortMapping" WHERE "instanceId" = $1 AND "system" = false"#,
                        db_params![inst.id],
                    )
                    .await?;
                let used: i32 = existing
                    .iter()
                    .map(|r| port_quota_cost(&r.str("protocol")))
                    .sum();
                let cost = port_quota_cost(&input.protocol);
                if used + cost > inst.port_limit {
                    let msg = if used < inst.port_limit {
                        t_vars("port.limitTcpUdp", &[("left", &(inst.port_limit - used).to_string())])
                    } else {
                        t_vars("port.limit", &[("limit", &inst.port_limit.to_string())])
                    };
                    return Err(AppError::bad_request(msg));
                }
            }
            let public_port = allocate_public_port_db(&state.db, node, input.public_port).await?;
            let now = Utc::now();
            let res = state
                .db
                .query_one(
                    r#"INSERT INTO "PortMapping" ("instanceId", "nodeId", "protocol", "publicPort", "privatePort", "description", "system", "createdAt")
                       VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                       RETURNING *"#,
                    db_params![
                        inst.id,
                        inst.node_id,
                        input.protocol.clone(),
                        public_port,
                        input.private_port,
                        input.description.clone().filter(|s| !s.is_empty()),
                        system,
                        now
                    ],
                )
                .await;
            match res {
                Ok(row) => Ok(PortMappingRow::from_row(&row)),
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("UNIQUE") || msg.contains("duplicate key") || msg.contains("23505") {
                        Err(AppError::conflict(t_vars("port.taken", &[("port", &public_port.to_string())])))
                    } else {
                        Err(e.into())
                    }
                }
            }
        })
        .await?;

    bump_portmap_version(&state.kv, inst.node_id).await;
    Ok(mapping)
}

pub async fn remove_port_mapping(
    state: &AppState,
    inst: &InstanceRow,
    mapping: &PortMappingRow,
    force: bool,
) -> Result<(), AppError> {
    if mapping.system && !force {
        return Err(AppError::bad_request(t("port.systemProtected")));
    }
    state
        .db
        .execute(r#"DELETE FROM "PortMapping" WHERE "id" = $1"#, db_params![mapping.id])
        .await?;
    bump_portmap_version(&state.kv, inst.node_id).await;
    Ok(())
}

/// 触发宿主机 Agent 重新同步节点端口映射规则（nftables）
pub async fn reconcile_port_mappings(state: &AppState, inst: &InstanceRow) {
    if !is_nat_type(&inst.r#type) || inst.private_ip.is_none() {
        return;
    }
    bump_portmap_version(&state.kv, inst.node_id).await;
}
