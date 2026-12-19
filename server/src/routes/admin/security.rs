use std::collections::HashSet;
use std::sync::OnceLock;

use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{log_activity, AdminUser, ReqCtx, RequestContext};
use crate::services::models::find_user_by_id;
use crate::services::oauth::{
    callback_url, discover_oidc, is_valid_provider_id, list_providers, oauth_icon_url,
    BUILTIN_PROVIDERS, RESERVED_PROVIDER_IDS,
};
use crate::services::site_icon::{decode_icon, download_icon, DecodedIcon};
use crate::settings::{OAuthBuiltinConfig, OAuthCustomProvider};
use crate::state::AppState;

const OAUTH_ICON_MAX: usize = 256 * 1024;

fn is_valid_endpoint(v: &str) -> bool {
    if v.is_empty() {
        return true;
    }
    if v.len() > 512 {
        return false;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https?://\S+$").unwrap())
        .is_match(v)
}

fn is_valid_field(v: &str) -> bool {
    if v.len() > 64 {
        return false;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^$|^[A-Za-z0-9_$-]+(\.[A-Za-z0-9_$-]+)*$").unwrap())
        .is_match(v)
}

async fn oauth_view(state: &AppState, ctx: &RequestContext) -> Value {
    let oauth = state.settings.oauth().await;
    let base = ctx.panel_url(state);
    let mut obj = serde_json::Map::new();
    for &p in BUILTIN_PROVIDERS {
        let cfg = if p == "github" { &oauth.github } else { &oauth.google };
        obj.insert(
            p.to_string(),
            json!({
                "enabled": cfg.enabled,
                "clientId": cfg.client_id,
                "hasSecret": !cfg.client_secret_enc.is_empty(),
                "callbackUrl": callback_url(&base, p),
            }),
        );
    }
    let custom: Vec<Value> = oauth
        .custom
        .iter()
        .map(|c| {
            let mut v = serde_json::to_value(c).unwrap_or_else(|_| json!({}));
            if let Some(m) = v.as_object_mut() {
                m.remove("clientSecretEnc");
                m.insert("icon".into(), json!(oauth_icon_url(&c.id, c.icon_version)));
                m.insert("hasSecret".into(), json!(!c.client_secret_enc.is_empty()));
                m.insert("callbackUrl".into(), json!(callback_url(&base, &c.id)));
            }
            v
        })
        .collect();
    obj.insert("custom".into(), Value::Array(custom));
    obj.insert("require".into(), serde_json::to_value(&oauth.require).unwrap_or_else(|_| json!({})));
    obj.insert("providers".into(), serde_json::to_value(list_providers(&oauth)).unwrap_or_else(|_| json!([])));
    Value::Object(obj)
}

async fn get_oauth(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(_): AdminUser,
) -> Json<Value> {
    Json(oauth_view(&st, &ctx.0).await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltinOAuthBody {
    enabled: bool,
    client_id: String,
    client_secret: Option<String>,
}

async fn put_builtin_oauth(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(provider): Path<String>,
    Json(body): Json<BuiltinOAuthBody>,
) -> Result<Json<Value>, AppError> {
    if !BUILTIN_PROVIDERS.contains(&provider.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let client_id = body.client_id.trim().to_string();
    let client_secret = body.client_secret.as_deref().map(str::trim);
    if client_id.chars().count() > 256 || client_secret.is_some_and(|s| s.chars().count() > 512) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let all = st.settings.oauth().await;
    let cur = if provider == "github" { &all.github } else { &all.google };
    let enc = match client_secret.filter(|s| !s.is_empty()) {
        Some(sec) => st.crypto.encrypt(sec).map_err(AppError::internal)?,
        None => cur.client_secret_enc.clone(),
    };
    let next = OAuthBuiltinConfig {
        enabled: body.enabled,
        client_id,
        client_secret_enc: enc,
    };
    if next.enabled && (next.client_id.is_empty() || next.client_secret_enc.is_empty()) {
        return Err(AppError::bad_request(t("oauthAdmin.builtinIncomplete")));
    }
    st.settings
        .set_setting("oauth", json!({ &provider: next }))
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.oauth_update",
        Some(&provider),
    )
    .await;
    Ok(Json(oauth_view(&st, &ctx.0).await))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomOAuthBody {
    id: Option<String>,
    name: String,
    enabled: bool,
    client_id: String,
    client_secret: Option<String>,
    authorize_url: String,
    token_url: String,
    userinfo_url: String,
    #[serde(default)]
    scope: String,
    #[serde(default = "default_token_auth")]
    token_auth: String,
    #[serde(default = "default_sub")]
    id_field: String,
    #[serde(default = "default_email")]
    email_field: String,
    #[serde(default = "default_name")]
    name_field: String,
    #[serde(default)]
    trust_email: bool,
    #[serde(default)]
    email_verified_field: String,
    icon: Option<Value>,
}

fn default_token_auth() -> String {
    "post".to_string()
}
fn default_sub() -> String {
    "sub".to_string()
}
fn default_email() -> String {
    "email".to_string()
}
fn default_name() -> String {
    "name".to_string()
}

fn build_custom(
    state: &AppState,
    id: &str,
    body: &CustomOAuthBody,
    cur: Option<&OAuthCustomProvider>,
) -> Result<OAuthCustomProvider, AppError> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::bad_request(t("oauthAdmin.nameRequired")));
    }
    if name.chars().count() > 32 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let client_id = body.client_id.trim().to_string();
    let client_secret = body.client_secret.as_deref().map(str::trim);
    if client_id.chars().count() > 256 || client_secret.is_some_and(|s| s.chars().count() > 1024) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let authorize_url = body.authorize_url.trim().to_string();
    let token_url = body.token_url.trim().to_string();
    let userinfo_url = body.userinfo_url.trim().to_string();
    if !is_valid_endpoint(&authorize_url)
        || !is_valid_endpoint(&token_url)
        || !is_valid_endpoint(&userinfo_url)
    {
        return Err(AppError::bad_request(t("oauthAdmin.endpointInvalid")));
    }
    let scope = body.scope.trim().to_string();
    if scope.chars().count() > 256 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !matches!(body.token_auth.as_str(), "post" | "basic") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let id_field = body.id_field.trim().to_string();
    let email_field = body.email_field.trim().to_string();
    let name_field = body.name_field.trim().to_string();
    let email_verified_field = body.email_verified_field.trim().to_string();
    if !is_valid_field(&id_field)
        || !is_valid_field(&email_field)
        || !is_valid_field(&name_field)
        || !is_valid_field(&email_verified_field)
    {
        return Err(AppError::bad_request(t("oauthAdmin.fieldInvalid")));
    }

    let enc = match client_secret.filter(|s| !s.is_empty()) {
        Some(sec) => state.crypto.encrypt(sec).map_err(AppError::internal)?,
        None => cur.map(|c| c.client_secret_enc.clone()).unwrap_or_default(),
    };
    let next = OAuthCustomProvider {
        id: id.to_string(),
        name,
        enabled: body.enabled,
        client_id,
        client_secret_enc: enc,
        authorize_url,
        token_url,
        userinfo_url,
        scope,
        token_auth: body.token_auth.clone(),
        id_field: if id_field.is_empty() { "sub".to_string() } else { id_field },
        email_field,
        name_field,
        trust_email: body.trust_email,
        email_verified_field,
        icon_version: cur.map(|c| c.icon_version).unwrap_or(0),
    };
    if next.enabled {
        if next.client_id.is_empty() || next.client_secret_enc.is_empty() {
            return Err(AppError::bad_request(t("oauthAdmin.clientRequired")));
        }
        if next.authorize_url.is_empty()
            || next.token_url.is_empty()
            || next.userinfo_url.is_empty()
        {
            return Err(AppError::bad_request(t("oauthAdmin.endpointsRequired")));
        }
    }
    Ok(next)
}

enum IconPatch {
    Unchanged,
    Clear,
    Set(DecodedIcon),
}

async fn load_icon_patch(raw_icon: Option<&Value>, has_icon_key: bool) -> Result<IconPatch, AppError> {
    if !has_icon_key {
        return Ok(IconPatch::Unchanged);
    }
    let Some(val) = raw_icon else {
        return Ok(IconPatch::Clear);
    };
    if val.is_null() {
        return Ok(IconPatch::Clear);
    }
    let obj = val
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("oauthAdmin.iconInvalid")))?;
    if let Some(u) = obj.get("url").and_then(|v| v.as_str()) {
        let u = u.trim();
        if u.is_empty() || u.len() > 2048 {
            return Err(AppError::bad_request(t("oauthAdmin.iconInvalid")));
        }
        let icon = download_icon(u, OAUTH_ICON_MAX)
            .await
            .map_err(|e| AppError::bad_request(t_vars("oauthAdmin.iconError", &[("message", &e.message)])))?;
        return Ok(IconPatch::Set(icon));
    }
    if let Some(d) = obj.get("data").and_then(|v| v.as_str()) {
        if d.is_empty() || d.len() > 360_000 {
            return Err(AppError::bad_request(t("oauthAdmin.iconInvalid")));
        }
        let icon = decode_icon(d, OAUTH_ICON_MAX)
            .map_err(|e| AppError::bad_request(t_vars("oauthAdmin.iconError", &[("message", &e.message)])))?;
        return Ok(IconPatch::Set(icon));
    }
    Err(AppError::bad_request(t("oauthAdmin.iconInvalid")))
}

