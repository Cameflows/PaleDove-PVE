use std::collections::HashMap;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, EXPIRES, PRAGMA};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::i18n::{current_locale, t, t_vars, Locale};
use crate::ip::is_ipv4;
use crate::middleware::{check_rate_limit, log_activity, ReqCtx};
use crate::services::agent::binary::{
    agent_binary_name, agent_manifest, download_agent_binary, load_agent_manifest,
    upgrade_instruction, AGENT_ARCHES,
};
use crate::services::agent::guest_exec::{guest_jobs, save_guest_result, GuestExecReply};
use crate::services::agent::host_traffic::{
    save_host_traffic, traffic_targets, HostCounter, HostTrafficSample,
};
use crate::services::agent::install_script::{
    render_agent_install_script, render_caddy_install_script,
};
use crate::services::agent::instance_stats::{
    instance_watch, save_instance_states, ReportedInstanceState,
};
use crate::services::agent::ipv4_check::{
    agent_ipv4_checks, save_agent_ipv4_check, AgentIpv4CheckInput,
};
use crate::services::agent::ping::{ping_config, ping_targets, save_ping_results};
use crate::services::agent::{
    consume_agent_install_token, issue_agent_install_token, node_by_agent_token, save_host_report,
    sign_response, verify_signed_request, SignedHeaders, AGENT_REPORT_INTERVAL,
};
use crate::services::egress::{
    agent_egress_config, egress_version, save_egress_status, ReportedEgressStatus,
};
use crate::services::gateway::{initial_caddy_config, node_by_caddy_token, register_caddy};
use crate::services::market_ping::{
    agent_listing_jobs, save_agent_listing_ping, AgentListingPingInput,
};
use crate::services::models::NodeRow;
use crate::services::nodes::{
    node_by_install_token, node_install_script, register_node, RegisterNodeInput,
};
use crate::services::ping_settings::PingResultDTO;
use crate::services::portmap::{
    agent_portmap_config, portmap_version, save_portmap_status, AgentPortmapStatus,
};
use crate::shared::STORAGE_DRIVERS;
use crate::state::AppState;

fn send_install_script(script: String) -> Response {
    (
        StatusCode::OK,
        [
            (
                CACHE_CONTROL,
                HeaderValue::from_static(
                    "no-store, no-cache, must-revalidate, proxy-revalidate",
                ),
            ),
            (PRAGMA, HeaderValue::from_static("no-cache")),
            (EXPIRES, HeaderValue::from_static("0")),
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/x-shellscript; charset=utf-8"),
            ),
        ],
        script,
    )
        .into_response()
}

fn validate_token(tok: &str) -> Result<(), AppError> {
    if tok.len() < 16 || tok.len() > 128 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(())
}

struct AgentAuth {
    node: NodeRow,
    secret: Option<String>,
    nonce: Option<String>,
}

async fn authenticate(
    st: &AppState,
    headers: &HeaderMap,
    method: &Method,
    uri: &Uri,
    raw_body: &[u8],
) -> Result<AgentAuth, AppError> {
    let hdr = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(sig) = hdr("x-paledove-signature") {
        let path_and_query = uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or(uri.path());
        let nonce = hdr("x-paledove-nonce").map(ToString::to_string);
        let (node, secret) = verify_signed_request(
            st,
            SignedHeaders {
                node: hdr("x-paledove-node"),
                timestamp: hdr("x-paledove-timestamp"),
                nonce: nonce.as_deref(),
                signature: Some(sig),
            },
            method.as_str(),
            path_and_query,
            raw_body,
        )
        .await?;
        return Ok(AgentAuth {
            node,
            secret: Some(secret),
            nonce,
        });
    }
    let auth_hdr = hdr("authorization").unwrap_or("");
    let tok = auth_hdr
        .strip_prefix("Bearer ")
        .or_else(|| auth_hdr.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::unauthorized(t("agent.tokenInvalid")))?;
    let node = node_by_agent_token(st, tok).await?;
    Ok(AgentAuth {
        node,
        secret: None,
        nonce: None,
    })
}

