use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::services::agent::get_host_report;
use crate::services::models::NodeRow;
use crate::state::AppState;

pub const PING_ISPS: &[&str] = &["CT", "CU", "CM"];
pub const PING_INTERVAL_SEC: i32 = 3600;
pub const PING_COUNT: i32 = 4;
pub const PING_SETTINGS_LOCK: &str = "settings:ping";

pub const PING_PROVINCES: &[(&str, &str, &str)] = &[
    ("bj", "北京", "Beijing"),
    ("tj", "天津", "Tianjin"),
    ("he", "河北", "Hebei"),
    ("sx", "山西", "Shanxi"),
    ("nm", "内蒙古", "Inner Mongolia"),
    ("ln", "辽宁", "Liaoning"),
    ("jl", "吉林", "Jilin"),
    ("hl", "黑龙江", "Heilongjiang"),
    ("sh", "上海", "Shanghai"),
    ("js", "江苏", "Jiangsu"),
    ("zj", "浙江", "Zhejiang"),
    ("ah", "安徽", "Anhui"),
    ("fj", "福建", "Fujian"),
    ("jx", "江西", "Jiangxi"),
    ("sd", "山东", "Shandong"),
    ("ha", "河南", "Henan"),
    ("hb", "湖北", "Hubei"),
    ("hn", "湖南", "Hunan"),
    ("gd", "广东", "Guangdong"),
    ("gx", "广西", "Guangxi"),
    ("hi", "海南", "Hainan"),
    ("cq", "重庆", "Chongqing"),
    ("sc", "四川", "Sichuan"),
    ("gz", "贵州", "Guizhou"),
    ("yn", "云南", "Yunnan"),
    ("xz", "西藏", "Tibet"),
    ("sn", "陕西", "Shaanxi"),
    ("gs", "甘肃", "Gansu"),
    ("qh", "青海", "Qinghai"),
    ("nx", "宁夏", "Ningxia"),
    ("xj", "新疆", "Xinjiang"),
];

pub const PING_EXTRA_REGIONS: &[(&str, &str, &str)] = &[
    ("hk", "香港", "Hong Kong"),
    ("mo", "澳门", "Macau"),
    ("tw", "台湾", "Taiwan"),
];

pub const MARKET_PING_CONTROLS: &[(&str, &str, u16)] = &[
    ("control-cloudflare", "1.1.1.1", 443),
    ("control-google", "8.8.8.8", 443),
    ("control-quad9", "9.9.9.9", 443),
];

pub fn ping_region_needs_isp(province: &str) -> bool {
    PING_PROVINCES.iter().any(|(_, zh, _)| *zh == province)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingTarget {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub province: String,
    pub province_en: String,
    pub isp: Option<String>,
    pub host: String,
    #[serde(default = "default_port80")]
    pub port: u16,
}

fn default_port80() -> u16 {
    80
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedPingTarget {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub province: String,
    pub province_en: String,
    pub isp: Option<String>,
    pub host: String,
    #[serde(default = "default_port80")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval")]
    pub interval: i32,
    #[serde(default = "default_count")]
    pub count: i32,
    #[serde(default = "builtin_managed_ping_targets")]
    pub targets: Vec<ManagedPingTarget>,
    #[serde(default)]
    pub node_ids: Option<Vec<i32>>,
}

fn default_interval() -> i32 {
    PING_INTERVAL_SEC
}
fn default_count() -> i32 {
    PING_COUNT
}

impl Default for PingSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: PING_INTERVAL_SEC,
            count: PING_COUNT,
            targets: builtin_managed_ping_targets(),
            node_ids: None,
        }
    }
}

pub fn builtin_ping_targets() -> Vec<PingTarget> {
    let mut out = Vec::with_capacity(PING_PROVINCES.len() * PING_ISPS.len());
    for &(code, zh, en) in PING_PROVINCES {
        for &isp in PING_ISPS {
            let lower = isp.to_ascii_lowercase();
            out.push(PingTarget {
                id: format!("{code}-{lower}"),
                name: None,
                province: zh.to_string(),
                province_en: en.to_string(),
                isp: Some(isp.to_string()),
                host: format!("{code}-{lower}-v4.ip.zstaticcdn.com"),
                port: 80,
            });
        }
    }
    out
}

pub fn builtin_managed_ping_targets() -> Vec<ManagedPingTarget> {
    builtin_ping_targets()
        .into_iter()
        .map(|t| ManagedPingTarget {
            id: t.id,
            name: t.name,
            province: t.province,
            province_en: t.province_en,
            isp: t.isp,
            host: t.host,
            port: t.port,
            enabled: true,
        })
        .collect()
}

pub fn ping_target_isp(province: &str, isp: Option<&str>) -> Option<String> {
    if ping_region_needs_isp(province) {
        isp.map(ToString::to_string)
    } else {
        None
    }
}

