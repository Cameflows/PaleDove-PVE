use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::pve::types::{
    build_pve_description, detect_qemu_root_key, parse_pve_disk_size_bytes, parse_pve_metadata,
    replace_disk_io, value_to_string, PveApi, PveConfig, PveGuestType, PveInstanceFull,
    PveInstanceState,
};
use crate::services::allocation::ensure_nat_network;
use crate::services::gateway::sync_sites_safe;
use crate::services::models::{InstanceRow, IpAddressRow, NodeRow};
use crate::services::portmap::bump_portmap_version;
use crate::services::spec::{
    build_ipv6_net, build_limits_config, build_primary_net, container_security, disk_limits,
    is_volume_slot, split_pve_config,
};
use crate::shared::{is_nat_type, is_public_ipv4_mode, is_vm_type, parse_ipv6_list};
use crate::state::AppState;

/// 已开通、应当在宿主机上存在的实例状态
pub const OPS_STATUSES: &[&str] = &["RUNNING", "STOPPED", "SUSPENDED", "ERROR", "REINSTALLING"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceDriftDTO {
    pub kind: String,
    pub key: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

/// 读取实例备注中的面板标记 paledove-id
pub fn panel_id_of(description: Option<&str>) -> Option<i32> {
    parse_pve_metadata(description).0
}

/// 面板管理的 PVE 实例配置基线；Value::Null 表示不应设置
pub fn baseline_config(inst: &InstanceRow) -> HashMap<String, Value> {
    let mut out = build_limits_config(inst);
    if !is_vm_type(&inst.r#type) {
        for (k, v) in container_security(inst.privileged, inst.nesting) {
            out.insert(k, v);
        }
    }
    out
}

fn guest_addresses(state: Option<&PveInstanceState>, family: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(net) = state.and_then(|s| s.network.as_ref()) else {
        return out;
    };
    for (name, nic) in net {
        if name == "lo" {
            continue;
        }
        for a in &nic.addresses {
            if a.family == family && a.scope == "global" {
                out.push(a.address.clone());
            }
        }
    }
    out
}

fn norm_val(v: Option<&Value>) -> Option<String> {
    let v = v?;
    if v.is_null() {
        return None;
    }
    let s = value_to_string(v);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn norm_str(s: Option<&str>) -> Option<String> {
    s.filter(|x| !x.is_empty()).map(ToString::to_string)
}

/// 与面板基线的差异
pub fn instance_drift(
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    remote: &PveInstanceFull,
) -> Vec<InstanceDriftDTO> {
    let mut out = Vec::new();
    let mut push = |kind: &str, key: &str, expected: Option<String>, actual: Option<String>| {
        if expected != actual {
            out.push(InstanceDriftDTO {
                kind: kind.to_string(),
                key: key.to_string(),
                expected,
                actual,
            });
        }
    };

    let agent_managed = node.agent_manages_protection();
    let rules = crate::services::protection::parse_rules(inst.resource_protection.as_ref());
    let cpu_prot_active = agent_managed
        && (rules.cpu.is_some_and(|r| r.enabled) || inst.protection_state.cpu.is_some());
    let net_prot_active = agent_managed
        && (rules.network.is_some_and(|r| r.enabled) || inst.protection_state.network.is_some());

    for (k, v) in baseline_config(inst) {
        let mut actual = remote.config.get(&k).cloned();
        if matches!(k.as_str(), "cpulimit" | "cpuunits") {
            let numeric = |n: &Value| n.as_f64().or_else(|| n.as_str()?.parse::<f64>().ok());
            if let (Some(expected), Some(current)) = (numeric(&v), actual.as_ref().and_then(numeric)) {
                if (expected - current).abs() < 1e-6 {
                    continue;
                }
                // Agent-enforced temporary CPU cap is stricter than base quota: never treat as drift.
                if k == "cpulimit"
                    && cpu_prot_active
                    && current > 0.0
                    && (expected == 0.0 || current + 1e-6 < expected)
                {
                    continue;
                }
            }
        }
        if k == "cpulimit" && actual.is_none() && v.as_i64() == Some(0) {
            actual = Some(json!(0));
        }
        if k == "cpuunits" && actual.is_none() && v.as_i64() == Some(100) {
            actual = Some(json!(100));
        }
        if k == "onboot" && actual.is_none() && v.as_i64() == Some(0) {
            actual = Some(json!(0));
        }
        if k == "swap" && actual.is_none() && v.as_i64() == Some(0) {
            actual = Some(json!(0));
        }
        push("baseline", &k, norm_val(Some(&v)), norm_val(actual.as_ref()));
    }

    let root_key = if remote.guest_type == PveGuestType::Lxc {
        "rootfs".to_string()
    } else {
        detect_qemu_root_key(&remote.config)
    };
    let root_spec = remote
        .config
        .get(&root_key)
        .map(value_to_string)
        .unwrap_or_default();
    let disk_bytes = parse_pve_disk_size_bytes(&root_spec);
    if disk_bytes > 0 {
        let actual_gb = ((disk_bytes as f64) / (1024_f64.powi(3))).round() as i32;
        if actual_gb != inst.disk {
            push(
                "baseline",
                "disk",
                Some(format!("{}GiB", inst.disk)),
                Some(format!("{actual_gb}GiB")),
            );
        }
    }

    if inst.status == "SUSPENDED" && remote.status == "Running" {
        push(
            "baseline",
            "power",
            Some("Stopped".to_string()),
            Some(remote.status.clone()),
        );
    }

    match build_primary_net(inst, node, ip_addr) {
        Ok(want0) => {
            let actual_net0 = norm_val(remote.config.get("net0"));
            let net0_agent_capped = net_prot_active
                && actual_net0.as_deref().is_some_and(|act| {
                    crate::services::spec::strip_nic_rate(act)
                        == crate::services::spec::strip_nic_rate(&want0.net0)
                        && match (
                            crate::services::spec::extract_nic_rate(act),
                            crate::services::spec::base_nic_rate_mbs(inst),
                        ) {
                            (Some(cur), Some(base)) => cur > 0.0 && cur + 1e-6 < base,
                            (Some(cur), None) => cur > 0.0,
                            _ => false,
                        }
                });
            if !net0_agent_capped {
                push("network", "net0", Some(want0.net0), actual_net0);
            }
            if let Some(ci0) = want0.ipconfig0 {
                push(
                    "network",
                    "ipconfig0",
                    Some(ci0),
                    norm_val(remote.config.get("ipconfig0")),
                );
            }
            let want1 = build_ipv6_net(inst, node);
            let actual_net1 = norm_val(remote.config.get("net1"));
            let net1_agent_capped = net_prot_active
                && want1.as_ref().zip(actual_net1.as_deref()).is_some_and(|(w, act)| {
                    crate::services::spec::strip_nic_rate(act)
                        == crate::services::spec::strip_nic_rate(&w.net1)
                        && match (
                            crate::services::spec::extract_nic_rate(act),
                            crate::services::spec::base_nic_rate_mbs(inst),
                        ) {
                            (Some(cur), Some(base)) => cur > 0.0 && cur + 1e-6 < base,
                            (Some(cur), None) => cur > 0.0,
                            _ => false,
                        }
                });
            if !net1_agent_capped {
                push(
                    "network",
                    "net1",
                    want1.as_ref().map(|w| w.net1.clone()),
                    actual_net1,
                );
            }
            let want_ci1 = want1.and_then(|w| w.ipconfig1);
            if want_ci1.is_some() || remote.config.contains_key("ipconfig1") {
                push(
                    "network",
                    "ipconfig1",
                    want_ci1,
                    norm_val(remote.config.get("ipconfig1")),
                );
            }
        }
        Err(err) => {
            push(
                "network",
                "net0",
                Some(err.message),
                norm_val(remote.config.get("net0")),
            );
        }
    }

    if remote.status == "Running" && remote.state.as_ref().and_then(|s| s.network.as_ref()).is_some()
    {
        let v4 = guest_addresses(remote.state.as_ref(), "inet");
        let want_v4 = if is_nat_type(&inst.r#type) {
            inst.private_ip.as_deref()
        } else {
            ip_addr.map(|a| a.address.as_str())
        };
        if !v4.is_empty() {
            if let Some(w) = want_v4 {
                if !v4.iter().any(|a| a == w) {
                    push(
                        "network",
                        "guest.ipv4",
                        norm_str(Some(w)),
                        Some(v4.join(", ")),
                    );
                }
            }
        }
        let v6 = guest_addresses(remote.state.as_ref(), "inet6");
        let want_v6 = parse_ipv6_list(inst.public_ipv6.as_deref());
        if !v6.is_empty() && want_v6.iter().any(|w| !v6.contains(w)) {
            push(
                "network",
                "guest.ipv6",
                Some(want_v6.join(", ")),
                Some(v6.join(", ")),
            );
        }
    }

    out
}

async fn check_nat_network(node: &NodeRow, pve: &dyn PveApi) -> Value {
    let name = &node.nat_network;
    match pve.get_network(name).await {
        Ok(net) => {
            let cidr = net
                .cidr
                .as_deref()
                .filter(|c| !c.is_empty() && *c != "none")
                .map(ToString::to_string);
            let message = if cidr.is_none() {
                Some(t("ops.netNoIpv4"))
            } else if node.nat_cidr.as_deref().is_some_and(|exp| Some(exp) != cidr.as_deref()) {
                Some(t("ops.netCidrChanged"))
            } else if !net.active {
                Some(t_vars("ops.netStatus", &[("status", "down")]))
            } else {
                None
            };
            json!({
                "name": name,
                "ok": message.is_none(),
                "cidr": cidr,
                "expected": node.nat_cidr,
                "message": message,
            })
        }
        Err(err) => json!({
            "name": name,
            "ok": false,
            "cidr": null,
            "expected": node.nat_cidr,
            "message": err.message,
        }),
    }
}

/// 宿主机上的全部非模板实例（直接读取 PVE），按数据库记录分类并比对基线
pub async fn list_host_instances(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let pve = state.pve.get(&node.to_conn()).await;
    let remote: Vec<PveInstanceFull> = pve
        .list_instances()
        .await?
        .into_iter()
        .filter(|r| !r.template)
        .collect();
    let bridge_needle = format!("bridge={}", node.nat_network);
    let uses_nat = !is_public_ipv4_mode(&node.network_mode)
        || remote.iter().any(|r| {
            r.config
                .get("net0")
                .map(value_to_string)
                .unwrap_or_default()
                .contains(&bridge_needle)
        });
    let network = if uses_nat {
        Some(check_nat_network(node, pve.as_ref()).await)
    } else {
        None
    };

    let id_set: HashSet<i32> = remote
        .iter()
        .filter_map(|r| panel_id_of(Some(&r.description)))
        .collect();
    let name_set: HashSet<String> = remote.iter().map(|r| r.name.clone()).collect();
    let vmid_set: HashSet<i32> = remote.iter().map(|r| r.vmid).collect();

    let all_rows = state
        .db
        .query_all(
            r#"SELECT i.*, u."email" AS "userEmail"
               FROM "Instance" i
               INNER JOIN "User" u ON u."id" = i."userId""#,
            db_params![],
        )
        .await?;

    struct Rec {
        inst: InstanceRow,
        user_email: String,
    }
    let mut matched = Vec::new();
    let mut matched_ids = HashSet::new();
    for r in all_rows {
        let inst = InstanceRow::from_row(&r);
        let hit = id_set.contains(&inst.id)
            || name_set.contains(&inst.name)
            || (inst.node_id == node.id && inst.vmid.is_some_and(|v| vmid_set.contains(&v)));
        if hit {
            matched_ids.insert(inst.id);
            matched.push(Rec {
                inst,
                user_email: r.str("userEmail"),
            });
        }
    }

    let ip_rows = state
        .db
        .query_all(
            r#"SELECT * FROM "IpAddress" WHERE "instanceId" IS NOT NULL"#,
            db_params![],
        )
        .await?;
    let mut ip_by_inst: HashMap<i32, IpAddressRow> = HashMap::new();
    for r in ip_rows {
        let ip = IpAddressRow::from_row(&r);
        if let Some(iid) = ip.instance_id {
            if matched_ids.contains(&iid) {
                ip_by_inst.insert(iid, ip);
            }
        }
    }

    let mut by_id: HashMap<i32, usize> = HashMap::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut by_vmid: HashMap<i32, usize> = HashMap::new();
    for (idx, rec) in matched.iter().enumerate() {
        by_id.insert(rec.inst.id, idx);
        by_name.insert(rec.inst.name.clone(), idx);
        if rec.inst.node_id == node.id {
            if let Some(v) = rec.inst.vmid {
                by_vmid.insert(v, idx);
            }
        }
    }

    let mut items: Vec<(u8, i32, Value)> = remote
        .iter()
        .map(|r| {
            let pid = panel_id_of(Some(&r.description));
            let rec_idx = pid
                .and_then(|id| by_id.get(&id).copied())
                .or_else(|| by_name.get(&r.name).copied())
                .or_else(|| by_vmid.get(&r.vmid).copied());
            let rec = rec_idx.map(|i| &matched[i]);
            let managed = rec.is_some_and(|m| {
                m.inst.node_id == node.id
                    && m.inst.status != "DELETED"
                    && (m.inst.vmid == Some(r.vmid) || m.inst.name == r.name)
            });
            let root_key = if r.guest_type == PveGuestType::Lxc {
                "rootfs".to_string()
            } else {
                detect_qemu_root_key(&r.config)
            };
            let disk_bytes = parse_pve_disk_size_bytes(
                &r.config
                    .get(&root_key)
                    .map(value_to_string)
                    .unwrap_or_default(),
            );
            let disk_gb = if disk_bytes > 0 {
                Some(format!(
                    "{}GiB",
                    ((disk_bytes as f64) / (1024_f64.powi(3))).round() as i64
                ))
            } else {
                None
            };
            let disk_usage = r
                .state
                .as_ref()
                .and_then(|s| s.disk.as_ref())
                .and_then(|d| d.get("root"))
                .map(|root| root.usage);
            let category = if managed {
                "managed"
            } else if pid.is_some() || rec.is_some() {
                "orphan"
            } else {
                "other"
            };
            let order: u8 = match category {
                "managed" => 0,
                "orphan" => 1,
                _ => 2,
            };
            let drift = if managed {
                let m = rec.unwrap();
                instance_drift(&m.inst, node, ip_by_inst.get(&m.inst.id), r)
            } else {
                Vec::new()
            };
            let record_json = rec.map(|m| {
                json!({
                    "id": m.inst.id,
                    "hostname": m.inst.hostname,
                    "status": m.inst.status,
                    "type": m.inst.r#type,
                    "user": { "id": m.inst.user_id, "email": m.user_email },
                })
            });
            let cpu = r.config.get("cores").map(value_to_string);
            let memory = r
                .config
                .get("memory")
                .map(|v| format!("{}MiB", value_to_string(v)));
            let autostart = r
                .config
                .get("onboot")
                .and_then(|v| value_to_string(v).parse::<i64>().ok())
                .unwrap_or(0)
                == 1;
            let mem_usage = if r.status == "Running" {
                r.state.as_ref().map(|s| s.memory.usage)
            } else {
                None
            };
            let item = json!({
                "name": r.name,
                "vmid": r.vmid,
                "type": r.kind,
                "status": r.status,
                "description": r.description,
                "cpu": cpu,
                "memory": memory,
                "disk": disk_gb,
                "autostart": autostart,
                "ipv4": guest_addresses(r.state.as_ref(), "inet"),
                "ipv6": guest_addresses(r.state.as_ref(), "inet6"),
                "memoryUsage": mem_usage,
                "diskUsage": disk_usage,
                "createdAt": r.created_at,
                "category": category,
                "panelId": pid,
                "record": record_json,
                "drift": drift,
            });
            (order, r.vmid, item)
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let items_json: Vec<Value> = items.into_iter().map(|(_, _, v)| v).collect();

    let expected_rows = state
        .db
        .query_all(
            r#"SELECT i."id", i."hostname", i."name", i."vmid", i."status", u."id" AS "uid", u."email" AS "uemail"
               FROM "Instance" i
               INNER JOIN "User" u ON u."id" = i."userId"
               WHERE i."nodeId" = $1
                 AND i."status" IN ('RUNNING', 'STOPPED', 'SUSPENDED', 'ERROR', 'REINSTALLING')
                 AND i."provisionedAt" IS NOT NULL
               ORDER BY i."id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let missing: Vec<Value> = expected_rows
        .into_iter()
        .filter(|r| {
            let name = r.str("name");
            let vmid = r.opt_i32("vmid");
            !name_set.contains(&name) && !vmid.is_some_and(|v| vmid_set.contains(&v))
        })
        .map(|r| {
            json!({
                "id": r.i32("id"),
                "hostname": r.str("hostname"),
                "name": r.str("name"),
                "status": r.str("status"),
                "user": { "id": r.i32("uid"), "email": r.str("uemail") },
            })
        })
        .collect();

    Ok(json!({
        "network": network,
        "items": items_json,
        "missing": missing,
    }))
}

/// 基线同步：按面板记录修正 PVE 配额、限速、系统盘大小、开机设置并刷新端口映射
pub async fn sync_baseline(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    pve: &dyn PveApi,
) -> Result<(), AppError> {
    let rf = inst.pve_ref();
    let agent_managed = node.agent_manages_protection();
    let mut root_key_out = String::new();
    for attempt in 0..3 {
        let remote = pve.get_instance(&rf).await?;
        let (mut set, mut del) = split_pve_config(baseline_config(inst));
        if agent_managed {
            // Preserve live stricter cpulimit managed by host Agent.
            let base_cpu = crate::services::spec::cpu_limit_value(inst.cpu, inst.cpu_allowance);
            if let Some(live_cpu) = crate::services::spec::extract_live_cpulimit(&remote.config) {
                if live_cpu > 0.0 && (base_cpu == 0.0 || live_cpu + 1e-6 < base_cpu) {
                    set.remove("cpulimit");
                }
            }
        }
        if let Some(digest) = remote.config.get("digest") {
            set.insert("digest".to_string(), digest.clone());
        }
        set.insert(
            "description".to_string(),
            json!(build_pve_description(inst.id, &inst.name, &inst.hostname)),
        );
        let primary = build_primary_net(inst, node, ip_addr)?;
        let net0 = if agent_managed {
            let rate = crate::services::spec::resolve_agent_nic_rate(
                inst,
                remote.config.get("net0").and_then(Value::as_str),
                false,
                None,
            );
            crate::services::spec::replace_nic_rate(&primary.net0, rate)
        } else {
            primary.net0
        };
        set.insert("net0".to_string(), json!(net0));
        if let Some(ci0) = primary.ipconfig0 {
            set.insert("ipconfig0".to_string(), json!(ci0));
        }
        if let Some(ns) = primary.nameserver {
            set.insert("nameserver".to_string(), json!(ns));
        }
        if let Some(v6) = build_ipv6_net(inst, node) {
            let net1 = if agent_managed {
                let rate = crate::services::spec::resolve_agent_nic_rate(
                    inst,
                    remote.config.get("net1").and_then(Value::as_str),
                    false,
                    None,
                );
                crate::services::spec::replace_nic_rate(&v6.net1, rate)
            } else {
                v6.net1
            };
            set.insert("net1".to_string(), json!(net1));
            if let Some(ci1) = v6.ipconfig1 {
                set.insert("ipconfig1".to_string(), json!(ci1));
            }
        } else {
            if remote.config.contains_key("net1") {
                del.push("net1".to_string());
            }
            if remote.config.contains_key("ipconfig1") {
                del.push("ipconfig1".to_string());
            }
        }

        let vm = is_vm_type(&inst.r#type);
        let root_key = if vm {
            detect_qemu_root_key(&remote.config)
        } else {
            "rootfs".to_string()
        };
        root_key_out = root_key.clone();
        if vm {
            let io = disk_limits(inst);
            if let Some(cur) = remote.config.get(&root_key) {
                set.insert(
                    root_key.clone(),
                    json!(replace_disk_io(&value_to_string(cur), Some(&io))),
                );
            }
            for (k, v) in &remote.config {
                if is_volume_slot(k) && k.starts_with("scsi") {
                    set.insert(
                        k.clone(),
                        json!(replace_disk_io(&value_to_string(v), Some(&io))),
                    );
                }
            }
        }
        match pve.update_config(&rf, set, &del).await {
            Ok(()) => break,
            Err(e) if crate::services::spec::is_digest_conflict(&e) && attempt < 2 => continue,
            Err(e) => return Err(AppError::from(e)),
        }
    }
    pve.resize_disk(&rf, &root_key_out, inst.disk).await?;
    if is_nat_type(&inst.r#type) {
        bump_portmap_version(&state.kv, inst.node_id).await;
    }
    crate::services::protection::bump_node_version(&state.db, inst.node_id).await;
    if inst.status == "SUSPENDED" && pve.get_instance_state(&rf).await?.status == "Running" {
        pve.set_state(&rf, "stop", true, 30).await?;
    }
    Ok(())
}

const GUEST_NET_RELOAD: &str = concat!(
    r#"for i in $(ls /sys/class/net); do [ "$i" = lo ] || ip link set "$i" up 2>/dev/null; done"#,
    "\n",
    "if command -v netplan >/dev/null 2>&1; then netplan apply\n",
    "elif systemctl is-active -q systemd-networkd 2>/dev/null; then systemctl restart systemd-networkd\n",
    "elif systemctl is-active -q NetworkManager 2>/dev/null; then nmcli networking off; nmcli networking on\n",
    "elif command -v rc-service >/dev/null 2>&1; then rc-service networking restart\n",
    "elif systemctl cat networking.service >/dev/null 2>&1; then systemctl restart networking\n",
    "elif command -v ifup >/dev/null 2>&1; then ifdown -a; ifup -a\n",
    "fi"
);

/// 网络修复：确认 PVE NAT 网桥，按面板记录重建 net0 / net1 / ipconfig，刷新宿主机 nftables 端口映射并在实例内重载网络。
pub async fn repair_network(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    pve: &dyn PveApi,
    restart: bool,
) -> Result<(), AppError> {
    let node = if is_nat_type(&inst.r#type) {
        ensure_nat_network(state, node).await?
    } else {
        node.clone()
    };
    let rf = inst.pve_ref();
    let remote = pve.get_instance(&rf).await?;
    let agent_managed = node.agent_manages_protection();
    let primary = build_primary_net(inst, &node, ip_addr)?;
    let v6 = build_ipv6_net(inst, &node);
    let running = remote.status == "Running";
    let cur_net0 = remote
        .config
        .get("net0")
        .map(value_to_string)
        .unwrap_or_default();
    let cur_net1 = remote
        .config
        .get("net1")
        .map(value_to_string)
        .unwrap_or_default();
    let cur_ci0 = remote
        .config
        .get("ipconfig0")
        .map(value_to_string)
        .unwrap_or_default();
    let want_net0 = if agent_managed {
        let rate = crate::services::spec::resolve_agent_nic_rate(
            inst,
            (!cur_net0.is_empty()).then_some(cur_net0.as_str()),
            false,
            None,
        );
        crate::services::spec::replace_nic_rate(&primary.net0, rate)
    } else {
        primary.net0
    };
    let want_net1 = v6.as_ref().map(|w| {
        if agent_managed {
            let rate = crate::services::spec::resolve_agent_nic_rate(
                inst,
                (!cur_net1.is_empty()).then_some(cur_net1.as_str()),
                false,
                None,
            );
            crate::services::spec::replace_nic_rate(&w.net1, rate)
        } else {
            w.net1.clone()
        }
    });
    let changed = cur_net0 != want_net0
        || cur_net1 != want_net1.as_deref().unwrap_or("")
        || primary
            .ipconfig0
            .as_deref()
            .is_some_and(|want| cur_ci0 != want);
    let cold = running && (restart || (is_vm_type(&inst.r#type) && changed));
    if cold {
        pve.set_state(&rf, "stop", true, 30).await?;
    }
    let update_res = async {
        for attempt in 0..3 {
            let latest = if attempt == 0 { remote.clone() } else { pve.get_instance(&rf).await? };
            let mut set = PveConfig::new();
            let mut del = Vec::new();
            if let Some(digest) = latest.config.get("digest") {
                set.insert("digest".to_string(), digest.clone());
            }
            let net0_val = if agent_managed {
                let r = crate::services::spec::resolve_agent_nic_rate(
                    inst,
                    latest.config.get("net0").and_then(Value::as_str),
                    false,
                    None,
                );
                crate::services::spec::replace_nic_rate(&want_net0, r)
            } else {
                want_net0.clone()
            };
            set.insert("net0".to_string(), json!(net0_val));
            if let Some(ref ci0) = primary.ipconfig0 {
                set.insert("ipconfig0".to_string(), json!(ci0));
            }
            if let Some(ref ns) = primary.nameserver {
                set.insert("nameserver".to_string(), json!(ns));
            }
            if let (Some(w_net1), Some(v6_cfg)) = (&want_net1, &v6) {
                let net1_val = if agent_managed {
                    let r = crate::services::spec::resolve_agent_nic_rate(
                        inst,
                        latest.config.get("net1").and_then(Value::as_str),
                        false,
                        None,
                    );
                    crate::services::spec::replace_nic_rate(w_net1, r)
                } else {
                    w_net1.clone()
                };
                set.insert("net1".to_string(), json!(net1_val));
                if let Some(ref ci1) = v6_cfg.ipconfig1 {
                    set.insert("ipconfig1".to_string(), json!(ci1));
                }
            } else {
                if latest.config.contains_key("net1") {
                    del.push("net1".to_string());
                }
                if latest.config.contains_key("ipconfig1") {
                    del.push("ipconfig1".to_string());
                }
            }
            match pve.update_config(&rf, set, &del).await {
                Ok(()) => return Ok(()),
                Err(e) if crate::services::spec::is_digest_conflict(&e) && attempt < 2 => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    .await;
    if cold {
        let start_res = pve.set_state(&rf, "start", false, 30).await;
        update_res?;
        start_res?;
    } else {
        update_res?;
    }
    if is_nat_type(&inst.r#type) {
        bump_portmap_version(&state.kv, inst.node_id).await;
    }
    crate::services::protection::bump_node_version(&state.db, inst.node_id).await;
    if running && !cold {
        let cmd = vec![
            "sh".to_string(),
            "-c".to_string(),
            GUEST_NET_RELOAD.to_string(),
        ];
        let _ = pve.exec(&rf, &cmd, None, 60).await;
    }
    sync_sites_safe(state, inst.node_id).await;
    Ok(())
}
