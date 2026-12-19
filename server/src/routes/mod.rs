pub mod admin;
pub mod agent;
pub mod auth;
pub mod documents;
pub mod instances;
pub mod invoices;
pub mod market;
pub mod night_market;
pub mod oauth;
pub mod passkeys;
pub mod password_reset;
pub mod payments;
pub mod realname;
pub mod settings_operations;
pub mod ssh_keys;
pub mod store;
pub mod tickets;
pub mod tokens;
pub mod vpcs;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;

use axum::extract::{Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, LOCATION, REFERER,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware as axum_mw;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::fs;

use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{
    append_set_cookie, build_cookie, security_headers_middleware,
    session_and_maintenance_middleware, ReqCtx,
};
use crate::services::agent::ping::product_ping;
use crate::services::billing::sale_nodes;
use crate::services::popups::public_popups;
use crate::services::themes::{
    classify_theme_area, get_active_theme_runtime, get_public_theme_info, render_with_settings, ThemeStateSettings,
    resolve_safe_static_file, resolve_theme_area_entry_path, resolve_theme_for_path,
    resolve_theme_static_root, DEFAULT_THEME_SHORT, THEME_BUILTIN_COOKIE,
};
use crate::state::AppState;

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "time": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }))
}

async fn get_public_config(
    State(st): State<AppState>,
    ctx: ReqCtx,
) -> Result<Json<Value>, AppError> {
    let user_email = ctx.0.user.as_ref().map(|u| u.email.as_str());
    let mut base = auth::build_base_public_config(&st, user_email).await;
    let theme_info = get_public_theme_info(&st, None, None).await?;
    let popups = public_popups(&st).await?;

    if let Some(obj) = base.as_object_mut() {
        obj.insert("theme".into(), theme_info["theme"].clone());
        obj.insert("themeAreas".into(), theme_info["areas"].clone());
        obj.insert("areaThemes".into(), theme_info["areaThemes"].clone());
        obj.insert("areaRules".into(), theme_info["areaRules"].clone());
        obj.insert("themeRoutes".into(), theme_info["routes"].clone());
        obj.insert("themeExcludeRoutes".into(), theme_info["excludeRoutes"].clone());
        obj.insert("themeSettings".into(), theme_info["settings"].clone());
        obj.insert("theme_settings".into(), theme_info["theme_settings"].clone());
        obj.insert("appearanceCss".into(), theme_info["appearanceCss"].clone());
        obj.insert("customTitle".into(), theme_info["customTitle"].clone());
        obj.insert("customDescription".into(), theme_info["customDescription"].clone());
        obj.insert("popups".into(), popups);
    }
    Ok(Json(base))
}

async fn get_public_plans(State(st): State<AppState>) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(store::list_sale_plans(&st).await?))
}

async fn get_public_products(State(st): State<AppState>) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(store::list_sale_products(&st).await?))
}

async fn get_public_images(State(st): State<AppState>) -> Result<Json<Vec<Value>>, AppError> {
    Ok(Json(store::list_enabled_images(&st).await?))
}

#[derive(Deserialize)]
struct RegionQuery {
    region: String,
}

async fn get_public_product_nodes(
    State(st): State<AppState>,
    Path(id): Path<i32>,
    Query(q): Query<RegionQuery>,
) -> Result<Json<Value>, AppError> {
    let region = q.region.trim();
    if id <= 0 || region.is_empty() || region.chars().count() > 64 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let nodes = sale_nodes(&st, id, region).await?;
    Ok(Json(json!({ "nodes": nodes })))
}

#[derive(Deserialize)]
struct OptRegionQuery {
    region: Option<String>,
}

async fn get_public_product_ping(
    State(st): State<AppState>,
    Path(id): Path<i32>,
    Query(q): Query<OptRegionQuery>,
) -> Result<Json<Value>, AppError> {
    let region = q.region.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if id <= 0 || region.is_some_and(|r| r.chars().count() > 64) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Json(product_ping(&st, id, region).await?))
}

// ───────── Theme Static Assets & Builtin Emergency Bypass ─────────

fn plain_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))],
        "Not Found",
    )
        .into_response()
}

fn json_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "NOT_FOUND", "message": t("err.routeNotFound") })),
    )
        .into_response()
}

async fn serve_theme_static(
    State(st): State<AppState>,
    Path((short, sub_path)): Path<(String, String)>,
) -> Response {
    let Some(disk) = resolve_theme_static_root(&st, &short).await else {
        return plain_not_found();
    };
    let Some(hit) = resolve_safe_static_file(&disk.dir, &sub_path).await else {
        return plain_not_found();
    };
    let Ok(bytes) = fs::read(&hit.file_path).await else {
        return plain_not_found();
    };
    let mut res = bytes.into_response();
    let h = res.headers_mut();
    h.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    h.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'self'"),
    );
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(if hit.immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    if let Ok(ct) = HeaderValue::from_str(hit.mime_type) {
        h.insert(CONTENT_TYPE, ct);
    }
    res
}

