use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use regex::Regex;
use reqwest::{Certificate, Identity};
use serde_json::{json, Value};

use crate::crypto::{random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::services::caddy::{parse_upstream, pem_to_der, render_caddy_config, CaddyAdminOptions, CaddySite, Upstream};
use crate::services::models::{find_node_by_id, NodeRow, ProxySiteRow, SiteBindingRow};
use crate::state::AppState;

pub use crate::services::caddy::{check_domain_dns, normalize_domain};

const TOKEN_TTL_SECS: i64 = 24 * 3600;

pub fn is_mock_node(node: &NodeRow) -> bool {
    node.endpoint.starts_with("mock://")
}

fn managed_admin_ca(config: Option<&Value>) -> Option<String> {
    static CA_RE: OnceLock<Regex> = OnceLock::new();
    let re = CA_RE.get_or_init(|| Regex::new(r"^paledove-admin-[a-f0-9]{16}$").unwrap());
    let issuers = config?
        .get("admin")?
        .get("identity")?
        .get("issuers")?
        .as_array()?;
    for iss in issuers {
        if iss.get("module").and_then(|v| v.as_str()) == Some("internal") {
            if let Some(ca) = iss.get("ca").and_then(|v| v.as_str()) {
                if re.is_match(ca) {
                    return Some(ca.to_string());
                }
            }
        }
    }
    None
}

fn build_caddy_http_client(ca_pem: Option<&str>, cert_pem: &str, key_pem: &str) -> Result<reqwest::Client, AppError> {
    let mut combined = String::with_capacity(cert_pem.len() + key_pem.len() + 2);
    combined.push_str(cert_pem.trim());
    combined.push('\n');
    combined.push_str(key_pem.trim());
    combined.push('\n');
    let identity = Identity::from_pem(combined.as_bytes())
        .map_err(|e| AppError::internal(format!("caddy client identity: {e}")))?;
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .identity(identity)
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10));
    if let Some(ca) = ca_pem {
        let cert = Certificate::from_pem(ca.as_bytes())
            .map_err(|e| AppError::internal(format!("caddy ca pem: {e}")))?;
        builder = builder
            .add_root_certificate(cert)
            .danger_accept_invalid_hostnames(true);
    } else {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder
        .build()
        .map_err(|e| AppError::internal(format!("caddy http client: {e}")))
}

fn caddy_origin(host: &str, port: i32) -> String {
    if host.contains(':') {
        format!("https://[{host}]:{port}")
    } else {
        format!("https://{host}:{port}")
    }
}

async fn caddy_get_config(state: &AppState, node: &NodeRow, ca_override: Option<&str>) -> Result<Value, AppError> {
    if is_mock_node(node) {
        let raw = state
            .kv
            .get(&format!("mock:caddy:{}", node.id))
            .await
            .ok()
            .flatten();
        return Ok(raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({})));
    }
    if node.public_ip.is_empty() {
        return Err(AppError::bad_request(t("caddy.notInstalled")));
    }
    let ca = ca_override.or(node.caddy_ca_cert.as_deref());
    let certs = state.certs.get().await?;
    let client = build_caddy_http_client(ca, &certs.cert_pem, &certs.key_pem)?;
    let url = format!("{}/config/", caddy_origin(&node.public_ip, node.caddy_admin_port));
    let res = client
        .get(&url)
        .header("content-type", "application/json")
        .send()
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(ToString::to_string))
            .unwrap_or(text);
        return Err(AppError::internal(format!(
            "HTTP {}: {}",
            status.as_u16(),
            msg.chars().take(500).collect::<String>()
        )));
    }
    if text.trim().is_empty() {
        Ok(Value::Null)
    } else {
        serde_json::from_str(&text).map_err(|e| AppError::internal(e.to_string()))
    }
}

async fn caddy_load(state: &AppState, node: &NodeRow, config: &Value) -> Result<(), AppError> {
    if is_mock_node(node) {
        let raw = serde_json::to_string(config).map_err(AppError::internal)?;
        state
            .kv
            .set(&format!("mock:caddy:{}", node.id), &raw)
            .await
            .map_err(AppError::internal)?;
        return Ok(());
    }
    let ca = node
        .caddy_ca_cert
        .as_deref()
        .ok_or_else(|| AppError::bad_request(t("caddy.notInstalled")))?;
    if node.public_ip.is_empty() {
        return Err(AppError::bad_request(t("caddy.notInstalled")));
    }
    let certs = state.certs.get().await?;
    let client = build_caddy_http_client(Some(ca), &certs.cert_pem, &certs.key_pem)?;
    let url = format!("{}/load", caddy_origin(&node.public_ip, node.caddy_admin_port));
    let res = client
        .post(&url)
        .header("content-type", "application/json")
        .json(config)
        .send()
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(ToString::to_string))
            .unwrap_or(text);
        return Err(AppError::internal(format!(
            "HTTP {}: {}",
            status.as_u16(),
            msg.chars().take(500).collect::<String>()
        )));
    }
    Ok(())
}

