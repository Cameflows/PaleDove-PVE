use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use chrono::Utc;
use rand::rngs::OsRng;
use rand::Rng;
use regex::Regex;

use crate::db::{Db, DbTx};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::ip::{allocate_from_cidr, allocate_ipv6_prefix, is_ipv4, parse_cidr, parse_ipv6_cidr, u128_to_ipv6};
use crate::pve::types::{value_to_string, PveConfig, PveError};
use crate::services::models::NodeRow;
use crate::shared::parse_ipv6_list;
use crate::state::AppState;

/// 确保节点已同步 NAT 网络网段（从 PVE 网桥读取 cidr）
pub async fn ensure_nat_network(state: &AppState, node: &NodeRow) -> Result<NodeRow, AppError> {
    if node.nat_cidr.as_deref().is_some_and(|s| !s.is_empty()) {
        return Ok(node.clone());
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let network = pve.get_network(&node.nat_network).await?;
    let cidr = network.cidr.as_deref().unwrap_or("");
    if cidr.is_empty() || cidr == "none" {
        return Err(AppError::from(PveError::new(
            t_vars("node.noIpv4Network", &[("network", &node.nat_network)]),
            502,
        )));
    }
    parse_cidr(cidr).map_err(|e| AppError::bad_request(e.to_string()))?;
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"UPDATE "Node" SET "natCidr" = $1, "updatedAt" = $2 WHERE "id" = $3 RETURNING *"#,
            db_params![cidr.to_string(), now, node.id],
        )
        .await?;
    Ok(NodeRow::from_row(&row))
}

/// 从 PVE 实例配置里提取绑定在指定网桥上的静态 IPv4 地址
pub fn extract_guest_bridge_ipv4(config: &PveConfig, bridge: &str) -> Vec<String> {
    static NET_RE: OnceLock<Regex> = OnceLock::new();
    static IP_RE: OnceLock<Regex> = OnceLock::new();
    let net_re = NET_RE.get_or_init(|| Regex::new(r"^net(\d+)$").unwrap());
    let ip_re = IP_RE.get_or_init(|| Regex::new(r"(?:^|,)ip=(\d+\.\d+\.\d+\.\d+)").unwrap());
    let bridge_needle = format!("bridge={bridge}");

    let mut ips = Vec::new();
    for (key, val) in config {
        let Some(caps) = net_re.captures(key) else {
            continue;
        };
        let s = value_to_string(val);
        let has_bridge = s.split(',').any(|p| p == bridge_needle);
        if !has_bridge {
            continue;
        }
        if let Some(m) = ip_re.captures(&s).and_then(|c| c.get(1)) {
            if is_ipv4(m.as_str()) {
                ips.push(m.as_str().to_string());
            }
        }
        let idx = &caps[1];
        if let Some(ci) = config.get(&format!("ipconfig{idx}")) {
            let ci_s = value_to_string(ci);
            if let Some(m) = ip_re.captures(&ci_s).and_then(|c| c.get(1)) {
                if is_ipv4(m.as_str()) {
                    ips.push(m.as_str().to_string());
                }
            }
        }
    }
    ips
}

pub struct OwnGuestFilter<'a> {
    pub name: &'a str,
    pub vmid: Option<i32>,
    pub mac_address: Option<&'a str>,
}

/// 扫描 PVE 宿主机上所有接入 NAT 网桥的实例已占用的内网 IPv4（防止与手动创建的 VM/CT 冲突）。
pub async fn host_private_ips(
    state: &AppState,
    node: &NodeRow,
    own: Option<OwnGuestFilter<'_>>,
) -> Result<HashSet<String>, AppError> {
    let pve = state.pve.get(&node.to_conn()).await;
    let (network, guests) = tokio::join!(pve.get_network(&node.nat_network), pve.list_instances());
    let guests = guests?;
    let mut occupied = HashSet::new();
    if let Ok(net) = network {
        if let Some(gw) = net.cidr.as_deref().and_then(|c| c.split('/').next()) {
            if is_ipv4(gw) {
                occupied.insert(gw.to_string());
            }
        }
    }
    let own_mac = own
        .as_ref()
        .and_then(|o| o.mac_address)
        .map(|m| m.to_ascii_lowercase());
    for guest in guests {
        if let Some(o) = &own {
            if o.vmid.is_some_and(|id| id == guest.vmid) || guest.name == o.name {
                continue;
            }
        }
        if let Some(ref mac) = own_mac {
            let net0 = guest
                .config
                .get("net0")
                .map(value_to_string)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if net0.contains(mac) {
                continue;
            }
        }
        for ip in extract_guest_bridge_ipv4(&guest.config, &node.nat_network) {
            occupied.insert(ip);
        }
    }
    Ok(occupied)
}

