//! PVE-native metering. A VPC always occupies net2. Only the managed
//! primary and IPv6 adapters are billable, regardless of the guest total.
use super::models::InstanceRow;
use crate::pve::types::{parse_pve_metadata, PveGuestType, PveInstanceFull};
use crate::{db_params, error::AppError, state::AppState, time::start_of_day_utc};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

// Both sources use one transaction for the counter baseline, cycle totals
// and daily history. The node predicate also fences in-flight old reports.
pub(crate) async fn record(
    tx: &mut crate::db::DbTx<'_>,
    inst: &InstanceRow,
    source: &str,
    baseline: Value,
    [d_rx, d_tx]: [i64; 2],
) -> Result<Option<InstanceRow>, AppError> {
    let id = inst.id;
    let node_id = inst.node_id;
    let today = start_of_day_utc(Utc::now());
    let next_row = tx
        .query_opt(
            r#"UPDATE "Instance"
               SET "trafficCounters" = $1, "trafficIn" = "trafficIn" + $2, "trafficOut" = "trafficOut" + $3, "updatedAt" = $4
               WHERE "id" = $5 AND "nodeId" = $6 AND EXISTS (SELECT 1 FROM "Node" WHERE "id" = $7 AND "trafficSource" = $8)
               RETURNING *"#,
            db_params![baseline, d_rx, d_tx, Utc::now(), id, node_id, node_id, source],
        )
        .await?;
    let Some(next_row) = next_row else {
        return Ok(None);
    };
    if d_rx != 0 || d_tx != 0 {
        tx.execute(
            r#"INSERT INTO "TrafficDaily" ("instanceId", "date", "rx", "tx")
               VALUES ($1, $2, $3, $4)
               ON CONFLICT ("instanceId", "date") DO UPDATE
               SET "rx" = "TrafficDaily"."rx" + EXCLUDED."rx",
                   "tx" = "TrafficDaily"."tx" + EXCLUDED."tx""#,
            db_params![id, today, d_rx, d_tx],
        )
        .await?;
    }

    Ok(Some(InstanceRow::from_row(&next_row)))
}

#[derive(Serialize, Deserialize, Debug)]
struct Baseline {
    source: String,
    node: i32,
    vmid: i32,
    at: i64,
    pid: i64,
    uptime: Option<i64>,
    interfaces: BTreeMap<String, [i64; 2]>,
}

/// Only use the host-side devices assigned to the primary and IPv6 NICs.
pub fn nic_totals(inst: &InstanceRow, s: &crate::pve::types::PveInstanceState) -> Option<[i64; 2]> {
    let vmid = inst.vmid?;
    let prefix = if crate::shared::is_vm_type(&inst.r#type) {
        "tap"
    } else {
        "veth"
    };
    let nics = s.nic_bytes.as_ref()?;
    let mut total = *nics.get(&format!("{prefix}{vmid}i0"))?;
    if let Some(v6) = nics.get(&format!("{prefix}{vmid}i1")) {
        for i in 0..2 {
            total[i] = total[i].saturating_add(v6[i]);
        }
    }
    Some(total)
}

impl Baseline {
    fn sample(inst: &InstanceRow, r: &PveInstanceFull, now: i64) -> Option<Self> {
        let s = r.state.as_ref()?;
        let rf = inst.pve_ref();
        let (owner, name) = parse_pve_metadata(Some(&r.description));
        if r.template
            || rf.vmid != Some(r.vmid)
            || rf.guest_type != Some(r.guest_type)
            || owner != Some(inst.id)
            || name.as_deref() != Some(inst.name.as_str())
            || !r.config.contains_key("net0")
            || s.status != "Running"
        {
            return None;
        }
        let mut interfaces = BTreeMap::new();
        let prefix = if r.guest_type == PveGuestType::Qemu {
            "tap"
        } else {
            "veth"
        };
        let nics = s.nic_bytes.as_ref()?;
        for i in [0, 1] {
            let slot = format!("net{i}");
            if !r.config.contains_key(&slot) {
                continue;
            }
            // Kernel tap/veth names are scoped to this VMID. Never sum
            // other interfaces or subtract a missing VPC from a total.
            let name = format!("{prefix}{}i{i}", r.vmid);
            let bytes = nics.get(&name)?;
            if bytes.iter().any(|v| *v < 0) {
                return None;
            }
            interfaces.insert(name, *bytes);
        }
        Some(Self {
            source: "pve-nics-v1".into(),
            node: inst.node_id,
            vmid: r.vmid,
            at: now,
            pid: s.pid,
            uptime: s.uptime,
            interfaces,
        })
    }

    fn delta(&self, prev: Option<&Self>) -> ([i64; 2], [Option<f64>; 2]) {
        let Some(p) = prev.filter(|p| {
            p.source == self.source
                && p.vmid == self.vmid
                && p.node == self.node
                && self.at > p.at
                && self.pid == p.pid
                && self.uptime >= p.uptime
        }) else {
            return ([0; 2], [None; 2]);
        };
        let mut delta = [0_i64; 2];
        for (key, counter) in &self.interfaces {
            let Some(old) = p.interfaces.get(key) else {
                continue;
            };
            if counter[0] < old[0] || counter[1] < old[1] {
                continue;
            }
            for i in 0..2 {
                delta[i] = delta[i].saturating_add(counter[i] - old[i]);
            }
        }
        let dt = (self.at - p.at) as f64 / 1000.0;
        (delta, delta.map(|v| Some(v as f64 / dt)))
    }
}

pub struct Reading {
    pub rates: [Option<f64>; 2],
    pub paused: bool,
}

/// Caller holds the same per-instance traffic lock used by agent accounting.
pub async fn collect(
    state: &AppState,
    inst: &InstanceRow,
    remote: &PveInstanceFull,
    now: i64,
) -> Result<Reading, AppError> {
    let sample = Baseline::sample(inst, remote, now);
    let paused = sample.is_none() && remote.status == "Running";
    let mut tx = state.db.begin().await?;
    let row=tx.query_opt(r#"SELECT "trafficCounters" FROM "Instance" WHERE "id"=$1 AND "nodeId"=$2 AND "vmid"=$3"#,
        db_params![inst.id,inst.node_id,inst.vmid]).await?.ok_or_else(||AppError::conflict("Guest moved"))?;
    let previous = row.opt_json("trafficCounters");
    let prev: Option<Baseline> = previous
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    if prev.as_ref().is_some_and(|p| p.at >= now) {
        return Ok(Reading {
            rates: [None; 2],
            paused,
        });
    }
    // A missing or stopped guest breaks continuity. Re-baseline before charging again.
    let (baseline, delta, rates) = if let Some(cur) = sample {
        let (delta, rates) = cur.delta(prev.as_ref());
        (json!(cur), delta, rates)
    } else {
        (
            json!({"source":"pve-unavailable","at":now}),
            [0; 2],
            [None; 2],
        )
    };
    record(&mut tx, inst, "pve", baseline, delta)
        .await?
        .ok_or_else(|| AppError::conflict("Traffic source changed"))?;
    tx.commit().await?;
    Ok(Reading { rates, paused })
}
