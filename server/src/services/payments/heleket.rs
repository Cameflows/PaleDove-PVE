use std::time::Duration;

use axum::http::StatusCode;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::crypto::{constant_time_eq, md5_hex};
use crate::error::AppError;
use crate::i18n::t_vars;

const API: &str = "https://api.heleket.com/v1";
pub const HELEKET_PAID: &[&str] = &["paid", "paid_over"];

pub fn heleket_sign(body: &str, api_key: &str) -> String {
    let b64 = STANDARD.encode(body.as_bytes());
    md5_hex(format!("{b64}{api_key}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeleketInvoice {
    pub uuid: String,
    pub order_id: String,
    pub amount: String,
    pub currency: String,
    pub url: Option<String>,
    pub status: Option<String>,
    pub payment_status: Option<String>,
    pub is_final: Option<bool>,
}

async fn post_api(
    http: &reqwest::Client,
    merchant_id: &str,
    api_key: &str,
    path: &str,
    payload: Value,
) -> Result<HeleketInvoice, AppError> {
    let body = serde_json::to_string(&payload).map_err(AppError::internal)?;
    let sig = heleket_sign(&body, api_key);
    let res = http
        .post(format!("{API}{path}"))
        .header("merchant", merchant_id)
        .header("sign", sig)
        .header("content-type", "application/json")
        .body(body)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| AppError::new(StatusCode::BAD_GATEWAY, "HELEKET_ERROR", t_vars("pay.heleketError", &[("message", &e.to_string())])))?;
    let status = res.status();
    let val: Value = res.json().await.unwrap_or(Value::Null);
    if val.get("state").and_then(|s| s.as_i64()) != Some(0)
        || val.get("result").is_none_or(|v| v.is_null())
    {
        let msg = val
            .get("message")
            .and_then(|m| m.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "HELEKET_ERROR", t_vars("pay.heleketError", &[("message", &msg)])));
    }
    serde_json::from_value(val["result"].clone()).map_err(AppError::internal)
}

pub async fn create_invoice(
    http: &reqwest::Client,
    merchant_id: &str,
    api_key: &str,
    order_id: &str,
    amount: &str,
    currency: &str,
    lifetime: i32,
    url_callback: &str,
    url_return: &str,
    url_success: &str,
) -> Result<HeleketInvoice, AppError> {
    post_api(
        http,
        merchant_id,
        api_key,
        "/payment",
        json!({
            "amount": amount,
            "currency": currency,
            "order_id": order_id,
            "url_callback": url_callback,
            "url_return": url_return,
            "url_success": url_success,
            "lifetime": lifetime,
        }),
    )
    .await
}

pub async fn query_info(
    http: &reqwest::Client,
    merchant_id: &str,
    api_key: &str,
    order_id: &str,
) -> Result<HeleketInvoice, AppError> {
    post_api(
        http,
        merchant_id,
        api_key,
        "/payment/info",
        json!({ "order_id": order_id }),
    )
    .await
}

pub fn verify_heleket_webhook(body: &Value, api_key: &str) -> bool {
    let Some(obj) = body.as_object() else { return false };
    let Some(sign) = obj.get("sign").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return false;
    };
    let mut stripped = obj.clone();
    stripped.remove("sign");
    let raw = serde_json::to_string(&Value::Object(stripped)).unwrap_or_default();
    let escaped = raw.replace('/', r"\/");
    let want = sign.to_ascii_lowercase();
    [escaped, raw].iter().any(|candidate| {
        let got = heleket_sign(candidate, api_key);
        constant_time_eq(got.as_bytes(), want.as_bytes())
    })
}
