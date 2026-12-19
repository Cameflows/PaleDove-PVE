use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::kv::KvStore;
use crate::services::models::InstanceRow;
use crate::shared::is_vm_type;
use crate::state::AppState;

pub const PUBLIC_TRAFFIC_SCOPE: &str = "public-v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostCounter {
    pub generation: String,
    pub rx: f64,
    pub tx: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostTrafficSample {
    pub name: String,
    pub scope: Option<String>,
    #[serde(default)]
    pub interfaces: HashMap<String, HostCounter>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Baseline {
    source: String,
    interfaces: HashMap<String, HostCounter>,
    at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TimedSample {
    t: i64,
    name: String,
    interfaces: HashMap<String, HostCounter>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRatePair {
    cur: TimedSample,
    prev: Option<TimedSample>,
}

pub fn host_traffic_key(id: i32) -> String {
    format!("agent:public-traffic:v1:{id}")
}

// public-v1 uses eth0 (primary) and eth1 (public IPv6). The VPC on
// eth2/net2 and any aggregate or unknown counters never enter billing.
fn public_nic(name: &str) -> bool {
    matches!(name, "eth0" | "eth1")
}

pub fn host_traffic_delta(
    previous: Option<&Value>,
    current: &HashMap<String, HostCounter>,
) -> (i64, i64, Value) {
    let prev: Option<Baseline> = previous.and_then(|v| serde_json::from_value(v.clone()).ok());
    let trusted = prev.as_ref().is_some_and(|p| p.source == "host-public-v1");
    let mut merged = if trusted {
        prev.as_ref().unwrap().interfaces.clone()
    } else {
        HashMap::new()
    };
    merged.retain(|nic, _| public_nic(nic));
    let mut rx: i64 = 0;
    let mut tx: i64 = 0;
    for (nic, counter) in current {
        if !public_nic(nic) {
            continue;
        }
        if trusted {
            let old = prev.as_ref().unwrap().interfaces.get(nic);
            let same = old.is_some_and(|o| o.generation == counter.generation);
            let diff = |val: f64, last: Option<f64>| -> i64 {
                let v = val.max(0.0);
                match last {
                    Some(l) if v >= l => (v - l).floor() as i64,
                    _ => v.floor() as i64,
                }
            };
            rx += diff(counter.rx, if same { old.map(|o| o.rx) } else { None });
            tx += diff(counter.tx, if same { old.map(|o| o.tx) } else { None });
        }
        merged.insert(nic.clone(), counter.clone());
    }
    let baseline = json!({
        "source": "host-public-v1",
        "interfaces": merged,
    });
    (rx, tx, baseline)
}

pub async fn traffic_targets(state: &AppState, node_id: i32, pve_node: &str) -> Result<Value, AppError> {
    let node_row = state
        .db
        .query_one(
            r#"SELECT "publicIp", "publicIpv6", "natCidr", "ipv6Subnet" FROM "Node" WHERE "id" = $1"#,
            db_params![node_id],
        )
        .await?;
    let inst_rows = state
        .db
        .query_all(
            r#"SELECT i."name", i."vmid", i."type", i."privateIp", i."publicIpv6", i."ipv6Prefixes", i."ipv6", i."vpcIp", ip."address" AS "pubIp"
               FROM "Instance" i
               LEFT JOIN "IpAddress" ip ON ip."instanceId" = i."id"
               WHERE i."nodeId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING', 'MIGRATING')
               ORDER BY i."id" ASC"#,
            db_params![node_id],
        )
        .await?;

    let mut excludes = BTreeSet::new();
    let mut add_raw = |opt: Option<String>| {
        if let Some(s) = opt {
            for part in s.split(|c: char| c.is_whitespace() || c == ',') {
                let t = part.trim();
                if !t.is_empty() {
                    excludes.insert(t.to_string());
                }
            }
        }
    };
    add_raw(node_row.opt_str("publicIp"));
    add_raw(node_row.opt_str("publicIpv6"));
    add_raw(node_row.opt_str("natCidr"));
    add_raw(node_row.opt_str("ipv6Subnet"));
    for vpc in state.db.query_all(
        r#"SELECT "cidr" FROM "Vpc" WHERE "nodeId" = $1"#,
        db_params![node_id],
    ).await? {
        add_raw(vpc.opt_str("cidr"));
    }

    let mut names = Vec::new();
    let mut guests = Vec::new();
    for r in inst_rows {
        let name = r.str("name");
        names.push(name.clone());
        if let Some(vmid) = r.opt_i32("vmid") {
            let ty = r.str("type");
            guests.push(json!({
                "name": name,
                "vmid": vmid,
                "type": if is_vm_type(&ty) { "qemu" } else { "lxc" },
            }));
        }
        add_raw(r.opt_str("privateIp"));
        add_raw(r.opt_str("publicIpv6"));
        add_raw(r.opt_str("ipv6Prefixes"));
        add_raw(r.opt_str("ipv6"));
        add_raw(r.opt_str("vpcIp"));
        add_raw(r.opt_str("pubIp"));
    }

    Ok(json!({
        "pveNode": pve_node,
        "names": names,
        "guests": guests,
        "scope": PUBLIC_TRAFFIC_SCOPE,
        "excludeCidrs": excludes.into_iter().collect::<Vec<_>>(),
    }))
}

pub async fn save_host_traffic(
    state: &AppState,
    node_id: i32,
    samples: Vec<HostTrafficSample>,
    at: i64,
) -> Result<(), AppError> {
    let valid: HashMap<String, HostTrafficSample> = samples
        .into_iter()
        .filter(|s| s.scope.as_deref() == Some(PUBLIC_TRAFFIC_SCOPE))
        .map(|mut s| {
            s.interfaces.retain(|nic, _| public_nic(nic));
            s
        })
        .filter(|s| !s.interfaces.is_empty())
        .map(|s| (s.name.clone(), s))
        .collect();
    if valid.is_empty() {
        return Ok(());
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT "id", "name" FROM "Instance"
               WHERE "nodeId" = $1 AND "status" NOT IN ('DELETED', 'DELETING', 'MIGRATING')"#,
            db_params![node_id],
        )
        .await?;

    for r in rows {
        let id = r.i32("id");
        let name = r.str("name");
        let Some(sample) = valid.get(&name) else { continue };
        let lock_key = format!("traffic:{id}");
        let updated: Option<InstanceRow> = state
            .kv
            .with_app_lock(&lock_key, 10_000, || async {
                let mut tx = state.db.begin().await?;
                let Some(inst_row) = tx
                    .query_opt(r#"SELECT * FROM "Instance" WHERE "id" = $1"#, db_params![id])
                    .await?
                else {
                    return Ok(None);
                };
                let inst = InstanceRow::from_row(&inst_row);
                if inst.node_id != node_id
                    || inst.name != name
                    || matches!(inst.status.as_str(), "DELETED" | "DELETING" | "MIGRATING")
                {
                    return Ok(None);
                }
                let prev_at = inst
                    .traffic_counters
                    .as_ref()
                    .and_then(|v| v.get("at"))
                    .and_then(|x| x.as_i64());
                if prev_at.is_some_and(|pa| pa >= at) {
                    return Ok(None);
                }
                let (d_rx, d_tx, mut baseline) =
                    host_traffic_delta(inst.traffic_counters.as_ref(), &sample.interfaces);
                baseline["at"] = json!(at);
                let next = crate::services::traffic::record(
                    &mut tx, &inst, "agent", baseline, [d_rx, d_tx],
                ).await?;
                tx.commit().await?;
                Ok(next)
            })
            .await?;

        if let Some(inst) = updated {
            let prev = state
                .kv
                .get(&host_traffic_key(id))
                .await
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<StoredRatePair>(&s).ok())
                .map(|p| p.cur);
            let pair = StoredRatePair {
                cur: TimedSample {
                    t: Utc::now().timestamp_millis(),
                    name: sample.name.clone(),
                    interfaces: sample.interfaces.clone(),
                },
                prev,
            };
            if let Ok(raw) = serde_json::to_string(&pair) {
                let _ = state.kv.set_ex(&host_traffic_key(id), &raw, 120).await;
            }
            crate::services::metrics::enforce_traffic_limit(state, &inst).await;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct HostTrafficRate {
    pub rx: i64,
    pub tx: i64,
    pub rx_rate: Option<f64>,
    pub tx_rate: Option<f64>,
}

pub async fn host_traffic_rates(kv: &KvStore, id: i32) -> Option<HostTrafficRate> {
    let raw = kv.get(&host_traffic_key(id)).await.ok()??;
    let pair: StoredRatePair = serde_json::from_str(&raw).ok()?;
    if Utc::now().timestamp_millis() - pair.cur.t > 60_000 {
        return None;
    }
    let mut rx: i64 = 0;
    let mut tx: i64 = 0;
    for (nic, c) in &pair.cur.interfaces {
        if !public_nic(nic) {
            continue;
        }
        rx += c.rx.max(0.0) as i64;
        tx += c.tx.max(0.0) as i64;
    }
    let (rx_rate, tx_rate) = if let Some(prev) = pair.prev {
        if pair.cur.t > prev.t {
            let dt = (pair.cur.t - prev.t) as f64 / 1000.0;
            let prev_val = json!({ "source": "host-public-v1", "interfaces": prev.interfaces });
            let (d_rx, d_tx, _) = host_traffic_delta(Some(&prev_val), &pair.cur.interfaces);
            (Some(d_rx as f64 / dt), Some(d_tx as f64 / dt))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    Some(HostTrafficRate {
        rx,
        tx,
        rx_rate,
        tx_rate,
    })
}
