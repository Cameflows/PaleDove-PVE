use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use chrono::{TimeZone, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::Db;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::ip::{is_ipv4, is_ipv6};
use crate::kv::KvStore;
use crate::services::agent::get_host_report;
use crate::services::models::{InstanceRow, NodeEgressRow, NodeRow};
use crate::shared::is_nat_type;
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireguardConfig {
    #[serde(default)]
    pub private_key: String,
    pub address: String,
    pub peer_public_key: String,
    #[serde(default)]
    pub preshared_key: String,
    pub endpoint: String,
    #[serde(default = "default_mtu")]
    pub mtu: i32,
    #[serde(default = "default_keepalive")]
    pub keepalive: i32,
}

fn default_mtu() -> i32 { 1420 }
fn default_keepalive() -> i32 { 25 }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyConfig {
    pub host: String,
    pub port: i32,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

/// 系统内置支持的服务图标键（与前端 EgressServiceIcon 保持一致）
pub const BUILTIN_EGRESS_SERVICES: &[&str] = &[
    "claude",
    "gemini",
    "google-play",
    "google-search",
    "openai",
    "youtube",
    "netflix",
    "disney",
    "tiktok",
    "spotify",
    "copilot",
    "xai",
    "apple",
    "bahamut",
    "dazn",
    "steam",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressInput {
    pub name: String,
    pub r#type: String,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub sort_order: i32,
    pub remark: Option<String>,
    pub wireguard: Option<WireguardConfig>,
    pub proxy: Option<ProxyConfig>,
}

fn default_true() -> bool { true }

fn normalize_country(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let upper = s.to_ascii_uppercase();
    if upper.len() != 2 || !upper.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Some(upper))
}

fn normalize_tags(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        let s: String = item.trim().chars().take(24).collect();
        if s.is_empty() || !seen.insert(s.clone()) {
            continue;
        }
        out.push(s);
        if out.len() >= 8 {
            break;
        }
    }
    out
}

fn normalize_services(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in raw {
        let key = item.trim().to_ascii_lowercase();
        if BUILTIN_EGRESS_SERVICES.contains(&key.as_str()) && seen.insert(key.clone()) {
            out.push(key);
            if out.len() >= 24 {
                break;
            }
        }
    }
    out
}

pub fn egress_string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|i| i.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 面向订购页展示的公开出口信息（严禁包含任何密钥、账号密码或代理端点）
pub fn to_public_egress(e: &NodeEgressRow) -> Value {
    json!({
        "id": e.id,
        "name": e.name,
        "country": e.country,
        "tags": egress_string_list(e.tags.as_ref()),
        "services": egress_string_list(e.services.as_ref()),
        "remark": e.remark,
    })
}

/// 批量加载一组宿主机下已启用的智能分流出口
pub async fn enabled_egresses_by_node(
    db: &Db,
    node_ids: &HashSet<i32>,
) -> Result<HashMap<i32, Vec<NodeEgressRow>>, AppError> {
    let mut out: HashMap<i32, Vec<NodeEgressRow>> = HashMap::new();
    if node_ids.is_empty() {
        return Ok(out);
    }
    let rows = db
        .query_all(
            r#"SELECT * FROM "NodeEgress" WHERE "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?;
    for r in rows {
        let e = NodeEgressRow::from_row(&r);
        if node_ids.contains(&e.node_id) {
            out.entry(e.node_id).or_default().push(e);
        }
    }
    Ok(out)
}

fn valid_wg_key(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw480]=$").unwrap())
        .is_match(v)
}

fn valid_host(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    if v.is_empty() || v.len() > 253 {
        return false;
    }
    RE.get_or_init(|| {
        Regex::new(r"^([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)*[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$").unwrap()
    })
    .is_match(v)
}

fn valid_cidr_item(v: &str) -> bool {
    let Some((ip, len)) = v.split_once('/') else { return false };
    let Ok(p) = len.parse::<u16>() else { return false };
    if is_ipv4(ip) {
        p <= 32
    } else {
        is_ipv6(ip) && p <= 128
    }
}

fn valid_endpoint(v: &str) -> bool {
    static V6_RE: OnceLock<Regex> = OnceLock::new();
    static V4_RE: OnceLock<Regex> = OnceLock::new();
    let v6 = V6_RE.get_or_init(|| Regex::new(r"^\[([0-9a-fA-F:]+)\]:(\d{1,5})$").unwrap());
    let v4 = V4_RE.get_or_init(|| Regex::new(r"^([^:\s]+):(\d{1,5})$").unwrap());
    if let Some(c) = v6.captures(v) {
        let port: u32 = c[2].parse().unwrap_or(0);
        return is_ipv6(&c[1]) && (1..=65535).contains(&port);
    }
    if let Some(c) = v4.captures(v) {
        let port: u32 = c[2].parse().unwrap_or(0);
        return (is_ipv4(&c[1]) || valid_host(&c[1])) && (1..=65535).contains(&port);
    }
    false
}

fn build_config_json(
    input: &EgressInput,
    prev_val: Option<&Value>,
    prev_type: Option<&str>,
) -> Result<Value, AppError> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 32 {
        return Err(AppError::bad_request(t("egress.nameRequired")));
    }
    if !matches!(input.r#type.as_str(), "WIREGUARD" | "SOCKS5" | "HTTP") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let same_prev = if prev_type == Some(input.r#type.as_str()) {
        prev_val
    } else {
        None
    };

    if input.r#type == "WIREGUARD" {
        let wg = input
            .wireguard
            .as_ref()
            .ok_or_else(|| AppError::bad_request(t("egress.wgRequired")))?;
        if !wg.private_key.trim().is_empty() && !valid_wg_key(wg.private_key.trim()) {
            return Err(AppError::bad_request(t("egress.wgKeyInvalid")));
        }
        if !valid_wg_key(wg.peer_public_key.trim()) {
            return Err(AppError::bad_request(t("egress.wgKeyInvalid")));
        }
        if !wg.preshared_key.trim().is_empty() && !valid_wg_key(wg.preshared_key.trim()) {
            return Err(AppError::bad_request(t("egress.wgKeyInvalid")));
        }
        let addrs: Vec<&str> = wg
            .address
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if addrs.is_empty() || !addrs.iter().all(|a| valid_cidr_item(a)) {
            return Err(AppError::bad_request(t("egress.wgAddressInvalid")));
        }
        if !valid_endpoint(wg.endpoint.trim()) {
            return Err(AppError::bad_request(t("egress.wgEndpointInvalid")));
        }
        if !(1280..=1500).contains(&wg.mtu) || !(0..=300).contains(&wg.keepalive) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        let prev_wg: Option<WireguardConfig> =
            same_prev.and_then(|v| serde_json::from_value(v.clone()).ok());
        let private_key = if !wg.private_key.trim().is_empty() {
            wg.private_key.trim().to_string()
        } else {
            prev_wg.as_ref().map(|p| p.private_key.clone()).unwrap_or_default()
        };
        if private_key.is_empty() {
            return Err(AppError::bad_request(t("egress.wgKeyRequired")));
        }
        let preshared_key = if !wg.preshared_key.trim().is_empty() {
            wg.preshared_key.trim().to_string()
        } else {
            prev_wg.as_ref().map(|p| p.preshared_key.clone()).unwrap_or_default()
        };
        let cfg = WireguardConfig {
            private_key,
            address: addrs.join(", "),
            peer_public_key: wg.peer_public_key.trim().to_string(),
            preshared_key,
            endpoint: wg.endpoint.trim().to_string(),
            mtu: wg.mtu,
            keepalive: wg.keepalive,
        };
        return serde_json::to_value(cfg).map_err(AppError::internal);
    }

    let px = input
        .proxy
        .as_ref()
        .ok_or_else(|| AppError::bad_request(t("egress.proxyRequired")))?;
    let host = px.host.trim();
    if !(is_ipv4(host) || valid_host(host)) {
        return Err(AppError::bad_request(t("egress.proxyHostInvalid")));
    }
    if !(1..=65535).contains(&px.port) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let prev_px: Option<ProxyConfig> =
        same_prev.and_then(|v| serde_json::from_value(v.clone()).ok());
    let username = px.username.trim().to_string();
    let password = if !px.password.is_empty() {
        px.password.clone()
    } else if !username.is_empty() {
        prev_px.map(|p| p.password).unwrap_or_default()
    } else {
        String::new()
    };
    serde_json::to_value(ProxyConfig {
        host: host.to_string(),
        port: px.port,
        username,
        password,
    })
    .map_err(AppError::internal)
}

