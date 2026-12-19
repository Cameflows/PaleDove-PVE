use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use axum::extract::{Path, State};
use axum::http::{header::CACHE_CONTROL, HeaderValue};
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{current_locale, t};
use crate::ip::{expand_ip_input, format_ipv6_cidr, is_ipv4, is_ipv6, parse_cidr, parse_ipv6_cidr};
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::pve::types::{build_endpoint, endpoint_address, normalize_fingerprint};
use crate::services::agent::binary::{agent_manifest, refresh_agent_manifest};
use crate::services::agent::ping::{get_ping_results, request_ping_run};
use crate::services::agent::{clear_host_report, get_host_report, issue_agent_install_token};
use crate::services::bandwidth::{clear_node_bandwidth, get_node_bandwidth};
use crate::services::egress::{
    admin_node_egress, bump_egress_version, create_egress, delete_egress, update_egress,
    EgressInput,
};
use crate::services::gateway::{
    is_mock_node, issue_caddy_token, mark_mock_caddy_ready, sync_sites, test_caddy,
};
use crate::services::metrics::get_node_usage;
use crate::services::models::{find_node_by_id, IpAddressRow, NodeRow};
use crate::services::nodes::{
    connect_node, country_name, create_storage_pool, delete_storage_pool, fetch_server_fingerprint,
    get_node_resources, is_auto_region, issue_install_token, list_storage_pools, verify_node,
    ConnectCredentials, CreatePoolInput,
};
use crate::services::ping_settings::{get_ping_settings, ping_object_enabled, sync_ping_object};
use crate::services::serializers::{to_ip_address, to_node};
use crate::shared::{iso, NETWORK_MODES, STORAGE_DRIVERS, TRAFFIC_MODES};
use crate::state::AppState;

fn is_valid_node_address(v: &str) -> bool {
    static MOCK_RE: OnceLock<Regex> = OnceLock::new();
    static HOST_RE: OnceLock<Regex> = OnceLock::new();
    if is_ipv4(v) || is_ipv6(v) {
        return true;
    }
    if MOCK_RE
        .get_or_init(|| Regex::new(r"^mock://\w+$").unwrap())
        .is_match(v)
    {
        return true;
    }
    let host_re = HOST_RE.get_or_init(|| {
        Regex::new(r"^([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)*[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$").unwrap()
    });
    if v.len() > 253 || !host_re.is_match(v) {
        return false;
    }
    let last = v.split('.').next_back().unwrap_or("");
    if last.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    url::Url::parse(&build_endpoint(v, 8006)).is_ok()
}

fn validate_ipv6_alloc(subnet: &str, prefix_len: i32) -> Result<(), AppError> {
    if !subnet.is_empty() {
        let c = parse_ipv6_cidr(subnet).map_err(|_| AppError::bad_request(t("v.ipv6Subnet")))?;
        if prefix_len <= c.prefix as i32 {
            return Err(AppError::bad_request(t("node.ipv6PrefixInvalid")));
        }
    }
    Ok(())
}

fn normalize_ipv6_subnet(raw: Option<&str>) -> Result<String, AppError> {
    let s = raw.unwrap_or("").trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    let c = parse_ipv6_cidr(s).map_err(|_| AppError::bad_request(t("v.ipv6Subnet")))?;
    if c.prefix > 124 {
        return Err(AppError::bad_request(t("v.ipv6Subnet")));
    }
    Ok(format_ipv6_cidr(c))
}

async fn load_node(state: &AppState, id: i32) -> Result<NodeRow, AppError> {
    find_node_by_id(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))
}

async fn node_stats_map(state: &AppState) -> Result<HashMap<i32, (i64, i64, i64, i64)>, AppError> {
    let mut map: HashMap<i32, (i64, i64, i64, i64)> = HashMap::new();
    for r in state
        .db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt" FROM "Instance" WHERE "status" <> 'DELETED' GROUP BY "nodeId""#,
            db_params![],
        )
        .await?
    {
        map.entry(r.i32("nodeId")).or_default().0 = r.i64("cnt");
    }
    for r in state
        .db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt" FROM "IpAddress" GROUP BY "nodeId""#,
            db_params![],
        )
        .await?
    {
        map.entry(r.i32("nodeId")).or_default().1 = r.i64("cnt");
    }
    for r in state
        .db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt" FROM "IpAddress" WHERE "instanceId" IS NOT NULL GROUP BY "nodeId""#,
            db_params![],
        )
        .await?
    {
        map.entry(r.i32("nodeId")).or_default().2 = r.i64("cnt");
    }
    for r in state
        .db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt" FROM "ProxySite" GROUP BY "nodeId""#,
            db_params![],
        )
        .await?
    {
        map.entry(r.i32("nodeId")).or_default().3 = r.i64("cnt");
    }
    Ok(map)
}

async fn node_dto(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let stats = node_stats_map(state).await?;
    let (ic, it, iu, sc) = stats.get(&node.id).copied().unwrap_or_default();
    Ok(to_node(node, ic, it, iu, sc))
}

async fn install_command(
    state: &AppState,
    ctx: &ReqCtx,
    node: &NodeRow,
    regenerate: bool,
) -> Result<Value, AppError> {
    let (token, expires_at) = issue_install_token(state, node.id, regenerate).await?;
    let script_url = format!(
        "{}/api/agent/nodes/{token}/install.sh?lang={}",
        ctx.0.panel_url(state).trim_end_matches('/'),
        current_locale().as_str()
    );
    Ok(json!({
        "command": format!("curl -fsSL '{script_url}' | bash"),
        "scriptUrl": script_url,
        "expiresAt": iso(expires_at),
        "installOptions": {
            "agent": node.install_agent,
            "firewall": node.install_firewall,
            "firewallRules": node.enable_firewall_rules,
        },
    }))
}

