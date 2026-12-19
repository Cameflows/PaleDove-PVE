use std::collections::HashMap;
use std::net::IpAddr;

use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::error::AppError;

pub type PveConfig = HashMap<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PveGuestType {
    Lxc,
    Qemu,
}

impl PveGuestType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Lxc => "lxc",
            Self::Qemu => "qemu",
        }
    }

    pub fn instance_type(&self) -> &'static str {
        match self {
            Self::Lxc => "container",
            Self::Qemu => "virtual-machine",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PveRef {
    pub vmid: Option<i32>,
    pub name: String,
    pub guest_type: Option<PveGuestType>,
}

impl PveRef {
    pub fn from_name(name: impl Into<String>) -> Self {
        Self {
            vmid: None,
            name: name.into(),
            guest_type: None,
        }
    }

    pub fn from_instance(vmid: Option<i32>, name: impl Into<String>, inst_type: &str) -> Self {
        let gt = if inst_type == "LXC_NAT" {
            Some(PveGuestType::Lxc)
        } else {
            Some(PveGuestType::Qemu)
        };
        Self {
            vmid,
            name: name.into(),
            guest_type: gt,
        }
    }

    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if let Some(id) = self.vmid {
            id.to_string()
        } else {
            String::new()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveImageSource {
    pub protocol: String,
    pub alias: String,
    pub vm_source: Option<String>,
    pub server: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PveDiskIoLimits {
    pub mbps_rd: Option<u32>,
    pub mbps_wr: Option<u32>,
    pub iops_rd: Option<u32>,
    pub iops_wr: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct PveInstanceCreate {
    pub vmid: i32,
    pub name: String,
    pub hostname: String,
    pub guest_type: PveGuestType,
    pub storage_pool: String,
    pub template_storage: String,
    pub disk_gb: i32,
    pub source: PveImageSource,
    pub config: PveConfig,
    pub disk_limits: Option<PveDiskIoLimits>,
    pub password: Option<String>,
    pub ssh_keys: Vec<String>,
    pub cloud_init_user_data: Option<String>,
    pub cloud_init_network_config: Option<String>,
    pub start: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveInstance {
    pub vmid: i32,
    pub name: String,
    pub guest_type: PveGuestType,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    pub template: bool,
    pub description: String,
    pub config: PveConfig,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveNetworkAddress {
    pub family: String,
    pub address: String,
    pub netmask: String,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PveNetworkCounters {
    pub bytes_received: i64,
    pub bytes_sent: i64,
    pub packets_received: i64,
    pub packets_sent: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveNicState {
    pub addresses: Vec<PveNetworkAddress>,
    pub counters: PveNetworkCounters,
    pub hwaddr: String,
    pub host_name: String,
    pub mtu: i32,
    pub state: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PveDiskUsage {
    pub usage: i64,
    pub total: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PveMemoryState {
    pub usage: i64,
    pub usage_peak: i64,
    pub total: Option<i64>,
    pub swap_usage: i64,
    pub swap_usage_peak: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PveCpuState {
    pub usage: i64,
    pub allocated_time: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveInstanceState {
    pub status: String,
    pub cpu_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<f64>,
    pub disk_read_bytes: Option<i64>,
    pub disk_write_bytes: Option<i64>,
    /// PVE host NIC counters, kept separate from the guest-wide total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nic_bytes: Option<HashMap<String, [i64; 2]>>,
    pub disk: Option<HashMap<String, PveDiskUsage>>,
    pub memory: PveMemoryState,
    pub network: Option<HashMap<String, PveNicState>>,
    pub pid: i64,
    pub processes: i64,
    pub uptime: Option<i64>,
    pub cpu: PveCpuState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveInstanceFull {
    pub vmid: i32,
    pub name: String,
    pub guest_type: PveGuestType,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: String,
    pub template: bool,
    pub description: String,
    pub config: PveConfig,
    pub created_at: String,
    pub state: Option<PveInstanceState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveServer {
    pub pve_node: String,
    pub version: String,
    pub release: String,
    pub kernel: String,
    pub arch: String,
    pub os_name: Option<String>,
    pub os_version: Option<String>,
    pub nodes: Vec<String>,
    pub cluster_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveCpuInfo {
    pub total: i32,
    pub sockets: i32,
    pub cores_per_socket: i32,
    pub model: String,
    pub mhz: Option<i32>,
    pub architecture: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveMemInfo {
    pub total: i64,
    pub used: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveLoadAvg {
    pub avg1: f64,
    pub avg5: f64,
    pub avg15: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveDiskInfo {
    pub name: String,
    pub model: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub size: i64,
    pub ssd: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PveNicInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub active: bool,
    pub cidr: Option<String>,
    pub address: Option<String>,
    pub bridge_ports: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveResources {
    pub cpu_percent: Option<f64>,
    pub ksm_shared: Option<i64>,
    pub cpu: PveCpuInfo,
    pub memory: PveMemInfo,
    pub swap: Option<PveMemInfo>,
    pub uptime: Option<i64>,
    pub load: Option<PveLoadAvg>,
    pub disks: Vec<PveDiskInfo>,
    pub nics: Vec<PveNicInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveStoragePool {
    pub name: String,
    pub driver: String,
    pub status: String,
    pub active: bool,
    pub enabled: bool,
    pub shared: bool,
    pub content: Vec<String>,
    pub total: i64,
    pub used: i64,
    pub avail: i64,
    pub path: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PveStoragePoolCreate {
    pub storage: String,
    pub kind: String,
    pub content: Option<String>,
    pub path: Option<String>,
    pub pool: Option<String>,
    pub vgname: Option<String>,
    pub thinpool: Option<String>,
    pub nodes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveNetwork {
    pub iface: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub active: bool,
    pub autostart: bool,
    pub cidr: Option<String>,
    pub address: Option<String>,
    pub netmask: Option<String>,
    pub gateway: Option<String>,
    pub bridge_ports: Option<String>,
    pub comments: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PveNetworkCreate {
    pub iface: String,
    pub autostart: bool,
    pub cidr: Option<String>,
    pub comments: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PveNetworkState {
    pub state: Option<String>,
    pub mtu: Option<i32>,
    pub bytes_received: Option<i64>,
    pub bytes_sent: Option<i64>,
    pub rate: Option<(i64, i64)>,
}

#[derive(Debug, Clone)]
pub struct PveMigrationTarget {
    pub pve_node: String,
    pub host: String,
    pub port: u16,
    pub token_id: String,
    pub token_secret: String,
    pub fingerprint: Option<String>,
    pub target_vmid: i32,
    pub source_storage: String,
    pub target_storage: String,
    pub source_bridge: String,
    pub target_bridge: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PveVncTicket {
    pub port: u16,
    pub ticket: String,
    pub password: String,
    pub user: String,
    pub upid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone)]
pub enum TerminalCmd {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

#[derive(Debug, Clone)]
pub enum TerminalEvent {
    Data(Vec<u8>),
    Exit(Option<String>),
}

pub struct TerminalHandle {
    pub tx: mpsc::UnboundedSender<TerminalCmd>,
    pub rx: mpsc::UnboundedReceiver<TerminalEvent>,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct PveError {
    pub message: String,
    pub status_code: u16,
}

impl PveError {
    pub fn new(message: impl Into<String>, status_code: u16) -> Self {
        Self {
            message: message.into(),
            status_code,
        }
    }

    pub fn is_not_found(&self) -> bool {
        self.status_code == 404
    }
}

impl From<PveError> for AppError {
    fn from(e: PveError) -> Self {
        AppError::pve(e.message)
    }
}

#[async_trait]
pub trait PveApi: Send + Sync {
    fn endpoint(&self) -> &str;
    fn pve_node(&self) -> &str;

    async fn get_server(&self) -> Result<PveServer, PveError>;
    async fn get_resources(&self) -> Result<PveResources, PveError>;

    async fn list_storage_pools(&self) -> Result<Vec<PveStoragePool>, PveError>;
    async fn get_storage_pool(&self, pool: &str) -> Result<PveStoragePool, PveError>;
    async fn create_storage_pool(&self, req: PveStoragePoolCreate) -> Result<(), PveError>;
    async fn delete_storage_pool(&self, name: &str) -> Result<(), PveError>;

    async fn list_networks(&self) -> Result<Vec<PveNetwork>, PveError>;
    async fn get_network(&self, iface: &str) -> Result<PveNetwork, PveError>;
    async fn create_network(&self, req: PveNetworkCreate) -> Result<(), PveError>;
    async fn delete_network(&self, iface: &str) -> Result<(), PveError>;
    async fn get_network_state(&self, iface: &str) -> Result<PveNetworkState, PveError>;

    async fn next_vmid(&self) -> Result<i32, PveError>;
    async fn list_instances(&self) -> Result<Vec<PveInstanceFull>, PveError>;
    async fn list_metrics(&self, _disk_io: bool) -> Result<Vec<PveInstanceFull>, PveError> {
        self.list_instances().await
    }
    async fn get_instance(&self, rf: &PveRef) -> Result<PveInstance, PveError>;
    async fn get_instance_state(&self, rf: &PveRef) -> Result<PveInstanceState, PveError>;
    async fn instance_exists(&self, rf: &PveRef) -> Result<bool, PveError>;

    async fn create_instance(&self, req: PveInstanceCreate) -> Result<(), PveError>;
    async fn update_config(&self, rf: &PveRef, set: PveConfig, del: &[String]) -> Result<(), PveError>;
    async fn resize_disk(&self, rf: &PveRef, disk: &str, size_gb: i32) -> Result<(), PveError>;
    async fn set_state(&self, rf: &PveRef, action: &str, force: bool, timeout: u64) -> Result<(), PveError>;
    async fn delete_instance(&self, rf: &PveRef, purge: bool, preserve_disks: &[String]) -> Result<(), PveError>;

    async fn migrate_instance(&self, rf: &PveRef, target: PveMigrationTarget) -> Result<(), PveError>;

    async fn attach_volume(&self, rf: &PveRef, slot: &str, spec: &str) -> Result<String, PveError>;
    async fn detach_volume(&self, rf: &PveRef, slot: &str, delete_volume: bool) -> Result<(), PveError>;

    async fn list_snapshots(&self, rf: &PveRef) -> Result<Vec<String>, PveError>;
    async fn create_snapshot(&self, rf: &PveRef, snapshot: &str, description: Option<&str>) -> Result<(), PveError>;
    async fn delete_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError>;
    async fn restore_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError>;

    async fn exec(
        &self,
        rf: &PveRef,
        command: &[String],
        env: Option<&HashMap<String, String>>,
        timeout_sec: u64,
    ) -> Result<ExecResult, PveError>;
    async fn set_user_password(&self, rf: &PveRef, username: &str, password: &str) -> Result<(), PveError>;
    async fn push_file(&self, rf: &PveRef, path: &str, content: &[u8]) -> Result<(), PveError>;

    async fn create_vnc_ticket(&self, rf: &PveRef) -> Result<PveVncTicket, PveError>;
    async fn open_console(
        &self,
        rf: &PveRef,
        kind: &str,
        cols: u16,
        rows: u16,
        ticket: Option<PveVncTicket>,
    ) -> Result<TerminalHandle, PveError>;
    async fn open_terminal(&self, rf: &PveRef, cols: u16, rows: u16) -> Result<TerminalHandle, PveError>;
}

// ───────── Pure PVE helpers ─────────

pub fn parse_pve_metadata(description: Option<&str>) -> (Option<i32>, Option<String>) {
    let text = description.unwrap_or("");
    let re_id = Regex::new(r"(?i)(?:^|\r?\n)\s*paledove-id:\s*(\d+)\s*(?:\r?\n|$)").unwrap();
    let re_name = Regex::new(r"(?i)(?:^|\r?\n)\s*paledove-name:\s*([A-Za-z0-9][A-Za-z0-9._-]{0,62})\s*(?:\r?\n|$)").unwrap();
    let panel_id = re_id
        .captures(text)
        .and_then(|c| c.get(1)?.as_str().parse::<i32>().ok())
        .filter(|&id| id > 0);
    let panel_name = re_name
        .captures(text)
        .and_then(|c| c.get(1).map(|m| m.as_str().to_string()));
    (panel_id, panel_name)
}

pub fn build_pve_description(id: i32, name: &str, hostname: &str) -> String {
    format!("paledove-id: {id}\npaledove-name: {name}\nhostname: {hostname}")
}

pub fn build_endpoint(address: &str, port: u16) -> String {
    let a = address.trim();
    if a.starts_with("mock://") {
        return a.to_string();
    }
    let clean = a.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/');
    let host_only = clean.trim_start_matches('[').trim_end_matches(']');
    if let Ok(IpAddr::V6(_)) = host_only.parse::<IpAddr>() {
        format!("https://[{host_only}]:{port}")
    } else {
        format!("https://{host_only}:{port}")
    }
}

pub fn endpoint_address(endpoint: &str) -> String {
    if endpoint.starts_with("mock://") {
        return endpoint.to_string();
    }
    url::Url::parse(endpoint)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string()))
        .unwrap_or_else(|| endpoint.to_string())
}

pub fn normalize_fingerprint(fp: Option<&str>) -> Option<String> {
    let clean: String = fp?
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect::<String>()
        .to_ascii_lowercase();
    if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(clean)
    } else {
        None
    }
}

pub fn format_colon_fingerprint(fp: &str) -> String {
    let norm = normalize_fingerprint(Some(fp)).unwrap_or_else(|| fp.to_string());
    norm.as_bytes()
        .chunks(2)
        .map(|c| std::str::from_utf8(c).unwrap_or("").to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

pub fn pve_status_label(status: Option<&str>) -> String {
    match status.unwrap_or("").to_ascii_lowercase().as_str() {
        "running" => "Running".to_string(),
        "stopped" => "Stopped".to_string(),
        "paused" => "Paused".to_string(),
        _ => "Unknown".to_string(),
    }
}

pub fn detect_qemu_root_key(cfg: &PveConfig) -> String {
    for k in ["scsi0", "virtio0", "sata0", "ide0"] {
        if let Some(v) = cfg.get(k) {
            let s = value_to_string(v);
            if !s.contains("media=cdrom") && !s.contains(":cloudinit") {
                return k.to_string();
            }
        }
    }
    "scsi0".to_string()
}

pub fn parse_pve_disk_size_bytes(spec: &str) -> i64 {
    let re = Regex::new(r"(?i)size=(\d+(?:\.\d+)?)([KMGTP])?").unwrap();
    let Some(caps) = re.captures(spec) else { return 0 };
    let val: f64 = caps.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0.0);
    let unit = caps.get(2).map(|m| m.as_str().to_ascii_uppercase()).unwrap_or_default();
    let mult: f64 = match unit.as_str() {
        "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        "T" => 1024.0_f64.powi(4),
        "P" => 1024.0_f64.powi(5),
        _ => 1.0,
    };
    (val * mult).round() as i64
}

pub fn append_disk_io(base: &str, limits: Option<&PveDiskIoLimits>) -> String {
    let Some(l) = limits else { return base.to_string() };
    let mut parts = vec![base.to_string()];
    if let Some(v) = l.mbps_rd.filter(|&x| x > 0) { parts.push(format!("mbps_rd={v}")); }
    if let Some(v) = l.mbps_wr.filter(|&x| x > 0) { parts.push(format!("mbps_wr={v}")); }
    if let Some(v) = l.iops_rd.filter(|&x| x > 0) { parts.push(format!("iops_rd={v}")); }
    if let Some(v) = l.iops_wr.filter(|&x| x > 0) { parts.push(format!("iops_wr={v}")); }
    parts.join(",")
}

pub fn replace_disk_io(existing: &str, limits: Option<&PveDiskIoLimits>) -> String {
    let cleaned: Vec<&str> = existing
        .split(',')
        .filter(|part| {
            let k = part.split('=').next().unwrap_or("").trim();
            !matches!(k, "mbps_rd" | "mbps_wr" | "iops_rd" | "iops_wr" | "mbps_rd_max" | "mbps_wr_max")
        })
        .collect();
    append_disk_io(&cleaned.join(","), limits)
}

pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "1".to_string() } else { "0".to_string() },
        Value::Null => String::new(),
        other => other.to_string(),
    }
}
