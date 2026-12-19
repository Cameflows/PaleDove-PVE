use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::ip::{parse_cidr, parse_ipv6_cidr};
use crate::pve::types::{
    build_pve_description, PveConfig, PveDiskIoLimits, PveGuestType, PveImageSource,
    PveInstanceCreate,
};
use crate::services::models::{ImageRow, InstanceRow, IpAddressRow, NodeRow, PortMappingRow};
use crate::shared::{boot_options, is_nat_type, is_vm_type, parse_ipv6_list};

/// IPv4 端口映射的监听地址：未设置（或 0.0.0.0）时使用宿主机的公网 IPv4。
pub fn nat_listen_ipv4(node: &NodeRow) -> Result<String, AppError> {
    let addr = if !node.nat_listen_address.is_empty() && node.nat_listen_address != "0.0.0.0" {
        node.nat_listen_address.as_str()
    } else {
        node.public_ip.as_str()
    };
    if addr.is_empty() {
        return Err(AppError::internal(t("spec.natNoListen")));
    }
    Ok(addr.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPortmapRule {
    pub id: i32,
    pub instance_id: i32,
    pub instance_name: String,
    pub vmid: Option<i32>,
    pub protocol: String,
    pub listen_ipv4: String,
    pub listen_ipv6: Option<String>,
    pub public_port: i32,
    pub private_ip: String,
    pub private_port: i32,
}

/// 构建下发给宿主机 Agent（nftables DNAT + IPv6 转发）的端口映射规则。
pub fn build_portmap_rules(
    node: &NodeRow,
    inst_id: i32,
    inst_name: &str,
    inst_vmid: Option<i32>,
    private_ip: Option<&str>,
    mapping: &PortMappingRow,
) -> Result<Vec<AgentPortmapRule>, AppError> {
    let private_ip = private_ip.ok_or_else(|| AppError::internal(t("spec.natNoPrivateIp")))?;
    let listen_ipv4 = nat_listen_ipv4(node)?;
    let listen_ipv6 = if !node.public_ipv6.is_empty() {
        Some(if node.nat_listen_address_v6.is_empty() {
            "::".to_string()
        } else {
            node.nat_listen_address_v6.clone()
        })
    } else {
        None
    };
    let protos: &[&str] = match mapping.protocol.as_str() {
        "TCP_UDP" => &["tcp", "udp"],
        "UDP" => &["udp"],
        _ => &["tcp"],
    };
    Ok(protos
        .iter()
        .map(|proto| AgentPortmapRule {
            id: mapping.id,
            instance_id: inst_id,
            instance_name: inst_name.to_string(),
            vmid: inst_vmid,
            protocol: (*proto).to_string(),
            listen_ipv4: listen_ipv4.clone(),
            listen_ipv6: listen_ipv6.clone(),
            public_port: mapping.public_port,
            private_ip: private_ip.to_string(),
            private_port: mapping.private_port,
        })
        .collect())
}

pub fn image_source(image: &ImageRow) -> PveImageSource {
    PveImageSource {
        protocol: if image.protocol.is_empty() {
            "pve-auto".to_string()
        } else {
            image.protocol.clone()
        },
        alias: image.alias.clone(),
        vm_source: image.vm_source.clone(),
        server: if image.server.is_empty() {
            None
        } else {
            Some(image.server.clone())
        },
    }
}

/// PVE 网卡限速（MB/s）：由带宽 Mbps 换算，超额限速时取 throttleRate 与原带宽较小值
pub fn nic_rate_mbs(inst: &InstanceRow) -> Option<f64> {
    let eff_out = if inst.traffic_throttled {
        if inst.bandwidth_out > 0 {
            inst.throttle_rate.min(inst.bandwidth_out)
        } else {
            inst.throttle_rate
        }
    } else {
        inst.bandwidth_out
    };
    let eff_in = if inst.traffic_throttled {
        if inst.bandwidth_in > 0 {
            inst.throttle_rate.min(inst.bandwidth_in)
        } else {
            inst.throttle_rate
        }
    } else {
        inst.bandwidth_in
    };
    let mut mbps = if eff_out > 0 && eff_in > 0 {
        eff_out.min(eff_in)
    } else {
        eff_out.max(eff_in)
    };
    if let Some(cap) = &inst.protection_state.network {
        mbps = super::protection::capped(mbps, cap.limit);
    }
    if mbps <= 0 {
        return None;
    }
    let val = ((mbps as f64 / 8.0) * 100.0).round() / 100.0;
    Some(val.max(0.1))
}

pub(super) fn format_rate(rate: Option<f64>) -> String {
    match rate {
        Some(r) => {
            if (r - r.round()).abs() < 1e-6 {
                format!(",rate={}", r.round() as i64)
            } else {
                let s = format!("{r:.2}");
                format!(",rate={}", s.trim_end_matches('0').trim_end_matches('.'))
            }
        }
        None => String::new(),
    }
}

/// 公网 IPv6 网卡（eth1 / net1）的 MAC：由主网卡 MAC 派生
pub fn ipv6_mac(mac: &str) -> String {
    let mut parts: Vec<String> = mac.split(':').map(ToString::to_string).collect();
    if parts.len() == 6 {
        if let Ok(b) = u8::from_str_radix(&parts[3], 16) {
            parts[3] = format!("{:02x}", b ^ 0x80);
        }
    }
    parts.join(":")
}

/// DNS 服务器列表（空格分隔，PVE LXC/KVM nameserver 格式）
pub fn format_dns_servers(dns_servers: &str) -> String {
    dns_servers
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone)]
pub struct PrimaryNetConfig {
    pub net0: String,
    pub ipconfig0: Option<String>,
    pub nameserver: Option<String>,
}

/// 构造主网卡（net0）与 KVM Cloud-Init ipconfig0
pub fn build_primary_net(
    inst: &InstanceRow,
    node: &NodeRow,
    ip: Option<&IpAddressRow>,
) -> Result<PrimaryNetConfig, AppError> {
    let vm = is_vm_type(&inst.r#type);
    let rate_part = format_rate(nic_rate_mbs(inst));
    let dns = format_dns_servers(&node.dns_servers);
    let nameserver = if dns.is_empty() { None } else { Some(dns) };

    if is_nat_type(&inst.r#type) {
        let priv_ip = inst
            .private_ip
            .as_deref()
            .ok_or_else(|| AppError::internal(t("spec.natNoPrivateIp")))?;
        let cidr = node.nat_cidr.as_deref().and_then(|c| parse_cidr(c).ok());
        let prefix = cidr.as_ref().map(|c| c.prefix).unwrap_or(24);
        let gateway = cidr.map(|c| c.address).unwrap_or_else(|| {
            let parts: Vec<&str> = priv_ip.split('.').take(3).collect();
            format!("{}.1", parts.join("."))
        });
        if vm {
            let model = match inst.mac_address.as_deref() {
                Some(m) if !m.is_empty() => format!("virtio={}", m.to_ascii_uppercase()),
                _ => "virtio".to_string(),
            };
            return Ok(PrimaryNetConfig {
                net0: format!("{model},bridge={}{rate_part}", node.nat_network),
                ipconfig0: Some(format!("ip={priv_ip}/{prefix},gw={gateway}")),
                nameserver,
            });
        }
        let hwaddr = match inst.mac_address.as_deref() {
            Some(m) if !m.is_empty() => format!(",hwaddr={}", m.to_ascii_uppercase()),
            _ => String::new(),
        };
        return Ok(PrimaryNetConfig {
            net0: format!(
                "name=eth0,bridge={}{hwaddr},ip={priv_ip}/{prefix},gw={gateway}{rate_part}",
                node.nat_network
            ),
            ipconfig0: None,
            nameserver,
        });
    }

    // KVM 独立 IPv4
    let ip = ip.ok_or_else(|| AppError::internal(t("spec.noPublicIp")))?;
    let bridge = node
        .public_nic_parent
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&node.nat_network);
    if bridge.is_empty() {
        return Err(AppError::internal(t("spec.noBridge")));
    }
    let routed = node.public_nic_mode == "ROUTED";
    let address = if routed {
        format!("{}/32", ip.address)
    } else {
        format!("{}/{}", ip.address, ip.prefix)
    };
    let gateway = ip
        .gateway
        .clone()
        .filter(|g| !g.is_empty())
        .or_else(|| {
            if routed {
                node.nat_cidr
                    .as_deref()
                    .and_then(|c| parse_cidr(c).ok())
                    .map(|c| c.address)
            } else {
                None
            }
        })
        .ok_or_else(|| AppError::internal(t_vars("spec.ipNoGateway", &[("ip", &ip.address)])))?;
    let model = match inst.mac_address.as_deref() {
        Some(m) if !m.is_empty() => format!("virtio={}", m.to_ascii_uppercase()),
        _ => "virtio".to_string(),
    };
    Ok(PrimaryNetConfig {
        net0: format!("{model},bridge={bridge}{rate_part}"),
        ipconfig0: Some(format!("ip={address},gw={gateway}")),
        nameserver,
    })
}

#[derive(Debug, Clone)]
pub struct Ipv6NetConfig {
    pub net1: String,
    pub ipconfig1: Option<String>,
}

/// 构造公网 IPv6 网卡（net1 + KVM ipconfig1）
pub fn build_ipv6_net(inst: &InstanceRow, node: &NodeRow) -> Option<Ipv6NetConfig> {
    let list = parse_ipv6_list(inst.public_ipv6.as_deref());
    let primary = list.first()?;
    let vm = is_vm_type(&inst.r#type);
    let bridge = if node.ipv6_parent.is_empty() {
        node.nat_network.as_str()
    } else {
        node.ipv6_parent.as_str()
    };
    let rate_part = format_rate(nic_rate_mbs(inst));
    let mac = inst
        .mac_address
        .as_deref()
        .filter(|m| !m.is_empty())
        .map(|m| ipv6_mac(m).to_ascii_uppercase());
    let mut prefix: u8 = if node.ipv6_prefix_length > 0 {
        node.ipv6_prefix_length.clamp(1, 128) as u8
    } else {
        128
    };
    let mut gw6 = String::new();
    if !node.ipv6_subnet.is_empty() {
        if let Ok(sub) = parse_ipv6_cidr(&node.ipv6_subnet) {
            prefix = prefix.max(sub.prefix).min(128);
            gw6 = ",gw6=fe80::1".to_string();
        }
    }
    if vm {
        let model = match mac {
            Some(m) => format!("virtio={m}"),
            None => "virtio".to_string(),
        };
        return Some(Ipv6NetConfig {
            net1: format!("{model},bridge={bridge}{rate_part}"),
            ipconfig1: Some(format!("ip6={primary}/{prefix}{gw6}")),
        });
    }
    let hwaddr = match mac {
        Some(m) => format!(",hwaddr={m}"),
        None => String::new(),
    };
    Some(Ipv6NetConfig {
        net1: format!("name=eth1,bridge={bridge}{hwaddr},ip6={primary}/{prefix}{gw6}{rate_part}"),
        ipconfig1: None,
    })
}

/// 容器安全选项：PVE 使用 unprivileged（0 特权 / 1 非特权）与 features=nesting=1
pub fn container_security(privileged: bool, nesting: bool) -> PveConfig {
    let mut cfg = PveConfig::new();
    cfg.insert("unprivileged".to_string(), json!(if privileged { 0 } else { 1 }));
    if nesting {
        cfg.insert("features".to_string(), json!("nesting=1"));
    }
    cfg
}

/// Verify panel metadata before modifying a guest. A VMID can be reused on a node.
pub fn verify_pve_guest(inst: &InstanceRow, remote: &crate::pve::types::PveInstance) -> Result<(), AppError> {
    let (id, name) = crate::pve::types::parse_pve_metadata(Some(&remote.description));
    if remote.template || inst.vmid != Some(remote.vmid)
        || inst.pve_ref().guest_type != Some(remote.guest_type)
        || id != Some(inst.id) || name.as_deref() != Some(inst.name.as_str())
    {
        return Err(AppError::conflict(t("limits.guestMismatch")));
    }
    Ok(())
}

/// PVE accepts fractional core equivalents. Only an unset allowance is unlimited.
pub fn cpu_limit_value(cpu: i32, cpu_allowance: Option<i32>) -> f64 {
    match cpu_allowance {
        Some(pct @ 1..=100) => f64::from(cpu) * f64::from(pct) / 100.0,
        _ => 0.0,
    }
}

/// Panel priority 0..10 maps to cgroup v2 weights 1, 10, ..., 100.
pub fn cpu_units_value(cpu_priority: Option<i32>) -> i32 {
    (cpu_priority.unwrap_or(10).clamp(0, 10) * 10).max(1)
}

pub type CpuSettings = (i32, Option<i32>, Option<i32>);

/// Shared validation for plan/instance creation and partial (including batch) updates.
pub fn parse_cpu_settings(
    obj: &serde_json::Map<String, Value>,
    vm: bool,
    (cores, allowance, priority): CpuSettings,
) -> Result<CpuSettings, AppError> {
    let invalid = |key: &str| AppError::bad_request(t_vars("err.invalidField", &[("field", key)]));
    let number = |key: &str, old: Option<i32>, min, max| -> Result<Option<i32>, AppError> {
        match obj.get(key) {
            None => Ok(old),
            Some(Value::Null) => Ok(None),
            Some(v) => v.as_i64().and_then(|n| i32::try_from(n).ok())
                .filter(|n| (min..=max).contains(n)).map(Some).ok_or_else(|| invalid(key)),
        }
    };
    let cores = number("cpu", Some(cores), 1, 256)?.ok_or_else(|| invalid("cpu"))?;
    let allowance = number("cpuAllowance", allowance, 1, 100)?;
    let priority = number("cpuPriority", priority, 0, crate::shared::CPU_PRIORITY_MAX)?;
    if vm && cpu_limit_value(cores, allowance) > 128.0 {
        return Err(AppError::bad_request(t("limits.qemuCpu")));
    }
    Ok((cores, allowance, priority))
}

/// PVE 开机自启（onboot）：暂停或 NEVER 为 0，其余为 1
pub fn onboot_value(status: &str, boot: Option<&Value>) -> i32 {
    if status == "SUSPENDED" {
        return 0;
    }
    let mode = boot_options(boot).autostart;
    if mode == "NEVER" { 0 } else { 1 }
}

/// PVE 启动顺序与延时（startup：order=...,up=...,down=...）；全为空返回 None
pub fn startup_value(boot: Option<&Value>) -> Option<String> {
    let b = boot_options(boot);
    let mut parts = Vec::new();
    if let Some(p) = b.priority {
        parts.push(format!("order={p}"));
    }
    if let Some(d) = b.delay.filter(|&x| x > 0) {
        parts.push(format!("up={d}"));
    }
    if let Some(s) = b.shutdown_timeout.filter(|&x| x > 0) {
        parts.push(format!("down={s}"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

/// 容器 SWAP（MiB）：启用且套餐提供时为 swap MiB，否则为 0；虚拟机不设置
pub fn swap_value(inst_type: &str, swap: i32, swap_enabled: bool) -> Option<i32> {
    if is_vm_type(inst_type) {
        None
    } else {
        Some(if swap > 0 && swap_enabled { swap } else { 0 })
    }
}

/// 面板管理的 PVE 实例配额与开机配置（Value::Null 表示需要删除该配置键以使用 PVE 默认值）
pub fn build_limits_config(inst: &InstanceRow) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    map.insert("cores".to_string(), json!(inst.cpu));
    let cpulimit = cpu_limit_value(inst.cpu, inst.protection_state.cpu_allowance(inst.cpu_allowance));
    if cpulimit == 0.0 {
        map.insert("cpulimit".to_string(), json!(0));
    } else {
        map.insert("cpulimit".to_string(), json!(cpulimit));
    }
    map.insert("cpuunits".to_string(), json!(cpu_units_value(inst.cpu_priority)));
    map.insert("memory".to_string(), json!(inst.memory));
    if !is_vm_type(&inst.r#type) {
        map.insert(
            "swap".to_string(),
            json!(swap_value(&inst.r#type, inst.swap, inst.swap_enabled).unwrap_or(0)),
        );
    }
    map.insert("onboot".to_string(), json!(onboot_value(&inst.status, inst.boot.as_ref())));
    match startup_value(inst.boot.as_ref()) {
        Some(s) => {
            map.insert("startup".to_string(), json!(s));
        }
        None => {
            map.insert("startup".to_string(), Value::Null);
        }
    }
    map
}

/// 拆分配置表为 PVE updateConfig 的 set 与 delete 列表
pub fn split_pve_config(config: HashMap<String, Value>) -> (PveConfig, Vec<String>) {
    let mut set = PveConfig::new();
    let mut del = Vec::new();
    for (k, v) in config {
        if v.is_null() {
            del.push(k);
        } else {
            set.insert(k, v);
        }
    }
    (set, del)
}

/// 去掉 null 值（新建实例时使用）
pub fn present_config(config: HashMap<String, Value>) -> PveConfig {
    split_pve_config(config).0
}

pub fn disk_limits(inst: &InstanceRow) -> PveDiskIoLimits {
    let rate = |base| {
        let value = inst.protection_state.disk.as_ref()
            .map_or(base, |cap| super::protection::capped(base, cap.limit));
        (value > 0).then_some(value as u32)
    };
    PveDiskIoLimits {
        mbps_rd: rate(inst.disk_read),
        mbps_wr: rate(inst.disk_write),
        iops_rd: if inst.disk_read_iops > 0 { Some(inst.disk_read_iops as u32) } else { None },
        iops_wr: if inst.disk_write_iops > 0 { Some(inst.disk_write_iops as u32) } else { None },
    }
}

pub fn assert_disk_limits(
    disk_read: Option<i32>,
    disk_write: Option<i32>,
    disk_read_iops: Option<i32>,
    disk_write_iops: Option<i32>,
) -> Result<(), AppError> {
    if disk_read.unwrap_or(0) < 0
        || disk_write.unwrap_or(0) < 0
        || disk_read_iops.unwrap_or(0) < 0
        || disk_write_iops.unwrap_or(0) < 0
    {
        return Err(AppError::bad_request(t("limits.diskEither")));
    }
    Ok(())
}

/// 面板数据盘槽位判断：LXC mp0..mp7 或 KVM scsi1..scsi8
pub fn is_volume_slot(slot: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:mp[0-7]|scsi[1-8])$").unwrap())
        .is_match(slot)
}

// ───────── cloud-init ─────────

const DEFAULT_USER_DATA: &str = r#"#cloud-config
hostname: {{hostname}}
manage_etc_hosts: true
ssh_pwauth: true
disable_root: false
chpasswd:
  expire: false
  users:
    - name: root
      password: {{password}}
      type: text
users:
  - name: root
    lock_passwd: false
    ssh_authorized_keys: {{ssh_authorized_keys}}
package_update: true
packages:
  - {{ssh_package}}
  - qemu-guest-agent
runcmd:
  - [sh, -c, "if [ -c /dev/ttyS0 ]; then systemctl enable --now serial-getty@ttyS0.service 2>/dev/null || true; fi"]
  - [sh, -c, "systemctl enable --now qemu-guest-agent 2>/dev/null || true"]
  - [sh, -c, "mkdir -p /etc/ssh/sshd_config.d; printf 'PermitRootLogin yes\\nPasswordAuthentication yes\\n' > /etc/ssh/sshd_config.d/00-paledove.conf"]
  - [sh, -c, "sed -i -E 's/^#?PermitRootLogin.*/PermitRootLogin yes/; s/^#?PasswordAuthentication.*/PasswordAuthentication yes/' /etc/ssh/sshd_config"]
  - [sh, -c, "systemctl enable ssh 2>/dev/null; systemctl enable sshd 2>/dev/null; systemctl restart ssh 2>/dev/null || systemctl restart sshd 2>/dev/null || (rc-update add sshd default; rc-service sshd restart) || true"]
"#;

pub struct CloudInitVars {
    pub hostname: String,
    pub password: String,
    pub ssh_keys: Vec<String>,
}

fn ssh_package(family: &str) -> &'static str {
    match family.to_ascii_lowercase().as_str() {
        "alpine" | "arch" | "archlinux" | "gentoo" => "openssh",
        _ => "openssh-server",
    }
}

pub fn render_user_data(image: &ImageRow, vars: &CloudInitVars) -> String {
    let template = image
        .cloud_init
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_USER_DATA);
    let pw_json = serde_json::to_string(&vars.password).unwrap_or_else(|_| "\"\"".to_string());
    let keys_json = serde_json::to_string(&vars.ssh_keys).unwrap_or_else(|_| "[]".to_string());
    template
        .replace("{{hostname}}", &vars.hostname)
        .replace("{{password}}", &pw_json)
        .replace("{{ssh_authorized_keys}}", &keys_json)
        .replace("{{ssh_package}}", ssh_package(&image.family))
}

pub fn build_create_request(
    inst: &InstanceRow,
    node: &NodeRow,
    image: &ImageRow,
    ip: Option<&IpAddressRow>,
    vars: CloudInitVars,
) -> Result<PveInstanceCreate, AppError> {
    let vm = is_vm_type(&inst.r#type);
    let vmid = inst.vmid.ok_or_else(|| AppError::internal(t("spec.noVmid")))?;
    let primary = build_primary_net(inst, node, ip)?;
    let v6 = build_ipv6_net(inst, node);
    let mut config = present_config(build_limits_config(inst));
    config.insert("net0".to_string(), json!(primary.net0));
    if let Some(ci0) = primary.ipconfig0 {
        config.insert("ipconfig0".to_string(), json!(ci0));
    }
    if let Some(ns) = primary.nameserver {
        config.insert("nameserver".to_string(), json!(ns));
    }
    if let Some(v6) = v6 {
        config.insert("net1".to_string(), json!(v6.net1));
        if let Some(ci1) = v6.ipconfig1 {
            config.insert("ipconfig1".to_string(), json!(ci1));
        }
    }
    if !vm {
        for (k, v) in container_security(inst.privileged, inst.nesting) {
            config.insert(k, v);
        }
    }
    config.insert(
        "description".to_string(),
        json!(build_pve_description(inst.id, &inst.name, &inst.hostname)),
    );
    config.insert("tags".to_string(), json!(format!("paledove;pd-{}", inst.id)));

    Ok(PveInstanceCreate {
        vmid,
        name: inst.name.clone(),
        hostname: inst.hostname.clone(),
        guest_type: if vm { PveGuestType::Qemu } else { PveGuestType::Lxc },
        storage_pool: inst
            .storage_pool
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| node.storage_pool.clone()),
        template_storage: if node.template_storage.is_empty() {
            "local".to_string()
        } else {
            node.template_storage.clone()
        },
        disk_gb: inst.disk,
        source: image_source(image),
        config,
        disk_limits: if vm { Some(disk_limits(inst)) } else { None },
        password: Some(vars.password.clone()),
        ssh_keys: vars.ssh_keys.clone(),
        cloud_init_user_data: if vm { Some(render_user_data(image, &vars)) } else { None },
        cloud_init_network_config: None,
        start: true,
    })
}
