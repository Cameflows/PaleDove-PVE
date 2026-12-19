use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::fs;
use tokio::sync::RwLock;

use crate::crypto::random_token;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::settings::default_setting_json;
use crate::shared::{console_redirect, iso};
use crate::state::AppState;

pub const DEFAULT_THEME_SHORT: &str = "default";
pub const THEME_MANIFEST_FILES: &[&str] = &["paledove-theme.json", "theme.json"];
pub const THEME_AREAS: &[&str] = &["public", "auth", "console", "admin"];
pub const DEFAULT_THEME_AREAS: &[&str] = &["public", "auth", "console"];
pub const THEME_CONFIG_TYPES: &[&str] = &["managed", "raw", "redirect"];
pub const THEME_MANAGED_FIELD_TYPES: &[&str] = &[
    "title", "textbox", "string", "number", "select", "switch", "richtext", "color", "products",
    "plans", "nodes",
];
pub const THEME_MAX_ZIP_BYTES: usize = 50 * 1024 * 1024;
pub const THEME_MAX_UNCOMPRESSED_BYTES: usize = 120 * 1024 * 1024;
pub const THEME_MAX_ZIP_ENTRIES: usize = 1000;
pub const THEME_CUSTOM_HTML_LIMIT: usize = 50_000;
pub const THEME_BUILTIN_COOKIE: &str = "pd_builtin_ui";

const DISK_CACHE_TTL: Duration = Duration::from_secs(15);

fn mime_by_ext(ext: &str) -> &'static str {
    match ext {
        ".html" | ".htm" => "text/html; charset=utf-8",
        ".js" | ".mjs" => "text/javascript; charset=utf-8",
        ".css" => "text/css; charset=utf-8",
        ".json" | ".map" => "application/json; charset=utf-8",
        ".webmanifest" => "application/manifest+json; charset=utf-8",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".avif" => "image/avif",
        ".ico" => "image/x-icon",
        ".woff" => "font/woff",
        ".woff2" => "font/woff2",
        ".ttf" => "font/ttf",
        ".otf" => "font/otf",
        ".txt" => "text/plain; charset=utf-8",
        ".xml" => "application/xml; charset=utf-8",
        ".wasm" => "application/wasm",
        ".mp4" => "video/mp4",
        ".webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

pub fn is_theme_resource_field(ty: &str) -> bool {
    matches!(ty, "products" | "plans" | "nodes")
}

pub fn parse_theme_select_options(options: Option<&str>) -> Vec<String> {
    options
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn parse_theme_resource_ids(raw: Option<&Value>) -> Vec<i32> {
    let Some(v) = raw else { return Vec::new() };
    let owned;
    let list = match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Vec::new();
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(parsed) => {
                    owned = parsed;
                    owned.as_array()
                }
                Err(_) => return Vec::new(),
            }
        }
        Value::Array(arr) => Some(arr),
        _ => None,
    };
    let Some(arr) = list else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in arr {
        let num = item
            .as_i64()
            .or_else(|| item.as_str().and_then(|s| s.parse::<i64>().ok()));
        if let Some(n) = num {
            if n > 0 && n <= i32::MAX as i64 && seen.insert(n as i32) {
                out.push(n as i32);
            }
        }
    }
    out
}

pub fn normalize_theme_redirect_path(raw: Option<&Value>, base_url: &str) -> Option<String> {
    let s = raw?.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    static SCHEME_RE: OnceLock<Regex> = OnceLock::new();
    let scheme_re = SCHEME_RE.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());
    if scheme_re.is_match(s)
        || s.starts_with("//")
        || s.chars().any(|c| c == '\\' || (c as u32) < 0x20 || c as u32 == 0x7f)
    {
        return None;
    }
    let (before_hash, hash) = match s.find('#') {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    };
    let (mut path_part, search) = match before_hash.find('?') {
        Some(i) => (&before_hash[..i], &before_hash[i..]),
        None => (before_hash, ""),
    };
    while path_part.starts_with("./") || path_part.starts_with("../") {
        path_part = if let Some(rest) = path_part.strip_prefix("./") {
            rest
        } else {
            path_part.strip_prefix("../").unwrap_or(path_part)
        };
    }
    if path_part == "." || path_part == ".." {
        path_part = "";
    }
    path_part = path_part.trim_start_matches('/');
    let segs: Vec<&str> = if path_part.is_empty() {
        Vec::new()
    } else {
        path_part.split('/').collect()
    };
    if segs.iter().any(|&seg| seg == ".." || seg == ".") {
        return None;
    }
    let norm_base = if base_url.ends_with('/') {
        base_url.to_string()
    } else {
        format!("{base_url}/")
    };
    let mut joined = format!("{norm_base}{}", segs.join("/"));
    while joined.contains("//") {
        joined = joined.replace("//", "/");
    }
    Some(format!("{joined}{search}{hash}"))
}

pub fn classify_theme_area(pathname: &str) -> &'static str {
    if pathname == "/admin" || pathname.starts_with("/admin/") {
        return "admin";
    }
    if matches!(
        pathname,
        "/login" | "/register" | "/forgot-password" | "/reset-password" | "/verify-email"
    ) {
        return "auth";
    }
    if pathname == "/console"
        || pathname.starts_with("/console/")
        || console_redirect(pathname).is_some()
    {
        return "console";
    }
    "public"
}

fn matches_route_pattern(pathname: &str, pattern: &str) -> bool {
    let clean = pattern.trim();
    if !clean.starts_with('/') {
        return false;
    }
    if clean == "/" {
        return pathname == "/";
    }
    if let Some(base) = clean.strip_suffix("/*") {
        return pathname == base || pathname.starts_with(&format!("{base}/"));
    }
    let normalized = clean.trim_end_matches('/');
    pathname == normalized || pathname.starts_with(&format!("{normalized}/"))
}

