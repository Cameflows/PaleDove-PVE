use std::collections::HashMap;
use std::sync::OnceLock;

use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::themes::{
    activate_theme, delete_installed_theme, get_admin_theme_settings, get_admin_themes_overview,
    get_public_theme_info, get_theme_raw_panel_html, inspect_theme_zip, install_theme_zip, save_admin_theme_settings,
    save_area_themes, save_theme_custom_html, DEFAULT_THEME_SHORT, THEME_AREAS,
    get_active_theme_runtime, render_with_settings, resolve_theme_area_entry_path, save_appearance,
    BuiltinAppearance, THEME_CUSTOM_HTML_LIMIT, THEME_MAX_ZIP_BYTES,
};
use crate::state::AppState;

fn is_valid_theme_short(s: &str) -> bool {
    if s == DEFAULT_THEME_SHORT {
        return true;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap())
        .is_match(s)
}

fn is_valid_custom_short(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap())
        .is_match(s)
}

// ───────── Public Theme Route ─────────

#[derive(Deserialize)]
struct PublicThemeQuery {
    short: Option<String>,
    area: Option<String>,
    template: Option<bool>,
}

async fn get_public_theme(
    State(st): State<AppState>,
    Query(q): Query<PublicThemeQuery>,
) -> Result<Json<Value>, AppError> {
    let short = q.short.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(s) = short {
        if !is_valid_theme_short(s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let area = q.area.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(a) = area {
        if !THEME_AREAS.contains(&a) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let info = get_public_theme_info(&st, short, area).await?;
    let mut result = json!({
        "theme": info["theme"],
        "areas": info["areas"],
        "areaThemes": info["areaThemes"],
        "areaRules": info["areaRules"],
        "routes": info["routes"],
        "excludeRoutes": info["excludeRoutes"],
        "settings": info["settings"],
        "theme_settings": info["theme_settings"],
    });
    if q.template == Some(true) {
        result["template"] = info["template"].clone();
    }
    Ok(Json(result))
}

pub fn public_router() -> Router<AppState> {
    Router::new().route("/api/public/theme", get(get_public_theme))
}

// ───────── Admin Theme Routes ─────────

async fn get_themes(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(get_admin_themes_overview(&st).await?))
}

#[derive(Deserialize)]
struct InstallQuery {
    expected: Option<String>,
}

async fn upload_theme(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Query(q): Query<InstallQuery>,
    multipart: Multipart,
) -> Result<Json<Value>, AppError> {
    let (file_name, bytes) = read_zip(multipart).await?;
    let item = install_theme_zip(&st, bytes, q.expected.as_deref()).await?;
    log_activity(
        &st, Some(&ctx.0.ip), Some(admin.id), "admin.theme_upload",
        Some(&json!({
            "short": item["short"], "version": item["version"], "fileName": file_name,
        }).to_string()),
    ).await;
    Ok(Json(item))
}

async fn inspect_theme(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    multipart: Multipart,
) -> Result<Json<Value>, AppError> {
    let (_, bytes) = read_zip(multipart).await?;
    Ok(Json(inspect_theme_zip(&st, bytes).await?))
}

async fn read_zip(mut multipart: Multipart) -> Result<(String, Vec<u8>), AppError> {
    let mut file_name = "theme.zip".to_string();
    let mut buffer: Option<Vec<u8>> = None;
    let mut part_count = 0usize;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| AppError::bad_request(t("theme.fileRequired")))?
    {
        part_count += 1;
        if part_count > 6 {
            return Err(AppError::bad_request(t("theme.fileRequired")));
        }
        let Some(raw_name) = field.file_name().map(ToString::to_string) else {
            continue;
        };
        if raw_name.is_empty() {
            continue;
        }
        let cleaned: String = raw_name
            .chars()
            .map(|c| {
                if c == '\\' || c == '/' || (c as u32) < 0x20 || c as u32 == 0x7f {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let truncated: String = if cleaned.len() > 128 {
            cleaned.chars().rev().take(128).collect::<Vec<_>>().into_iter().rev().collect()
        } else {
            cleaned
        };
        file_name = truncated;
        if !file_name.to_ascii_lowercase().ends_with(".zip") {
            return Err(AppError::bad_request(t("theme.mustBeZip")));
        }
        let mut data = Vec::new();
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| AppError::bad_request(t("theme.zipTooLarge")))?
        {
            if data.len() + chunk.len() > THEME_MAX_ZIP_BYTES {
                return Err(AppError::bad_request(t("theme.zipTooLarge")));
            }
            data.extend_from_slice(&chunk);
        }
        buffer = Some(data);
        break;
    }

    let buf = buffer
        .filter(|b| !b.is_empty())
        .ok_or_else(|| AppError::bad_request(t("theme.fileRequired")))?;
    Ok((file_name, buf))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivateThemeBody {
    short: String,
    areas_override: Option<Vec<String>>,
}

async fn put_active_theme(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<ActivateThemeBody>,
) -> Result<Json<Value>, AppError> {
    let short = body.short.trim();
    if !is_valid_theme_short(short) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if let Some(ref areas) = body.areas_override {
        if areas.is_empty()
            || areas.len() > 4
            || areas.iter().any(|a| !THEME_AREAS.contains(&a.as_str()))
        {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let result = activate_theme(&st, short, body.areas_override).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.theme_activate",
        Some(&result.to_string()),
    )
    .await;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AreaThemesBody {
    area_themes: HashMap<String, String>,
}

async fn put_area_themes(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<AreaThemesBody>,
) -> Result<Json<Value>, AppError> {
    for (k, v) in &body.area_themes {
        if !THEME_AREAS.contains(&k.as_str()) || !is_valid_theme_short(v.trim()) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let result = save_area_themes(&st, body.area_themes).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.theme_areas",
        Some(&result["areaThemes"].to_string()),
    )
    .await;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomHtmlBody {
    #[serde(default)]
    custom_title: String,
    #[serde(default)]
    custom_description: String,
    #[serde(default)]
    custom_css: String,
    #[serde(default)]
    custom_head: String,
    #[serde(default)]
    custom_body: String,
}

async fn put_custom_html(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<CustomHtmlBody>,
) -> Result<Json<Value>, AppError> {
    let title = body.custom_title.trim().to_string();
    let desc = body.custom_description.trim().to_string();
    if title.chars().count() > 120
        || desc.chars().count() > 500
        || body.custom_css.len() > THEME_CUSTOM_HTML_LIMIT
        || body.custom_head.len() > THEME_CUSTOM_HTML_LIMIT
        || body.custom_body.len() > THEME_CUSTOM_HTML_LIMIT
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let saved = save_theme_custom_html(
        &st,
        title,
        desc,
        body.custom_css,
        body.custom_head,
        body.custom_body,
    )
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.theme_custom",
        Some(
            &json!({
                "customTitle": saved["customTitle"],
                "hasCss": !saved["customCss"].as_str().unwrap_or("").is_empty(),
                "hasHead": !saved["customHead"].as_str().unwrap_or("").is_empty(),
                "hasBody": !saved["customBody"].as_str().unwrap_or("").is_empty(),
            })
            .to_string(),
        ),
    )
    .await;
    Ok(Json(saved))
}

async fn get_theme_settings(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(short): Path<String>,
) -> Result<Json<Value>, AppError> {
    if !is_valid_theme_short(short.trim()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Json(get_admin_theme_settings(&st, short.trim()).await?))
}

async fn save_settings_inner(
    st: &AppState,
    ctx: &ReqCtx,
    admin_id: i32,
    short: &str,
    body: Option<Json<HashMap<String, Value>>>,
) -> Result<Json<Value>, AppError> {
    let Json(input) = body.ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let saved = save_admin_theme_settings(st, short, input).await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(admin_id),
        "admin.theme_settings",
        Some(&json!({ "short": saved["short"] }).to_string()),
    )
    .await;
    Ok(Json(saved))
}

async fn save_theme_settings_by_path(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(short): Path<String>,
    body: Option<Json<HashMap<String, Value>>>,
) -> Result<Json<Value>, AppError> {
    let s = short.trim();
    if !is_valid_theme_short(s) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    save_settings_inner(&st, &ctx, admin.id, s, body).await
}

#[derive(Deserialize)]
struct ThemeSettingsQuery {
    theme: String,
}

async fn save_theme_settings_by_query(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Query(q): Query<ThemeSettingsQuery>,
    body: Option<Json<HashMap<String, Value>>>,
) -> Result<Json<Value>, AppError> {
    let s = q.theme.trim();
    if !is_valid_custom_short(s) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    save_settings_inner(&st, &ctx, admin.id, s, body).await
}

async fn get_theme_raw(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(short): Path<String>,
) -> Result<Response, AppError> {
    let s = short.trim();
    if !is_valid_theme_short(s) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let html = get_theme_raw_panel_html(&st, s).await?;
    Ok(theme_frame(html))
}

#[derive(Deserialize)]
struct PreviewQuery {
    area: String,
}

async fn preview_theme(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(short): Path<String>,
    Query(q): Query<PreviewQuery>,
) -> Result<Response, AppError> {
    let area = q.area.as_str();
    let path = match area {
        "public" => "/",
        "auth" => "/login",
        "console" => "/console/dashboard",
        "admin" => "/admin",
        _ => return Err(AppError::bad_request(t("err.badRequest"))),
    };
    let rt = get_active_theme_runtime(&st).await;
    let disk = rt.installed.get(&short).ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
    let entry = resolve_theme_area_entry_path(disk, area).await
        .ok_or_else(|| AppError::not_found(t("theme.notFound")))?;
    let mut html = render_with_settings(&st, &entry, Some(area), Some(&short), &rt.state).await?;
    // Preview runs on a route which may still belong to another theme.
    // Scope the bundle URLs so the browser never fetches that theme's assets.
    static BUNDLES: OnceLock<Regex> = OnceLock::new();
    let bundles = BUNDLES.get_or_init(|| Regex::new(
        r#"(?i)(<(?:script|link|img|source|video|audio)\b[^>]*?\s(?:href|src|poster)\s*=\s*["'])(?:/|\./)?((?:assets|static)/[^"']+)"#
    ).unwrap());
    html = bundles.replace_all(&html, |caps: &regex::Captures| {
        format!("{}/themes/{short}/dist/{}", &caps[1], &caps[2])
    }).into_owned();
    // Map only this document to the real SPA path, without changing any cookies or assignments.
    let init = format!(r#"<script>history.replaceState(null,"","{path}");document.documentElement.dataset.pdPreview="1"</script>"#);
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head = HEAD.get_or_init(|| Regex::new(r"(?i)<head\b[^>]*>").unwrap());
    let at = head.find(&html).map(|m| m.end()).unwrap_or(0);
    html.insert_str(at, &init);
    Ok(theme_frame(html))
}

async fn put_appearance(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<BuiltinAppearance>,
) -> Result<Json<Value>, AppError> {
    let result = save_appearance(&st, body).await?;
    log_activity(&st, Some(&ctx.0.ip), Some(admin.id), "admin.theme_appearance", None).await;
    Ok(Json(result))
}

fn theme_frame(html: String) -> Response {
    let mut res = html.into_response();
    let h = res.headers_mut();
    h.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    h.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'self'"),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    res
}

async fn delete_theme(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(short): Path<String>,
) -> Result<Json<Value>, AppError> {
    let s = short.trim();
    if !is_valid_theme_short(s) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    delete_installed_theme(&st, s).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.theme_delete",
        Some(&json!({ "short": s }).to_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    let upload_route = Router::new()
        .route("/api/admin/themes/upload", post(upload_theme))
        .route("/api/admin/themes/inspect", post(inspect_theme))
        .layer(DefaultBodyLimit::max(55 * 1024 * 1024));

    Router::new()
        .route("/api/admin/themes", get(get_themes))
        .merge(upload_route)
        .route("/api/admin/themes/active", put(put_active_theme))
        .route("/api/admin/themes/areas", put(put_area_themes))
        .route("/api/admin/themes/custom", put(put_custom_html))
        .route("/api/admin/themes/appearance", put(put_appearance))
        .route("/api/admin/themes/{short}/preview", get(preview_theme))
        .route(
            "/api/admin/themes/{short}/settings",
            get(get_theme_settings)
                .put(save_theme_settings_by_path)
                .post(save_theme_settings_by_path),
        )
        .route("/api/admin/theme/settings", post(save_theme_settings_by_query))
        .route("/api/admin/themes/{short}/raw", get(get_theme_raw))
        .route("/api/admin/themes/{short}", delete(delete_theme))
}