fn signed_reply(auth: &AgentAuth, body: String, content_type: &'static str) -> Response {
    let mut res = (
        StatusCode::OK,
        [
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (CONTENT_TYPE, HeaderValue::from_static(content_type)),
        ],
        body.clone(),
    )
        .into_response();
    if let (Some(sec), Some(nonce)) = (auth.secret.as_deref(), auth.nonce.as_deref()) {
        let sig = sign_response(sec, nonce, body.as_bytes());
        if let Ok(hv) = HeaderValue::from_str(&sig) {
            res.headers_mut().insert("x-paledove-signature", hv);
        }
    }
    res
}

fn signed_json(auth: &AgentAuth, val: Value) -> Response {
    let s = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_string());
    signed_reply(auth, s, "application/json; charset=utf-8")
}

#[derive(Deserialize)]
struct LangQuery {
    #[serde(default)]
    lang: Option<String>,
}

fn script_locale(q: &LangQuery) -> String {
    q.lang
        .as_deref()
        .and_then(Locale::normalize)
        .unwrap_or_else(current_locale)
        .as_str()
        .to_string()
}

// ───────── Node install & register ─────────

async fn get_node_install_script(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(token): Path<String>,
    Query(q): Query<LangQuery>,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    validate_token(&token)?;
    let node = node_by_install_token(&st, &token).await?;
    let loc = script_locale(&q);
    let script = node_install_script(&st, &node, &token, &ctx.0.panel_url(&st), &loc).await?;
    Ok(send_install_script(script))
}