fn builtin_redirect_response(st: &AppState, raw_rest: &str) -> Response {
    let trimmed = raw_rest.trim_start_matches('/');
    let unsafe_rest = trimmed.contains('\\')
        || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f);
    let mut target = if trimmed.is_empty() || unsafe_rest {
        "/admin/themes".to_string()
    } else {
        format!("/{trimmed}")
    };
    while target.contains("//") {
        target = target.replace("//", "/");
    }
    let location = if target.starts_with("//") || !target.starts_with('/') {
        "/admin/themes"
    } else {
        &target
    };
    let mut headers = HeaderMap::new();
    append_set_cookie(
        &mut headers,
        build_cookie(
            THEME_BUILTIN_COOKIE,
            "1",
            "/",
            Some(3600),
            false,
            st.config.cookie_secure,
            "Lax",
        ),
    );
    if let Ok(loc) = HeaderValue::from_str(location) {
        headers.insert(LOCATION, loc);
    }
    (StatusCode::FOUND, headers).into_response()
}

async fn enter_builtin_root(State(st): State<AppState>) -> Response {
    builtin_redirect_response(&st, "")
}

async fn enter_builtin_rest(
    State(st): State<AppState>,
    Path(rest): Path<String>,
) -> Response {
    builtin_redirect_response(&st, &rest)
}

async fn spa_and_theme_fallback(
    State(st): State<AppState>,
    ctx: ReqCtx,
    method: Method,
    uri: Uri,
    req_headers: HeaderMap,
) -> Response {
    let pathname = uri.path();
    let search = uri.query().unwrap_or("");

    if pathname == "/api"
        || pathname.starts_with("/api/")
        || (method != Method::GET && method != Method::HEAD)
    {
        return json_not_found();
    }
    if pathname == "/themes" || pathname.starts_with("/themes/") {
        return plain_not_found();
    }

    let mut extra_headers = HeaderMap::new();
    let mut builtin_bypass = ctx.0.cookie(THEME_BUILTIN_COOKIE) == Some("1");
    if search.contains("__builtin=") {
        for (k, v) in url::form_urlencoded::parse(search.as_bytes()) {
            if k == "__builtin" {
                if v == "1" {
                    builtin_bypass = true;
                    append_set_cookie(
                        &mut extra_headers,
                        build_cookie(
                            THEME_BUILTIN_COOKIE,
                            "1",
                            "/",
                            Some(3600),
                            false,
                            st.config.cookie_secure,
                            "Lax",
                        ),
                    );
                } else if v == "0" {
                    builtin_bypass = false;
                    append_set_cookie(
                        &mut extra_headers,
                        build_cookie(
                            THEME_BUILTIN_COOKIE,
                            "",
                            "/",
                            Some(0),
                            false,
                            st.config.cookie_secure,
                            "Lax",
                        ),
                    );
                }
                break;
            }
        }
    }

    let runtime = get_active_theme_runtime(&st).await;
    let web_dist = st.config.web_dist.as_deref();
    let builtin_ready = web_dist.is_some_and(|d| d.join("index.html").is_file());
    let area = classify_theme_area(pathname);

    let mut active_theme_dists: Vec<PathBuf> = Vec::new();
    let mut seen_dist: HashSet<PathBuf> = HashSet::new();
    let mut push_theme_dist = |short: &str| {
        if short == DEFAULT_THEME_SHORT {
            return;
        }
        if let Some(disk) = runtime.installed.get(short) {
            let dist_dir = disk.dir.join("dist");
            if seen_dist.insert(dist_dir.clone()) {
                active_theme_dists.push(dist_dir);
            }
        }
    };
    if !builtin_bypass {
        push_theme_dist(&runtime.short);
        for s in runtime.area_themes.values() {
            push_theme_dist(s);
        }
    }

    static EXT_RE: OnceLock<Regex> = OnceLock::new();
    let has_ext = EXT_RE
        .get_or_init(|| Regex::new(r"(?i)\.[a-z0-9]+$").unwrap())
        .is_match(pathname);

    if has_ext && !pathname.eq_ignore_ascii_case("/index.html") {
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut add_root = |dir: Option<PathBuf>| {
            if let Some(d) = dir {
                if !roots.contains(&d) {
                    roots.push(d);
                }
            }
        };
        let referer = req_headers.get(REFERER).and_then(|v| v.to_str().ok());
        if !builtin_bypass {
            if let Some(ref_url) = referer.and_then(|r| url::Url::parse(r).ok()) {
                let ref_short = resolve_theme_for_path(ref_url.path(), &runtime.area_rules);
                if ref_short != DEFAULT_THEME_SHORT {
                    if let Some(ref_disk) = runtime.installed.get(&ref_short) {
                        add_root(Some(ref_disk.dir.join("dist")));
                    }
                    for d in &active_theme_dists {
                        add_root(Some(d.clone()));
                    }
                    if builtin_ready {
                        add_root(web_dist.map(PathBuf::from));
                    }
                } else {
                    if builtin_ready {
                        add_root(web_dist.map(PathBuf::from));
                    }
                    for d in &active_theme_dists {
                        add_root(Some(d.clone()));
                    }
                }
            } else {
                for d in &active_theme_dists {
                    add_root(Some(d.clone()));
                }
                if builtin_ready {
                    add_root(web_dist.map(PathBuf::from));
                }
            }
        } else {
            for d in &active_theme_dists {
                add_root(Some(d.clone()));
            }
            if builtin_ready {
                add_root(web_dist.map(PathBuf::from));
            }
        }

        for root_dir in roots {
            if let Some(hit) = resolve_safe_static_file(&root_dir, pathname).await {
                if let Ok(bytes) = fs::read(&hit.file_path).await {
                    let mut res = if method == Method::HEAD {
                        StatusCode::OK.into_response()
                    } else {
                        bytes.into_response()
                    };
                    let h = res.headers_mut();
                    for (k, v) in extra_headers {
                        if let Some(name) = k {
                            h.append(name, v);
                        }
                    }
                    h.insert(
                        CACHE_CONTROL,
                        HeaderValue::from_static(if hit.immutable {
                            "public, max-age=31536000, immutable"
                        } else {
                            "no-cache"
                        }),
                    );
                    h.append(axum::http::header::VARY, HeaderValue::from_static("Referer, Cookie"));
                    if let Ok(ct) = HeaderValue::from_str(hit.mime_type) {
                        h.insert(CONTENT_TYPE, ct);
                    }
                    return res;
                }
            }
        }
        return plain_not_found();
    }

    let target_short = if !builtin_bypass {
        resolve_theme_for_path(pathname, &runtime.area_rules)
    } else {
        DEFAULT_THEME_SHORT.to_string()
    };
    let target_disk = if target_short != DEFAULT_THEME_SHORT {
        runtime.installed.get(&target_short)
    } else {
        None
    };

    let mut html_res = None;
    if let Some(disk) = target_disk {
        if let Some(entry) = resolve_theme_area_entry_path(disk, area).await {
            html_res = render_with_settings(&st, &entry, Some(area), Some(&disk.short), &runtime.state).await.ok();
        }
    }
    if html_res.is_none() && builtin_ready {
        let entry = web_dist.unwrap().join("index.html");
        let clean = ThemeStateSettings::default();
        let settings = if builtin_bypass { &clean } else { &runtime.state };
        html_res = render_with_settings(&st, &entry, Some(area), Some(DEFAULT_THEME_SHORT), settings).await.ok();
        if target_disk.is_some() {
            if let Some(html) = html_res.as_mut() {
                *html = html.replacen("<html", "<html data-pd-fallback=\"1\"", 1);
            }
        }
    }

    match html_res {
        Some(html) => {
            let mut res = if method == Method::HEAD {
                StatusCode::OK.into_response()
            } else {
                html.into_response()
            };
            let h = res.headers_mut();
            for (k, v) in extra_headers {
                if let Some(name) = k {
                    h.append(name, v);
                }
            }
            h.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
            h.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            res
        }
        None => json_not_found(),
    }
}

