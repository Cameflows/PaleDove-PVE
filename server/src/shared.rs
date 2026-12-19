use chrono::{DateTime, Utc};
use regex::Regex;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::OnceLock;

use crate::i18n::t;
use crate::settings::{MaintenanceSettings, SiteSettings};

pub const BILLING_CYCLES: &[&str] = &["MONTHLY", "QUARTERLY", "SEMIANNUAL", "ANNUAL"];
pub const DELETE_REFUND_MODES: &[&str] = &["NONE", "REMAINING", "FULL"];
pub const INSTANCE_TYPES: &[&str] = &["LXC_NAT", "KVM_NAT", "KVM_IPV4"];
pub const TRAFFIC_MODES: &[&str] = &["OUT", "IN", "BOTH", "MAX"];
pub const OVER_LIMIT_ACTIONS: &[&str] = &["STOP", "THROTTLE"];
pub const NETWORK_MODES: &[&str] = &["NAT", "NAT_IPV6", "IPV6_ONLY", "IPV4", "IPV4_IPV6"];
pub const STORAGE_DRIVERS: &[&str] = &["zfspool", "lvmthin", "lvm", "btrfs", "dir"];
pub const IMAGE_PROTOCOLS: &[&str] = &["pve-auto", "pve-template", "pve-url"];
pub const IMAGE_ARCHES: &[&str] = &["x86_64", "aarch64"];
pub const THEME_PREFERENCES: &[&str] = &["light", "dark", "system"];
pub const LOCALES: &[&str] = &["zh-CN", "zh-TW", "en"];
pub const TICKET_CATEGORIES: &[&str] = &["container", "disk", "network", "domain", "billing", "account", "other"];
pub const TICKET_PRIORITIES: &[&str] = &["LOW", "NORMAL", "HIGH", "URGENT"];
pub const TICKET_STATUSES: &[&str] = &["OPEN", "REPLIED", "CLOSED"];
pub const TICKET_MAX_FILES: usize = 5;
pub const TICKET_MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
pub const PLAN_STOCK_MAX: i32 = 2_147_483_647;
pub const TRAFFIC_MULTIPLIER_MIN: f64 = 0.1;
pub const TRAFFIC_MULTIPLIER_MAX: f64 = 100.0;
pub const IPV6_COUNT_MAX: i32 = 16;
pub const CPU_PRIORITY_MAX: i32 = 10;
pub const PROCESS_LIMIT_MIN: i32 = 64;
pub const HOST_AGENT_VERSION: i32 = 3;
pub const HOST_AGENT_RELEASE: &str = "0.0.1";

pub const AVATAR_STYLES: &[&str] = &[
    "adventurer",
    "avataaars",
    "bigEars",
    "bigSmile",
    "bottts",
    "croodles",
    "croodlesNeutral",
    "dylan",
    "icons",
    "identicon",
    "lorelei",
    "loreleiNeutral",
    "micah",
    "miniavs",
    "notionists",
    "notionistsNeutral",
    "openPeeps",
    "personas",
    "pixelArt",
    "rings",
    "thumbs",
];
pub const DEFAULT_AVATAR_STYLE: &str = "bigSmile";
pub const AVATAR_VARIANTS: i32 = 1000;

pub fn is_avatar_style(v: &str) -> bool {
    AVATAR_STYLES.contains(&v)
}

pub fn ticket_number(id: i32) -> i32 {
    id + 10000
}

pub fn ticket_file_mime(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        ".png" => Some("image/png"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        ".txt" | ".log" | ".out" | ".toml" | ".ini" | ".conf" | ".cfg" | ".env" | ".properties" | ".sh" => Some("text/plain"),
        ".json" => Some("application/json"),
        ".yaml" | ".yml" => Some("text/yaml"),
        ".xml" => Some("application/xml"),
        ".md" => Some("text/markdown"),
        ".csv" => Some("text/csv"),
        ".pdf" => Some("application/pdf"),
        ".ofd" => Some("application/ofd"),
        _ => None,
    }
}