async fn post_node_register(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let token = obj
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    validate_token(&token)?;
    let fingerprint = obj
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    static FP_RE: OnceLock<Regex> = OnceLock::new();
    if !FP_RE
        .get_or_init(|| Regex::new(r"^[0-9a-fA-F:]{64,95}$").unwrap())
        .is_match(&fingerprint)
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let public_ip = obj
        .get("publicIp")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| is_ipv4(s) || s.contains(':'))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
        .to_string();
    let port = obj
        .get("port")
        .and_then(|v| v.as_i64())
        .filter(|&p| (1..=65535).contains(&p))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))? as i32;

    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    let name_re = NAME_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$").unwrap());
    let opt_str = |k: &str, max: usize| -> Result<Option<String>, AppError> {
        match obj.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => {
                if s.len() > max {
                    return Err(AppError::bad_request(t("err.badRequest")));
                }
                Ok(Some(s.clone()))
            }
            _ => Err(AppError::bad_request(t("err.badRequest"))),
        }
    };
    let pve_node = opt_str("pveNode", 63)?.map(|s| s.trim().to_string());
    if let Some(ref pn) = pve_node {
        if !pn.is_empty() && !name_re.is_match(pn) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let storage_pool = opt_str("storagePool", 63)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref sp) = storage_pool {
        if !name_re.is_match(sp) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let template_storage = opt_str("templateStorage", 63)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref ts) = template_storage {
        if !name_re.is_match(ts) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let storage_driver = opt_str("storageDriver", 32)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref sd) = storage_driver {
        if !STORAGE_DRIVERS.contains(&sd.as_str()) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let storage_source = opt_str("storageSource", 512)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref ss) = storage_source {
        if ss.chars().any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let storage_size = opt_str("storageSize", 64)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref sz) = storage_size {
        static SZ_RE: OnceLock<Regex> = OnceLock::new();
        if !SZ_RE
            .get_or_init(|| Regex::new(r"(?i)^\d+(\.\d+)?\s*(MiB|GiB|TiB|MB|GB|TB)$").unwrap())
            .is_match(sz)
        {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }

    let input = RegisterNodeInput {
        token,
        fingerprint,
        public_ip,
        port,
        pve_node,
        pve_token_id: opt_str("pveTokenId", 128)?.map(|s| s.trim().to_string()),
        pve_token_secret: opt_str("pveTokenSecret", 256)?.map(|s| s.trim().to_string()),
        version: opt_str("version", 64)?,
        ipv6_address: opt_str("ipv6Address", 64)?,
        ipv6_interface: opt_str("ipv6Interface", 32)?,
        storage_pool,
        template_storage,
        storage_driver,
        storage_source,
        storage_size,
        install_agent: obj.get("installAgent").and_then(|v| v.as_bool()),
        install_firewall: obj.get("installFirewall").and_then(|v| v.as_bool()),
        enable_firewall_rules: obj.get("enableFirewallRules").and_then(|v| v.as_bool()),
    };

    let (node, result, error, ipv6) = register_node(&st, input).await?;
    let err_label = error.as_deref().unwrap_or("ok");
    log_activity(
        &st,
        Some(&ctx.0.ip),
        None,
        "agent.node_register",
        Some(&format!("{} {} {}", node.name, node.endpoint, err_label)),
    )
    .await;
    let detected = match ipv6 {
        Some((subnet, iface)) => format!(
            "\n{}",
            t_vars(
                "install.ipv6Detected",
                &[
                    ("subnet", &subnet),
                    ("iface", if iface.is_empty() { "-" } else { &iface })
                ]
            )
        ),
        None => String::new(),
    };
    if let Some(err_msg) = error {
        return Ok(Json(json!({
            "ok": false,
            "message": format!(
                "{}{}",
                t_vars("install.registerFailed", &[("name", &node.name), ("message", &err_msg)]),
                detected
            ),
        })));
    }
    let version = result.as_ref().map(|r| r.version.as_str()).unwrap_or("");
    let warnings = match result.as_ref().filter(|r| !r.warnings.is_empty()) {
        Some(r) => format!(
            "\n{}",
            r.warnings
                .iter()
                .map(|w| format!("  - {w}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        None => String::new(),
    };
    Ok(Json(json!({
        "ok": true,
        "message": format!(
            "{}{}{}",
            t_vars("install.registered", &[("name", &node.name), ("version", version)]),
            detected,
            warnings
        ),
    })))
}

// ───────── Host Agent Install, Manifest & Binary ─────────

async fn get_agent_install_script(
    State(st): State<AppState>,
    ctx: ReqCtx,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    let script = render_agent_install_script(
        &st.config.templates_directory,
        &ctx.0.panel_url(&st),
        None,
    )?;
    Ok(send_install_script(script))
}

async fn get_legacy_reporter_install_script(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(token): Path<String>,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    validate_token(&token)?;
    let node = node_by_agent_token(&st, &token).await?;
    let (install_tok, _) = issue_agent_install_token(&st, node.id).await?;
    let script = render_agent_install_script(
        &st.config.templates_directory,
        &ctx.0.panel_url(&st),
        Some(&install_tok),
    )?;
    Ok(send_install_script(script))
}

async fn get_agent_install_config(
    State(st): State<AppState>,
    ctx: ReqCtx,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    let token = headers
        .get("x-paledove-install-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    static TOK_RE: OnceLock<Regex> = OnceLock::new();
    if !TOK_RE
        .get_or_init(|| Regex::new(r"^pdi_[A-Za-z0-9_-]{16,64}$").unwrap())
        .is_match(token)
    {
        return Err(AppError::unauthorized(t("agent.installTokenInvalid")));
    }
    let (node, secret) = consume_agent_install_token(&st, token).await?;
    log_activity(&st, Some(&ctx.0.ip), None, "agent.install", Some(&node.name)).await;
    let body = format!(
        "PANEL_URL={}\nNODE_ID={}\nAGENT_SECRET={}\n",
        ctx.0.panel_url(&st),
        node.id,
        secret
    );
    Ok((
        StatusCode::OK,
        [
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            ),
        ],
        body,
    )
        .into_response())
}

#[derive(Deserialize)]
struct ManifestQuery {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

async fn get_agent_manifest(
    State(st): State<AppState>,
    Query(q): Query<ManifestQuery>,
) -> Result<Response, AppError> {
    let m = load_agent_manifest(&st).await?;
    if q.format.as_deref() == Some("text") {
        let pinned = q.version.as_deref() == Some("1");
        let lines: Vec<String> = m
            .files
            .iter()
            .map(|(arch, f)| {
                if pinned {
                    format!("{arch} {} {} {}", f.sha256, f.size, m.version)
                } else {
                    format!("{arch} {} {}", f.sha256, f.size)
                }
            })
            .collect();
        return Ok((
            StatusCode::OK,
            [
                (CACHE_CONTROL, HeaderValue::from_static("no-store")),
                (
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                ),
            ],
            format!("{}\n", lines.join("\n")),
        )
            .into_response());
    }
    Ok((
        StatusCode::OK,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(m),
    )
        .into_response())
}

#[derive(Deserialize)]
struct BinaryQuery {
    #[serde(default)]
    v: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
}

async fn get_agent_binary(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(arch): Path<String>,
    Query(q): Query<BinaryQuery>,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    if !AGENT_ARCHES.contains(&arch.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if let Some(ref s) = q.sha256 {
        static SHA_RE: OnceLock<Regex> = OnceLock::new();
        if !SHA_RE
            .get_or_init(|| Regex::new(r"^[a-f0-9]{64}$").unwrap())
            .is_match(s)
        {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    if let Some(ref v) = q.v {
        static VER_RE: OnceLock<Regex> = OnceLock::new();
        if !VER_RE
            .get_or_init(|| Regex::new(r"^[A-Za-z0-9._-]{1,64}$").unwrap())
            .is_match(v)
        {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let data = download_agent_binary(&st, &arch, q.v.as_deref(), q.sha256.as_deref()).await?;
    let disp = format!("attachment; filename=\"{}\"", agent_binary_name(&arch));
    let mut res = (StatusCode::OK, data).into_response();
    let h = res.headers_mut();
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(hv) = HeaderValue::from_str(&disp) {
        h.insert(CONTENT_DISPOSITION, hv);
    }
    Ok(res)
}

// ───────── Signed Agent Runtime Protocol ─────────

fn parse_json_body(raw: &Bytes) -> Result<Value, AppError> {
    if raw.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(raw).map_err(|_| AppError::bad_request(t("err.badRequest")))
}

async fn post_node_report(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-report", &ctx.0.ip, 30, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    let mut val = parse_json_body(&raw_body)?;
    let obj = val
        .as_object_mut()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let cpu = obj
        .get("cpu")
        .and_then(|v| v.as_f64())
        .filter(|&c| c.is_finite() && (0.0..=100.0).contains(&c))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let load_ok = obj
        .get("load")
        .and_then(|v| v.as_array())
        .is_some_and(|a| {
            a.len() == 3 && a.iter().all(|x| x.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0))
        });
    let uptime_ok = obj
        .get("uptime")
        .and_then(|v| v.as_f64())
        .is_some_and(|n| n.is_finite() && n >= 0.0);
    if !load_ok || !uptime_ok || !cpu.is_finite() {
        return Err(AppError::bad_request(t("err.badRequest")));
    }

    let raw_traffic = obj.remove("traffic");
    let capabilities: Vec<String> = obj
        .get("capabilities")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let has_cap = |c: &str| capabilities.iter().any(|x| x == c);
    let release = obj
        .get("release")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let arch = obj
        .get("arch")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let traffic_ready = obj
        .get("trafficAccounting")
        .and_then(|v| v.as_object())
        .is_some_and(|ta| {
            ta.get("scope").and_then(|s| s.as_str()) == Some("public-v1")
                && ta.get("ready").and_then(|b| b.as_bool()) == Some(true)
        });

    let local_pve = crate::services::protection::matches_local_pve(obj.get("pve"), &auth.node.pve_node);
    save_host_report(&st, auth.node.id, val, Some(&ctx.0.ip)).await?;

    if auth.secret.is_some() && auth.node.traffic_source == "agent" && has_cap("public-traffic-v1") && traffic_ready {
        if let Some(Value::Array(arr)) = raw_traffic {
            let mut samples = Vec::new();
            for item in arr.into_iter().take(4096) {
                if let Some(o) = item.as_object() {
                    let Some(name) = o.get("name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let scope = o.get("scope").and_then(|v| v.as_str()).map(ToString::to_string);
                    let mut ifaces = HashMap::new();
                    if let Some(io) = o.get("interfaces").and_then(|v| v.as_object()) {
                        for (k, iv) in io {
                            if (k == "eth0" || k == "eth1") && ifaces.len() < 2 {
                                if let Ok(c) = serde_json::from_value::<HostCounter>(iv.clone()) {
                                    if !c.generation.is_empty() && c.rx >= 0.0 && c.tx >= 0.0 {
                                        ifaces.insert(k.clone(), c);
                                    }
                                }
                            }
                        }
                    }
                    samples.push(HostTrafficSample {
                        name: name.to_string(),
                        scope,
                        interfaces: ifaces,
                    });
                }
            }
            let ts_ms = headers
                .get("x-paledove-timestamp")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
            let _ = save_host_traffic(&st, auth.node.id, samples, ts_ms).await;
        }
    }

    let latest = agent_manifest(&st).await.version;
    let mut reply = serde_json::Map::new();
    reply.insert("ok".into(), json!(true));
    reply.insert("interval".into(), json!(AGENT_REPORT_INTERVAL));
    reply.insert("latest".into(), json!(latest));

    if auth.secret.is_some() {
        if has_cap("ksm-v1") && matches!(auth.node.ksm_mode.as_str(), "on" | "off") {
            reply.insert("ksm".into(), json!({ "enabled": auth.node.ksm_mode == "on" }));
        }
        if auth.node.traffic_source == "agent" && has_cap("public-traffic-v1") {
            let pve_node = if auth.node.pve_node.is_empty() {
                "pve"
            } else {
                auth.node.pve_node.as_str()
            };
            if let Ok(tt) = traffic_targets(&st, auth.node.id, pve_node).await {
                reply.insert("traffic".into(), tt);
            }
        }
        if has_cap("guest-exec") {
            let gj = guest_jobs(&st, auth.node.id).await;
            reply.insert("guestJobs".into(), json!(gj));
        }
        if let Some(upg) = upgrade_instruction(
            &st,
            &ctx.0.panel_url(&st),
            release.as_deref(),
            arch.as_deref(),
        )
        .await
        {
            reply.insert("upgrade".into(), json!(upg));
        }
        if let Some(p) = ping_config(&st, &auth.node).await {
            reply.insert("ping".into(), p);
        }
        if has_cap("instance-stats") {
            if let Some(iw) = instance_watch(&st, auth.node.id).await {
                reply.insert("instances".into(), iw);
            }
        }
        if has_cap("egress") {
            reply.insert(
                "egress".into(),
                json!({ "version": egress_version(&st.kv, auth.node.id).await }),
            );
        }
        if has_cap("portmap") {
            reply.insert(
                "portmap".into(),
                json!({ "version": portmap_version(&st.kv, auth.node.id).await }),
            );
        }
        if has_cap("listing-ping-v2") {
            let jobs = agent_listing_jobs(&st, auth.node.id).await;
            if !jobs.is_empty() {
                reply.insert("listingPings".into(), json!(jobs));
            }
        }
        if has_cap("ipv4-check") {
            let checks = agent_ipv4_checks(&st, auth.node.id).await;
            if !checks.is_empty() {
                reply.insert("ipv4Checks".into(), json!(checks));
            }
        }
        if has_cap(crate::services::protection::CAPABILITY) {
            let prot_node = if local_pve {
                crate::services::protection::maybe_auto_initiate_takeover(
                    &st, &auth.node, has_cap(crate::services::protection::DISK_CAPABILITY),
                ).await
            } else {
                auth.node.clone()
            };
            reply.insert(
                "protection".into(),
                crate::services::protection::heartbeat_hint(&prot_node),
            );
        }
    }

    Ok(signed_json(&auth, Value::Object(reply)))
}

async fn get_protection(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-report", &ctx.0.ip, 30, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("err.unauthorized")));
    }
    let rules = crate::services::protection::build_agent_rules(&st, &auth.node).await?;
    Ok(signed_json(&auth, rules))
}

async fn post_protection_state(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-report", &ctx.0.ip, 60, 60).await?;
    if raw_body.len() > crate::services::protection::MAX_REPORT_BODY_BYTES {
        return Err(AppError::bad_request(t("protection.reportTooLarge")));
    }
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("err.unauthorized")));
    }
    let report: crate::services::protection::AgentProtectionStateReport =
        serde_json::from_slice(&raw_body)
            .map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    let result = crate::services::protection::ingest_agent_state(&st, &auth.node, report).await?;
    Ok(signed_json(&auth, result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GuestResultBody {
    request_id: String,
    exit_code: i32,
    stdout: String,
    stderr: String,
    #[serde(default)]
    error: bool,
}

async fn post_guest_result(
    State(st): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let body: GuestResultBody =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if uuid::Uuid::parse_str(&body.request_id).is_err()
        || !(-1..=255).contains(&body.exit_code)
        || body.stdout.len() > 65536
        || body.stderr.len() > 65536
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let ok = save_guest_result(
        &st,
        auth.node.id,
        &body.request_id,
        GuestExecReply {
            exit_code: body.exit_code,
            stdout: body.stdout,
            stderr: body.stderr,
            error: body.error,
        },
    )
    .await;
    Ok(signed_json(&auth, json!({ "ok": ok })))
}

async fn get_vm_limits(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-vmlimits", &ctx.0.ip, 10, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &[]).await?;
    // Legacy agents release their own transient limits only on a trusted, empty response.
    Ok(signed_reply(&auth, String::new(), "text/plain; charset=utf-8"))
}

async fn get_ping_targets(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-pingtargets", &ctx.0.ip, 10, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &[]).await?;
    let targets = ping_targets(&st, auth.node.id).await;
    Ok(signed_json(&auth, targets))
}

async fn post_listing_ping(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-listingping", &ctx.0.ip, 20, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let body: AgentListingPingInput =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if body.id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let ok = save_agent_listing_ping(&st, auth.node.id, body).await?;
    Ok(signed_json(&auth, json!({ "ok": ok })))
}

async fn post_ipv4_check(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-ipv4check", &ctx.0.ip, 30, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let body: AgentIpv4CheckInput =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if body.id <= 0 || uuid::Uuid::parse_str(&body.request_id).is_err() {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let ok = save_agent_ipv4_check(&st, auth.node.id, body).await;
    Ok(signed_json(&auth, json!({ "ok": ok })))
}

#[derive(Deserialize)]
struct PingResultsBody {
    method: String,
    results: Vec<PingResultDTO>,
}

async fn post_ping_results(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-pingres", &ctx.0.ip, 10, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    let body: PingResultsBody =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if !matches!(body.method.as_str(), "icmp" | "tcp") || body.results.len() > 500 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let ok = save_ping_results(&st, auth.node.id, &body.method, body.results).await;
    Ok(signed_json(&auth, json!({ "ok": ok })))
}

async fn get_egress(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-egress", &ctx.0.ip, 20, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &[]).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let cfg = agent_egress_config(&st, &auth.node).await?;
    Ok(signed_json(&auth, cfg))
}

async fn post_egress_status(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-egress-st", &ctx.0.ip, 20, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let body: ReportedEgressStatus =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if body.version < 0 || body.items.len() > 100 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    save_egress_status(&st.kv, auth.node.id, body).await;
    Ok(signed_json(&auth, json!({ "ok": true })))
}

async fn get_portmaps(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-portmaps", &ctx.0.ip, 30, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &[]).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let cfg = agent_portmap_config(&st, &auth.node).await?;
    Ok(signed_json(&auth, json!(cfg)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortmapStatusBody {
    version: i64,
    #[serde(default = "default_true")]
    ok: bool,
    #[serde(default)]
    applied_count: i32,
    #[serde(default)]
    error: Option<String>,
}

fn default_true() -> bool {
    true
}

async fn post_portmaps_status(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-portmaps-st", &ctx.0.ip, 30, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let body: PortmapStatusBody =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if body.version < 0 || body.applied_count < 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    save_portmap_status(
        &st.kv,
        auth.node.id,
        AgentPortmapStatus {
            version: body.version,
            ok: body.ok,
            applied_count: body.applied_count,
            error: body.error,
            updated_at: None,
        },
    )
    .await;
    Ok(signed_json(&auth, json!({ "ok": true })))
}

#[derive(Deserialize)]
struct InstanceStatesBody {
    states: Vec<ReportedInstanceState>,
}

async fn post_instance_states(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-istates", &ctx.0.ip, 60, 60).await?;
    let auth = authenticate(&st, &headers, &method, &uri, &raw_body).await?;
    if auth.secret.is_none() {
        return Err(AppError::unauthorized(t("agent.tokenInvalid")));
    }
    let body: InstanceStatesBody =
        serde_json::from_slice(&raw_body).map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if body.states.len() > 50 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    static INST_RE: OnceLock<Regex> = OnceLock::new();
    let re = INST_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$").unwrap());
    for s in &body.states {
        if !re.is_match(&s.name) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    save_instance_states(&st, auth.node.id, body.states).await;
    let watch = instance_watch(&st, auth.node.id).await;
    Ok(signed_json(&auth, json!({ "ok": true, "watch": watch })))
}

// ───────── Caddy Install & Register ─────────

async fn get_caddy_install_script(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(token): Path<String>,
    Query(q): Query<LangQuery>,
) -> Result<Response, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    validate_token(&token)?;
    let node = node_by_caddy_token(&st, &token).await?;
    let init = initial_caddy_config(&st, &node).await?;
    let loc = script_locale(&q);
    let script = render_caddy_install_script(
        &st.config.templates_directory,
        &ctx.0.panel_url(&st),
        &token,
        &node.name,
        node.caddy_admin_port,
        &init,
        &loc,
    )?;
    Ok(send_install_script(script))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CaddyRegisterBody {
    token: String,
    root_cert: String,
    #[serde(default)]
    version: Option<String>,
    port: i32,
}

async fn post_caddy_register(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Json(body): Json<CaddyRegisterBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "agent-public", &ctx.0.ip, 30, 60).await?;
    validate_token(&body.token)?;
    if !body.root_cert.contains("BEGIN CERTIFICATE")
        || body.root_cert.len() > 10_000
        || !(1..=65535).contains(&body.port)
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    match register_caddy(
        &st,
        &body.token,
        &body.root_cert,
        body.version.as_deref(),
        body.port,
    )
    .await
    {
        Ok(node) => {
            log_activity(
                &st,
                Some(&ctx.0.ip),
                None,
                "agent.caddy_register",
                Some(&node.name),
            )
            .await;
            Ok(Json(json!({
                "ok": true,
                "message": t_vars("caddy.registered", &[("name", &node.name)]),
            })))
        }
        Err(e) => Ok(Json(json!({ "ok": false, "message": e.message }))),
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/agent/nodes/{token}/install.sh", get(get_node_install_script))
        .route("/api/agent/nodes/register", post(post_node_register))
        .route("/api/agent/install.sh", get(get_agent_install_script))
        .route(
            "/api/agent/reporter/{token}/install.sh",
            get(get_legacy_reporter_install_script),
        )
        .route("/api/agent/install-config", get(get_agent_install_config))
        .route("/api/agent/manifest.json", get(get_agent_manifest))
        .route("/api/agent/binary/{arch}", get(get_agent_binary))
        .route("/api/agent/nodes/report", post(post_node_report))
        .route("/api/agent/nodes/guest-result", post(post_guest_result))
        .route("/api/agent/nodes/vm-limits", get(get_vm_limits))
        .route("/api/agent/nodes/ping-targets", get(get_ping_targets))
        .route("/api/agent/nodes/listing-ping", post(post_listing_ping))
        .route("/api/agent/nodes/ipv4-check", post(post_ipv4_check))
        .route("/api/agent/nodes/ping-results", post(post_ping_results))
        .route("/api/agent/nodes/egress", get(get_egress))
        .route("/api/agent/nodes/egress-status", post(post_egress_status))
        .route("/api/agent/nodes/portmaps", get(get_portmaps))
        .route("/api/agent/nodes/portmaps-status", post(post_portmaps_status))
        .route("/api/agent/nodes/protection", get(get_protection))
        .route("/api/agent/nodes/protection-state", post(post_protection_state))
        .route("/api/agent/nodes/instance-states", post(post_instance_states))
        .route("/api/agent/caddy/{token}/install.sh", get(get_caddy_install_script))
        .route("/api/agent/caddy/register", post(post_caddy_register))
}
