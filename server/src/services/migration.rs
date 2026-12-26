use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::db::DbTx;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{port_protocol_label, t, t_vars, t_vars_for, Locale};
use crate::ip::{allocate_from_cidr, ip_to_u32, ipv6_to_u128, is_ipv4, parse_cidr, parse_ipv6_cidr};
use crate::pve::types::{
    build_pve_description, detect_qemu_root_key, endpoint_address, replace_disk_io,
    value_to_string, PveApi, PveMigrationTarget, PveRef,
};
use crate::services::allocation::{
    allocate_ipv6_resources_tx, allocate_public_port_tx, allocate_vmid_tx, ensure_nat_network,
    host_private_ips, host_used_vmids, is_port_in_range, used_private_ips_tx, OwnGuestFilter,
};
use crate::services::egress::bump_egress_version;
use crate::services::gateway::sync_sites_safe;
use crate::services::models::{
    find_instance_by_id, find_node_by_id, InstanceRow, IpAddressRow, NodeRow, PortMappingRow,
};
use crate::services::portmap::bump_portmap_version;
use crate::services::spec::{
    build_ipv6_net, build_limits_config, build_primary_net, disk_limits, split_pve_config,
};
use crate::services::vpc::{detach_instance, VPC_DEVICE};
use crate::shared::{has_ipv6_mode, is_nat_type, is_public_ipv4_mode, is_vm_type, parse_ipv6_list};
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct MigratingInstance {
    pub inst: InstanceRow,
    pub node: NodeRow,
    pub ip_address: Option<IpAddressRow>,
    pub port_mappings: Vec<PortMappingRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Placement {
    pub node_id: i32,
    pub vmid: Option<i32>,
    pub private_ip: Option<String>,
    pub public_ipv6: Option<String>,
    pub ipv6_prefixes: Option<String>,
    pub ip_id: Option<i32>,
    pub ports: HashMap<i32, i32>,
}

/// 校验实例能否迁移到目标宿主机
pub async fn assert_migratable(
    state: &AppState,
    inst: &InstanceRow,
    source: &NodeRow,
    target: &NodeRow,
) -> Result<(), AppError> {
    if target.id == inst.node_id {
        return Err(AppError::bad_request(t("migrate.sameNode")));
    }
    if !matches!(inst.status.as_str(), "RUNNING" | "STOPPED" | "SUSPENDED") {
        return Err(AppError::bad_request(t("migrate.badStatus")));
    }
    if target.endpoint.is_empty() || target.status == "PENDING" {
        return Err(AppError::bad_request(t_vars(
            "migrate.targetNotReady",
            &[("node", &target.name)],
        )));
    }
    if target.status == "OFFLINE" {
        return Err(AppError::bad_request(t_vars(
            "migrate.targetOffline",
            &[("node", &target.name)],
        )));
    }
    if is_public_ipv4_mode(&target.network_mode) == is_nat_type(&inst.r#type) {
        return Err(AppError::bad_request(t_vars(
            "migrate.modeMismatch",
            &[("node", &target.name)],
        )));
    }
    if (target.network_mode == "IPV6_ONLY") != (source.network_mode == "IPV6_ONLY") {
        return Err(AppError::bad_request(t("migrate.ipv6OnlyMismatch")));
    }
    if (inst.public_ipv6.is_some() || inst.ipv6_prefixes.is_some())
        && !has_ipv6_mode(&target.network_mode)
    {
        return Err(AppError::bad_request(t_vars(
            "migrate.noIpv6Subnet",
            &[("node", &target.name)],
        )));
    }
    if has_ipv6_mode(&target.network_mode) && target.ipv6_subnet.is_empty() {
        return Err(AppError::bad_request(t_vars(
            "migrate.noIpv6Subnet",
            &[("node", &target.name)],
        )));
    }
    let vol_cnt = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Volume" WHERE "instanceId" = $1"#,
            db_params![inst.id],
        )
        .await?
        .i64("cnt");
    if vol_cnt > 0 {
        return Err(AppError::bad_request(t("migrate.hasVolumes")));
    }
    Ok(())
}

