use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::settings::default_setting_json;
use crate::state::AppState;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupNotice {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub revision: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupPromotion {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub image_url: String,
    #[serde(default)]
    pub plan_id: Option<i32>,
    #[serde(default)]
    pub revision: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupsSettings {
    #[serde(default)]
    pub notice: PopupNotice,
    #[serde(default)]
    pub promotion: PopupPromotion,
}

async fn load_popups(state: &AppState, fresh: bool) -> PopupsSettings {
    let v = state
        .settings
        .get_setting("popups", fresh)
        .await
        .unwrap_or_else(|_| default_setting_json("popups"));
    serde_json::from_value(v).unwrap_or_default()
}

async fn sale_plan_exists(state: &AppState, id: i32) -> Result<bool, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT pl."id" FROM "Plan" pl
               INNER JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE pl."id" = $1 AND pl."enabled" = true AND pr."enabled" = true"#,
            db_params![id],
        )
        .await?;
    Ok(row.is_some())
}

pub async fn admin_popup_settings(state: &AppState) -> Result<Value, AppError> {
    let popups = load_popups(state, false).await;
    let plan_rows = state
        .db
        .query_all(
            r#"SELECT pl."id", pl."name", pr."name" AS "productName"
               FROM "Plan" pl
               INNER JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE pl."enabled" = true AND pr."enabled" = true
               ORDER BY pl."sortOrder" ASC, pl."id" ASC"#,
            db_params![],
        )
        .await?;
    let plans: Vec<Value> = plan_rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.i32("id"),
                "name": r.str("name"),
                "productName": r.str("productName"),
            })
        })
        .collect();
    Ok(json!({
        "notice": popups.notice,
        "promotion": popups.promotion,
        "plans": plans,
    }))
}

pub async fn save_popup_notice(
    state: &AppState,
    enabled: bool,
    title: String,
    content: String,
) -> Result<PopupNotice, AppError> {
    state
        .kv
        .with_app_lock("settings:popups", 10_000, || async {
            let cur = load_popups(state, true).await.notice;
            let changed = cur.title != title || cur.content != content;
            let next = PopupNotice {
                enabled: enabled && !content.is_empty(),
                title,
                content,
                revision: if changed {
                    Uuid::new_v4().to_string()
                } else {
                    cur.revision
                },
            };
            state
                .settings
                .set_setting("popups", json!({ "notice": next }))
                .await
                .map_err(AppError::internal)?;
            Ok(next)
        })
        .await
}

pub async fn save_popup_promotion(
    state: &AppState,
    enabled: bool,
    title: String,
    image_url: String,
    plan_id: Option<i32>,
) -> Result<PopupPromotion, AppError> {
    if enabled && image_url.is_empty() {
        return Err(AppError::bad_request(t("popup.imageRequired")));
    }
    if enabled {
        if let Some(pid) = plan_id {
            if !sale_plan_exists(state, pid).await? {
                return Err(AppError::bad_request(t("popup.planUnavailable")));
            }
        }
    }
    state
        .kv
        .with_app_lock("settings:popups", 10_000, || async {
            let cur = load_popups(state, true).await.promotion;
            let changed = cur.title != title || cur.image_url != image_url || cur.plan_id != plan_id;
            let next = PopupPromotion {
                enabled,
                title,
                image_url,
                plan_id,
                revision: if changed {
                    Uuid::new_v4().to_string()
                } else {
                    cur.revision
                },
            };
            state
                .settings
                .set_setting("popups", json!({ "promotion": next }))
                .await
                .map_err(AppError::internal)?;
            Ok(next)
        })
        .await
}

pub async fn public_popups(state: &AppState) -> Result<Value, AppError> {
    let popups = load_popups(state, false).await;
    let show_promo = popups.promotion.enabled
        && !popups.promotion.image_url.is_empty()
        && match popups.promotion.plan_id {
            None => true,
            Some(pid) => sale_plan_exists(state, pid).await?,
        };
    Ok(json!({
        "notice": if popups.notice.enabled && !popups.notice.content.is_empty() {
            Some(popups.notice)
        } else {
            None
        },
        "promotion": if show_promo { Some(popups.promotion) } else { None },
    }))
}
