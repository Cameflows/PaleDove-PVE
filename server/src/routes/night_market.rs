use std::collections::HashSet;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::DateTime;
use serde_json::Value;
use uuid::Uuid;

use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{check_rate_limit, log_activity, AdminUser, ConsoleUser, ReqCtx};
use crate::services::night_market::{
    admin_night_market, get_user_night_market, night_checkout_quote, reveal_night_offer,
    save_night_config, NightConfig, NIGHT_QUALITIES,
};
use crate::shared::BILLING_CYCLES;
use crate::state::AppState;

const NIGHT_DISCOUNT_MODES: &[&str] = &["ONCE", "RECURRING"];

fn validate_night_config(cfg: &NightConfig) -> Result<(), AppError> {
    DateTime::parse_from_rfc3339(&cfg.starts_at)
        .map_err(|_| AppError::bad_request(t("err.badRequest")))?;
    if !(1..=8760).contains(&cfg.refresh_hours) || !(1..=8760).contains(&cfg.active_hours) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if cfg.active_hours > cfg.refresh_hours {
        return Err(AppError::bad_request(t("night.invalidDuration")));
    }
    let dr = &cfg.draw_rules;
    if !(1..=6).contains(&dr.guarantee_count)
        || !NIGHT_QUALITIES.contains(&dr.guarantee_quality.as_str())
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let mut prob_sum = 0i32;
    for &q in NIGHT_QUALITIES {
        let p = *dr
            .quality_probabilities
            .get(q)
            .ok_or_else(|| AppError::bad_request(t("night.invalidProbabilities")))?;
        if !(0..=100).contains(&p) {
            return Err(AppError::bad_request(t("night.invalidProbabilities")));
        }
        prob_sum += p;
    }
    if prob_sum != 100 || dr.quality_probabilities.len() != NIGHT_QUALITIES.len() {
        return Err(AppError::bad_request(t("night.invalidProbabilities")));
    }
    if cfg.prizes.len() > 200 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let mut seen_ids = HashSet::new();
    for p in &cfg.prizes {
        if Uuid::parse_str(&p.id).is_err() {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        if !seen_ids.insert(&p.id) {
            return Err(AppError::bad_request(t("night.duplicatePrize")));
        }
        let name = p.name.trim();
        let gkey = p.group_key.trim();
        if name.is_empty()
            || name.chars().count() > 80
            || p.description.trim().chars().count() > 400
            || p.plan_id <= 0
            || !BILLING_CYCLES.contains(&p.cycle.as_str())
            || !NIGHT_QUALITIES.contains(&p.quality.as_str())
            || !(1..=99).contains(&p.discount_min)
            || !(1..=99).contains(&p.discount_max)
            || !NIGHT_DISCOUNT_MODES.contains(&p.discount_mode.as_str())
            || gkey.is_empty()
            || gkey.chars().count() > 80
            || !(1..=1_000_000).contains(&p.eligible_from_period)
        {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        if p.discount_min > p.discount_max {
            return Err(AppError::bad_request(t("night.invalidDiscountRange")));
        }
    }
    Ok(())
}

// ───────── User ─────────

async fn get_my_night_market(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(get_user_night_market(&st, user.id).await?))
}

async fn post_reveal_offer(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "night-reveal", &user.id.to_string(), 60, 60).await?;
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Json(reveal_night_offer(&st, user.id, id).await?))
}

async fn get_offer_quote(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(Json(night_checkout_quote(&st, user.id, id).await?))
}

// ───────── Admin ─────────

async fn admin_get_night_market(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(admin_night_market(&st).await?))
}

async fn admin_put_night_market(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(mut cfg): Json<NightConfig>,
) -> Result<Json<Value>, AppError> {
    for p in &mut cfg.prizes {
        p.name = p.name.trim().to_string();
        p.description = p.description.trim().to_string();
        p.group_key = p.group_key.trim().to_string();
    }
    validate_night_config(&cfg)?;
    let detail = format!("enabled={}; prizes={}", cfg.enabled, cfg.prizes.len());
    save_night_config(&st, cfg).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.night_market",
        Some(&detail),
    )
    .await;
    Ok(Json(admin_night_market(&st).await?))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/night-market", get(get_my_night_market))
        .route("/api/night-market/offers/{id}/reveal", post(post_reveal_offer))
        .route("/api/night-market/offers/{id}", get(get_offer_quote))
        .route(
            "/api/admin/night-market",
            get(admin_get_night_market).put(admin_put_night_market),
        )
}