async fn probe_root_certificate(state: &AppState, node: &NodeRow) -> Result<String, AppError> {
    if node.public_ip.is_empty() {
        return Err(AppError::bad_request(t("caddy.notInstalled")));
    }
    let certs = state.certs.get().await?;
    let client = build_caddy_http_client(None, &certs.cert_pem, &certs.key_pem)?;
    let origin = caddy_origin(&node.public_ip, node.caddy_admin_port);
    let cfg_res = client
        .get(format!("{origin}/config/"))
        .send()
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let cfg_val: Value = cfg_res.json().await.unwrap_or(Value::Null);
    let ca_id = managed_admin_ca(Some(&cfg_val)).unwrap_or_else(|| "local".to_string());
    let pki_res = client
        .get(format!("{origin}/pki/ca/{ca_id}"))
        .send()
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let pki_val: Value = pki_res
        .json()
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let root = pki_val
        .get("root_certificate")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::internal("Caddy did not return its local CA certificate"))?;
    Ok(root.to_string())
}

async fn admin_options(state: &AppState, node: &NodeRow, ca_id: Option<String>) -> Result<CaddyAdminOptions, AppError> {
    let certs = state.certs.get().await?;
    Ok(CaddyAdminOptions {
        admin_port: node.caddy_admin_port,
        public_ip: node.public_ip.clone(),
        panel_cert_der: pem_to_der(&certs.cert_pem),
        ca_id,
    })
}

pub async fn initial_caddy_config(state: &AppState, node: &NodeRow) -> Result<Value, AppError> {
    let opts = admin_options(state, node, None).await?;
    Ok(render_caddy_config(&opts, &[], None))
}

