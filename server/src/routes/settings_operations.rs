use std::collections::HashSet;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::announcements::email_announcement;
use crate::services::documents::DOCUMENTS_LOCK;
use crate::services::legal::{
    admin_legal, default_legal_text, legal_title, public_legal, LEGAL_KINDS, LEGAL_MAX_LENGTH,
};
use crate::settings::{MaintenanceSettings, MaintenanceUpdate};
use crate::shared::{is_valid_email, iso};
use crate::state::AppState;

fn fmt_maint_time(raw: &str) -> String {
    let Ok(dt) = DateTime::parse_from_rfc3339(raw) else {
        return raw.to_string();
    };
    let tz = FixedOffset::east_opt(8 * 3600).unwrap();
    dt.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string()
}

fn parse_rfc3339(raw: &str) -> Result<DateTime<Utc>, AppError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| AppError::bad_request(t("maintenance.invalidDate")))
}

// ───────── Public Legal ─────────

async fn get_public_legal(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(kind): Path<String>,
) -> Result<Json<Value>, AppError> {
    if !LEGAL_KINDS.contains(&kind.as_str()) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Json(public_legal(&st, &kind, &ctx.0.panel_url(&st)).await))
}

// ───────── Admin Maintenance ─────────

async fn get_maintenance(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Json<Value> {
    Json(json!(st.settings.maintenance().await))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaintenanceBody {
    enabled: bool,
    title: String,
    message: String,
    scope: String,
    start_at: Option<String>,
    end_at: Option<String>,
    #[serde(default)]
    updates: Vec<MaintenanceUpdate>,
    #[serde(default)]
    auto_schedule: bool,
    #[serde(default = "default_preview")]
    preview_hours: f64,
    #[serde(default)]
    allow_emails: Vec<String>,
    #[serde(default)]
    announce: bool,
    #[serde(default)]
    announce_email: bool,
}

fn default_preview() -> f64 {
    24.0
}

async fn put_maintenance(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<MaintenanceBody>,
) -> Result<Json<Value>, AppError> {
    let title = body.title.trim().to_string();
    if title.is_empty() || title.chars().count() > 80 {
        return Err(AppError::bad_request(t("maintenance.titleRequired")));
    }
    let message = body.message.trim().to_string();
    if message.chars().count() > 2000 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !matches!(body.scope.as_str(), "NOTICE" | "READONLY" | "FULL") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !body.preview_hours.is_finite()
        || body.preview_hours.fract() != 0.0
        || !(0.0..=168.0).contains(&body.preview_hours)
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let start_dt = body
        .start_at
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(parse_rfc3339)
        .transpose()?;
    let end_dt = body
        .end_at
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(parse_rfc3339)
        .transpose()?;
    if let (Some(s), Some(e)) = (start_dt, end_dt) {
        if e <= s {
            return Err(AppError::bad_request(t("maintenance.endAfterStart")));
        }
    }
    if body.auto_schedule && start_dt.is_none() {
        return Err(AppError::bad_request(t("maintenance.startRequired")));
    }
    if body.updates.len() > 50 || body.allow_emails.len() > 100 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let mut updates = Vec::with_capacity(body.updates.len());
    for u in body.updates {
        let ts = parse_rfc3339(&u.at)?;
        let txt = u.text.trim().to_string();
        if txt.is_empty() || txt.chars().count() > 500 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        updates.push((ts, MaintenanceUpdate { at: u.at, text: txt }));
    }
    updates.sort_by_key(|(ts, _)| *ts);
    let updates: Vec<MaintenanceUpdate> = updates.into_iter().map(|(_, u)| u).collect();

    let mut seen = HashSet::new();
    let mut allow_emails = Vec::new();
    for raw in body.allow_emails {
        let e = raw.trim().to_ascii_lowercase();
        if !is_valid_email(&e) {
            return Err(AppError::bad_request(t("v.email")));
        }
        if seen.insert(e.clone()) {
            allow_emails.push(e);
        }
    }

    let prev = st.settings.maintenance().await;
    let started_at = if body.enabled {
        if prev.enabled {
            prev.started_at.or_else(|| Some(iso(Utc::now())))
        } else {
            Some(iso(Utc::now()))
        }
    } else {
        None
    };

    let next = MaintenanceSettings {
        enabled: body.enabled,
        title: title.clone(),
        message: message.clone(),
        scope: body.scope.clone(),
        start_at: body.start_at.clone().filter(|s| !s.is_empty()),
        end_at: body.end_at.clone().filter(|s| !s.is_empty()),
        started_at,
        updates,
        auto_schedule: body.auto_schedule,
        preview_hours: body.preview_hours,
        allow_emails,
    };
    let next_val = serde_json::to_value(&next).map_err(AppError::internal)?;
    st.settings
        .set_setting("maintenance", next_val.clone())
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.maintenance",
        Some(
            &json!({
                "enabled": next.enabled,
                "autoSchedule": next.auto_schedule,
                "scope": next.scope,
                "title": next.title,
            })
            .to_string(),
        ),
    )
    .await;

    if body.announce {
        let range = match next.start_at.as_deref() {
            Some(s) => {
                let end_part = match next.end_at.as_deref() {
                    Some(e) => format!(" ～ {}", fmt_maint_time(e)),
                    None => String::new(),
                };
                format!("\n\n{}{}{}", t("maintenance.time"), fmt_maint_time(s), end_part)
            }
            None => String::new(),
        };
        let a_title = t_vars("maintenance.announcementTitle", &[("title", &title)]);
        let a_body = format!("{}{}", if message.is_empty() { &title } else { &message }, range);
        let level = if body.scope == "FULL" {
            "CRITICAL"
        } else {
            "WARNING"
        };
        let expires_at = end_dt.map(|e| e + Duration::hours(24));
        let now = Utc::now();
        st.db
            .execute(
                r#"INSERT INTO "Announcement" ("title", "content", "pinned", "published", "level", "expiresAt", "createdAt", "updatedAt")
                   VALUES ($1, $2, false, true, $3, $4, $5, $6)"#,
                db_params![a_title.clone(), a_body.clone(), level, expires_at, now, now],
            )
            .await?;
        log_activity(
            &st,
            Some(&ctx.0.ip),
            Some(admin.id),
            "admin.announcement_create",
            Some(&a_title),
        )
        .await;
        if body.announce_email {
            let st2 = st.clone();
            let base = ctx.0.panel_url(&st);
            tokio::spawn(async move {
                email_announcement(&st2, &a_title, &a_body, &base).await;
            });
        }
    }

    Ok(Json(next_val))
}

// ───────── Admin Legal ─────────

async fn get_admin_legal(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Json<Value> {
    let legal = st
        .settings
        .get_setting("legal", false)
        .await
        .unwrap_or_else(|_| crate::settings::default_setting_json("legal"));
    Json(admin_legal(&legal))
}

#[derive(Deserialize)]
struct LegalDocInput {
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutLegalBody {
    terms: LegalDocInput,
    privacy: LegalDocInput,
    require_agree: bool,
    #[serde(default)]
    announce: bool,
    #[serde(default)]
    announce_email: bool,
}

async fn put_admin_legal(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<PutLegalBody>,
) -> Result<Json<Value>, AppError> {
    if body.terms.content.chars().count() > LEGAL_MAX_LENGTH
        || body.privacy.content.chars().count() > LEGAL_MAX_LENGTH
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let (next_val, changed) = st
        .kv
        .with_app_lock(DOCUMENTS_LOCK, 15_000, || async {
            let current = st
                .settings
                .get_setting("legal", true)
                .await
                .map_err(AppError::internal)?;
            let now = iso(Utc::now());
            let mut changed: Vec<&'static str> = Vec::new();
            let mut next = current.as_object().cloned().unwrap_or_default();
            next.insert("requireAgree".into(), json!(body.require_agree));

            for &kind in LEGAL_KINDS {
                let raw_in = if kind == "terms" {
                    &body.terms.content
                } else {
                    &body.privacy.content
                };
                let text = raw_in.replace("\r\n", "\n").replace('\r', "\n");
                let text = text.trim();
                let def = default_legal_text(kind).trim();
                let stored = if text.is_empty() || text == def { "" } else { text };
                let cur_raw = current
                    .get(kind)
                    .and_then(|d| d.get("content"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let cur_updated = current
                    .get(kind)
                    .and_then(|d| d.get("updatedAt"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let before = if cur_raw.is_empty() { def } else { cur_raw.trim() };
                let after = if stored.is_empty() { def } else { stored };
                let updated_at = if before != after {
                    changed.push(kind);
                    now.as_str()
                } else {
                    cur_updated
                };
                next.insert(
                    kind.to_string(),
                    json!({ "content": stored, "updatedAt": updated_at }),
                );
            }
            let val = Value::Object(next);
            st.settings
                .set_setting("legal", val.clone())
                .await
                .map_err(AppError::internal)?;
            Ok((val, changed))
        })
        .await?;

    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.legal",
        Some(&json!({ "changed": changed, "requireAgree": body.require_agree }).to_string()),
    )
    .await;

    if body.announce && !changed.is_empty() {
        let base = ctx.0.panel_url(&st);
        let what = changed
            .iter()
            .map(|k| legal_title(k))
            .collect::<Vec<_>>()
            .join("、");
        let links = changed
            .iter()
            .map(|k| format!("{}：{base}/{k}", legal_title(k)))
            .collect::<Vec<_>>()
            .join("\n");
        let a_title = t_vars("legal.announcementTitle", &[("what", &what)]);
        let a_body = t_vars("legal.announcementBody", &[("what", &what), ("links", &links)]);
        let now = Utc::now();
        st.db
            .execute(
                r#"INSERT INTO "Announcement" ("title", "content", "pinned", "published", "level", "createdAt", "updatedAt")
                   VALUES ($1, $2, false, true, 'INFO', $3, $4)"#,
                db_params![a_title.clone(), a_body.clone(), now, now],
            )
            .await?;
        log_activity(
            &st,
            Some(&ctx.0.ip),
            Some(admin.id),
            "admin.announcement_create",
            Some(&a_title),
        )
        .await;
        if body.announce_email {
            let st2 = st.clone();
            tokio::spawn(async move {
                email_announcement(&st2, &a_title, &a_body, &base).await;
            });
        }
    }

    let mut dto = admin_legal(&next_val);
    if let Some(obj) = dto.as_object_mut() {
        obj.insert("changed".into(), json!(changed));
    }
    Ok(Json(dto))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/public/legal/{kind}", get(get_public_legal))
        .route(
            "/api/admin/settings/maintenance",
            get(get_maintenance).put(put_maintenance),
        )
        .route(
            "/api/admin/settings/legal",
            get(get_admin_legal).put(put_admin_legal),
        )
}