/// 获取 PVE 宿主机上已使用的 VMID 集合
pub async fn host_used_vmids(
    state: &AppState,
    node: &NodeRow,
    own_name: Option<&str>,
    own_vmid: Option<i32>,
) -> Result<HashSet<i32>, AppError> {
    let pve = state.pve.get(&node.to_conn()).await;
    let guests = pve.list_instances().await?;
    let mut used = HashSet::new();
    for g in guests {
        if own_vmid.is_some_and(|id| id == g.vmid) || own_name.is_some_and(|n| n == g.name) {
            continue;
        }
        used.insert(g.vmid);
    }
    Ok(used)
}

fn pick_vmid_from_used(used: &HashSet<i32>, preferred: Option<i32>) -> Result<i32, AppError> {
    if let Some(p) = preferred {
        if (100..=999_999_999).contains(&p) && !used.contains(&p) {
            return Ok(p);
        }
    }
    for id in 100..=999_999_999 {
        if !used.contains(&id) {
            return Ok(id);
        }
    }
    Err(AppError::conflict(t("node.vmidExhausted")))
}

pub async fn allocate_vmid_db(
    db: &Db,
    node_id: i32,
    host_vmids: &HashSet<i32>,
    preferred: Option<i32>,
    exclude_instance_id: Option<i32>,
) -> Result<i32, AppError> {
    let rows = if let Some(ex) = exclude_instance_id {
        db.query_all(
            r#"SELECT "vmid" FROM "Instance" WHERE "nodeId" = $1 AND "vmid" IS NOT NULL AND "id" <> $2"#,
            db_params![node_id, ex],
        )
        .await?
    } else {
        db.query_all(
            r#"SELECT "vmid" FROM "Instance" WHERE "nodeId" = $1 AND "vmid" IS NOT NULL"#,
            db_params![node_id],
        )
        .await?
    };
    let mut used = host_vmids.clone();
    for r in rows {
        if let Some(v) = r.opt_i32("vmid") {
            used.insert(v);
        }
    }
    pick_vmid_from_used(&used, preferred)
}

pub async fn allocate_vmid_tx(
    tx: &mut DbTx<'_>,
    node_id: i32,
    host_vmids: &HashSet<i32>,
    preferred: Option<i32>,
    exclude_instance_id: Option<i32>,
) -> Result<i32, AppError> {
    let rows = if let Some(ex) = exclude_instance_id {
        tx.query_all(
            r#"SELECT "vmid" FROM "Instance" WHERE "nodeId" = $1 AND "vmid" IS NOT NULL AND "id" <> $2"#,
            db_params![node_id, ex],
        )
        .await?
    } else {
        tx.query_all(
            r#"SELECT "vmid" FROM "Instance" WHERE "nodeId" = $1 AND "vmid" IS NOT NULL"#,
            db_params![node_id],
        )
        .await?
    };
    let mut used = host_vmids.clone();
    for r in rows {
        if let Some(v) = r.opt_i32("vmid") {
            used.insert(v);
        }
    }
    pick_vmid_from_used(&used, preferred)
}

pub async fn used_private_ips_db(
    db: &Db,
    node_id: i32,
    host_ips: &HashSet<String>,
    exclude_instance_id: Option<i32>,
) -> Result<HashSet<String>, AppError> {
    let rows = if let Some(ex) = exclude_instance_id {
        db.query_all(
            r#"SELECT "privateIp" FROM "Instance" WHERE "nodeId" = $1 AND "privateIp" IS NOT NULL AND "id" <> $2"#,
            db_params![node_id, ex],
        )
        .await?
    } else {
        db.query_all(
            r#"SELECT "privateIp" FROM "Instance" WHERE "nodeId" = $1 AND "privateIp" IS NOT NULL"#,
            db_params![node_id],
        )
        .await?
    };
    let mut used = host_ips.clone();
    for r in rows {
        if let Some(ip) = r.opt_str("privateIp") {
            used.insert(ip);
        }
    }
    Ok(used)
}

pub async fn used_private_ips_tx(
    tx: &mut DbTx<'_>,
    node_id: i32,
    host_ips: &HashSet<String>,
    exclude_instance_id: Option<i32>,
) -> Result<HashSet<String>, AppError> {
    let rows = if let Some(ex) = exclude_instance_id {
        tx.query_all(
            r#"SELECT "privateIp" FROM "Instance" WHERE "nodeId" = $1 AND "privateIp" IS NOT NULL AND "id" <> $2"#,
            db_params![node_id, ex],
        )
        .await?
    } else {
        tx.query_all(
            r#"SELECT "privateIp" FROM "Instance" WHERE "nodeId" = $1 AND "privateIp" IS NOT NULL"#,
            db_params![node_id],
        )
        .await?
    };
    let mut used = host_ips.clone();
    for r in rows {
        if let Some(ip) = r.opt_str("privateIp") {
            used.insert(ip);
        }
    }
    Ok(used)
}