async fn check_agent_update(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<impl IntoResponse, AppError> {
    let manifest = refresh_agent_manifest(&st).await?;
    let src = if st.config.agent_release_repository.is_some() {
        "github"
    } else {
        "local"
    };
    let mut resp = Json(json!({
        "version": manifest.version,
        "source": src,
        "checkedAt": iso(Utc::now()),
    }))
    .into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn get_certificate(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> impl IntoResponse {
    let status = st.certs.status().await;
    let mut resp = Json(status).into_response();
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

#[derive(Deserialize)]
struct FingerprintBody {
    endpoint: String,
}

async fn post_fingerprint(
    AdminUser(_): AdminUser,
    Json(body): Json<FingerprintBody>,
) -> Result<Json<Value>, AppError> {
    let fp = fetch_server_fingerprint(body.endpoint.trim()).await?;
    Ok(Json(json!({ "fingerprint": fp })))
}

async fn list_nodes(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let nodes: Vec<NodeRow> = st
        .db
        .query_all(
            r#"SELECT * FROM "Node" ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .iter()
        .map(NodeRow::from_row)
        .collect();
    let stats = node_stats_map(&st).await?;
    let out: Vec<Value> = nodes
        .iter()
        .map(|n| {
            let (ic, it, iu, sc) = stats.get(&n.id).copied().unwrap_or_default();
            to_node(n, ic, it, iu, sc)
        })
        .collect();
    Ok(Json(out))
}

async fn get_node(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    Ok(Json(node_dto(&st, &node).await?))
}

fn opt_str_field(obj: &serde_json::Map<String, Value>, k: &str) -> Option<String> {
    obj.get(k).and_then(|v| v.as_str()).map(|s| s.trim().to_string())
}

fn opt_i32_field(obj: &serde_json::Map<String, Value>, k: &str) -> Option<i32> {
    obj.get(k)
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .map(|n| n as i32)
}

fn opt_bool_field(obj: &serde_json::Map<String, Value>, k: &str) -> Option<bool> {
    obj.get(k).and_then(|v| v.as_bool())
}

fn validate_node_name(s: &str) -> Result<(), AppError> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if !RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap())
        .is_match(s)
    {
        return Err(AppError::bad_request(t("v.nodeName")));
    }
    Ok(())
}

async fn create_node(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let name = opt_str_field(obj, "name").unwrap_or_default();
    validate_node_name(&name)?;
    let address = opt_str_field(obj, "address").unwrap_or_default();
    if !is_valid_node_address(&address) {
        return Err(AppError::bad_request(t("v.address")));
    }
    let api_port = opt_i32_field(obj, "apiPort").unwrap_or(8006);
    if !(1..=65535).contains(&api_port) {
        return Err(AppError::bad_request(t("v.portRange")));
    }
    let pve_node = opt_str_field(obj, "pveNode")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "pve".to_string());
    let pve_token_id = opt_str_field(obj, "pveTokenId").unwrap_or_default();
    let pve_token_secret = opt_str_field(obj, "pveTokenSecret").filter(|s| !s.is_empty());
    let country = opt_str_field(obj, "country")
        .unwrap_or_default()
        .to_ascii_uppercase();
    if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(AppError::bad_request(t("v.country")));
    }
    let network_mode = opt_str_field(obj, "networkMode").unwrap_or_else(|| "NAT".to_string());
    if !NETWORK_MODES.contains(&network_mode.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let public_ip = opt_str_field(obj, "publicIp").unwrap_or_default();
    if !public_ip.is_empty() && !is_ipv4(&public_ip) {
        return Err(AppError::bad_request(t("v.ipv4")));
    }
    let public_ipv6 = opt_str_field(obj, "publicIpv6").unwrap_or_default();
    if !public_ipv6.is_empty() && !is_ipv6(&public_ipv6) {
        return Err(AppError::bad_request(t("v.ipv6")));
    }
    let nat_listen_address = opt_str_field(obj, "natListenAddress").unwrap_or_default();
    if !nat_listen_address.is_empty() && !is_ipv4(&nat_listen_address) {
        return Err(AppError::bad_request(t("v.ipv4")));
    }
    let nat_listen_address_v6 = opt_str_field(obj, "natListenAddressV6").unwrap_or_default();
    if !nat_listen_address_v6.is_empty() && !is_ipv6(&nat_listen_address_v6) {
        return Err(AppError::bad_request(t("v.ipv6")));
    }
    let ipv6_subnet = normalize_ipv6_subnet(opt_str_field(obj, "ipv6Subnet").as_deref())?;
    let ipv6_prefix_length = opt_i32_field(obj, "ipv6PrefixLength").unwrap_or(128).clamp(1, 128);
    validate_ipv6_alloc(&ipv6_subnet, ipv6_prefix_length)?;
    let ipv6_parent = opt_str_field(obj, "ipv6Parent").unwrap_or_default();
    let port_range_start = opt_i32_field(obj, "portRangeStart").unwrap_or(20000);
    let port_range_end = opt_i32_field(obj, "portRangeEnd").unwrap_or(60000);
    if port_range_end <= port_range_start || port_range_start < 1024 || port_range_end > 65535 {
        return Err(AppError::bad_request(t("node.badPortRange")));
    }
    let public_nic_mode = opt_str_field(obj, "publicNicMode").unwrap_or_else(|| "ROUTED".to_string());
    let public_nic_parent = opt_str_field(obj, "publicNicParent").filter(|s| !s.is_empty());
    let dns_servers = opt_str_field(obj, "dnsServers").unwrap_or_else(|| "1.1.1.1,8.8.8.8".to_string());
    let description: String = opt_str_field(obj, "description")
        .unwrap_or_default()
        .chars()
        .take(100)
        .collect();
    let region = opt_str_field(obj, "region")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| country_name(&country, current_locale().as_str()));
    let storage_pool = opt_str_field(obj, "storagePool")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local-lvm".to_string());
    let template_storage = opt_str_field(obj, "templateStorage")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local".to_string());
    let nat_network = opt_str_field(obj, "natNetwork")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "vmbr1".to_string());
    let max_instances = opt_i32_field(obj, "maxInstances").unwrap_or(100).max(0);
    let ping_enabled = opt_bool_field(obj, "pingEnabled").unwrap_or(false);
    let install_agent = opt_bool_field(obj, "installAgent").unwrap_or(true);
    let install_firewall = opt_bool_field(obj, "installFirewall").unwrap_or(false);
    let enable_firewall_rules =
        install_firewall && opt_bool_field(obj, "enableFirewallRules").unwrap_or(false);
    let announcement: String = opt_str_field(obj, "announcement")
        .unwrap_or_default()
        .chars()
        .take(2000)
        .collect();
    let require_real_name = opt_bool_field(obj, "requireRealName").unwrap_or(false);
    let image_ids: Option<Value> = obj.get("imageIds").and_then(|v| v.as_array()).map(|arr| {
        let mut seen = HashSet::new();
        let list: Vec<i32> = arr
            .iter()
            .filter_map(|x| x.as_i64().map(|n| n as i32))
            .filter(|&id| id > 0 && seen.insert(id))
            .collect();
        json!(list)
    });
    let traffic_limit = opt_i32_field(obj, "trafficLimit").unwrap_or(0).max(0);
    let traffic_reset_day = opt_i32_field(obj, "trafficResetDay").unwrap_or(1).clamp(1, 28);
    let traffic_mode = opt_str_field(obj, "trafficMode")
        .filter(|s| TRAFFIC_MODES.contains(&s.as_str()))
        .unwrap_or_else(|| "BOTH".to_string());
    let enabled = opt_bool_field(obj, "enabled").unwrap_or(true);
    let sort_order = opt_i32_field(obj, "sortOrder").unwrap_or(0);
    let storage_driver = opt_str_field(obj, "storageDriver")
        .filter(|s| STORAGE_DRIVERS.contains(&s.as_str()))
        .unwrap_or_else(|| "lvmthin".to_string());
    let storage_source = opt_str_field(obj, "storageSource").filter(|s| !s.is_empty());
    let storage_size = opt_str_field(obj, "storageSize")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "100GiB".to_string());
    let nat_cidr_install = opt_str_field(obj, "natCidrInstall")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "10.88.0.1/16".to_string());
    let c = parse_cidr(&nat_cidr_install).map_err(|_| AppError::bad_request(t("v.cidr")))?;
    if !(8..=28).contains(&c.prefix) {
        return Err(AppError::bad_request(t("v.cidr")));
    }
    let caddy_admin_port = opt_i32_field(obj, "caddyAdminPort").unwrap_or(2021).clamp(1, 65535);
    let server_fingerprint = normalize_fingerprint(opt_str_field(obj, "serverFingerprint").as_deref());
    let token_secret_enc = pve_token_secret
        .as_deref()
        .map(|s| st.crypto.encrypt(s))
        .transpose()
        .map_err(AppError::internal)?;
    let endpoint = build_endpoint(&address, api_port as u16);
    let now = Utc::now();

    let row = st
        .db
        .query_one(
            r#"INSERT INTO "Node" (
                "name", "region", "country", "description", "announcement", "egressEnabled",
                "networkMode", "endpoint", "serverFingerprint", "pveNode", "pveTokenId", "pveTokenSecretEnc",
                "storagePool", "templateStorage", "publicIp", "publicIpv6", "natNetwork",
                "natListenAddress", "natListenAddressV6", "ipv6Subnet", "ipv6Parent", "ipv6PrefixLength",
                "portRangeStart", "portRangeEnd", "publicNicMode", "publicNicParent", "dnsServers",
                "apiPort", "storageDriver", "storageSource", "storageSize", "natCidrInstall",
                "pingEnabled", "installAgent", "installFirewall", "enableFirewallRules",
                "caddyStatus", "caddyAdminPort", "trafficLimit", "trafficResetDay", "trafficMode",
                "maxInstances", "requireRealName", "imageIds", "enabled", "status", "sortOrder",
                "createdAt", "updatedAt", "trafficSource"
            ) VALUES (
                $1, $2, $3, $4, $5, false,
                $6, $7, $8, $9, $10, $11,
                $12, $13, $14, $15, $16,
                $17, $18, $19, $20, $21,
                $22, $23, $24, $25, $26,
                $27, $28, $29, $30, $31,
                $32, $33, $34, $35,
                'NONE', $36, $37, $38, $39,
                $40, $41, $42, $43, 'PENDING', $44,
                $45, $46, 'pve'
            ) RETURNING *"#,
            db_params![
                name,
                region,
                country,
                description,
                announcement,
                network_mode,
                endpoint,
                server_fingerprint,
                pve_node,
                pve_token_id,
                token_secret_enc,
                storage_pool,
                template_storage,
                public_ip,
                public_ipv6,
                nat_network,
                nat_listen_address,
                nat_listen_address_v6,
                ipv6_subnet,
                ipv6_parent,
                ipv6_prefix_length,
                port_range_start,
                port_range_end,
                public_nic_mode,
                public_nic_parent,
                dns_servers,
                api_port,
                storage_driver,
                storage_source,
                storage_size,
                nat_cidr_install,
                ping_enabled,
                install_agent,
                install_firewall,
                enable_firewall_rules,
                caddy_admin_port,
                traffic_limit,
                traffic_reset_day,
                traffic_mode,
                max_instances,
                require_real_name,
                image_ids,
                enabled,
                sort_order,
                now,
                now
            ],
        )
        .await?;
    let node = NodeRow::from_row(&row);
    if node.ping_enabled {
        let _ = sync_ping_object(&st, node.id, true).await;
    }
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_create",
        Some(&format!("{} {}", node.name, node.endpoint)),
    )
    .await;
    let dto = node_dto(&st, &node).await?;
    let install = install_command(&st, &ctx, &node, false).await?;
    Ok(Json(json!({ "node": dto, "install": install })))
}

