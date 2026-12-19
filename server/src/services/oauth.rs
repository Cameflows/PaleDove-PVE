use std::collections::HashSet;
use std::sync::OnceLock;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crypto::{constant_time_eq, hmac_sha256};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::settings::{OAuthCustomProvider, OAuthSettings};
use crate::state::AppState;

pub const BUILTIN_PROVIDERS: &[&str] = &["github", "google"];
pub const RESERVED_PROVIDER_IDS: &[&str] = &[
    "github",
    "google",
    "accounts",
    "requirement",
    "custom",
    "discover",
];

pub fn is_valid_provider_id(id: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9-]{1,31}$").unwrap())
        .is_match(id)
}

fn builtin_name(p: &str) -> Option<&'static str> {
    match p {
        "github" => Some("GitHub"),
        "google" => Some("Google"),
        _ => None,
    }
}

struct BuiltinEndpoints {
    authorize: String,
    token: String,
    user: String,
    emails: String,
}

fn builtin_endpoints(p: &str) -> BuiltinEndpoints {
    if let Ok(mock) = std::env::var("OAUTH_MOCK_URL") {
        let base = mock.trim_end_matches('/');
        if !base.is_empty() {
            return BuiltinEndpoints {
                authorize: format!("{base}/{p}/authorize"),
                token: format!("{base}/{p}/token"),
                user: format!("{base}/{p}/user"),
                emails: format!("{base}/{p}/emails"),
            };
        }
    }
    if p == "github" {
        BuiltinEndpoints {
            authorize: "https://github.com/login/oauth/authorize".into(),
            token: "https://github.com/login/oauth/access_token".into(),
            user: "https://api.github.com/user".into(),
            emails: "https://api.github.com/user/emails".into(),
        }
    } else {
        BuiltinEndpoints {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            user: "https://openidconnect.googleapis.com/v1/userinfo".into(),
            emails: String::new(),
        }
    }
}

pub fn callback_url(base: &str, provider: &str) -> String {
    format!("{}/api/auth/oauth/{provider}/callback", base.trim_end_matches('/'))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub active: bool,
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicProviderInfo {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
}

pub fn oauth_icon_url(id: &str, icon_version: i64) -> Option<String> {
    if icon_version > 0 {
        Some(format!("/api/auth/oauth/{id}/icon?v={icon_version}"))
    } else {
        None
    }
}

fn custom_ready(c: &OAuthCustomProvider) -> bool {
    c.enabled
        && !c.client_id.is_empty()
        && !c.client_secret_enc.is_empty()
        && !c.authorize_url.is_empty()
        && !c.token_url.is_empty()
        && !c.userinfo_url.is_empty()
}

pub fn list_providers(o: &OAuthSettings) -> Vec<ProviderInfo> {
    let mut out = vec![
        ProviderInfo {
            id: "github".into(),
            name: "GitHub".into(),
            active: o.github.enabled && !o.github.client_id.is_empty() && !o.github.client_secret_enc.is_empty(),
            icon: None,
        },
        ProviderInfo {
            id: "google".into(),
            name: "Google".into(),
            active: o.google.enabled && !o.google.client_id.is_empty() && !o.google.client_secret_enc.is_empty(),
            icon: None,
        },
    ];
    for c in &o.custom {
        out.push(ProviderInfo {
            id: c.id.clone(),
            name: c.name.clone(),
            active: custom_ready(c),
            icon: oauth_icon_url(&c.id, c.icon_version),
        });
    }
    out
}

pub async fn active_providers(state: &AppState) -> Vec<PublicProviderInfo> {
    let o = state.settings.oauth().await;
    list_providers(&o)
        .into_iter()
        .filter(|p| p.active)
        .map(|p| PublicProviderInfo {
            id: p.id,
            name: p.name,
            icon: p.icon,
        })
        .collect()
}

pub async fn provider_name(state: &AppState, id: &str) -> String {
    let o = state.settings.oauth().await;
    list_providers(&o)
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| p.name)
        .unwrap_or_else(|| id.to_string())
}

