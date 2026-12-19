use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::services::models::{find_node_by_id, NodeRow};
use crate::services::ping_settings::{
    active_ping_targets, get_ping_settings, ping_object_enabled, ping_run_key, ping_targets_hash,
    PingResultDTO, PingTarget,
};
use crate::state::AppState;

const RESULT_TTL_SEC: u64 = 3 * 86400;

fn result_key(id: i32) -> String {
    format!("node:ping:{id}")
}
fn targets_key(id: i32) -> String {
    format!("node:ping:targets:{id}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPing {
    pub tested_at: String,
    pub method: String,
    pub results: Vec<PingResultDTO>,
    #[serde(default)]
    pub targets: Vec<PingTarget>,
}

pub async fn ping_config(state: &AppState, node: &NodeRow) -> Option<Value> {
    let settings = get_ping_settings(state, false).await;
    if !ping_object_enabled(&settings, node) {
        return None;
    }
    let rk = ping_run_key(node.id);
    let run_now = state.kv.get(&rk).await.ok().flatten().is_some();
    if run_now {
        let _ = state.kv.del(&rk).await;
    }
    let targets = active_ping_targets(&settings);
    Some(json!({
        "enabled": true,
        "interval": settings.interval,
        "hash": ping_targets_hash(&targets, settings.count),
        "runNow": run_now,
    }))
}

pub async fn ping_targets(state: &AppState, node_id: i32) -> Value {
    let settings = get_ping_settings(state, false).await;
    let targets = active_ping_targets(&settings);
    if let Ok(raw) = serde_json::to_string(&targets) {
        let _ = state.kv.set_ex(&targets_key(node_id), &raw, RESULT_TTL_SEC).await;
    }
    let items: Vec<Value> = targets
        .iter()
        .map(|t| json!({ "id": t.id, "host": t.host, "port": t.port }))
        .collect();
    json!({
        "hash": ping_targets_hash(&targets, settings.count),
        "count": settings.count,
        "targets": items,
    })
}

pub async fn delivered_ping_targets(state: &AppState, node_id: i32) -> Vec<PingTarget> {
    if let Ok(Some(raw)) = state.kv.get(&targets_key(node_id)).await {
        if let Ok(list) = serde_json::from_str::<Vec<PingTarget>>(&raw) {
            return list;
        }
    }
    active_ping_targets(&get_ping_settings(state, false).await)
}

pub async fn save_ping_results(
    state: &AppState,
    node_id: i32,
    method: &str,
    input_results: Vec<PingResultDTO>,
) -> bool {
    let Ok(Some(node)) = find_node_by_id(&state.db, node_id).await else {
        return false;
    };
    let settings = get_ping_settings(state, false).await;
    if !ping_object_enabled(&settings, &node) {
        return false;
    }
    let targets = delivered_ping_targets(state, node_id).await;
    let mut valid: HashSet<String> = targets.iter().map(|t| t.id.clone()).collect();
    let results: Vec<PingResultDTO> = input_results
        .into_iter()
        .filter(|r| valid.remove(&r.id))
        .filter(|r| {
            r.loss.is_finite()
                && (0.0..=100.0).contains(&r.loss)
                && r.latency.is_none_or(|l| l.is_finite() && l >= 0.0)
        })
        .map(|r| PingResultDTO {
            id: r.id,
            latency: r.latency.map(|l| (l * 10.0).round() / 10.0),
            loss: r.loss.round(),
            target_ip: None,
            error: None,
        })
        .collect();
    if results.is_empty() {
        return false;
    }
    let stored = StoredPing {
        tested_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        method: method.to_string(),
        results,
        targets,
    };
    if let Ok(raw) = serde_json::to_string(&stored) {
        let _ = state.kv.set_ex(&result_key(node_id), &raw, RESULT_TTL_SEC).await;
        return true;
    }
    false
}

pub async fn get_ping_results(state: &AppState, node_id: i32) -> Option<StoredPing> {
    let raw = state.kv.get(&result_key(node_id)).await.ok()??;
    serde_json::from_str(&raw).ok()
}

pub async fn request_ping_run(state: &AppState, node_id: i32) -> Result<(), AppError> {
    let node = find_node_by_id(&state.db, node_id)
        .await?
        .ok_or_else(|| AppError::bad_request(t("ping.disabled")))?;
    let settings = get_ping_settings(state, false).await;
    if !ping_object_enabled(&settings, &node) {
        return Err(AppError::bad_request(t("ping.disabled")));
    }
    state
        .kv
        .set_ex(&ping_run_key(node_id), "1", 3600)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}

pub async fn product_ping(
    state: &AppState,
    product_id: i32,
    region: Option<&str>,
) -> Result<Value, AppError> {
    let settings = get_ping_settings(state, false).await;
    if !settings.enabled || active_ping_targets(&settings).is_empty() {
        return Ok(json!({ "enabled": false, "nodes": [] }));
    }
    let rows = if let Some(reg) = region.filter(|s| !s.is_empty()) {
        state
            .db
            .query_all(
                r#"SELECT n.* FROM "Node" n
                   INNER JOIN "_NodeToProduct" np ON np."A" = n."id"
                   WHERE np."B" = $1 AND n."pingEnabled" = true AND n."enabled" = true AND n."region" = $2
                   ORDER BY n."sortOrder" ASC, n."id" ASC"#,
                db_params![product_id, reg],
            )
            .await?
    } else {
        state
            .db
            .query_all(
                r#"SELECT n.* FROM "Node" n
                   INNER JOIN "_NodeToProduct" np ON np."A" = n."id"
                   WHERE np."B" = $1 AND n."pingEnabled" = true AND n."enabled" = true
                   ORDER BY n."sortOrder" ASC, n."id" ASC"#,
                db_params![product_id],
            )
            .await?
    };

    let nodes: Vec<NodeRow> = rows
        .iter()
        .map(NodeRow::from_row)
        .filter(|n| match &settings.node_ids {
            None => true,
            Some(ids) => ids.contains(&n.id),
        })
        .collect();

    let mut counts: HashMap<String, usize> = HashMap::new();
    for n in &nodes {
        *counts.entry(n.region.clone()).or_insert(0) += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for n in &nodes {
        let Some(ping) = get_ping_results(state, n.id).await else { continue };
        let idx = seen.entry(n.region.clone()).or_insert(0);
        *idx += 1;
        let label = if counts.get(&n.region).copied().unwrap_or(0) > 1 {
            format!("{} #{}", n.region, *idx)
        } else {
            n.region.clone()
        };
        out.push(json!({
            "label": label,
            "country": n.country,
            "testedAt": ping.tested_at,
            "method": ping.method,
            "results": ping.results,
            "targets": ping.targets,
        }));
    }
    Ok(json!({
        "enabled": !nodes.is_empty(),
        "nodes": out,
    }))
}