pub fn is_nat_type(ty: &str) -> bool {
    matches!(ty, "LXC_NAT" | "KVM_NAT")
}

pub fn is_vm_type(ty: &str) -> bool {
    matches!(ty, "KVM_NAT" | "KVM_IPV4")
}

pub fn has_ipv6_mode(mode: &str) -> bool {
    matches!(mode, "NAT_IPV6" | "IPV6_ONLY" | "IPV4_IPV6")
}

pub fn is_public_ipv4_mode(mode: &str) -> bool {
    matches!(mode, "IPV4" | "IPV4_IPV6")
}

pub fn cycle_months(cycle: &str) -> i32 {
    match cycle {
        "QUARTERLY" => 3,
        "SEMIANNUAL" => 6,
        "ANNUAL" => 12,
        _ => 1,
    }
}

pub fn port_quota_cost(protocol: &str) -> i32 {
    if protocol == "TCP_UDP" { 2 } else { 1 }
}

pub fn money_str(d: Decimal) -> String {
    format!("{:.2}", d.round_dp(2))
}

pub fn opt_money_str(d: Option<Decimal>) -> String {
    money_str(d.unwrap_or(Decimal::ZERO))
}

pub fn decimal_from_f64(v: f64) -> Decimal {
    Decimal::from_f64_retain(v)
        .unwrap_or(Decimal::ZERO)
        .round_dp(2)
}

pub fn decimal_round2(d: Decimal) -> Decimal {
    d.round_dp(2)
}

pub fn iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn opt_iso(dt: Option<DateTime<Utc>>) -> Option<String> {
    dt.map(iso)
}

// ───────── Access / Landing / Email Domain ─────────

const LEGACY_CONSOLE_PATHS: &[&str] = &[
    "/dashboard",
    "/instances",
    "/vpc",
    "/billing",
    "/invoices",
    "/invite",
    "/account",
    "/terminal",
    "/docs/api",
    "/transfer",
    "/activity",
    "/notifications",
    "/tickets",
];

pub fn console_redirect(pathname: &str) -> Option<String> {
    if LEGACY_CONSOLE_PATHS
        .iter()
        .any(|p| pathname == *p || pathname.starts_with(&format!("{p}/")))
    {
        Some(format!("/console{pathname}"))
    } else {
        None
    }
}

pub fn login_landing(role: &str, next: Option<&str>) -> String {
    let fallback = if role == "ADMIN" { "/admin" } else { "/console/dashboard" };
    let Some(next) = next else {
        return fallback.to_string();
    };
    if !next.starts_with('/')
        || next.starts_with("//")
        || next.chars().any(|c| c == '\\' || (c as u32) <= 0x20)
    {
        return fallback.to_string();
    }
    let Ok(url) = url::Url::parse(&format!("https://paledove.local{next}")) else {
        return fallback.to_string();
    };
    let decoded_path = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
    let admin_path = decoded_path == "/admin" || decoded_path.starts_with("/admin/");
    if admin_path != (role == "ADMIN") || decoded_path == "/login" || decoded_path == "/verify-email" {
        return fallback.to_string();
    }
    let base = console_redirect(url.path()).unwrap_or_else(|| url.path().to_string());
    let mut out = base;
    if let Some(q) = url.query() {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = url.fragment() {
        out.push('#');
        out.push_str(f);
    }
    out
}

pub fn normalize_email_domain(v: &str) -> String {
    v.trim()
        .to_ascii_lowercase()
        .trim_start_matches(|c| matches!(c, '@' | '*' | '.'))
        .trim_end_matches('.')
        .to_string()
}

pub fn email_domain_of(email: &str) -> String {
    let tail = email.trim().rsplit('@').next().unwrap_or("");
    normalize_email_domain(tail)
}

fn domain_matches(domain: &str, suffix: &str) -> bool {
    domain == suffix || domain.ends_with(&format!(".{suffix}"))
}

pub fn matched_email_domain<'a>(email: &str, domains: &'a [String]) -> Option<&'a str> {
    let domain = email_domain_of(email);
    if domain.is_empty() {
        return None;
    }
    domains
        .iter()
        .find(|d| domain_matches(&domain, d))
        .map(String::as_str)
}

