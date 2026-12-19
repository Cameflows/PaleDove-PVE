use std::sync::OnceLock;

use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::kv::KvStore;
use crate::services::models::NodeRow;
use crate::state::AppState;

fn series_key(id: i32) -> String {
    format!("node:bw:series:{id}")
}
fn last_key(id: i32) -> String {
    format!("node:bw:last:{id}")
}
fn ifaces_key(id: i32) -> String {
    format!("node:bw:ifaces:{id}")
}

const WINDOW_MS: i64 = 3_600_000;
const MIN_GAP_MS: i64 = 2_000;
const MAX_POINTS: isize = 1200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BwSample {
    pub t: i64,
    pub rx: i64,
    pub tx: i64,
}

async fn physical_interfaces(state: &AppState, node: &NodeRow) -> Vec<String> {
    if let Ok(Some(cached)) = state.kv.get(&ifaces_key(node.id)).await {
        if let Ok(names) = serde_json::from_str::<Vec<String>>(&cached) {
            return names;
        }
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let Ok(res) = pve.get_resources().await else {
        return Vec::new();
    };
    let physical: Vec<String> = res
        .nics
        .iter()
        .filter(|n| (n.kind == "eth" || n.kind == "bond") && n.active)
        .map(|n| n.name.clone())
        .collect();
    static VPC_BR_RE: OnceLock<Regex> = OnceLock::new();
    let vpc_re = VPC_BR_RE.get_or_init(|| Regex::new(r"^vmbr\d{4,}$").unwrap());
    let names = if !physical.is_empty() {
        physical
    } else {
        res.nics
            .iter()
            .filter(|n| {
                n.kind == "bridge"
                    && n.active
                    && n.name != node.nat_network
                    && !vpc_re.is_match(&n.name)
            })
            .map(|n| n.name.clone())
            .collect()
    };
    if let Ok(raw) = serde_json::to_string(&names) {
        let _ = state.kv.set_ex(&ifaces_key(node.id), &raw, 600).await;
    }
    names
}

pub async fn sample_node_bandwidth(state: &AppState, node: &NodeRow) {
    let now = Utc::now().timestamp_millis();
    let last = state
        .kv
        .get(&last_key(node.id))
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<BwSample>(&s).ok());
    if let Some(ref l) = last {
        if now - l.t < MIN_GAP_MS {
            return;
        }
    }

    let names = physical_interfaces(state, node).await;
    if names.is_empty() {
        return;
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let first = pve.get_network_state(&names[0]).await.ok();
    if let Some((rx, tx)) = first.as_ref().and_then(|s| s.rate) {
        let point = BwSample { t: now, rx, tx };
        if let Ok(raw) = serde_json::to_string(&point) {
            let _ = state.kv.set_ex(&last_key(node.id), &raw, 3600).await;
            let _ = state.kv.rpush(&series_key(node.id), &raw).await;
            let _ = state.kv.ltrim(&series_key(node.id), -MAX_POINTS, -1).await;
        }
        return;
    }

    let mut rx: i64 = first.as_ref().and_then(|s| s.bytes_received).unwrap_or(0);
    let mut tx: i64 = first.as_ref().and_then(|s| s.bytes_sent).unwrap_or(0);
    for name in names.iter().skip(1) {
        if let Ok(st) = pve.get_network_state(name).await {
            rx += st.bytes_received.unwrap_or(0);
            tx += st.bytes_sent.unwrap_or(0);
        }
    }
    let snapshot = BwSample { t: now, rx, tx };
    if let Ok(raw) = serde_json::to_string(&snapshot) {
        let _ = state.kv.set_ex(&last_key(node.id), &raw, 3600).await;
    }
    let Some(l) = last else { return };
    if rx < l.rx || tx < l.tx || now <= l.t {
        return;
    }
    let dt = (now - l.t) as f64 / 1000.0;
    let point = BwSample {
        t: now,
        rx: ((rx - l.rx) as f64 / dt).round() as i64,
        tx: ((tx - l.tx) as f64 / dt).round() as i64,
    };
    if let Ok(raw) = serde_json::to_string(&point) {
        let _ = state.kv.rpush(&series_key(node.id), &raw).await;
        let _ = state.kv.ltrim(&series_key(node.id), -MAX_POINTS, -1).await;
    }
}

pub async fn get_node_bandwidth(state: &AppState, node: &NodeRow) -> Value {
    sample_node_bandwidth(state, node).await;
    let now = Utc::now().timestamp_millis();
    let since = now - WINDOW_MS;
    let series: Vec<BwSample> = state
        .kv
        .lrange(&series_key(node.id), 0, -1)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| serde_json::from_str::<BwSample>(&r).ok())
        .filter(|p| p.t >= since)
        .collect();
    let current = series
        .last()
        .filter(|latest| now - latest.t < 120_000)
        .map(|l| json!({ "rx": l.rx, "tx": l.tx }));
    let interfaces = physical_interfaces(state, node).await;
    json!({
        "interfaces": interfaces,
        "current": current,
        "series": series,
    })
}

pub async fn clear_node_bandwidth(kv: &KvStore, node_id: i32) {
    let _ = kv
        .del_many(&[series_key(node_id), last_key(node_id), ifaces_key(node_id)])
        .await;
}