pub fn resolve_theme_for_path(
    pathname: &str,
    area_rules: &HashMap<String, ThemeAreaRouteRule>,
) -> String {
    if pathname == "/api"
        || pathname.starts_with("/api/")
        || pathname == "/themes"
        || pathname.starts_with("/themes/")
        || pathname == "/__builtin"
        || pathname.starts_with("/__builtin/")
    {
        return DEFAULT_THEME_SHORT.to_string();
    }
    let area = classify_theme_area(pathname);
    let Some(rule) = area_rules.get(area) else {
        return DEFAULT_THEME_SHORT.to_string();
    };
    if rule.theme.is_empty() || rule.theme == DEFAULT_THEME_SHORT {
        return DEFAULT_THEME_SHORT.to_string();
    }
    if rule
        .exclude_routes
        .iter()
        .any(|p| matches_route_pattern(pathname, p))
    {
        return DEFAULT_THEME_SHORT.to_string();
    }
    if !rule.routes.is_empty() {
        return if rule.routes.iter().any(|p| matches_route_pattern(pathname, p)) {
            rule.theme.clone()
        } else {
            DEFAULT_THEME_SHORT.to_string()
        };
    }
    rule.theme.clone()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeManagedField {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub name: Value,
    #[serde(rename = "type")]
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeConfiguration {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeManifest {
    pub name: Value,
    pub short: String,
    #[serde(default)]
    pub description: Option<Value>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub author: Option<Value>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub preview: Option<String>,
    #[serde(default)]
    pub areas: Option<Vec<String>>,
    #[serde(default)]
    pub routes: Option<Vec<String>>,
    #[serde(default)]
    pub exclude_routes: Option<Vec<String>>,
    #[serde(default)]
    pub entries: Option<HashMap<String, String>>,
    #[serde(default)]
    pub configuration: Option<ThemeConfiguration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeAreaRouteRule {
    pub theme: String,
    pub routes: Vec<String>,
    pub exclude_routes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstalledThemeDisk {
    pub short: String,
    pub dir: PathBuf,
    pub manifest_file: String,
    pub manifest: ThemeManifest,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeStateSettings {
    #[serde(default = "default_theme_short")]
    pub active: String,
    #[serde(default)]
    pub active_areas_override: Option<Vec<String>>,
    #[serde(default)]
    pub area_themes: HashMap<String, String>,
    #[serde(default)]
    pub configs: HashMap<String, HashMap<String, Value>>,
    #[serde(default)]
    pub custom_title: String,
    #[serde(default)]
    pub custom_description: String,
    #[serde(default)]
    pub custom_css: String,
    #[serde(default)]
    pub custom_head: String,
    #[serde(default)]
    pub custom_body: String,
}

fn default_theme_short() -> String {
    DEFAULT_THEME_SHORT.to_string()
}

type DiskCache = RwLock<Option<(HashMap<String, InstalledThemeDisk>, Instant)>>;
static DISK_CACHE: OnceLock<Arc<DiskCache>> = OnceLock::new();

fn disk_cache() -> &'static Arc<DiskCache> {
    DISK_CACHE.get_or_init(|| Arc::new(RwLock::new(None)))
}

pub async fn invalidate_theme_disk_cache() {
    *disk_cache().write().await = None;
}

fn normalize_relative_asset_path(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    let s = s.trim_start_matches('/');
    if s.is_empty() || s.contains('\0') {
        return None;
    }
    let parts: Vec<&str> = s.split('/').collect();
    if parts.iter().any(|&p| p.is_empty() || p == "." || p == "..") {
        return None;
    }
    Some(parts.join("/"))
}

fn valid_i18n_required(v: &Value) -> bool {
    match v {
        Value::String(s) => !s.trim().is_empty(),
        Value::Object(m) => m
            .values()
            .any(|x| x.as_str().is_some_and(|s| !s.trim().is_empty())),
        _ => false,
    }
}

fn valid_route_pattern(p: &str) -> bool {
    let t = p.trim();
    !t.is_empty()
        && t.len() <= 128
        && t.starts_with('/')
        && !t.starts_with("//")
        && !t.chars().any(|c| c == '\\' || (c as u32) < 0x20 || c as u32 == 0x7f)
        && !t.split('/').any(|seg| seg == "..")
}

fn valid_entry_path(p: &str) -> bool {
    let t = p.trim();
    if t.is_empty() || t.len() > 256 || t.contains('\0') {
        return false;
    }
    let Some(clean) = normalize_relative_asset_path(t) else {
        return false;
    };
    let lower = clean.to_ascii_lowercase();
    clean.starts_with("dist/") && (lower.ends_with(".html") || lower.ends_with(".htm"))
}

fn validate_manifest_raw(raw: &Value) -> Result<ThemeManifest, String> {
    let obj = raw.as_object().ok_or_else(|| "manifest".to_string())?;
    let name = obj.get("name").ok_or_else(|| "name".to_string())?;
    if !valid_i18n_required(name) {
        return Err("name".to_string());
    }
    let short = obj
        .get("short")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    static SHORT_RE: OnceLock<Regex> = OnceLock::new();
    let short_re = SHORT_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());
    if !short_re.is_match(short) || short.eq_ignore_ascii_case(DEFAULT_THEME_SHORT) {
        return Err("short".to_string());
    }
    let mut manifest: ThemeManifest =
        serde_json::from_value(raw.clone()).map_err(|_| "manifest".to_string())?;
    manifest.short = short.to_string();
    if let Some(ref areas) = manifest.areas {
        if areas.is_empty() || areas.len() > 4 || areas.iter().any(|a| !THEME_AREAS.contains(&a.as_str()))
        {
            return Err("areas".to_string());
        }
    }
    if let Some(ref routes) = manifest.routes {
        if routes.len() > 50 || routes.iter().any(|r| !valid_route_pattern(r)) {
            return Err("routes".to_string());
        }
    }
    if let Some(ref ex) = manifest.exclude_routes {
        if ex.len() > 50 || ex.iter().any(|r| !valid_route_pattern(r)) {
            return Err("excludeRoutes".to_string());
        }
    }
    if let Some(ref entries) = manifest.entries {
        for (area, path) in entries {
            if !THEME_AREAS.contains(&area.as_str()) || !valid_entry_path(path) {
                return Err(format!("entries.{area}"));
            }
        }
    }
    if let Some(ref url) = manifest.url {
        let u = url.trim();
        if !u.is_empty() && !u.starts_with("http://") && !u.starts_with("https://") {
            return Err("url".to_string());
        }
    }
    Ok(manifest)
}

fn normalize_configuration(
    short: &str,
    cfg: Option<ThemeConfiguration>,
) -> Option<ThemeConfiguration> {
    let cfg = cfg?;
    let ty = cfg.r#type.as_deref().unwrap_or("managed");
    if !THEME_CONFIG_TYPES.contains(&ty) {
        return None;
    }
    if ty == "raw" {
        let s = cfg.data.as_ref()?.as_str()?.trim();
        if s.is_empty() {
            return None;
        }
        return Some(ThemeConfiguration {
            r#type: Some("raw".to_string()),
            icon: cfg.icon,
            name: cfg.name,
            data: Some(Value::String(s.to_string())),
        });
    }
    if ty == "redirect" {
        let target = normalize_theme_redirect_path(cfg.data.as_ref(), "/")?;
        return Some(ThemeConfiguration {
            r#type: Some("redirect".to_string()),
            icon: cfg.icon,
            name: cfg.name,
            data: Some(Value::String(target)),
        });
    }
    let arr = cfg
        .data
        .as_ref()
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut valid_fields: Vec<ThemeManagedField> = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let Ok(field) = serde_json::from_value::<ThemeManagedField>(item) else {
            continue;
        };
        if !THEME_MANAGED_FIELD_TYPES.contains(&field.r#type.as_str()) {
            continue;
        }
        if field.r#type == "title" || field.r#type == "textbox" {
            valid_fields.push(ThemeManagedField {
                key: None,
                name: field.name,
                r#type: field.r#type,
                options: None,
                default: None,
                required: None,
                help: field.help,
            });
            continue;
        }
        let Some(ref k) = field.key else { continue };
        if k.is_empty() || !seen.insert(k.clone()) {
            continue;
        }
        if field.r#type == "select" && parse_theme_select_options(field.options.as_deref()).is_empty()
        {
            continue;
        }
        valid_fields.push(field);
    }
    if valid_fields.is_empty() && cfg.data.is_none() {
        return None;
    }
    let mut icon = cfg.icon.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(ref ic) = icon {
        if !ic.starts_with('/')
            && !ic.to_ascii_lowercase().starts_with("http://")
            && !ic.to_ascii_lowercase().starts_with("https://")
            && ic.contains('.')
        {
            if let Some(rel) = normalize_relative_asset_path(ic) {
                icon = Some(format!(
                    "/themes/{}/{rel}",
                    urlencoding::encode(short)
                ));
            }
        }
    }
    Some(ThemeConfiguration {
        r#type: Some("managed".to_string()),
        icon,
        name: cfg.name,
        data: Some(serde_json::to_value(valid_fields).unwrap_or_else(|_| json!([]))),
    })
}

async fn read_theme_directory(dir: &Path, expected_folder: &str) -> Option<InstalledThemeDisk> {
    for &file_name in THEME_MANIFEST_FILES {
        let mp = dir.join(file_name);
        let Ok(meta) = fs::symlink_metadata(&mp).await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let text = fs::read_to_string(&mp).await.ok()?;
        let raw: Value = serde_json::from_str(&text).ok()?;
        let mut manifest = validate_manifest_raw(&raw).ok()?;
        if !manifest.short.eq_ignore_ascii_case(expected_folder) {
            return None;
        }
        let idx_meta = fs::symlink_metadata(dir.join("dist").join("index.html"))
            .await
            .ok()?;
        if !idx_meta.is_file() {
            return None;
        }
        let mut entries = HashMap::new();
        if let Some(ref raw_entries) = manifest.entries {
            for &area in THEME_AREAS {
                if let Some(raw_e) = raw_entries.get(area) {
                    if let Some(rel) = normalize_relative_asset_path(raw_e) {
                        if fs::symlink_metadata(dir.join(&rel))
                            .await
                            .is_ok_and(|m| m.is_file())
                        {
                            entries.insert(area.to_string(), rel);
                        }
                    }
                }
            }
        }
        let dedup_areas: Vec<String> = match manifest.areas.take() {
            Some(list) => {
                let mut seen = HashSet::new();
                list.into_iter().filter(|a| seen.insert(a.clone())).collect()
            }
            None => DEFAULT_THEME_AREAS.iter().map(|s| (*s).to_string()).collect(),
        };
        manifest.areas = Some(dedup_areas);
        manifest.entries = if entries.is_empty() { None } else { Some(entries) };
        manifest.configuration = normalize_configuration(&manifest.short, manifest.configuration.take());
        let dir_meta = fs::symlink_metadata(dir).await.ok()?;
        let mtime = dir_meta
            .modified()
            .ok()
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(Utc::now);
        return Some(InstalledThemeDisk {
            short: manifest.short.clone(),
            dir: dir.to_path_buf(),
            manifest_file: file_name.to_string(),
            manifest,
            updated_at: iso(mtime),
        });
    }
    None
}

pub async fn get_installed_themes_map(
    state: &AppState,
    fresh: bool,
) -> HashMap<String, InstalledThemeDisk> {
    if !fresh {
        if let Some((map, at)) = disk_cache().read().await.as_ref() {
            if at.elapsed() < DISK_CACHE_TTL {
                return map.clone();
            }
        }
    }
    let mut map = HashMap::new();
    let root = &state.config.theme_directory;
    if let Ok(mut rd) = fs::read_dir(root).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if entry.file_type().await.is_ok_and(|ft| ft.is_dir()) {
                if let Some(loaded) = read_theme_directory(&entry.path(), &name).await {
                    map.insert(loaded.short.clone(), loaded);
                }
            }
        }
    }
    *disk_cache().write().await = Some((map.clone(), Instant::now()));
    map
}

