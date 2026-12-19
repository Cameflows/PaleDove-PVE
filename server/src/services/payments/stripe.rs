use std::time::Duration;

use axum::http::StatusCode;
use chrono::Utc;
use serde::Deserialize;
use serde_json::Value;

use crate::crypto::{constant_time_eq, hmac_sha256_hex};
use crate::error::AppError;
use crate::i18n::{t, t_vars};

const API: &str = "https://api.stripe.com/v1";

pub const ZERO_DECIMAL_CURRENCIES: &[&str] = &[
    "BIF", "CLP", "DJF", "GNF", "JPY", "KMF", "KRW", "MGA",
    "PYG", "RWF", "UGX", "VND", "VUV", "XAF", "XOF", "XPF",
];

pub fn stripe_decimals(currency: &str) -> u32 {
    if ZERO_DECIMAL_CURRENCIES.contains(&currency.to_ascii_uppercase().as_str()) {
        0
    } else {
        2
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct StripeSession {
    pub id: String,
    pub url: Option<String>,
    pub status: Option<String>,
    #[serde(default)]
    pub payment_status: Option<String>,
    pub amount_total: Option<i64>,
    pub currency: Option<String>,
    pub client_reference_id: Option<String>,
    pub payment_intent: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StripeEvent {
    pub id: String,
    pub r#type: String,
    pub data: StripeEventData,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StripeEventData {
    pub object: Value,
}

pub async fn create_checkout(
    http: &reqwest::Client,
    secret_key: &str,
    out_trade_no: &str,
    name: &str,
    currency: &str,
    minor_amount: i64,
    success_url: &str,
    cancel_url: &str,
    email: Option<&str>,
) -> Result<(String, String), AppError> {
    let expires_at = (Utc::now().timestamp() + 31 * 60).to_string();
    let mut form = vec![
        ("mode", "payment".to_string()),
        ("client_reference_id", out_trade_no.to_string()),
        ("metadata[payment_no]", out_trade_no.to_string()),
        ("success_url", success_url.to_string()),
        ("cancel_url", cancel_url.to_string()),
        ("expires_at", expires_at),
        ("line_items[0][quantity]", "1".to_string()),
        ("line_items[0][price_data][currency]", currency.to_ascii_lowercase()),
        ("line_items[0][price_data][unit_amount]", minor_amount.to_string()),
        ("line_items[0][price_data][product_data][name]", name.to_string()),
    ];
    if let Some(em) = email.filter(|s| !s.is_empty()) {
        form.push(("customer_email", em.to_string()));
    }
    let res = http
        .post(format!("{API}/checkout/sessions"))
        .bearer_auth(secret_key)
        .form(&form)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| AppError::new(StatusCode::BAD_GATEWAY, "STRIPE_ERROR", t_vars("pay.stripeError", &[("message", &e.to_string())])))?;
    let status = res.status();
    let val: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "STRIPE_ERROR", t_vars("pay.stripeError", &[("message", &msg)])));
    }
    let session: StripeSession = serde_json::from_value(val).map_err(AppError::internal)?;
    let url = session.url.ok_or_else(|| AppError::new(StatusCode::BAD_GATEWAY, "STRIPE_ERROR", t("pay.stripeNoUrl")))?;
    Ok((session.id, url))
}

pub async fn retrieve_session(
    http: &reqwest::Client,
    secret_key: &str,
    id: &str,
) -> Result<StripeSession, AppError> {
    let res = http
        .get(format!("{API}/checkout/sessions/{}", urlencoding::encode(id)))
        .bearer_auth(secret_key)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| AppError::new(StatusCode::BAD_GATEWAY, "STRIPE_ERROR", t_vars("pay.stripeError", &[("message", &e.to_string())])))?;
    let status = res.status();
    let val: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "STRIPE_ERROR", t_vars("pay.stripeError", &[("message", &msg)])));
    }
    serde_json::from_value(val).map_err(AppError::internal)
}

pub fn verify_stripe_webhook(
    raw_body: &str,
    header: Option<&str>,
    secret: &str,
    tolerance_sec: i64,
) -> Result<StripeEvent, String> {
    let header = header.ok_or("missing Stripe-Signature")?;
    let mut ts: Option<&str> = None;
    let mut sigs: Vec<&str> = Vec::new();
    for part in header.split(',') {
        let Some((k, v)) = part.trim().split_once('=') else { continue };
        if k == "t" {
            ts = Some(v);
        } else if k == "v1" {
            sigs.push(v);
        }
    }
    let ts = ts.ok_or("malformed Stripe-Signature")?;
    if sigs.is_empty() {
        return Err("malformed Stripe-Signature".to_string());
    }
    let ts_num: i64 = ts.parse().map_err(|_| "malformed Stripe-Signature")?;
    if (Utc::now().timestamp() - ts_num).abs() > tolerance_sec {
        return Err("Stripe event expired".to_string());
    }
    let signed = format!("{ts}.{raw_body}");
    let want = hmac_sha256_hex(secret.as_bytes(), signed.as_bytes());
    if !sigs
        .iter()
        .any(|s| constant_time_eq(s.as_bytes(), want.as_bytes()))
    {
        return Err("invalid Stripe signature".to_string());
    }
    serde_json::from_str::<StripeEvent>(raw_body).map_err(|e| e.to_string())
}