fn version_key(node_id: i32) -> String {
    format!("egress:ver:{node_id}")
}

fn status_key(node_id: i32) -> String {
    format!("egress:status:{node_id}")
}

pub async fn bump_egress_version(kv: &KvStore, node_id: i32) -> i64 {
    kv.incr(&version_key(node_id)).await.unwrap_or(1)
}

pub async fn egress_version(kv: &KvStore, node_id: i32) -> i64 {
    kv.get(&version_key(node_id))
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredEgressStatus {
    pub version: i64,
    pub applied_at: String,
    pub error: Option<String>,
    pub items: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportedEgressItem {
    pub id: i32,
    pub ok: bool,
    pub error: Option<String>,
    pub handshake_at: Option<i64>,
    pub rx: Option<f64>,
    pub tx: Option<f64>,
    pub latency: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportedEgressStatus {
    pub version: i64,
    pub error: Option<String>,
    #[serde(default)]
    pub items: Vec<ReportedEgressItem>,
}

pub async fn save_egress_status(kv: &KvStore, node_id: i32, report: ReportedEgressStatus) {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut items = HashMap::new();
    for i in report.items {
        let hs = i.handshake_at.and_then(|ts| {
            if ts > 0 {
                Utc.timestamp_opt(ts, 0)
                    .single()
                    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            } else {
                None
            }
        });
        items.insert(
            i.id.to_string(),
            json!({
                "ok": i.ok,
                "error": i.error,
                "handshakeAt": hs,
                "rx": i.rx.filter(|v| v.is_finite() && *v >= 0.0).map(|v| v.round() as i64).unwrap_or(0),
                "tx": i.tx.filter(|v| v.is_finite() && *v >= 0.0).map(|v| v.round() as i64).unwrap_or(0),
                "latency": i.latency,
                "checkedAt": now,
            }),
        );
    }
    let stored = StoredEgressStatus {
        version: report.version,
        applied_at: now,
        error: report.error,
        items,
    };
    if let Ok(raw) = serde_json::to_string(&stored) {
        let _ = kv.set_ex(&status_key(node_id), &raw, 7 * 86400).await;
    }
}

async fn load_status(kv: &KvStore, node_id: i32) -> Option<StoredEgressStatus> {
    let raw = kv.get(&status_key(node_id)).await.ok()??;
    serde_json::from_str(&raw).ok()
}

fn read_config(state: &AppState, row: &NodeEgressRow) -> Result<Value, AppError> {
    let plain = state
        .crypto
        .decrypt(&row.config_enc)
        .map_err(AppError::internal)?;
    serde_json::from_str(&plain).map_err(AppError::internal)
}

pub async fn admin_node_egress(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT e.*, (SELECT COUNT(*) FROM "Instance" i WHERE i."egressId" = e."id" AND i."status" NOT IN ('DELETED', 'DELETING')) AS "instCount"
               FROM "NodeEgress" e
               WHERE e."nodeId" = $1
               ORDER BY e."sortOrder" ASC, e."id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let version = egress_version(&state.kv, node.id).await;
    let status = load_status(&state.kv, node.id).await;
    let report = get_host_report(&state.kv, node.id).await;

    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let e = NodeEgressRow::from_row(&r);
        let inst_count = r.i64("instCount");
        let cfg = read_config(state, &e).unwrap_or_else(|_| json!({}));
        let wg = if e.r#type == "WIREGUARD" {
            let parsed: Option<WireguardConfig> = serde_json::from_value(cfg.clone()).ok();
            parsed.map(|w| {
                json!({
                    "address": w.address,
                    "peerPublicKey": w.peer_public_key,
                    "endpoint": w.endpoint,
                    "mtu": w.mtu,
                    "keepalive": w.keepalive,
                    "hasPrivateKey": !w.private_key.is_empty(),
                    "hasPresharedKey": !w.preshared_key.is_empty(),
                })
            })
        } else {
            None
        };
        let px = if e.r#type != "WIREGUARD" {
            let parsed: Option<ProxyConfig> = serde_json::from_value(cfg).ok();
            parsed.map(|p| {
                json!({
                    "host": p.host,
                    "port": p.port,
                    "username": p.username,
                    "hasPassword": !p.password.is_empty(),
                })
            })
        } else {
            None
        };
        let st = status
            .as_ref()
            .and_then(|s| s.items.get(&e.id.to_string()))
            .cloned();
        items.push(json!({
            "id": e.id,
            "name": e.name,
            "type": e.r#type,
            "country": e.country,
            "tags": egress_string_list(e.tags.as_ref()),
            "services": egress_string_list(e.services.as_ref()),
            "enabled": e.enabled,
            "sortOrder": e.sort_order,
            "remark": e.remark,
            "wireguard": wg,
            "proxy": px,
            "instanceCount": inst_count,
            "status": st,
        }));
    }

    Ok(json!({
        "enabled": node.egress_enabled,
        "version": version,
        "appliedVersion": status.as_ref().map(|s| s.version),
        "appliedAt": status.as_ref().map(|s| s.applied_at.clone()),
        "applyError": status.as_ref().and_then(|s| s.error.clone()),
        "agent": {
            "online": report.as_ref().is_some_and(|r| r.online),
            "supported": report.as_ref().is_some_and(|r| r.capabilities.iter().any(|c| c == "egress")),
        },
        "items": items,
    }))
}

