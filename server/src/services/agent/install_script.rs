use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::error::AppError;
use crate::ip::{parse_cidr, u32_to_ip};

pub fn shq(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn dhcp_range_for(cidr: &str) -> String {
    match parse_cidr(cidr) {
        Ok(c) => {
            let start = c.network.saturating_add(2);
            let end = c.network.saturating_add(10).min(c.broadcast.saturating_sub(1));
            format!("{}-{}", u32_to_ip(start), u32_to_ip(end))
        }
        Err(_) => "10.88.0.2-10.88.0.10".to_string(),
    }
}

pub fn render_install_template(
    templates_dir: &Path,
    name: &str,
    values: &HashMap<&str, String>,
) -> Result<String, AppError> {
    let path = templates_dir.join(name);
    let template = fs::read_to_string(&path)
        .map_err(|e| AppError::internal(format!("read template {}: {e}", path.display())))?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"@@PALEDOVE_([A-Z][A-Z0-9_]*)@@").unwrap());
    let mut missing: Option<String> = None;
    let out = re.replace_all(&template, |caps: &regex::Captures| {
        let key = &caps[1];
        match values.get(key) {
            Some(v) => v.clone(),
            None => {
                missing = Some(key.to_string());
                String::new()
            }
        }
    });
    if let Some(k) = missing {
        return Err(AppError::internal(format!("Missing install template value: {k}")));
    }
    Ok(out.into_owned())
}

pub struct NodeInstallOptions<'a> {
    pub templates_dir: &'a Path,
    pub panel_url: &'a str,
    pub token: &'a str,
    pub node_name: &'a str,
    pub api_port: i32,
    pub pve_node: &'a str,
    pub pool_name: &'a str,
    pub template_storage: &'a str,
    pub storage_driver: &'a str,
    pub storage_source: Option<&'a str>,
    pub storage_size: &'a str,
    pub nat_network: &'a str,
    pub nat_cidr: &'a str,
    pub port_range_start: i32,
    pub port_range_end: i32,
    pub public_ip: &'a str,
    pub ipv6: bool,
    pub ipv6_parent: &'a str,
    pub panel_cert: Option<&'a str>,
    pub agent_install_token: Option<&'a str>,
    pub install_agent: bool,
    pub install_firewall: bool,
    pub enable_firewall_rules: bool,
    pub locale: &'a str,
}

pub fn agent_setup_section(templates_dir: &Path, panel_url: &str) -> Result<String, AppError> {
    let mut map = HashMap::new();
    map.insert("PANEL_URL", shq(panel_url));
    render_install_template(templates_dir, "agent-setup.sh", &map)
}

