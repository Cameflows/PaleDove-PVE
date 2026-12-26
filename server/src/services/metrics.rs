use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::pve::types::PveInstanceState;
use crate::services::agent::host_traffic::host_traffic_rates;
use crate::services::agent::instance_stats::{
    agent_instance_sample, agent_reports_instances, clear_agent_instance_state, watch_instance,
};
use crate::services::models::{find_instance_by_id, InstanceRow, NodeRow};
use crate::services::serializers::traffic_used_bytes;
use crate::services::spec::ipv6_mac;
use crate::services::tasks::{enqueue_task, has_active_task, EnqueueOptions};
use crate::services::vpc::{VPC_DEVICE, VPC_IFNAME};
use crate::shared::iso;
use crate::state::AppState;
use crate::time::node_traffic_period;

const GIB: i64 = 1024 * 1024 * 1024;

fn series_key(id: i32) -> String {
    format!("metrics:series:{id}")
}
fn last_key(id: i32) -> String {
    format!("metrics:last:{id}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricPoint {
    pub t: i64,
    pub cpu: f64,
    pub mem: i64,
    pub rx: i64,
    pub tx: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LastSample {
    t: i64,
    cpu: i64,
    rx: Option<i64>,
    tx: Option<i64>,
}

pub fn sum_counters(state: Option<&PveInstanceState>, mac_address: Option<&str>) -> (i64, i64) {
    let macs: Option<HashSet<String>> = mac_address.map(|m| {
        let mut s = HashSet::new();
        s.insert(m.to_ascii_lowercase());
        s.insert(ipv6_mac(m).to_ascii_lowercase());
        s
    });
    let mut rx = 0i64;
    let mut tx = 0i64;
    if let Some(net) = state.and_then(|s| s.network.as_ref()) {
        for (name, nic) in net {
            if matches!(name.as_str(), "lo" | VPC_IFNAME | VPC_DEVICE) || nic.kind == "loopback" {
                continue;
            }
            let billable = match &macs {
                Some(set) => {
                    matches!(name.as_str(), "eth0" | "eth1" | "net0" | "net1")
                        || set.contains(&nic.hwaddr.to_ascii_lowercase())
                }
                None => true,
            };
            if !billable {
                continue;
            }
            rx += nic.counters.bytes_received;
            tx += nic.counters.bytes_sent;
        }
    }
    (rx, tx)
}

fn root_disk_usage(state: Option<&PveInstanceState>) -> Option<i64> {
    state
        .and_then(|s| s.disk.as_ref())
        .and_then(|d| d.get("root"))
        .map(|r| r.usage)
}

fn first_global(state: Option<&PveInstanceState>, family: &str) -> Option<String> {
    let net = state?.network.as_ref()?;
    for (name, nic) in net {
        if name == "lo" {
            continue;
        }
        for a in &nic.addresses {
            if a.family == family && a.scope == "global" {
                return Some(a.address.clone());
            }
        }
    }
    None
}

fn counter_delta(current: i64, last: i64) -> i64 {
    let cur = current.max(0);
    if cur >= last { cur - last } else { cur }
}

pub async fn collect_node(state: &AppState, node: &NodeRow) -> Result<(), AppError> {
    let pve = state.pve.get(&node.to_conn()).await;
    let rows = state
        .db
        .query_all(
            r#"SELECT "id", "resourceProtection" FROM "Instance"
               WHERE "nodeId" = $1 AND "status" IN ('RUNNING', 'STOPPED', 'SUSPENDED', 'ERROR', 'REINSTALLING')"#,
            db_params![node.id],
        )
        .await?;
    let disk_io = !node.agent_manages_disk() && rows.iter().any(|row| row.json("resourceProtection")["disk"]["enabled"] == true);
    let native = node.traffic_source == "pve";
    let remote = pve.list_metrics(disk_io || native).await?;
    let mut paused = Vec::new();
    let by_vmid: HashMap<i32, usize> = remote.iter().enumerate().map(|(i, r)| (r.vmid, i)).collect();
    let by_name: HashMap<String, usize> = remote.iter().enumerate().map(|(i, r)| (r.name.clone(), i)).collect();

    let now = Utc::now().timestamp_millis();
    let max_len = ((24 * 3600) / state.config.metrics_interval_sec.max(10)) as isize;

    for row in rows {
        let inst_id = row.i32("id");
        let lock_key = format!("traffic:{inst_id}");
        let result = state
            .kv
            .with_app_lock(&lock_key, 10_000, || async {
                let Some(inst) = find_instance_by_id(&state.db, inst_id).await? else {
                    return Ok(());
                };
                if inst.node_id != node.id {
                    return Ok(());
                }
                let r_idx = inst
                    .vmid
                    .and_then(|v| by_vmid.get(&v).copied())
                    .or_else(|| by_name.get(&inst.name).copied());
                let Some(idx) = r_idx else {
                    if native && inst.status == "RUNNING" { paused.push(inst.id); }
                    return Ok(());
                };
                let r = &remote[idx];
                let st = r.state.as_ref();
                let running = st.is_some_and(|s| s.status == "Running");
                let (rx, tx) = sum_counters(st, inst.mac_address.as_deref());
                let host = if native { None } else { host_traffic_rates(&state.kv, inst.id).await };
                let reading = if native {
                    let reading = super::traffic::collect(state, &inst, r, now).await?;
                    if reading.paused { paused.push(inst.id); }
                    Some(reading)
                } else { None };
                let d_rx = if running { counter_delta(rx, inst.last_rx_counter) } else { 0 };
                let d_tx = if running { counter_delta(tx, inst.last_tx_counter) } else { 0 };

                let last: Option<LastSample> = state
                    .kv
                    .get(&last_key(inst.id))
                    .await
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str(&s).ok());
                let cpu_ns = st.map(|s| s.cpu.usage).unwrap_or(0);
                let mut cpu_pct = st
                    .and_then(|s| s.cpu_ratio)
                    .filter(|v| v.is_finite())
                    .map(|v| (v * 100.0).clamp(0.0, 100.0))
                    .unwrap_or(0.0);
                let mut rx_rate = 0.0;
                let mut tx_rate = 0.0;
                if let Some(l) = last {
                    if now > l.t {
                        let dt = (now - l.t) as f64 / 1000.0;
                        if st.and_then(|s| s.cpu_ratio).is_none() && cpu_ns >= l.cpu {
                            cpu_pct = (((cpu_ns - l.cpu) as f64
                                / (dt * 1e9 * (inst.cpu.max(1) as f64)))
                                * 100.0)
                                .min(100.0);
                        }
                        rx_rate = d_rx as f64 / dt;
                        tx_rate = d_tx as f64 / dt;
                    }
                }
                if let Some(ref reading) = reading {
                    rx_rate = reading.rates[0].unwrap_or_default();
                    tx_rate = reading.rates[1].unwrap_or_default();
                } else if let Some(ref h) = host {
                    rx_rate = h.rx_rate.unwrap_or(0.0);
                    tx_rate = h.tx_rate.unwrap_or(0.0);
                }
                let next_last = LastSample {
                    t: now,
                    cpu: cpu_ns,
                    rx: None,
                    tx: None,
                };
                if let Ok(raw) = serde_json::to_string(&next_last) {
                    let _ = state.kv.set_ex(&last_key(inst.id), &raw, 3600).await;
                }
                if running {
                    let pt = MetricPoint {
                        t: now,
                        cpu: (cpu_pct * 100.0).round() / 100.0,
                        mem: st.map(|s| s.memory.usage).unwrap_or(0),
                        rx: rx_rate.round() as i64,
                        tx: tx_rate.round() as i64,
                    };
                    if let Ok(raw) = serde_json::to_string(&pt) {
                        let _ = state.kv.rpush(&series_key(inst.id), &raw).await;
                        let _ = state.kv.ltrim(&series_key(inst.id), -max_len, -1).await;
                    }
                }

                let next_v6 = first_global(st, "inet6").or_else(|| inst.ipv6.clone());
                let active_task = has_active_task(&state.db, inst.id).await.unwrap_or(true);
                let next_status = if !active_task && (inst.status == "RUNNING" || inst.status == "STOPPED") {
                    if running { "RUNNING" } else { "STOPPED" }
                } else {
                    inst.status.as_str()
                };
                let updated_row = state
                    .db
                    .query_one(
                        r#"UPDATE "Instance"
                           SET "lastRxCounter" = $1, "lastTxCounter" = $2, "ipv6" = $3, "status" = $4, "updatedAt" = $5
                           WHERE "id" = $6
                           RETURNING *"#,
                        db_params![rx, tx, next_v6, next_status, Utc::now(), inst.id],
                    )
                    .await?;
                let updated = InstanceRow::from_row(&updated_row);
                if !active_task && updated.node_id == node.id && (updated.resource_protection.is_some() || !updated.protection_state.is_empty()) {
                    // PVE netin/netout combine all NICs. A guest with a VPC
                    // needs separate public counters to trigger a bandwidth cap.
                    let rates = match host {
                        _ if native => reading.as_ref().map(|s| s.rates),
                        Some(h) => Some([h.rx_rate, h.tx_rate]),
                        None if updated.vpc_id.is_some() || r.config.contains_key(VPC_DEVICE) => Some([None, None]),
                        None => None,
                    };
                    if let Err(e) = super::protection::collect(state, node, pve.as_ref(), &updated, r, now, rates).await {
                        tracing::warn!(instance_id = updated.id, "resource protection: {}", e.message);
                    }
                }
                enforce_traffic_limit(state, &updated).await;
                Ok(())
            })
            .await;
        if let Err(e) = result {
            if native { paused.push(inst_id); }
            tracing::warn!(instance_id=inst_id, "metrics collection failed: {}", e.message);
        }
    }
    if native {
        paused.sort_unstable();
        paused.dedup();
        let _ = state.kv.set_ex(&format!("traffic:pve:paused:{}",node.id),
            &json!(paused).to_string(),state.config.metrics_interval_sec.max(10)*3).await;
    }
    Ok(())
}

pub async fn enforce_traffic_limit(state: &AppState, inst: &InstanceRow) {
    if inst.traffic <= 0 || !matches!(inst.status.as_str(), "RUNNING" | "STOPPED" | "ERROR") {
        return;
    }
    let limit = (inst.traffic as i64).saturating_mul(GIB);
    if traffic_used_bytes(inst.traffic_in, inst.traffic_out, &inst.traffic_mode) < limit {
        return;
    }
    if inst.over_limit_action == "THROTTLE" {
        if inst.traffic_throttled {
            return;
        }
        let old_rate = super::spec::base_nic_rate_mbs(inst);
        let _ = state
            .db
            .execute(
                r#"UPDATE "Instance" SET "trafficThrottled" = true, "updatedAt" = $1 WHERE "id" = $2"#,
                db_params![Utc::now(), inst.id],
            )
            .await;
        super::protection::bump_node_version(&state.db, inst.node_id).await;
        let _ = enqueue_task(
            state,
            EnqueueOptions::new(inst.id, "APPLY_LIMITS")
                .with_payload(json!({ "netChanged": true, "oldNetRate": old_rate }))
                .non_exclusive(),
        )
        .await;
    } else {
        let key = format!("traffic-suspend:{}", inst.id);
        if !state.kv.set_nx_ex(&key, "1", 600).await.unwrap_or(false) {
            return;
        }
        let _ = enqueue_task(
            state,
            EnqueueOptions::new(inst.id, "SUSPEND")
                .with_payload(json!({ "reason": "TRAFFIC" }))
                .non_exclusive(),
        )
        .await;
    }
}

pub async fn get_metric_series(state: &AppState, instance_id: i32, minutes: i64) -> Vec<MetricPoint> {
    let interval = state.config.metrics_interval_sec.max(10) as i64;
    let count = ((minutes * 60 + interval - 1) / interval).max(1) as isize;
    let since = Utc::now().timestamp_millis() - minutes * 60_000;
    state
        .kv
        .lrange(&series_key(instance_id), -count, -1)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| serde_json::from_str::<MetricPoint>(&s).ok())
        .filter(|p| p.t >= since)
        .collect()
}