fn preview_url_for(item: &InstalledThemeDisk) -> Option<String> {
    let preview = item.manifest.preview.as_deref()?.trim();
    if preview.is_empty() {
        return None;
    }
    let lower = preview.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(preview.to_string());
    }
    if preview.starts_with(&format!("/themes/{}/", item.short)) {
        return Some(preview.to_string());
    }
    let rel = normalize_relative_asset_path(preview)?;
    if !item.dir.join(&rel).exists() {
        return None;
    }
    Some(format!(
        "/themes/{}/{rel}?v={}",
        urlencoding::encode(&item.short),
        urlencoding::encode(&item.updated_at)
    ))
}

fn builtin_theme_dto(active: bool, assigned_areas: Vec<String>) -> Value {
    json!({
        "short": DEFAULT_THEME_SHORT,
        "builtin": true,
        "active": active,
        "assignedAreas": assigned_areas,
        "manifestFile": null,
        "name": { "zh-CN": "PaleDove 默认主题", "en": "PaleDove Default Theme" },
        "description": {
            "zh-CN": "系统内置的默认响应式界面，完整包含公开商城、交易市场、用户控制台与管理后台。",
            "en": "Built-in responsive interface covering storefront, marketplace, user console, and admin panel.",
        },
        "version": "builtin",
        "author": "PaleDove",
        "url": "",
        "previewUrl": null,
        "areas": ["public", "auth", "console", "admin"],
        "routes": [],
        "excludeRoutes": [],
        "entries": {},
        "configuration": null,
        "updatedAt": null,
    })
}

fn to_theme_item_dto(
    item: &InstalledThemeDisk,
    active_short: &str,
    assigned_areas: Vec<String>,
) -> Value {
    let m = &item.manifest;
    let is_active = item.short == active_short || !assigned_areas.is_empty();
    json!({
        "short": item.short,
        "builtin": false,
        "active": is_active,
        "assignedAreas": assigned_areas,
        "manifestFile": item.manifest_file,
        "name": m.name,
        "description": m.description.clone().unwrap_or_else(|| json!("")),
        "version": m.version.as_deref().unwrap_or(""),
        "author": m.author.clone().unwrap_or_else(|| json!("")),
        "url": m.url.as_deref().unwrap_or(""),
        "previewUrl": preview_url_for(item),
        "areas": m.areas.clone().unwrap_or_else(|| DEFAULT_THEME_AREAS.iter().map(|s| (*s).to_string()).collect()),
        "routes": m.routes.clone().unwrap_or_default(),
        "excludeRoutes": m.exclude_routes.clone().unwrap_or_default(),
        "entries": m.entries.clone().unwrap_or_default(),
        "configuration": m.configuration,
        "updatedAt": item.updated_at,
    })
}

struct ValidResources {
    products: HashSet<i32>,
    plans: HashSet<i32>,
    nodes: HashSet<i32>,
}

async fn query_valid_resource_sets(state: &AppState) -> Result<ValidResources, AppError> {
    let products: HashSet<i32> = state
        .db
        .query_all(r#"SELECT "id" FROM "Product" WHERE "enabled" = true"#, db_params![])
        .await?
        .into_iter()
        .map(|r| r.i32("id"))
        .collect();
    let plans: HashSet<i32> = state
        .db
        .query_all(
            r#"SELECT pl."id" FROM "Plan" pl INNER JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE pl."enabled" = true AND pr."enabled" = true"#,
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| r.i32("id"))
        .collect();
    let nodes: HashSet<i32> = state
        .db
        .query_all(r#"SELECT "id" FROM "Node" WHERE "enabled" = true"#, db_params![])
        .await?
        .into_iter()
        .map(|r| r.i32("id"))
        .collect();
    Ok(ValidResources {
        products,
        plans,
        nodes,
    })
}

fn default_managed_field_value(field: &ThemeManagedField, for_storage: bool) -> Value {
    if is_theme_resource_field(&field.r#type) {
        let ids = parse_theme_resource_ids(field.default.as_ref());
        return if for_storage {
            Value::String(serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_string()))
        } else {
            json!(ids)
        };
    }
    match field.r#type.as_str() {
        "select" => {
            let opts = parse_theme_select_options(field.options.as_deref());
            if let Some(s) = field.default.as_ref().and_then(|v| v.as_str()) {
                if opts.is_empty() || opts.iter().any(|o| o == s) {
                    return Value::String(s.to_string());
                }
            }
            Value::String(opts.into_iter().next().unwrap_or_default())
        }
        "number" => {
            let n = field
                .default
                .as_ref()
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|x| x.is_finite())
                .unwrap_or(0.0);
            json!(n)
        }
        "switch" => Value::Bool(
            field
                .default
                .as_ref()
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        ),
        _ => match field.default.as_ref() {
            Some(Value::String(s)) => Value::String(s.clone()),
            Some(Value::Null) | None => Value::String(String::new()),
            Some(other) => Value::String(other.to_string()),
        },
    }
}

