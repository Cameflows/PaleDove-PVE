use std::collections::HashMap;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::kv::KvStore;
use crate::pve::types::PveInstanceState;
use crate::services::agent::get_host_report;
use crate::shared::is_vm_type;
use crate::state::AppState;

pub const INSTANCE_STATS_INTERVAL: i64 = 3;
const WATCH_TTL_MS: i64 = 20_000;
const FRESH_MS: i64 = 12_000;
const MAX_WATCHED: usize = 20;

fn watch_key(node_id: i32) -> String {
    format!("agent:watch:{node_id}")
}
fn state_key(id: i32) -> String {
    format!("agent:istate:{id}")
}
fn prev_key(id: i32) -> String {
    format!("agent:istate:prev:{id}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStateSample {
    pub t: i64,
    pub state: PveInstanceState,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReportedInstanceState {
    pub name: String,
    pub state: Option<Value>,
    pub error: Option<String>,
}

pub async fn agent_reports_instances(kv: &KvStore, node_id: i32) -> bool {
    get_host_report(kv, node_id)
        .await
        .is_some_and(|r| r.online && r.capabilities.iter().any(|c| c == "instance-stats"))
}

pub async fn watch_instance(kv: &KvStore, node_id: i32, name: &str) {
    let until = (Utc::now().timestamp_millis() + WATCH_TTL_MS).to_string();
    let _ = kv.hset(&watch_key(node_id), name, &until).await;
}

pub async fn watched_instances(kv: &KvStore, node_id: i32) -> Vec<String> {
    let all = kv.hgetall(&watch_key(node_id)).await.unwrap_or_default();
    let now = Utc::now().timestamp_millis();
    let mut names = Vec::new();
    for (name, until_s) in all {
        if until_s.parse::<i64>().unwrap_or(0) > now {
            names.push(name);
        } else {
            let _ = kv.hdel(&watch_key(node_id), &name).await;
        }
    }
    names.truncate(MAX_WATCHED);
    names
}

pub async fn instance_watch(state: &AppState, node_id: i32) -> Option<Value> {
    let names = watched_instances(&state.kv, node_id).await;
    if names.is_empty() {
        return None;
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT "name", "vmid", "type" FROM "Instance"
               WHERE "nodeId" = $1 AND "vmid" IS NOT NULL AND "status" <> 'DELETED'"#,
            db_params![node_id],
        )
        .await
        .unwrap_or_default();
    let targets: Vec<Value> = rows
        .into_iter()
        .filter_map(|r| {
            let name = r.str("name");
            if !names.contains(&name) {
                return None;
            }
            let vmid = r.opt_i32("vmid")?;
            let ty = r.str("type");
            Some(json!({
                "name": name,
                "vmid": vmid,
                "type": if is_vm_type(&ty) { "qemu" } else { "lxc" },
            }))
        })
        .collect();
    Some(json!({
        "names": names,
        "targets": targets,
        "interval": INSTANCE_STATS_INTERVAL,
    }))
}

pub async fn save_instance_states(
    state: &AppState,
    node_id: i32,
    states: Vec<ReportedInstanceState>,
) -> usize {
    let valid: Vec<(String, PveInstanceState)> = states
        .into_iter()
        .filter_map(|s| {
            let v = s.state?;
            if !v.get("status").and_then(|x| x.as_str()).is_some() {
                return None;
            }
            let parsed: PveInstanceState = serde_json::from_value(v).ok()?;
            Some((s.name, parsed))
        })
        .collect();
    if valid.is_empty() {
        return 0;
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT "id", "name" FROM "Instance" WHERE "nodeId" = $1 AND "status" <> 'DELETED'"#,
            db_params![node_id],
        )
        .await
        .unwrap_or_default();
    let by_name: HashMap<String, i32> = rows
        .into_iter()
        .map(|r| (r.str("name"), r.i32("id")))
        .collect();
    let now = Utc::now().timestamp_millis();
    let mut saved = 0;
    for (name, st) in valid {
        let Some(&id) = by_name.get(&name) else { continue };
        if let Ok(Some(cur)) = state.kv.get(&state_key(id)).await {
            let _ = state.kv.set_ex(&prev_key(id), &cur, 60).await;
        }
        let sample = AgentStateSample { t: now, state: st };
        if let Ok(raw) = serde_json::to_string(&sample) {
            let _ = state.kv.set_ex(&state_key(id), &raw, 60).await;
            saved += 1;
        }
    }
    saved
}

pub async fn agent_instance_sample(
    kv: &KvStore,
    instance_id: i32,
) -> Option<(AgentStateSample, Option<AgentStateSample>)> {
    let cur_raw = kv.get(&state_key(instance_id)).await.ok()??;
    let cur: AgentStateSample = serde_json::from_str(&cur_raw).ok()?;
    if Utc::now().timestamp_millis() - cur.t > FRESH_MS {
        return None;
    }
    let prev = kv
        .get(&prev_key(instance_id))
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<AgentStateSample>(&s).ok())
        .filter(|p| p.t < cur.t);
    Some((cur, prev))
}

pub async fn clear_agent_instance_state(kv: &KvStore, instance_id: i32) {
    let _ = kv.del_many(&[state_key(instance_id), prev_key(instance_id)]).await;
}
