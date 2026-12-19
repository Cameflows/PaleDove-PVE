use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use regex::Regex;
use serde_json::{json, Value};

use crate::crypto::random_mac;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::ip::{ip_to_u32, is_ipv4, parse_cidr, u32_to_ip};
use crate::pve::types::{value_to_string, PveApi, PveConfig, PveNetworkCreate};
use crate::services::models::{find_instance_by_id, find_node_by_id, InstanceRow, NodeRow, VpcRow};
use crate::shared::{is_vm_type, iso};
use crate::state::AppState;

pub const VPC_DEVICE: &str = "net2";
pub const VPC_IFNAME: &str = "eth2";

pub fn vpc_mac(base_mac: Option<&str>) -> String {
    let Some(base) = base_mac else {
        return random_mac();
    };
    let mut parts: Vec<String> = base.split(':').map(ToString::to_string).collect();
    if parts.len() != 6 {
        return random_mac();
    }
    if let Ok(b) = u8::from_str_radix(&parts[4], 16) {
        parts[4] = format!("{:02x}", b ^ 0x40);
    }
    parts.join(":").to_ascii_lowercase()
}

fn build_vpc_net(inst: &InstanceRow, bridge: &str, cidr: &str, ip: &str) -> (String, String) {
    let mac = vpc_mac(inst.mac_address.as_deref());
    let prefix = parse_cidr(cidr).map(|c| c.prefix).unwrap_or(24);
    let net = if is_vm_type(&inst.r#type) {
        format!("virtio={},bridge={bridge}", mac.to_ascii_uppercase())
    } else {
        format!(
            "name={VPC_IFNAME},bridge={bridge},hwaddr={},ip={ip}/{prefix}",
            mac.to_ascii_uppercase()
        )
    };
    (net, mac)
}

pub fn normalize_vpc_cidr(input: &str, nat_cidr: Option<&str>) -> Result<String, AppError> {
    let c = parse_cidr(input).map_err(|_| AppError::bad_request(t("vpc.badCidr")))?;
    if !input.contains('/') || c.prefix < 16 || c.prefix > 29 {
        return Err(AppError::bad_request(t("vpc.badPrefix")));
    }
    let priv_ranges = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];
    let in_priv = priv_ranges.iter().any(|r| {
        parse_cidr(r)
            .map(|p| c.network >= p.network && c.broadcast <= p.broadcast)
            .unwrap_or(false)
    });
    if !in_priv {
        return Err(AppError::bad_request(t("vpc.notPrivate")));
    }
    if let Some(nc) = nat_cidr.filter(|s| !s.is_empty()) {
        if let Ok(nat) = parse_cidr(nc) {
            if c.network <= nat.broadcast && nat.network <= c.broadcast {
                let nat_str = format!("{}/{}", u32_to_ip(nat.network), nat.prefix);
                return Err(AppError::bad_request(t_vars(
                    "vpc.overlapNat",
                    &[("cidr", &nat_str)],
                )));
            }
        }
    }
    Ok(format!("{}/{}", u32_to_ip(c.network), c.prefix))
}

fn auto_cidr(nat_cidr: Option<&str>, taken: &[String]) -> Result<String, AppError> {
    let mut used = Vec::new();
    for s in taken {
        if let Ok(c) = parse_cidr(s) {
            used.push(c);
        }
    }
    if let Some(nc) = nat_cidr.filter(|s| !s.is_empty()) {
        if let Ok(c) = parse_cidr(nc) {
            used.push(c);
        }
    }
    for i in 10..=250u32 {
        let cand = format!("10.{i}.0.0/24");
        if let Ok(c) = parse_cidr(&cand) {
            if !used.iter().any(|u| c.network <= u.broadcast && u.network <= c.broadcast) {
                return Ok(cand);
            }
        }
    }
    for i in 16..=31u32 {
        let cand = format!("172.{i}.0.0/24");
        if let Ok(c) = parse_cidr(&cand) {
            if !used.iter().any(|u| c.network <= u.broadcast && u.network <= c.broadcast) {
                return Ok(cand);
            }
        }
    }
    Err(AppError::conflict(t("vpc.noFreeCidr")))
}

pub fn to_vpc_json(v: &VpcRow, region: &str, country: &str, members: Vec<Value>) -> Value {
    json!({
        "id": v.id,
        "name": v.name,
        "cidr": v.cidr,
        "nodeId": v.node_id,
        "region": region,
        "country": country,
        "createdAt": iso(v.created_at),
        "members": members,
    })
}