pub fn email_domain_allowed(email: &str, mode: &str, domains: &[String]) -> bool {
    if mode == "OFF" || domains.is_empty() {
        return true;
    }
    let hit = matched_email_domain(email, domains).is_some();
    if mode == "ALLOW" { hit } else { !hit }
}

pub fn email_domain_error(s: &SiteSettings) -> String {
    if s.email_domain_mode == "DENY" {
        return t("auth.emailDomainBlocked");
    }
    let shown = s
        .email_domains
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join("、");
    let domains = if s.email_domains.len() > 10 {
        format!("{shown} …")
    } else {
        shown
    };
    crate::i18n::t_vars("auth.emailDomainNotAllowed", &[("domains", &domains)])
}

// ───────── Maintenance ─────────

pub fn maintenance_state(m: &MaintenanceSettings, now_ms: i64) -> &'static str {
    if m.enabled {
        return "active";
    }
    if !m.auto_schedule {
        return "off";
    }
    let Some(start_str) = m.start_at.as_deref() else {
        return "off";
    };
    let Ok(start) = DateTime::parse_from_rfc3339(start_str) else {
        return "off";
    };
    let start_ms = start.timestamp_millis();
    let end_ms = m
        .end_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
        .unwrap_or(i64::MAX);
    if now_ms >= start_ms && now_ms < end_ms {
        return "active";
    }
    if now_ms < start_ms && m.preview_hours > 0.0 && (start_ms - now_ms) as f64 <= m.preview_hours * 3_600_000.0 {
        return "upcoming";
    }
    "off"
}

pub fn maintenance_started_at(m: &MaintenanceSettings) -> Option<String> {
    if m.enabled {
        m.started_at.clone()
    } else if m.auto_schedule {
        m.start_at.clone()
    } else {
        None
    }
}

pub fn is_maintenance_exempt(m: &MaintenanceSettings, email: Option<&str>) -> bool {
    match email {
        Some(e) if !e.is_empty() => {
            let lower = e.to_ascii_lowercase();
            m.allow_emails.iter().any(|x| x.to_ascii_lowercase() == lower)
        }
        _ => false,
    }
}

// ───────── Product / Image / Boot helpers ─────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductNodeOption {
    pub storage_pool: Option<String>,
    pub traffic_multiplier: f64,
}

impl Default for ProductNodeOption {
    fn default() -> Self {
        Self {
            storage_pool: None,
            traffic_multiplier: 1.0,
        }
    }
}

pub fn product_node_option(options: Option<&Value>, node_id: i32) -> ProductNodeOption {
    let Some(raw) = options
        .and_then(|v| v.as_object())
        .and_then(|m| m.get(&node_id.to_string()))
        .and_then(|v| v.as_object())
    else {
        return ProductNodeOption::default();
    };
    let storage_pool = raw
        .get("storagePool")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let m = raw
        .get("trafficMultiplier")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);
    let traffic_multiplier = if m.is_finite() && (TRAFFIC_MULTIPLIER_MIN..=TRAFFIC_MULTIPLIER_MAX).contains(&m) {
        m
    } else {
        1.0
    };
    ProductNodeOption {
        storage_pool,
        traffic_multiplier,
    }
}

pub fn scale_traffic(traffic: i32, multiplier: f64) -> i32 {
    if traffic > 0 {
        ((traffic as f64) * multiplier).round().max(1.0) as i32
    } else {
        0
    }
}

pub fn parse_ipv6_list(v: Option<&str>) -> Vec<String> {
    v.unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn node_image_ids(v: Option<&Value>) -> Option<Vec<i32>> {
    let arr = v?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|x| x.as_i64())
            .filter(|&x| x > 0 && x <= i32::MAX as i64)
            .map(|x| x as i32)
            .collect(),
    )
}

