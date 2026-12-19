use std::collections::HashSet;
use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::pve::types::{append_disk_io, value_to_string};
use crate::services::models::{InstanceRow, NodeRow, VolumeRow};
use crate::services::nodes::list_storage_pools;
use crate::services::spec::disk_limits;
use crate::shared::{is_vm_type, iso};
use crate::state::AppState;

const RESERVED_PATHS: &[&str] = &[
    "/", "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/root", "/run", "/sbin",
    "/sys", "/tmp", "/usr", "/var",
];
const MAX_VOLUMES: usize = 8;

pub fn to_volume_json(v: &VolumeRow) -> Value {
    let device = v
        .slot
        .clone()
        .unwrap_or_else(|| format!("data{}", v.id));
    json!({
        "id": v.id,
        "pool": v.pool,
        "name": v.name,
        "size": v.size,
        "path": v.path,
        "device": device,
        "createdAt": iso(v.created_at),
    })
}

fn next_volume_slot(vm: bool, used: &HashSet<String>) -> Result<String, AppError> {
    for i in 0..MAX_VOLUMES {
        let slot = if vm {
            format!("scsi{}", i + 1)
        } else {
            format!("mp{i}")
        };
        if !used.contains(&slot) {
            return Ok(slot);
        }
    }
    Err(AppError::conflict(t_vars(
        "volume.limit",
        &[("limit", &MAX_VOLUMES.to_string())],
    )))
}

pub async fn add_volume(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    pool_name: &str,
    size: i32,
    path_in: Option<&str>,
) -> Result<VolumeRow, AppError> {
    if matches!(
        inst.status.as_str(),
        "CREATING" | "DELETING" | "DELETED" | "MIGRATING" | "REINSTALLING"
    ) {
        return Err(AppError::bad_request(t("volume.notReady")));
    }
    let vm = is_vm_type(&inst.r#type);
    let path = if !vm {
        static PATH_RE: OnceLock<Regex> = OnceLock::new();
        let trimmed = path_in.unwrap_or("").trim().trim_end_matches('/');
        let ok = PATH_RE
            .get_or_init(|| Regex::new(r"^/[A-Za-z0-9._\-/]+$").unwrap())
            .is_match(trimmed);
        if !ok || trimmed.contains("..") || RESERVED_PATHS.contains(&trimmed) {
            return Err(AppError::bad_request(t("volume.badPath")));
        }
        Some(trimmed.to_string())
    } else {
        None
    };

    let pools = list_storage_pools(state, node).await?;
    let pool = pools
        .iter()
        .find(|p| p.name == pool_name)
        .ok_or_else(|| AppError::bad_request(t("pool.notFound")))?;
    if pool.usage != "data" {
        return Err(AppError::bad_request(t("volume.notDataPool")));
    }

    let lock_key = format!("instance-volumes:{}", inst.id);
    state
        .kv
        .with_app_lock(&lock_key, 60_000, || async {
            let existing: Vec<VolumeRow> = state
                .db
                .query_all(
                    r#"SELECT * FROM "Volume" WHERE "instanceId" = $1"#,
                    db_params![inst.id],
                )
                .await?
                .iter()
                .map(VolumeRow::from_row)
                .collect();
            if existing.len() >= MAX_VOLUMES {
                return Err(AppError::conflict(t_vars(
                    "volume.limit",
                    &[("limit", &MAX_VOLUMES.to_string())],
                )));
            }
            if let Some(ref p) = path {
                if existing.iter().any(|v| v.path.as_deref() == Some(p.as_str())) {
                    return Err(AppError::conflict(t_vars("volume.pathTaken", &[("path", p)])));
                }
            }

            let pve = state.pve.get(&node.to_conn()).await;
            let rf = inst.pve_ref();
            let remote = pve.get_instance(&rf).await?;
            let mut used_slots: HashSet<String> = existing
                .iter()
                .filter_map(|v| v.slot.clone())
                .collect();
            for k in remote.config.keys() {
                used_slots.insert(k.clone());
            }
            let slot = next_volume_slot(vm, &used_slots)?;

            let row = state
                .db
                .query_one(
                    r#"INSERT INTO "Volume" ("instanceId", "pool", "name", "slot", "size", "path", "createdAt")
                       VALUES ($1, $2, '', $3, $4, $5, $6)
                       RETURNING *"#,
                    db_params![inst.id, pool_name, slot.clone(), size, path.clone(), Utc::now()],
                )
                .await?;
            let created = VolumeRow::from_row(&row);
            let base_spec = if vm {
                let lim = disk_limits(inst);
                append_disk_io(&format!("{pool_name}:{size}"), Some(&lim))
            } else {
                format!("{pool_name}:{size},mp={}", path.as_deref().unwrap_or("/data"))
            };
            let vol_id = match pve.attach_volume(&rf, &slot, &base_spec).await {
                Ok(v) => v,
                Err(e) => {
                    let _ = state
                        .db
                        .execute(r#"DELETE FROM "Volume" WHERE "id" = $1"#, db_params![created.id])
                        .await;
                    return Err(AppError::from(e));
                }
            };
            let vol_name = if vol_id.is_empty() {
                format!("{pool_name}:{slot}")
            } else {
                vol_id
            };
            let updated = state
                .db
                .query_one(
                    r#"UPDATE "Volume" SET "name" = $1, "slot" = $2 WHERE "id" = $3 RETURNING *"#,
                    db_params![vol_name, slot, created.id],
                )
                .await?;
            Ok(VolumeRow::from_row(&updated))
        })
        .await
}

pub async fn remove_volume(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    volume_id: i32,
) -> Result<(), AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Volume" WHERE "id" = $1 AND "instanceId" = $2"#,
            db_params![volume_id, inst.id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("volume.notFound")))?;
    let vol = VolumeRow::from_row(&row);
    if !matches!(inst.status.as_str(), "DELETED" | "DELETING") {
        let pve = state.pve.get(&node.to_conn()).await;
        let rf = inst.pve_ref();
        let slot = match vol.slot.clone() {
            Some(s) => Some(s),
            None => pve.get_instance(&rf).await.ok().and_then(|remote| {
                remote
                    .config
                    .into_iter()
                    .find(|(_, v)| value_to_string(v).contains(&vol.name))
                    .map(|(k, _)| k)
            }),
        };
        if let Some(slot) = slot {
            if let Err(e) = pve.detach_volume(&rf, &slot, true).await {
                if !e.is_not_found() {
                    return Err(AppError::from(e));
                }
            }
        }
    }
    state
        .db
        .execute(r#"DELETE FROM "Volume" WHERE "id" = $1"#, db_params![vol.id])
        .await?;
    Ok(())
}

pub async fn delete_instance_volumes(state: &AppState, instance_id: i32) -> Result<(), AppError> {
    state
        .db
        .execute(
            r#"DELETE FROM "Volume" WHERE "instanceId" = $1"#,
            db_params![instance_id],
        )
        .await?;
    Ok(())
}