pub async fn create_egress(
    state: &AppState,
    node: &NodeRow,
    input: EgressInput,
) -> Result<NodeEgressRow, AppError> {
    let cfg = build_config_json(&input, None, None)?;
    let country = normalize_country(input.country.as_deref())?;
    let tags = json!(normalize_tags(&input.tags));
    let services = json!(normalize_services(&input.services));
    let enc = state
        .crypto
        .encrypt(&serde_json::to_string(&cfg).map_err(AppError::internal)?)
        .map_err(AppError::internal)?;
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "NodeEgress" ("nodeId", "name", "type", "country", "tags", "services", "enabled", "sortOrder", "remark", "configEnc", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
               RETURNING *"#,
            db_params![
                node.id,
                input.name.trim().to_string(),
                input.r#type,
                country,
                tags,
                services,
                input.enabled,
                input.sort_order,
                input.remark.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                enc,
                now,
                now
            ],
        )
        .await?;
    bump_egress_version(&state.kv, node.id).await;
    Ok(NodeEgressRow::from_row(&row))
}

pub async fn update_egress(
    state: &AppState,
    node: &NodeRow,
    id: i32,
    input: EgressInput,
) -> Result<NodeEgressRow, AppError> {
    let existing = state
        .db
        .query_opt(
            r#"SELECT * FROM "NodeEgress" WHERE "id" = $1 AND "nodeId" = $2"#,
            db_params![id, node.id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("egress.notFound")))?;
    let existing = NodeEgressRow::from_row(&existing);
    let prev_cfg = read_config(state, &existing)?;
    let cfg = build_config_json(&input, Some(&prev_cfg), Some(&existing.r#type))?;
    let country = normalize_country(input.country.as_deref())?;
    let tags = json!(normalize_tags(&input.tags));
    let services = json!(normalize_services(&input.services));
    let enc = state
        .crypto
        .encrypt(&serde_json::to_string(&cfg).map_err(AppError::internal)?)
        .map_err(AppError::internal)?;
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"UPDATE "NodeEgress"
               SET "name" = $1, "type" = $2, "country" = $3, "tags" = $4, "services" = $5,
                   "enabled" = $6, "sortOrder" = $7, "remark" = $8, "configEnc" = $9, "updatedAt" = $10
               WHERE "id" = $11
               RETURNING *"#,
            db_params![
                input.name.trim().to_string(),
                input.r#type,
                country,
                tags,
                services,
                input.enabled,
                input.sort_order,
                input.remark.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                enc,
                now,
                id
            ],
        )
        .await?;
    bump_egress_version(&state.kv, node.id).await;
    Ok(NodeEgressRow::from_row(&row))
}

pub async fn delete_egress(state: &AppState, node: &NodeRow, id: i32) -> Result<(), AppError> {
    let n = state
        .db
        .execute(
            r#"DELETE FROM "NodeEgress" WHERE "id" = $1 AND "nodeId" = $2"#,
            db_params![id, node.id],
        )
        .await?;
    if n == 0 {
        return Err(AppError::not_found(t("egress.notFound")));
    }
    bump_egress_version(&state.kv, node.id).await;
    Ok(())
}

pub async fn agent_egress_config(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let version = egress_version(&state.kv, node.id).await;
    if !node.egress_enabled {
        return Ok(json!({
            "version": version,
            "enabled": false,
            "bypass": [],
            "egresses": [],
            "instances": [],
        }));
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "NodeEgress" WHERE "nodeId" = $1 AND "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let mut egresses = Vec::new();
    let mut enabled_ids = Vec::new();
    for r in rows {
        let e = NodeEgressRow::from_row(&r);
        let cfg = read_config(state, &e)?;
        enabled_ids.push(e.id);
        if e.r#type == "WIREGUARD" {
            egresses.push(json!({
                "id": e.id,
                "name": e.name,
                "type": "WIREGUARD",
                "wireguard": cfg,
            }));
        } else {
            egresses.push(json!({
                "id": e.id,
                "name": e.name,
                "type": e.r#type,
                "proxy": cfg,
            }));
        }
    }
    let inst_rows = state
        .db
        .query_all(
            r#"SELECT "name", "privateIp", "egressId" FROM "Instance"
               WHERE "nodeId" = $1 AND "egressId" IS NOT NULL AND "privateIp" IS NOT NULL AND "status" NOT IN ('DELETED', 'DELETING')
               ORDER BY "id" ASC"#,
            db_params![node.id],
        )
        .await?;
    let instances: Vec<Value> = inst_rows
        .into_iter()
        .filter_map(|r| {
            let eid = r.opt_i32("egressId")?;
            if !enabled_ids.contains(&eid) {
                return None;
            }
            Some(json!({
                "name": r.str("name"),
                "ip": r.str("privateIp"),
                "egressId": eid,
            }))
        })
        .collect();
    let bypass: Vec<String> = node
        .nat_cidr
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!node.nat_cidr_install.is_empty()).then_some(node.nat_cidr_install.as_str()))
        .map(ToString::to_string)
        .into_iter()
        .collect();
    Ok(json!({
        "version": version,
        "enabled": true,
        "bypass": bypass,
        "egresses": egresses,
        "instances": instances,
    }))
}

