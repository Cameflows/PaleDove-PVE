use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::RwLock;

use crate::db::Db;
use crate::db_params;
use crate::kv::KvStore;

pub const DEFAULT_AVATAR_API: &str = "https://api.dicebear.com/9.x";
pub const SETTINGS_CHANNEL: &str = "paledove:settings-changed";
const LOCAL_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteSettings {
    pub site_name: String,
    pub allow_register: bool,
    pub require_email_verification: bool,
    pub allow_tickets: bool,
    pub signup_bonus: f64,
    pub email_domain_mode: String,
    pub email_domains: Vec<String>,
    pub currency: String,
    pub footer: String,
    pub require_dns_check: bool,
    pub acme_email: String,
    pub grace_days: i32,
    pub auto_renew_hours: i32,
    pub reinstall_cooldown_minutes: i32,
    pub vpc_limit: i32,
    pub aff_enabled: bool,
    pub aff_rate_new: f64,
    pub aff_rate_renew: f64,
    pub aff_freeze_days: i32,
    pub aff_min_withdraw: f64,
    pub market_enabled: bool,
    pub market_fee_rate: f64,
    pub market_min_days: i32,
    pub transfer_fee_mode: String,
    pub transfer_fee_value: f64,
    pub avatar_api_base: String,
    pub node_switch_fee: f64,
}

