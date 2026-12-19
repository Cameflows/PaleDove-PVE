use std::collections::HashMap;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::crypto::{random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::ip::{format_ipv6_cidr, is_ipv4, parse_cidr, parse_ipv6_cidr};
use crate::pve::client::fetch_server_fingerprint as pve_fetch_fp;
use crate::pve::types::{build_endpoint, normalize_fingerprint, PveStoragePoolCreate};
use crate::pve::NodeConn;
use crate::services::agent::install_script::{render_node_install_script, NodeInstallOptions};
use crate::services::agent::issue_agent_install_token;
use crate::services::models::{find_node_by_id, NodeRow};
use crate::services::node_architecture::cache_node_architecture;
use crate::shared::has_ipv6_mode;
use crate::state::AppState;

const TOKEN_TTL_SECS: i64 = 24 * 3600;

pub async fn fetch_server_fingerprint(endpoint: &str) -> Result<String, AppError> {
    if !endpoint.starts_with("https://") {
        return Err(AppError::bad_request(t("node.httpsOnlyFingerprint")));
    }
    pve_fetch_fp(endpoint)
        .await
        .map_err(|e| AppError::bad_request(e.message))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResult {
    pub trusted: bool,
    pub server_name: String,
    pub pve_node: String,
    pub version: String,
    pub nat_cidr: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectCredentials {
    pub pve_node: Option<String>,
    pub pve_token_id: Option<String>,
    pub pve_token_secret: Option<String>,
}

pub async fn connect_node(
    state: &AppState,
    mut node: NodeRow,
    creds: Option<ConnectCredentials>,
) -> Result<ConnectResult, AppError> {
    if node.endpoint.is_empty() {
        return Err(AppError::bad_request(t("node.notInstalled")));
    }
    state.pve.invalidate(node.id).await;
    if let Some(c) = creds {
        if c.pve_node.is_some() || c.pve_token_id.is_some() || c.pve_token_secret.is_some() {
            let pve_node = c.pve_node.unwrap_or_else(|| node.pve_node.clone());
            let pve_token_id = c.pve_token_id.unwrap_or_else(|| node.pve_token_id.clone());
            let enc = match c.pve_token_secret {
                Some(s) => Some(state.crypto.encrypt(&s).map_err(AppError::internal)?),
                None => node.pve_token_secret_enc.clone(),
            };
            let row = state
                .db
                .query_one(
                    r#"UPDATE "Node" SET "pveNode" = $1, "pveTokenId" = $2, "pveTokenSecretEnc" = $3, "updatedAt" = $4 WHERE "id" = $5 RETURNING *"#,
                    db_params![pve_node, pve_token_id, enc, Utc::now(), node.id],
                )
                .await?;
            node = NodeRow::from_row(&row);
        }
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let mut warnings = Vec::new();
    match pve.get_server().await {
        Ok(server) => {
            let mut nat_cidr: Option<String> = None;
            match pve.get_network(&node.nat_network).await {
                Ok(net) => match net.cidr.as_deref() {
                    Some(v4) if !v4.is_empty() && v4 != "none" => {
                        if parse_cidr(v4).is_ok() {
                            nat_cidr = Some(v4.to_string());
                        } else {
                            warnings.push(t_vars("node.networkNoIpv4", &[("network", &node.nat_network)]));
                        }
                    }
                    _ => warnings.push(t_vars("node.networkNoIpv4", &[("network", &node.nat_network)])),
                },
                Err(e) => warnings.push(t_vars(
                    "node.networkReadFailed",
                    &[("network", &node.nat_network), ("message", &e.message)],
                )),
            }
            if let Err(e) = pve.get_storage_pool(&node.storage_pool).await {
                warnings.push(t_vars(
                    "node.poolUnavailable",
                    &[("pool", &node.storage_pool), ("message", &e.message)],
                ));
            }
            let next_pve_node = if server.pve_node.is_empty() {
                node.pve_node.clone()
            } else {
                server.pve_node.clone()
            };
            let next_ver = if server.version.is_empty() {
                node.pve_version.clone()
            } else {
                Some(server.version.clone())
            };
            let next_cidr = nat_cidr.clone().or(node.nat_cidr.clone());
            let now = Utc::now();
            state
                .db
                .execute(
                    r#"UPDATE "Node"
                       SET "status" = 'ONLINE', "lastCheckedAt" = $1, "lastError" = NULL,
                           "pveNode" = $2, "pveVersion" = $3, "natCidr" = $4, "updatedAt" = $5
                       WHERE "id" = $6"#,
                    db_params![now, next_pve_node.clone(), next_ver, next_cidr, now, node.id],
                )
                .await?;
            cache_node_architecture(&state.db, &state.kv, node.id, Some(&server.arch), false).await;
            Ok(ConnectResult {
                trusted: true,
                server_name: server.pve_node.clone(),
                pve_node: server.pve_node,
                version: server.version,
                nat_cidr,
                warnings,
            })
        }
        Err(e) => {
            let now = Utc::now();
            let err_clip: String = e.message.chars().take(500).collect();
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Node" SET "status" = 'OFFLINE', "lastCheckedAt" = $1, "lastError" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                    db_params![now, err_clip, now, node.id],
                )
                .await;
            Err(AppError::from(e))
        }
    }
}

pub async fn issue_install_token(
    state: &AppState,
    node_id: i32,
    regenerate: bool,
) -> Result<(String, DateTime<Utc>), AppError> {
    let node = find_node_by_id(&state.db, node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let now = Utc::now();
    if !regenerate {
        if let (Some(enc), Some(exp)) = (&node.install_token_enc, node.install_token_expires) {
            if exp > now + chrono::Duration::hours(1) {
                if let Ok(tok) = state.crypto.decrypt(enc) {
                    return Ok((tok, exp));
                }
            }
        }
    }
    let token = random_token(24);
    let expires_at = now + chrono::Duration::seconds(TOKEN_TTL_SECS);
    let hash = sha256_hex(&token);
    let enc = state.crypto.encrypt(&token).map_err(AppError::internal)?;
    state
        .db
        .execute(
            r#"UPDATE "Node" SET "installTokenHash" = $1, "installTokenEnc" = $2, "installTokenExpires" = $3, "updatedAt" = $4 WHERE "id" = $5"#,
            db_params![hash, enc, expires_at, now, node_id],
        )
        .await?;
    Ok((token, expires_at))
}

pub async fn node_by_install_token(state: &AppState, token: &str) -> Result<NodeRow, AppError> {
    let hash = sha256_hex(token);
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "Node" WHERE "installTokenHash" = $1"#,
            db_params![hash],
        )
        .await?
        .ok_or_else(|| AppError::unauthorized(t("install.tokenInvalid")))?;
    let node = NodeRow::from_row(&row);
    if node.install_token_expires.is_none_or(|e| e < Utc::now()) {
        return Err(AppError::unauthorized(t("install.tokenInvalid")));
    }
    Ok(node)
}

pub async fn node_install_script(
    state: &AppState,
    node: &NodeRow,
    token: &str,
    panel_url: &str,
    locale: &str,
) -> Result<String, AppError> {
    let (agent_tok, _) = issue_agent_install_token(state, node.id).await?;
    render_node_install_script(NodeInstallOptions {
        templates_dir: &state.config.templates_directory,
        panel_url,
        token,
        node_name: &node.name,
        api_port: node.api_port,
        pve_node: &node.pve_node,
        pool_name: &node.storage_pool,
        template_storage: &node.template_storage,
        storage_driver: &node.storage_driver,
        storage_source: node.storage_source.as_deref(),
        storage_size: &node.storage_size,
        nat_network: &node.nat_network,
        nat_cidr: &node.nat_cidr_install,
        port_range_start: node.port_range_start,
        port_range_end: node.port_range_end,
        public_ip: &node.public_ip,
        ipv6: has_ipv6_mode(&node.network_mode),
        ipv6_parent: &node.ipv6_parent,
        panel_cert: None,
        agent_install_token: Some(&agent_tok),
        install_agent: node.install_agent,
        install_firewall: node.install_firewall,
        enable_firewall_rules: node.enable_firewall_rules,
        locale,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterNodeInput {
    pub token: String,
    pub fingerprint: String,
    pub public_ip: String,
    pub port: i32,
    pub pve_node: Option<String>,
    pub pve_token_id: Option<String>,
    pub pve_token_secret: Option<String>,
    pub version: Option<String>,
    pub ipv6_address: Option<String>,
    pub ipv6_interface: Option<String>,
    pub storage_pool: Option<String>,
    pub template_storage: Option<String>,
    pub storage_driver: Option<String>,
    pub storage_source: Option<String>,
    pub storage_size: Option<String>,
    pub install_agent: Option<bool>,
    pub install_firewall: Option<bool>,
    pub enable_firewall_rules: Option<bool>,
}

pub async fn register_node(
    state: &AppState,
    input: RegisterNodeInput,
) -> Result<(NodeRow, Option<ConnectResult>, Option<String>, Option<(String, String)>), AppError> {
    let node = node_by_install_token(state, &input.token).await?;
    let detected_v6 = if has_ipv6_mode(&node.network_mode) && node.ipv6_subnet.is_empty() {
        input.ipv6_address.as_deref().and_then(|addr| {
            let c = parse_ipv6_cidr(addr).ok()?;
            if c.prefix > 124 {
                return None;
            }
            let parent = if !node.ipv6_parent.is_empty() {
                node.ipv6_parent.clone()
            } else {
                input.ipv6_interface.clone().unwrap_or_default()
            };
            Some((format_ipv6_cidr(c), parent))
        })
    } else {
        None
    };

    let endpoint = if node.endpoint.is_empty() {
        build_endpoint(&input.public_ip, input.port.clamp(1, 65535) as u16)
    } else {
        node.endpoint.clone()
    };
    let pub_ip = if node.public_ip.is_empty() && is_ipv4(&input.public_ip) {
        input.public_ip.clone()
    } else {
        node.public_ip.clone()
    };
    let fp = normalize_fingerprint(Some(&input.fingerprint));
    let pve_node = input.pve_node.filter(|s| !s.is_empty()).unwrap_or_else(|| node.pve_node.clone());
    let pve_token_id = input.pve_token_id.filter(|s| !s.is_empty()).unwrap_or_else(|| node.pve_token_id.clone());
    let pve_token_secret_enc = match input.pve_token_secret.filter(|s| !s.is_empty()) {
        Some(s) => Some(state.crypto.encrypt(&s).map_err(AppError::internal)?),
        None => node.pve_token_secret_enc.clone(),
    };
    let (v6_sub, v6_par) = match &detected_v6 {
        Some((s, p)) => (s.clone(), p.clone()),
        None => (node.ipv6_subnet.clone(), node.ipv6_parent.clone()),
    };
    let now = Utc::now();
    let updated_row = state
        .db
        .query_one(
            r#"UPDATE "Node"
               SET "ipv6Subnet" = $1, "ipv6Parent" = $2, "pveNode" = $3, "pveTokenId" = $4, "pveTokenSecretEnc" = $5,
                   "storagePool" = $6, "templateStorage" = $7, "storageDriver" = $8, "storageSource" = $9, "storageSize" = $10,
                   "installAgent" = $11, "installFirewall" = $12, "enableFirewallRules" = $13,
                   "endpoint" = $14, "serverFingerprint" = $15, "publicIp" = $16, "apiPort" = $17, "pveVersion" = $18,
                   "installedAt" = $19, "installTokenHash" = NULL, "installTokenEnc" = NULL, "installTokenExpires" = NULL,
                   "natCidr" = NULL, "status" = 'UNKNOWN', "updatedAt" = $20
               WHERE "id" = $21
               RETURNING *"#,
            db_params![
                v6_sub,
                v6_par,
                pve_node,
                pve_token_id,
                pve_token_secret_enc,
                input.storage_pool.unwrap_or(node.storage_pool),
                input.template_storage.unwrap_or(node.template_storage),
                input.storage_driver.unwrap_or(node.storage_driver),
                input.storage_source.or(node.storage_source),
                input.storage_size.filter(|s| !s.is_empty()).unwrap_or(node.storage_size),
                input.install_agent.unwrap_or(node.install_agent),
                input.install_firewall.unwrap_or(node.install_firewall),
                input.enable_firewall_rules.unwrap_or(node.enable_firewall_rules),
                endpoint,
                fp,
                pub_ip,
                input.port,
                input.version,
                now,
                now,
                node.id
            ],
        )
        .await?;
    let updated = NodeRow::from_row(&updated_row);
    state.pve.invalidate(updated.id).await;
    match connect_node(state, updated.clone(), None).await {
        Ok(res) => Ok((updated, Some(res), None, detected_v6)),
        Err(e) => Ok((updated, None, Some(e.message), detected_v6)),
    }
}

pub async fn verify_node(
    state: &AppState,
    node: &NodeRow,
    creds: Option<ConnectCredentials>,
) -> Result<ConnectResult, AppError> {
    if node.endpoint.is_empty() {
        return Err(AppError::bad_request(t("node.notInstalled")));
    }
    let mut fp = node.server_fingerprint.clone();
    let token_id = creds
        .as_ref()
        .and_then(|c| c.pve_token_id.clone())
        .unwrap_or_else(|| node.pve_token_id.clone());
    let plain_secret = creds.as_ref().and_then(|c| c.pve_token_secret.clone());
    let pve_node = creds
        .as_ref()
        .and_then(|c| c.pve_node.clone())
        .unwrap_or_else(|| node.pve_node.clone());
    if fp.is_none() && node.endpoint.starts_with("https://") {
        fp = Some(fetch_server_fingerprint(&node.endpoint).await?);
    }
    let conn = NodeConn {
        id: node.id,
        endpoint: node.endpoint.clone(),
        pve_node: pve_node.clone(),
        pve_token_id: token_id.clone(),
        pve_token_secret_enc: node.pve_token_secret_enc.clone(),
        server_fingerprint: fp.clone(),
    };
    let client = state.pve.create_client(&conn, plain_secret.as_deref());
    let server = client
        .get_server()
        .await
        .map_err(|e| AppError::bad_request(e.message))?;
    let detected_node = if server.pve_node.is_empty() {
        pve_node
    } else {
        server.pve_node
    };
    let enc = match plain_secret {
        Some(s) => Some(state.crypto.encrypt(&s).map_err(AppError::internal)?),
        None => node.pve_token_secret_enc.clone(),
    };
    let now = Utc::now();
    let pending = node.status == "PENDING";
    let next_status = if pending { "UNKNOWN" } else { node.status.as_str() };
    let installed_at = if pending {
        Some(node.installed_at.unwrap_or(now))
    } else {
        node.installed_at
    };
    let updated_row = if pending {
        state
            .db
            .query_one(
                r#"UPDATE "Node"
                   SET "serverFingerprint" = $1, "pveNode" = $2, "pveTokenId" = $3, "pveTokenSecretEnc" = $4,
                       "status" = $5, "installedAt" = $6, "installTokenHash" = NULL, "installTokenEnc" = NULL,
                       "installTokenExpires" = NULL, "updatedAt" = $7
                   WHERE "id" = $8
                   RETURNING *"#,
                db_params![fp, detected_node, token_id, enc, next_status, installed_at, now, node.id],
            )
            .await?
    } else {
        state
            .db
            .query_one(
                r#"UPDATE "Node"
                   SET "serverFingerprint" = $1, "pveNode" = $2, "pveTokenId" = $3, "pveTokenSecretEnc" = $4, "updatedAt" = $5
                   WHERE "id" = $6
                   RETURNING *"#,
                db_params![fp, detected_node, token_id, enc, now, node.id],
            )
            .await?
    };
    connect_node(state, NodeRow::from_row(&updated_row), None).await
}

pub fn country_name(code: &str, locale: &str) -> String {
    match (locale, code) {
        ("zh-CN", "HK") => "香港".to_string(),
        ("zh-CN", "MO") => "澳门".to_string(),
        ("zh-CN", "TW") => "台湾".to_string(),
        ("zh-CN", "CN") => "中国".to_string(),
        ("zh-CN", "JP") => "日本".to_string(),
        ("zh-CN", "SG") => "新加坡".to_string(),
        ("zh-CN", "US") => "美国".to_string(),
        ("zh-CN", "DE") => "德国".to_string(),
        ("zh-CN", "GB") => "英国".to_string(),
        ("zh-CN", "KR") => "韩国".to_string(),
        ("zh-CN", "NL") => "荷兰".to_string(),
        ("zh-CN", "FR") => "法国".to_string(),
        ("zh-TW", "HK") => "香港".to_string(),
        ("zh-TW", "MO") => "澳門".to_string(),
        ("zh-TW", "TW") => "台灣".to_string(),
        ("en", "HK") => "Hong Kong".to_string(),
        ("en", "SG") => "Singapore".to_string(),
        ("en", "JP") => "Japan".to_string(),
        ("en", "US") => "United States".to_string(),
        ("en", "DE") => "Germany".to_string(),
        ("en", "CN") => "China".to_string(),
        _ => code.to_string(),
    }
}

pub fn is_auto_region(region: &str, code: &str) -> bool {
    ["zh-CN", "zh-TW", "en"]
        .iter()
        .any(|l| country_name(code, l) == region)
}

pub async fn get_node_resources(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    if node.endpoint.is_empty() {
        return Err(AppError::bad_request(t("node.notInstalled")));
    }
    let cache_key = format!("node:resources:{}", node.id);
    if let Ok(Some(cached)) = state.kv.get(&cache_key).await {
        if let Ok(v) = serde_json::from_str::<Value>(&cached) {
            return Ok(v);
        }
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let (server_r, res_r, insts_r) =
        tokio::join!(pve.get_server(), pve.get_resources(), pve.list_instances());
    let server = server_r?;
    let res = res_r?;
    let instances = insts_r?;
    let arch = if !server.arch.is_empty() {
        Some(server.arch.as_str())
    } else {
        Some(res.cpu.architecture.as_str())
    };
    cache_node_architecture(&state.db, &state.kv, node.id, arch, false).await;

    let storage = match pve.get_storage_pool(&node.storage_pool).await {
        Ok(p) => json!({
            "pool": p.name,
            "driver": p.driver,
            "total": p.total,
            "used": p.used,
        }),
        Err(_) => Value::Null,
    };
    let active_insts: Vec<_> = instances.iter().filter(|i| !i.template).collect();
    let running = active_insts.iter().filter(|i| i.status == "Running").count();
    let load = res.load.as_ref().map(|l| {
        json!({
            "avg1": l.avg1,
            "avg5": l.avg5,
            "avg15": l.avg15,
            "processes": Value::Null,
        })
    });
    let nics: Vec<Value> = res
        .nics
        .iter()
        .map(|n| {
            let product = match &n.bridge_ports {
                Some(bp) if !bp.is_empty() => format!("bridge ({bp})"),
                _ => n.cidr.clone().unwrap_or_else(|| n.kind.clone()),
            };
            json!({
                "name": n.name,
                "vendor": n.kind,
                "product": product,
                "speed": Value::Null,
                "link": n.active,
            })
        })
        .collect();
    let dto = json!({
        "serverVersion": server.version,
        "serverName": server.pve_node,
        "kernel": server.kernel,
        "cpuPercent": res.cpu_percent,
        "ksmShared": res.ksm_shared,
        "uptime": res.uptime,
        "cpu": { "cores": res.cpu.total, "model": res.cpu.model },
        "memory": { "total": res.memory.total, "used": res.memory.used },
        "storage": storage,
        "instances": { "total": active_insts.len(), "running": running },
        "load": load,
        "hardware": {
            "system": Value::Null,
            "os": {
                "name": server.os_name.as_deref().unwrap_or("Proxmox VE"),
                "version": server.os_version.as_deref().unwrap_or(&server.version),
                "kernel": server.kernel,
            },
            "cpu": {
                "model": res.cpu.model,
                "arch": res.cpu.architecture,
                "sockets": res.cpu.sockets,
                "cores": res.cpu.cores_per_socket * res.cpu.sockets,
                "threads": res.cpu.total,
                "frequency": res.cpu.mhz,
                "turbo": Value::Null,
            },
            "gpus": [],
            "disks": res.disks,
            "nics": nics,
        }
    });
    if let Ok(raw) = serde_json::to_string(&dto) {
        let _ = state.kv.set_ex(&cache_key, &raw, 15).await;
    }
    Ok(dto)
}

fn read_storage_meta(node: &NodeRow) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(obj) = node.storage_meta.as_ref().and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                if s == "data" || s == "root" {
                    out.insert(k.clone(), s.to_string());
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoragePoolDTO {
    pub name: String,
    pub driver: String,
    pub status: String,
    pub description: String,
    pub source: Option<String>,
    pub size: Option<String>,
    pub used_by: i32,
    pub space: Option<Value>,
    pub is_default: bool,
    pub usage: String,
}

pub async fn list_storage_pools(state: &AppState, node: &NodeRow) -> Result<Vec<StoragePoolDTO>, AppError> {
    if node.endpoint.is_empty() {
        return Err(AppError::bad_request(t("node.notInstalled")));
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let pools = pve.list_storage_pools().await?;
    let meta = read_storage_meta(node);
    let mut usage_counts: HashMap<String, i32> = HashMap::new();
    let inst_rows = state
        .db
        .query_all(
            r#"SELECT COALESCE(NULLIF("storagePool", ''), $1) AS "pool", COUNT(*) AS "cnt"
               FROM "Instance"
               WHERE "nodeId" = $2 AND "status" NOT IN ('DELETED', 'DELETING')
               GROUP BY COALESCE(NULLIF("storagePool", ''), $1)"#,
            db_params![node.storage_pool.clone(), node.id],
        )
        .await
        .unwrap_or_default();
    for r in inst_rows {
        *usage_counts.entry(r.str("pool")).or_insert(0) += r.i64("cnt") as i32;
    }
    let vol_rows = state
        .db
        .query_all(
            r#"SELECT v."pool", COUNT(*) AS "cnt"
               FROM "Volume" v
               INNER JOIN "Instance" i ON i."id" = v."instanceId"
               WHERE i."nodeId" = $1 AND i."status" NOT IN ('DELETED', 'DELETING')
               GROUP BY v."pool""#,
            db_params![node.id],
        )
        .await
        .unwrap_or_default();
    for r in vol_rows {
        *usage_counts.entry(r.str("pool")).or_insert(0) += r.i64("cnt") as i32;
    }
    Ok(pools
        .into_iter()
        .map(|p| {
            let usage = if meta.get(&p.name).map(String::as_str) == Some("data") {
                "data".to_string()
            } else {
                "root".to_string()
            };
            let used_by = *usage_counts.get(&p.name).unwrap_or(&0);
            StoragePoolDTO {
                is_default: p.name == node.storage_pool,
                space: if p.total > 0 {
                    Some(json!({ "used": p.used, "total": p.total }))
                } else {
                    None
                },
                name: p.name,
                driver: p.driver,
                status: p.status,
                description: p.content.join(", "),
                source: p.source,
                size: None,
                used_by,
                usage,
            }
        })
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePoolInput {
    pub name: String,
    pub driver: String,
    pub source: Option<String>,
    pub pool_name: Option<String>,
    pub usage: String,
}

pub async fn create_storage_pool(
    state: &AppState,
    node: &NodeRow,
    input: CreatePoolInput,
) -> Result<(), AppError> {
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    if !NAME_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,62}$").unwrap())
        .is_match(&input.name)
    {
        return Err(AppError::bad_request(t("pool.nameInvalid")));
    }
    let pve = state.pve.get(&node.to_conn()).await;
    let content = if input.driver == "dir" {
        "images,rootdir,vztmpl,iso,import,snippets".to_string()
    } else {
        "images,rootdir".to_string()
    };
    let req = match input.driver.as_str() {
        "dir" => PveStoragePoolCreate {
            storage: input.name.clone(),
            kind: "dir".to_string(),
            content: Some(content),
            path: Some(
                input
                    .source
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("/var/lib/vz-{}", input.name)),
            ),
            pool: None,
            vgname: None,
            thinpool: None,
            nodes: None,
        },
        "zfspool" => {
            let pool = input
                .pool_name
                .or(input.source)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::bad_request(t("pool.sourceRequired")))?;
            PveStoragePoolCreate {
                storage: input.name.clone(),
                kind: "zfspool".to_string(),
                content: Some(content),
                path: None,
                pool: Some(pool),
                vgname: None,
                thinpool: None,
                nodes: None,
            }
        }
        "lvmthin" => {
            let src = input.source.as_deref().unwrap_or("").trim();
            let (vg, tp) = if let Some((a, b)) = src.split_once('/') {
                (a.to_string(), b.to_string())
            } else {
                (
                    input.pool_name.unwrap_or_else(|| src.to_string()),
                    input.name.clone(),
                )
            };
            if vg.is_empty() || tp.is_empty() {
                return Err(AppError::bad_request(t("pool.sourceRequired")));
            }
            PveStoragePoolCreate {
                storage: input.name.clone(),
                kind: "lvmthin".to_string(),
                content: Some(content),
                path: None,
                pool: None,
                vgname: Some(vg),
                thinpool: Some(tp),
                nodes: None,
            }
        }
        "lvm" => {
            let vg = input
                .pool_name
                .or(input.source)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::bad_request(t("pool.sourceRequired")))?;
            PveStoragePoolCreate {
                storage: input.name.clone(),
                kind: "lvm".to_string(),
                content: Some(content),
                path: None,
                pool: None,
                vgname: Some(vg),
                thinpool: None,
                nodes: None,
            }
        }
        "btrfs" => {
            let path = input
                .source
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::bad_request(t("pool.sourceRequired")))?;
            PveStoragePoolCreate {
                storage: input.name.clone(),
                kind: "btrfs".to_string(),
                content: Some(content),
                path: Some(path),
                pool: None,
                vgname: None,
                thinpool: None,
                nodes: None,
            }
        }
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    };
    pve.create_storage_pool(req).await?;
    let mut meta = read_storage_meta(node);
    meta.insert(input.name, input.usage);
    let meta_val = serde_json::to_value(&meta).map_err(AppError::internal)?;
    state
        .db
        .execute(
            r#"UPDATE "Node" SET "storageMeta" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![meta_val, Utc::now(), node.id],
        )
        .await?;
    Ok(())
}

pub async fn delete_storage_pool(
    state: &AppState,
    node: &NodeRow,
    name: &str,
) -> Result<(), AppError> {
    if name == node.storage_pool {
        return Err(AppError::bad_request(t("pool.isDefault")));
    }
    let inst_used = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance"
               WHERE "nodeId" = $1 AND "storagePool" = $2 AND "status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![node.id, name],
        )
        .await?
        .i64("cnt");
    let vol_used = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Volume" v
               INNER JOIN "Instance" i ON i."id" = v."instanceId"
               WHERE i."nodeId" = $1 AND v."pool" = $2 AND i."status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![node.id, name],
        )
        .await?
        .i64("cnt");
    if inst_used > 0 || vol_used > 0 {
        return Err(AppError::conflict(t("err.relationExists")));
    }
    let pve = state.pve.get(&node.to_conn()).await;
    pve.delete_storage_pool(name).await?;
    let mut meta = read_storage_meta(node);
    if meta.remove(name).is_some() {
        let meta_val = serde_json::to_value(&meta).map_err(AppError::internal)?;
        state
            .db
            .execute(
                r#"UPDATE "Node" SET "storageMeta" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                db_params![meta_val, Utc::now(), node.id],
            )
            .await?;
    }
    Ok(())
}