async fn save_icon_patch(
    state: &AppState,
    id: &str,
    patch: IconPatch,
) -> Result<Option<i64>, AppError> {
    match patch {
        IconPatch::Unchanged => Ok(None),
        IconPatch::Clear => {
            let mut cur = state
                .settings
                .get_setting("oauthIcons", true)
                .await
                .unwrap_or_else(|_| json!({ "icons": {} }));
            if let Some(icons) = cur.get_mut("icons").and_then(|v| v.as_object_mut()) {
                icons.remove(id);
            }
            state
                .settings
                .set_setting("oauthIcons", cur)
                .await
                .map_err(AppError::internal)?;
            Ok(Some(0))
        }
        IconPatch::Set(icon) => {
            let mut cur = state
                .settings
                .get_setting("oauthIcons", true)
                .await
                .unwrap_or_else(|_| json!({ "icons": {} }));
            if cur.get("icons").and_then(|v| v.as_object()).is_none() {
                cur = json!({ "icons": {} });
            }
            if let Some(icons) = cur.get_mut("icons").and_then(|v| v.as_object_mut()) {
                icons.insert(
                    id.to_string(),
                    json!({
                        "mime": icon.mime,
                        "data": icon.data,
                        "source": icon.source,
                    }),
                );
            }
            state
                .settings
                .set_setting("oauthIcons", cur)
                .await
                .map_err(AppError::internal)?;
            Ok(Some(Utc::now().timestamp_millis()))
        }
    }
}

