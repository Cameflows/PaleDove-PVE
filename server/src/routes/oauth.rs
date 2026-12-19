use std::collections::HashSet;

use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::Utc;
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::random_token;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{
    append_set_cookie, build_cookie, log_activity, AuthUser, ReqCtx,
};
use crate::routes::auth::{finish_login, sign_challenge};
use crate::services::models::{
    create_registered_user, find_user_by_id, resolve_referrer, NewUserInput, OAuthAccountRow,
    UserRow,
};
use crate::services::oauth::{
    authorize_url, fetch_profile, list_providers, oauth_requirement, pack_flow, provider_name,
    safe_next, unpack_flow, OAuthProfile, ProviderInfo,
};
use crate::services::serializers::has_password;
use crate::shared::{email_domain_allowed, email_domain_error, iso, login_landing};
use crate::state::AppState;

const FLOW_COOKIE: &str = "pd_oauth";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/oauth/accounts", get(list_accounts))
        .route("/api/auth/oauth/requirement", get(get_requirement))
        .route("/api/auth/oauth/{provider}/start", get(oauth_start))
        .route("/api/auth/oauth/{provider}/callback", get(oauth_callback))
        .route("/api/auth/oauth/{provider}/icon", get(oauth_icon))
        .route("/api/auth/oauth/{provider}", delete(unbind_oauth))
}

fn account_page(role: Option<&str>) -> &'static str {
    if role == Some("ADMIN") {
        "/admin/account?tab=connections"
    } else {
        "/console/account?tab=connections"
    }
}

fn fail_redirect(message: &str, link_base: Option<&str>) -> Response {
    let target = match link_base {
        Some(base) => format!("{base}&oauth_error={}", urlencoding::encode(message)),
        None => format!("/login?error={}", urlencoding::encode(message)),
    };
    Redirect::to(&target).into_response()
}

#[derive(Deserialize)]
struct StartQuery {
    #[serde(default)]
    next: Option<String>,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    aff: Option<String>,
}

async fn oauth_start(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Path(provider): Path<String>,
    Query(q): Query<StartQuery>,
) -> Result<Response, AppError> {
    let link = if q.link.as_deref() == Some("1") {
        let u = ctx
            .user
            .as_ref()
            .ok_or_else(|| AppError::unauthorized(t("err.unauthorized")))?;
        Some(u.id)
    } else {
        None
    };
    let state_param = random_token(16);
    let base = ctx.panel_url(&state);
    let url = authorize_url(&state, &base, &provider, &state_param).await?;
    let aff = q
        .aff
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 16)
        .map(ToString::to_string);
    let packed = pack_flow(
        &state.config.app_secret,
        state_param,
        provider,
        safe_next(q.next.as_deref()),
        link,
        aff,
    );
    let cookie = build_cookie(
        FLOW_COOKIE,
        &packed,
        "/api/auth/oauth",
        Some(600),
        true,
        base.starts_with("https://"),
        "Lax",
    );
    let mut res = Redirect::to(&url).into_response();
    append_set_cookie(res.headers_mut(), cookie);
    Ok(res)
}

#[derive(Deserialize)]
struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

async fn unique_username(state: &AppState, preferred: &str) -> Result<String, AppError> {
    let mut base: String = preferred
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
        .take(24)
        .collect();
    if !base.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false) {
        base = format!("u{base}");
    }
    if base.len() < 3 {
        base.push_str("user");
    }
    for i in 0..20 {
        let candidate = if i == 0 {
            base.clone()
        } else {
            let n: u16 = rand::thread_rng().gen_range(1000..10000);
            format!("{base}_{n}")
        };
        let exists = state
            .db
            .query_opt(
                r#"SELECT "id" FROM "User" WHERE "username" = $1"#,
                db_params![candidate.clone()],
            )
            .await?
            .is_some();
        if !exists {
            return Ok(candidate);
        }
    }
    let clean: String = random_token(8)
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    Ok(format!("u{clean}"))
}