fn merge_theme_managed_values(
    cfg: Option<&ThemeConfiguration>,
    stored: Option<&HashMap<String, Value>>,
    valid: Option<&ValidResources>,
) -> (serde_json::Map<String, Value>, serde_json::Map<String, Value>) {
    let mut values = serde_json::Map::new();
    let mut public_values = serde_json::Map::new();
    let Some(cfg) = cfg else {
        return (values, public_values);
    };
    if cfg.r#type.as_deref().unwrap_or("managed") != "managed" {
        return (values, public_values);
    }
    let fields: Vec<ThemeManagedField> = cfg
        .data
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    for field in &fields {
        let Some(ref key) = field.key else { continue };
        if field.r#type == "title" || field.r#type == "textbox" {
            continue;
        }
        let saved = stored.and_then(|m| m.get(key));
        if is_theme_resource_field(&field.r#type) {
            let raw_ids = if saved.is_some() {
                parse_theme_resource_ids(saved)
            } else {
                parse_theme_resource_ids(field.default.as_ref())
            };
            let filtered: Vec<i32> = match valid {
                Some(vr) => {
                    let set = match field.r#type.as_str() {
                        "products" => &vr.products,
                        "plans" => &vr.plans,
                        _ => &vr.nodes,
                    };
                    raw_ids.into_iter().filter(|id| set.contains(id)).collect()
                }
                None => raw_ids,
            };
            values.insert(
                key.clone(),
                Value::String(serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".to_string())),
            );
            public_values.insert(key.clone(), json!(filtered));
            continue;
        }
        match field.r#type.as_str() {
            "switch" => {
                let val = saved
                    .and_then(|v| v.as_bool())
                    .map(Value::Bool)
                    .unwrap_or_else(|| default_managed_field_value(field, true));
                values.insert(key.clone(), val.clone());
                public_values.insert(key.clone(), val);
            }
            "number" => {
                let parsed = saved
                    .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                    .filter(|n| n.is_finite());
                let val = parsed
                    .map(|n| json!(n))
                    .unwrap_or_else(|| default_managed_field_value(field, true));
                values.insert(key.clone(), val.clone());
                public_values.insert(key.clone(), val);
            }
            "select" => {
                let opts = parse_theme_select_options(field.options.as_deref());
                let saved_str = saved.and_then(|v| v.as_str());
                let val = match saved_str {
                    Some(s) if opts.is_empty() || opts.iter().any(|o| o == s) => {
                        Value::String(s.to_string())
                    }
                    _ => default_managed_field_value(field, true),
                };
                values.insert(key.clone(), val.clone());
                public_values.insert(key.clone(), val);
            }
            _ => {
                let val = match saved {
                    Some(Value::String(s)) => Value::String(s.clone()),
                    Some(Value::Null) | None => default_managed_field_value(field, true),
                    Some(other) => Value::String(other.to_string()),
                };
                values.insert(key.clone(), val.clone());
                public_values.insert(key.clone(), val);
            }
        }
    }
    (values, public_values)
}

async fn load_theme_state(state: &AppState, fresh: bool) -> ThemeStateSettings {
    let raw = state
        .settings
        .get_setting("themes", fresh)
        .await
        .unwrap_or_else(|_| default_setting_json("themes"));
    serde_json::from_value(raw).unwrap_or_default()
}

pub struct ActiveThemeRuntime {
    pub state: ThemeStateSettings,
    pub disk: Option<InstalledThemeDisk>,
    pub installed: HashMap<String, InstalledThemeDisk>,
    pub short: String,
    pub areas: Vec<String>,
    pub area_themes: HashMap<String, String>,
    pub area_rules: HashMap<String, ThemeAreaRouteRule>,
    pub routes: Vec<String>,
    pub exclude_routes: Vec<String>,
}

pub async fn get_active_theme_runtime(state: &AppState) -> ActiveThemeRuntime {
    let ts = load_theme_state(state, false).await;
    let installed = get_installed_themes_map(state, false).await;
    let disk = if ts.active != DEFAULT_THEME_SHORT {
        installed.get(&ts.active).cloned()
    } else {
        None
    };
    let effective_short = disk
        .as_ref()
        .map(|d| d.short.clone())
        .unwrap_or_else(|| DEFAULT_THEME_SHORT.to_string());
    let primary_areas: Vec<String> = match disk.as_ref() {
        Some(d) => ts
            .active_areas_override
            .clone()
            .filter(|v| !v.is_empty())
            .or_else(|| d.manifest.areas.clone())
            .unwrap_or_else(|| DEFAULT_THEME_AREAS.iter().map(|s| (*s).to_string()).collect()),
        None => THEME_AREAS.iter().map(|s| (*s).to_string()).collect(),
    };

    let mut area_themes = HashMap::new();
    let mut area_rules = HashMap::new();
    for &area in THEME_AREAS {
        let target_disk = if let Some(cand) = ts.area_themes.get(area) {
            if !cand.is_empty() && cand != DEFAULT_THEME_SHORT {
                installed.get(cand).cloned()
            } else {
                None
            }
        } else if let Some(ref d) = disk {
            if primary_areas.iter().any(|a| a == area) {
                Some(d.clone())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(td) = target_disk {
            area_themes.insert(area.to_string(), td.short.clone());
            area_rules.insert(
                area.to_string(),
                ThemeAreaRouteRule {
                    theme: td.short.clone(),
                    routes: td.manifest.routes.clone().unwrap_or_default(),
                    exclude_routes: td.manifest.exclude_routes.clone().unwrap_or_default(),
                },
            );
        } else {
            area_themes.insert(area.to_string(), DEFAULT_THEME_SHORT.to_string());
            area_rules.insert(
                area.to_string(),
                ThemeAreaRouteRule {
                    theme: DEFAULT_THEME_SHORT.to_string(),
                    routes: Vec::new(),
                    exclude_routes: Vec::new(),
                },
            );
        }
    }

    let eff_primary: Vec<String> = THEME_AREAS
        .iter()
        .filter(|&&a| area_themes.get(a).map(|s| s.as_str()) == Some(effective_short.as_str()))
        .map(|&a| a.to_string())
        .collect();
    let routes = disk
        .as_ref()
        .and_then(|d| d.manifest.routes.clone())
        .unwrap_or_default();
    let exclude_routes = disk
        .as_ref()
        .and_then(|d| d.manifest.exclude_routes.clone())
        .unwrap_or_default();

    ActiveThemeRuntime {
        state: ts,
        disk,
        installed,
        short: effective_short,
        areas: if eff_primary.is_empty() {
            primary_areas
        } else {
            eff_primary
        },
        area_themes,
        area_rules,
        routes,
        exclude_routes,
    }
}

pub fn resolve_theme_area_entry_path(disk: &InstalledThemeDisk, area: &str) -> PathBuf {
    if let Some(rel) = disk.manifest.entries.as_ref().and_then(|e| e.get(area)) {
        let cand = disk.dir.join(rel);
        if cand.exists() {
            return cand;
        }
    }
    disk.dir.join("dist").join("index.html")
}

pub async fn get_public_theme_info(
    state: &AppState,
    short_q: Option<&str>,
    area_q: Option<&str>,
) -> Result<Value, AppError> {
    let rt = get_active_theme_runtime(state).await;
    let mut target_disk = rt.disk.clone();
    if let Some(sq) = short_q.filter(|s| !s.is_empty()) {
        if sq == DEFAULT_THEME_SHORT {
            target_disk = None;
        } else if let Some(d) = rt.installed.get(sq) {
            target_disk = Some(d.clone());
        }
    } else if let Some(aq) = area_q.filter(|s| THEME_AREAS.contains(s)) {
        target_disk = rt
            .area_themes
            .get(aq)
            .filter(|s| s.as_str() != DEFAULT_THEME_SHORT)
            .and_then(|s| rt.installed.get(s).cloned());
    }

    let mut settings_map = serde_json::Map::new();
    if let Some(ref td) = target_disk {
        if let Some(ref cfg) = td.manifest.configuration {
            if cfg.r#type.as_deref().unwrap_or("managed") == "managed" {
                let fields: Vec<ThemeManagedField> = cfg
                    .data
                    .as_ref()
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let needs_res = fields.iter().any(|f| is_theme_resource_field(&f.r#type));
                let valid = if needs_res {
                    Some(query_valid_resource_sets(state).await?)
                } else {
                    None
                };
                settings_map =
                    merge_theme_managed_values(Some(cfg), rt.state.configs.get(&td.short), valid.as_ref())
                        .1;
            }
        }
    }
    let resolved_short = if short_q.is_some() || area_q.is_some() {
        target_disk
            .as_ref()
            .map(|d| d.short.clone())
            .unwrap_or_else(|| DEFAULT_THEME_SHORT.to_string())
    } else {
        rt.short.clone()
    };
    let settings_val = Value::Object(settings_map);
    Ok(json!({
        "theme": resolved_short,
        "areas": rt.areas,
        "areaThemes": rt.area_themes,
        "areaRules": rt.area_rules,
        "routes": target_disk.as_ref().and_then(|d| d.manifest.routes.clone()).unwrap_or(rt.routes),
        "excludeRoutes": target_disk.as_ref().and_then(|d| d.manifest.exclude_routes.clone()).unwrap_or(rt.exclude_routes),
        "settings": settings_val,
        "theme_settings": settings_val,
        "customTitle": rt.state.custom_title,
        "customDescription": rt.state.custom_description,
    }))
}

pub async fn get_admin_themes_overview(state: &AppState) -> Result<Value, AppError> {
    let rt = get_active_theme_runtime(state).await;
    let installed = get_installed_themes_map(state, true).await;
    let products: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT "id", "name" FROM "Product" WHERE "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| json!({ "id": r.i32("id"), "name": r.str("name") }))
        .collect();
    let plans: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT pl."id", pl."name", pr."name" AS "prodName"
               FROM "Plan" pl INNER JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE pl."enabled" = true AND pr."enabled" = true
               ORDER BY pl."sortOrder" ASC, pl."id" ASC"#,
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| json!({ "id": r.i32("id"), "name": r.str("name"), "subtitle": r.str("prodName") }))
        .collect();
    let nodes: Vec<Value> = state
        .db
        .query_all(
            r#"SELECT "id", "name", "region" FROM "Node" WHERE "enabled" = true ORDER BY "sortOrder" ASC, "id" ASC"#,
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| json!({ "id": r.i32("id"), "name": r.str("name"), "subtitle": r.str("region") }))
        .collect();

    let areas_for = |short: &str| -> Vec<String> {
        THEME_AREAS
            .iter()
            .filter(|&&a| rt.area_themes.get(a).map(|s| s.as_str()) == Some(short))
            .map(|&a| a.to_string())
            .collect()
    };
    let default_assigned = areas_for(DEFAULT_THEME_SHORT);
    let mut custom_list: Vec<&InstalledThemeDisk> = installed.values().collect();
    custom_list.sort_by(|a, b| a.short.to_lowercase().cmp(&b.short.to_lowercase()));
    let mut items = vec![builtin_theme_dto(
        rt.short == DEFAULT_THEME_SHORT && default_assigned.len() == THEME_AREAS.len(),
        default_assigned,
    )];
    for item in custom_list {
        items.push(to_theme_item_dto(item, &rt.short, areas_for(&item.short)));
    }
    Ok(json!({
        "active": rt.short,
        "activeAreas": rt.areas,
        "activeAreasOverride": if rt.disk.is_some() { rt.state.active_areas_override } else { None },
        "areaThemes": rt.area_themes,
        "customTitle": rt.state.custom_title,
        "customDescription": rt.state.custom_description,
        "customCss": rt.state.custom_css,
        "customHead": rt.state.custom_head,
        "customBody": rt.state.custom_body,
        "items": items,
        "resources": {
            "products": products,
            "plans": plans,
            "nodes": nodes,
        },
    }))
}

fn normalize_zip_entry_path(raw: &str) -> Result<Option<String>, AppError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(AppError::bad_request(t("theme.invalidZipPath")));
    }
    let norm = raw.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(AppError::bad_request(t("theme.invalidZipPath")));
    }
    let mut trimmed = norm.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    if trimmed.is_empty() || trimmed == "." || trimmed.ends_with('/') {
        return Ok(None);
    }
    if trimmed.len() >= 2 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed.as_bytes()[1] == b':' {
        return Err(AppError::bad_request(t("theme.invalidZipPath")));
    }
    let segs: Vec<&str> = trimmed.split('/').collect();
    if segs.iter().any(|&s| s.is_empty() || s == "." || s == "..") {
        return Err(AppError::bad_request(t("theme.invalidZipPath")));
    }
    if segs[0] == "__MACOSX" || segs.last() == Some(&".DS_Store") {
        return Ok(None);
    }
    Ok(Some(segs.join("/")))
}

