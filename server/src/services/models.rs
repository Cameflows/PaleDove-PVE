use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::db::{Db, DbRow, DbTx};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::settings::SiteSettings;
use crate::shared::decimal_round2;

#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: i32,
    pub email: String,
    pub username: String,
    pub password_hash: String,
    pub email_verified_at: Option<DateTime<Utc>>,
    pub announce_email: bool,
    pub balance_alert: bool,
    pub alert_email: bool,
    pub name: Option<String>,
    pub avatar_style: String,
    pub avatar_variant: i32,
    pub role: String,
    pub status: String,
    pub balance: Decimal,
    pub remark: Option<String>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub last_login_ip: Option<String>,
    pub locale: Option<String>,
    pub country: Option<String>,
    pub theme: Option<String>,
    pub totp_secret_enc: Option<String>,
    pub totp_enabled_at: Option<DateTime<Utc>>,
    pub totp_last_step: Option<i32>,
    pub recovery_codes: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub aff_code: Option<String>,
    pub referrer_id: Option<i32>,
    pub aff_balance: Decimal,
    pub aff_credit: Decimal,
}

impl UserRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            email: r.str("email"),
            username: r.str("username"),
            password_hash: r.str("passwordHash"),
            email_verified_at: r.opt_datetime("emailVerifiedAt"),
            announce_email: r.bool("announceEmail"),
            balance_alert: r.bool("balanceAlert"),
            alert_email: r.bool("alertEmail"),
            name: r.opt_str("name"),
            avatar_style: r.str("avatarStyle"),
            avatar_variant: r.i32("avatarVariant"),
            role: r.str("role"),
            status: r.str("status"),
            balance: r.decimal("balance"),
            remark: r.opt_str("remark"),
            last_login_at: r.opt_datetime("lastLoginAt"),
            last_login_ip: r.opt_str("lastLoginIp"),
            locale: r.opt_str("locale"),
            country: r.opt_str("country"),
            theme: r.opt_str("theme"),
            totp_secret_enc: r.opt_str("totpSecretEnc"),
            totp_enabled_at: r.opt_datetime("totpEnabledAt"),
            totp_last_step: r.opt_i32("totpLastStep"),
            recovery_codes: r.opt_str("recoveryCodes").unwrap_or_else(|| "[]".to_string()),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
            aff_code: r.opt_str("affCode"),
            referrer_id: r.opt_i32("referrerId"),
            aff_balance: r.decimal("affBalance"),
            aff_credit: r.decimal("affCredit"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NodeRow {
    pub ksm_mode: String,
    pub traffic_source: String,
    pub id: i32,
    pub name: String,
    pub region: String,
    pub country: String,
    pub description: String,
    pub announcement: String,
    pub egress_enabled: bool,
    pub network_mode: String,
    pub endpoint: String,
    pub server_fingerprint: Option<String>,
    pub pve_node: String,
    pub pve_token_id: String,
    pub pve_token_secret_enc: Option<String>,
    pub storage_pool: String,
    pub template_storage: String,
    pub storage_meta: Option<Value>,
    pub public_ip: String,
    pub public_ipv6: String,
    pub nat_network: String,
    pub nat_cidr: Option<String>,
    pub nat_listen_address: String,
    pub nat_listen_address_v6: String,
    pub ipv6_subnet: String,
    pub ipv6_parent: String,
    pub ipv6_prefix_length: i32,
    pub port_range_start: i32,
    pub port_range_end: i32,
    pub public_nic_mode: String,
    pub public_nic_parent: Option<String>,
    pub dns_servers: String,
    pub api_port: i32,
    pub storage_driver: String,
    pub storage_source: Option<String>,
    pub storage_size: String,
    pub nat_cidr_install: String,
    pub install_token_hash: Option<String>,
    pub install_token_expires: Option<DateTime<Utc>>,
    pub install_token_enc: Option<String>,
    pub installed_at: Option<DateTime<Utc>>,
    pub pve_version: Option<String>,
    pub arch: Option<String>,
    pub agent_token_hash: Option<String>,
    pub agent_token_enc: Option<String>,
    pub ping_enabled: bool,
    pub install_agent: bool,
    pub install_firewall: bool,
    pub enable_firewall_rules: bool,
    pub caddy_status: String,
    pub caddy_admin_port: i32,
    pub caddy_ca_cert: Option<String>,
    pub caddy_error: Option<String>,
    pub caddy_token_hash: Option<String>,
    pub caddy_token_expires: Option<DateTime<Utc>>,
    pub caddy_token_enc: Option<String>,
    pub caddy_version: Option<String>,
    pub traffic_limit: i32,
    pub traffic_reset_day: i32,
    pub traffic_mode: String,
    pub max_instances: i32,
    pub require_real_name: bool,
    pub image_ids: Option<Value>,
    pub enabled: bool,
    pub status: String,
    pub protection_mode: String,
    pub protection_disk_agent: bool,
    pub protection_handover: String,
    pub protection_generation: i64,
    pub protection_rule_version: i64,
    pub protection_synced_version: Option<i64>,
    pub protection_synced_at: Option<DateTime<Utc>>,
    pub protection_reported_at: Option<DateTime<Utc>>,
    pub protection_error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl NodeRow {
    pub fn agent_manages_protection(&self) -> bool {
        self.protection_mode == "agent" || self.protection_handover != "NONE"
    }

    pub fn panel_manages_cpu_net_protection(&self) -> bool {
        self.protection_mode == "panel" && self.protection_handover == "NONE"
    }

    pub fn agent_manages_disk(&self) -> bool {
        self.agent_manages_protection() && self.protection_disk_agent
    }

    pub fn to_conn(&self) -> crate::pve::NodeConn {
        crate::pve::NodeConn {
            id: self.id,
            endpoint: self.endpoint.clone(),
            pve_node: self.pve_node.clone(),
            pve_token_id: self.pve_token_id.clone(),
            pve_token_secret_enc: self.pve_token_secret_enc.clone(),
            server_fingerprint: self.server_fingerprint.clone(),
        }
    }

    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            name: r.str("name"),
            region: r.str("region"),
            country: r.str("country"),
            description: r.str("description"),
            announcement: r.str("announcement"),
            egress_enabled: r.bool("egressEnabled"),
            network_mode: r.str("networkMode"),
            endpoint: r.str("endpoint"),
            server_fingerprint: r.opt_str("serverFingerprint"),
            pve_node: r.str("pveNode"),
            ksm_mode: r.str("ksmMode"),
            traffic_source: r.str("trafficSource"),
            pve_token_id: r.str("pveTokenId"),
            pve_token_secret_enc: r.opt_str("pveTokenSecretEnc"),
            storage_pool: r.str("storagePool"),
            template_storage: r.str("templateStorage"),
            storage_meta: r.opt_json("storageMeta"),
            public_ip: r.str("publicIp"),
            public_ipv6: r.str("publicIpv6"),
            nat_network: r.str("natNetwork"),
            nat_cidr: r.opt_str("natCidr"),
            nat_listen_address: r.str("natListenAddress"),
            nat_listen_address_v6: r.str("natListenAddressV6"),
            ipv6_subnet: r.str("ipv6Subnet"),
            ipv6_parent: r.str("ipv6Parent"),
            ipv6_prefix_length: r.i32("ipv6PrefixLength"),
            port_range_start: r.i32("portRangeStart"),
            port_range_end: r.i32("portRangeEnd"),
            public_nic_mode: r.str("publicNicMode"),
            public_nic_parent: r.opt_str("publicNicParent"),
            dns_servers: r.str("dnsServers"),
            api_port: r.i32("apiPort"),
            storage_driver: r.str("storageDriver"),
            storage_source: r.opt_str("storageSource"),
            storage_size: r.str("storageSize"),
            nat_cidr_install: r.str("natCidrInstall"),
            install_token_hash: r.opt_str("installTokenHash"),
            install_token_expires: r.opt_datetime("installTokenExpires"),
            install_token_enc: r.opt_str("installTokenEnc"),
            installed_at: r.opt_datetime("installedAt"),
            pve_version: r.opt_str("pveVersion"),
            arch: r.opt_str("arch"),
            agent_token_hash: r.opt_str("agentTokenHash"),
            agent_token_enc: r.opt_str("agentTokenEnc"),
            ping_enabled: r.bool("pingEnabled"),
            install_agent: r.bool("installAgent"),
            install_firewall: r.bool("installFirewall"),
            enable_firewall_rules: r.bool("enableFirewallRules"),
            caddy_status: r.str("caddyStatus"),
            caddy_admin_port: r.i32("caddyAdminPort"),
            caddy_ca_cert: r.opt_str("caddyCaCert"),
            caddy_error: r.opt_str("caddyError"),
            caddy_token_hash: r.opt_str("caddyTokenHash"),
            caddy_token_expires: r.opt_datetime("caddyTokenExpires"),
            caddy_token_enc: r.opt_str("caddyTokenEnc"),
            caddy_version: r.opt_str("caddyVersion"),
            traffic_limit: r.i32("trafficLimit"),
            traffic_reset_day: r.i32("trafficResetDay"),
            traffic_mode: r.str("trafficMode"),
            max_instances: r.i32("maxInstances"),
            require_real_name: r.bool("requireRealName"),
            image_ids: r.opt_json("imageIds"),
            enabled: r.bool("enabled"),
            status: r.str("status"),
            protection_mode: r
                .opt_str("protectionMode")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "panel".to_string()),
            protection_handover: r
                .opt_str("protectionHandover")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "NONE".to_string()),
            protection_generation: r.opt_i64("protectionGeneration").unwrap_or(1).max(1),
            protection_disk_agent: r.bool("protectionDiskAgent"),
            protection_rule_version: r.opt_i64("protectionRuleVersion").unwrap_or(1).max(1),
            protection_synced_version: r.opt_i64("protectionSyncedVersion"),
            protection_synced_at: r.opt_datetime("protectionSyncedAt"),
            protection_reported_at: r.opt_datetime("protectionReportedAt"),
            protection_error: r.opt_str("protectionError"),
            last_checked_at: r.opt_datetime("lastCheckedAt"),
            last_error: r.opt_str("lastError"),
            sort_order: r.i32("sortOrder"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageRow {
    pub id: i32,
    pub name: String,
    pub family: String,
    pub alias: String,
    pub vm_source: Option<String>,
    pub server: String,
    pub protocol: String,
    pub for_container: bool,
    pub for_vm: bool,
    pub arch: String,
    pub cloud_init: Option<String>,
    pub enabled: bool,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ImageRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            name: r.str("name"),
            family: r.str("family"),
            alias: r.str("alias"),
            vm_source: r.opt_str("vmSource"),
            server: r.str("server"),
            protocol: r.str("protocol"),
            for_container: r.bool("forContainer"),
            for_vm: r.bool("forVm"),
            arch: r.str("arch"),
            cloud_init: r.opt_str("cloudInit"),
            enabled: r.bool("enabled"),
            sort_order: r.i32("sortOrder"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProductRow {
    pub id: i32,
    pub name: String,
    pub r#type: String,
    pub description: Option<String>,
    pub tags: Option<Value>,
    pub privileged: bool,
    pub nesting: bool,
    pub boot: Option<Value>,
    pub node_options: Option<Value>,
    pub enabled: bool,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ProductRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            name: r.str("name"),
            r#type: r.str("type"),
            description: r.opt_str("description"),
            tags: r.opt_json("tags"),
            privileged: r.bool("privileged"),
            nesting: r.bool("nesting"),
            boot: r.opt_json("boot"),
            node_options: r.opt_json("nodeOptions"),
            enabled: r.bool("enabled"),
            sort_order: r.i32("sortOrder"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlanRow {
    pub id: i32,
    pub product_id: i32,
    pub name: String,
    pub description: Option<String>,
    pub r#type: String,
    pub cpu: i32,
    pub cpu_allowance: Option<i32>,
    pub cpu_priority: Option<i32>,
    pub process_limit: Option<i32>,
    pub memory: i32,
    pub swap: i32,
    pub disk: i32,
    pub disk_read: i32,
    pub disk_write: i32,
    pub disk_read_iops: i32,
    pub disk_write_iops: i32,
    pub resource_protection: Option<Value>,
    pub bandwidth_in: i32,
    pub bandwidth_out: i32,
    pub traffic: i32,
    pub traffic_mode: String,
    pub over_limit_action: String,
    pub throttle_rate: i32,
    pub traffic_reset_price: Option<Decimal>,
    pub port_limit: i32,
    pub site_limit: i32,
    pub snapshot_limit: i32,
    pub ipv6_count: i32,
    pub storage_pool: Option<String>,
    pub price_monthly: Option<Decimal>,
    pub price_quarterly: Option<Decimal>,
    pub price_semiannual: Option<Decimal>,
    pub price_annual: Option<Decimal>,
    pub stock: Option<i32>,
    pub enabled: bool,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl PlanRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            product_id: r.i32("productId"),
            name: r.str("name"),
            description: r.opt_str("description"),
            r#type: r.str("type"),
            cpu: r.i32("cpu"),
            cpu_allowance: r.opt_i32("cpuAllowance"),
            cpu_priority: r.opt_i32("cpuPriority"),
            process_limit: r.opt_i32("processLimit"),
            memory: r.i32("memory"),
            swap: r.i32("swap"),
            disk: r.i32("disk"),
            disk_read: r.i32("diskRead"),
            disk_write: r.i32("diskWrite"),
            disk_read_iops: r.i32("diskReadIops"),
            disk_write_iops: r.i32("diskWriteIops"),
            resource_protection: r.opt_json("resourceProtection"),
            bandwidth_in: r.i32("bandwidthIn"),
            bandwidth_out: r.i32("bandwidthOut"),
            traffic: r.i32("traffic"),
            traffic_mode: r.str("trafficMode"),
            over_limit_action: r.str("overLimitAction"),
            throttle_rate: r.i32("throttleRate"),
            traffic_reset_price: r.opt_decimal("trafficResetPrice"),
            port_limit: r.i32("portLimit"),
            site_limit: r.i32("siteLimit"),
            snapshot_limit: r.i32("snapshotLimit"),
            ipv6_count: r.i32("ipv6Count"),
            storage_pool: r.opt_str("storagePool"),
            price_monthly: r.opt_decimal("priceMonthly"),
            price_quarterly: r.opt_decimal("priceQuarterly"),
            price_semiannual: r.opt_decimal("priceSemiannual"),
            price_annual: r.opt_decimal("priceAnnual"),
            stock: r.opt_i32("stock"),
            enabled: r.bool("enabled"),
            sort_order: r.i32("sortOrder"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }

    pub fn price_for_cycle(&self, cycle: &str) -> Option<Decimal> {
        match cycle {
            "MONTHLY" => self.price_monthly,
            "QUARTERLY" => self.price_quarterly,
            "SEMIANNUAL" => self.price_semiannual,
            "ANNUAL" => self.price_annual,
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstanceRow {
    pub protection_state: super::protection::ProtectionState,
    pub protection_runtime: Option<Value>,
    pub id: i32,
    pub name: String,
    pub vmid: Option<i32>,
    pub hostname: String,
    pub user_id: i32,
    pub plan_id: Option<i32>,
    pub node_id: i32,
    pub image_id: Option<i32>,
    pub r#type: String,
    pub status: String,
    pub suspend_reason: Option<String>,
    pub suspend_note: Option<String>,
    pub cpu: i32,
    pub cpu_allowance: Option<i32>,
    pub cpu_priority: Option<i32>,
    pub process_limit: Option<i32>,
    pub memory: i32,
    pub swap: i32,
    pub swap_enabled: bool,
    pub egress_id: Option<i32>,
    pub disk: i32,
    pub disk_read: i32,
    pub disk_write: i32,
    pub disk_read_iops: i32,
    pub disk_write_iops: i32,
    pub resource_protection: Option<Value>,
    pub bandwidth_in: i32,
    pub bandwidth_out: i32,
    pub traffic: i32,
    pub traffic_mode: String,
    pub over_limit_action: String,
    pub throttle_rate: i32,
    pub traffic_reset_price: Option<Decimal>,
    pub port_limit: i32,
    pub site_limit: i32,
    pub snapshot_limit: i32,
    pub storage_pool: Option<String>,
    pub privileged: bool,
    pub nesting: bool,
    pub boot: Option<Value>,
    pub private_ip: Option<String>,
    pub ipv6: Option<String>,
    pub public_ipv6: Option<String>,
    pub ipv6_prefixes: Option<String>,
    pub mac_address: Option<String>,
    pub ssh_port: Option<i32>,
    pub root_password: Option<String>,
    pub traffic_in: i64,
    pub traffic_out: i64,
    pub traffic_throttled: bool,
    pub last_rx_counter: i64,
    pub last_tx_counter: i64,
    pub traffic_counters: Option<Value>,
    pub traffic_anchor_day: i32,
    pub traffic_reset_at: DateTime<Utc>,
    pub billing_cycle: String,
    pub price: Decimal,
    pub night_renew_price: Option<Decimal>,
    pub expires_at: DateTime<Utc>,
    pub auto_renew: bool,
    pub vpc_id: Option<i32>,
    pub vpc_ip: Option<String>,
    pub coupon_id: Option<i32>,
    pub remark: Option<String>,
    pub last_error: Option<String>,
    pub provisioned_at: Option<DateTime<Utc>>,
    pub last_reinstall_at: Option<DateTime<Utc>>,
    pub free_switch_at: Option<DateTime<Utc>>,
    pub node_switched_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

impl InstanceRow {
    pub fn pve_ref(&self) -> crate::pve::types::PveRef {
        crate::pve::types::PveRef::from_instance(self.vmid, self.name.clone(), &self.r#type)
    }

    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            name: r.str("name"),
            vmid: r.opt_i32("vmid"),
            protection_state: super::protection::ProtectionState::from_json(r.opt_json("protectionState")),
            protection_runtime: r.opt_json("protectionRuntime"),
            hostname: r.str("hostname"),
            user_id: r.i32("userId"),
            plan_id: r.opt_i32("planId"),
            node_id: r.i32("nodeId"),
            image_id: r.opt_i32("imageId"),
            r#type: r.str("type"),
            status: r.str("status"),
            suspend_reason: r.opt_str("suspendReason"),
            suspend_note: r.opt_str("suspendNote"),
            cpu: r.i32("cpu"),
            cpu_allowance: r.opt_i32("cpuAllowance"),
            cpu_priority: r.opt_i32("cpuPriority"),
            process_limit: r.opt_i32("processLimit"),
            memory: r.i32("memory"),
            swap: r.i32("swap"),
            swap_enabled: r.bool("swapEnabled"),
            egress_id: r.opt_i32("egressId"),
            disk: r.i32("disk"),
            disk_read: r.i32("diskRead"),
            disk_write: r.i32("diskWrite"),
            disk_read_iops: r.i32("diskReadIops"),
            disk_write_iops: r.i32("diskWriteIops"),
            resource_protection: r.opt_json("resourceProtection"),
            bandwidth_in: r.i32("bandwidthIn"),
            bandwidth_out: r.i32("bandwidthOut"),
            traffic: r.i32("traffic"),
            traffic_mode: r.str("trafficMode"),
            over_limit_action: r.str("overLimitAction"),
            throttle_rate: r.i32("throttleRate"),
            traffic_reset_price: r.opt_decimal("trafficResetPrice"),
            port_limit: r.i32("portLimit"),
            site_limit: r.i32("siteLimit"),
            snapshot_limit: r.i32("snapshotLimit"),
            storage_pool: r.opt_str("storagePool"),
            privileged: r.bool("privileged"),
            nesting: r.bool("nesting"),
            boot: r.opt_json("boot"),
            private_ip: r.opt_str("privateIp"),
            ipv6: r.opt_str("ipv6"),
            public_ipv6: r.opt_str("publicIpv6"),
            ipv6_prefixes: r.opt_str("ipv6Prefixes"),
            mac_address: r.opt_str("macAddress"),
            ssh_port: r.opt_i32("sshPort"),
            root_password: r.opt_str("rootPassword"),
            traffic_in: r.i64("trafficIn"),
            traffic_out: r.i64("trafficOut"),
            traffic_throttled: r.bool("trafficThrottled"),
            last_rx_counter: r.i64("lastRxCounter"),
            last_tx_counter: r.i64("lastTxCounter"),
            traffic_counters: r.opt_json("trafficCounters"),
            traffic_anchor_day: r.i32("trafficAnchorDay"),
            traffic_reset_at: r.datetime("trafficResetAt"),
            billing_cycle: r.str("billingCycle"),
            price: r.decimal("price"),
            night_renew_price: r.opt_decimal("nightRenewPrice"),
            expires_at: r.datetime("expiresAt"),
            auto_renew: r.bool("autoRenew"),
            vpc_id: r.opt_i32("vpcId"),
            vpc_ip: r.opt_str("vpcIp"),
            coupon_id: r.opt_i32("couponId"),
            remark: r.opt_str("remark"),
            last_error: r.opt_str("lastError"),
            provisioned_at: r.opt_datetime("provisionedAt"),
            last_reinstall_at: r.opt_datetime("lastReinstallAt"),
            free_switch_at: r.opt_datetime("freeSwitchAt"),
            node_switched_at: r.opt_datetime("nodeSwitchedAt"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
            deleted_at: r.opt_datetime("deletedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: i32,
    pub instance_id: Option<i32>,
    pub user_id: Option<i32>,
    pub r#type: String,
    pub status: String,
    pub payload: Option<Value>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl TaskRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.opt_i32("instanceId"),
            user_id: r.opt_i32("userId"),
            r#type: r.str("type"),
            status: r.str("status"),
            payload: r.opt_json("payload"),
            error: r.opt_str("error"),
            created_at: r.datetime("createdAt"),
            started_at: r.opt_datetime("startedAt"),
            finished_at: r.opt_datetime("finishedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CouponRow {
    pub id: i32,
    pub code: String,
    pub name: Option<String>,
    pub r#type: String,
    pub value: Decimal,
    pub scope: String,
    pub product_ids: Option<Value>,
    pub plan_ids: Option<Value>,
    pub cycles: Option<Value>,
    pub min_amount: Option<Decimal>,
    pub max_discount: Option<Decimal>,
    pub max_uses: Option<i32>,
    pub per_user: Option<i32>,
    pub mode: String,
    pub new_user_only: bool,
    pub used_count: i32,
    pub starts_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub enabled: bool,
    pub remark: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl CouponRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            code: r.str("code"),
            name: r.opt_str("name"),
            r#type: r.str("type"),
            value: r.decimal("value"),
            scope: r.str("scope"),
            product_ids: r.opt_json("productIds"),
            plan_ids: r.opt_json("planIds"),
            cycles: r.opt_json("cycles"),
            min_amount: r.opt_decimal("minAmount"),
            max_discount: r.opt_decimal("maxDiscount"),
            max_uses: r.opt_i32("maxUses"),
            per_user: r.opt_i32("perUser"),
            mode: r.str("mode"),
            new_user_only: r.bool("newUserOnly"),
            used_count: r.i32("usedCount"),
            starts_at: r.opt_datetime("startsAt"),
            expires_at: r.opt_datetime("expiresAt"),
            enabled: r.bool("enabled"),
            remark: r.opt_str("remark"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PortMappingRow {
    pub id: i32,
    pub instance_id: i32,
    pub node_id: i32,
    pub protocol: String,
    pub public_port: i32,
    pub private_port: i32,
    pub description: Option<String>,
    pub system: bool,
    pub created_at: DateTime<Utc>,
}

impl PortMappingRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.i32("instanceId"),
            node_id: r.i32("nodeId"),
            protocol: r.str("protocol"),
            public_port: r.i32("publicPort"),
            private_port: r.i32("privatePort"),
            description: r.opt_str("description"),
            system: r.bool("system"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SiteBindingRow {
    pub id: i32,
    pub instance_id: i32,
    pub domain: String,
    pub target_port: i32,
    pub https: bool,
    pub status: String,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl SiteBindingRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.i32("instanceId"),
            domain: r.str("domain"),
            target_port: r.i32("targetPort"),
            https: r.bool("https"),
            status: r.str("status"),
            last_error: r.opt_str("lastError"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProxySiteRow {
    pub id: i32,
    pub node_id: i32,
    pub domain: String,
    pub upstream: String,
    pub https: bool,
    pub remark: Option<String>,
    pub status: String,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ProxySiteRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            node_id: r.i32("nodeId"),
            domain: r.str("domain"),
            upstream: r.str("upstream"),
            https: r.bool("https"),
            remark: r.opt_str("remark"),
            status: r.str("status"),
            last_error: r.opt_str("lastError"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SnapshotRow {
    pub id: i32,
    pub instance_id: i32,
    pub name: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl SnapshotRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.i32("instanceId"),
            name: r.str("name"),
            description: r.opt_str("description"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VolumeRow {
    pub id: i32,
    pub instance_id: i32,
    pub pool: String,
    pub name: String,
    pub slot: Option<String>,
    pub size: i32,
    pub path: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl VolumeRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.i32("instanceId"),
            pool: r.str("pool"),
            name: r.str("name"),
            slot: r.opt_str("slot"),
            size: r.i32("size"),
            path: r.opt_str("path"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct IpAddressRow {
    pub id: i32,
    pub node_id: i32,
    pub address: String,
    pub prefix: i32,
    pub gateway: Option<String>,
    pub instance_id: Option<i32>,
    pub disabled: bool,
    pub remark: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl IpAddressRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            node_id: r.i32("nodeId"),
            address: r.str("address"),
            prefix: r.i32("prefix"),
            gateway: r.opt_str("gateway"),
            instance_id: r.opt_i32("instanceId"),
            disabled: r.bool("disabled"),
            remark: r.opt_str("remark"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OrderRow {
    pub id: i32,
    pub no: String,
    pub user_id: i32,
    pub instance_id: Option<i32>,
    pub plan_id: Option<i32>,
    pub r#type: String,
    pub cycle: String,
    pub amount: Decimal,
    pub discount: Decimal,
    pub discount_source: Option<String>,
    pub coupon_code: Option<String>,
    pub coupon_id: Option<i32>,
    pub status: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl OrderRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            no: r.str("no"),
            user_id: r.i32("userId"),
            instance_id: r.opt_i32("instanceId"),
            plan_id: r.opt_i32("planId"),
            r#type: r.str("type"),
            cycle: r.str("cycle"),
            amount: r.decimal("amount"),
            discount: r.decimal("discount"),
            discount_source: r.opt_str("discountSource"),
            coupon_code: r.opt_str("couponCode"),
            coupon_id: r.opt_i32("couponId"),
            status: r.str("status"),
            description: r.opt_str("description"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InvoiceRow {
    pub id: i32,
    pub no: String,
    pub user_id: i32,
    pub r#type: String,
    pub status: String,
    pub amount: Decimal,
    pub discount: Decimal,
    pub discount_source: Option<String>,
    pub description: String,
    pub payload: Value,
    pub instance_id: Option<i32>,
    pub plan_id: Option<i32>,
    pub expires_at: Option<DateTime<Utc>>,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl InvoiceRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            no: r.str("no"),
            user_id: r.i32("userId"),
            r#type: r.str("type"),
            status: r.str("status"),
            amount: r.decimal("amount"),
            discount: r.decimal("discount"),
            discount_source: r.opt_str("discountSource"),
            description: r.str("description"),
            payload: r.json("payload"),
            instance_id: r.opt_i32("instanceId"),
            plan_id: r.opt_i32("planId"),
            expires_at: r.opt_datetime("expiresAt"),
            paid_at: r.opt_datetime("paidAt"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PaymentRow {
    pub id: i32,
    pub no: String,
    pub user_id: i32,
    pub gateway: String,
    pub channel: Option<String>,
    pub channel_id: Option<String>,
    pub amount: Decimal,
    pub fee: Decimal,
    pub pay_amount: Decimal,
    pub currency: String,
    pub status: String,
    pub external_id: Option<String>,
    pub pay_url: Option<String>,
    pub paid_at: Option<DateTime<Utc>>,
    pub raw: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl PaymentRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            no: r.str("no"),
            user_id: r.i32("userId"),
            gateway: r.str("gateway"),
            channel: r.opt_str("channel"),
            channel_id: r.opt_str("channelId"),
            amount: r.decimal("amount"),
            fee: r.decimal("fee"),
            pay_amount: r.decimal("payAmount"),
            currency: r.str("currency"),
            status: r.str("status"),
            external_id: r.opt_str("externalId"),
            pay_url: r.opt_str("payUrl"),
            paid_at: r.opt_datetime("paidAt"),
            raw: r.opt_json("raw"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct BalanceLogRow {
    pub id: i32,
    pub user_id: i32,
    pub r#type: String,
    pub amount: Decimal,
    pub balance_after: Decimal,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl BalanceLogRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            r#type: r.str("type"),
            amount: r.decimal("amount"),
            balance_after: r.decimal("balanceAfter"),
            description: r.opt_str("description"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RedeemCodeRow {
    pub id: i32,
    pub code: String,
    pub amount: Decimal,
    pub max_uses: i32,
    pub used_count: i32,
    pub used_by_id: Option<i32>,
    pub used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub remark: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl RedeemCodeRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            code: r.str("code"),
            amount: r.decimal("amount"),
            max_uses: r.i32("maxUses"),
            used_count: r.i32("usedCount"),
            used_by_id: r.opt_i32("usedById"),
            used_at: r.opt_datetime("usedAt"),
            expires_at: r.opt_datetime("expiresAt"),
            remark: r.opt_str("remark"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AnnouncementRow {
    pub id: i32,
    pub title: String,
    pub content: String,
    pub pinned: bool,
    pub published: bool,
    pub level: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AnnouncementRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            title: r.str("title"),
            content: r.str("content"),
            pinned: r.bool("pinned"),
            published: r.bool("published"),
            level: r.str("level"),
            expires_at: r.opt_datetime("expiresAt"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ApiTokenRow {
    pub id: i32,
    pub user_id: i32,
    pub name: String,
    pub token_hash: String,
    pub prefix: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub last_used_ip: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub read_only: bool,
    pub created_at: DateTime<Utc>,
}

impl ApiTokenRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            name: r.str("name"),
            token_hash: r.str("tokenHash"),
            prefix: r.str("prefix"),
            last_used_at: r.opt_datetime("lastUsedAt"),
            last_used_ip: r.opt_str("lastUsedIp"),
            expires_at: r.opt_datetime("expiresAt"),
            read_only: r.bool("readOnly"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SshKeyRow {
    pub id: i32,
    pub user_id: i32,
    pub name: String,
    pub public_key: String,
    pub r#type: String,
    pub fingerprint: String,
    pub created_at: DateTime<Utc>,
}

impl SshKeyRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            name: r.str("name"),
            public_key: r.str("publicKey"),
            r#type: r.str("type"),
            fingerprint: r.str("fingerprint"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PasskeyRow {
    pub id: i32,
    pub user_id: i32,
    pub credential_id: String,
    pub public_key: String,
    pub counter: i64,
    pub transports: String,
    pub device_type: String,
    pub backed_up: bool,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl PasskeyRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            credential_id: r.str("credentialId"),
            public_key: r.str("publicKey"),
            counter: r.i64("counter"),
            transports: r.str("transports"),
            device_type: r.str("deviceType"),
            backed_up: r.bool("backedUp"),
            name: r.str("name"),
            created_at: r.datetime("createdAt"),
            last_used_at: r.opt_datetime("lastUsedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OAuthAccountRow {
    pub id: i32,
    pub user_id: i32,
    pub provider: String,
    pub provider_id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl OAuthAccountRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            provider: r.str("provider"),
            provider_id: r.str("providerId"),
            email: r.opt_str("email"),
            name: r.opt_str("name"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RealNameRow {
    pub id: i32,
    pub user_id: i32,
    pub real_name_enc: String,
    pub id_number_enc: String,
    pub name_masked: String,
    pub id_number_masked: String,
    pub id_number_hash: String,
    pub status: String,
    pub certify_id: Option<String>,
    pub reason: Option<String>,
    pub submitted_at: DateTime<Utc>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub reviewer_id: Option<i32>,
}

impl RealNameRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            real_name_enc: r.str("realNameEnc"),
            id_number_enc: r.str("idNumberEnc"),
            name_masked: r.str("nameMasked"),
            id_number_masked: r.str("idNumberMasked"),
            id_number_hash: r.str("idNumberHash"),
            status: r.str("status"),
            certify_id: r.opt_str("certifyId"),
            reason: r.opt_str("reason"),
            submitted_at: r.datetime("submittedAt"),
            reviewed_at: r.opt_datetime("reviewedAt"),
            reviewer_id: r.opt_i32("reviewerId"),
        }
    }
}

// ───────── Additional Table Models ─────────

#[derive(Debug, Clone)]
pub struct VpcRow {
    pub id: i32,
    pub user_id: i32,
    pub node_id: i32,
    pub name: String,
    pub cidr: String,
    pub network: String,
    pub created_at: DateTime<Utc>,
}

impl VpcRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            node_id: r.i32("nodeId"),
            name: r.str("name"),
            cidr: r.str("cidr"),
            network: r.str("network"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NodeEgressRow {
    pub id: i32,
    pub node_id: i32,
    pub name: String,
    pub r#type: String,
    pub country: Option<String>,
    pub tags: Option<Value>,
    pub services: Option<Value>,
    pub config_enc: String,
    pub enabled: bool,
    pub sort_order: i32,
    pub remark: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl NodeEgressRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            node_id: r.i32("nodeId"),
            name: r.str("name"),
            r#type: r.str("type"),
            country: r.opt_str("country"),
            tags: r.opt_json("tags"),
            services: r.opt_json("services"),
            config_enc: r.str("configEnc"),
            enabled: r.bool("enabled"),
            sort_order: r.i32("sortOrder"),
            remark: r.opt_str("remark"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstanceTransferRow {
    pub id: i32,
    pub instance_id: i32,
    pub hostname: String,
    pub from_user_id: i32,
    pub to_user_id: i32,
    pub mode: String,
    pub by_admin: bool,
    pub remark: Option<String>,
    pub fee: Decimal,
    pub spec: Option<Value>,
    pub created_at: DateTime<Utc>,
}

impl InstanceTransferRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.i32("instanceId"),
            hostname: r.str("hostname"),
            from_user_id: r.i32("fromUserId"),
            to_user_id: r.i32("toUserId"),
            mode: r.str("mode"),
            by_admin: r.bool("byAdmin"),
            remark: r.opt_str("remark"),
            fee: r.decimal("fee"),
            spec: r.opt_json("spec"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MarketListingRow {
    pub id: i32,
    pub instance_id: i32,
    pub seller_id: i32,
    pub plan_id: Option<i32>,
    pub price: Decimal,
    pub mode: String,
    pub target_user_id: Option<i32>,
    pub remark: Option<String>,
    pub status: String,
    pub buyer_id: Option<i32>,
    pub fee: Decimal,
    pub sold_at: Option<DateTime<Utc>>,
    pub snapshot: Option<Value>,
    pub ping: Option<Value>,
    pub published: bool,
    pub end_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl MarketListingRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            instance_id: r.i32("instanceId"),
            seller_id: r.i32("sellerId"),
            plan_id: r.opt_i32("planId"),
            price: r.decimal("price"),
            mode: r.str("mode"),
            target_user_id: r.opt_i32("targetUserId"),
            remark: r.opt_str("remark"),
            status: r.str("status"),
            buyer_id: r.opt_i32("buyerId"),
            fee: r.decimal("fee"),
            sold_at: r.opt_datetime("soldAt"),
            snapshot: r.opt_json("snapshot"),
            ping: r.opt_json("ping"),
            published: r.bool("published"),
            end_reason: r.opt_str("endReason"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AffLogRow {
    pub id: i32,
    pub user_id: i32,
    pub r#type: String,
    pub amount: Decimal,
    pub balance_after: Decimal,
    pub invitee_id: Option<i32>,
    pub order_id: Option<i32>,
    pub order_amount: Option<Decimal>,
    pub rate: Option<Decimal>,
    pub status: String,
    pub effective_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl AffLogRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            r#type: r.str("type"),
            amount: r.decimal("amount"),
            balance_after: r.decimal("balanceAfter"),
            invitee_id: r.opt_i32("inviteeId"),
            order_id: r.opt_i32("orderId"),
            order_amount: r.opt_decimal("orderAmount"),
            rate: r.opt_decimal("rate"),
            status: r.str("status"),
            effective_at: r.opt_datetime("effectiveAt"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MessageRow {
    pub id: i32,
    pub user_id: i32,
    pub title: String,
    pub content: String,
    pub read_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl MessageRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            title: r.str("title"),
            content: r.str("content"),
            read_at: r.opt_datetime("readAt"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TicketRow {
    pub id: i32,
    pub user_id: i32,
    pub subject: String,
    pub category: String,
    pub priority: String,
    pub status: String,
    pub resource_ref: Option<i32>,
    pub resource_name: Option<String>,
    pub last_reply_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl TicketRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.i32("userId"),
            subject: r.str("subject"),
            category: r.str("category"),
            priority: r.str("priority"),
            status: r.str("status"),
            resource_ref: r.opt_i32("resourceRef"),
            resource_name: r.opt_str("resourceName"),
            last_reply_at: r.datetime("lastReplyAt"),
            closed_at: r.opt_datetime("closedAt"),
            created_at: r.datetime("createdAt"),
            updated_at: r.datetime("updatedAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TicketMessageRow {
    pub id: i32,
    pub ticket_id: i32,
    pub author_id: i32,
    pub content: String,
    pub is_admin: bool,
    pub created_at: DateTime<Utc>,
}

impl TicketMessageRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            ticket_id: r.i32("ticketId"),
            author_id: r.i32("authorId"),
            content: r.str("content"),
            is_admin: r.bool("isAdmin"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TicketAttachmentRow {
    pub id: i32,
    pub ticket_id: i32,
    pub message_id: i32,
    pub file_name: String,
    pub mime_type: String,
    pub size: i32,
    pub storage_key: String,
    pub created_at: DateTime<Utc>,
}

impl TicketAttachmentRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            ticket_id: r.i32("ticketId"),
            message_id: r.i32("messageId"),
            file_name: r.str("fileName"),
            mime_type: r.str("mimeType"),
            size: r.i32("size"),
            storage_key: r.str("storageKey"),
            created_at: r.datetime("createdAt"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NightMarketPeriodRow {
    pub id: i32,
    pub number: i32,
    pub starts_at: DateTime<Utc>,
    pub closes_at: DateTime<Utc>,
    pub refresh_at: DateTime<Utc>,
    pub current_act: i32,
    pub catalog: Value,
    pub draw_rules: Option<Value>,
}

impl NightMarketPeriodRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            number: r.i32("number"),
            starts_at: r.datetime("startsAt"),
            closes_at: r.datetime("closesAt"),
            refresh_at: r.datetime("refreshAt"),
            current_act: r.i32("currentAct"),
            catalog: r.json("catalog"),
            draw_rules: r.opt_json("drawRules"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NightMarketOfferRow {
    pub id: i32,
    pub pool_id: i32,
    pub position: i32,
    pub snapshot: Value,
    pub discount_percent: i32,
    pub original_price: Decimal,
    pub amount: Decimal,
    pub revealed_at: Option<DateTime<Utc>>,
    pub purchased_at: Option<DateTime<Utc>>,
    pub invoice_id: Option<i32>,
    pub order_id: Option<i32>,
}

impl NightMarketOfferRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            pool_id: r.i32("poolId"),
            position: r.i32("position"),
            snapshot: r.json("snapshot"),
            discount_percent: r.i32("discountPercent"),
            original_price: r.decimal("originalPrice"),
            amount: r.decimal("amount"),
            revealed_at: r.opt_datetime("revealedAt"),
            purchased_at: r.opt_datetime("purchasedAt"),
            invoice_id: r.opt_i32("invoiceId"),
            order_id: r.opt_i32("orderId"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActivityLogRow {
    pub id: i32,
    pub user_id: Option<i32>,
    pub action: String,
    pub detail: Option<String>,
    pub ip: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl ActivityLogRow {
    pub fn from_row(r: &DbRow) -> Self {
        Self {
            id: r.i32("id"),
            user_id: r.opt_i32("userId"),
            action: r.str("action"),
            detail: r.opt_str("detail"),
            ip: r.opt_str("ip"),
            created_at: r.datetime("createdAt"),
        }
    }
}

// ───────── Common DB Helpers ─────────

pub async fn find_user_by_id(db: &Db, id: i32) -> Result<Option<UserRow>, AppError> {
    let row = db
        .query_opt(r#"SELECT * FROM "User" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(row.as_ref().map(UserRow::from_row))
}

pub async fn find_node_by_id(db: &Db, id: i32) -> Result<Option<NodeRow>, AppError> {
    let row = db
        .query_opt(r#"SELECT * FROM "Node" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(row.as_ref().map(NodeRow::from_row))
}

pub async fn find_instance_by_id(db: &Db, id: i32) -> Result<Option<InstanceRow>, AppError> {
    let row = db
        .query_opt(r#"SELECT * FROM "Instance" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(row.as_ref().map(InstanceRow::from_row))
}

pub async fn find_plan_by_id(db: &Db, id: i32) -> Result<Option<PlanRow>, AppError> {
    let row = db
        .query_opt(r#"SELECT * FROM "Plan" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(row.as_ref().map(PlanRow::from_row))
}

pub async fn find_product_by_id(db: &Db, id: i32) -> Result<Option<ProductRow>, AppError> {
    let row = db
        .query_opt(r#"SELECT * FROM "Product" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(row.as_ref().map(ProductRow::from_row))
}

pub async fn find_image_by_id(db: &Db, id: i32) -> Result<Option<ImageRow>, AppError> {
    let row = db
        .query_opt(r#"SELECT * FROM "Image" WHERE "id" = $1"#, db_params![id])
        .await?;
    Ok(row.as_ref().map(ImageRow::from_row))
}

/// 原子变更余额（扣款时检查余额充足），并记录 BalanceLog
pub async fn change_balance_tx(
    tx: &mut DbTx<'_>,
    user_id: i32,
    delta: Decimal,
    log_type: &str,
    description: &str,
) -> Result<Decimal, AppError> {
    change_balance_tx_inner(tx, user_id, delta, log_type, description, false).await
}

/// 原子变更余额（允许管理员调整至负余额），并记录 BalanceLog
pub async fn change_balance_tx_allow_negative(
    tx: &mut DbTx<'_>,
    user_id: i32,
    delta: Decimal,
    log_type: &str,
    description: &str,
) -> Result<Decimal, AppError> {
    change_balance_tx_inner(tx, user_id, delta, log_type, description, true).await
}

async fn change_balance_tx_inner(
    tx: &mut DbTx<'_>,
    user_id: i32,
    delta: Decimal,
    log_type: &str,
    description: &str,
    allow_negative: bool,
) -> Result<Decimal, AppError> {
    let delta = decimal_round2(delta);
    let now = Utc::now();
    if delta.is_zero() {
        let row = tx
            .query_opt(
                r#"SELECT "balance" FROM "User" WHERE "id" = $1"#,
                db_params![user_id],
            )
            .await?
            .ok_or_else(|| AppError::not_found(t("err.notFound")))?;
        return Ok(decimal_round2(row.decimal("balance")));
    }

    let updated = if delta < Decimal::ZERO && !allow_negative {
        tx.query_opt(
            r#"UPDATE "User" SET "balance" = ROUND("balance" + $1, 2), "updatedAt" = $2
               WHERE "id" = $3 AND ROUND("balance" + $1, 2) >= 0
               RETURNING "balance""#,
            db_params![delta, now, user_id],
        )
        .await?
    } else {
        tx.query_opt(
            r#"UPDATE "User" SET "balance" = ROUND("balance" + $1, 2), "updatedAt" = $2
               WHERE "id" = $3
               RETURNING "balance""#,
            db_params![delta, now, user_id],
        )
        .await?
    };

    let next = match updated {
        Some(r) => decimal_round2(r.decimal("balance")),
        None => {
            let exists = tx
                .query_opt(r#"SELECT "id" FROM "User" WHERE "id" = $1"#, db_params![user_id])
                .await?;
            if exists.is_none() {
                return Err(AppError::not_found(t("err.notFound")));
            }
            return Err(AppError::payment_required(t("err.insufficientBalance")));
        }
    };

    tx.execute(
        r#"INSERT INTO "BalanceLog" ("userId", "type", "amount", "balanceAfter", "description", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6)"#,
        db_params![user_id, log_type, delta, next, description, now],
    )
    .await?;
    Ok(next)
}

pub async fn resolve_referrer(db: &Db, code: Option<&str>) -> Result<Option<i32>, AppError> {
    let Some(raw) = code.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let row = db
        .query_opt(
            r#"SELECT "id" FROM "User" WHERE "affCode" = $1 AND "status" = 'ACTIVE' AND "role" = 'USER'"#,
            db_params![raw],
        )
        .await?;
    Ok(row.map(|r| r.i32("id")))
}

pub struct NewUserInput {
    pub email: String,
    pub username: String,
    pub name: Option<String>,
    pub password_hash: String,
    pub email_verified_at: Option<DateTime<Utc>>,
    pub oauth_bind: Option<(String, String, Option<String>, Option<String>)>,
}

/// 注册用户并在同一事务中发放新用户赠送金（如配置 > 0）
pub async fn create_registered_user(
    db: &Db,
    input: NewUserInput,
    settings: &SiteSettings,
    referrer_id: Option<i32>,
) -> Result<UserRow, AppError> {
    let mut tx = db.begin().await?;
    let now = Utc::now();
    let user_row = tx
        .query_one(
            r#"INSERT INTO "User" ("email", "username", "name", "passwordHash", "emailVerifiedAt", "referrerId", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               RETURNING *"#,
            db_params![
                input.email,
                input.username,
                input.name,
                input.password_hash,
                input.email_verified_at,
                referrer_id,
                now,
                now
            ],
        )
        .await?;
    let mut user = UserRow::from_row(&user_row);
    if let Some((provider, provider_id, email, name)) = input.oauth_bind {
        tx.execute(
            r#"INSERT INTO "OAuthAccount" ("userId", "provider", "providerId", "email", "name", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6)"#,
            db_params![user.id, provider, provider_id, email, name, now],
        )
        .await?;
    }
    if settings.signup_bonus > 0.0 {
        let bonus = crate::shared::decimal_from_f64(settings.signup_bonus);
        if bonus > Decimal::ZERO {
            user.balance = change_balance_tx(&mut tx, user.id, bonus, "ADJUST", &t("auth.signupBonus")).await?;
        }
    }
    tx.commit().await?;
    Ok(user)
}