async fn oauth_callback(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    Path(provider): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let flow = unpack_flow(&state.config.app_secret, ctx.cookie(FLOW_COOKIE));
    let clear_flow = build_cookie(
        FLOW_COOKIE,
        "",
        "/api/auth/oauth",
        Some(0),
        true,
        state.config.cookie_secure,
        "Lax",
    );
    let attach_clear = |mut res: Response| -> Response {
        append_set_cookie(res.headers_mut(), clear_flow.clone());
        res
    };

    let link_base = flow
        .as_ref()
        .and_then(|f| f.link.map(|_| account_page(ctx.user.as_ref().map(|u| u.role.as_str()))));

    let res: Result<Response, AppError> = async {
        let Some(flow) = flow else {
            return Ok(fail_redirect(&t("oauth.flowExpired"), link_base));
        };
        if flow.provider != provider || q.state.as_deref() != Some(flow.state.as_str()) {
            return Ok(fail_redirect(&t("oauth.flowExpired"), link_base));
        }
        let label = provider_name(&state, &provider).await;
        let Some(code) = q.code.as_deref().filter(|_| q.error.is_none()) else {
            return Ok(fail_redirect(
                &t_vars("oauth.cancelled", &[("name", &label)]),
                link_base,
            ));
        };

        let base = ctx.panel_url(&state);
        let profile: OAuthProfile = fetch_profile(&state, &base, &provider, code).await?;

        // Link flow
        if let Some(link_uid) = flow.link {
            let Some(ref cur_user) = ctx.user else {
                return Ok(fail_redirect(
                    &t("oauth.loginFirst"),
                    Some(account_page(None)),
                ));
            };
            if cur_user.id != link_uid {
                return Ok(fail_redirect(
                    &t("oauth.loginFirst"),
                    Some(account_page(Some(&cur_user.role))),
                ));
            }
            let exist = state
                .db
                .query_opt(
                    r#"SELECT * FROM "OAuthAccount" WHERE "provider" = $1 AND "providerId" = $2"#,
                    db_params![provider.clone(), profile.provider_id.clone()],
                )
                .await?
                .map(|r| OAuthAccountRow::from_row(&r));
            if let Some(ref ex) = exist {
                if ex.user_id != link_uid {
                    return Ok(fail_redirect(
                        &t_vars("oauth.boundToOther", &[("name", &label)]),
                        Some(account_page(Some(&cur_user.role))),
                    ));
                }
            } else {
                let already = state
                    .db
                    .query_opt(
                        r#"SELECT "id" FROM "OAuthAccount" WHERE "userId" = $1 AND "provider" = $2 LIMIT 1"#,
                        db_params![link_uid, provider.clone()],
                    )
                    .await?
                    .is_some();
                if already {
                    return Ok(fail_redirect(
                        &t_vars("oauth.alreadyBound", &[("name", &label)]),
                        Some(account_page(Some(&cur_user.role))),
                    ));
                }
                state
                    .db
                    .execute(
                        r#"INSERT INTO "OAuthAccount" ("userId", "provider", "providerId", "email", "name", "createdAt")
                           VALUES ($1, $2, $3, $4, $5, $6)"#,
                        db_params![
                            link_uid,
                            provider.clone(),
                            profile.provider_id,
                            profile.email,
                            Some(profile.name),
                            Utc::now()
                        ],
                    )
                    .await?;
                log_activity(&state, Some(&ctx.ip), Some(link_uid), "account.oauth_bind", Some(&label)).await;
            }
            let target = format!(
                "{}&linked={}",
                account_page(Some(&cur_user.role)),
                urlencoding::encode(&provider)
            );
            return Ok(Redirect::to(&target).into_response());
        }

        // Login / Register flow
        let bound = state
            .db
            .query_opt(
                r#"SELECT "userId" FROM "OAuthAccount" WHERE "provider" = $1 AND "providerId" = $2"#,
                db_params![provider.clone(), profile.provider_id.clone()],
            )
            .await?;
        let mut user: Option<UserRow> = if let Some(r) = bound {
            find_user_by_id(&state.db, r.i32("userId")).await?
        } else {
            None
        };

        if user.is_none() {
            let Some(ref email) = profile.email.filter(|_| profile.trusted_email) else {
                return Ok(fail_redirect(
                    &t_vars("oauth.notLinked", &[("name", &label)]),
                    None,
                ));
            };
            let by_email = state
                .db
                .query_opt(
                    r#"SELECT * FROM "User" WHERE "email" = $1"#,
                    db_params![email.clone()],
                )
                .await?
                .map(|r| UserRow::from_row(&r));
            if let Some(u) = by_email {
                if u.status != "ACTIVE" {
                    return Ok(fail_redirect(&t("auth.disabled"), None));
                }
                let now = Utc::now();
                state
                    .db
                    .execute(
                        r#"INSERT INTO "OAuthAccount" ("userId", "provider", "providerId", "email", "name", "createdAt")
                           VALUES ($1, $2, $3, $4, $5, $6)"#,
                        db_params![
                            u.id,
                            provider.clone(),
                            profile.provider_id.clone(),
                            Some(email.clone()),
                            Some(profile.name.clone()),
                            now
                        ],
                    )
                    .await?;
                let verified_at = u.email_verified_at.unwrap_or(now);
                let updated_row = state
                    .db
                    .query_one(
                        r#"UPDATE "User" SET "emailVerifiedAt" = $1, "updatedAt" = $2 WHERE "id" = $3 RETURNING *"#,
                        db_params![verified_at, now, u.id],
                    )
                    .await?;
                user = Some(UserRow::from_row(&updated_row));
            } else {
                let site = state.settings.site().await;
                if !site.allow_register {
                    return Ok(fail_redirect(&t("auth.registerClosed"), None));
                }
                if !email_domain_allowed(email, &site.email_domain_mode, &site.email_domains) {
                    return Ok(fail_redirect(&email_domain_error(&site), None));
                }
                let pref = email.split('@').next().unwrap_or("user");
                let uname = unique_username(&state, pref).await?;
                let name_trim: String = profile.name.chars().take(32).collect();
                let referrer = resolve_referrer(&state.db, flow.aff.as_deref()).await?;
                let created = create_registered_user(
                    &state.db,
                    NewUserInput {
                        email: email.clone(),
                        username: uname,
                        name: if name_trim.is_empty() { None } else { Some(name_trim) },
                        password_hash: format!("oauth${}", random_token(32)),
                        email_verified_at: Some(Utc::now()),
                        oauth_bind: Some((
                            provider.clone(),
                            profile.provider_id.clone(),
                            Some(email.clone()),
                            Some(profile.name.clone()),
                        )),
                    },
                    &site,
                    referrer,
                )
                .await?;
                log_activity(&state, Some(&ctx.ip), Some(created.id), "auth.register", Some(&label)).await;
                user = Some(created);
            }
        }

        let user = user.unwrap();
        if user.status != "ACTIVE" {
            return Ok(fail_redirect(&t("auth.disabled"), None));
        }
        let site = state.settings.site().await;
        if user.email_verified_at.is_none() && user.role != "ADMIN" && site.require_email_verification {
            return Ok(fail_redirect(&t("auth.emailNotVerified"), None));
        }
        let next_qs = if !flow.next.is_empty() {
            format!("&next={}", urlencoding::encode(&flow.next))
        } else {
            String::new()
        };
        if user.totp_enabled_at.is_some() {
            let ch = sign_challenge(&state.config.app_secret, user.id);
            let url = format!("/login?challenge={}{next_qs}", urlencoding::encode(&ch));
            return Ok(Redirect::to(&url).into_response());
        }
        let (headers, _) = finish_login(&state, &ctx, user.id, "auth.login", Some(&label)).await?;
        let landing = login_landing(
            &user.role,
            if flow.next.is_empty() {
                None
            } else {
                Some(flow.next.as_str())
            },
        );
        let sep = if landing.contains('?') { '&' } else { '?' };
        let mut res = Redirect::to(&format!("{landing}{sep}signed_in=1")).into_response();
        for (k, v) in headers.iter() {
            res.headers_mut().append(k.clone(), v.clone());
        }
        Ok(res)
    }
    .await;

    match res {
        Ok(r) => attach_clear(r),
        Err(e) => {
            tracing::warn!("OAuth callback failed: {}", e.message);
            attach_clear(fail_redirect(&e.message, link_base))
        }
    }
}

