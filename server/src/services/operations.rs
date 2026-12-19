use std::collections::HashMap;
use std::sync::Arc;

use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{run_with_locale, t, t_for, t_vars, t_vars_for, Locale};
use crate::pve::types::{
    build_pve_description, detect_qemu_root_key, replace_disk_io, value_to_string, PveApi,
    PveConfig,
};
use crate::services::allocation::{allocate_vmid_db, host_used_vmids};
use crate::services::billing::{refund_on_delete_tx, refund_unprovisioned_tx};
use crate::services::egress::bump_egress_version;
use crate::services::gateway::sync_sites_safe;
use crate::services::invoices::cancel_instance_pending_invoices_tx;
use crate::services::mailer::send_business_notice;
use crate::services::migration::migrate_instance;
use crate::services::models::{
    find_image_by_id, find_instance_by_id, find_node_by_id, find_user_by_id, ImageRow, InstanceRow,
    IpAddressRow, NodeRow, PortMappingRow, SnapshotRow, TaskRow, VolumeRow,
};
use crate::services::node_ops::{repair_network, sync_baseline};
use crate::services::node_switch::run_switch;
use crate::services::portmap::{bump_portmap_version, reconcile_port_mappings};
use crate::services::provisioning_network::{sync_provisioning_network, with_provisioning_recovery};
use crate::services::spec::{
    build_create_request, build_ipv6_net, build_limits_config, build_primary_net, disk_limits,
    is_volume_slot, onboot_value, split_pve_config, CloudInitVars,
};
use crate::services::volumes::delete_instance_volumes;
use crate::services::vpc::reapply_vpc_guest;
use crate::shared::{is_nat_type, is_vm_type, iso, money_str, DELETE_REFUND_MODES};
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct FullInstance {
    pub inst: InstanceRow,
    pub node: NodeRow,
    pub image: Option<ImageRow>,
    pub ip_address: Option<IpAddressRow>,
    pub port_mappings: Vec<PortMappingRow>,
}

/// 尽力同步系统内主机名；实例记录保存成功后不等待宿主机。
pub fn sync_instance_hostname(
    state: AppState,
    inst: InstanceRow,
    node: NodeRow,
    hostname: Option<String>,
) {
    let Some(hostname) = hostname else { return };
    if hostname.is_empty() || hostname == inst.hostname {
        return;
    }
    tokio::spawn(async move {
        let pve = state.pve.get(&node.to_conn()).await;
        let rf = inst.pve_ref();
        let desc = build_pve_description(inst.id, &inst.name, &hostname);
        let mut set = PveConfig::new();
        set.insert("description".to_string(), json!(desc));
        if !is_vm_type(&inst.r#type) {
            set.insert("hostname".to_string(), json!(hostname));
        }
        let _ = pve.update_config(&rf, set, &[]).await;
        if inst.status == "RUNNING" {
            let mut env = HashMap::new();
            env.insert("H".to_string(), hostname);
            let cmd = vec![
                "sh".to_string(),
                "-c".to_string(),
                r#"hostname "$H" 2>/dev/null; echo "$H" > /etc/hostname"#.to_string(),
            ];
            let _ = pve.exec(&rf, &cmd, Some(&env), 15).await;
        }
    });
}

pub async fn load_full_instance(state: &AppState, id: i32) -> Result<FullInstance, AppError> {
    let inst = find_instance_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let node = find_node_by_id(&state.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let image = match inst.image_id {
        Some(iid) => find_image_by_id(&state.db, iid).await?,
        None => None,
    };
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
    Ok(FullInstance {
        inst,
        node,
        image,
        ip_address,
        port_mappings,
    })
}

async fn is_running(pve: &dyn PveApi, inst: &InstanceRow) -> Result<bool, AppError> {
    let st = pve.get_instance_state(&inst.pve_ref()).await?;
    Ok(st.status == "Running")
}

async fn ensure_stopped(pve: &dyn PveApi, inst: &InstanceRow, force: bool) -> Result<(), AppError> {
    if is_running(pve, inst).await? {
        pve.set_state(&inst.pve_ref(), "stop", force, if force { 30 } else { 60 })
            .await?;
    }
    Ok(())
}

async fn ensure_started(pve: &dyn PveApi, inst: &InstanceRow) -> Result<(), AppError> {
    if !is_running(pve, inst).await? {
        pve.set_state(&inst.pve_ref(), "start", false, 30).await?;
    }
    Ok(())
}

/// 由 PVE 实际状态回填数据库中的电源状态
pub async fn refresh_power_status(state: &AppState, inst: &InstanceRow, node: &NodeRow) {
    let pve = state.pve.get(&node.to_conn()).await;
    if let Ok(running) = is_running(pve.as_ref(), inst).await {
        if matches!(inst.status.as_str(), "RUNNING" | "STOPPED" | "ERROR") {
            let next = if running { "RUNNING" } else { "STOPPED" };
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![next, Utc::now(), inst.id],
                )
                .await;
        }
    }
}