struct ResolvedProvider {
    name: String,
    builtin: Option<String>,
    custom: Option<OAuthCustomProvider>,
    client_id: String,
    client_secret: String,
}

async fn resolve(state: &AppState, p: &str) -> Result<ResolvedProvider, AppError> {
    let o = state.settings.oauth().await;
    let info = list_providers(&o)
        .into_iter()
        .find(|x| x.id == p)
        .ok_or_else(|| AppError::bad_request(t("oauth.unsupported")))?;
    if !info.active {
        return Err(AppError::bad_request(t_vars(
            "oauth.disabled",
            &[("name", &info.name)],
        )));
    }
    if builtin_name(p).is_some() {
        let cfg = if p == "github" { &o.github } else { &o.google };
        let secret = state
            .crypto
            .decrypt(&cfg.client_secret_enc)
            .map_err(|_| AppError::internal("failed to decrypt oauth secret"))?;
        return Ok(ResolvedProvider {
            name: info.name,
            builtin: Some(p.to_string()),
            custom: None,
            client_id: cfg.client_id.clone(),
            client_secret: secret,
        });
    }
    let c = o
        .custom
        .into_iter()
        .find(|x| x.id == p)
        .ok_or_else(|| AppError::bad_request(t("oauth.unsupported")))?;
    let secret = state
        .crypto
        .decrypt(&c.client_secret_enc)
        .map_err(|_| AppError::internal("failed to decrypt custom oauth secret"))?;
    Ok(ResolvedProvider {
        name: info.name,
        builtin: None,
        client_id: c.client_id.clone(),
        client_secret: secret,
        custom: Some(c),
    })
}

pub async fn authorize_url(
    state: &AppState,
    base: &str,
    p: &str,
    state_param: &str,
) -> Result<String, AppError> {
    let r = resolve(state, p).await?;
    let auth_base = if let Some(ref c) = r.custom {
        c.authorize_url.clone()
    } else {
        builtin_endpoints(r.builtin.as_deref().unwrap_or("github")).authorize
    };
    let mut url = url::Url::parse(&auth_base)
        .map_err(|e| AppError::bad_request(format!("invalid authorize URL: {e}")))?;
    let scope = if let Some(ref c) = r.custom {
        c.scope.as_str()
    } else if r.builtin.as_deref() == Some("github") {
        "read:user user:email"
    } else {
        "openid email profile"
    };
    let is_google = r.builtin.as_deref() == Some("google");
    let existing: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| {
            !matches!(
                k.as_ref(),
                "client_id" | "redirect_uri" | "state" | "response_type"
            ) && !(k.as_ref() == "scope" && !scope.is_empty())
                && !(k.as_ref() == "prompt" && is_google)
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        for (k, v) in &existing {
            pairs.append_pair(k, v);
        }
        pairs.append_pair("client_id", &r.client_id);
        pairs.append_pair("redirect_uri", &callback_url(base, p));
        pairs.append_pair("state", state_param);
        pairs.append_pair("response_type", "code");
        if !scope.is_empty() {
            pairs.append_pair("scope", scope);
        }
        if is_google {
            pairs.append_pair("prompt", "select_account");
        }
    }
    Ok(url.to_string())
}

#[derive(Debug, Clone)]
pub struct OAuthProfile {
    pub provider_id: String,
    pub email: Option<String>,
    pub name: String,
    pub trusted_email: bool,
}

pub fn pick<'a>(obj: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = obj;
    for key in path.split('.') {
        cur = cur.as_object()?.get(key)?;
    }
    Some(cur)
}

fn value_to_scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) if s == "true" => true,
        Some(Value::Number(n)) if n.as_i64() == Some(1) => true,
        _ => false,
    }
}