#[derive(Deserialize, Default)]
struct RegenBody {
    #[serde(default)]
    regenerate: bool,
}

async fn post_install_command(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<RegenBody>>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let regen = body.map(|b| b.0.regenerate).unwrap_or(false);
    Ok(Json(install_command(&st, &ctx, &node, regen).await?))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CredsBody {
    #[serde(default)]
    pve_node: Option<String>,
    #[serde(default)]
    pve_token_id: Option<String>,
    #[serde(default)]
    pve_token_secret: Option<String>,
}

async fn post_verify(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<CredsBody>>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let creds = body.map(|b| ConnectCredentials {
        pve_node: b.0.pve_node.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        pve_token_id: b.0.pve_token_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        pve_token_secret: b.0.pve_token_secret.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
    });
    let result = verify_node(&st, &node, creds).await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_verify",
        Some(&node.name),
    )
    .await;
    let fresh = load_node(&st, id).await?;
    Ok(Json(json!({
        "node": node_dto(&st, &fresh).await?,
        "result": result,
    })))
}

async fn patch_node(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let ex = load_node(&st, id).await?;

    let name = match opt_str_field(obj, "name") {
        Some(n) => {
            validate_node_name(&n)?;
            n
        }
        None => ex.name.clone(),
    };
    let description = opt_str_field(obj, "description")
        .map(|s| s.chars().take(100).collect())
        .unwrap_or_else(|| ex.description.clone());
    let address_in = opt_str_field(obj, "address");
    if let Some(ref a) = address_in {
        if !is_valid_node_address(a) {
            return Err(AppError::bad_request(t("v.address")));
        }
    }
    let api_port = opt_i32_field(obj, "apiPort").unwrap_or(ex.api_port);
    let pve_node = opt_str_field(obj, "pveNode")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ex.pve_node.clone());
    let pve_token_id = opt_str_field(obj, "pveTokenId").unwrap_or_else(|| ex.pve_token_id.clone());
    let pve_token_secret_enc = match opt_str_field(obj, "pveTokenSecret").filter(|s| !s.is_empty()) {
        Some(s) => Some(st.crypto.encrypt(&s).map_err(AppError::internal)?),
        None => ex.pve_token_secret_enc.clone(),
    };
    let country = match opt_str_field(obj, "country") {
        Some(c) => {
            let up = c.to_ascii_uppercase();
            if up.len() != 2 || !up.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(AppError::bad_request(t("v.country")));
            }
            up
        }
        None => ex.country.clone(),
    };
    let region_in = if obj.contains_key("region") {
        Some(opt_str_field(obj, "region").unwrap_or_default())
    } else {
        None
    };
    let mut region = match region_in.as_deref() {
        Some("") => country_name(&country, current_locale().as_str()),
        Some(r) => r.to_string(),
        None => ex.region.clone(),
    };
    if country != ex.country
        && (region_in.is_none() || region_in.as_deref() == Some(ex.region.as_str()))
        && is_auto_region(&ex.region, &ex.country)
    {
        region = country_name(&country, current_locale().as_str());
    }
    let network_mode = opt_str_field(obj, "networkMode")
        .filter(|s| NETWORK_MODES.contains(&s.as_str()))
        .unwrap_or_else(|| ex.network_mode.clone());
    let public_ip = opt_str_field(obj, "publicIp").unwrap_or_else(|| ex.public_ip.clone());
    if !public_ip.is_empty() && !is_ipv4(&public_ip) {
        return Err(AppError::bad_request(t("v.ipv4")));
    }
    let public_ipv6 = opt_str_field(obj, "publicIpv6").unwrap_or_else(|| ex.public_ipv6.clone());
    if !public_ipv6.is_empty() && !is_ipv6(&public_ipv6) {
        return Err(AppError::bad_request(t("v.ipv6")));
    }
    let nat_listen_address =
        opt_str_field(obj, "natListenAddress").unwrap_or_else(|| ex.nat_listen_address.clone());
    let nat_listen_address_v6 = opt_str_field(obj, "natListenAddressV6")
        .unwrap_or_else(|| ex.nat_listen_address_v6.clone());
    let ipv6_subnet = if obj.contains_key("ipv6Subnet") {
        normalize_ipv6_subnet(opt_str_field(obj, "ipv6Subnet").as_deref())?
    } else {
        ex.ipv6_subnet.clone()
    };
    let ipv6_prefix_length = opt_i32_field(obj, "ipv6PrefixLength")
        .unwrap_or(ex.ipv6_prefix_length)
        .clamp(1, 128);
    validate_ipv6_alloc(&ipv6_subnet, ipv6_prefix_length)?;
    let ipv6_parent = opt_str_field(obj, "ipv6Parent").unwrap_or_else(|| ex.ipv6_parent.clone());
    let port_range_start = opt_i32_field(obj, "portRangeStart").unwrap_or(ex.port_range_start);
    let port_range_end = opt_i32_field(obj, "portRangeEnd").unwrap_or(ex.port_range_end);
    if port_range_end <= port_range_start {
        return Err(AppError::bad_request(t("node.badPortRange")));
    }
    let public_nic_mode =
        opt_str_field(obj, "publicNicMode").unwrap_or_else(|| ex.public_nic_mode.clone());
    let public_nic_parent = if obj.contains_key("publicNicParent") {
        opt_str_field(obj, "publicNicParent").filter(|s| !s.is_empty())
    } else {
        ex.public_nic_parent.clone()
    };
    let dns_servers = opt_str_field(obj, "dnsServers").unwrap_or_else(|| ex.dns_servers.clone());
    let storage_pool = opt_str_field(obj, "storagePool")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ex.storage_pool.clone());
    let template_storage = opt_str_field(obj, "templateStorage")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ex.template_storage.clone());
    let nat_network = opt_str_field(obj, "natNetwork")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ex.nat_network.clone());
    let nat_cidr = if nat_network != ex.nat_network {
        None
    } else {
        ex.nat_cidr.clone()
    };
    let max_instances = opt_i32_field(obj, "maxInstances")
        .unwrap_or(ex.max_instances)
        .max(0);
    let ping_enabled = opt_bool_field(obj, "pingEnabled").unwrap_or(ex.ping_enabled);
    let install_agent = opt_bool_field(obj, "installAgent").unwrap_or(ex.install_agent);
    let install_firewall = opt_bool_field(obj, "installFirewall").unwrap_or(ex.install_firewall);
    let enable_firewall_rules = install_firewall
        && opt_bool_field(obj, "enableFirewallRules").unwrap_or(ex.enable_firewall_rules);
    let announcement = opt_str_field(obj, "announcement")
        .map(|s| s.chars().take(2000).collect())
        .unwrap_or_else(|| ex.announcement.clone());
    let require_real_name = opt_bool_field(obj, "requireRealName").unwrap_or(ex.require_real_name);
    let image_ids = if obj.contains_key("imageIds") {
        obj.get("imageIds").and_then(|v| v.as_array()).map(|arr| {
            let mut seen = HashSet::new();
            let list: Vec<i32> = arr
                .iter()
                .filter_map(|x| x.as_i64().map(|n| n as i32))
                .filter(|&id| id > 0 && seen.insert(id))
                .collect();
            json!(list)
        })
    } else {
        ex.image_ids.clone()
    };
    let traffic_limit = opt_i32_field(obj, "trafficLimit")
        .unwrap_or(ex.traffic_limit)
        .max(0);
    let traffic_reset_day = opt_i32_field(obj, "trafficResetDay")
        .unwrap_or(ex.traffic_reset_day)
        .clamp(1, 28);
    let traffic_mode = opt_str_field(obj, "trafficMode")
        .filter(|s| TRAFFIC_MODES.contains(&s.as_str()))
        .unwrap_or_else(|| ex.traffic_mode.clone());
    let enabled = opt_bool_field(obj, "enabled").unwrap_or(ex.enabled);
    let sort_order = opt_i32_field(obj, "sortOrder").unwrap_or(ex.sort_order);
    let storage_driver = opt_str_field(obj, "storageDriver")
        .filter(|s| STORAGE_DRIVERS.contains(&s.as_str()))
        .unwrap_or_else(|| ex.storage_driver.clone());
    let storage_source = if obj.contains_key("storageSource") {
        opt_str_field(obj, "storageSource").filter(|s| !s.is_empty())
    } else {
        ex.storage_source.clone()
    };
    let storage_size = opt_str_field(obj, "storageSize")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ex.storage_size.clone());
    let nat_cidr_install = opt_str_field(obj, "natCidrInstall")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ex.nat_cidr_install.clone());
    let caddy_admin_port = opt_i32_field(obj, "caddyAdminPort")
        .unwrap_or(ex.caddy_admin_port)
        .clamp(1, 65535);

    let old_addr = endpoint_address(&ex.endpoint);
    let new_endpoint = build_endpoint(address_in.as_deref().unwrap_or(&old_addr), api_port as u16);
    let endpoint = if address_in.is_some() || obj.contains_key("apiPort") {
        new_endpoint
    } else {
        ex.endpoint.clone()
    };
    let mut server_fingerprint = if obj.contains_key("serverFingerprint") {
        normalize_fingerprint(opt_str_field(obj, "serverFingerprint").as_deref())
    } else {
        ex.server_fingerprint.clone()
    };
    let fp_kept =
        !obj.contains_key("serverFingerprint") || server_fingerprint == ex.server_fingerprint;
    if endpoint != ex.endpoint
        && address_in.as_deref().is_some_and(|a| a != old_addr)
        && fp_kept
    {
        server_fingerprint = None;
    }

    let updated_row = st
        .db
        .query_one(
            r#"UPDATE "Node" SET
                "name" = $1, "region" = $2, "country" = $3, "description" = $4, "announcement" = $5,
                "networkMode" = $6, "endpoint" = $7, "serverFingerprint" = $8, "pveNode" = $9,
                "pveTokenId" = $10, "pveTokenSecretEnc" = $11, "storagePool" = $12, "templateStorage" = $13,
                "publicIp" = $14, "publicIpv6" = $15, "natNetwork" = $16, "natCidr" = $17,
                "natListenAddress" = $18, "natListenAddressV6" = $19, "ipv6Subnet" = $20,
                "ipv6Parent" = $21, "ipv6PrefixLength" = $22, "portRangeStart" = $23, "portRangeEnd" = $24,
                "publicNicMode" = $25, "publicNicParent" = $26, "dnsServers" = $27, "apiPort" = $28,
                "storageDriver" = $29, "storageSource" = $30, "storageSize" = $31, "natCidrInstall" = $32,
                "pingEnabled" = $33, "installAgent" = $34, "installFirewall" = $35, "enableFirewallRules" = $36,
                "caddyAdminPort" = $37, "trafficLimit" = $38, "trafficResetDay" = $39, "trafficMode" = $40,
                "maxInstances" = $41, "requireRealName" = $42, "imageIds" = $43, "enabled" = $44,
                "sortOrder" = $45, "updatedAt" = $46
               WHERE "id" = $47 RETURNING *"#,
            db_params![
                name,
                region,
                country,
                description,
                announcement,
                network_mode,
                endpoint,
                server_fingerprint,
                pve_node,
                pve_token_id,
                pve_token_secret_enc,
                storage_pool,
                template_storage,
                public_ip,
                public_ipv6,
                nat_network,
                nat_cidr,
                nat_listen_address,
                nat_listen_address_v6,
                ipv6_subnet,
                ipv6_parent,
                ipv6_prefix_length,
                port_range_start,
                port_range_end,
                public_nic_mode,
                public_nic_parent,
                dns_servers,
                api_port,
                storage_driver,
                storage_source,
                storage_size,
                nat_cidr_install,
                ping_enabled,
                install_agent,
                install_firewall,
                enable_firewall_rules,
                caddy_admin_port,
                traffic_limit,
                traffic_reset_day,
                traffic_mode,
                max_instances,
                require_real_name,
                image_ids,
                enabled,
                sort_order,
                Utc::now(),
                id
            ],
        )
        .await?;
    let node = NodeRow::from_row(&updated_row);
    if node.ping_enabled != ex.ping_enabled {
        let _ = sync_ping_object(&st, id, node.ping_enabled).await;
    }
    if node.public_ip != ex.public_ip
        || node.nat_listen_address != ex.nat_listen_address
        || node.nat_listen_address_v6 != ex.nat_listen_address_v6
        || node.nat_network != ex.nat_network
        || node.nat_cidr != ex.nat_cidr
        || node.nat_cidr_install != ex.nat_cidr_install
    {
        crate::services::portmap::bump_portmap_version(&st.kv, id).await;
    }
    if node.pve_node != ex.pve_node
        || node.public_ip != ex.public_ip
        || node.public_ipv6 != ex.public_ipv6
        || node.nat_cidr != ex.nat_cidr
        || node.ipv6_subnet != ex.ipv6_subnet
    {
        crate::services::protection::bump_node_version(&st.db, id).await;
    }
    st.pve.invalidate(id).await;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_update",
        Some(&node.name),
    )
    .await;
    Ok(Json(node_dto(&st, &node).await?))
}