pub async fn instance_egress(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
) -> Result<Value, AppError> {
    let usable = node.egress_enabled && is_nat_type(&inst.r#type) && inst.private_ip.is_some();
    if !usable {
        return Ok(json!({
            "available": false,
            "current": inst.egress_id,
            "options": [],
        }));
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "NodeEgress" WHERE "nodeId" = $1 AND "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![inst.node_id],
        )
        .await?;
    let status = load_status(&state.kv, inst.node_id).await;
    let options: Vec<Value> = rows
        .iter()
        .map(|r| {
            let e = NodeEgressRow::from_row(r);
            let ok = status
                .as_ref()
                .and_then(|s| s.items.get(&e.id.to_string()))
                .and_then(|v| v.get("ok"))
                .and_then(|b| b.as_bool());
            json!({
                "id": e.id,
                "name": e.name,
                "type": e.r#type,
                "country": e.country,
                "tags": egress_string_list(e.tags.as_ref()),
                "services": egress_string_list(e.services.as_ref()),
                "remark": e.remark,
                "ok": ok,
            })
        })
        .collect();
    Ok(json!({
        "available": !options.is_empty(),
        "current": inst.egress_id,
        "options": options,
    }))
}

pub async fn set_instance_egress(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    egress_id: Option<i32>,
) -> Result<(), AppError> {
    if let Some(eid) = egress_id {
        if !node.egress_enabled || !is_nat_type(&inst.r#type) || inst.private_ip.is_none() {
            return Err(AppError::bad_request(t("egress.unavailable")));
        }
        let exists = state
            .db
            .query_opt(
                r#"SELECT "id" FROM "NodeEgress" WHERE "id" = $1 AND "nodeId" = $2 AND "enabled" = true"#,
                db_params![eid, inst.node_id],
            )
            .await?;
        if exists.is_none() {
            return Err(AppError::not_found(t("egress.notFound")));
        }
    }
    if inst.egress_id == egress_id {
        return Ok(());
    }
    state
        .db
        .execute(
            r#"UPDATE "Instance" SET "egressId" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![egress_id, Utc::now(), inst.id],
        )
        .await?;
    bump_egress_version(&state.kv, inst.node_id).await;
    Ok(())
}