fn cloud_init_vars(inst: &InstanceRow, payload: &Value, password: String) -> CloudInitVars {
    let ssh_keys = payload
        .get("sshKeys")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    CloudInitVars {
        hostname: inst.hostname.clone(),
        password,
        ssh_keys,
    }
}

fn payload_password(
    state: &AppState,
    inst: &InstanceRow,
    payload: &Value,
) -> Result<String, AppError> {
    if let Some(enc) = payload.get("password").and_then(|v| v.as_str()) {
        return state.crypto.decrypt(enc).map_err(AppError::internal);
    }
    if let Some(ref enc) = inst.root_password {
        return state.crypto.decrypt(enc).map_err(AppError::internal);
    }
    Err(AppError::internal(t("task.noPassword")))
}

async fn ensure_vmid_assigned(
    state: &AppState,
    inst: &mut InstanceRow,
    node: &NodeRow,
) -> Result<i32, AppError> {
    if let Some(v) = inst.vmid {
        return Ok(v);
    }
    let host_vmids = host_used_vmids(state, node, None, None).await?;
    let vmid = allocate_vmid_db(&state.db, node.id, &host_vmids, None, None).await?;
    state
        .db
        .execute(
            r#"UPDATE "Instance" SET "vmid" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![vmid, Utc::now(), inst.id],
        )
        .await?;
    inst.vmid = Some(vmid);
    Ok(vmid)
}