fn parse_zip_bytes(buf: &[u8]) -> Result<Vec<(String, Vec<u8>)>, AppError> {
    let reader = Cursor::new(buf);
    let mut archive =
        zip::ZipArchive::new(reader).map_err(|_| AppError::bad_request(t("theme.invalidZip")))?;
    if archive.len() > THEME_MAX_ZIP_ENTRIES {
        return Err(AppError::bad_request(t("theme.zipTooManyFiles")));
    }
    let mut entries = Vec::new();
    let mut total_bytes: usize = 0;
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(|e| {
            let s = e.to_string().to_lowercase();
            if s.contains("password") || s.contains("encrypt") {
                AppError::bad_request(t("theme.encryptedZipUnsupported"))
            } else {
                AppError::bad_request(t("theme.invalidZip"))
            }
        })?;
        if let Some(mode) = file.unix_mode() {
            let ftype = mode & 0o170000;
            if ftype == 0o120000 {
                return Err(AppError::bad_request(t("theme.invalidZipPath")));
            }
            if ftype == 0o040000 {
                continue;
            }
        }
        if file.is_dir() {
            continue;
        }
        let Some(clean_path) = normalize_zip_entry_path(file.name())? else {
            continue;
        };
        let remaining = THEME_MAX_UNCOMPRESSED_BYTES.saturating_sub(total_bytes);
        if file.size() as usize > remaining {
            return Err(AppError::bad_request(t("theme.zipTooLarge")));
        }
        let mut data = Vec::with_capacity(file.size().min(1024 * 1024) as usize);
        let mut limited = file.take((remaining + 1) as u64);
        limited
            .read_to_end(&mut data)
            .map_err(|_| AppError::bad_request(t("theme.invalidZip")))?;
        if data.len() > remaining {
            return Err(AppError::bad_request(t("theme.zipTooLarge")));
        }
        total_bytes += data.len();
        entries.push((clean_path, data));
    }

    // unwrap single root folder if manifest is inside it
    let has_root_manifest = entries
        .iter()
        .any(|(p, _)| !p.contains('/') && THEME_MANIFEST_FILES.contains(&p.as_str()));
    if !has_root_manifest && !entries.is_empty() {
        if let Some(slash) = entries[0].0.find('/') {
            let prefix = &entries[0].0[..=slash];
            if entries
                .iter()
                .all(|(p, _)| p.starts_with(prefix) && p.len() > prefix.len())
            {
                let stripped: Vec<(String, Vec<u8>)> = entries
                    .iter()
                    .map(|(p, d)| (p[prefix.len()..].to_string(), d.clone()))
                    .collect();
                if stripped
                    .iter()
                    .any(|(p, _)| !p.contains('/') && THEME_MANIFEST_FILES.contains(&p.as_str()))
                {
                    return Ok(stripped);
                }
            }
        }
    }
    Ok(entries)
}