pub async fn issue_caddy_token(
    state: &AppState,
    node_id: i32,
    regenerate: bool,
) -> Result<(String, DateTime<Utc>), AppError> {
    let node = find_node_by_id(&state.db, node_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
    let now = Utc::now();
    if !regenerate {
        if let (Some(enc), Some(exp)) = (&node.caddy_token_enc, node.caddy_token_expires) {
            if exp > now + chrono::Duration::hours(1) {
                if let Ok(tok) = state.crypto.decrypt(enc) {
                    return Ok((tok, exp));
                }
            }
        }
    }
    let token = random_token(24);
    let expires_at = now + chrono::Duration::seconds(TOKEN_TTL_SECS);
    let token_hash = sha256_hex(&token);
    let token_enc = state.crypto.encrypt(&token).map_err(AppError::internal)?;
    let next_status = if node.caddy_status == "NONE" {
        "PENDING"
    } else {
        node.caddy_status.as_str()
    };
    state
        .db
        .execute(
            r#"UPDATE "Node"
               SET "caddyTokenHash" = $1, "caddyTokenEnc" = $2, "caddyTokenExpires" = $3, "caddyStatus" = $4, "updatedAt" = $5
               WHERE "id" = $6"#,
            db_params![token_hash, token_enc, expires_at, next_status, now, node_id],
        )
        .await?;
    Ok((token, expires_at))
}

pub async fn node_by_caddy_token(state: &AppState, token: &str) -> Result<NodeRow, AppError> {
    let hash = sha256_hex(token);
    let row = state
        .db
        .query_opt(r#"SELECT * FROM "Node" WHERE "caddyTokenHash" = $1"#, db_params![hash])
        .await?
        .ok_or_else(|| AppError::unauthorized(t("install.tokenInvalid")))?;
    let node = NodeRow::from_row(&row);
    if node.caddy_token_expires.is_none_or(|exp| exp < Utc::now()) {
        return Err(AppError::unauthorized(t("install.tokenInvalid")));
    }
    Ok(node)
}

pub async fn register_caddy(
    state: &AppState,
    token: &str,
    root_cert: &str,
    version: Option<&str>,
    port: i32,
) -> Result<NodeRow, AppError> {
    let node = node_by_caddy_token(state, token).await?;
    let now = Utc::now();
    let updated_row = state
        .db
        .query_one(
            r#"UPDATE "Node"
               SET "caddyCaCert" = $1, "caddyAdminPort" = $2, "caddyVersion" = $3, "updatedAt" = $4
               WHERE "id" = $5
               RETURNING *"#,
            db_params![
                root_cert.trim().to_string(),
                port,
                version.map(ToString::to_string),
                now,
                node.id
            ],
        )
        .await?;
    let updated = NodeRow::from_row(&updated_row);
    test_caddy(state, &updated).await?;
    sync_sites(state, updated.id).await?;
    let final_row = state
        .db
        .query_one(
            r#"UPDATE "Node"
               SET "caddyTokenHash" = NULL, "caddyTokenEnc" = NULL, "caddyTokenExpires" = NULL, "updatedAt" = $1
               WHERE "id" = $2
               RETURNING *"#,
            db_params![Utc::now(), updated.id],
        )
        .await?;
    Ok(NodeRow::from_row(&final_row))
}

pub async fn mark_mock_caddy_ready(state: &AppState, node_id: i32) -> Result<(), AppError> {
    let now = Utc::now();
    state
        .db
        .execute(
            r#"UPDATE "Node"
               SET "caddyStatus" = 'READY', "caddyError" = NULL, "caddyVersion" = 'mock',
                   "caddyTokenHash" = NULL, "caddyTokenEnc" = NULL, "caddyTokenExpires" = NULL, "updatedAt" = $1
               WHERE "id" = $2"#,
            db_params![now, node_id],
        )
        .await?;
    sync_sites_safe(state, node_id).await;
    Ok(())
}

pub async fn test_caddy(state: &AppState, node: &NodeRow) -> Result<(), AppError> {
    let first_connect = !is_mock_node(node) && node.caddy_ca_cert.is_none();
    let res: Result<Option<String>, AppError> = async {
        let ca_cert = if first_connect {
            Some(probe_root_certificate(state, node).await?)
        } else {
            node.caddy_ca_cert.clone()
        };
        let _ = caddy_get_config(state, node, ca_cert.as_deref()).await?;
        Ok(ca_cert)
    }
    .await;

    let now = Utc::now();
    match res {
        Ok(ca_cert) => {
            if first_connect {
                state
                    .db
                    .execute(
                        r#"UPDATE "Node"
                           SET "caddyStatus" = 'READY', "caddyError" = NULL, "caddyCaCert" = $1,
                               "caddyTokenHash" = NULL, "caddyTokenEnc" = NULL, "caddyTokenExpires" = NULL, "updatedAt" = $2
                           WHERE "id" = $3"#,
                        db_params![ca_cert, now, node.id],
                    )
                    .await?;
                sync_sites_safe(state, node.id).await;
            } else {
                state
                    .db
                    .execute(
                        r#"UPDATE "Node" SET "caddyStatus" = 'READY', "caddyError" = NULL, "updatedAt" = $1 WHERE "id" = $2"#,
                        db_params![now, node.id],
                    )
                    .await?;
            }
            Ok(())
        }
        Err(e) => {
            let msg = t_vars("caddy.connectFailed", &[("message", &e.message)]);
            if !first_connect {
                let clipped: String = msg.chars().take(1000).collect();
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Node" SET "caddyStatus" = 'ERROR', "caddyError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                        db_params![clipped, now, node.id],
                    )
                    .await;
            }
            Err(AppError::bad_request(msg))
        }
    }
}

pub async fn assert_domain_available(
    state: &AppState,
    domain: &str,
    exclude_site_id: Option<i32>,
    exclude_proxy_id: Option<i32>,
) -> Result<(), AppError> {
    let site = state
        .db
        .query_opt(r#"SELECT "id" FROM "SiteBinding" WHERE "domain" = $1"#, db_params![domain])
        .await?;
    let proxy = state
        .db
        .query_opt(r#"SELECT "id" FROM "ProxySite" WHERE "domain" = $1"#, db_params![domain])
        .await?;
    if site.is_some_and(|r| Some(r.i32("id")) != exclude_site_id)
        || proxy.is_some_and(|r| Some(r.i32("id")) != exclude_proxy_id)
    {
        return Err(AppError::conflict(t("site.domainTaken")));
    }
    Ok(())
}

pub async fn sync_sites(state: &AppState, node_id: i32) -> Result<(), AppError> {
    let lock_key = format!("caddy:{node_id}");
    state
        .kv
        .with_app_lock(&lock_key, 120_000, || async {
            let node = find_node_by_id(&state.db, node_id)
                .await?
                .ok_or_else(|| AppError::not_found(t("node.notFound")))?;
            let binding_rows = state
                .db
                .query_all(
                    r#"SELECT s.*, i."status" AS "instStatus", i."privateIp" AS "instPrivateIp"
                       FROM "SiteBinding" s
                       INNER JOIN "Instance" i ON i."id" = s."instanceId"
                       WHERE i."nodeId" = $1
                       ORDER BY s."id" ASC"#,
                    db_params![node_id],
                )
                .await?;
            let proxy_rows = state
                .db
                .query_all(
                    r#"SELECT * FROM "ProxySite" WHERE "nodeId" = $1 ORDER BY "id" ASC"#,
                    db_params![node_id],
                )
                .await?;

            let mut live_bindings: Vec<(SiteBindingRow, String)> = Vec::new();
            let mut parked_ids: Vec<i32> = Vec::new();
            for r in binding_rows {
                let s = SiteBindingRow::from_row(&r);
                let inst_status = r.str("instStatus");
                let priv_ip = r.opt_str("instPrivateIp");
                let usable = priv_ip.as_deref().is_some_and(|p| !p.is_empty())
                    && !matches!(inst_status.as_str(), "SUSPENDED" | "DELETING" | "DELETED");
                if usable {
                    live_bindings.push((s, priv_ip.unwrap()));
                } else {
                    parked_ids.push(s.id);
                }
            }
            let proxies: Vec<ProxySiteRow> = proxy_rows.iter().map(ProxySiteRow::from_row).collect();
            let now = Utc::now();
            if !parked_ids.is_empty() {
                let msg = t("caddy.instanceUnavailable");
                for pid in &parked_ids {
                    let _ = state
                        .db
                        .execute(
                            r#"UPDATE "SiteBinding" SET "status" = 'PENDING', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                            db_params![msg.clone(), now, *pid],
                        )
                        .await;
                }
            }

            let live_ids: Vec<i32> = live_bindings.iter().map(|(s, _)| s.id).collect();
            let proxy_ids: Vec<i32> = proxies.iter().map(|p| p.id).collect();
            let mark_all = |status: String, err: Option<String>| {
                let db = state.db.clone();
                let l_ids = live_ids.clone();
                let p_ids = proxy_ids.clone();
                async move {
                    let ts = Utc::now();
                    for id in l_ids {
                        let _ = db
                            .execute(
                                r#"UPDATE "SiteBinding" SET "status" = $1, "lastError" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                                db_params![status.clone(), err.clone(), ts, id],
                            )
                            .await;
                    }
                    for id in p_ids {
                        let _ = db
                            .execute(
                                r#"UPDATE "ProxySite" SET "status" = $1, "lastError" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                                db_params![status.clone(), err.clone(), ts, id],
                            )
                            .await;
                    }
                }
            };

            if node.caddy_status != "READY" {
                mark_all("PENDING".to_string(), Some(t("caddy.notReady"))).await;
                return Ok(());
            }

            let mut sites = Vec::with_capacity(live_bindings.len() + proxies.len());
            for (s, priv_ip) in &live_bindings {
                sites.push(CaddySite {
                    domain: s.domain.clone(),
                    https: s.https,
                    upstream: Upstream {
                        dial: format!("{priv_ip}:{}", s.target_port),
                        host: priv_ip.clone(),
                        tls: false,
                    },
                });
            }
            for p in &proxies {
                sites.push(CaddySite {
                    domain: p.domain.clone(),
                    https: p.https,
                    upstream: parse_upstream(&p.upstream)?,
                });
            }
            let site_settings = state.settings.site().await;
            let acme = if site_settings.acme_email.is_empty() {
                None
            } else {
                Some(site_settings.acme_email.as_str())
            };
            let res: Result<(), AppError> = async {
                let current = caddy_get_config(state, &node, None).await?;
                let ca_id = managed_admin_ca(Some(&current));
                let opts = admin_options(state, &node, ca_id).await?;
                let mut config = render_caddy_config(&opts, &sites, acme);
                if let Some(pki) = current.get("apps").and_then(|a| a.get("pki")) {
                    config["apps"]["pki"] = pki.clone();
                }
                if let Some(storage) = current.get("storage") {
                    config["storage"] = storage.clone();
                }
                caddy_load(state, &node, &config).await?;
                Ok(())
            }
            .await;

            match res {
                Ok(()) => {
                    mark_all("ACTIVE".to_string(), None).await;
                    Ok(())
                }
                Err(e) => {
                    let msg: String = t_vars("caddy.syncFailed", &[("message", &e.message)])
                        .chars()
                        .take(500)
                        .collect();
                    mark_all("ERROR".to_string(), Some(msg.clone())).await;
                    Err(AppError::internal(msg))
                }
            }
        })
        .await
}

pub async fn sync_sites_safe(state: &AppState, node_id: i32) {
    let _ = sync_sites(state, node_id).await;
}