async fn handle_task(
    state: &AppState,
    task: &TaskRow,
    full: &mut FullInstance,
    pve: &Arc<dyn PveApi>,
    payload: &Value,
) -> Result<(), AppError> {
    match task.r#type.as_str() {
        "CREATE" => {
            let image = full
                .image
                .clone()
                .ok_or_else(|| AppError::internal(t("task.noImage")))?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'CREATING', "lastError" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
            ensure_vmid_assigned(state, &mut full.inst, &full.node).await?;
            let pw = payload_password(state, &full.inst, payload)?;
            let ip_opt = full.ip_address.clone();
            let pve_c = pve.clone();
            let payload_c = payload.clone();
            with_provisioning_recovery(state, &mut full.inst, &mut full.node, |inst, node| {
                let pve_c = pve_c.clone();
                let image = image.clone();
                let ip_opt = ip_opt.clone();
                let pw = pw.clone();
                let payload_c = payload_c.clone();
                let inst_c = inst.clone();
                let node_c = node.clone();
                async move {
                    let rf = inst_c.pve_ref();
                    if !pve_c.instance_exists(&rf).await? {
                        let req = build_create_request(
                            &inst_c,
                            &node_c,
                            &image,
                            ip_opt.as_ref(),
                            cloud_init_vars(&inst_c, &payload_c, pw),
                        )?;
                        pve_c.create_instance(req).await?;
                    } else {
                        sync_provisioning_network(
                            state,
                            &inst_c,
                            &node_c,
                            ip_opt.as_ref(),
                            pve_c.as_ref(),
                        )
                        .await?;
                        ensure_started(pve_c.as_ref(), &inst_c).await?;
                    }
                    Ok(())
                }
            })
            .await?;
            reconcile_port_mappings(state, &full.inst).await;
            let now = Utc::now();
            let prov = full.inst.provisioned_at.unwrap_or(now);
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'RUNNING', "provisionedAt" = $1, "lastError" = NULL, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![prov, now, full.inst.id],
                )
                .await?;
            sync_sites_safe(state, full.inst.node_id).await;
        }

        "START" => {
            let ip_opt = full.ip_address.clone();
            let pve_c = pve.clone();
            with_provisioning_recovery(state, &mut full.inst, &mut full.node, |inst, node| {
                let pve_c = pve_c.clone();
                let ip_opt = ip_opt.clone();
                let inst_c = inst.clone();
                let node_c = node.clone();
                async move {
                    sync_provisioning_network(
                        state,
                        &inst_c,
                        &node_c,
                        ip_opt.as_ref(),
                        pve_c.as_ref(),
                    )
                    .await?;
                    ensure_started(pve_c.as_ref(), &inst_c).await?;
                    Ok(())
                }
            })
            .await?;
            let now = Utc::now();
            let prov = full.inst.provisioned_at.unwrap_or(now);
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'RUNNING', "provisionedAt" = $1, "lastError" = NULL, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![prov, now, full.inst.id],
                )
                .await?;
            crate::services::protection::bump_node_version(&state.db, full.inst.node_id).await;
        }

        "STOP" => {
            if is_running(pve.as_ref(), &full.inst).await? {
                pve.set_state(&full.inst.pve_ref(), "stop", false, 90)
                    .await?;
            }
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'STOPPED', "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
        }

        "FORCE_STOP" => {
            ensure_stopped(pve.as_ref(), &full.inst, true).await?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'STOPPED', "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
        }

        "RESTART" => {
            let rf = full.inst.pve_ref();
            if is_running(pve.as_ref(), &full.inst).await? {
                if pve.set_state(&rf, "restart", false, 90).await.is_err() {
                    pve.set_state(&rf, "restart", true, 30).await?;
                }
            } else {
                pve.set_state(&rf, "start", false, 30).await?;
            }
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'RUNNING', "lastError" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
        }

        "REINSTALL" => {
            let image_id = payload
                .get("imageId")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i32;
            let image = find_image_by_id(&state.db, image_id)
                .await?
                .ok_or_else(|| AppError::not_found(t("image.notAvailable")))?;
            let password = payload_password(state, &full.inst, payload)?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'REINSTALLING', "lastError" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
            ensure_vmid_assigned(state, &mut full.inst, &full.node).await?;
            let rf = full.inst.pve_ref();

            if pve.instance_exists(&rf).await? {
                ensure_stopped(pve.as_ref(), &full.inst, true).await?;
                for snap in pve.list_snapshots(&rf).await? {
                    let _ = pve.delete_snapshot(&rf, &snap).await;
                }
            }
            state
                .db
                .execute(
                    r#"DELETE FROM "Snapshot" WHERE "instanceId" = $1"#,
                    db_params![full.inst.id],
                )
                .await?;

            let volumes: Vec<VolumeRow> = state
                .db
                .query_all(
                    r#"SELECT * FROM "Volume" WHERE "instanceId" = $1 ORDER BY "id" ASC"#,
                    db_params![full.inst.id],
                )
                .await?
                .iter()
                .map(VolumeRow::from_row)
                .collect();
            let mut preserve_slots = Vec::new();
            let mut preserved_specs = Vec::new();
            if !volumes.is_empty() && pve.instance_exists(&rf).await? {
                let remote = pve.get_instance(&rf).await?;
                for vol in &volumes {
                    if let Some(ref slot) = vol.slot {
                        if let Some(val) = remote.config.get(slot) {
                            preserve_slots.push(slot.clone());
                            preserved_specs.push((slot.clone(), value_to_string(val)));
                        }
                    }
                }
            }

            if let Some(rename) = payload.get("rename").and_then(|v| v.as_str()) {
                if !rename.is_empty() && rename != full.inst.name {
                    state
                        .db
                        .execute(
                            r#"UPDATE "Instance" SET "name" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                            db_params![rename, Utc::now(), full.inst.id],
                        )
                        .await?;
                    full.inst.name = rename.to_string();
                }
            }

            if pve.instance_exists(&rf).await? {
                pve.delete_instance(&rf, true, &preserve_slots).await?;
            }
            crate::services::protection::clear_instance_protection(&state.db, full.inst.id).await;
            full.inst.protection_state = Default::default();
            full.inst.protection_runtime = None;

            let mut req = build_create_request(
                &full.inst,
                &full.node,
                &image,
                full.ip_address.as_ref(),
                cloud_init_vars(&full.inst, payload, password.clone()),
            )?;
            req.start = preserved_specs.is_empty();
            pve.create_instance(req).await?;
            if !preserved_specs.is_empty() {
                let mut reattach = PveConfig::new();
                for (slot, spec) in preserved_specs {
                    reattach.insert(slot, json!(spec));
                }
                let new_rf = full.inst.pve_ref();
                pve.update_config(&new_rf, reattach, &[]).await?;
                pve.set_state(&new_rf, "start", false, 30).await?;
            }

            reconcile_port_mappings(state, &full.inst).await;
            let now = Utc::now();
            let pw_enc = state.crypto.encrypt(&password).map_err(AppError::internal)?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance"
                       SET "status" = 'RUNNING', "imageId" = $1, "rootPassword" = $2,
                           "suspendReason" = NULL, "suspendNote" = NULL,
                           "lastReinstallAt" = $3, "updatedAt" = $4
                       WHERE "id" = $5"#,
                    db_params![image.id, pw_enc, now, now, full.inst.id],
                )
                .await?;
            crate::services::protection::bump_node_version(&state.db, full.inst.node_id).await;
        }

        "RENAME" => {
            if let Some(new_name) = payload.get("name").and_then(|v| v.as_str()) {
                if !new_name.is_empty() && new_name != full.inst.name {
                    let rf = full.inst.pve_ref();
                    if pve.instance_exists(&rf).await? {
                        let desc = build_pve_description(full.inst.id, new_name, &full.inst.hostname);
                        let mut set = PveConfig::new();
                        set.insert("description".to_string(), json!(desc));
                        if is_vm_type(&full.inst.r#type) {
                            set.insert("name".to_string(), json!(new_name));
                        }
                        pve.update_config(&rf, set, &[]).await?;
                    }
                    state
                        .db
                        .execute(
                            r#"UPDATE "Instance" SET "name" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                            db_params![new_name, Utc::now(), full.inst.id],
                        )
                        .await?;
                    full.inst.name = new_name.to_string();
                    crate::services::protection::bump_node_version(&state.db, full.inst.node_id).await;
                }
            }
        }

        "RESET_PASSWORD" => {
            let password = payload_password(state, &full.inst, payload)?;
            let rf = full.inst.pve_ref();
            if !is_running(pve.as_ref(), &full.inst).await? {
                return Err(AppError::internal(t("task.notRunningPassword")));
            }
            pve.set_user_password(&rf, "root", &password).await?;
            if is_vm_type(&full.inst.r#type) {
                let mut set = PveConfig::new();
                set.insert("cipassword".to_string(), json!(password));
                let _ = pve.update_config(&rf, set, &[]).await;
            }
            let pw_enc = state.crypto.encrypt(&password).map_err(AppError::internal)?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "rootPassword" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![pw_enc, Utc::now(), full.inst.id],
                )
                .await?;
        }

        "SNAPSHOT_CREATE" => {
            let name = payload
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let desc = payload
                .get("description")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            pve.create_snapshot(&full.inst.pve_ref(), &name, desc).await?;
            let exists = state
                .db
                .query_opt(
                    r#"SELECT "id" FROM "Snapshot" WHERE "instanceId" = $1 AND "name" = $2"#,
                    db_params![full.inst.id, name.clone()],
                )
                .await?;
            if exists.is_none() {
                state
                    .db
                    .execute(
                        r#"INSERT INTO "Snapshot" ("instanceId", "name", "description", "createdAt")
                           VALUES ($1, $2, $3, $4)"#,
                        db_params![full.inst.id, name, desc.map(ToString::to_string), Utc::now()],
                    )
                    .await?;
            }
        }

        "SNAPSHOT_RESTORE" => {
            let snap_id = payload
                .get("snapshotId")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i32;
            let row = state
                .db
                .query_one(
                    r#"SELECT * FROM "Snapshot" WHERE "id" = $1"#,
                    db_params![snap_id],
                )
                .await?;
            let snap = SnapshotRow::from_row(&row);
            let rf = full.inst.pve_ref();
            let was_running = is_running(pve.as_ref(), &full.inst).await?;
            if was_running {
                pve.set_state(&rf, "stop", true, 30).await?;
            }
            pve.restore_snapshot(&rf, &snap.name).await?;
            // Re-apply current panel limits/network config after snapshot rollback
            {
                let fresh = load_full_instance(state, full.inst.id).await?;
                let agent_managed = fresh.node.agent_manages_protection();
                for attempt in 0..3 {
                    let remote = pve.get_instance(&rf).await?;
                    let (mut set, del) = split_pve_config(build_limits_config(&fresh.inst));
                    if let Some(digest) = remote.config.get("digest") {
                        set.insert("digest".into(), digest.clone());
                    }
                    if let Ok(primary) = build_primary_net(&fresh.inst, &fresh.node, fresh.ip_address.as_ref()) {
                        let net0 = if agent_managed {
                            let rate = crate::services::spec::resolve_agent_nic_rate(
                                &fresh.inst,
                                remote.config.get("net0").and_then(Value::as_str),
                                false,
                                None,
                            );
                            crate::services::spec::replace_nic_rate(&primary.net0, rate)
                        } else {
                            primary.net0
                        };
                        set.insert("net0".to_string(), json!(net0));
                        if let Some(ip0) = primary.ipconfig0 {
                            set.insert("ipconfig0".to_string(), json!(ip0));
                        }
                    }
                    if let Some(v6) = build_ipv6_net(&fresh.inst, &fresh.node) {
                        let net1 = if agent_managed {
                            let rate = crate::services::spec::resolve_agent_nic_rate(
                                &fresh.inst,
                                remote.config.get("net1").and_then(Value::as_str),
                                false,
                                None,
                            );
                            crate::services::spec::replace_nic_rate(&v6.net1, rate)
                        } else {
                            v6.net1
                        };
                        set.insert("net1".to_string(), json!(net1));
                        if let Some(ip1) = v6.ipconfig1 {
                            set.insert("ipconfig1".to_string(), json!(ip1));
                        }
                    }
                    if agent_managed {
                        if let Some(live_cpu) = crate::services::spec::extract_live_cpulimit(&remote.config) {
                            let base_cpu = crate::services::spec::cpu_limit_value(fresh.inst.cpu, fresh.inst.cpu_allowance);
                            if live_cpu > 0.0 && (base_cpu == 0.0 || live_cpu + 1e-6 < base_cpu) {
                                set.remove("cpulimit");
                            }
                        }
                    }
                    match pve.update_config(&rf, set, &del).await {
                        Ok(()) => break,
                        Err(e) if crate::services::spec::is_digest_conflict(&e) && attempt < 2 => continue,
                        Err(e) => return Err(AppError::from(e)),
                    }
                }
                crate::services::protection::bump_node_version(&state.db, fresh.inst.node_id).await;
            }
            if was_running {
                pve.set_state(&rf, "start", false, 30).await?;
            }
            let st = if was_running { "RUNNING" } else { "STOPPED" };
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![st, Utc::now(), full.inst.id],
                )
                .await?;
        }

        "SNAPSHOT_DELETE" => {
            let snap_id = payload
                .get("snapshotId")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i32;
            let Some(row) = state
                .db
                .query_opt(
                    r#"SELECT * FROM "Snapshot" WHERE "id" = $1"#,
                    db_params![snap_id],
                )
                .await?
            else {
                return Ok(());
            };
            let snap = SnapshotRow::from_row(&row);
            if let Err(e) = pve.delete_snapshot(&full.inst.pve_ref(), &snap.name).await {
                if !e.is_not_found() {
                    return Err(AppError::from(e));
                }
            }
            state
                .db
                .execute(
                    r#"DELETE FROM "Snapshot" WHERE "id" = $1"#,
                    db_params![snap.id],
                )
                .await?;
        }

        "SUSPEND" => {
            let reason = payload
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("ADMIN");
            let note = payload
                .get("note")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            ensure_stopped(pve.as_ref(), &full.inst, true).await?;
            let mut set = PveConfig::new();
            set.insert("onboot".to_string(), json!(0));
            pve.update_config(&full.inst.pve_ref(), set, &[]).await?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'SUSPENDED', "suspendReason" = $1, "suspendNote" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                    db_params![reason, note.map(ToString::to_string), Utc::now(), full.inst.id],
                )
                .await?;
            sync_sites_safe(state, full.inst.node_id).await;
        }

        "UNSUSPEND" => {
            let fresh = find_instance_by_id(&state.db, full.inst.id)
                .await?
                .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
            if fresh.status != "SUSPENDED" {
                return Ok(());
            }
            if fresh.expires_at < Utc::now() {
                return Err(AppError::internal(t("task.stillExpired")));
            }
            let mut set = PveConfig::new();
            set.insert(
                "onboot".to_string(),
                json!(onboot_value("RUNNING", fresh.boot.as_ref())),
            );
            pve.update_config(&full.inst.pve_ref(), set, &[]).await?;
            ensure_started(pve.as_ref(), &full.inst).await?;
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'RUNNING', "suspendReason" = NULL, "suspendNote" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
            sync_sites_safe(state, full.inst.node_id).await;
        }

        "APPLY_LIMITS" => {
            let fresh = load_full_instance(state, full.inst.id).await?;
            let rf = fresh.inst.pve_ref();
            let agent_managed = fresh.node.agent_manages_protection();
            let cpu_only = payload.get("cpuOnly") == Some(&Value::Bool(true));
            let cpu_changed = payload
                .get("cpuChanged")
                .and_then(Value::as_bool)
                .unwrap_or(cpu_only);
            let net_changed = payload
                .get("netChanged")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let old_cpu_limit = payload.get("oldCpuLimit").and_then(Value::as_f64);
            let old_net_rate = payload.get("oldNetRate").and_then(Value::as_f64);

            let mut root_key_out = String::new();
            for attempt in 0..3 {
                let remote = pve.get_instance(&rf).await?;
                crate::services::spec::verify_pve_guest(&fresh.inst, &remote)?;
                let (mut set, del) = split_pve_config(build_limits_config(&fresh.inst));
                if agent_managed {
                    match crate::services::spec::resolve_agent_cpulimit(
                        &fresh.inst,
                        &remote.config,
                        cpu_changed,
                        old_cpu_limit,
                    ) {
                        Some(v) => {
                            if v == 0.0 {
                                set.insert("cpulimit".into(), json!(0));
                            } else {
                                set.insert("cpulimit".into(), json!(v));
                            }
                        }
                        None => {
                            set.remove("cpulimit");
                        }
                    }
                }
                if let Some(digest) = remote.config.get("digest") {
                    set.insert("digest".into(), digest.clone());
                }
                if cpu_only {
                    let cores = payload.get("updateCores") == Some(&Value::Bool(true));
                    set.retain(|key, _| {
                        matches!(key.as_str(), "cpulimit" | "cpuunits" | "digest")
                            || (cores && key == "cores")
                    });
                    let has_changes = set.keys().any(|k| k != "digest");
                    if has_changes {
                        match pve.update_config(&rf, set, &[]).await {
                            Ok(()) => {}
                            Err(e) if crate::services::spec::is_digest_conflict(&e) && attempt < 2 => continue,
                            Err(e) => return Err(AppError::from(e)),
                        }
                    }
                    crate::services::protection::bump_node_version(&state.db, fresh.inst.node_id).await;
                    return Ok(());
                }
                let primary = build_primary_net(&fresh.inst, &fresh.node, fresh.ip_address.as_ref())?;
                if agent_managed {
                    let cur_net0 = remote.config.get("net0").map(value_to_string);
                    let need_net0 = net_changed
                        || cur_net0.as_deref().map(crate::services::spec::strip_nic_rate)
                            != Some(crate::services::spec::strip_nic_rate(&primary.net0));
                    if need_net0 {
                        let rate = crate::services::spec::resolve_agent_nic_rate(
                            &fresh.inst,
                            cur_net0.as_deref(),
                            net_changed,
                            old_net_rate,
                        );
                        set.insert(
                            "net0".to_string(),
                            json!(crate::services::spec::replace_nic_rate(&primary.net0, rate)),
                        );
                    }
                } else {
                    set.insert("net0".to_string(), json!(primary.net0));
                }
                if let Some(ip0) = primary.ipconfig0 {
                    set.insert("ipconfig0".to_string(), json!(ip0));
                }
                if let Some(v6) = build_ipv6_net(&fresh.inst, &fresh.node) {
                    if agent_managed {
                        let cur_net1 = remote.config.get("net1").map(value_to_string);
                        let need_net1 = net_changed
                            || cur_net1.as_deref().map(crate::services::spec::strip_nic_rate)
                                != Some(crate::services::spec::strip_nic_rate(&v6.net1));
                        if need_net1 {
                            let rate = crate::services::spec::resolve_agent_nic_rate(
                                &fresh.inst,
                                cur_net1.as_deref(),
                                net_changed,
                                old_net_rate,
                            );
                            set.insert(
                                "net1".to_string(),
                                json!(crate::services::spec::replace_nic_rate(&v6.net1, rate)),
                            );
                        }
                    } else {
                        set.insert("net1".to_string(), json!(v6.net1));
                    }
                    if let Some(ip1) = v6.ipconfig1 {
                        set.insert("ipconfig1".to_string(), json!(ip1));
                    }
                }
                if !fresh.node.dns_servers.trim().is_empty() {
                    set.insert("nameserver".to_string(), json!(fresh.node.dns_servers.trim()));
                }
                let vm = is_vm_type(&fresh.inst.r#type);
                let root_key = if vm {
                    detect_qemu_root_key(&remote.config)
                } else {
                    "rootfs".to_string()
                };
                root_key_out = root_key.clone();
                if vm {
                    let io = disk_limits(&fresh.inst);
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
            pve.resize_disk(&rf, &root_key_out, fresh.inst.disk).await?;
            if is_nat_type(&fresh.inst.r#type) {
                reconcile_port_mappings(state, &fresh.inst).await;
            }
            crate::services::protection::bump_node_version(&state.db, fresh.inst.node_id).await;
        }

        "DELETE" => {
            let cur = find_instance_by_id(&state.db, full.inst.id)
                .await?
                .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
            if cur.status == "DELETED" {
                return Ok(());
            }
            state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'DELETING', "updatedAt" = $1 WHERE "id" = $2"#,
                    db_params![Utc::now(), full.inst.id],
                )
                .await?;
            let rf = full.inst.pve_ref();
            match pve.instance_exists(&rf).await {
                Ok(true) => {
                    ensure_stopped(pve.as_ref(), &full.inst, true).await?;
                    if let Err(e) = pve.delete_instance(&rf, true, &[]).await {
                        if !e.is_not_found() {
                            return Err(AppError::from(e));
                        }
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    if !e.is_not_found() {
                        return Err(AppError::from(e));
                    }
                }
            }
            delete_instance_volumes(state, full.inst.id).await?;
            let had_sites = state
                .db
                .query_one(
                    r#"SELECT COUNT(*) AS "cnt" FROM "SiteBinding" WHERE "instanceId" = $1"#,
                    db_params![full.inst.id],
                )
                .await?
                .i64("cnt")
                > 0;
            let had_ports = state
                .db
                .query_one(
                    r#"SELECT COUNT(*) AS "cnt" FROM "PortMapping" WHERE "instanceId" = $1"#,
                    db_params![full.inst.id],
                )
                .await?
                .i64("cnt")
                > 0;
            let requested = payload.get("refundMode").and_then(|v| v.as_str());
            let mode = requested.filter(|m| DELETE_REFUND_MODES.contains(m));
            let allow_unprov = payload.get("refund").and_then(|v| v.as_bool()) != Some(false);
            let mut refunded = Decimal::ZERO;
            let now = Utc::now();

            let mut tx = state.db.begin().await?;
            tx.execute(
                r#"DELETE FROM "PortMapping" WHERE "instanceId" = $1"#,
                db_params![full.inst.id],
            )
            .await?;
            tx.execute(
                r#"DELETE FROM "SiteBinding" WHERE "instanceId" = $1"#,
                db_params![full.inst.id],
            )
            .await?;
            tx.execute(
                r#"DELETE FROM "Snapshot" WHERE "instanceId" = $1"#,
                db_params![full.inst.id],
            )
            .await?;
            tx.execute(
                r#"UPDATE "MarketListing" SET "status" = 'REMOVED', "endReason" = 'instance deleted', "updatedAt" = $1
                   WHERE "instanceId" = $2 AND "status" = 'ACTIVE'"#,
                db_params![now, full.inst.id],
            )
            .await?;
            cancel_instance_pending_invoices_tx(&mut tx, full.inst.id).await?;
            tx.execute(
                r#"UPDATE "IpAddress" SET "instanceId" = NULL WHERE "instanceId" = $1"#,
                db_params![full.inst.id],
            )
            .await?;
            if let Some(m) = mode {
                refunded = refund_on_delete_tx(&mut tx, &full.inst, m).await?;
            } else if allow_unprov {
                let _ = refund_unprovisioned_tx(&mut tx, &full.inst).await?;
            }
            tx.execute(
                r#"UPDATE "Instance"
                   SET "status" = 'DELETED', "deletedAt" = $1, "vmid" = NULL, "privateIp" = NULL,
                       "publicIpv6" = NULL, "ipv6Prefixes" = NULL, "sshPort" = NULL, "rootPassword" = NULL,
                       "vpcId" = NULL, "vpcIp" = NULL, "updatedAt" = $2
                   WHERE "id" = $3"#,
                db_params![now, now, full.inst.id],
            )
            .await?;
            tx.commit().await?;

            if had_ports {
                bump_portmap_version(&state.kv, full.inst.node_id).await;
            }
            if had_sites {
                sync_sites_safe(state, full.inst.node_id).await;
            }
            if full.inst.egress_id.is_some() {
                bump_egress_version(&state.kv, full.inst.node_id).await;
            }
            crate::services::protection::clear_instance_protection(&state.db, full.inst.id).await;
            crate::services::protection::bump_node_version(&state.db, full.inst.node_id).await;
            state.kv.invalidate_cache(&["catalog"]).await;
            if mode.is_some() {
                let note = payload.get("note").and_then(|v| v.as_str()).unwrap_or("");
                notify_admin_delete(state, &full.inst, note, refunded).await;
            }
        }

        "MIGRATE" => {
            let target_id = payload
                .get("targetNodeId")
                .and_then(|v| v.as_i64())
                .unwrap_or(0) as i32;
            migrate_instance(state, full.inst.id, target_id, pve.as_ref()).await?;
        }

        "SYNC_BASELINE" => {
            sync_baseline(
                state,
                &full.inst,
                &full.node,
                full.ip_address.as_ref(),
                pve.as_ref(),
            )
            .await?;
        }

        "REPAIR_NETWORK" => {
            let restart = payload.get("restart").and_then(|v| v.as_bool()) == Some(true);
            repair_network(
                state,
                &full.inst,
                &full.node,
                full.ip_address.as_ref(),
                pve.as_ref(),
                restart,
            )
            .await?;
        }

        "SWITCH_NODE" => {
            let pw = payload_password(state, &full.inst, payload)?;
            run_switch(state, full.inst.id, payload, pve.as_ref(), &pw).await?;
        }

        other => {
            return Err(AppError::internal(format!("Unknown task type: {other}")));
        }
    }
    Ok(())
}

async fn on_failure(state: &AppState, task: &TaskRow, full: &FullInstance, message: &str) {
    let now = Utc::now();
    match task.r#type.as_str() {
        "CREATE" | "REINSTALL" => {
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![message, now, full.inst.id],
                )
                .await;
        }
        "DELETE" => {
            let msg = t_vars("task.deleteFailed", &[("message", message)]);
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![msg, now, full.inst.id],
                )
                .await;
        }
        "MIGRATE" | "SWITCH_NODE" => {
            let cur_st = find_instance_by_id(&state.db, full.inst.id)
                .await
                .ok()
                .flatten()
                .map(|i| i.status);
            if cur_st.as_deref() == Some("MIGRATING") {
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                        db_params![message, now, full.inst.id],
                    )
                    .await;
            } else {
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Instance" SET "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                        db_params![message, now, full.inst.id],
                    )
                    .await;
            }
        }
        _ => {
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Instance" SET "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![message, now, full.inst.id],
                )
                .await;
            refresh_power_status(state, &full.inst, &full.node).await;
        }
    }
}