pub async fn get_live_state(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
) -> Result<Value, AppError> {
    let cache_key = format!("state:cache:{}:{}", inst.id, node.traffic_source);
    if let Ok(Some(cached)) = state.kv.get(&cache_key).await {
        if let Ok(v) = serde_json::from_str::<Value>(&cached) {
            return Ok(v);
        }
    }

    let native = node.traffic_source == "pve";
    // Live resource metrics always prefer PVE. The traffic source only
    // determines which byte counters are eligible for metering.
    let pve = state.pve.get(&node.to_conn()).await;
    let (pve_state, now, prev, source) = match pve.get_instance_state(&inst.pve_ref()).await {
        Ok(st) => {
            let prev = state
                .kv
                .get(&format!("state:prev:{}:{}", inst.id, node.traffic_source))
                .await
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<LastSample>(&s).ok());
            (st, Utc::now().timestamp_millis(), prev, "panel")
        }
        Err(err) => {
            // Never fall back to aggregate bytes for native per-NIC billing.
            if err.status_code < 500 || !agent_reports_instances(&state.kv, node.id).await {
                return Err(err.into());
            }
            watch_instance(&state.kv, node.id, &inst.name).await;
            let (cur, prev) = agent_instance_sample(&state.kv, inst.id).await.ok_or(err)?;
            let prev = prev.map(|p| {
                let (rx, tx) = sum_counters(Some(&p.state), inst.mac_address.as_deref());
                LastSample {
                    t: p.t,
                    cpu: p.state.cpu.usage,
                    rx: (!native).then_some(rx),
                    tx: (!native).then_some(tx),
                }
            });
            (cur.state, cur.t, prev, "agent")
        }
    };

    let cpu_ns = pve_state.cpu.usage;
    let mut cpu_percent: Option<f64> = None;
    if let Some(ratio) = pve_state.cpu_ratio.filter(|r| r.is_finite()) {
        cpu_percent = Some(((ratio * 100.0).clamp(0.0, 100.0) * 100.0).round() / 100.0);
    } else if let Some(ref p) = prev {
        if now - p.t >= 1000 && cpu_ns >= p.cpu {
            let dt = (now - p.t) as f64 / 1000.0;
            let pct = (((cpu_ns - p.cpu) as f64 / (dt * 1e9 * inst.cpu.max(1) as f64)) * 100.0).min(100.0);
            cpu_percent = Some((pct * 100.0).round() / 100.0);
        }
    }

    let nic_totals = super::traffic::nic_totals(inst, &pve_state);
    let (rx, tx) = if native {
        let [rx, tx] = nic_totals.unwrap_or_default();
        (rx, tx)
    } else {
        sum_counters(Some(&pve_state), inst.mac_address.as_deref())
    };
    let mut net_rx_rate: Option<i64> = None;
    let mut net_tx_rate: Option<i64> = None;
    if pve_state.status == "Running" {
        if let Some(ref p) = prev {
            if let (Some(prx), Some(ptx)) = (p.rx, p.tx) {
                if now - p.t >= 1000 && now - p.t <= 60_000 && rx >= prx && tx >= ptx {
                    let dt = (now - p.t) as f64 / 1000.0;
                    net_rx_rate = Some(((rx - prx) as f64 / dt).round() as i64);
                    net_tx_rate = Some(((tx - ptx) as f64 / dt).round() as i64);
                }
            }
        }
    }
    if source == "panel" {
        if let Ok(raw) = serde_json::to_string(&LastSample {
            t: now,
            cpu: cpu_ns,
            rx: (!native || nic_totals.is_some()).then_some(rx),
            tx: (!native || nic_totals.is_some()).then_some(tx),
        }) {
            let _ = state.kv.set_ex(&format!("state:prev:{}:{}", inst.id, node.traffic_source), &raw, 600).await;
        }
    }

    let mut addresses = Vec::new();
    if let Some(ref net) = pve_state.network {
        for (name, nic) in net {
            if name == "lo" {
                continue;
            }
            for a in &nic.addresses {
                if a.scope == "link" {
                    continue;
                }
                addresses.push(json!({
                    "family": a.family,
                    "address": a.address,
                    "scope": a.scope,
                }));
            }
        }
    }

    let host = if native { None } else { host_traffic_rates(&state.kv, inst.id).await };
    let is_running = pve_state.status == "Running";
    let dto = json!({
        "status": pve_state.status,
        "cpuPercent": if is_running { cpu_percent } else { Some(0.0) },
        "memoryUsage": pve_state.memory.usage,
        "memoryTotal": (inst.memory as i64) * 1024 * 1024,
        "swapUsage": pve_state.memory.swap_usage,
        "diskUsage": root_disk_usage(Some(&pve_state)),
        "diskTotal": (inst.disk as i64) * GIB,
        "processes": pve_state.processes.max(0),
        "netRx": host.as_ref().map(|h| h.rx).unwrap_or(rx),
        "netTx": host.as_ref().map(|h| h.tx).unwrap_or(tx),
        "netRxRate": if is_running { host.as_ref().and_then(|h| h.rx_rate.map(|v| v.round() as i64)).or(net_rx_rate) } else { Some(0) },
        "netTxRate": if is_running { host.as_ref().and_then(|h| h.tx_rate.map(|v| v.round() as i64)).or(net_tx_rate) } else { Some(0) },
        "trafficIn": inst.traffic_in,
        "trafficOut": inst.traffic_out,
        "trafficUsed": traffic_used_bytes(inst.traffic_in, inst.traffic_out, &inst.traffic_mode),
        "addresses": addresses,
        "collectedAt": chrono::DateTime::from_timestamp_millis(now).map(iso).unwrap_or_else(|| iso(Utc::now())),
        "source": source,
    });
    if let Ok(raw) = serde_json::to_string(&dto) {
        let _ = state.kv.set_ex(&cache_key, &raw, 3).await;
    }
    Ok(dto)
}