async fn oauth_icon(
    State(state): State<AppState>,
    Path(provider): Path<String>,
) -> Result<Response, AppError> {
    let icons = state.settings.oauth_icons().await;
    let Some(icon) = icons.icons.get(&provider) else {
        return Err(AppError::not_found(t("oauth.noIcon")));
    };
    let bytes = STANDARD
        .decode(&icon.data)
        .map_err(|_| AppError::not_found(t("oauth.noIcon")))?;
    let mut res = bytes.into_response();
    let h = res.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&icon.mime) {
        h.insert(CONTENT_TYPE, ct);
    }
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    h.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    Ok(res)
}

async fn list_accounts(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, AppError> {
    let o = state.settings.oauth().await;
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "OAuthAccount" WHERE "userId" = $1 ORDER BY "createdAt" ASC"#,
            db_params![user.id],
        )
        .await?;
    let items: Vec<OAuthAccountRow> = rows.iter().map(OAuthAccountRow::from_row).collect();
    let req_state = oauth_requirement(&state, user.id).await?;
    let required: HashSet<&str> = req_state.required.iter().map(|p| p.id.as_str()).collect();
    let mut providers: Vec<ProviderInfo> = list_providers(&o)
        .into_iter()
        .filter(|p| p.active || items.iter().any(|i| i.provider == p.id))
        .collect();
    for i in &items {
        if !providers.iter().any(|p| p.id == i.provider) {
            providers.push(ProviderInfo {
                id: i.provider.clone(),
                name: i.provider.clone(),
                active: false,
                icon: None,
            });
        }
    }
    let prov_json: Vec<Value> = providers
        .iter()
        .map(|p| {
            let a = items.iter().find(|i| i.provider == p.id);
            json!({
                "id": p.id,
                "name": p.name,
                "icon": p.icon,
                "active": p.active,
                "required": required.contains(p.id.as_str()),
                "account": a.map(|x| json!({
                    "email": x.email,
                    "name": x.name,
                    "createdAt": iso(x.created_at),
                })),
            })
        })
        .collect();
    Ok(Json(json!({
        "providers": prov_json,
        "requirement": req_state,
        "hasPassword": has_password(&user),
    })))
}