pub fn current_placement(m: &MigratingInstance) -> Placement {
    Placement {
        node_id: m.inst.node_id,
        vmid: m.inst.vmid,
        private_ip: m.inst.private_ip.clone(),
        public_ipv6: m.inst.public_ipv6.clone(),
        ipv6_prefixes: m.inst.ipv6_prefixes.clone(),
        ip_id: m.ip_address.as_ref().map(|ip| ip.id),
        ports: m
            .port_mappings
            .iter()
            .map(|p| (p.id, p.public_port))
            .collect(),
    }
}

pub async fn load_migrating_instance(
    state: &AppState,
    id: i32,
) -> Result<MigratingInstance, AppError> {
    let inst = find_instance_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&state.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let ip_address = state
        .db
        .query_opt(
            r#"SELECT * FROM "IpAddress" WHERE "instanceId" = $1"#,
            db_params![id],
        )
        .await?
        .as_ref()
        .map(IpAddressRow::from_row);
    let port_mappings = state
        .db
        .query_all(
            r#"SELECT * FROM "PortMapping" WHERE "instanceId" = $1 ORDER BY "id" ASC"#,
            db_params![id],
        )
        .await?
        .iter()
        .map(PortMappingRow::from_row)
        .collect();
    Ok(MigratingInstance {
        inst,
        node,
        ip_address,
        port_mappings,
    })
}

fn ipv6_span(prefix: u8) -> u128 {
    let shift = 128u32.saturating_sub(prefix as u32);
    if shift >= 128 {
        u128::MAX
    } else {
        1u128 << shift
    }
}

fn ipv6_range_end(network: u128, prefix: u8) -> u128 {
    network.saturating_add(ipv6_span(prefix))
}

/// 把实例的网络资源（VMID、内网 IP、公网 IPv6、独立 IPv4、端口映射）分配到指定宿主机
pub async fn place(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    prefer: &Placement,
    check_capacity: bool,
) -> Result<Placement, AppError> {
    let node = if is_nat_type(&inst.r#type) {
        ensure_nat_network(state, node).await?
    } else {
        node.clone()
    };
    let alloc_lock = format!("node-alloc:{}", node.id);
    let port_lock = format!("node-ports:{}", node.id);
    let placement = state
        .kv
        .with_app_lock(&alloc_lock, 60_000, || async {
            let own_filter = OwnGuestFilter {
                name: &inst.name,
                vmid: inst.vmid,
                mac_address: inst.mac_address.as_deref(),
            };
            let host_ips = if is_nat_type(&inst.r#type) {
                host_private_ips(state, &node, Some(own_filter)).await?
            } else {
                HashSet::new()
            };
            let host_vmids = host_used_vmids(state, &node, Some(&inst.name), inst.vmid).await?;
            state
                .kv
                .with_app_lock(&port_lock, 30_000, || async {
                    let mut tx = state.db.begin().await?;
                    let res = do_place(
                        &mut tx,
                        inst,
                        &node,
                        prefer,
                        check_capacity,
                        &host_ips,
                        &host_vmids,
                    )
                    .await?;
                    tx.commit().await?;
                    Ok(res)
                })
                .await
        })
        .await?;
    if inst.egress_id.is_some() && node.id != inst.node_id {
        bump_egress_version(&state.kv, inst.node_id).await;
    }
    Ok(placement)
}