pub async fn create_vpc(
    state: &AppState,
    user_id: i32,
    name: &str,
    cidr_in: Option<&str>,
    node_id: i32,
    ignore_limit: bool,
) -> Result<VpcRow, AppError> {
    let lock_key = format!("user-vpc:{user_id}");
    state
        .kv
        .with_app_lock(&lock_key, 30_000, || async {
            if !ignore_limit {
                let site = state.settings.site().await;
                if site.vpc_limit <= 0 {
                    return Err(AppError::bad_request(t("vpc.disabled")));
                }
                let count = state
                    .db
                    .query_one(
                        r#"SELECT COUNT(*) AS "cnt" FROM "Vpc" WHERE "userId" = $1"#,
                        db_params![user_id],
                    )
                    .await?
                    .i64("cnt");
                if count >= site.vpc_limit as i64 {
                    return Err(AppError::conflict(t_vars(
                        "vpc.limit",
                        &[("n", &site.vpc_limit.to_string())],
                    )));
                }
            }
            let own = state
                .db
                .query_opt(
                    r#"SELECT "id" FROM "Instance"
                       WHERE "userId" = $1 AND "nodeId" = $2 AND "status" NOT IN ('DELETED', 'DELETING')
                       LIMIT 1"#,
                    db_params![user_id, node_id],
                )
                .await?;
            if own.is_none() {
                return Err(AppError::bad_request(t("vpc.badLocation")));
            }
            let node = find_node_by_id(&state.db, node_id)
                .await?
                .ok_or_else(|| AppError::bad_request(t("vpc.badLocation")))?;
            let cidr = match cidr_in.map(str::trim).filter(|s| !s.is_empty()) {
                Some(c) => normalize_vpc_cidr(c, node.nat_cidr.as_deref())?,
                None => {
                    let taken: Vec<String> = state
                        .db
                        .query_all(
                            r#"SELECT "cidr" FROM "Vpc" WHERE "userId" = $1"#,
                            db_params![user_id],
                        )
                        .await?
                        .into_iter()
                        .map(|r| r.str("cidr"))
                        .collect();
                    auto_cidr(node.nat_cidr.as_deref(), &taken)?
                }
            };
            let pending_net = format!("pending-{user_id}-{}", Utc::now().timestamp_millis());
            let row = state
                .db
                .query_one(
                    r#"INSERT INTO "Vpc" ("userId", "nodeId", "name", "cidr", "network", "createdAt")
                       VALUES ($1, $2, $3, $4, $5, $6)
                       RETURNING *"#,
                    db_params![user_id, node_id, name, cidr, pending_net, Utc::now()],
                )
                .await?;
            let vpc = VpcRow::from_row(&row);
            let network = format!("vmbr{}", 1000 + vpc.id);
            let pve = state.pve.get(&node.to_conn()).await;
            if let Err(e) = pve
                .create_network(PveNetworkCreate {
                    iface: network.clone(),
                    autostart: true,
                    cidr: None,
                    comments: Some(format!("paledove vpc #{} user #{user_id}", vpc.id)),
                })
                .await
            {
                let _ = state
                    .db
                    .execute(r#"DELETE FROM "Vpc" WHERE "id" = $1"#, db_params![vpc.id])
                    .await;
                return Err(AppError::from(e));
            }
            let updated = state
                .db
                .query_one(
                    r#"UPDATE "Vpc" SET "network" = $1 WHERE "id" = $2 RETURNING *"#,
                    db_params![network, vpc.id],
                )
                .await?;
            crate::services::protection::bump_node_version(&state.db, node_id).await;
            Ok(VpcRow::from_row(&updated))
        })
        .await
}

pub async fn delete_vpc(state: &AppState, vpc: &VpcRow, node: &NodeRow) -> Result<(), AppError> {
    let vpc_lock = format!("vpc:{}", vpc.id);
    state
        .kv
        .with_app_lock(&vpc_lock, 60_000, || async {
            let members = state
                .db
                .query_one(
                    r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "vpcId" = $1 AND "status" NOT IN ('DELETED', 'DELETING')"#,
                    db_params![vpc.id],
                )
                .await?
                .i64("cnt");
            if members > 0 {
                return Err(AppError::conflict(t("vpc.notEmpty")));
            }
            let pve = state.pve.get(&node.to_conn()).await;
            if let Err(e) = pve.delete_network(&vpc.network).await {
                if !e.is_not_found() {
                    return Err(AppError::from(e));
                }
            }
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "vpcId" = NULL, "vpcIp" = NULL, "updatedAt" = $1 WHERE "vpcId" = $2"#,
                    db_params![Utc::now(), vpc.id],
                )
                .await?;
            state
                .db
                .execute(r#"DELETE FROM "Vpc" WHERE "id" = $1"#, db_params![vpc.id])
                .await?;
            crate::services::protection::bump_node_version(&state.db, node.id).await;
            Ok(())
        })
        .await
}

async fn pick_vpc_ip(state: &AppState, vpc: &VpcRow, wanted: Option<&str>) -> Result<String, AppError> {
    let c = parse_cidr(&vpc.cidr).map_err(|e| AppError::bad_request(e.to_string()))?;
    let used: HashSet<String> = state
        .db
        .query_all(
            r#"SELECT "vpcIp" FROM "Instance" WHERE "vpcId" = $1 AND "status" NOT IN ('DELETED', 'DELETING') AND "vpcIp" IS NOT NULL"#,
            db_params![vpc.id],
        )
        .await?
        .into_iter()
        .filter_map(|r| r.opt_str("vpcIp"))
        .collect();

    if let Some(w) = wanted.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_ipv4(w) {
            return Err(AppError::bad_request(t("vpc.badIp")));
        }
        let n = ip_to_u32(w).map_err(|_| AppError::bad_request(t("vpc.badIp")))?;
        if n <= c.network || n >= c.broadcast {
            return Err(AppError::bad_request(t_vars(
                "vpc.ipOutOfRange",
                &[("cidr", &vpc.cidr)],
            )));
        }
        if used.contains(w) {
            return Err(AppError::conflict(t_vars("vpc.ipTaken", &[("ip", w)])));
        }
        return Ok(w.to_string());
    }
    for n in (c.network + 1)..c.broadcast {
        let ip = u32_to_ip(n);
        if !used.contains(&ip) {
            return Ok(ip);
        }
    }
    Err(AppError::conflict(t("vpc.full")))
}