pub fn custom_profile(c: &OAuthCustomProvider, user: &Value) -> Result<OAuthProfile, AppError> {
    let id_field = if c.id_field.is_empty() { "sub" } else { &c.id_field };
    let id = pick(user, id_field)
        .and_then(value_to_scalar_string)
        .ok_or_else(|| {
            AppError::bad_request(t_vars(
                "oauth.noUserId",
                &[("name", &c.name), ("field", id_field)],
            ))
        })?;
    let email = if !c.email_field.is_empty() {
        pick(user, &c.email_field)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| crate::shared::is_valid_email(s))
            .map(|s| s.to_ascii_lowercase())
    } else {
        None
    };
    let verified = c.email_verified_field.is_empty() || truthy(pick(user, &c.email_verified_field));
    let candidates = [
        c.name_field.as_str(),
        "name",
        "preferred_username",
        "username",
        "login",
        "nickname",
    ];
    let name = candidates
        .iter()
        .filter(|f| !f.is_empty())
        .filter_map(|f| pick(user, f).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| email.clone())
        .unwrap_or_else(|| id.clone());
    Ok(OAuthProfile {
        provider_id: id,
        trusted_email: email.is_some() && c.trust_email && verified,
        email,
        name,
    })
}

pub async fn fetch_profile(
    state: &AppState,
    base: &str,
    p: &str,
    code: &str,
) -> Result<OAuthProfile, AppError> {
    let r = resolve(state, p).await?;
    let (token_url, user_url, emails_url) = if let Some(ref c) = r.custom {
        (c.token_url.clone(), c.userinfo_url.clone(), String::new())
    } else {
        let ep = builtin_endpoints(r.builtin.as_deref().unwrap_or("github"));
        (ep.token, ep.user, ep.emails)
    };

    let cb = callback_url(base, p);
    let mut form: Vec<(&str, String)> = vec![
        ("code", code.to_string()),
        ("redirect_uri", cb),
        ("grant_type", "authorization_code".to_string()),
    ];
    let mut req = state
        .http
        .post(&token_url)
        .header("accept", "application/json")
        .timeout(std::time::Duration::from_secs(15));
    if r.custom.as_ref().map(|c| c.token_auth.as_str()) == Some("basic") {
        let raw = format!(
            "{}:{}",
            urlencoding::encode(&r.client_id),
            urlencoding::encode(&r.client_secret)
        );
        req = req.header("authorization", format!("Basic {}", STANDARD.encode(raw)));
    } else {
        form.push(("client_id", r.client_id.clone()));
        form.push(("client_secret", r.client_secret.clone()));
    }
    let token_res = req.form(&form).send().await.map_err(|e| {
        AppError::bad_request(t_vars(
            "oauth.connectFailed",
            &[("name", &r.name), ("message", &e.to_string())],
        ))
    })?;
    let status = token_res.status();
    let text = token_res.text().await.unwrap_or_default();
    let token_json: Value = serde_json::from_str(&text).unwrap_or_else(|_| {
        let mut map = serde_json::Map::new();
        for (k, v) in url::form_urlencoded::parse(text.as_bytes()) {
            map.insert(k.into_owned(), Value::String(v.into_owned()));
        }
        Value::Object(map)
    });
    let access_token = token_json
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !status.is_success() || access_token.is_empty() {
        let msg = token_json
            .get("error_description")
            .or_else(|| token_json.get("error"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| status.as_u16().to_string());
        return Err(AppError::bad_request(t_vars(
            "oauth.tokenFailed",
            &[("name", &r.name), ("message", &msg)],
        )));
    }

    let user_res = state
        .http
        .get(&user_url)
        .header("authorization", format!("Bearer {access_token}"))
        .header("accept", "application/json")
        .header("user-agent", "PaleDove")
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| {
            AppError::bad_request(t_vars(
                "oauth.connectFailed",
                &[("name", &r.name), ("message", &e.to_string())],
            ))
        })?;
    let ustatus = user_res.status();
    let user: Value = user_res.json().await.unwrap_or_else(|_| serde_json::json!({}));
    if !ustatus.is_success() {
        let sc = ustatus.as_u16().to_string();
        return Err(AppError::bad_request(t_vars(
            "oauth.profileFailed",
            &[("name", &r.name), ("status", &sc)],
        )));
    }

    if let Some(ref c) = r.custom {
        return custom_profile(c, &user);
    }

    if r.builtin.as_deref() == Some("google") {
        let sub = user.get("sub").and_then(value_to_scalar_string);
        let email = user.get("email").and_then(|v| v.as_str());
        let (Some(sub), Some(email)) = (sub, email) else {
            return Err(AppError::bad_request(t("oauth.googleNoEmail")));
        };
        if !truthy(user.get("email_verified")) {
            return Err(AppError::bad_request(t("oauth.googleUnverified")));
        }
        let name = user
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(email)
            .to_string();
        return Ok(OAuthProfile {
            provider_id: sub,
            email: Some(email.to_ascii_lowercase()),
            name,
            trusted_email: true,
        });
    }

    // GitHub
    let mut email: Option<String> = None;
    if !emails_url.is_empty() {
        if let Ok(eres) = state
            .http
            .get(&emails_url)
            .header("authorization", format!("Bearer {access_token}"))
            .header("accept", "application/json")
            .header("user-agent", "PaleDove")
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
        {
            if eres.status().is_success() {
                if let Ok(list) = eres.json::<Vec<Value>>().await {
                    let verified: Vec<&Value> = list
                        .iter()
                        .filter(|e| e.get("verified").and_then(|v| v.as_bool()) == Some(true))
                        .collect();
                    let chosen = verified
                        .iter()
                        .find(|e| e.get("primary").and_then(|v| v.as_bool()) == Some(true))
                        .or_else(|| verified.first());
                    email = chosen
                        .and_then(|e| e.get("email").and_then(|v| v.as_str()))
                        .map(|s| s.to_ascii_lowercase());
                }
            }
        }
    }
    let Some(uid) = user.get("id").and_then(value_to_scalar_string) else {
        return Err(AppError::bad_request(t("oauth.githubProfileFailed")));
    };
    let Some(email) = email else {
        return Err(AppError::bad_request(t("oauth.githubNoEmail")));
    };
    let name = user
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| user.get("login").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or(&email)
        .to_string();
    Ok(OAuthProfile {
        provider_id: uid,
        email: Some(email),
        name,
        trusted_email: true,
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredOidc {
    pub authorize_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    pub token_auth: &'static str,
    pub scope: &'static str,
}

pub async fn discover_oidc(state: &AppState, issuer: &str) -> Result<DiscoveredOidc, AppError> {
    let base = issuer
        .trim()
        .trim_end_matches('/')
        .trim_end_matches("/.well-known/openid-configuration");
    let base_lower = base.to_ascii_lowercase();
    if !(base_lower.starts_with("http://") || base_lower.starts_with("https://")) {
        return Err(AppError::bad_request(t("oauth.issuerInvalid")));
    }
    let res = state
        .http
        .get(format!("{base}/.well-known/openid-configuration"))
        .header("accept", "application/json")
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| {
            AppError::bad_request(t_vars(
                "oauth.issuerUnreachable",
                &[("url", base), ("message", &e.to_string())],
            ))
        })?;
    let status = res.status();
    let doc: Value = res.json().await.unwrap_or_else(|_| serde_json::json!({}));
    let auth_ep = doc.get("authorization_endpoint").and_then(|v| v.as_str());
    let token_ep = doc.get("token_endpoint").and_then(|v| v.as_str());
    if !status.is_success() || auth_ep.is_none() || token_ep.is_none() {
        let sc = status.as_u16().to_string();
        return Err(AppError::bad_request(t_vars(
            "oauth.issuerNoConfig",
            &[("status", &sc)],
        )));
    }
    let methods: Vec<&str> = doc
        .get("token_endpoint_auth_methods_supported")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let token_auth = if !methods.is_empty()
        && !methods.contains(&"client_secret_basic")
        && methods.contains(&"client_secret_post")
    {
        "post"
    } else {
        "basic"
    };
    Ok(DiscoveredOidc {
        authorize_url: auth_ep.unwrap().to_string(),
        token_url: token_ep.unwrap().to_string(),
        userinfo_url: doc
            .get("userinfo_endpoint")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        token_auth,
        scope: "openid email profile",
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthRequirementState {
    pub mode: String,
    pub required: Vec<ProviderRef>,
    pub missing: Vec<ProviderRef>,
    pub satisfied: bool,
}

pub async fn oauth_requirement(
    state: &AppState,
    user_id: i32,
) -> Result<OAuthRequirementState, AppError> {
    let o = state.settings.oauth().await;
    let mode = o.require.mode.clone();
    let required: Vec<ProviderRef> = list_providers(&o)
        .into_iter()
        .filter(|p| p.active && o.require.providers.contains(&p.id))
        .map(|p| ProviderRef { id: p.id, name: p.name })
        .collect();
    if required.is_empty() {
        return Ok(OAuthRequirementState {
            mode,
            required,
            missing: Vec::new(),
            satisfied: true,
        });
    }
    let rows = state
        .db
        .query_all(
            r#"SELECT "provider" FROM "OAuthAccount" WHERE "userId" = $1"#,
            db_params![user_id],
        )
        .await?;
    let bound: HashSet<String> = rows.iter().map(|r| r.str("provider")).collect();
    let missing: Vec<ProviderRef> = required
        .iter()
        .filter(|p| !bound.contains(&p.id))
        .cloned()
        .collect();
    let satisfied = if mode == "all" {
        missing.is_empty()
    } else {
        missing.len() < required.len()
    };
    Ok(OAuthRequirementState {
        mode,
        required,
        missing,
        satisfied,
    })
}

pub fn requirement_text(r: &OAuthRequirementState) -> String {
    let sep = if r.mode == "all" {
        t("oauth.joinAll")
    } else {
        t("oauth.joinAny")
    };
    r.missing
        .iter()
        .map(|p| p.name.as_str())
        .collect::<Vec<_>>()
        .join(&sep)
}

pub async fn ensure_oauth_bound(
    state: &AppState,
    user_id: i32,
    actor_role: Option<&str>,
) -> Result<(), AppError> {
    if actor_role == Some("ADMIN") {
        return Ok(());
    }
    let r = oauth_requirement(state, user_id).await?;
    if r.satisfied {
        return Ok(());
    }
    Err(AppError::new(
        axum::http::StatusCode::FORBIDDEN,
        "OAUTH_BIND_REQUIRED",
        t_vars("oauth.bindRequired", &[("names", &requirement_text(&r))]),
    ))
}

// ───────── Signed Flow Cookie ─────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowState {
    pub state: String,
    pub provider: String,
    pub next: String,
    pub link: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aff: Option<String>,
    pub exp: i64,
}

fn sign_flow(secret: &str, body: &str) -> String {
    let mac = hmac_sha256(secret.as_bytes(), format!("oauth:{body}").as_bytes());
    URL_SAFE_NO_PAD.encode(mac)
}

pub fn pack_flow(secret: &str, state: String, provider: String, next: String, link: Option<i32>, aff: Option<String>) -> String {
    let f = FlowState {
        state,
        provider,
        next,
        link,
        aff,
        exp: Utc::now().timestamp_millis() + 10 * 60_000,
    };
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&f).unwrap_or_default());
    let sig = sign_flow(secret, &body);
    format!("{body}.{sig}")
}

pub fn unpack_flow(secret: &str, v: Option<&str>) -> Option<FlowState> {
    let raw = v?;
    let (body, sig) = raw.split_once('.')?;
    if body.is_empty() || sig.is_empty() {
        return None;
    }
    let good = sign_flow(secret, body);
    if !constant_time_eq(good.as_bytes(), sig.as_bytes()) {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(body).ok()?;
    let f: FlowState = serde_json::from_slice(&bytes).ok()?;
    if f.exp > Utc::now().timestamp_millis() {
        Some(f)
    } else {
        None
    }
}

pub fn safe_next(n: Option<&str>) -> String {
    match n {
        Some(s)
            if s.starts_with('/')
                && !s.starts_with("//")
                && s.len() <= 512
                && !s.chars().any(|c| c == '\\' || (c as u32) <= 0x20 || (c as u32) == 0x7f) =>
        {
            s.to_string()
        }
        _ => String::new(),
    }
}