pub async fn install_theme_zip(state: &AppState, zip_bytes: &[u8]) -> Result<Value, AppError> {
    if zip_bytes.len() > THEME_MAX_ZIP_BYTES {
        return Err(AppError::bad_request(t("theme.zipTooLarge")));
    }
    let entries = parse_zip_bytes(zip_bytes)?;
    let manifest_entry = THEME_MANIFEST_FILES
        .iter()
        .find_map(|name| entries.iter().find(|(p, _)| p == name))
        .ok_or_else(|| AppError::bad_request(t("theme.manifestMissing")))?;
    let raw_json: Value = serde_json::from_slice(&manifest_entry.1)
        .map_err(|_| AppError::bad_request(t("theme.manifestInvalidJson")))?;
    let manifest = validate_manifest_raw(&raw_json).map_err(|field| {
        AppError::bad_request(crate::i18n::t_vars(
            "theme.manifestInvalidField",
            &[("field", &field)],
        ))
    })?;
    let has_index = entries
        .iter()
        .any(|(p, d)| p == "dist/index.html" && !d.is_empty());
    if !has_index {
        return Err(AppError::bad_request(t("theme.indexMissing")));
    }
    if let Some(ref custom_entries) = manifest.entries {
        for &area in THEME_AREAS {
            if let Some(raw_e) = custom_entries.get(area) {
                let rel = normalize_relative_asset_path(raw_e);
                let ok = rel
                    .as_deref()
                    .is_some_and(|r| entries.iter().any(|(p, d)| p == r && !d.is_empty()));
                if !ok {
                    return Err(AppError::bad_request(crate::i18n::t_vars(
                        "theme.manifestInvalidField",
                        &[("field", &format!("entries.{area}"))],
                    )));
                }
            }
        }
    }
    if let Some(ref preview) = manifest.preview {
        let lower = preview.to_ascii_lowercase();
        if !lower.starts_with("http://")
            && !lower.starts_with("https://")
            && !preview.starts_with("/themes/")
            && normalize_relative_asset_path(preview).is_none()
        {
            return Err(AppError::bad_request(crate::i18n::t_vars(
                "theme.manifestInvalidField",
                &[("field", "preview")],
            )));
        }
    }
    if let Some(ref cfg) = manifest.configuration {
        if cfg.r#type.as_deref() == Some("redirect")
            && normalize_theme_redirect_path(cfg.data.as_ref(), "/").is_none()
        {
            return Err(AppError::bad_request(crate::i18n::t_vars(
                "theme.manifestInvalidField",
                &[("field", "configuration.data")],
            )));
        }
        if cfg.r#type.as_deref() == Some("raw")
            && cfg
                .data
                .as_ref()
                .and_then(|v| v.as_str())
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(AppError::bad_request(crate::i18n::t_vars(
                "theme.manifestInvalidField",
                &[("field", "configuration.data")],
            )));
        }
    }

    let root = &state.config.theme_directory;
    fs::create_dir_all(root).await.map_err(AppError::internal)?;
    let tok = random_token(8);
    let staging = root.join(format!(".staging-{tok}"));
    let mut backup: Option<PathBuf> = None;

    let res: Result<Value, AppError> = async {
        fs::create_dir_all(&staging)
            .await
            .map_err(AppError::internal)?;
        for (rel, data) in &entries {
            let dest = staging.join(rel);
            if !dest.starts_with(&staging) {
                return Err(AppError::bad_request(t("theme.invalidZipPath")));
            }
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .await
                    .map_err(AppError::internal)?;
            }
            fs::write(&dest, data).await.map_err(AppError::internal)?;
        }

        let mut existing_name: Option<String> = None;
        if let Ok(mut rd) = fs::read_dir(root).await {
            while let Ok(Some(ent)) = rd.next_entry().await {
                let name = ent.file_name().to_string_lossy().to_string();
                if !name.starts_with('.')
                    && ent.file_type().await.is_ok_and(|ft| ft.is_dir())
                    && name.eq_ignore_ascii_case(&manifest.short)
                {
                    existing_name = Some(name);
                    break;
                }
            }
        }
        let target_dir = root.join(&manifest.short);
        if let Some(ref ex) = existing_name {
            let b = root.join(format!(".backup-{tok}"));
            fs::rename(root.join(ex), &b)
                .await
                .map_err(AppError::internal)?;
            backup = Some(b);
        }
        fs::rename(&staging, &target_dir)
            .await
            .map_err(AppError::internal)?;
        if let Some(ref b) = backup {
            let _ = fs::remove_dir_all(b).await;
            backup = None;
        }
        invalidate_theme_disk_cache().await;

        let cur = load_theme_state(state, true).await;
        if let Some(ref ex) = existing_name {
            let mut configs = cur.configs.clone();
            let mut next_areas = cur.area_themes.clone();
            let mut area_changed = false;
            for &area in THEME_AREAS {
                if let Some(v) = next_areas.get_mut(area) {
                    if v.eq_ignore_ascii_case(&manifest.short) && v != &manifest.short {
                        *v = manifest.short.clone();
                        area_changed = true;
                    }
                }
            }
            let active_hit = cur.active.eq_ignore_ascii_case(&manifest.short);
            if active_hit || area_changed {
                if ex != &manifest.short
                    && configs.contains_key(ex)
                    && !configs.contains_key(&manifest.short)
                {
                    if let Some(old_cfg) = configs.remove(ex) {
                        configs.insert(manifest.short.clone(), old_cfg);
                    }
                }
                let mut patch = serde_json::Map::new();
                if active_hit {
                    patch.insert("active".to_string(), json!(manifest.short));
                }
                if area_changed {
                    patch.insert("areaThemes".to_string(), json!(next_areas));
                }
                patch.insert("configs".to_string(), json!(configs));
                state
                    .settings
                    .set_setting("themes", Value::Object(patch))
                    .await
                    .map_err(AppError::internal)?;
            }
        }

        let installed = get_installed_themes_map(state, true).await;
        let loaded = installed
            .get(&manifest.short)
            .ok_or_else(|| AppError::bad_request(t("theme.installFailed")))?;
        let rt = get_active_theme_runtime(state).await;
        let assigned: Vec<String> = THEME_AREAS
            .iter()
            .filter(|&&a| rt.area_themes.get(a).map(|s| s.as_str()) == Some(loaded.short.as_str()))
            .map(|&a| a.to_string())
            .collect();
        Ok(to_theme_item_dto(loaded, &rt.short, assigned))
    }
    .await;

    if res.is_err() {
        let _ = fs::remove_dir_all(&staging).await;
        if let Some(ref b) = backup {
            if b.exists() {
                let _ = fs::rename(b, root.join(&manifest.short)).await;
            }
        }
    }
    res
}

pub async fn activate_theme(
    state: &AppState,
    short: &str,
    areas_override: Option<Vec<String>>,
) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("themes", 30_000, || async {
            if short == DEFAULT_THEME_SHORT {
                state
                    .settings
                    .set_setting(
                        "themes",
                        json!({ "active": DEFAULT_THEME_SHORT, "activeAreasOverride": null, "areaThemes": {} }),
                    )
                    .await
                    .map_err(AppError::internal)?;
                return Ok(json!({
                    "active": DEFAULT_THEME_SHORT,
                    "activeAreas": ["public", "auth", "console", "admin"],
                    "activeAreasOverride": null,
                    "areaThemes": { "public": DEFAULT_THEME_SHORT, "auth": DEFAULT_THEME_SHORT, "console": DEFAULT_THEME_SHORT, "admin": DEFAULT_THEME_SHORT },
                }));
            }
            let installed = get_installed_themes_map(state, true).await;
            let disk = installed
                .get(short)
                .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
            let norm_override: Option<Vec<String>> = areas_override.and_then(|v| {
                let mut seen = HashSet::new();
                let list: Vec<String> = v
                    .into_iter()
                    .filter(|a| THEME_AREAS.contains(&a.as_str()) && seen.insert(a.clone()))
                    .collect();
                (!list.is_empty()).then_some(list)
            });
            let effective_areas = norm_override
                .clone()
                .or_else(|| disk.manifest.areas.clone())
                .unwrap_or_else(|| DEFAULT_THEME_AREAS.iter().map(|s| (*s).to_string()).collect());
            state
                .settings
                .set_setting(
                    "themes",
                    json!({
                        "active": disk.short,
                        "activeAreasOverride": norm_override,
                        "areaThemes": {},
                    }),
                )
                .await
                .map_err(AppError::internal)?;
            let mut area_themes = serde_json::Map::new();
            for &a in THEME_AREAS {
                let val = if effective_areas.iter().any(|x| x == a) {
                    disk.short.as_str()
                } else {
                    DEFAULT_THEME_SHORT
                };
                area_themes.insert(a.to_string(), json!(val));
            }
            Ok(json!({
                "active": disk.short,
                "activeAreas": effective_areas,
                "activeAreasOverride": norm_override,
                "areaThemes": Value::Object(area_themes),
            }))
        })
        .await
}