pub fn build_router(state: AppState) -> Router {
    let api: Router<()> = Router::new()
        .route("/api/health", get(health))
        .route("/api/public/config", get(get_public_config))
        .route("/api/public/plans", get(get_public_plans))
        .route("/api/public/products", get(get_public_products))
        .route("/api/public/images", get(get_public_images))
        .route("/api/public/products/{id}/nodes", get(get_public_product_nodes))
        .route("/api/public/products/{id}/ping", get(get_public_product_ping))
        .merge(admin::themes::public_router())
        .merge(auth::router())
        .merge(password_reset::router())
        .merge(settings_operations::router())
        .merge(documents::router())
        .merge(oauth::router())
        .merge(passkeys::router())
        .merge(tokens::router())
        .merge(ssh_keys::router())
        .merge(realname::router())
        .merge(vpcs::router())
        .merge(store::router())
        .merge(instances::router())
        .merge(invoices::router())
        .merge(payments::router())
        .merge(market::router())
        .merge(night_market::router())
        .merge(tickets::router())
        .merge(agent::router())
        .merge(admin::router())
        .route("/themes/{short}/{*sub_path}", get(serve_theme_static))
        .route("/__builtin", get(enter_builtin_root))
        .route("/__builtin/{*rest}", get(enter_builtin_rest))
        .fallback(spa_and_theme_fallback)
        .with_state(state.clone());

    api.layer(axum_mw::from_fn_with_state(
        state,
        session_and_maintenance_middleware,
    ))
    .layer(axum_mw::from_fn(security_headers_middleware))
}
