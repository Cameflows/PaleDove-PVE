use std::collections::HashSet;
use std::future::Future;
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use serde_json::json;

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::pve::types::{parse_pve_metadata, value_to_string, PveApi, PveConfig};
use crate::services::allocation::{
    allocate_private_ip_db, allocate_vmid_db, ensure_nat_network, host_private_ips,
    host_used_vmids, OwnGuestFilter,
};
use crate::services::egress::bump_egress_version;
use crate::services::models::{find_instance_by_id, find_node_by_id, InstanceRow, IpAddressRow, NodeRow};
use crate::services::portmap::bump_portmap_version;
use crate::services::spec::build_primary_net;
use crate::shared::is_nat_type;
use crate::state::AppState;

pub async fn sync_provisioning_network(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
    pve: &dyn PveApi,
) -> Result<(), AppError> {
    if inst.provisioned_at.is_some() || !is_nat_type(&inst.r#type) || inst.private_ip.is_none() {
        return Ok(());
    }
    let rf = inst.pve_ref();
    let remote = pve.get_instance(&rf).await?;
    if remote.status == "Running" {
        return Ok(());
    }
    let primary = build_primary_net(inst, node, ip_addr)?;
    let cur_net0 = remote.config.get("net0").map(value_to_string).unwrap_or_default();
    let cur_ci0 = remote.config.get("ipconfig0").map(value_to_string).unwrap_or_default();
    if cur_net0 == primary.net0
        && primary.ipconfig0.as_deref().is_none_or(|want| cur_ci0 == want)
    {
        return Ok(());
    }
    let (panel_id, _) = parse_pve_metadata(Some(&remote.description));
    if panel_id != Some(inst.id) {
        return Err(AppError::internal(t("task.privateIpRepairUnsafe")));
    }
    let mut set = PveConfig::new();
    set.insert("net0".to_string(), json!(primary.net0));
    if let Some(ci0) = primary.ipconfig0 {
        set.insert("ipconfig0".to_string(), json!(ci0));
    }
    if let Some(ns) = primary.nameserver {
        set.insert("nameserver".to_string(), json!(ns));
    }
    pve.update_config(&rf, set, &[]).await?;
    bump_portmap_version(&state.kv, inst.node_id).await;
    if inst.egress_id.is_some() {
        bump_egress_version(&state.kv, inst.node_id).await;
    }
    Ok(())
}

pub async fn with_provisioning_recovery<F, Fut>(
    state: &AppState,
    inst: &mut InstanceRow,
    node: &mut NodeRow,
    mut start: F,
) -> Result<(), AppError>
where
    F: FnMut(&InstanceRow, &NodeRow) -> Fut,
    Fut: Future<Output = Result<(), AppError>>,
{
    static VMID_RE: OnceLock<Regex> = OnceLock::new();
    static IP_RE: OnceLock<Regex> = OnceLock::new();
    let vmid_re = VMID_RE.get_or_init(|| Regex::new(r"(?i)VMID\s+\d+\s+already exists|already exists").unwrap());
    let ip_re = IP_RE.get_or_init(|| Regex::new(r#"(?i)IP address "([\d.]+)" already"#).unwrap());

    let mut rejected_ips = HashSet::new();
    let mut rejected_vmids = HashSet::new();
    for attempt in 0..=3 {
        match start(inst, node).await {
            Ok(()) => return Ok(()),
            Err(err) => {
                let msg = &err.message;
                let vmid_conflict = vmid_re.is_match(msg);
                let ip_conflict = ip_re
                    .captures(msg)
                    .and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
                if attempt >= 3 || inst.provisioned_at.is_some() || (!vmid_conflict && ip_conflict.is_none()) {
                    return Err(err);
                }
                if let Some(ref ip) = ip_conflict {
                    rejected_ips.insert(ip.clone());
                }
                if vmid_conflict {
                    if let Some(v) = inst.vmid {
                        rejected_vmids.insert(v);
                    }
                }
                let lock_key = format!("node-alloc:{}", inst.node_id);
                let repaired = state
                    .kv
                    .with_app_lock(&lock_key, 60_000, || async {
                        let Some(fresh) = find_instance_by_id(&state.db, inst.id).await? else {
                            return Ok(None);
                        };
                        if fresh.provisioned_at.is_some()
                            || fresh.status == "DELETED"
                            || fresh.node_id != inst.node_id
                        {
                            return Ok(None);
                        }
                        let Some(mut cur_node) = find_node_by_id(&state.db, fresh.node_id).await? else {
                            return Ok(None);
                        };
                        let mut next_ip = fresh.private_ip.clone();
                        let mut next_vmid = fresh.vmid;
                        let mut changed = false;
                        if ip_conflict.is_some() && is_nat_type(&fresh.r#type) {
                            cur_node = ensure_nat_network(state, &cur_node).await?;
                            let mut occ = host_private_ips(
                                state,
                                &cur_node,
                                Some(OwnGuestFilter {
                                    name: &fresh.name,
                                    vmid: fresh.vmid,
                                    mac_address: fresh.mac_address.as_deref(),
                                }),
                            )
                            .await?;
                            for ip in &rejected_ips {
                                occ.insert(ip.clone());
                            }
                            next_ip = Some(allocate_private_ip_db(&state.db, &cur_node, &occ).await?);
                            changed = true;
                        }
                        if vmid_conflict {
                            let mut used = host_used_vmids(state, &cur_node, None, None).await?;
                            for v in &rejected_vmids {
                                used.insert(*v);
                            }
                            next_vmid = Some(allocate_vmid_db(&state.db, cur_node.id, &used, None, None).await?);
                            changed = true;
                        }
                        if !changed {
                            return Ok(None);
                        }
                        let updated_row = state
                            .db
                            .query_one(
                                r#"UPDATE "Instance" SET "privateIp" = $1, "vmid" = $2, "updatedAt" = $3 WHERE "id" = $4 RETURNING *"#,
                                db_params![next_ip, next_vmid, Utc::now(), fresh.id],
                            )
                            .await?;
                        Ok(Some((InstanceRow::from_row(&updated_row), cur_node)))
                    })
                    .await?;
                match repaired {
                    Some((new_inst, new_node)) => {
                        *inst = new_inst;
                        *node = new_node;
                    }
                    None => return Err(err),
                }
            }
        }
    }
    Ok(())
}