fn ensure_ready(inst: &InstanceRow) -> Result<(), AppError> {
    if matches!(
        inst.status.as_str(),
        "CREATING" | "DELETING" | "DELETED" | "REINSTALLING" | "MIGRATING"
    ) {
        return Err(AppError::bad_request(t("vpc.instanceBusy")));
    }
    Ok(())
}

pub async fn attach_instance(
    state: &AppState,
    vpc: &VpcRow,
    inst: &InstanceRow,
    node: &NodeRow,
    wanted_ip: Option<&str>,
) -> Result<(String, bool), AppError> {
    ensure_ready(inst)?;
    if inst.user_id != vpc.user_id {
        return Err(AppError::not_found(t("instance.notFound")));
    }
    if inst.node_id != vpc.node_id {
        return Err(AppError::bad_request(t("vpc.otherHost")));
    }
    let vpc_lock = format!("vpc:{}", vpc.id);
    let inst_lock = format!("instance-vpc:{}", inst.id);
    state
        .kv
        .with_app_lock(&vpc_lock, 60_000, || async {
            state
                .kv
                .with_app_lock(&inst_lock, 60_000, || async {
                    let vpc_exists = state
                        .db
                        .query_opt(r#"SELECT "id" FROM "Vpc" WHERE "id" = $1"#, db_params![vpc.id])
                        .await?
                        .is_some();
                    if !vpc_exists {
                        return Err(AppError::not_found(t("vpc.notFound")));
                    }
                    let fresh = find_instance_by_id(&state.db, inst.id)
                        .await?
                        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
                    ensure_ready(&fresh)?;
                    if fresh.vpc_id.is_some() {
                        return Err(AppError::conflict(t("vpc.alreadyJoined")));
                    }
                    let ip = pick_vpc_ip(state, vpc, wanted_ip).await?;
                    let pve = state.pve.get(&node.to_conn()).await;
                    let (net, mac) = build_vpc_net(&fresh, &vpc.network, &vpc.cidr, &ip);
                    let mut set = PveConfig::new();
                    set.insert(VPC_DEVICE.to_string(), json!(net));
                    pve.update_config(&fresh.pve_ref(), set, &[]).await?;
                    state
                        .db
                        .execute(
                            r#"UPDATE "Instance" SET "vpcId" = $1, "vpcIp" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                            db_params![vpc.id, ip.clone(), Utc::now(), fresh.id],
                        )
                        .await?;
                    crate::services::protection::bump_node_version(&state.db, node.id).await;
                    let configured = if is_vm_type(&fresh.r#type) {
                        configure_guest(pve.as_ref(), &fresh, &vpc.cidr, &ip, Some(&mac)).await
                    } else {
                        true
                    };
                    Ok((ip, configured))
                })
                .await
        })
        .await
}

pub async fn detach_instance(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
) -> Result<(), AppError> {
    if inst.vpc_id.is_none() {
        return Ok(());
    }
    let lock_key = format!("instance-vpc:{}", inst.id);
    state
        .kv
        .with_app_lock(&lock_key, 60_000, || async {
            if !matches!(inst.status.as_str(), "DELETING" | "DELETED") {
                let pve = state.pve.get(&node.to_conn()).await;
                let rf = inst.pve_ref();
                if is_vm_type(&inst.r#type) {
                    let _ = run_guest(pve.as_ref(), &rf, GUEST_REMOVE, HashMap::new()).await;
                }
                if let Err(e) = pve
                    .update_config(&rf, PveConfig::new(), &[VPC_DEVICE.to_string()])
                    .await
                {
                    if !e.is_not_found() {
                        return Err(AppError::from(e));
                    }
                }
            }
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "vpcId" = NULL, "vpcIp" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), inst.id],
                )
                .await?;
            crate::services::protection::bump_node_version(&state.db, node.id).await;
            Ok(())
        })
        .await
}