pub fn builtin_ping_target(id: &str) -> Option<PingTarget> {
    builtin_ping_targets().into_iter().find(|t| t.id == id)
}

pub fn active_ping_targets(settings: &PingSettings) -> Vec<PingTarget> {
    settings
        .targets
        .iter()
        .filter(|t| t.enabled)
        .map(|t| PingTarget {
            id: t.id.clone(),
            name: t.name.clone(),
            province: t.province.clone(),
            province_en: t.province_en.clone(),
            isp: ping_target_isp(&t.province, t.isp.as_deref()),
            host: t.host.clone(),
            port: t.port,
        })
        .collect()
}

/// FNV-1a 32-bit hash matching TS `pingTargetsHash`
pub fn ping_targets_hash(targets: &[PingTarget], count: i32) -> String {
    let arr: Vec<Value> = targets
        .iter()
        .map(|t| {
            json!([
                t.id,
                t.host,
                t.port,
                t.name.as_deref().unwrap_or(""),
                t.province,
                t.province_en,
                ping_target_isp(&t.province, t.isp.as_deref())
            ])
        })
        .collect();
    let encoded = serde_json::to_string(&json!([count, arr])).unwrap_or_default();
    let mut h: u32 = 2166136261;
    for cu in encoded.encode_utf16() {
        h ^= cu as u32;
        h = h.wrapping_mul(16777619);
    }
    format!("{h:x}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResultDTO {
    pub id: String,
    pub latency: Option<f64>,
    pub loss: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn ping_replied(r: &PingResultDTO) -> bool {
    r.latency.is_some_and(|l| l.is_finite() && l >= 0.0) && r.loss < 100.0
}

pub fn valid_ping_result(r: &PingResultDTO) -> bool {
    r.error.as_deref().unwrap_or("").is_empty()
        && r.loss.is_finite()
        && r.loss >= 0.0
        && r.loss <= 100.0
        && match r.latency {
            None => (r.loss - 100.0).abs() < 1e-9,
            Some(_) => ping_replied(r),
        }
}

fn ping_results_by_id<'a>(
    results: &'a [PingResultDTO],
    valid_ids: &HashSet<&str>,
) -> HashMap<String, PingResultDTO> {
    let mut unique = HashMap::new();
    let mut seen = HashSet::new();
    for r in results {
        if !valid_ids.contains(r.id.as_str()) {
            continue;
        }
        if !seen.insert(r.id.clone()) {
            unique.remove(&r.id);
        } else if valid_ping_result(r) {
            unique.insert(r.id.clone(), r.clone());
        }
    }
    unique
}

pub fn market_ping_block_candidate(results: &[PingResultDTO], targets: &[PingTarget]) -> bool {
    if targets.is_empty() {
        return false;
    }
    let id_set: HashSet<&str> = targets.iter().map(|t| t.id.as_str()).collect();
    let unique = ping_results_by_id(results, &id_set);
    if targets.iter().any(|t| !unique.contains_key(&t.id)) {
        return false;
    }
    let mainland: Vec<&PingTarget> = targets
        .iter()
        .filter(|t| ping_region_needs_isp(&t.province) && t.isp.is_some())
        .collect();
    let mut ips = HashSet::new();
    let mut provinces = HashSet::new();
    for t in &mainland {
        let Some(r) = unique.get(&t.id) else { return false };
        let Some(addr) = r.target_ip.as_deref().filter(|s| !s.is_empty()) else {
            return false;
        };
        if ping_replied(r) {
            return false;
        }
        ips.insert(addr);
        provinces.insert(t.province.as_str());
    }
    if ips.len() < 6 || provinces.len() < 3 {
        return false;
    }
    for &isp in PING_ISPS {
        let isp_ips: HashSet<&str> = mainland
            .iter()
            .filter(|t| t.isp.as_deref() == Some(isp))
            .filter_map(|t| unique.get(&t.id)?.target_ip.as_deref())
            .collect();
        if isp_ips.len() < 2 {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketPingVerification {
    pub results: Vec<PingResultDTO>,
    pub controls: Vec<PingResultDTO>,
    pub confirmation_controls: Vec<PingResultDTO>,
}

pub fn find_ping_target(id: &str, custom: Option<&[PingTarget]>) -> Option<PingTarget> {
    if let Some(list) = custom {
        if let Some(t) = list.iter().find(|t| t.id == id) {
            return Some(t.clone());
        }
    }
    builtin_ping_target(id)
}

pub struct MarketPingVerdictOut {
    pub verdict: String,
    pub failed_provinces: Vec<String>,
    pub reachable: usize,
    pub total: usize,
}

pub fn market_ping_verdict(
    results: &[PingResultDTO],
    targets: &[PingTarget],
    verification: Option<&MarketPingVerification>,
) -> MarketPingVerdictOut {
    let id_set: HashSet<&str> = targets.iter().map(|t| t.id.as_str()).collect();
    let mut unique = ping_results_by_id(results, &id_set);
    if let Some(v) = verification {
        for (id, r) in ping_results_by_id(&v.results, &id_set) {
            if ping_replied(&r) {
                unique.insert(id, r);
            }
        }
    }
    let rows: Vec<PingResultDTO> = unique.values().cloned().collect();
    let reachable = rows.iter().filter(|r| ping_replied(r)).count();
    let total = rows.len();

    let mut seen_prov = HashSet::new();
    let mut failed_provinces = Vec::new();
    for t in targets {
        if !ping_region_needs_isp(&t.province) || !seen_prov.insert(t.province.clone()) {
            continue;
        }
        let all_failed = targets
            .iter()
            .filter(|x| x.province == t.province)
            .all(|x| unique.get(&x.id).is_some_and(|r| !ping_replied(r)));
        if all_failed {
            failed_provinces.push(t.province.clone());
        }
    }

    let has_mainland = targets.iter().any(|t| ping_region_needs_isp(&t.province));
    let target_map: HashMap<&str, &PingTarget> = targets.iter().map(|t| (t.id.as_str(), t)).collect();
    let mainland_reply = rows.iter().any(|r| {
        target_map
            .get(r.id.as_str())
            .is_some_and(|t| ping_region_needs_isp(&t.province) && ping_replied(r))
    });

    let ctrl_ids: HashSet<&str> = MARKET_PING_CONTROLS.iter().map(|(id, _, _)| *id).collect();
    let control_ok = |ctrls: &[PingResultDTO]| -> HashSet<String> {
        ping_results_by_id(ctrls, &ctrl_ids)
            .into_values()
            .filter(|r| {
                MARKET_PING_CONTROLS
                    .iter()
                    .any(|(id, host, _)| *id == r.id && r.target_ip.as_deref() == Some(*host))
                    && ping_replied(r)
            })
            .map(|r| r.id)
            .collect()
    };

    let mut verdict = "UNKNOWN".to_string();
    if !mainland_reply {
        if let Some(v) = verification {
            let c1 = control_ok(&v.controls);
            let c2 = control_ok(&v.confirmation_controls);
            let stable = c1.intersection(&c2).count();
            if stable >= 2
                && market_ping_block_candidate(&rows, targets)
                && market_ping_block_candidate(&v.results, targets)
            {
                verdict = "ABNORMAL".to_string();
            }
        }
    } else {
        verdict = "NORMAL".to_string();
    }
    if verdict == "UNKNOWN" && !has_mainland && reachable > 0 {
        verdict = "NORMAL".to_string();
    }

    MarketPingVerdictOut {
        verdict,
        failed_provinces,
        reachable,
        total,
    }
}

pub fn ping_run_key(id: i32) -> String {
    format!("node:ping:run:{id}")
}

pub fn ping_object_enabled(settings: &PingSettings, node: &NodeRow) -> bool {
    settings.enabled
        && node.enabled
        && node.ping_enabled
        && match &settings.node_ids {
            None => true,
            Some(ids) => ids.contains(&node.id),
        }
        && settings.targets.iter().any(|t| t.enabled)
}

pub async fn get_ping_settings(state: &AppState, fresh: bool) -> PingSettings {
    state
        .settings
        .get_setting("ping", fresh)
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub async fn admin_ping_settings(state: &AppState) -> Result<Value, AppError> {
    let settings = get_ping_settings(state, false).await;
    let rows = state
        .db
        .query_all(
            r#"SELECT "id", "name", "region", "enabled", "pingEnabled" FROM "Node" ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?;
    let ids: HashSet<i32> = match &settings.node_ids {
        Some(list) => list.iter().copied().collect(),
        None => rows
            .iter()
            .filter(|r| r.bool("pingEnabled"))
            .map(|r| r.i32("id"))
            .collect(),
    };

    let mut objects = Vec::new();
    let mut available = Vec::new();
    for r in rows {
        let id = r.i32("id");
        let name = r.str("name");
        let region = r.str("region");
        let node_enabled = r.bool("enabled");
        let ping_enabled = r.bool("pingEnabled");
        let report = get_host_report(&state.kv, id).await;
        let online = report.as_ref().is_some_and(|rep| rep.online);
        if ids.contains(&id) {
            let tested_at = state
                .kv
                .get(&format!("node:ping:{id}"))
                .await
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.get("testedAt").and_then(|x| x.as_str()).map(ToString::to_string));
            objects.push(json!({
                "id": id,
                "name": name,
                "region": region,
                "enabled": ping_enabled,
                "nodeEnabled": node_enabled,
                "online": online,
                "testedAt": tested_at,
            }));
        } else {
            available.push(json!({
                "id": id,
                "name": name,
                "region": region,
                "enabled": ping_enabled,
                "nodeEnabled": node_enabled,
                "online": online,
            }));
        }
    }

    let targets: Vec<ManagedPingTarget> = settings
        .targets
        .into_iter()
        .map(|mut t| {
            t.isp = ping_target_isp(&t.province, t.isp.as_deref());
            t
        })
        .collect();

    Ok(json!({
        "enabled": settings.enabled,
        "interval": settings.interval,
        "count": settings.count,
        "targets": targets,
        "nodeIds": settings.node_ids,
        "objects": objects,
        "available": available,
    }))
}

pub async fn update_ping_settings<F>(state: &AppState, updater: F) -> Result<(), AppError>
where
    F: FnOnce(PingSettings) -> Result<PingSettings, AppError>,
{
    state
        .kv
        .with_app_lock(PING_SETTINGS_LOCK, 15_000, || async {
            let current = get_ping_settings(state, true).await;
            let next = updater(current)?;
            if next.enabled && !next.targets.iter().any(|t| t.enabled) {
                return Err(AppError::bad_request(t("probe.targetsRequired")));
            }
            let val = serde_json::to_value(&next).map_err(AppError::internal)?;
            state
                .settings
                .set_setting("ping", val)
                .await
                .map_err(AppError::internal)?;
            let rows = state
                .db
                .query_all(
                    r#"SELECT "id" FROM "Node" WHERE "pingEnabled" = true"#,
                    db_params![],
                )
                .await?;
            for r in rows {
                let id = r.i32("id");
                if let Some(ref allow) = next.node_ids {
                    if !allow.contains(&id) {
                        continue;
                    }
                }
                if next.enabled {
                    let _ = state.kv.set_ex(&ping_run_key(id), "1", 3600).await;
                } else {
                    let _ = state.kv.del(&ping_run_key(id)).await;
                }
            }
            Ok(())
        })
        .await
}

pub async fn change_ping_object(state: &AppState, id: i32, action: &str) -> Result<String, AppError> {
    state
        .kv
        .with_app_lock(PING_SETTINGS_LOCK, 15_000, || async {
            let current = get_ping_settings(state, true).await;
            let node = state
                .db
                .query_opt(r#"SELECT "id", "name" FROM "Node" WHERE "id" = $1"#, db_params![id])
                .await?
                .ok_or_else(|| AppError::not_found(t("err.notFound")))?;
            let node_name = node.str("name");
            let mut ids: HashSet<i32> = match current.node_ids {
                Some(list) => list.into_iter().collect(),
                None => state
                    .db
                    .query_all(r#"SELECT "id" FROM "Node" WHERE "pingEnabled" = true"#, db_params![])
                    .await?
                    .into_iter()
                    .map(|r| r.i32("id"))
                    .collect(),
            };
            if action != "add" && !ids.contains(&id) {
                return Err(AppError::not_found(t("err.notFound")));
            }
            if action == "remove" {
                ids.remove(&id);
            } else {
                ids.insert(id);
            }
            let enabled = action == "add" || action == "enable";
            let now = chrono::Utc::now();
            state
                .db
                .execute(
                    r#"UPDATE "Node" SET "pingEnabled" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![enabled, now, id],
                )
                .await?;
            let mut next_ids: Vec<i32> = ids.into_iter().collect();
            next_ids.sort_unstable();
            state
                .settings
                .set_setting("ping", json!({ "nodeIds": next_ids }))
                .await
                .map_err(AppError::internal)?;
            if enabled && current.enabled {
                let _ = state.kv.set_ex(&ping_run_key(id), "1", 3600).await;
            } else {
                let _ = state.kv.del(&ping_run_key(id)).await;
            }
            Ok(node_name)
        })
        .await
}

pub async fn sync_ping_object(state: &AppState, id: i32, enabled: bool) -> Result<(), AppError> {
    state
        .kv
        .with_app_lock(PING_SETTINGS_LOCK, 15_000, || async {
            let settings = get_ping_settings(state, true).await;
            if enabled {
                if let Some(mut list) = settings.node_ids {
                    if !list.contains(&id) {
                        list.push(id);
                        state
                            .settings
                            .set_setting("ping", json!({ "nodeIds": list }))
                            .await
                            .map_err(AppError::internal)?;
                    }
                }
            }
            if enabled && settings.enabled {
                let _ = state.kv.set_ex(&ping_run_key(id), "1", 3600).await;
            } else {
                let _ = state.kv.del(&ping_run_key(id)).await;
            }
            Ok(())
        })
        .await
}