async fn get_requirement(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Value>, AppError> {
    let r = oauth_requirement(&state, user.id).await?;
    Ok(Json(serde_json::to_value(r).unwrap_or(Value::Null)))
}

async fn unbind_oauth(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    AuthUser(user): AuthUser,
    Path(provider): Path<String>,
) -> Result<Json<Value>, AppError> {
    if ctx
        .session
        .as_ref()
        .and_then(|s| s.impersonator.as_ref())
        .is_some()
    {
        return Err(AppError::bad_request(t("auth.noSecurityChangeWhileImpersonating")));
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT "provider" FROM "OAuthAccount" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?;
    let all: Vec<String> = rows.iter().map(|r| r.str("provider")).collect();
    if !all.iter().any(|p| p == &provider) {
        return Err(AppError::bad_request(t("oauth.notBound")));
    }
    if !has_password(&user) && all.len() <= 1 {
        return Err(AppError::bad_request(t("oauth.lastLogin")));
    }
    state
        .db
        .execute(
            r#"DELETE FROM "OAuthAccount" WHERE "userId" = $1 AND "provider" = $2"#,
            db_params![user.id, provider.clone()],
        )
        .await?;
    let label = provider_name(&state, &provider).await;
    log_activity(&state, Some(&ctx.ip), Some(user.id), "account.oauth_unbind", Some(&label)).await;
    Ok(Json(json!({ "ok": true })))
}