pub async fn save_area_themes(
    state: &AppState,
    input: HashMap<String, String>,
) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("themes", 30_000, || async {
            let rt = get_active_theme_runtime(state).await;
            let installed = get_installed_themes_map(state, true).await;
            let mut next = rt.area_themes.clone();
            for &area in THEME_AREAS {
                let Some(raw) = input.get(area) else { continue };
                let target = raw.trim();
                if target.is_empty() {
                    continue;
                }
                if target == DEFAULT_THEME_SHORT {
                    next.insert(area.to_string(), DEFAULT_THEME_SHORT.to_string());
                    continue;
                }
                let disk = installed
                    .get(target)
                    .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
                next.insert(area.to_string(), disk.short.clone());
            }
            let first_custom = THEME_AREAS
                .iter()
                .filter_map(|&a| next.get(a))
                .find(|s| s.as_str() != DEFAULT_THEME_SHORT)
                .cloned()
                .unwrap_or_else(|| DEFAULT_THEME_SHORT.to_string());
            let all_default = first_custom == DEFAULT_THEME_SHORT;
            state
                .settings
                .set_setting(
                    "themes",
                    json!({
                        "active": first_custom,
                        "activeAreasOverride": null,
                        "areaThemes": if all_default { json!({}) } else { json!(next) },
                    }),
                )
                .await
                .map_err(AppError::internal)?;
            let active_areas: Vec<String> = THEME_AREAS
                .iter()
                .filter(|&&a| next.get(a).map(|s| s.as_str()) == Some(first_custom.as_str()))
                .map(|&a| a.to_string())
                .collect();
            Ok(json!({
                "active": first_custom,
                "activeAreas": if active_areas.is_empty() {
                    THEME_AREAS.iter().map(|s| (*s).to_string()).collect()
                } else {
                    active_areas
                },
                "areaThemes": next,
            }))
        })
        .await
}

pub async fn delete_installed_theme(state: &AppState, short: &str) -> Result<(), AppError> {
    if short.eq_ignore_ascii_case(DEFAULT_THEME_SHORT) {
        return Err(AppError::bad_request(t("theme.cannotDeleteDefault")));
    }
    state
        .kv
        .with_app_lock("themes", 30_000, || async {
            let ts = load_theme_state(state, true).await;
            let rt = get_active_theme_runtime(state).await;
            let installed = get_installed_themes_map(state, true).await;
            let disk = installed
                .get(short)
                .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
            if ts.active == disk.short || rt.area_themes.values().any(|v| v == &disk.short) {
                return Err(AppError::conflict(t("theme.cannotDeleteActive")));
            }
            fs::remove_dir_all(&disk.dir)
                .await
                .map_err(AppError::internal)?;
            invalidate_theme_disk_cache().await;
            if ts.configs.contains_key(&disk.short) {
                let mut next_configs = ts.configs.clone();
                next_configs.remove(&disk.short);
                state
                    .settings
                    .set_setting("themes", json!({ "configs": next_configs }))
                    .await
                    .map_err(AppError::internal)?;
            }
            Ok(())
        })
        .await
}

pub async fn get_admin_theme_settings(state: &AppState, short: &str) -> Result<Value, AppError> {
    if short == DEFAULT_THEME_SHORT {
        return Err(AppError::bad_request(t("theme.noConfiguration")));
    }
    let ts = load_theme_state(state, true).await;
    let installed = get_installed_themes_map(state, true).await;
    let valid = query_valid_resource_sets(state).await?;
    let disk = installed
        .get(short)
        .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
    let cfg = disk.manifest.configuration.as_ref();
    let (values, public_values) =
        merge_theme_managed_values(cfg, ts.configs.get(&disk.short), Some(&valid));
    Ok(json!({
        "short": disk.short,
        "name": disk.manifest.name,
        "configuration": cfg,
        "values": values,
        "publicValues": public_values,
    }))
}

pub async fn save_admin_theme_settings(
    state: &AppState,
    short: &str,
    input: HashMap<String, Value>,
) -> Result<Value, AppError> {
    if short == DEFAULT_THEME_SHORT {
        return Err(AppError::bad_request(t("theme.noConfiguration")));
    }
    let ts = load_theme_state(state, true).await;
    let installed = get_installed_themes_map(state, true).await;
    let valid = query_valid_resource_sets(state).await?;
    let disk = installed
        .get(short)
        .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
    let cfg = disk
        .manifest
        .configuration
        .as_ref()
        .filter(|c| c.r#type.as_deref().unwrap_or("managed") == "managed")
        .ok_or_else(|| AppError::bad_request(t("theme.noConfiguration")))?;
    let fields: Vec<ThemeManagedField> = cfg
        .data
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| AppError::bad_request(t("theme.noConfiguration")))?;

    let prev = ts.configs.get(&disk.short);
    let mut next_stored: HashMap<String, Value> = HashMap::new();
    for field in &fields {
        let Some(ref key) = field.key else { continue };
        if field.r#type == "title" || field.r#type == "textbox" {
            continue;
        }
        let raw_val = input.get(key);
        if is_theme_resource_field(&field.r#type) {
            let set = match field.r#type.as_str() {
                "products" => &valid.products,
                "plans" => &valid.plans,
                _ => &valid.nodes,
            };
            let ids = if raw_val.is_some() {
                parse_theme_resource_ids(raw_val)
            } else {
                parse_theme_resource_ids(prev.and_then(|m| m.get(key)).or(field.default.as_ref()))
            };
            let valid_ids: Vec<i32> = ids.into_iter().filter(|id| set.contains(id)).collect();
            if field.required == Some(true) && valid_ids.is_empty() {
                return Err(AppError::bad_request(crate::i18n::t_vars(
                    "theme.fieldRequired",
                    &[("field", key)],
                )));
            }
            next_stored.insert(
                key.clone(),
                Value::String(serde_json::to_string(&valid_ids).unwrap_or_else(|_| "[]".to_string())),
            );
            continue;
        }
        match field.r#type.as_str() {
            "switch" => {
                let b = raw_val
                    .and_then(|v| v.as_bool())
                    .or_else(|| prev.and_then(|m| m.get(key)).and_then(|v| v.as_bool()))
                    .or_else(|| field.default.as_ref().and_then(|v| v.as_bool()))
                    .unwrap_or(false);
                next_stored.insert(key.clone(), Value::Bool(b));
            }
            "number" => {
                let cand = if let Some(rv) = raw_val {
                    if rv.is_null() {
                        prev.and_then(|m| m.get(key))
                            .or(field.default.as_ref())
                            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
                            .unwrap_or(0.0)
                    } else {
                        rv.as_f64()
                            .or_else(|| rv.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                            .ok_or_else(|| {
                                AppError::bad_request(crate::i18n::t_vars(
                                    "err.invalidField",
                                    &[("field", key)],
                                ))
                            })?
                    }
                } else {
                    prev.and_then(|m| m.get(key))
                        .or(field.default.as_ref())
                        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
                        .unwrap_or(0.0)
                };
                if !cand.is_finite() {
                    return Err(AppError::bad_request(crate::i18n::t_vars(
                        "err.invalidField",
                        &[("field", key)],
                    )));
                }
                next_stored.insert(key.clone(), json!(cand));
            }
            "select" => {
                let opts = parse_theme_select_options(field.options.as_deref());
                let s = raw_val
                    .and_then(|v| v.as_str().map(ToString::to_string))
                    .or_else(|| {
                        prev.and_then(|m| m.get(key))
                            .and_then(|v| v.as_str().map(ToString::to_string))
                    })
                    .unwrap_or_else(|| {
                        default_managed_field_value(field, true)
                            .as_str()
                            .unwrap_or("")
                            .to_string()
                    });
                if !opts.is_empty() && !opts.iter().any(|o| o == &s) {
                    return Err(AppError::bad_request(crate::i18n::t_vars(
                        "err.invalidField",
                        &[("field", key)],
                    )));
                }
                next_stored.insert(key.clone(), Value::String(s));
            }
            _ => {
                let text = match raw_val {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) => String::new(),
                    Some(other) => other.to_string(),
                    None => prev
                        .and_then(|m| m.get(key))
                        .and_then(|v| v.as_str().map(ToString::to_string))
                        .unwrap_or_else(|| {
                            default_managed_field_value(field, true)
                                .as_str()
                                .unwrap_or("")
                                .to_string()
                        }),
                };
                if text.len() > THEME_CUSTOM_HTML_LIMIT {
                    return Err(AppError::bad_request(crate::i18n::t_vars(
                        "err.invalidField",
                        &[("field", key)],
                    )));
                }
                if field.required == Some(true) && text.trim().is_empty() {
                    return Err(AppError::bad_request(crate::i18n::t_vars(
                        "theme.fieldRequired",
                        &[("field", key)],
                    )));
                }
                next_stored.insert(key.clone(), Value::String(text));
            }
        }
    }
    let mut next_configs = ts.configs.clone();
    next_configs.insert(disk.short.clone(), next_stored.clone());
    state
        .settings
        .set_setting("themes", json!({ "configs": next_configs }))
        .await
        .map_err(AppError::internal)?;
    let (values, public_values) =
        merge_theme_managed_values(Some(cfg), Some(&next_stored), Some(&valid));
    Ok(json!({
        "short": disk.short,
        "name": disk.manifest.name,
        "configuration": cfg,
        "values": values,
        "publicValues": public_values,
    }))
}