pub async fn allocate_private_ip_db(
    db: &Db,
    node: &NodeRow,
    host_ips: &HashSet<String>,
) -> Result<String, AppError> {
    let cidr = node
        .nat_cidr
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::conflict(t("node.natNotSynced")))?;
    let used = used_private_ips_db(db, node.id, host_ips, None).await?;
    allocate_from_cidr(cidr, &used, 1)
        .map_err(|e| AppError::bad_request(e.to_string()))?
        .ok_or_else(|| AppError::conflict(t("node.privateIpExhausted")))
}

pub async fn allocate_private_ip_tx(
    tx: &mut DbTx<'_>,
    node: &NodeRow,
    host_ips: &HashSet<String>,
    exclude_instance_id: Option<i32>,
) -> Result<String, AppError> {
    let cidr = node
        .nat_cidr
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::conflict(t("node.natNotSynced")))?;
    let rows = if let Some(ex) = exclude_instance_id {
        tx.query_all(
            r#"SELECT "privateIp" FROM "Instance" WHERE "nodeId" = $1 AND "privateIp" IS NOT NULL AND "id" <> $2"#,
            db_params![node.id, ex],
        )
        .await?
    } else {
        tx.query_all(
            r#"SELECT "privateIp" FROM "Instance" WHERE "nodeId" = $1 AND "privateIp" IS NOT NULL"#,
            db_params![node.id],
        )
        .await?
    };
    let mut used = host_ips.clone();
    for r in rows {
        if let Some(ip) = r.opt_str("privateIp") {
            used.insert(ip);
        }
    }
    allocate_from_cidr(cidr, &used, 1)
        .map_err(|e| AppError::bad_request(e.to_string()))?
        .ok_or_else(|| AppError::conflict(t("node.privateIpExhausted")))
}

#[derive(Debug, Clone)]
pub struct AllocatedIpv6 {
    pub public_ipv6: Option<String>,
    pub ipv6_prefixes: Option<String>,
}

fn allocate_ipv6_from_occupied(
    node: &NodeRow,
    count: i32,
    mut occupied: Vec<String>,
) -> Result<AllocatedIpv6, AppError> {
    if count <= 0 {
        return Ok(AllocatedIpv6 {
            public_ipv6: None,
            ipv6_prefixes: None,
        });
    }
    let prefix_len = if node.ipv6_prefix_length > 0 {
        node.ipv6_prefix_length.clamp(1, 128) as u8
    } else {
        128
    };
    let mut out = Vec::new();
    let mut prefixes = Vec::new();
    for _ in 0..count {
        let prefix = allocate_ipv6_prefix(&node.ipv6_subnet, prefix_len, &occupied)
            .map_err(|e| AppError::bad_request(e.to_string()))?
            .ok_or_else(|| AppError::conflict(t("node.ipv6Exhausted")))?;
        occupied.push(prefix.clone());
        let range = parse_ipv6_cidr(&prefix).map_err(|e| AppError::bad_request(e.to_string()))?;
        let host_ip = u128_to_ipv6(range.network + if range.prefix < 128 { 1 } else { 0 });
        out.push(host_ip);
        if range.prefix < 128 {
            prefixes.push(prefix);
        }
    }
    Ok(AllocatedIpv6 {
        public_ipv6: Some(out.join(",")),
        ipv6_prefixes: if prefixes.is_empty() {
            None
        } else {
            Some(prefixes.join(","))
        },
    })
}

pub async fn allocate_ipv6_resources_tx(
    tx: &mut DbTx<'_>,
    node: &NodeRow,
    count: i32,
) -> Result<AllocatedIpv6, AppError> {
    if count <= 0 {
        return Ok(AllocatedIpv6 {
            public_ipv6: None,
            ipv6_prefixes: None,
        });
    }
    let rows = tx
        .query_all(
            r#"SELECT "publicIpv6", "ipv6Prefixes" FROM "Instance" WHERE "nodeId" = $1 AND ("publicIpv6" IS NOT NULL OR "ipv6Prefixes" IS NOT NULL)"#,
            db_params![node.id],
        )
        .await?;
    let mut occupied = Vec::new();
    for r in rows {
        occupied.extend(parse_ipv6_list(r.opt_str("publicIpv6").as_deref()));
        occupied.extend(parse_ipv6_list(r.opt_str("ipv6Prefixes").as_deref()));
    }
    allocate_ipv6_from_occupied(node, count, occupied)
}