async fn create_custom_oauth(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let has_icon_key = raw.as_object().is_some_and(|m| m.contains_key("icon"));
    let body: CustomOAuthBody =
        serde_json::from_value(raw).map_err(|_| AppError::bad_request(t("err.validation")))?;
    let id = body
        .id
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_valid_provider_id(&id) {
        return Err(AppError::bad_request(t("oauthAdmin.idInvalid")));
    }
    let all = st.settings.oauth().await;
    if RESERVED_PROVIDER_IDS.contains(&id.as_str()) || all.custom.iter().any(|c| c.id == id) {
        return Err(AppError::conflict(t_vars("oauthAdmin.idTaken", &[("id", &id)])));
    }
    if all.custom.len() >= 20 {
        return Err(AppError::bad_request(t("oauthAdmin.tooMany")));
    }
    let mut next = build_custom(&st, &id, &body, None)?;
    let icon_patch = load_icon_patch(body.icon.as_ref(), has_icon_key).await?;
    if let Some(ver) = save_icon_patch(&st, &id, icon_patch).await? {
        next.icon_version = ver;
    }
    let mut custom = all.custom;
    let label = format!("{} ({id})", next.name);
    custom.push(next);
    st.settings
        .set_setting("oauth", json!({ "custom": custom }))
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.oauth_create",
        Some(&label),
    )
    .await;
    Ok(Json(oauth_view(&st, &ctx.0).await))
}

async fn update_custom_oauth(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    Json(raw): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let has_icon_key = raw.as_object().is_some_and(|m| m.contains_key("icon"));
    let body: CustomOAuthBody =
        serde_json::from_value(raw).map_err(|_| AppError::bad_request(t("err.validation")))?;
    let all = st.settings.oauth().await;
    let cur = all
        .custom
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| AppError::not_found(t("oauthAdmin.notFound")))?;
    let mut next = build_custom(&st, &id, &body, Some(cur))?;
    let icon_patch = load_icon_patch(body.icon.as_ref(), has_icon_key).await?;
    if let Some(ver) = save_icon_patch(&st, &id, icon_patch).await? {
        next.icon_version = ver;
    }
    let label = format!("{} ({id})", next.name);
    let custom: Vec<OAuthCustomProvider> = all
        .custom
        .into_iter()
        .map(|c| if c.id == id { next.clone() } else { c })
        .collect();
    st.settings
        .set_setting("oauth", json!({ "custom": custom }))
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.oauth_update",
        Some(&label),
    )
    .await;
    Ok(Json(oauth_view(&st, &ctx.0).await))
}