pub async fn save_theme_custom_html(
    state: &AppState,
    custom_title: String,
    custom_description: String,
    custom_css: String,
    custom_head: String,
    custom_body: String,
) -> Result<Value, AppError> {
    let patch = json!({
        "customTitle": custom_title.trim(),
        "customDescription": custom_description.trim(),
        "customCss": custom_css,
        "customHead": custom_head,
        "customBody": custom_body,
    });
    state
        .settings
        .set_setting("themes", patch.clone())
        .await
        .map_err(AppError::internal)?;
    Ok(patch)
}

pub async fn get_theme_raw_panel_html(state: &AppState, short: &str) -> Result<String, AppError> {
    let installed = get_installed_themes_map(state, false).await;
    let disk = installed
        .get(short)
        .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
    let cfg = disk
        .manifest
        .configuration
        .as_ref()
        .filter(|c| c.r#type.as_deref() == Some("raw"))
        .and_then(|c| c.data.as_ref())
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AppError::not_found(t("theme.noConfiguration")))?;
    Ok(cfg.to_string())
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub async fn render_entry_html(
    state: &AppState,
    file_path: &Path,
    area: Option<&str>,
    theme_short: Option<&str>,
) -> Result<String, AppError> {
    let mut html = fs::read_to_string(file_path)
        .await
        .map_err(AppError::internal)?;
    let site = state.settings.site().await;
    let ts = load_theme_state(state, false).await;

    if area.is_some() || theme_short.is_some() {
        let mut attrs = Vec::new();
        if let Some(a) = area {
            attrs.push(format!(r#"data-pd-area="{}""#, escape_html(a)));
        }
        if let Some(sh) = theme_short {
            attrs.push(format!(r#"data-pd-theme="{}""#, escape_html(sh)));
        }
        let attrs_str = attrs.join(" ");
        static HTML_TAG_RE: OnceLock<Regex> = OnceLock::new();
        static STRIP_AREA_RE: OnceLock<Regex> = OnceLock::new();
        static STRIP_THEME_RE: OnceLock<Regex> = OnceLock::new();
        let html_re = HTML_TAG_RE.get_or_init(|| Regex::new(r"(?i)<html(\b[^>]*)>").unwrap());
        let strip_a = STRIP_AREA_RE
            .get_or_init(|| Regex::new(r#"(?i)\s+data-pd-area="[^"]*""#).unwrap());
        let strip_t = STRIP_THEME_RE
            .get_or_init(|| Regex::new(r#"(?i)\s+data-pd-theme="[^"]*""#).unwrap());
        html = html_re
            .replace(&html, |caps: &regex::Captures| {
                let existing = &caps[1];
                let c1 = strip_a.replace_all(existing, "");
                let c2 = strip_t.replace_all(&c1, "");
                format!("<html{c2} {attrs_str}>")
            })
            .into_owned();
    }

    let eff_title = if !ts.custom_title.is_empty() {
        ts.custom_title.as_str()
    } else {
        site.site_name.as_str()
    };
    if !eff_title.is_empty() {
        static TITLE_RE: OnceLock<Regex> = OnceLock::new();
        let re = TITLE_RE
            .get_or_init(|| Regex::new(r"(?i)<title>\s*(?:PaleDove|\{\{SITE_TITLE\}\})\s*</title>").unwrap());
        let replacement = format!("<title>{}</title>", escape_html(eff_title));
        html = re
            .replace(&html, regex::NoExpand(replacement.as_str()))
            .into_owned();
    }

    if !ts.custom_description.is_empty() {
        static DESC_RE: OnceLock<Regex> = OnceLock::new();
        static HEAD_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
        let desc_re = DESC_RE.get_or_init(|| {
            Regex::new(r#"(?i)<meta\s+name=["']description["']\s+content=["'][^"']*["']\s*/?>"#)
                .unwrap()
        });
        let head_re = HEAD_CLOSE_RE.get_or_init(|| Regex::new(r"(?i)</head>").unwrap());
        let meta = format!(
            r#"<meta name="description" content="{}" />"#,
            escape_html(&ts.custom_description)
        );
        if desc_re.is_match(&html) {
            html = desc_re
                .replace(&html, regex::NoExpand(meta.as_str()))
                .into_owned();
        } else {
            let rep = format!("{meta}\n</head>");
            html = head_re
                .replace(&html, regex::NoExpand(rep.as_str()))
                .into_owned();
        }
    }

    let css = ts.custom_css.trim();
    if !css.is_empty() {
        static STYLE_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
        static HEAD_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
        let sc = STYLE_CLOSE_RE.get_or_init(|| Regex::new(r"(?i)</style").unwrap());
        let safe_css = sc.replace_all(css, regex::NoExpand("<\\/style"));
        let head_re = HEAD_CLOSE_RE.get_or_init(|| Regex::new(r"(?i)</head>").unwrap());
        let rep = format!("<style id=\"pd-custom-css\">\n{safe_css}\n</style>\n</head>");
        html = head_re
            .replace(&html, regex::NoExpand(rep.as_str()))
            .into_owned();
    }

    if !ts.custom_head.is_empty() {
        static HEAD_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
        let head_re = HEAD_CLOSE_RE.get_or_init(|| Regex::new(r"(?i)</head>").unwrap());
        let rep = format!("{}\n</head>", ts.custom_head);
        html = head_re
            .replace(&html, regex::NoExpand(rep.as_str()))
            .into_owned();
    }

    if !ts.custom_body.is_empty() {
        let lower = html.to_ascii_lowercase();
        if let Some(pos) = lower.rfind("</body>") {
            let mut next = String::with_capacity(html.len() + ts.custom_body.len() + 2);
            next.push_str(&html[..pos]);
            next.push_str(&ts.custom_body);
            next.push('\n');
            next.push_str(&html[pos..]);
            html = next;
        }
    }

    Ok(html)
}

pub struct ResolvedStaticAsset {
    pub rel_path: String,
    pub file_path: PathBuf,
    pub mime_type: &'static str,
    pub immutable: bool,
}

pub async fn resolve_safe_static_file(
    root_dir: &Path,
    url_sub_path: &str,
) -> Option<ResolvedStaticAsset> {
    let decoded = urlencoding::decode(url_sub_path).ok()?;
    let rel = normalize_relative_asset_path(&decoded)?;
    if rel.split('/').any(|s| s.starts_with('.')) {
        return None;
    }
    let full = root_dir.join(&rel);
    if !full.starts_with(root_dir) {
        return None;
    }
    let meta = fs::symlink_metadata(&full).await.ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let ext = full
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| format!(".{}", s.to_ascii_lowercase()))
        .unwrap_or_default();
    let mime_type = mime_by_ext(&ext);
    static HASH_RE: OnceLock<Regex> = OnceLock::new();
    let hash_re = HASH_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\.[a-f0-9]{6,}\.[a-z0-9]+$|-[A-Za-z0-9_-]{8}\.[a-z0-9]+$)").unwrap()
    });
    let with_slash = format!("/{rel}");
    let immutable = (with_slash.contains("/static/") || with_slash.contains("/assets/"))
        && hash_re.is_match(&rel);
    Some(ResolvedStaticAsset {
        rel_path: rel,
        file_path: full,
        mime_type,
        immutable,
    })
}

pub async fn resolve_theme_static_root(
    state: &AppState,
    short: &str,
) -> Option<InstalledThemeDisk> {
    let map = get_installed_themes_map(state, false).await;
    if let Some(exact) = map.get(short) {
        return Some(exact.clone());
    }
    map.values()
        .find(|item| item.short.eq_ignore_ascii_case(short))
        .cloned()
}