async fn notify_admin_delete(state: &AppState, inst: &InstanceRow, note: &str, refunded: Decimal) {
    let owner_locale = find_user_by_id(&state.db, inst.user_id)
        .await
        .ok()
        .flatten()
        .and_then(|u| u.locale);
    let locale = owner_locale
        .as_deref()
        .and_then(Locale::normalize)
        .unwrap_or(Locale::ZhCn);
    let site = state.settings.site().await;
    let title = t_vars_for(locale, "delete.msgTitle", &[("hostname", &inst.hostname)]);
    let mut lines = vec![t_vars_for(
        locale,
        "delete.msgBody",
        &[("hostname", &inst.hostname)],
    )];
    if !note.is_empty() {
        lines.push(t_vars_for(locale, "delete.msgReason", &[("note", note)]));
    }
    if refunded > Decimal::ZERO {
        let amt = format!("{}{}", site.currency, money_str(refunded));
        lines.push(t_vars_for(locale, "delete.msgRefund", &[("amount", &amt)]));
    } else {
        lines.push(t_for(locale, "delete.msgNoRefund"));
    }
    let _ = state
        .db
        .execute(
            r#"INSERT INTO "Message" ("userId", "title", "content", "createdAt") VALUES ($1, $2, $3, $4)"#,
            db_params![inst.user_id, title, lines.join("\n"), Utc::now()],
        )
        .await;
}