async fn do_place(
    tx: &mut DbTx<'_>,
    inst: &InstanceRow,
    node: &NodeRow,
    prefer: &Placement,
    check_capacity: bool,
    host_ips: &HashSet<String>,
    host_vmids: &HashSet<i32>,
) -> Result<Placement, AppError> {
    if check_capacity {
        let active = tx
            .query_one(
                r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "nodeId" = $1 AND "status" <> 'DELETED'"#,
                db_params![node.id],
            )
            .await?
            .i64("cnt");
        if active >= node.max_instances as i64 {
            return Err(AppError::conflict(t_vars(
                "migrate.targetFull",
                &[("node", &node.name)],
            )));
        }
    }

    let vmid = allocate_vmid_tx(tx, node.id, host_vmids, prefer.vmid, Some(inst.id)).await?;

    let mut private_ip: Option<String> = None;
    if is_nat_type(&inst.r#type) {
        let used = used_private_ips_tx(tx, node.id, host_ips, Some(inst.id)).await?;
        let nat_cidr = node
            .nat_cidr
            .as_deref()
            .ok_or_else(|| AppError::conflict(t("node.privateIpExhausted")))?;
        let cidr = parse_cidr(nat_cidr).map_err(|e| AppError::bad_request(e.to_string()))?;
        let preferred = prefer
            .private_ip
            .as_deref()
            .filter(|ip| is_ipv4(ip))
            .and_then(|ip| ip_to_u32(ip).ok().map(|n| (ip, n)));
        let chosen = match preferred {
            Some((ip, n))
                if n > cidr.network
                    && n < cidr.broadcast
                    && ip != cidr.address
                    && !used.contains(ip) =>
            {
                Some(ip.to_string())
            }
            _ => allocate_from_cidr(nat_cidr, &used, 1).ok().flatten(),
        };
        private_ip = Some(chosen.ok_or_else(|| AppError::conflict(t("node.privateIpExhausted")))?);
    }

    let mut public_ipv6: Option<String> = None;
    let mut ipv6_prefixes: Option<String> = None;
    if has_ipv6_mode(&node.network_mode) && !node.ipv6_subnet.is_empty() {
        let want = parse_ipv6_list(prefer.public_ipv6.as_deref().or(inst.public_ipv6.as_deref()));
        let used_rows = tx
            .query_all(
                r#"SELECT "publicIpv6", "ipv6Prefixes" FROM "Instance"
                   WHERE "nodeId" = $1 AND "id" <> $2
                     AND ("publicIpv6" IS NOT NULL OR "ipv6Prefixes" IS NOT NULL)"#,
                db_params![node.id, inst.id],
            )
            .await?;
        let mut occupied = Vec::new();
        for r in used_rows {
            for a in parse_ipv6_list(r.opt_str("publicIpv6").as_deref()) {
                if let Ok(c) = parse_ipv6_cidr(&format!("{a}/128")) {
                    occupied.push(c);
                }
            }
            for p in parse_ipv6_list(r.opt_str("ipv6Prefixes").as_deref()) {
                if let Ok(c) = parse_ipv6_cidr(&p) {
                    occupied.push(c);
                }
            }
        }
        let requested =
            parse_ipv6_list(prefer.ipv6_prefixes.as_deref().or(inst.ipv6_prefixes.as_deref()));
        let pool = parse_ipv6_cidr(&node.ipv6_subnet)
            .map_err(|e| AppError::bad_request(e.to_string()))?;
        let range_strs: Vec<String> = if !requested.is_empty() {
            requested.clone()
        } else {
            want.iter().map(|a| format!("{a}/128")).collect()
        };
        let ranges: Result<Vec<_>, _> = range_strs.iter().map(|s| parse_ipv6_cidr(s)).collect();
        let fits = match ranges {
            Ok(ref rs) if !want.is_empty() => {
                let pool_end = ipv6_range_end(pool.network, pool.prefix);
                let all_fit = rs.iter().all(|r| {
                    let r_end = ipv6_range_end(r.network, r.prefix);
                    r.prefix >= pool.prefix
                        && r.network >= pool.network
                        && r_end <= pool_end
                        && !occupied.iter().any(|o| {
                            let o_end = ipv6_range_end(o.network, o.prefix);
                            r.network < o_end && o.network < r_end
                        })
                });
                let all_covered = requested.is_empty()
                    || want.iter().all(|a| {
                        ipv6_to_u128(a).ok().is_some_and(|addr| {
                            rs.iter().any(|r| {
                                addr >= r.network && addr < ipv6_range_end(r.network, r.prefix)
                            })
                        })
                    });
                all_fit && all_covered
            }
            _ => false,
        };
        if fits {
            public_ipv6 = Some(want.join(","));
            ipv6_prefixes = if requested.is_empty() {
                None
            } else {
                Some(requested.join(","))
            };
        } else {
            let alloc = allocate_ipv6_resources_tx(tx, node, (want.len() as i32).max(1)).await?;
            public_ipv6 = alloc.public_ipv6;
            ipv6_prefixes = alloc.ipv6_prefixes;
        }
    }

    let mut ip_id: Option<i32> = None;
    if !is_nat_type(&inst.r#type) {
        tx.execute(
            r#"UPDATE "IpAddress" SET "instanceId" = NULL WHERE "instanceId" = $1"#,
            db_params![inst.id],
        )
        .await?;
        let preferred_ip = if let Some(pid) = prefer.ip_id {
            tx.query_opt(
                r#"SELECT * FROM "IpAddress" WHERE "id" = $1 AND "nodeId" = $2 AND "instanceId" IS NULL"#,
                db_params![pid, node.id],
            )
            .await?
        } else {
            None
        };
        let ip_row = match preferred_ip {
            Some(r) => r,
            None => tx
                .query_opt(
                    r#"SELECT * FROM "IpAddress" WHERE "nodeId" = $1 AND "instanceId" IS NULL AND "disabled" = false ORDER BY "id" ASC LIMIT 1"#,
                    db_params![node.id],
                )
                .await?
                .ok_or_else(|| {
                    AppError::conflict(t_vars("migrate.noFreeIp", &[("node", &node.name)]))
                })?,
        };
        let chosen_id = ip_row.i32("id");
        tx.execute(
            r#"UPDATE "IpAddress" SET "instanceId" = $1 WHERE "id" = $2"#,
            db_params![inst.id, chosen_id],
        )
        .await?;
        ip_id = Some(chosen_id);
    }

    let mut ports = HashMap::new();
    let mut ssh_port: Option<i32> = None;
    let mappings: Vec<PortMappingRow> = tx
        .query_all(
            r#"SELECT * FROM "PortMapping" WHERE "instanceId" = $1 ORDER BY "id" ASC"#,
            db_params![inst.id],
        )
        .await?
        .iter()
        .map(PortMappingRow::from_row)
        .collect();
    for m in mappings {
        let want = prefer.ports.get(&m.id).copied().unwrap_or(m.public_port);
        let free = is_port_in_range(node, want)
            && tx
                .query_one(
                    r#"SELECT COUNT(*) AS "cnt" FROM "PortMapping" WHERE "nodeId" = $1 AND "publicPort" = $2"#,
                    db_params![node.id, want],
                )
                .await?
                .i64("cnt")
                == 0;
        let public_port = if free {
            want
        } else {
            allocate_public_port_tx(tx, node, None).await?
        };
        tx.execute(
            r#"UPDATE "PortMapping" SET "nodeId" = $1, "publicPort" = $2 WHERE "id" = $3"#,
            db_params![node.id, public_port, m.id],
        )
        .await?;
        ports.insert(m.id, public_port);
        if m.system && m.private_port == 22 {
            ssh_port = Some(public_port);
        }
    }

    let now = Utc::now();
    let next_egress = if node.id != inst.node_id {
        None
    } else {
        inst.egress_id
    };
    tx.execute(
        r#"UPDATE "Instance"
           SET "nodeId" = $1, "vmid" = $2, "privateIp" = $3, "publicIpv6" = $4,
               "protectionRuntime" = CASE WHEN "nodeId" <> $1 THEN NULL ELSE "protectionRuntime" END,
               "ipv6Prefixes" = $5, "sshPort" = $6, "trafficCounters" = NULL,
               "lastRxCounter" = 0, "lastTxCounter" = 0, "egressId" = $7, "updatedAt" = $8
           WHERE "id" = $9"#,
        db_params![
            node.id,
            vmid,
            private_ip.clone(),
            public_ipv6.clone(),
            ipv6_prefixes.clone(),
            ssh_port,
            next_egress,
            now,
            inst.id
        ],
    )
    .await?;

    Ok(Placement {
        node_id: node.id,
        vmid: Some(vmid),
        private_ip,
        public_ipv6,
        ipv6_prefixes,
        ip_id,
        ports,
    })
}

