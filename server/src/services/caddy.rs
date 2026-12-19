use std::net::IpAddr;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::i18n::{t, t_vars};

pub fn normalize_domain(input: &str) -> Result<String, AppError> {
    let domain = input.trim().to_ascii_lowercase();
    let domain = domain.strip_suffix('.').unwrap_or(&domain);
    if domain.is_empty() || domain.len() > 253 {
        return Err(AppError::bad_request(t("site.invalidDomain")));
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return Err(AppError::bad_request(t("site.invalidDomain")));
    }
    for (i, label) in labels.iter().enumerate() {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            return Err(AppError::bad_request(t("site.invalidDomain")));
        }
        if !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err(AppError::bad_request(t("site.invalidDomain")));
        }
        if i == labels.len() - 1 && !label.as_bytes()[0].is_ascii_lowercase() {
            return Err(AppError::bad_request(t("site.invalidDomain")));
        }
    }
    Ok(domain.to_string())
}

pub async fn check_domain_dns(domain: &str, expected_ip: &str) -> Result<(), AppError> {
    let lookup = tokio::net::lookup_host((domain, 80)).await;
    let addrs: Vec<String> = match lookup {
        Ok(iter) => iter
            .filter_map(|sa| match sa.ip() {
                IpAddr::V4(v4) => Some(v4.to_string()),
                IpAddr::V6(_) => None,
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    if addrs.is_empty() {
        return Err(AppError::bad_request(t_vars(
            "site.dnsUnresolved",
            &[("domain", domain), ("ip", expected_ip)],
        )));
    }
    if !addrs.iter().any(|a| a == expected_ip) {
        return Err(AppError::bad_request(t_vars(
            "site.dnsMismatch",
            &[
                ("domain", domain),
                ("current", &addrs.join(", ")),
                ("ip", expected_ip),
            ],
        )));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Upstream {
    pub dial: String,
    pub host: String,
    pub tls: bool,
}

fn valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

pub fn parse_upstream(input: &str) -> Result<Upstream, AppError> {
    let raw = input.trim();
    let lower = raw.to_ascii_lowercase();
    let (host, port, tls) = if lower.starts_with("http://") || lower.starts_with("https://") {
        let u = url::Url::parse(raw).map_err(|_| AppError::bad_request(t("caddy.invalidUpstream")))?;
        if (!u.path().is_empty() && u.path() != "/") || u.query().is_some() || !u.username().is_empty() {
            return Err(AppError::bad_request(t("caddy.invalidUpstream")));
        }
        let tls = u.scheme() == "https";
        let host = u
            .host_str()
            .ok_or_else(|| AppError::bad_request(t("caddy.invalidUpstream")))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = u.port().unwrap_or(if tls { 443 } else { 80 });
        (host, port, tls)
    } else {
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"^(\[[0-9a-fA-F:.]+\]|[^:/\s]+)(?::(\d{1,5}))?$").unwrap());
        let caps = re
            .captures(raw)
            .ok_or_else(|| AppError::bad_request(t("caddy.invalidUpstream")))?;
        let host = caps[1]
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port: u16 = match caps.get(2) {
            Some(m) => m
                .as_str()
                .parse()
                .map_err(|_| AppError::bad_request(t("caddy.invalidUpstream")))?,
            None => 80,
        };
        (host, port, false)
    };

    let parsed_ip = host.parse::<IpAddr>().ok();
    if (parsed_ip.is_none() && !valid_hostname(&host)) || port == 0 {
        return Err(AppError::bad_request(t("caddy.invalidUpstream")));
    }
    let dial_host = match parsed_ip {
        Some(IpAddr::V6(_)) => format!("[{host}]"),
        _ => host.clone(),
    };
    Ok(Upstream {
        dial: format!("{dial_host}:{port}"),
        host,
        tls,
    })
}

#[derive(Debug, Clone)]
pub struct CaddySite {
    pub domain: String,
    pub https: bool,
    pub upstream: Upstream,
}

#[derive(Debug, Clone)]
pub struct CaddyAdminOptions {
    pub admin_port: i32,
    pub public_ip: String,
    pub panel_cert_der: String,
    pub ca_id: Option<String>,
}

pub fn pem_to_der(pem: &str) -> String {
    pem.replace("-----BEGIN CERTIFICATE-----", "")
        .replace("-----END CERTIFICATE-----", "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

pub fn caddy_admin_block(o: &CaddyAdminOptions) -> Value {
    let mut issuer = json!({ "module": "internal" });
    if let Some(ca) = o.ca_id.as_deref() {
        issuer["ca"] = json!(ca);
    }
    json!({
        "listen": "localhost:2019",
        "identity": {
            "identifiers": [o.public_ip],
            "issuers": [issuer]
        },
        "remote": {
            "listen": format!(":{}", o.admin_port),
            "access_control": [{ "public_keys": [o.panel_cert_der] }]
        }
    })
}

fn caddy_route(site: &CaddySite) -> Value {
    let mut proxy = json!({
        "handler": "reverse_proxy",
        "upstreams": [{ "dial": site.upstream.dial }]
    });
    if site.upstream.tls {
        proxy["transport"] = json!({ "protocol": "http", "tls": {} });
        proxy["headers"] = json!({
            "request": { "set": { "Host": ["{http.reverse_proxy.upstream.hostport}"] } }
        });
    }
    json!({
        "match": [{ "host": [site.domain] }],
        "handle": [proxy],
        "terminal": true
    })
}

pub fn render_caddy_config(
    admin: &CaddyAdminOptions,
    sites: &[CaddySite],
    acme_email: Option<&str>,
) -> Value {
    let secure: Vec<Value> = sites.iter().filter(|s| s.https).map(caddy_route).collect();
    let plain: Vec<Value> = sites.iter().filter(|s| !s.https).map(caddy_route).collect();
    let mut servers = serde_json::Map::new();
    if !secure.is_empty() {
        servers.insert(
            "paledove_https".to_string(),
            json!({ "listen": [":443"], "routes": secure }),
        );
    }
    if !plain.is_empty() {
        servers.insert(
            "paledove_http".to_string(),
            json!({ "listen": [":80"], "routes": plain }),
        );
    }
    let mut apps = serde_json::Map::new();
    if !servers.is_empty() {
        apps.insert("http".to_string(), json!({ "servers": Value::Object(servers) }));
    }
    if let Some(email) = acme_email.filter(|s| !s.is_empty()) {
        if !secure.is_empty() {
            apps.insert(
                "tls".to_string(),
                json!({
                    "automation": {
                        "policies": [{ "issuers": [{ "module": "acme", "email": email }] }]
                    }
                }),
            );
        }
    }
    json!({
        "admin": caddy_admin_block(admin),
        "apps": Value::Object(apps),
    })
}