pub async fn allocate_ipv6_resources_db(
    db: &Db,
    node: &NodeRow,
    count: i32,
) -> Result<AllocatedIpv6, AppError> {
    if count <= 0 {
        return Ok(AllocatedIpv6 {
            public_ipv6: None,
            ipv6_prefixes: None,
        });
    }
    let rows = db
        .query_all(
            r#"SELECT "publicIpv6", "ipv6Prefixes" FROM "Instance" WHERE "nodeId" = $1 AND ("publicIpv6" IS NOT NULL OR "ipv6Prefixes" IS NOT NULL)"#,
            db_params![node.id],
        )
        .await?;
    let mut occupied = Vec::new();
    for r in rows {
        occupied.extend(parse_ipv6_list(r.opt_str("publicIpv6").as_deref()));
        occupied.extend(parse_ipv6_list(r.opt_str("ipv6Prefixes").as_deref()));
    }
    allocate_ipv6_from_occupied(node, count, occupied)
}

pub fn is_port_in_range(node: &NodeRow, port: i32) -> bool {
    port >= node.port_range_start && port <= node.port_range_end
}

fn pick_public_port(node: &NodeRow, used: &HashSet<i32>, preferred: Option<i32>) -> Result<i32, AppError> {
    if let Some(p) = preferred {
        if !is_port_in_range(node, p) {
            return Err(AppError::bad_request(t_vars(
                "port.outOfRange",
                &[
                    ("start", &node.port_range_start.to_string()),
                    ("end", &node.port_range_end.to_string()),
                ],
            )));
        }
        if used.contains(&p) {
            return Err(AppError::conflict(t_vars("port.taken", &[("port", &p.to_string())])));
        }
        return Ok(p);
    }
    let span = (node.port_range_end - node.port_range_start + 1).max(0) as usize;
    let used_in_range = used
        .iter()
        .filter(|&&p| is_port_in_range(node, p))
        .count();
    if span == 0 || used_in_range >= span {
        return Err(AppError::conflict(t("port.exhausted")));
    }
    let mut rng = OsRng;
    for _ in 0..64 {
        let port = node.port_range_start + rng.gen_range(0..span) as i32;
        if !used.contains(&port) {
            return Ok(port);
        }
    }
    for port in node.port_range_start..=node.port_range_end {
        if !used.contains(&port) {
            return Ok(port);
        }
    }
    Err(AppError::conflict(t("port.exhausted")))
}

pub async fn allocate_public_port_db(
    db: &Db,
    node: &NodeRow,
    preferred: Option<i32>,
) -> Result<i32, AppError> {
    let rows = db
        .query_all(
            r#"SELECT "publicPort" FROM "PortMapping" WHERE "nodeId" = $1"#,
            db_params![node.id],
        )
        .await?;
    let used: HashSet<i32> = rows.into_iter().map(|r| r.i32("publicPort")).collect();
    pick_public_port(node, &used, preferred)
}

pub async fn allocate_public_port_tx(
    tx: &mut DbTx<'_>,
    node: &NodeRow,
    preferred: Option<i32>,
) -> Result<i32, AppError> {
    let rows = tx
        .query_all(
            r#"SELECT "publicPort" FROM "PortMapping" WHERE "nodeId" = $1"#,
            db_params![node.id],
        )
        .await?;
    let used: HashSet<i32> = rows.into_iter().map(|r| r.i32("publicPort")).collect();
    pick_public_port(node, &used, preferred)
}

#[derive(Debug, Clone)]
pub struct NodeLoad {
    pub node: NodeRow,
    pub active: i64,
    pub free_ips: i64,
}

/// 统计节点负载，用于下单时选择节点
pub async fn node_loads(db: &Db, nodes: Vec<NodeRow>) -> Result<Vec<NodeLoad>, AppError> {
    if nodes.is_empty() {
        return Ok(Vec::new());
    }
    let active_rows = db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt" FROM "Instance" WHERE "status" <> 'DELETED' GROUP BY "nodeId""#,
            db_params![],
        )
        .await?;
    let mut active_map = HashMap::new();
    for r in active_rows {
        active_map.insert(r.i32("nodeId"), r.i64("cnt"));
    }

    let ip_rows = db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt" FROM "IpAddress" WHERE "instanceId" IS NULL AND "disabled" = false GROUP BY "nodeId""#,
            db_params![],
        )
        .await?;
    let mut ip_map = HashMap::new();
    for r in ip_rows {
        ip_map.insert(r.i32("nodeId"), r.i64("cnt"));
    }

    Ok(nodes
        .into_iter()
        .map(|node| {
            let active = *active_map.get(&node.id).unwrap_or(&0);
            let free_ips = *ip_map.get(&node.id).unwrap_or(&0);
            NodeLoad { node, active, free_ips }
        })
        .collect())
}