async fn sync_instance_pve_config(pve: &dyn PveApi, m: &MigratingInstance) -> Result<(), AppError> {
    let rf = m.inst.pve_ref();
    let remote = pve.get_instance(&rf).await?;
    let (mut set, mut del) = split_pve_config(build_limits_config(&m.inst));
    let primary = build_primary_net(&m.inst, &m.node, m.ip_address.as_ref())?;
    let v6 = build_ipv6_net(&m.inst, &m.node);

    set.insert("net0".to_string(), json!(primary.net0));
    if let Some(ci0) = primary.ipconfig0 {
        set.insert("ipconfig0".to_string(), json!(ci0));
    }
    if let Some(ns) = primary.nameserver {
        set.insert("nameserver".to_string(), json!(ns));
    }
    if let Some(ref v6) = v6 {
        set.insert("net1".to_string(), json!(v6.net1));
        if let Some(ref ci1) = v6.ipconfig1 {
            set.insert("ipconfig1".to_string(), json!(ci1));
        }
    }
    set.insert(
        "description".to_string(),
        json!(build_pve_description(
            m.inst.id,
            &m.inst.name,
            &m.inst.hostname
        )),
    );
    set.insert("tags".to_string(), json!(format!("paledove;pd-{}", m.inst.id)));

    if is_vm_type(&m.inst.r#type) {
        let root_key = detect_qemu_root_key(&remote.config);
        if let Some(cur) = remote.config.get(&root_key) {
            let s = value_to_string(cur);
            if !s.is_empty() {
                set.insert(
                    root_key,
                    json!(replace_disk_io(&s, Some(&disk_limits(&m.inst)))),
                );
            }
        }
    }
    if v6.is_none() {
        if remote.config.contains_key("net1") {
            del.push("net1".to_string());
        }
        if remote.config.contains_key("ipconfig1") {
            del.push("ipconfig1".to_string());
        }
    }
    if remote.config.contains_key(VPC_DEVICE) {
        del.push(VPC_DEVICE.to_string());
    }
    pve.update_config(&rf, set, &del).await?;
    Ok(())
}

