use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::header::{HeaderName, HeaderValue, ACCEPT_LANGUAGE, AUTHORIZATION, COOKIE, HOST, SET_COOKIE, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::crypto::{random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{run_with_locale, t, t_vars, Locale};
use crate::services::models::{find_user_by_id, ApiTokenRow, UserRow};
use crate::shared::{is_maintenance_exempt, maintenance_state};
use crate::state::AppState;

pub const SESSION_COOKIE: &str = "pd_sid";
pub const API_TOKEN_PREFIX: &str = "pd_";
const MAX_SESSIONS: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Impersonator {
    pub id: i32,
    pub username: String,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionData {
    pub user_id: i32,
    pub created_at: i64,
    pub ip: String,
    pub user_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impersonator: Option<Impersonator>,
}

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub ip: String,
    pub protocol: String,
    pub host: String,
    pub user_agent: String,
    pub origin: Option<String>,
    pub cookies: HashMap<String, String>,
    pub locale: Locale,
    pub locale_explicit: bool,
    pub user: Option<UserRow>,
    pub session: Option<SessionData>,
    pub session_token: Option<String>,
    pub via_api_token: bool,
}

impl RequestContext {
    pub fn panel_url(&self, state: &AppState) -> String {
        if let Some(ref u) = state.config.panel_url {
            return u.clone();
        }
        format!("{}://{}", self.protocol, self.host)
    }

    pub fn mail_base_url(&self, state: &AppState) -> Result<String, AppError> {
        if let Some(ref u) = state.config.panel_url {
            return Ok(u.clone());
        }
        if state.config.is_prod {
            return Err(AppError::internal(
                "PANEL_URL is not configured; refusing to build email links from the request Host header",
            ));
        }
        Ok(format!("{}://{}", self.protocol, self.host))
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }
}

pub fn parse_cookies(headers: &HeaderMap) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for val in headers.get_all(COOKIE) {
        if let Ok(s) = val.to_str() {
            for part in s.split(';') {
                if let Some((k, v)) = part.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    if !k.is_empty() {
                        map.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
    }
    map
}

pub fn build_cookie(
    name: &str,
    value: &str,
    path: &str,
    max_age: Option<i64>,
    http_only: bool,
    secure: bool,
    same_site: &str,
) -> HeaderValue {
    let mut s = format!("{name}={value}; Path={path}; SameSite={same_site}");
    if let Some(age) = max_age {
        s.push_str(&format!("; Max-Age={age}"));
    }
    if http_only {
        s.push_str("; HttpOnly");
    }
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn set_session_cookie_header(state: &AppState, token: &str) -> HeaderValue {
    let ttl = (state.config.session_ttl_hours as i64) * 3600;
    build_cookie(
        SESSION_COOKIE,
        token,
        "/",
        Some(ttl),
        true,
        state.config.cookie_secure,
        "Lax",
    )
}

pub fn clear_session_cookie_header(secure: bool) -> HeaderValue {
    build_cookie(SESSION_COOKIE, "", "/", Some(0), true, secure, "Lax")
}

pub fn append_set_cookie(headers: &mut HeaderMap, val: HeaderValue) {
    headers.append(SET_COOKIE, val);
}

// ───────── Session Redis/KV CRUD ─────────

fn sess_key(token: &str) -> String {
    format!("sess:{}", sha256_hex(token.as_bytes()))
}

fn user_set_key(user_id: i32) -> String {
    format!("user-sess:{user_id}")
}

pub async fn create_session(
    state: &AppState,
    ctx: &RequestContext,
    user: &UserRow,
    impersonator: Option<Impersonator>,
) -> Result<(String, HeaderValue), AppError> {
    let token = random_token(32);
    let hash = sha256_hex(token.as_bytes());
    let now_ms = Utc::now().timestamp_millis();
    let ua: String = ctx.user_agent.chars().take(200).collect();
    let data = SessionData {
        user_id: user.id,
        created_at: now_ms,
        ip: ctx.ip.clone(),
        user_agent: ua,
        last_active_at: None,
        impersonator,
    };
    let ttl = state.config.session_ttl_hours * 3600;
    let json = serde_json::to_string(&data).map_err(|e| AppError::internal(e.to_string()))?;
    state
        .kv
        .set_ex(&format!("sess:{hash}"), &json, ttl)
        .await
        .map_err(|e| AppError::internal(format!("failed to store session: {e}")))?;
    state
        .kv
        .sadd(&user_set_key(user.id), &hash)
        .await
        .map_err(|e| AppError::internal(format!("failed to index session: {e}")))?;

    let mut all = list_user_sessions(state, user.id).await;
    if all.len() > MAX_SESSIONS {
        all.sort_by(|a, b| {
            let ta = a.1.last_active_at.unwrap_or(a.1.created_at);
            let tb = b.1.last_active_at.unwrap_or(b.1.created_at);
            tb.cmp(&ta)
        });
        let stale = &all[MAX_SESSIONS..];
        let sess_keys: Vec<String> = stale.iter().map(|(h, _)| format!("sess:{h}")).collect();
        let hash_list: Vec<String> = stale.iter().map(|(h, _)| h.clone()).collect();
        let _ = state.kv.del_many(&sess_keys).await;
        let _ = state.kv.srem(&user_set_key(user.id), &hash_list).await;
    }

    let cookie = set_session_cookie_header(state, &token);
    Ok((token, cookie))
}

pub async fn read_session(state: &AppState, token: &str) -> Option<SessionData> {
    let raw = state.kv.get(&sess_key(token)).await.ok()??;
    serde_json::from_str(&raw).ok()
}

pub async fn destroy_session(state: &AppState, token: &str) {
    let key = sess_key(token);
    if let Ok(Some(raw)) = state.kv.get(&key).await {
        if let Ok(data) = serde_json::from_str::<SessionData>(&raw) {
            let hash = sha256_hex(token.as_bytes());
            let _ = state.kv.srem(&user_set_key(data.user_id), &[hash]).await;
        }
    }
    let _ = state.kv.del(&key).await;
}

pub async fn list_user_sessions(state: &AppState, user_id: i32) -> Vec<(String, SessionData)> {
    let set_key = user_set_key(user_id);
    let hashes = state.kv.smembers(&set_key).await.unwrap_or_default();
    let mut out = Vec::new();
    let mut expired = Vec::new();
    for h in hashes {
        if let Ok(Some(raw)) = state.kv.get(&format!("sess:{h}")).await {
            if let Ok(data) = serde_json::from_str::<SessionData>(&raw) {
                out.push((h, data));
            } else {
                expired.push(h);
            }
        } else {
            expired.push(h);
        }
    }
    if !expired.is_empty() {
        let _ = state.kv.srem(&set_key, &expired).await;
    }
    out
}

pub async fn destroy_user_session(state: &AppState, user_id: i32, id: &str) -> bool {
    let set_key = user_set_key(user_id);
    let hashes = state.kv.smembers(&set_key).await.unwrap_or_default();
    if !hashes.iter().any(|h| h == id) {
        return false;
    }
    let sk = format!("sess:{id}");
    let _ = state.kv.del(&sk).await;
    let _ = state.kv.srem(&set_key, &[id.to_string()]).await;
    true
}

pub async fn destroy_user_sessions(state: &AppState, user_id: i32, except_token: Option<&str>) {
    let set_key = user_set_key(user_id);
    let hashes = state.kv.smembers(&set_key).await.unwrap_or_default();
    let keep = except_token.map(|tok| sha256_hex(tok.as_bytes()));
    let drop: Vec<String> = hashes
        .into_iter()
        .filter(|h| keep.as_deref() != Some(h.as_str()))
        .collect();
    if !drop.is_empty() {
        let keys: Vec<String> = drop.iter().map(|h| format!("sess:{h}")).collect();
        let _ = state.kv.del_many(&keys).await;
        let _ = state.kv.srem(&set_key, &drop).await;
    }
}

// ───────── Middlewares ─────────

fn decoded_path(uri_path: &str) -> String {
    percent_encoding::percent_decode_str(uri_path)
        .decode_utf8_lossy()
        .to_string()
}

fn is_safe_method(m: &Method) -> bool {
    matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn extract_ip(req: &Request<Body>, trust_proxy: bool) -> String {
    if trust_proxy {
        if let Some(xff) = req.headers().get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = xff.split(',').next().map(str::trim).filter(|s| !s.is_empty()) {
                return first.to_string();
            }
        }
        if let Some(xri) = req.headers().get("x-real-ip").and_then(|v| v.to_str().ok()) {
            let trimmed = xri.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

fn extract_protocol_host(req: &Request<Body>, trust_proxy: bool) -> (String, String) {
    let proto = if trust_proxy {
        req.headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s == "http" || s == "https")
            .unwrap_or_else(|| "http".to_string())
    } else {
        "http".to_string()
    };
    let host = if trust_proxy {
        req.headers()
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    }
    .or_else(|| {
        req.headers()
            .get(HOST)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string)
    })
    .unwrap_or_else(|| "localhost".to_string());
    (proto, host)
}

fn detect_initial_locale(headers: &HeaderMap) -> (Locale, bool) {
    if let Some(h) = headers.get("x-locale").and_then(|v| v.to_str().ok()) {
        if let Some(l) = Locale::normalize(h) {
            return (l, true);
        }
    }
    if let Some(al) = headers.get(ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()) {
        if let Some(l) = Locale::from_accept_language(al) {
            return (l, false);
        }
    }
    (Locale::ZhCn, false)
}

pub async fn security_headers_middleware(req: Request<Body>, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.entry(HeaderName::from_static("x-content-type-options"))
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers.entry(HeaderName::from_static("x-frame-options"))
        .or_insert_with(|| HeaderValue::from_static("DENY"));
    headers.entry(HeaderName::from_static("content-security-policy"))
        .or_insert_with(|| HeaderValue::from_static("frame-ancestors 'none'"));
    headers.entry(HeaderName::from_static("referrer-policy"))
        .or_insert_with(|| HeaderValue::from_static("strict-origin-when-cross-origin"));
    res
}

pub async fn session_and_maintenance_middleware(
    State(state): State<AppState>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let (mut locale, locale_explicit) = detect_initial_locale(req.headers());
    let ip = extract_ip(&req, state.config.trust_proxy);
    let (protocol, host) = extract_protocol_host(&req, state.config.trust_proxy);
    let user_agent = req
        .headers()
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let origin = req
        .headers()
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let auth_header = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let xrw_header = req
        .headers()
        .get("x-requested-with")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let cookies = parse_cookies(req.headers());
    let path = decoded_path(req.uri().path());
    let method = req.method().clone();
    let is_api = path.starts_with("/api/");

    let mut clear_cookie = false;
    let mut user: Option<UserRow> = None;
    let mut session: Option<SessionData> = None;
    let mut session_token: Option<String> = None;
    let mut via_api_token = false;

    let auth_result: Result<(), AppError> = run_with_locale(locale, locale_explicit, async {
        if !is_api {
            return Ok(());
        }
        // 1. Personal API Token
        if let Some(auth_hdr) = auth_header.as_deref() {
            let prefix = format!("Bearer {API_TOKEN_PREFIX}");
            if auth_hdr.starts_with(&prefix) {
                let raw = auth_hdr[7..].trim();
                let hash = sha256_hex(raw.as_bytes());
                let token_row = state
                    .db
                    .query_opt(
                        r#"SELECT * FROM "ApiToken" WHERE "tokenHash" = $1"#,
                        db_params![hash],
                    )
                    .await?
                    .map(|r| ApiTokenRow::from_row(&r));
                let Some(tok) = token_row else {
                    return Err(AppError::unauthorized(t("apiToken.invalid")));
                };
                if tok.expires_at.map(|e| e < Utc::now()).unwrap_or(false) {
                    return Err(AppError::unauthorized(t("apiToken.invalid")));
                }
                let Some(u) = find_user_by_id(&state.db, tok.user_id).await? else {
                    return Err(AppError::unauthorized(t("apiToken.invalid")));
                };
                if u.status != "ACTIVE" || u.role != "USER" {
                    return Err(AppError::forbidden(t("apiToken.userOnly")));
                }
                static TOKEN_FORBIDDEN: OnceLock<Regex> = OnceLock::new();
                let forbidden_re = TOKEN_FORBIDDEN
                    .get_or_init(|| Regex::new(r"^/api/(auth|tokens|realname)(/|$)").unwrap());
                if forbidden_re.is_match(&path) && !(path == "/api/auth/me" && method == Method::GET) {
                    return Err(AppError::forbidden(t("apiToken.forbiddenPath")));
                }
                static TOKEN_RO_BLOCKED: OnceLock<Regex> = OnceLock::new();
                let ro_re = TOKEN_RO_BLOCKED.get_or_init(|| {
                    Regex::new(r"^/api/instances/[^/]+/(terminal|console|credentials)$").unwrap()
                });
                if tok.read_only && (!is_safe_method(&method) || ro_re.is_match(&path)) {
                    return Err(AppError::forbidden(t("apiToken.readOnly")));
                }
                // Update lastUsedAt at most once per minute
                let should_touch = tok
                    .last_used_at
                    .map(|ts| (Utc::now() - ts).num_seconds() > 60)
                    .unwrap_or(true);
                if should_touch {
                    let db = state.db.clone();
                    let ip_copy = ip.clone();
                    let tid = tok.id;
                    tokio::spawn(async move {
                        let _ = db
                            .execute(
                                r#"UPDATE "ApiToken" SET "lastUsedAt" = $1, "lastUsedIp" = $2 WHERE "id" = $3"#,
                                db_params![Utc::now(), ip_copy, tid],
                            )
                            .await;
                    });
                }
                user = Some(u);
                via_api_token = true;
                return Ok(());
            }
        }

        // 2. CSRF protection
        let exempt = path.starts_with("/api/agent/") || path.starts_with("/api/pay/");
        if !exempt && !is_safe_method(&method) {
            if xrw_header.as_deref() != Some("XMLHttpRequest") {
                return Err(AppError::forbidden(t("err.badOrigin")));
            }
        }

        // 3. Session Cookie
        if let Some(tok) = cookies.get(SESSION_COOKIE).cloned() {
            if let Some(sess) = read_session(&state, &tok).await {
                if let Some(mut u) = find_user_by_id(&state.db, sess.user_id).await? {
                    if u.status == "ACTIVE" {
                        // Sync user locale preference
                        if locale_explicit {
                            if u.locale.as_deref() != Some(locale.as_str()) {
                                u.locale = Some(locale.as_str().to_string());
                                let db = state.db.clone();
                                let uid = u.id;
                                let loc_str = locale.as_str().to_string();
                                tokio::spawn(async move {
                                    let _ = db
                                        .execute(
                                            r#"UPDATE "User" SET "locale" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                                            db_params![loc_str, Utc::now(), uid],
                                        )
                                        .await;
                                });
                            }
                        } else if let Some(ref ul) = u.locale {
                            if let Some(parsed) = Locale::normalize(ul) {
                                locale = parsed;
                            }
                        }

                        // Sliding TTL + lastActiveAt update
                        let now_ms = Utc::now().timestamp_millis();
                        let last = sess.last_active_at.unwrap_or(sess.created_at);
                        let ttl = state.config.session_ttl_hours * 3600;
                        let kv = state.kv.clone();
                        let skey = sess_key(&tok);
                        if now_ms - last > 60_000 {
                            let mut updated_sess = sess.clone();
                            updated_sess.last_active_at = Some(now_ms);
                            updated_sess.ip = ip.clone();
                            if let Ok(json) = serde_json::to_string(&updated_sess) {
                                tokio::spawn(async move {
                                    let _ = kv.set_ex(&skey, &json, ttl).await;
                                });
                            }
                        } else {
                            tokio::spawn(async move {
                                let _ = kv.expire(&skey, ttl).await;
                            });
                        }

                        user = Some(u);
                        session = Some(sess);
                        session_token = Some(tok);
                    } else {
                        destroy_session(&state, &tok).await;
                        clear_cookie = true;
                    }
                } else {
                    destroy_session(&state, &tok).await;
                    clear_cookie = true;
                }
            } else {
                clear_cookie = true;
            }
        }
        Ok(())
    })
    .await;

    if let Err(err) = auth_result {
        let mut res = err.into_response();
        if clear_cookie {
            append_set_cookie(res.headers_mut(), clear_session_cookie_header(state.config.cookie_secure));
        }
        return res;
    }

    // 4. Maintenance mode check (runs with resolved locale)
    let maint_result: Result<(), AppError> = run_with_locale(locale, locale_explicit, async {
        if !is_api || user.as_ref().map(|u| u.role == "ADMIN").unwrap_or(false) {
            return Ok(());
        }
        let m = state.settings.maintenance().await;
        if m.scope == "NOTICE"
            || maintenance_state(&m, Utc::now().timestamp_millis()) != "active"
            || is_maintenance_exempt(&m, user.as_ref().map(|u| u.email.as_str()))
        {
            return Ok(());
        }
        static ALWAYS_ALLOWED: OnceLock<Vec<Regex>> = OnceLock::new();
        let allowed = ALWAYS_ALLOWED.get_or_init(|| {
            vec![
                Regex::new(r"^/api/auth/").unwrap(),
                Regex::new(r"^/api/site/icon$").unwrap(),
                Regex::new(r"^/api/health$").unwrap(),
                Regex::new(r"^/api/public/").unwrap(),
                Regex::new(r"^/api/pay/").unwrap(),
                Regex::new(r"^/api/agent/").unwrap(),
            ]
        });
        if allowed.iter().any(|r| r.is_match(&path)) {
            return Ok(());
        }
        static SUPPORT: OnceLock<Regex> = OnceLock::new();
        let support_re =
            SUPPORT.get_or_init(|| Regex::new(r"^/api/(tickets|announcements)(/|$)").unwrap());
        static TERMINAL: OnceLock<Regex> = OnceLock::new();
        let term_re = TERMINAL.get_or_init(|| Regex::new(r"/(terminal|console)(/|$)").unwrap());
        if m.scope == "READONLY"
            && (support_re.is_match(&path)
                || (matches!(method, Method::GET | Method::HEAD) && !term_re.is_match(&path)))
        {
            return Ok(());
        }
        let key = if m.scope == "FULL" {
            "maintenance.full"
        } else {
            "maintenance.readonly"
        };
        Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "MAINTENANCE",
            t_vars(key, &[("title", &m.title)]),
        ))
    })
    .await;

    if let Err(err) = maint_result {
        let mut res = err.into_response();
        if clear_cookie {
            append_set_cookie(res.headers_mut(), clear_session_cookie_header(state.config.cookie_secure));
        }
        return res;
    }

    let ctx = RequestContext {
        ip,
        protocol,
        host,
        user_agent,
        origin,
        cookies,
        locale,
        locale_explicit,
        user,
        session,
        session_token,
        via_api_token,
    };
    req.extensions_mut().insert(ctx);

    let mut res = run_with_locale(locale, locale_explicit, next.run(req)).await;
    if clear_cookie {
        append_set_cookie(res.headers_mut(), clear_session_cookie_header(state.config.cookie_secure));
    }
    res
}

// ───────── Extractors ─────────

pub struct ReqCtx(pub RequestContext);

impl<S: Send + Sync> FromRequestParts<S> for ReqCtx {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<RequestContext>()
            .cloned()
            .map(ReqCtx)
            .ok_or_else(|| AppError::internal("RequestContext missing"))
    }
}

pub struct AuthUser(pub UserRow);

impl<S: Send + Sync> FromRequestParts<S> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ctx = parts
            .extensions
            .get::<RequestContext>()
            .ok_or_else(|| AppError::internal("RequestContext missing"))?;
        ctx.user
            .clone()
            .map(AuthUser)
            .ok_or_else(|| AppError::unauthorized(t("err.unauthorized")))
    }
}

pub struct ConsoleUser(pub UserRow);

impl<S: Send + Sync> FromRequestParts<S> for ConsoleUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let AuthUser(u) = AuthUser::from_request_parts(parts, _state).await?;
        if u.role != "USER" {
            return Err(AppError::forbidden(t("err.forbidden")));
        }
        Ok(ConsoleUser(u))
    }
}