pub async fn run_task(state: &AppState, task_id: i32) {
    let Ok(Some(row)) = state
        .db
        .query_opt(r#"SELECT * FROM "Task" WHERE "id" = $1"#, db_params![task_id])
        .await
    else {
        return;
    };
    let task = TaskRow::from_row(&row);
    if task.status == "SUCCESS" || task.status == "FAILED" {
        return;
    }
    let locale = match task.user_id {
        Some(uid) => find_user_by_id(&state.db, uid)
            .await
            .ok()
            .flatten()
            .and_then(|u| u.locale)
            .as_deref()
            .and_then(Locale::normalize)
            .unwrap_or(Locale::ZhCn),
        None => Locale::ZhCn,
    };
    run_with_locale(locale, false, execute_task(state, task)).await;
}

async fn execute_task(state: &AppState, task: TaskRow) {
    let Some(instance_id) = task.instance_id else {
        let _ = state
            .db
            .execute(
                r#"UPDATE "Task" SET "status" = 'FAILED', "error" = $1, "finishedAt" = $2 WHERE "id" = $3"#,
                db_params![t("task.missingInstance"), Utc::now(), task.id],
            )
            .await;
        return;
    };
    let _ = state
        .db
        .execute(
            r#"UPDATE "Task" SET "status" = 'RUNNING', "startedAt" = $1 WHERE "id" = $2"#,
            db_params![Utc::now(), task.id],
        )
        .await;

    let Ok(mut full) = load_full_instance(state, instance_id).await else {
        let _ = state
            .db
            .execute(
                r#"UPDATE "Task" SET "status" = 'FAILED', "error" = $1, "finishedAt" = $2 WHERE "id" = $3"#,
                db_params![t("instance.notFound"), Utc::now(), task.id],
            )
            .await;
        return;
    };
    let payload = task.payload.clone().unwrap_or_else(|| json!({}));
    let mut sanitized = payload.clone();
    if let Some(m) = sanitized.as_object_mut() {
        m.remove("password");
    }

    let exec_res: Result<(), AppError> = async {
        if full.inst.status == "DELETED" {
            return Err(AppError::internal(t("task.instanceDeleted")));
        }
        let pve = state.pve.get(&full.node.to_conn()).await;
        handle_task(state, &task, &mut full, &pve, &payload).await?;
        if full.inst.vpc_id.is_some()
            && matches!(
                task.r#type.as_str(),
                "CREATE" | "START" | "RESTART" | "REINSTALL" | "UNSUSPEND" | "SNAPSHOT_RESTORE"
            )
        {
            reapply_vpc_guest(state.clone(), full.inst.id);
        }
        Ok(())
    }
    .await;

    match exec_res {
        Ok(()) => {
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Task" SET "status" = 'SUCCESS', "finishedAt" = $1, "payload" = $2 WHERE "id" = $3"#,
                    db_params![Utc::now(), sanitized, task.id],
                )
                .await;
            let event = match (
                task.r#type.as_str(),
                payload.get("reason").and_then(|v| v.as_str()),
            ) {
                ("DELETE", Some("expired")) => Some("released"),
                ("SUSPEND", Some("EXPIRED")) => Some("expired"),
                ("SUSPEND", Some("TRAFFIC")) => Some("traffic"),
                _ => None,
            };
            if let Some(ev) = event {
                let site = state.settings.site().await;
                let release_at = iso(full.inst.expires_at + Duration::days(site.grace_days as i64));
                let dedupe = format!(
                    "{}:{}",
                    full.inst.id,
                    if ev == "traffic" {
                        iso(full.inst.traffic_reset_at)
                    } else {
                        iso(full.inst.expires_at)
                    }
                );
                let st = state.clone();
                let uid = full.inst.user_id;
                let hn = full.inst.hostname.clone();
                tokio::spawn(async move {
                    if let Err(e) = send_business_notice(
                        &st,
                        uid,
                        ev,
                        &[("name", &hn), ("time", &release_at)],
                        &dedupe,
                        7 * 86400,
                    )
                    .await
                    {
                        tracing::error!("instance notification email failed: {}", e.message);
                    }
                });
            }
        }
        Err(err) => {
            let message: String = err.message.chars().take(2000).collect();
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Task" SET "status" = 'FAILED', "error" = $1, "finishedAt" = $2, "payload" = $3 WHERE "id" = $4"#,
                    db_params![message.clone(), Utc::now(), sanitized, task.id],
                )
                .await;
            on_failure(state, &task, &full, &message).await;
        }
    }
}