async fn delete_custom_oauth(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let all = st.settings.oauth().await;
    let cur = all
        .custom
        .iter()
        .find(|c| c.id == id)
        .cloned()
        .ok_or_else(|| AppError::not_found(t("oauthAdmin.notFound")))?;
    let bound = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "OAuthAccount" WHERE "provider" = $1"#,
            db_params![id.clone()],
        )
        .await?
        .i64("cnt");
    if bound > 0 {
        return Err(AppError::conflict(t_vars(
            "oauthAdmin.inUse",
            &[("n", &bound.to_string()), ("name", &cur.name)],
        )));
    }
    let next_custom: Vec<OAuthCustomProvider> =
        all.custom.into_iter().filter(|c| c.id != id).collect();
    let next_req_providers: Vec<String> = all
        .require
        .providers
        .into_iter()
        .filter(|p| p != &id)
        .collect();
    st.settings
        .set_setting(
            "oauth",
            json!({
                "custom": next_custom,
                "require": { "providers": next_req_providers, "mode": all.require.mode },
            }),
        )
        .await
        .map_err(AppError::internal)?;
    let _ = save_icon_patch(&st, &id, IconPatch::Clear).await;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.oauth_delete",
        Some(&format!("{} ({id})", cur.name)),
    )
    .await;
    Ok(Json(oauth_view(&st, &ctx.0).await))
}

#[derive(Deserialize)]
struct DiscoverBody {
    issuer: String,
}

async fn post_discover_oidc(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Json(body): Json<DiscoverBody>,
) -> Result<Json<Value>, AppError> {
    let issuer = body.issuer.trim();
    if issuer.is_empty() || issuer.len() > 512 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let res = discover_oidc(&st, issuer).await?;
    Ok(Json(serde_json::to_value(res).unwrap_or_else(|_| json!({}))))
}

#[derive(Deserialize)]
struct OAuthRequireBody {
    providers: Vec<String>,
    mode: String,
}

async fn put_oauth_require(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<OAuthRequireBody>,
) -> Result<Json<Value>, AppError> {
    if body.providers.len() > 30 || !matches!(body.mode.as_str(), "any" | "all") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let all = st.settings.oauth().await;
    let known = list_providers(&all);
    let unknown: Vec<&str> = body
        .providers
        .iter()
        .filter(|p| !known.iter().any(|k| &k.id == *p))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(AppError::bad_request(t_vars(
            "oauthAdmin.requireUnknown",
            &[("list", &unknown.join(", "))],
        )));
    }
    let inactive: Vec<&str> = known
        .iter()
        .filter(|k| body.providers.contains(&k.id) && !k.active)
        .map(|k| k.name.as_str())
        .collect();
    if !inactive.is_empty() {
        return Err(AppError::bad_request(t_vars(
            "oauthAdmin.requireInactive",
            &[("list", &inactive.join(", "))],
        )));
    }
    let mut seen = HashSet::new();
    let dedup: Vec<String> = body
        .providers
        .into_iter()
        .filter(|p| seen.insert(p.clone()))
        .collect();
    st.settings
        .set_setting(
            "oauth",
            json!({ "require": { "providers": dedup, "mode": body.mode } }),
        )
        .await
        .map_err(AppError::internal)?;
    let detail = if dedup.is_empty() {
        "-".to_string()
    } else {
        let sep = if body.mode == "all" { " + " } else { " / " };
        known
            .iter()
            .filter(|k| dedup.contains(&k.id))
            .map(|k| k.name.as_str())
            .collect::<Vec<_>>()
            .join(sep)
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.oauth_require",
        Some(&detail),
    )
    .await;
    Ok(Json(oauth_view(&st, &ctx.0).await))
}

async fn reset_user_2fa(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let user = find_user_by_id(&st.db, id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    st.db
        .execute(
            r#"UPDATE "User"
               SET "totpEnabledAt" = NULL, "totpSecretEnc" = NULL, "totpLastStep" = NULL,
                   "recoveryCodes" = '[]', "updatedAt" = $1
               WHERE "id" = $2"#,
            db_params![Utc::now(), id],
        )
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.user_reset_2fa",
        Some(&user.username),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/settings/oauth", get(get_oauth))
        .route("/api/admin/settings/oauth/{provider}", put(put_builtin_oauth))
        .route("/api/admin/settings/oauth/custom", post(create_custom_oauth))
        .route(
            "/api/admin/settings/oauth/custom/{id}",
            put(update_custom_oauth).delete(delete_custom_oauth),
        )
        .route("/api/admin/settings/oauth/discover", post(post_discover_oidc))
        .route("/api/admin/settings/oauth-require", put(put_oauth_require))
        .route("/api/admin/users/{id}/reset-2fa", post(reset_user_2fa))
}