pub fn reapply_vpc_guest(state: AppState, instance_id: i32) {
    tokio::spawn(async move {
        for _ in 0..6 {
            let Ok(Some(inst)) = find_instance_by_id(&state.db, instance_id).await else { return };
            let (Some(vpc_id), Some(vpc_ip)) = (inst.vpc_id, inst.vpc_ip.as_deref()) else { return };
            if inst.status != "RUNNING" {
                return;
            }
            let Ok(Some(vpc_row)) = state
                .db
                .query_opt(r#"SELECT * FROM "Vpc" WHERE "id" = $1"#, db_params![vpc_id])
                .await
            else {
                return;
            };
            let vpc = VpcRow::from_row(&vpc_row);
            let Ok(Some(node)) = find_node_by_id(&state.db, inst.node_id).await else { return };
            let pve = state.pve.get(&node.to_conn()).await;
            let rf = inst.pve_ref();
            let (net, mac) = build_vpc_net(&inst, &vpc.network, &vpc.cidr, vpc_ip);
            if let Ok(remote) = pve.get_instance(&rf).await {
                if !remote.config.contains_key(VPC_DEVICE) {
                    let mut set = PveConfig::new();
                    set.insert(VPC_DEVICE.to_string(), json!(net));
                    let _ = pve.update_config(&rf, set, &[]).await;
                }
            }
            if !is_vm_type(&inst.r#type) {
                return;
            }
            if configure_guest(pve.as_ref(), &inst, &vpc.cidr, vpc_ip, Some(&mac)).await {
                return;
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
}

const GUEST_APPLY: &str = r#"
IF=""
for d in /sys/class/net/*; do [ "$(cat "$d/address" 2>/dev/null)" = "$VPC_MAC" ] && IF="${d##*/}"; done
[ -n "$IF" ] || { echo "vpc interface not found" >&2; exit 3; }
ip link set dev "$IF" up
if command -v nmcli >/dev/null 2>&1 && nmcli -t general status >/dev/null 2>&1; then
  nmcli connection delete paledove-vpc >/dev/null 2>&1 || true
  nmcli connection add type ethernet con-name paledove-vpc ifname "$IF" ipv4.method manual ipv4.addresses "$VPC_ADDR" ipv4.never-default yes ipv6.method disabled connection.autoconnect yes >/dev/null
  nmcli connection up paledove-vpc >/dev/null
  exit 0
fi
if command -v networkctl >/dev/null 2>&1 && systemctl is-active -q systemd-networkd 2>/dev/null; then
  mkdir -p /etc/systemd/network
  printf '[Match]\nMACAddress=%s\n\n[Network]\nAddress=%s\nLinkLocalAddressing=no\n' "$VPC_MAC" "$VPC_ADDR" > /etc/systemd/network/10-paledove-vpc.network
  networkctl reload && networkctl reconfigure "$IF"
  exit 0
fi
mkdir -p /usr/local/sbin
printf '#!/bin/sh\nfor d in /sys/class/net/*; do [ "$(cat "$d/address" 2>/dev/null)" = "%s" ] && IF="${d##*/}"; done\n[ -n "$IF" ] || exit 0\nip link set dev "$IF" up\nip -4 addr flush dev "$IF" 2>/dev/null\nip addr add %s dev "$IF"\n' "$VPC_MAC" "$VPC_ADDR" > /usr/local/sbin/paledove-vpc
chmod 755 /usr/local/sbin/paledove-vpc
/usr/local/sbin/paledove-vpc
if command -v systemctl >/dev/null 2>&1 && [ -d /etc/systemd/system ]; then
  printf '[Unit]\nDescription=PaleDove VPC private network\nAfter=network-pre.target\nBefore=network.target\n\n[Service]\nType=oneshot\nExecStart=/usr/local/sbin/paledove-vpc\nRemainAfterExit=yes\n\n[Install]\nWantedBy=multi-user.target\n' > /etc/systemd/system/paledove-vpc.service
  systemctl daemon-reload && systemctl enable paledove-vpc.service >/dev/null 2>&1 || true
elif [ -d /etc/local.d ]; then
  printf '#!/bin/sh\n/usr/local/sbin/paledove-vpc\n' > /etc/local.d/paledove-vpc.start
  chmod 755 /etc/local.d/paledove-vpc.start
  command -v rc-update >/dev/null 2>&1 && rc-update add local default >/dev/null 2>&1 || true
fi
exit 0
"#;

const GUEST_REMOVE: &str = r#"
command -v nmcli >/dev/null 2>&1 && nmcli connection delete paledove-vpc >/dev/null 2>&1
if [ -f /etc/systemd/network/10-paledove-vpc.network ]; then rm -f /etc/systemd/network/10-paledove-vpc.network; command -v networkctl >/dev/null 2>&1 && networkctl reload; fi
if [ -f /etc/systemd/system/paledove-vpc.service ]; then systemctl disable paledove-vpc.service >/dev/null 2>&1; rm -f /etc/systemd/system/paledove-vpc.service; systemctl daemon-reload; fi
rm -f /etc/local.d/paledove-vpc.start /usr/local/sbin/paledove-vpc
exit 0
"#;

async fn run_guest(
    pve: &dyn PveApi,
    rf: &crate::pve::types::PveRef,
    script: &str,
    env: HashMap<String, String>,
) -> bool {
    let cmd = vec!["sh".to_string(), "-c".to_string(), script.to_string()];
    pve.exec(rf, &cmd, Some(&env), 60)
        .await
        .map(|r| r.exit_code == 0)
        .unwrap_or(false)
}

async fn configure_guest(
    pve: &dyn PveApi,
    inst: &InstanceRow,
    cidr: &str,
    ip: &str,
    fallback_mac: Option<&str>,
) -> bool {
    let rf = inst.pve_ref();
    let Ok(remote) = pve.get_instance(&rf).await else { return false };
    if remote.status != "Running" {
        return false;
    }
    static MAC_RE: OnceLock<Regex> = OnceLock::new();
    let re = MAC_RE.get_or_init(|| Regex::new(r"(?i)([0-9a-f]{2}(?::[0-9a-f]{2}){5})").unwrap());
    let net_spec = remote
        .config
        .get(VPC_DEVICE)
        .map(value_to_string)
        .unwrap_or_default();
    let mac = re
        .captures(&net_spec)
        .and_then(|c| c.get(1).map(|m| m.as_str().to_string()))
        .or_else(|| fallback_mac.map(ToString::to_string));
    let Some(mac) = mac else { return false };
    let prefix = parse_cidr(cidr).map(|c| c.prefix).unwrap_or(24);
    let mut env = HashMap::new();
    env.insert("VPC_MAC".to_string(), mac.to_ascii_lowercase());
    env.insert("VPC_ADDR".to_string(), format!("{ip}/{prefix}"));
    run_guest(pve, &rf, GUEST_APPLY, env).await
}