async fn root_pool(pve: &dyn PveApi, inst: &InstanceRow, node: &NodeRow) -> Result<String, AppError> {
    let names: Vec<String> = pve
        .list_storage_pools()
        .await?
        .into_iter()
        .map(|p| p.name)
        .collect();
    if let Some(ref sp) = inst.storage_pool {
        if names.contains(sp) {
            return Ok(sp.clone());
        }
    }
    if !names.contains(&node.storage_pool) {
        return Err(AppError::internal(t_vars(
            "migrate.noPool",
            &[("node", &node.name), ("pool", &node.storage_pool)],
        )));
    }
    Ok(node.storage_pool.clone())
}

async fn stop_for_migration(pve: &dyn PveApi, rf: &PveRef) -> Result<(), AppError> {
    if pve.set_state(rf, "stop", false, 60).await.is_err() {
        pve.set_state(rf, "stop", true, 30).await?;
    }
    Ok(())
}

async fn notify_owner(state: &AppState, m: &MigratingInstance) -> Result<(), AppError> {
    let user_row = state
        .db
        .query_one(
            r#"SELECT "locale" FROM "User" WHERE "id" = $1"#,
            db_params![m.inst.user_id],
        )
        .await?;
    let locale = user_row
        .opt_str("locale")
        .as_deref()
        .and_then(Locale::normalize)
        .unwrap_or(Locale::ZhCn);
    let site_rows = state
        .db
        .query_all(
            r#"SELECT "domain" FROM "SiteBinding" WHERE "instanceId" = $1"#,
            db_params![m.inst.id],
        )
        .await?;
    let domains: Vec<String> = site_rows.into_iter().map(|r| r.str("domain")).collect();

    let mut lines = vec![t_vars_for(
        locale,
        "migrate.msgIntro",
        &[("hostname", &m.inst.hostname), ("region", &m.node.region)],
    )];
    if let Some(ref ip) = m.ip_address {
        lines.push(t_vars_for(
            locale,
            "migrate.msgIpv4",
            &[("ip", &ip.address)],
        ));
    }
    if let Some(ssh) = m.inst.ssh_port {
        let addr = format!("{}:{ssh}", m.node.public_ip);
        lines.push(t_vars_for(locale, "migrate.msgSsh", &[("address", &addr)]));
    }
    if m.inst.public_ipv6.is_some() {
        let ips = parse_ipv6_list(m.inst.public_ipv6.as_deref()).join(", ");
        lines.push(t_vars_for(locale, "migrate.msgIpv6", &[("ip", &ips)]));
    }
    let user_ports: Vec<&PortMappingRow> = m.port_mappings.iter().filter(|p| !p.system).collect();
    if !user_ports.is_empty() {
        let list = user_ports
            .iter()
            .map(|p| {
                format!(
                    "{} {} → {}",
                    port_protocol_label(&p.protocol),
                    p.public_port,
                    p.private_port
                )
            })
            .collect::<Vec<_>>()
            .join("，");
        lines.push(t_vars_for(locale, "migrate.msgPorts", &[("list", &list)]));
    }
    if !domains.is_empty() {
        let joined = domains.join("、");
        lines.push(t_vars_for(
            locale,
            "migrate.msgSites",
            &[("domains", &joined), ("ip", &m.node.public_ip)],
        ));
    }
    let title = t_vars_for(locale, "migrate.msgTitle", &[("hostname", &m.inst.hostname)]);
    let content = lines.join("\n");
    state
        .db
        .execute(
            r#"INSERT INTO "Message" ("userId", "title", "content", "createdAt") VALUES ($1, $2, $3, $4)"#,
            db_params![m.inst.user_id, title, content, Utc::now()],
        )
        .await?;
    Ok(())
}