async fn delete_node(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let active = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Instance" WHERE "nodeId" = $1 AND "status" <> 'DELETED'"#,
            db_params![id],
        )
        .await?
        .i64("cnt");
    if active > 0 {
        return Err(AppError::conflict(crate::i18n::t_vars(
            "node.hasInstances",
            &[("count", &active.to_string())],
        )));
    }
    st.db
        .execute(
            r#"DELETE FROM "Instance" WHERE "nodeId" = $1 AND "status" = 'DELETED'"#,
            db_params![id],
        )
        .await?;
    st.db
        .execute(r#"DELETE FROM "Node" WHERE "id" = $1"#, db_params![id])
        .await?;
    st.pve.invalidate(id).await;
    clear_node_bandwidth(&st.kv, id).await;
    clear_host_report(&st.kv, id).await;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_delete",
        Some(&node.name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn post_connect(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<CredsBody>>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let creds = body.map(|b| ConnectCredentials {
        pve_node: b.0.pve_node.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        pve_token_id: b.0.pve_token_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        pve_token_secret: b.0.pve_token_secret.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
    });
    let res = connect_node(&st, node, creds).await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    Ok(Json(serde_json::to_value(res).map_err(AppError::internal)?))
}

async fn get_bandwidth(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let bw = get_node_bandwidth(&st, &node).await;
    Ok(Json(serde_json::to_value(bw).map_err(AppError::internal)?))
}

async fn get_usage(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    Ok(Json(get_node_usage(&st, &node).await?))
}

async fn get_resources(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let mut res = get_node_resources(&st, &node).await?;
    let host = get_host_report(&st.kv, id).await;
    let manifest = agent_manifest(&st).await;
    let latest = if !manifest.files.is_empty() {
        Some(manifest.version)
    } else {
        None
    };
    if let Some(obj) = res.as_object_mut() {
        obj.insert("host".to_string(), json!(host));
        obj.insert("ksmMode".to_string(), json!(node.ksm_mode));
        obj.insert("trafficSource".to_string(), json!(node.traffic_source));
        if node.traffic_source == "pve" {
            let key = format!("traffic:pve:paused:{id}");
            let paused = st.kv.get(&key).await.ok().flatten()
                .and_then(|s| serde_json::from_str::<Vec<i32>>(&s).ok());
            obj.insert("trafficPaused".to_string(), json!(paused));
        }
        obj.insert("agentInstalled".to_string(), json!(node.agent_token_hash.is_some()));
        obj.insert("agentLatestVersion".to_string(), json!(latest));
    }
    Ok(Json(res))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum KsmMode {
    Host,
    On,
    Off,
}

#[derive(Deserialize)]
struct KsmRequest {
    mode: KsmMode,
}

async fn put_ksm(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<KsmRequest>,
) -> Result<Json<Value>, AppError> {
    let mode = match body.mode {
        KsmMode::Host => "host",
        KsmMode::On => "on",
        KsmMode::Off => "off",
    };
    let affected = st.db.execute(
        r#"UPDATE "Node" SET "ksmMode" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
        db_params![mode, Utc::now(), id],
    ).await?;
    if affected == 0 {
        return Err(AppError::not_found(t("node.notFound")));
    }
    log_activity(&st, Some(&ctx.0.ip), Some(admin.id), "admin.node_ksm",
        Some(&format!("node={id} mode={mode}"))).await;
    Ok(Json(json!({ "ksmMode": mode })))
}

#[derive(Deserialize)]
struct TrafficSourceRequest {
    source: String,
}

async fn put_traffic_source(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<TrafficSourceRequest>,
) -> Result<Json<Value>, AppError> {
    let source = body.source.as_str();
    if !matches!(source, "agent" | "pve") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let mut tx = st.db.begin().await?;
    let changed = tx.execute(
        r#"UPDATE "Node" SET "trafficSource" = $1, "updatedAt" = $2
           WHERE "id" = $3 AND "trafficSource" <> $4"#,
        db_params![source, Utc::now(), id, source],
    ).await?;
    if changed > 0 {
        // A source switch must never replay the other source's cumulative bytes.
        tx.execute(
            r#"UPDATE "Instance" SET "trafficCounters" = NULL WHERE "nodeId" = $1"#,
            db_params![id],
        ).await?;
    } else if tx.query_opt(r#"SELECT "id" FROM "Node" WHERE "id" = $1"#, db_params![id]).await?.is_none() {
        return Err(AppError::not_found(t("node.notFound")));
    }
    tx.commit().await?;
    if changed > 0 {
        let _ = st.kv.del(&format!("traffic:pve:paused:{id}")).await;
        crate::services::protection::bump_node_version(&st.db, id).await;
        log_activity(&st, Some(&ctx.0.ip), Some(admin.id), "admin.node_traffic_source",
            Some(&format!("node={id} source={source}"))).await;
    }
    Ok(Json(json!({ "trafficSource": source })))
}

async fn get_node_protection(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    Ok(Json(
        crate::services::protection::get_node_protection_overview(&st, &node).await?,
    ))
}

async fn post_node_protection_sync(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let _ = load_node(&st, id).await?;
    crate::services::protection::bump_node_version(&st.db, id).await;
    let fresh = load_node(&st, id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_protection_sync",
        Some(&format!("node={id} version={}", fresh.protection_rule_version)),
    )
    .await;
    Ok(Json(
        crate::services::protection::get_node_protection_overview(&st, &fresh).await?,
    ))
}

#[derive(Deserialize)]
struct ProtectionModeRequest {
    mode: String,
    #[serde(default)]
    force: bool,
}

async fn put_node_protection_mode(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<ProtectionModeRequest>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let res = crate::services::protection::switch_node_protection_mode(
        &st,
        &node,
        body.mode.trim(),
        body.force,
    )
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_protection_mode",
        Some(&format!("node={id} mode={} force={}", body.mode.trim(), body.force)),
    )
    .await;
    Ok(Json(res))
}

async fn post_agent_command(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let (token, expires_at) = issue_agent_install_token(&st, id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.agent_install",
        Some(&node.name),
    )
    .await;
    let base = ctx.0.panel_url(&st);
    Ok(Json(json!({
        "command": format!("curl -fsSL '{}/api/agent/install.sh' | env PALEDOVE_INSTALL_TOKEN='{token}' bash", base.trim_end_matches('/')),
        "expiresAt": iso(expires_at),
    })))
}

// ───────── Egress ─────────

async fn get_egress(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    Ok(Json(admin_node_egress(&st, &node).await?))
}

#[derive(Deserialize)]
struct EnabledBody {
    enabled: bool,
}

async fn put_egress_enabled(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<EnabledBody>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let updated = st
        .db
        .query_one(
            r#"UPDATE "Node" SET "egressEnabled" = $1, "updatedAt" = $2 WHERE "id" = $3 RETURNING *"#,
            db_params![body.enabled, Utc::now(), node.id],
        )
        .await?;
    let node = NodeRow::from_row(&updated);
    bump_egress_version(&st.kv, id).await;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_egress_toggle",
        Some(&format!("{} {}", node.name, if body.enabled { "on" } else { "off" })),
    )
    .await;
    Ok(Json(admin_node_egress(&st, &node).await?))
}

async fn post_egress(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<EgressInput>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let row = create_egress(&st, &node, body).await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_egress_create",
        Some(&format!("{} {} {}", node.name, row.r#type, row.name)),
    )
    .await;
    Ok(Json(admin_node_egress(&st, &node).await?))
}

async fn put_egress_item(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, eid)): Path<(i32, i32)>,
    Json(body): Json<EgressInput>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let row = update_egress(&st, &node, eid, body).await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_egress_update",
        Some(&format!("{} {} {}", node.name, row.r#type, row.name)),
    )
    .await;
    Ok(Json(admin_node_egress(&st, &node).await?))
}

async fn delete_egress_item(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, eid)): Path<(i32, i32)>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    delete_egress(&st, &node, eid).await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_egress_delete",
        Some(&format!("{} #{eid}", node.name)),
    )
    .await;
    Ok(Json(admin_node_egress(&st, &node).await?))
}