pub fn normalize_arch(v: Option<&str>) -> Option<String> {
    let arch = v?.trim();
    if arch.is_empty() {
        return None;
    }
    match arch.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Some("x86_64".to_string()),
        "aarch64" | "arm64" => Some("aarch64".to_string()),
        _ => Some(arch.to_string()),
    }
}

pub fn node_allows_image(node_image_ids_val: Option<&Value>, node_arch: Option<&str>, image_id: i32, image_arch: &str) -> bool {
    let ids = node_image_ids(node_image_ids_val);
    let id_ok = match ids {
        None => true,
        Some(ref list) => list.contains(&image_id),
    };
    let arch_ok = match node_arch {
        None | Some("") => true,
        Some(a) => a == image_arch,
    };
    id_ok && arch_ok
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootOptions {
    pub autostart: String,
    pub delay: Option<i32>,
    pub priority: Option<i32>,
    pub stop_priority: Option<i32>,
    pub shutdown_timeout: Option<i32>,
}

impl Default for BootOptions {
    fn default() -> Self {
        Self {
            autostart: "ALWAYS".to_string(),
            delay: None,
            priority: None,
            stop_priority: None,
            shutdown_timeout: None,
        }
    }
}

pub fn boot_options(raw: Option<&Value>) -> BootOptions {
    let Some(obj) = raw.and_then(|v| v.as_object()) else {
        return BootOptions::default();
    };
    let autostart = obj
        .get("autostart")
        .and_then(|v| v.as_str())
        .filter(|s| matches!(*s, "ALWAYS" | "LAST_STATE" | "NEVER"))
        .unwrap_or("ALWAYS")
        .to_string();
    let get_int = |k: &str, max: i32| -> Option<i32> {
        let v = obj.get(k)?.as_i64()?;
        if v >= 0 && v <= max as i64 {
            Some(v as i32)
        } else {
            None
        }
    };
    BootOptions {
        autostart,
        delay: get_int("delay", 3600),
        priority: get_int("priority", 100),
        stop_priority: get_int("stopPriority", 100),
        shutdown_timeout: get_int("shutdownTimeout", 3600),
    }
}

#[derive(Debug, Clone)]
pub struct ImagePreset {
    pub name: &'static str,
    pub family: &'static str,
    pub alias: &'static str,
    pub vm_source: Option<&'static str>,
    pub vm_source_arm64: Option<&'static str>,
    pub for_vm: bool,
    pub arm64: Option<&'static str>, // None = supported, Some("ct") = ct only, Some("none") = unsupported
}

pub const IMAGE_PRESETS: &[ImagePreset] = &[
    ImagePreset {
        name: "Alpine 3.21",
        family: "alpine",
        alias: "alpine-3.21-default",
        vm_source: Some("https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/cloud/nocloud_alpine-3.21.3-x86_64-bios-cloudinit-r0.qcow2"),
        vm_source_arm64: Some("https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/cloud/nocloud_alpine-3.21.3-aarch64-uefi-cloudinit-r0.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Alpine 3.22",
        family: "alpine",
        alias: "alpine-3.22-default",
        vm_source: Some("https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/cloud/nocloud_alpine-3.22.0-x86_64-bios-cloudinit-r0.qcow2"),
        vm_source_arm64: Some("https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/cloud/nocloud_alpine-3.22.0-aarch64-uefi-cloudinit-r0.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Debian 12",
        family: "debian",
        alias: "debian-12-standard",
        vm_source: Some("https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-genericcloud-amd64.qcow2"),
        vm_source_arm64: Some("https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-genericcloud-arm64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Debian 13",
        family: "debian",
        alias: "debian-13-standard",
        vm_source: Some("https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2"),
        vm_source_arm64: Some("https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Devuan 5",
        family: "devuan",
        alias: "devuan-5.0-standard",
        vm_source: None,
        vm_source_arm64: None,
        for_vm: false,
        arm64: None,
    },
    ImagePreset {
        name: "Arch Linux",
        family: "archlinux",
        alias: "archlinux-base",
        vm_source: Some("https://geo.mirror.pkgbuild.com/images/latest/Arch-Linux-x86_64-cloudimg.qcow2"),
        vm_source_arm64: None,
        for_vm: true,
        arm64: Some("none"),
    },
    ImagePreset {
        name: "Ubuntu 22.04 LTS",
        family: "ubuntu",
        alias: "ubuntu-22.04-standard",
        vm_source: Some("https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-amd64.img"),
        vm_source_arm64: Some("https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-arm64.img"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Ubuntu 24.04 LTS",
        family: "ubuntu",
        alias: "ubuntu-24.04-standard",
        vm_source: Some("https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img"),
        vm_source_arm64: Some("https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-arm64.img"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Rocky Linux 8",
        family: "rocky",
        alias: "rockylinux-8-default",
        vm_source: Some("https://dl.rockylinux.org/pub/rocky/8/images/x86_64/Rocky-8-GenericCloud-Base.latest.x86_64.qcow2"),
        vm_source_arm64: Some("https://dl.rockylinux.org/pub/rocky/8/images/aarch64/Rocky-8-GenericCloud-Base.latest.aarch64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Rocky Linux 9",
        family: "rocky",
        alias: "rockylinux-9-default",
        vm_source: Some("https://dl.rockylinux.org/pub/rocky/9/images/x86_64/Rocky-9-GenericCloud-Base.latest.x86_64.qcow2"),
        vm_source_arm64: Some("https://dl.rockylinux.org/pub/rocky/9/images/aarch64/Rocky-9-GenericCloud-Base.latest.aarch64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "AlmaLinux 8",
        family: "almalinux",
        alias: "almalinux-8-default",
        vm_source: Some("https://repo.almalinux.org/almalinux/8/cloud/x86_64/images/AlmaLinux-8-GenericCloud-latest.x86_64.qcow2"),
        vm_source_arm64: Some("https://repo.almalinux.org/almalinux/8/cloud/aarch64/images/AlmaLinux-8-GenericCloud-latest.aarch64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "AlmaLinux 9",
        family: "almalinux",
        alias: "almalinux-9-default",
        vm_source: Some("https://repo.almalinux.org/almalinux/9/cloud/x86_64/images/AlmaLinux-9-GenericCloud-latest.x86_64.qcow2"),
        vm_source_arm64: Some("https://repo.almalinux.org/almalinux/9/cloud/aarch64/images/AlmaLinux-9-GenericCloud-latest.aarch64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "CentOS Stream 9",
        family: "centos",
        alias: "centos-9-stream-default",
        vm_source: Some("https://cloud.centos.org/centos/9-stream/x86_64/images/CentOS-Stream-GenericCloud-9-latest.x86_64.qcow2"),
        vm_source_arm64: Some("https://cloud.centos.org/centos/9-stream/aarch64/images/CentOS-Stream-GenericCloud-9-latest.aarch64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "Fedora 41",
        family: "fedora",
        alias: "fedora-41-default",
        vm_source: Some("https://download.fedoraproject.org/pub/fedora/linux/releases/41/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-41-1.4.x86_64.qcow2"),
        vm_source_arm64: Some("https://download.fedoraproject.org/pub/fedora/linux/releases/41/Cloud/aarch64/images/Fedora-Cloud-Base-Generic-41-1.4.aarch64.qcow2"),
        for_vm: true,
        arm64: None,
    },
    ImagePreset {
        name: "openSUSE 15.6",
        family: "opensuse",
        alias: "opensuse-15.6-default",
        vm_source: Some("https://download.opensuse.org/distribution/leap/15.6/appliances/openSUSE-Leap-15.6-Minimal-VM.x86_64-Cloud.qcow2"),
        vm_source_arm64: Some("https://download.opensuse.org/distribution/leap/15.6/appliances/openSUSE-Leap-15.6-Minimal-VM.aarch64-Cloud.qcow2"),
        for_vm: true,
        arm64: None,
    },
];

pub fn presets_for(arch: &str) -> Vec<ImagePreset> {
    if arch != "aarch64" {
        return IMAGE_PRESETS.to_vec();
    }
    IMAGE_PRESETS
        .iter()
        .filter(|p| p.arm64 != Some("none"))
        .map(|p| {
            let mut copy = p.clone();
            if p.arm64 == Some("ct") {
                copy.vm_source = None;
                copy.for_vm = false;
            } else {
                copy.vm_source = p.vm_source_arm64.or(p.vm_source);
            }
            copy
        })
        .collect()
}

pub fn preset_sort_order(alias: &str) -> Option<i32> {
    IMAGE_PRESETS
        .iter()
        .position(|p| p.alias == alias)
        .map(|i| ((i + 1) * 10) as i32)
}

pub fn compare_host_agent_releases(a: &str, b: &str) -> Option<i32> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?$").unwrap()
    });
    let left = re.captures(a)?;
    let right = re.captures(b)?;
    for i in 1..=3 {
        let l: i64 = left[i].parse().ok()?;
        let r: i64 = right[i].parse().ok()?;
        if l != r {
            return Some(if l > r { 1 } else { -1 });
        }
    }
    let lpre = left.get(4).map(|m| m.as_str());
    let rpre = right.get(4).map(|m| m.as_str());
    if lpre == rpre {
        return Some(0);
    }
    if lpre.is_none() {
        return Some(1);
    }
    if rpre.is_none() {
        return Some(-1);
    }
    let lp: Vec<&str> = lpre.unwrap().split('.').collect();
    let rp: Vec<&str> = rpre.unwrap().split('.').collect();
    for i in 0..lp.len().max(rp.len()) {
        match (lp.get(i), rp.get(i)) {
            (Some(l), Some(r)) if l == r => continue,
            (None, Some(_)) => return Some(-1),
            (Some(_), None) => return Some(1),
            (Some(l), Some(r)) => {
                let ln = l.chars().all(|c| c.is_ascii_digit());
                let rn = r.chars().all(|c| c.is_ascii_digit());
                if ln && rn {
                    let lv: i64 = l.parse().unwrap_or(0);
                    let rv: i64 = r.parse().unwrap_or(0);
                    return Some(lv.cmp(&rv) as i32);
                }
                if ln != rn {
                    return Some(if ln { -1 } else { 1 });
                }
                return Some(l.cmp(r) as i32);
            }
            (None, None) => break,
        }
    }
    Some(0)
}

// ───────── User-Agent Parsing ─────────

#[derive(Debug, Clone, Serialize)]
pub struct ParsedUserAgent {
    pub os: String,
    pub browser: String,
    pub device: &'static str,
}

pub fn parse_user_agent(ua: Option<&str>) -> ParsedUserAgent {
    let s = ua.unwrap_or("");
    let os = if s.contains("iPhone") || s.contains("iPad") || s.contains("iPod") {
        "iOS".to_string()
    } else if s.contains("Android") {
        "Android".to_string()
    } else if s.contains("Windows") {
        "Windows".to_string()
    } else if s.contains("Mac OS X") || s.contains("Macintosh") {
        "macOS".to_string()
    } else if s.contains("CrOS") {
        "ChromeOS".to_string()
    } else if s.contains("Linux") || s.contains("X11") {
        "Linux".to_string()
    } else {
        t("ua.unknownOs")
    };

    static EDGE_RE: OnceLock<Regex> = OnceLock::new();
    let edge = EDGE_RE.get_or_init(|| Regex::new(r"Edg(e|A|iOS)?/").unwrap());
    let browser = if edge.is_match(s) {
        "Edge".to_string()
    } else if s.contains("OPR/") || s.contains("Opera/") {
        "Opera".to_string()
    } else if s.contains("MicroMessenger") {
        t("ua.wechat")
    } else if s.contains("FxiOS") || s.contains("Firefox/") {
        "Firefox".to_string()
    } else if s.contains("CriOS") || s.contains("Chrome/") {
        "Chrome".to_string()
    } else if s.contains("Safari/") {
        "Safari".to_string()
    } else if s.to_ascii_lowercase().contains("curl/") {
        "curl".to_string()
    } else if s.to_ascii_lowercase().contains("node") || s.to_ascii_lowercase().contains("undici") {
        t("ua.apiClient")
    } else {
        t("ua.unknownBrowser")
    };

    let device = if s.contains("Mobile") || s.contains("iPhone") || s.contains("iPad") || s.contains("Android") {
        "mobile"
    } else {
        "desktop"
    };

    ParsedUserAgent { os, browser, device }
}

// ───────── Common Input Validators ─────────

pub fn is_valid_email(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[^\s@]+@[^\s@]+\.[^\s@]+$").unwrap());
    s.len() <= 254 && re.is_match(s)
}

pub fn is_valid_username(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9_]{2,31}$").unwrap());
    re.is_match(s)
}

pub fn is_valid_hostname(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").unwrap());
    re.is_match(s)
}

pub fn validate_instance_password(pw: &str) -> Result<(), String> {
    if pw.len() < 8 {
        return Err(t("v.passwordMin"));
    }
    if pw.len() > 64 {
        return Err(t("v.passwordMax"));
    }
    let allowed = |c: char| {
        c.is_ascii_alphanumeric() || "!@#$%^&*()_+-=.,:;?~".contains(c)
    };
    if !pw.chars().all(allowed) {
        return Err(t("v.passwordChars"));
    }
    if !pw.chars().any(|c| c.is_ascii_alphabetic()) {
        return Err(t("v.passwordLetter"));
    }
    if !pw.chars().any(|c| c.is_ascii_digit()) {
        return Err(t("v.passwordDigit"));
    }
    Ok(())
}

pub fn validate_account_password(pw: &str) -> Result<(), String> {
    if pw.len() < 8 {
        return Err(t("v.passwordMin"));
    }
    if pw.len() > 128 {
        return Err(t("v.passwordTooLong"));
    }
    Ok(())
}

pub fn validate_ssh_keys_str(raw: Option<&str>) -> Result<Vec<String>, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(ssh-(rsa|ed25519|dss)|ecdsa-sha2-nistp(256|384|521)|sk-(ssh-ed25519|ecdsa-sha2-nistp256)@openssh\.com) [A-Za-z0-9+/=]+( [^\n]*)?$").unwrap()
    });
    let s = raw.unwrap_or("");
    if s.len() > 16_000 {
        return Err(t("v.tooLong"));
    }
    let keys: Vec<String> = s
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    for k in &keys {
        if !re.is_match(k) {
            return Err(t("v.sshKey"));
        }
    }
    Ok(keys)
}

pub fn is_valid_country(s: &str) -> bool {
    s.len() == 2 && s.chars().all(|c| c.is_ascii_uppercase())
}

pub fn validate_hostname(s: &str) -> Result<(), crate::error::AppError> {
    if !is_valid_hostname(s) {
        return Err(crate::error::AppError::bad_request(t("v.hostname")));
    }
    Ok(())
}

pub fn validate_ssh_keys(keys: &[String]) -> Result<(), crate::error::AppError> {
    if keys.is_empty() {
        return Ok(());
    }
    let joined = keys.join("\n");
    validate_ssh_keys_str(Some(&joined)).map_err(crate::error::AppError::bad_request)?;
    Ok(())
}

pub fn parse_ssh_keys_value(v: &serde_json::Value) -> Vec<String> {
    match v {
        serde_json::Value::String(s) => s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect(),
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .flat_map(|s| s.lines())
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn deserialize_ssh_keys<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = serde::Deserialize::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(v @ serde_json::Value::String(_)) | Some(v @ serde_json::Value::Array(_)) => {
            Ok(parse_ssh_keys_value(&v))
        }
        Some(_) => Err(serde::de::Error::custom("sshKeys must be a string or array of strings")),
    }
}