impl Default for SiteSettings {
    fn default() -> Self {
        Self {
            site_name: "PaleDove".to_string(),
            allow_register: true,
            require_email_verification: false,
            allow_tickets: true,
            signup_bonus: 0.0,
            email_domain_mode: "OFF".to_string(),
            email_domains: Vec::new(),
            currency: "¥".to_string(),
            footer: String::new(),
            require_dns_check: true,
            acme_email: String::new(),
            grace_days: 3,
            auto_renew_hours: 24,
            reinstall_cooldown_minutes: 0,
            vpc_limit: 5,
            aff_enabled: false,
            aff_rate_new: 8.0,
            aff_rate_renew: 3.0,
            aff_freeze_days: 0,
            aff_min_withdraw: 10.0,
            market_enabled: false,
            market_fee_rate: 5.0,
            market_min_days: 3,
            transfer_fee_mode: "NONE".to_string(),
            transfer_fee_value: 0.0,
            avatar_api_base: DEFAULT_AVATAR_API.to_string(),
            node_switch_fee: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceUpdate {
    pub at: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub message: String,
    #[serde(default = "default_maint_scope")]
    pub scope: String,
    #[serde(default)]
    pub start_at: Option<String>,
    #[serde(default)]
    pub end_at: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub updates: Vec<MaintenanceUpdate>,
    #[serde(default)]
    pub auto_schedule: bool,
    #[serde(default = "default_preview_hours")]
    pub preview_hours: f64,
    #[serde(default)]
    pub allow_emails: Vec<String>,
}

fn default_maint_scope() -> String { "NOTICE".to_string() }
fn default_preview_hours() -> f64 { 24.0 }

impl Default for MaintenanceSettings {
    fn default() -> Self {
        serde_json::from_value(default_setting_json("maintenance")).unwrap()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegalDoc {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegalSettings {
    #[serde(default)]
    pub terms: LegalDoc,
    #[serde(default)]
    pub privacy: LegalDoc,
    #[serde(default)]
    pub require_agree: bool,
}

impl Default for LegalSettings {
    fn default() -> Self {
        Self {
            terms: LegalDoc::default(),
            privacy: LegalDoc::default(),
            require_agree: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteIconSettings {
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub data: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password_enc: String,
    #[serde(default)]
    pub from_name: String,
    #[serde(default)]
    pub from_email: String,
}

fn default_smtp_port() -> u16 { 587 }

impl Default for MailSettings {
    fn default() -> Self {
        serde_json::from_value(default_setting_json("mail")).unwrap()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthBuiltinConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret_enc: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthCustomProvider {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret_enc: String,
    #[serde(default)]
    pub authorize_url: String,
    #[serde(default)]
    pub token_url: String,
    #[serde(default)]
    pub userinfo_url: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub token_auth: String,
    #[serde(default)]
    pub id_field: String,
    #[serde(default)]
    pub email_field: String,
    #[serde(default)]
    pub name_field: String,
    #[serde(default)]
    pub trust_email: bool,
    #[serde(default)]
    pub email_verified_field: String,
    #[serde(default)]
    pub icon_version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthRequireConfig {
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default = "default_oauth_mode")]
    pub mode: String,
}

fn default_oauth_mode() -> String { "any".to_string() }

impl Default for OAuthRequireConfig {
    fn default() -> Self {
        Self { providers: Vec::new(), mode: "any".to_string() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthSettings {
    #[serde(default)]
    pub github: OAuthBuiltinConfig,
    #[serde(default)]
    pub google: OAuthBuiltinConfig,
    #[serde(default)]
    pub custom: Vec<OAuthCustomProvider>,
    #[serde(default)]
    pub require: OAuthRequireConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthIconEntry {
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub data: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthIconsSettings {
    #[serde(default)]
    pub icons: HashMap<String, OAuthIconEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealnameSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub private_key_enc: String,
    #[serde(default)]
    pub alipay_public_key: String,
    #[serde(default = "default_alipay_gateway")]
    pub gateway: String,
    #[serde(default = "default_biz_code")]
    pub biz_code: String,
}

fn default_alipay_gateway() -> String { "https://openapi.alipay.com/gateway.do".to_string() }
fn default_biz_code() -> String { "FACE".to_string() }

impl Default for RealnameSettings {
    fn default() -> Self {
        serde_json::from_value(default_setting_json("realname")).unwrap()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SettingKey {
    Site,
    Ping,
    Maintenance,
    Legal,
    SiteIcon,
    Mail,
    OAuth,
    OAuthIcons,
    Realname,
    MarketFeatured,
    Popups,
    Themes,
    Payments,
    NightMarket,
}

impl SettingKey {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Site => "site",
            Self::Ping => "ping",
            Self::Maintenance => "maintenance",
            Self::Legal => "legal",
            Self::SiteIcon => "siteIcon",
            Self::Mail => "mail",
            Self::OAuth => "oauth",
            Self::OAuthIcons => "oauthIcons",
            Self::Realname => "realname",
            Self::MarketFeatured => "marketFeatured",
            Self::Popups => "popups",
            Self::Themes => "themes",
            Self::Payments => "payments",
            Self::NightMarket => "nightMarket",
        }
    }
}

pub fn default_setting_json(key: &str) -> Value {
    match key {
        "ping" => json!({
            "enabled": true,
            "interval": 3600,
            "count": 4,
            "targets": default_ping_targets(),
            "nodeIds": null
        }),
        "maintenance" => json!({
            "enabled": false,
            "title": "系统维护中",
            "message": "",
            "scope": "NOTICE",
            "startAt": null,
            "endAt": null,
            "startedAt": null,
            "updates": [],
            "autoSchedule": false,
            "previewHours": 24,
            "allowEmails": []
        }),
        "legal" => json!({
            "terms": { "content": "", "updatedAt": "" },
            "privacy": { "content": "", "updatedAt": "" },
            "requireAgree": false,
            "documents": [],
            "categories": default_document_categories(),
            "categoryDefaultsVersion": 1,
            "documentMeta": {}
        }),
        "siteIcon" => json!({ "mime": "", "data": "", "source": "", "updatedAt": "" }),
        "mail" => json!({
            "enabled": false,
            "host": "",
            "port": 587,
            "secure": false,
            "user": "",
            "passwordEnc": "",
            "fromName": "",
            "fromEmail": ""
        }),
        "oauth" => json!({
            "github": { "enabled": false, "clientId": "", "clientSecretEnc": "" },
            "google": { "enabled": false, "clientId": "", "clientSecretEnc": "" },
            "custom": [],
            "require": { "providers": [], "mode": "any" }
        }),
        "oauthIcons" => json!({ "icons": {} }),
        "realname" => json!({
            "enabled": false,
            "appId": "",
            "privateKeyEnc": "",
            "alipayPublicKey": "",
            "gateway": "https://openapi.alipay.com/gateway.do",
            "bizCode": "FACE"
        }),
        "marketFeatured" => json!({ "listingId": 0, "until": "" }),
        "popups" => json!({
            "notice": { "enabled": false, "title": "", "content": "", "revision": "" },
            "promotion": { "enabled": false, "title": "", "imageUrl": "", "planId": null, "revision": "" }
        }),
        "themes" => json!({
            "active": "default",
            "activeAreasOverride": null,
            "areaThemes": {},
            "configs": {},
            "customTitle": "",
            "customDescription": "",
            "customCss": "",
            "customHead": "",
            "customBody": ""
        }),
        "payments" => json!({ "channels": [] }),
        "nightMarket" => json!({
            "enabled": false,
            "startsAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "refreshHours": 720,
            "activeHours": 336,
            "drawRules": {
                "guaranteeEnabled": true,
                "guaranteeCount": 2,
                "guaranteeQuality": "PREMIUM",
                "qualityProbabilities": {
                    "SELECT": 25,
                    "DELUXE": 25,
                    "PREMIUM": 25,
                    "EXCLUSIVE": 25
                }
            },
            "prizes": []
        }),
        _ => json!({}),
    }
}

pub fn default_document_categories() -> Value {
    json!([
        { "id": "general", "name": "常规", "order": 0 },
        { "id": "getting-started", "name": "快速开始", "order": 10 },
        { "id": "instances", "name": "实例管理", "order": 20 },
        { "id": "networking", "name": "网络配置", "order": 30 },
        { "id": "billing", "name": "计费相关", "order": 40 },
        { "id": "faq", "name": "常见问题", "order": 50 }
    ])
}

pub fn default_ping_targets() -> Value {
    serde_json::to_value(crate::services::ping_settings::builtin_managed_ping_targets())
        .unwrap_or_else(|_| json!([]))
}

#[derive(Clone)]
pub struct SettingsStore {
    db: Db,
    kv: KvStore,
    site_cache: Arc<RwLock<Option<(SiteSettings, Instant)>>>,
    other_cache: Arc<RwLock<HashMap<String, (Value, Instant)>>>,
}

impl SettingsStore {
    pub async fn new(db: Db, kv: KvStore) -> Self {
        let store = Self {
            db,
            kv: kv.clone(),
            site_cache: Arc::new(RwLock::new(None)),
            other_cache: Arc::new(RwLock::new(HashMap::new())),
        };
        let mut rx = kv.subscribe(SETTINGS_CHANNEL).await;
        let site_cache = store.site_cache.clone();
        let other_cache = store.other_cache.clone();
        tokio::spawn(async move {
            while let Ok(key) = rx.recv().await {
                if key == "site" {
                    *site_cache.write().await = None;
                } else {
                    other_cache.write().await.remove(&key);
                }
            }
        });
        store
    }

    pub async fn get_site(&self) -> anyhow::Result<SiteSettings> {
        if let Some((val, at)) = self.site_cache.read().await.as_ref() {
            if at.elapsed() < LOCAL_TTL {
                return Ok(val.clone());
            }
        }
        let stored = self.get_internal("site").await?.unwrap_or_else(|| json!({}));
        let mut base = serde_json::to_value(SiteSettings::default())?;
        if let (Some(base_obj), Some(stored_obj)) = (base.as_object_mut(), stored.as_object()) {
            for (k, v) in stored_obj {
                if base_obj.contains_key(k) && !v.is_null() {
                    base_obj.insert(k.clone(), v.clone());
                }
            }
            if !stored_obj.contains_key("emailDomainMode") {
                if let Some(arr) = base_obj.get("emailDomains").and_then(|v| v.as_array()) {
                    if !arr.is_empty() {
                        base_obj.insert("emailDomainMode".to_string(), json!("ALLOW"));
                    }
                }
            }
        }
        let val: SiteSettings = match serde_json::from_value(base) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Failed to deserialize SiteSettings, falling back to default: {e}");
                SiteSettings::default()
            }
        };
        *self.site_cache.write().await = Some((val.clone(), Instant::now()));
        Ok(val)
    }

    pub async fn update_site(&self, patch: Value) -> anyhow::Result<SiteSettings> {
        let cur = self.get_site().await?;
        let mut merged = serde_json::to_value(cur)?;
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                if dst.contains_key(k) {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        let next: SiteSettings = serde_json::from_value(merged.clone())?;
        self.set_internal("site", &merged).await?;
        *self.site_cache.write().await = Some((next.clone(), Instant::now()));
        self.notify_changed("site").await;
        Ok(next)
    }

    pub async fn get_internal(&self, key: &str) -> anyhow::Result<Option<Value>> {
        let row = self
            .db
            .fetch_optional(
                r#"SELECT "value" FROM "Setting" WHERE "key" = $1"#,
                &db_params![key],
            )
            .await?;
        Ok(row.and_then(|r| r.opt_json("value")))
    }

    pub async fn set_internal(&self, key: &str, value: &Value) -> anyhow::Result<()> {
        let now = Utc::now();
        self.db
            .execute(
                r#"INSERT INTO "Setting" ("key", "value", "updatedAt") VALUES ($1, $2, $3)
                   ON CONFLICT ("key") DO UPDATE SET "value" = EXCLUDED."value", "updatedAt" = EXCLUDED."updatedAt""#,
                &db_params![key, value.clone(), now],
            )
            .await?;
        Ok(())
    }

    pub async fn get_setting(&self, key: &str, fresh: bool) -> anyhow::Result<Value> {
        if !fresh {
            if let Some((val, at)) = self.other_cache.read().await.get(key) {
                if at.elapsed() < LOCAL_TTL {
                    return Ok(val.clone());
                }
            }
        }
        let mut base = default_setting_json(key);
        let stored = self.get_internal(key).await?;
        if let (Some(dst), Some(src)) = (base.as_object_mut(), stored.as_ref().and_then(|v| v.as_object())) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        if key == "legal" {
            let prev_ver = stored
                .as_ref()
                .and_then(|s| s.get("categoryDefaultsVersion"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if prev_ver < 1 {
                let existing = base
                    .get("categories")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut merged = existing.clone();
                if let Some(defs) = default_document_categories().as_array() {
                    for cat in defs {
                        let cid = cat.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let cname = cat.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                        let dup = existing.iter().any(|item| {
                            item.get("id").and_then(|v| v.as_str()) == Some(cid)
                                || item.get("name").and_then(|v| v.as_str()).map(|s| s.trim().to_lowercase()) == Some(cname.clone())
                        });
                        if !dup {
                            merged.push(cat.clone());
                        }
                    }
                }
                base["categories"] = Value::Array(merged);
                base["categoryDefaultsVersion"] = json!(1);
            }
        }
        self.other_cache
            .write()
            .await
            .insert(key.to_string(), (base.clone(), Instant::now()));
        Ok(base)
    }

    pub async fn set_setting(&self, key: &str, patch: Value) -> anyhow::Result<Value> {
        let mut cur = self.get_setting(key, true).await?;
        if let (Some(dst), Some(src)) = (cur.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        } else {
            cur = patch;
        }
        self.set_internal(key, &cur).await?;
        self.other_cache
            .write()
            .await
            .insert(key.to_string(), (cur.clone(), Instant::now()));
        self.notify_changed(key).await;
        Ok(cur)
    }

    async fn notify_changed(&self, key: &str) {
        self.kv.publish(SETTINGS_CHANNEL, key).await;
        self.kv.invalidate_cache(&["settings", "catalog"]).await;
    }

    pub async fn invalidate_key(&self, key: &str) {
        if key == "site" {
            *self.site_cache.write().await = None;
        } else {
            self.other_cache.write().await.remove(key);
        }
        self.notify_changed(key).await;
    }

    pub async fn site(&self) -> SiteSettings {
        self.get_site().await.unwrap_or_default()
    }

    pub async fn maintenance(&self) -> MaintenanceSettings {
        self.get_setting("maintenance", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn legal(&self) -> LegalSettings {
        self.get_setting("legal", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn site_icon(&self) -> SiteIconSettings {
        self.get_setting("siteIcon", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn mail(&self) -> MailSettings {
        self.get_setting("mail", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn oauth(&self) -> OAuthSettings {
        self.get_setting("oauth", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn oauth_icons(&self) -> OAuthIconsSettings {
        self.get_setting("oauthIcons", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn realname(&self) -> RealnameSettings {
        self.get_setting("realname", false)
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub async fn night_market(&self) -> Value {
        self.get_setting("nightMarket", false)
            .await
            .unwrap_or_else(|_| default_setting_json("nightMarket"))
    }

    pub async fn get_json(&self, key: &str) -> Option<Value> {
        self.get_setting(key, false).await.ok()
    }

    pub async fn set_typed<T: Serialize>(&self, key: SettingKey, val: &T) -> anyhow::Result<()> {
        let json_val = serde_json::to_value(val)?;
        self.set_setting(key.as_str(), json_val).await?;
        Ok(())
    }
}
