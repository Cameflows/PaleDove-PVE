use std::collections::HashMap;
use std::time::Duration;

use axum::http::StatusCode;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::AppError;
use crate::i18n::t_vars;
use crate::state::AppState;

const KEY: &str = "fx:CNY";
const FRESH_MS: i64 = 3_600_000;
const STALE_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRates {
    at: i64,
    rates: HashMap<String, f64>,
}

async fn fetch_json(http: &reqwest::Client, url: &str) -> Result<Value, String> {
    let res = http
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status().as_u16()));
    }
    res.json::<Value>().await.map_err(|e| e.to_string())
}

async fn refresh_rates(state: &AppState) -> Result<StoredRates, AppError> {
    let mut errors = Vec::new();
    let urls = [
        ("https://open.er-api.com/v6/latest/CNY", true),
        ("https://api.frankfurter.app/latest?from=CNY", false),
    ];
    for (url, check_result) in urls {
        match fetch_json(&state.http, url).await {
            Ok(v) => {
                if check_result && v.get("result").and_then(|x| x.as_str()) != Some("success") {
                    errors.push(
                        v.get("error-type")
                            .and_then(|x| x.as_str())
                            .unwrap_or("bad response")
                            .to_string(),
                    );
                    continue;
                }
                if let Some(obj) = v.get("rates").and_then(|x| x.as_object()) {
                    let mut rates = HashMap::new();
                    for (k, rv) in obj {
                        if let Some(f) = rv.as_f64() {
                            rates.insert(k.to_ascii_uppercase(), f);
                        }
                    }
                    rates.insert("CNY".to_string(), 1.0);
                    let stored = StoredRates {
                        at: Utc::now().timestamp_millis(),
                        rates,
                    };
                    if let Ok(raw) = serde_json::to_string(&stored) {
                        let _ = state.kv.set_ex(KEY, &raw, STALE_SECS).await;
                    }
                    return Ok(stored);
                }
                errors.push("bad response".to_string());
            }
            Err(e) => errors.push(e),
        }
    }
    Err(AppError::new(
        StatusCode::BAD_GATEWAY,
        "FX_ERROR",
        t_vars("pay.fxFailed", &[("message", &errors.join("; "))]),
    ))
}

fn pick_rate(r: &StoredRates, currency: &str) -> Result<f64, AppError> {
    let up = currency.to_ascii_uppercase();
    match r.rates.get(&up).copied() {
        Some(v) if v.is_finite() && v > 0.0 => Ok(v),
        _ => Err(AppError::new(
            StatusCode::BAD_GATEWAY,
            "FX_ERROR",
            t_vars("pay.fxMissing", &[("currency", &up)]),
        )),
    }
}

pub async fn cny_rate(state: &AppState, currency: &str) -> Result<f64, AppError> {
    if currency.eq_ignore_ascii_case("CNY") {
        return Ok(1.0);
    }
    let hit = state
        .kv
        .get(KEY)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<StoredRates>(&s).ok());
    if let Some(ref h) = hit {
        if Utc::now().timestamp_millis() - h.at < FRESH_MS {
            return pick_rate(h, currency);
        }
    }
    match refresh_rates(state).await {
        Ok(r) => pick_rate(&r, currency),
        Err(e) => {
            if let Some(h) = hit {
                pick_rate(&h, currency)
            } else {
                Err(e)
            }
        }
    }
}

pub async fn peek_cny_rate(state: &AppState, currency: &str) -> Option<f64> {
    if currency.eq_ignore_ascii_case("CNY") {
        return Some(1.0);
    }
    let hit = state
        .kv
        .get(KEY)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<StoredRates>(&s).ok());
    if hit
        .as_ref()
        .is_none_or(|h| Utc::now().timestamp_millis() - h.at >= FRESH_MS)
    {
        let st = state.clone();
        tokio::spawn(async move {
            let _ = refresh_rates(&st).await;
        });
    }
    hit.and_then(|h| pick_rate(&h, currency).ok())
}