// ───────── Ping ─────────

async fn get_node_ping(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let ping = get_ping_results(&st, id).await;
    let settings = get_ping_settings(&st, false).await;
    let enabled = ping_object_enabled(&settings, &node);
    let result = ping.map(|p| {
        let mut val = serde_json::to_value(p).unwrap_or(Value::Null);
        if let Some(m) = val.as_object_mut() {
            m.insert("label".to_string(), json!(node.name));
            m.insert("country".to_string(), json!(node.country));
        }
        val
    });
    Ok(Json(json!({ "enabled": enabled, "result": result })))
}

async fn post_node_ping_run(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    if !node.ping_enabled {
        return Err(AppError::bad_request(t("ping.disabled")));
    }
    request_ping_run(&st, id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.node_ping_run",
        Some(&node.name),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Storage Pools ─────────

async fn get_storage_pools(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let pools = list_storage_pools(&st, &node).await?;
    Ok(Json(serde_json::to_value(pools).map_err(AppError::internal)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatePoolBody {
    #[serde(default = "default_create")]
    mode: String,
    name: String,
    driver: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    pool_name: Option<String>,
    #[serde(default = "default_root")]
    usage: String,
    #[serde(default)]
    make_default: bool,
}
fn default_create() -> String { "create".to_string() }
fn default_root() -> String { "root".to_string() }

async fn post_storage_pool(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<CreatePoolBody>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    create_storage_pool(
        &st,
        &node,
        CreatePoolInput {
            name: body.name.trim().to_string(),
            driver: body.driver.clone(),
            source: body.source.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            pool_name: body.pool_name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            usage: body.usage.clone(),
        },
    )
    .await?;
    if body.make_default && body.usage == "root" {
        st.db
            .execute(
                r#"UPDATE "Node" SET "storagePool" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                db_params![body.name.trim(), Utc::now(), id],
            )
            .await?;
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.pool_create",
        Some(&format!("{} {} ({}, {})", node.name, body.name, body.driver, body.mode)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn post_storage_pool_default(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path((id, name)): Path<(i32, String)>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    let pools = list_storage_pools(&st, &node).await?;
    let pool = pools
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| AppError::bad_request(t("pool.notFound")))?;
    if pool.usage == "data" {
        return Err(AppError::bad_request(t("pool.dataNotDefault")));
    }
    st.db
        .execute(
            r#"UPDATE "Node" SET "storagePool" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![name, Utc::now(), id],
        )
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn del_storage_pool(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path((id, name)): Path<(i32, String)>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    delete_storage_pool(&st, &node, &name).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.pool_delete",
        Some(&format!("{} {name}", node.name)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ───────── Caddy ─────────

async fn post_caddy_install_cmd(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    body: Option<Json<RegenBody>>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    if node.public_ip.is_empty() {
        return Err(AppError::bad_request(t("node.notInstalled")));
    }
    if is_mock_node(&node) {
        mark_mock_caddy_ready(&st, node.id).await?;
        return Ok(Json(json!({
            "command": t("caddy.mockReady"),
            "scriptUrl": "",
            "expiresAt": iso(Utc::now()),
        })));
    }
    let regen = body.map(|b| b.0.regenerate).unwrap_or(false);
    let (token, expires_at) = issue_caddy_token(&st, node.id, regen).await?;
    let script_url = format!(
        "{}/api/agent/caddy/{token}/install.sh?lang={}",
        ctx.0.panel_url(&st).trim_end_matches('/'),
        current_locale().as_str()
    );
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.caddy_install",
        Some(&node.name),
    )
    .await;
    Ok(Json(json!({
        "command": format!("curl -fsSL '{script_url}' | bash"),
        "scriptUrl": script_url,
        "expiresAt": iso(expires_at),
    })))
}

async fn post_caddy_test(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let node = load_node(&st, id).await?;
    test_caddy(&st, &node).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn post_caddy_sync(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    sync_sites(&st, id).await?;
    Ok(Json(json!({ "ok": true })))
}

// ───────── IP Pool ─────────

async fn list_node_ips(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = st
        .db
        .query_all(
            r#"SELECT ip.*, i."id" AS "iId", i."name" AS "iName", i."hostname" AS "iHostname"
               FROM "IpAddress" ip
               LEFT JOIN "Instance" i ON i."id" = ip."instanceId"
               WHERE ip."nodeId" = $1
               ORDER BY ip."id" ASC"#,
            db_params![id],
        )
        .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(|r| {
            let ip = IpAddressRow::from_row(r);
            let inst = r
                .opt_i32("iId")
                .and_then(|iid| Some((iid, r.opt_str("iName")?, r.opt_str("iHostname")?)));
            to_ip_address(
                &ip,
                inst.as_ref().map(|(a, b, c)| (*a, b.as_str(), c.as_str())),
            )
        })
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
struct AddIpsBody {
    input: String,
    #[serde(default = "default_32")]
    prefix: i32,
    #[serde(default)]
    gateway: Option<String>,
    #[serde(default)]
    remark: Option<String>,
}
fn default_32() -> i32 { 32 }

async fn post_node_ips(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<AddIpsBody>,
) -> Result<Json<Value>, AppError> {
    load_node(&st, id).await?;
    if body.input.trim().is_empty() {
        return Err(AppError::bad_request(t("v.ipRequired")));
    }
    if !(1..=32).contains(&body.prefix) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let gateway = body
        .gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(gw) = gateway {
        if !is_ipv4(gw) {
            return Err(AppError::bad_request(t("v.ipv4")));
        }
    }
    let ips = expand_ip_input(&body.input, 4096).map_err(|e| AppError::bad_request(e.to_string()))?;
    let existing: HashSet<String> = st
        .db
        .query_all(r#"SELECT "address" FROM "IpAddress""#, db_params![])
        .await?
        .into_iter()
        .map(|r| r.str("address"))
        .collect();
    let remark = body
        .remark
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(100).collect::<String>());
    let now = Utc::now();
    let mut added = 0usize;
    for addr in &ips {
        if existing.contains(addr) {
            continue;
        }
        let res = st
            .db
            .execute(
                r#"INSERT INTO "IpAddress" ("nodeId", "address", "prefix", "gateway", "disabled", "remark", "createdAt")
                   VALUES ($1, $2, $3, $4, false, $5, $6) ON CONFLICT DO NOTHING"#,
                db_params![id, addr.clone(), body.prefix, gateway.map(ToString::to_string), remark.clone(), now],
            )
            .await;
        if let Ok(n) = res {
            added += n as usize;
        }
    }
    st.kv.invalidate_cache(&["catalog"]).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.ip_add",
        Some(&format!("node #{id} +{added}")),
    )
    .await;
    Ok(Json(json!({ "added": added, "skipped": ips.len().saturating_sub(added) })))
}

async fn patch_ip(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cur_row = st
        .db
        .query_opt(r#"SELECT * FROM "IpAddress" WHERE "id" = $1"#, db_params![id])
        .await?
        .ok_or_else(|| AppError::not_found(t("ip.notFound")))?;
    let cur = IpAddressRow::from_row(&cur_row);
    let disabled = opt_bool_field(obj, "disabled").unwrap_or(cur.disabled);
    let prefix = opt_i32_field(obj, "prefix").unwrap_or(cur.prefix).clamp(1, 32);
    let remark = if obj.contains_key("remark") {
        opt_str_field(obj, "remark")
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(100).collect())
    } else {
        cur.remark
    };
    let gateway = if obj.contains_key("gateway") {
        let g = opt_str_field(obj, "gateway").filter(|s| !s.is_empty());
        if let Some(ref ip) = g {
            if !is_ipv4(ip) {
                return Err(AppError::bad_request(t("v.ipv4")));
            }
        }
        g
    } else {
        cur.gateway
    };
    st.db
        .execute(
            r#"UPDATE "IpAddress" SET "disabled" = $1, "remark" = $2, "gateway" = $3, "prefix" = $4 WHERE "id" = $5"#,
            db_params![disabled, remark, gateway, prefix, id],
        )
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    let row = st
        .db
        .query_one(
            r#"SELECT ip.*, i."id" AS "iId", i."name" AS "iName", i."hostname" AS "iHostname"
               FROM "IpAddress" ip LEFT JOIN "Instance" i ON i."id" = ip."instanceId"
               WHERE ip."id" = $1"#,
            db_params![id],
        )
        .await?;
    let ip = IpAddressRow::from_row(&row);
    let inst = row
        .opt_i32("iId")
        .and_then(|iid| Some((iid, row.opt_str("iName")?, row.opt_str("iHostname")?)));
    Ok(Json(to_ip_address(
        &ip,
        inst.as_ref().map(|(a, b, c)| (*a, b.as_str(), c.as_str())),
    )))
}

async fn delete_ip(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = st
        .db
        .query_opt(r#"SELECT * FROM "IpAddress" WHERE "id" = $1"#, db_params![id])
        .await?
        .ok_or_else(|| AppError::not_found(t("ip.notFound")))?;
    let ip = IpAddressRow::from_row(&row);
    if ip.instance_id.is_some() {
        return Err(AppError::conflict(t("ip.inUse")));
    }
    st.db
        .execute(r#"DELETE FROM "IpAddress" WHERE "id" = $1"#, db_params![id])
        .await?;
    st.kv.invalidate_cache(&["catalog"]).await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/agent/check-update", post(check_agent_update))
        .route("/api/admin/certificate", get(get_certificate))
        .route("/api/admin/nodes/fingerprint", post(post_fingerprint))
        .route("/api/admin/nodes", get(list_nodes).post(create_node))
        .route(
            "/api/admin/nodes/{id}",
            get(get_node).patch(patch_node).delete(delete_node),
        )
        .route("/api/admin/nodes/{id}/install-command", post(post_install_command))
        .route("/api/admin/nodes/{id}/verify", post(post_verify))
        .route("/api/admin/nodes/{id}/connect", post(post_connect))
        .route("/api/admin/nodes/{id}/bandwidth", get(get_bandwidth))
        .route("/api/admin/nodes/{id}/usage", get(get_usage))
        .route("/api/admin/nodes/{id}/resources", get(get_resources))
        .route("/api/admin/nodes/{id}/ksm", put(put_ksm))
        .route("/api/admin/nodes/{id}/traffic-source", put(put_traffic_source))
        .route("/api/admin/nodes/{id}/protection", get(get_node_protection))
        .route("/api/admin/nodes/{id}/protection/sync", post(post_node_protection_sync))
        .route("/api/admin/nodes/{id}/protection/mode", put(put_node_protection_mode))
        .route("/api/admin/nodes/{id}/agent-command", post(post_agent_command))
        .route("/api/admin/nodes/{id}/egress", get(get_egress).post(post_egress))
        .route("/api/admin/nodes/{id}/egress/enabled", put(put_egress_enabled))
        .route(
            "/api/admin/nodes/{id}/egress/{eid}",
            put(put_egress_item).delete(delete_egress_item),
        )
        .route("/api/admin/nodes/{id}/ping", get(get_node_ping))
        .route("/api/admin/nodes/{id}/ping-run", post(post_node_ping_run))
        .route(
            "/api/admin/nodes/{id}/storage-pools",
            get(get_storage_pools).post(post_storage_pool),
        )
        .route(
            "/api/admin/nodes/{id}/storage-pools/{name}/default",
            post(post_storage_pool_default),
        )
        .route("/api/admin/nodes/{id}/storage-pools/{name}", delete(del_storage_pool))
        .route("/api/admin/nodes/{id}/caddy/install-command", post(post_caddy_install_cmd))
        .route("/api/admin/nodes/{id}/caddy/test", post(post_caddy_test))
        .route("/api/admin/nodes/{id}/caddy/sync", post(post_caddy_sync))
        .route("/api/admin/nodes/{id}/ips", get(list_node_ips).post(post_node_ips))
        .route("/api/admin/ips/{id}", patch(patch_ip).delete(delete_ip))
}