pub fn render_node_install_script(o: NodeInstallOptions<'_>) -> Result<String, AppError> {
    let empty = HashMap::new();
    let ui = render_install_template(o.templates_dir, "install-ui.sh", &empty)?;
    let uninstall = render_install_template(o.templates_dir, "node-uninstall.sh", &empty)?;
    let mut mgmt_vars = HashMap::new();
    mgmt_vars.insert("INSTALL_UI", ui.clone());
    mgmt_vars.insert("NODE_UNINSTALL", uninstall.clone());
    let mgmt = render_install_template(o.templates_dir, "node-manage.sh", &mgmt_vars)?;

    let agent_install = if let Some(tok) = o.agent_install_token {
        let setup = agent_setup_section(o.templates_dir, o.panel_url)?;
        format!(
            "{setup}\n\nif [ \"$INSTALL_AGENT\" = 1 ]; then\n  info \"安装宿主机 Agent / installing the host agent\"\n  install_paledove_agent {} || warn \"宿主机 Agent 安装失败，可稍后在面板中重新安装 / agent install failed\"\nfi\n\n",
            shq(tok)
        )
    } else {
        String::new()
    };

    let mut vars = HashMap::new();
    vars.insert("NODE_NAME", o.node_name.replace(['\r', '\n'], " "));
    vars.insert("PANEL_URL", shq(o.panel_url));
    vars.insert("TOKEN", shq(o.token));
    vars.insert("LOCALE", shq(o.locale));
    vars.insert("API_PORT", shq(&o.api_port.to_string()));
    vars.insert("PVE_NODE", shq(if o.pve_node.is_empty() { "pve" } else { o.pve_node }));
    vars.insert("POOL_NAME", shq(o.pool_name));
    vars.insert("TEMPLATE_STORAGE", shq(if o.template_storage.is_empty() { "local" } else { o.template_storage }));
    vars.insert("STORAGE_DRIVER", shq(o.storage_driver));
    vars.insert("STORAGE_SOURCE", shq(o.storage_source.unwrap_or("")));
    vars.insert("STORAGE_SIZE", shq(o.storage_size));
    vars.insert("NAT_NETWORK", shq(o.nat_network));
    vars.insert("NAT_CIDR", shq(o.nat_cidr));
    vars.insert("DHCP_RANGE", shq(&dhcp_range_for(o.nat_cidr)));
    vars.insert("PORT_RANGE", shq(&format!("{}:{}", o.port_range_start, o.port_range_end)));
    vars.insert("PUBLIC_IP", shq(o.public_ip));
    vars.insert("IPV6_ENABLED", shq(if o.ipv6 { "1" } else { "0" }));
    vars.insert("IPV6_PARENT", shq(o.ipv6_parent));
    vars.insert("INSTALL_AGENT", shq(if o.install_agent { "1" } else { "0" }));
    vars.insert("INSTALL_FIREWALL", shq(if o.install_firewall { "1" } else { "0" }));
    vars.insert("ENABLE_FIREWALL_RULES", shq(if o.enable_firewall_rules { "1" } else { "0" }));
    vars.insert("AGENT_AVAILABLE", shq(if o.agent_install_token.is_some() { "1" } else { "0" }));
    vars.insert("INSTALL_UI", ui);
    vars.insert("NODE_UNINSTALL", uninstall);
    vars.insert("NODE_MANAGEMENT", mgmt);
    vars.insert("PANEL_CERT", o.panel_cert.unwrap_or("").trim().to_string());
    vars.insert("AGENT_INSTALL", agent_install);

    render_install_template(o.templates_dir, "install.sh", &vars)
}

pub fn render_agent_install_script(
    templates_dir: &Path,
    panel_url: &str,
    install_token: Option<&str>,
) -> Result<String, AppError> {
    let mut vars = HashMap::new();
    vars.insert("PANEL_URL_COMMENT", panel_url.replace(['\r', '\n'], ""));
    let legacy = if let Some(tok) = install_token {
        format!(
            "PALEDOVE_INSTALL_TOKEN=\"${{PALEDOVE_INSTALL_TOKEN:-}}\"\n[ -n \"$PALEDOVE_INSTALL_TOKEN\" ] || PALEDOVE_INSTALL_TOKEN={}\n",
            shq(tok)
        )
    } else {
        String::new()
    };
    vars.insert("LEGACY_INSTALL_TOKEN", legacy);
    vars.insert("AGENT_SETUP", agent_setup_section(templates_dir, panel_url)?);
    render_install_template(templates_dir, "agent-install.sh", &vars)
}

pub fn render_caddy_install_script(
    templates_dir: &Path,
    panel_url: &str,
    token: &str,
    node_name: &str,
    admin_port: i32,
    initial_config: &Value,
    locale: &str,
) -> Result<String, AppError> {
    let mut vars = HashMap::new();
    vars.insert("NODE_NAME", node_name.replace(['\r', '\n'], " "));
    vars.insert("PANEL_URL", shq(panel_url));
    vars.insert("TOKEN", shq(token));
    vars.insert("LOCALE", shq(locale));
    vars.insert("ADMIN_PORT", shq(&admin_port.to_string()));
    vars.insert(
        "INITIAL_CONFIG",
        serde_json::to_string_pretty(initial_config).unwrap_or_else(|_| "{}".to_string()),
    );
    render_install_template(templates_dir, "caddy.sh", &vars)
}