/// 迁移任务：关机 → 分配目标资源 → PVE 跨节点迁移 → 更新目标配置 → 清理源实例 → 恢复电源状态 → 通知用户
pub async fn migrate_instance(
    state: &AppState,
    instance_id: i32,
    target_node_id: i32,
    source_pve: &dyn PveApi,
) -> Result<(), AppError> {
    let mut m = load_migrating_instance(state, instance_id).await?;
    let source = m.node.clone();
    let mut target = find_node_by_id(&state.db, target_node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    assert_migratable(state, &m.inst, &source, &target).await?;

    if m.inst.vpc_id.is_some() {
        detach_instance(state, &m.inst, &source).await?;
        m = load_migrating_instance(state, instance_id).await?;
    }
    if is_nat_type(&m.inst.r#type) {
        target = ensure_nat_network(state, &target).await?;
    }
    let target_pve = state.pve.get(&target.to_conn()).await;
    let pool = root_pool(target_pve.as_ref(), &m.inst, &target).await?;

    let source_ref = m.inst.pve_ref();
    let before = current_placement(&m);
    let was_running = source_pve.get_instance_state(&source_ref).await?.status == "Running";
    let final_status = if m.inst.status == "SUSPENDED" {
        "SUSPENDED"
    } else if was_running {
        "RUNNING"
    } else {
        "STOPPED"
    };
    state
        .db
        .execute(
            r#"UPDATE "Instance" SET "status" = 'MIGRATING', "lastError" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
            db_params![Utc::now(), m.inst.id],
        )
        .await?;

    let mut placed = false;
    let mut migrate_started = false;
    let mut target_ref: Option<PveRef> = None;
    let mig_res: Result<(), AppError> = async {
        if was_running {
            stop_for_migration(source_pve, &source_ref).await?;
        }
        let pref = Placement {
            ports: before.ports.clone(),
            ..Default::default()
        };
        place(state, &m.inst, &target, &pref, true).await?;
        placed = true;
        let mut moved = load_migrating_instance(state, m.inst.id).await?;
        target_ref = Some(moved.inst.pve_ref());
        let token_secret = target
            .pve_token_secret_enc
            .as_deref()
            .and_then(|enc| state.crypto.decrypt(enc).ok())
            .unwrap_or_default();
        let source_bridge = if is_nat_type(&m.inst.r#type) {
            source.nat_network.clone()
        } else {
            source
                .public_nic_parent
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| source.nat_network.clone())
        };
        let target_bridge = if is_nat_type(&m.inst.r#type) {
            target.nat_network.clone()
        } else {
            target
                .public_nic_parent
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| target.nat_network.clone())
        };
        let mig_target = PveMigrationTarget {
            pve_node: if target.pve_node.is_empty() {
                "pve".to_string()
            } else {
                target.pve_node.clone()
            },
            host: endpoint_address(&target.endpoint),
            port: if target.api_port > 0 {
                target.api_port as u16
            } else {
                8006
            },
            token_id: target.pve_token_id.clone(),
            token_secret,
            fingerprint: target.server_fingerprint.clone(),
            target_vmid: moved.inst.vmid.unwrap_or(0),
            source_storage: m
                .inst
                .storage_pool
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| source.storage_pool.clone()),
            target_storage: pool.clone(),
            source_bridge,
            target_bridge,
        };
        migrate_started = true;
        source_pve.migrate_instance(&source_ref, mig_target).await?;
        // Same-cluster PVE migration preserves source VMID rather than remapping to target_vmid.
        if !target_pve.instance_exists(&moved.inst.pve_ref()).await.unwrap_or(false)
            && source_ref.vmid != moved.inst.vmid
            && target_pve.instance_exists(&source_ref).await.unwrap_or(false)
        {
            if let Some(svmid) = source_ref.vmid {
                state
                    .db
                    .execute(
                        r#"UPDATE "Instance" SET "vmid" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                        db_params![svmid, Utc::now(), m.inst.id],
                    )
                    .await?;
                moved = load_migrating_instance(state, m.inst.id).await?;
                target_ref = Some(moved.inst.pve_ref());
            }
        }
        sync_instance_pve_config(target_pve.as_ref(), &moved).await?;
        Ok(())
    }
    .await;

    if let Err(err) = mig_res {
        let reason = err.message;
        let rb_res: Result<(), AppError> = async {
            if migrate_started {
                if let Some(ref tref) = target_ref {
                    if target_pve.instance_exists(tref).await.unwrap_or(false) {
                        let _ = target_pve.set_state(tref, "stop", true, 30).await;
                        let _ = target_pve.delete_instance(tref, true, &[]).await;
                    }
                }
            }
            if placed {
                let after = place(state, &m.inst, &source, &before, false).await?;
                if before != after {
                    let restored = load_migrating_instance(state, m.inst.id).await?;
                    sync_instance_pve_config(source_pve, &restored).await?;
                }
            }
            if is_nat_type(&m.inst.r#type) {
                bump_portmap_version(&state.kv, source.id).await;
                bump_portmap_version(&state.kv, target.id).await;
            }
            crate::services::protection::bump_node_version(&state.db, source.id).await;
            crate::services::protection::bump_node_version(&state.db, target.id).await;
            if was_running {
                source_pve.set_state(&source_ref, "start", false, 30).await?;
            }
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![final_status, Utc::now(), m.inst.id],
                )
                .await?;
            Ok(())
        }
        .await;
        if let Err(rb_err) = rb_res {
            let msg = t_vars("migrate.rollbackFailed", &[("message", &rb_err.message)]);
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![msg, Utc::now(), m.inst.id],
                )
                .await;
            let combined = format!("{reason}；{}", rb_err.message);
            return Err(AppError::internal(t_vars(
                "migrate.rollbackFailed",
                &[("message", &combined)],
            )));
        }
        return Err(AppError::internal(t_vars(
            "migrate.failed",
            &[("message", &reason)],
        )));
    }

    let mut warning: Option<String> = None;
    match source_pve.instance_exists(&source_ref).await {
        Ok(true) => {
            if let Err(e) = source_pve.delete_instance(&source_ref, true, &[]).await {
                if !e.is_not_found() {
                    warning = Some(t_vars(
                        "migrate.sourceLeft",
                        &[("node", &source.name), ("message", &e.message)],
                    ));
                }
            }
        }
        Ok(false) => {}
        Err(e) => {
            if !e.is_not_found() {
                warning = Some(t_vars(
                    "migrate.sourceLeft",
                    &[("node", &source.name), ("message", &e.message)],
                ));
            }
        }
    }
    if was_running {
        if let Some(ref tref) = target_ref {
            target_pve.set_state(tref, "start", false, 30).await?;
        }
    }
    let next_pool = if pool == target.storage_pool {
        None
    } else {
        Some(pool)
    };
    state
        .db
        .execute(
            r#"UPDATE "Instance" SET "status" = $1, "storagePool" = $2, "lastError" = $3, "updatedAt" = $4 WHERE "id" = $5"#,
            db_params![final_status, next_pool, warning, Utc::now(), m.inst.id],
        )
        .await?;
    sync_sites_safe(state, source.id).await;
    sync_sites_safe(state, target.id).await;
    if is_nat_type(&m.inst.r#type) {
        bump_portmap_version(&state.kv, source.id).await;
        bump_portmap_version(&state.kv, target.id).await;
    }
    crate::services::protection::cancel_instance_commands(&state.db, m.inst.id).await;
    crate::services::protection::bump_node_version(&state.db, source.id).await;
    crate::services::protection::bump_node_version(&state.db, target.id).await;
    if let Ok(fresh) = load_migrating_instance(state, m.inst.id).await {
        let _ = notify_owner(state, &fresh).await;
    }
    Ok(())
}