pub struct AdminUser(pub UserRow);

impl<S: Send + Sync> FromRequestParts<S> for AdminUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let AuthUser(u) = AuthUser::from_request_parts(parts, _state).await?;
        if u.role != "ADMIN" {
            return Err(AppError::forbidden(t("err.forbidden")));
        }
        Ok(AdminUser(u))
    }
}

pub struct OwnSessionUser(pub UserRow);

impl<S: Send + Sync> FromRequestParts<S> for OwnSessionUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ctx = parts
            .extensions
            .get::<RequestContext>()
            .ok_or_else(|| AppError::internal("RequestContext missing"))?;
        let u = ctx
            .user
            .clone()
            .ok_or_else(|| AppError::unauthorized(t("err.unauthorized")))?;
        if ctx.session.as_ref().and_then(|s| s.impersonator.as_ref()).is_some() {
            return Err(AppError::forbidden(t("auth.noSecurityChangeWhileImpersonating")));
        }
        Ok(OwnSessionUser(u))
    }
}

// ───────── Helpers ─────────

pub async fn log_activity(
    state: &AppState,
    ip: Option<&str>,
    user_id: Option<i32>,
    action: &str,
    detail: Option<&str>,
) {
    let trimmed = detail.map(|s| s.chars().take(1000).collect::<String>());
    let _ = state
        .db
        .execute(
            r#"INSERT INTO "ActivityLog" ("userId", "action", "detail", "ip", "createdAt")
               VALUES ($1, $2, $3, $4, $5)"#,
            db_params![user_id, action, trimmed, ip, Utc::now()],
        )
        .await;
}

pub async fn check_rate_limit(
    state: &AppState,
    bucket: &str,
    key_id: &str,
    max: i64,
    window_secs: u64,
) -> Result<(), AppError> {
    let key = format!("{bucket}:{key_id}");
    state.kv.rate_limit(&key, max, window_secs).await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageQuery {
    #[serde(default = "default_page")]
    pub page: i64,
    #[serde(default = "default_page_size")]
    pub page_size: i64,
}

pub fn default_page() -> i64 {
    1
}
pub fn default_page_size() -> i64 {
    20
}

pub fn normalize_page(page: i64, page_size: i64) -> (i64, i64, i64) {
    let page = page.max(1);
    let page_size = page_size.clamp(1, 500);
    let offset = (page - 1) * page_size;
    (page, page_size, offset)
}

impl PageQuery {
    pub fn normalized(&self) -> (i64, i64, i64) {
        normalize_page(self.page, self.page_size)
    }
}