pub async fn clear_metrics(state: &AppState, instance_id: i32) {
    let _ = state
        .kv
        .del_many(&[
            series_key(instance_id),
            last_key(instance_id),
            format!("state:prev:{instance_id}:agent"),
            format!("state:cache:{instance_id}:agent"),
            format!("state:prev:{instance_id}:pve"),
            format!("state:cache:{instance_id}:pve"),
        ])
        .await;
    clear_agent_instance_state(&state.kv, instance_id).await;
}

pub async fn get_node_usage(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let now = Utc::now();
    let (start, end) = node_traffic_period(node.traffic_reset_day, now);
    let day_rows = state
        .db
        .query_all(
            r#"SELECT td."date", SUM(td."rx") AS "rx", SUM(td."tx") AS "tx"
               FROM "TrafficDaily" td
               INNER JOIN "Instance" i ON i."id" = td."instanceId"
               WHERE i."nodeId" = $1 AND td."date" >= $2 AND td."date" < $3
               GROUP BY td."date"
               ORDER BY td."date" ASC"#,
            db_params![node.id, start, end],
        )
        .await?;

    let mut by_date: HashMap<String, (i64, i64)> = HashMap::new();
    let mut total_rx = 0i64;
    let mut total_tx = 0i64;
    for r in day_rows {
        let d = r.datetime("date").format("%Y-%m-%d").to_string();
        let rx = r.i64("rx");
        let tx = r.i64("tx");
        total_rx += rx;
        total_tx += tx;
        let entry = by_date.entry(d).or_insert((0, 0));
        entry.0 += rx;
        entry.1 += tx;
    }

    let mut daily = Vec::new();
    let mut cur = start;
    while cur < end && cur <= now {
        let ds = cur.format("%Y-%m-%d").to_string();
        let (rx, tx) = by_date.get(&ds).copied().unwrap_or((0, 0));
        daily.push(json!({ "date": ds, "rx": rx, "tx": tx }));
        cur += Duration::days(1);
    }

    let alloc = state
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("cpu"), 0) AS "cpu", COALESCE(SUM("memory"), 0) AS "memory",
                      COALESCE(SUM("disk"), 0) AS "disk", COUNT(*) AS "cnt"
               FROM "Instance"
               WHERE "nodeId" = $1 AND "status" <> 'DELETED'"#,
            db_params![node.id],
        )
        .await?;

    let active = state
        .db
        .query_all(
            r#"SELECT "id", "cpu" FROM "Instance" WHERE "nodeId" = $1 AND "status" = 'RUNNING'"#,
            db_params![node.id],
        )
        .await?;

    let fresh = now.timestamp_millis() - (state.config.metrics_interval_sec as i64) * 3000;
    let mut cpu_used: Option<f64> = None;
    for r in active {
        let id = r.i32("id");
        let cpu = r.i32("cpu") as f64;
        if let Ok(list) = state.kv.lrange(&series_key(id), -1, -1).await {
            if let Some(raw) = list.first() {
                if let Ok(pt) = serde_json::from_str::<MetricPoint>(raw) {
                    if pt.t >= fresh {
                        cpu_used = Some(cpu_used.unwrap_or(0.0) + (pt.cpu / 100.0) * cpu);
                    }
                }
            }
        }
    }

    Ok(json!({
        "period": { "start": iso(start), "end": iso(end), "resetDay": node.traffic_reset_day },
        "traffic": {
            "rx": total_rx,
            "tx": total_tx,
            "used": traffic_used_bytes(total_rx, total_tx, &node.traffic_mode),
            "limit": if node.traffic_limit > 0 { Some((node.traffic_limit as i64) * GIB) } else { None },
            "mode": node.traffic_mode,
        },
        "daily": daily,
        "allocated": {
            "cpu": alloc.i64("cpu"),
            "memory": alloc.i64("memory"),
            "disk": alloc.i64("disk"),
            "instances": alloc.i64("cnt"),
        },
        "cpuUsed": cpu_used.map(|v| (v * 100.0).round() / 100.0),
    }))
}
