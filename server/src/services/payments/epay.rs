use std::collections::BTreeMap;
use std::time::Duration;

use axum::http::StatusCode;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::Utc;
use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::crypto::{constant_time_eq, md5_hex, Crypto};
use crate::error::AppError;
use crate::i18n::{t, t_vars};

pub type EpayParams = BTreeMap<String, String>;

#[derive(Debug, Clone)]
pub struct EpayConfig {
    pub version: String, // "v1" | "v2"
    pub mode: String,    // "submit" | "api"
    pub api_url: String,
    pub pid: String,
    pub key_enc: String,
    pub merchant_private_key_enc: String,
    pub platform_public_key: String,
}

pub fn sign_content(params: &EpayParams) -> String {
    params
        .iter()
        .filter(|(k, v)| k.as_str() != "sign" && k.as_str() != "sign_type" && !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn sign_v1(params: &EpayParams, key: &str) -> String {
    md5_hex(format!("{}{}", sign_content(params), key))
}

fn wrap_pem(raw: &str, label: &str) -> String {
    let k = raw.trim();
    if k.contains("-----BEGIN") {
        return k.to_string();
    }
    let clean: String = k.chars().filter(|c| !c.is_whitespace()).collect();
    let lines: Vec<&str> = clean
        .as_bytes()
        .chunks(64)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----", lines.join("\n"))
}

pub fn sign_v2(params: &EpayParams, private_key_raw: &str) -> Result<String, AppError> {
    let pem = wrap_pem(private_key_raw, "PRIVATE KEY");
    let key = RsaPrivateKey::from_pkcs8_pem(&pem)
        .or_else(|_| RsaPrivateKey::from_pkcs1_pem(&wrap_pem(private_key_raw, "RSA PRIVATE KEY")))
        .map_err(|e| AppError::internal(format!("epay rsa private key: {e}")))?;
    let signing = SigningKey::<Sha256>::new(key);
    let sig = signing.sign(sign_content(params).as_bytes());
    Ok(STANDARD.encode(sig.to_bytes()))
}

pub fn validate_public_key_pem(public_key_raw: &str) -> bool {
    let pem = wrap_pem(public_key_raw, "PUBLIC KEY");
    RsaPublicKey::from_public_key_pem(&pem)
        .or_else(|_| RsaPublicKey::from_pkcs1_pem(&wrap_pem(public_key_raw, "RSA PUBLIC KEY")))
        .is_ok()
}

pub fn verify_v2(params: &EpayParams, public_key_raw: &str) -> bool {
    let Some(sig_b64) = params.get("sign").filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(sig_bytes) = STANDARD.decode(sig_b64) else {
        return false;
    };
    let Ok(sig) = Signature::try_from(sig_bytes.as_slice()) else {
        return false;
    };
    let pem = wrap_pem(public_key_raw, "PUBLIC KEY");
    let Ok(key) = RsaPublicKey::from_public_key_pem(&pem)
        .or_else(|_| RsaPublicKey::from_pkcs1_pem(&wrap_pem(public_key_raw, "RSA PUBLIC KEY")))
    else {
        return false;
    };
    let verifying = VerifyingKey::<Sha256>::new(key);
    verifying.verify(sign_content(params).as_bytes(), &sig).is_ok()
}

pub fn epay_base(api_url: &str) -> String {
    let mut s = api_url.trim().trim_end_matches('/').to_string();
    for suffix in ["/submit.php", "/mapi.php", "/api.php"] {
        if s.to_ascii_lowercase().ends_with(suffix) {
            s.truncate(s.len() - suffix.len());
            break;
        }
    }
    s
}

async fn post_form(http: &reqwest::Client, url: &str, params: &EpayParams) -> Result<Value, AppError> {
    let res = http
        .post(url)
        .form(params)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", e.to_string()))?;
    let text = res.text().await.unwrap_or_default();
    serde_json::from_str(&text).map_err(|_| {
        AppError::new(
            StatusCode::BAD_GATEWAY,
            "EPAY_ERROR",
            t_vars(
                "pay.epayBadResponse",
                &[("text", &text.chars().take(200).collect::<String>())],
            ),
        )
    })
}

fn value_to_params(val: &Value) -> EpayParams {
    let mut out = EpayParams::new();
    if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            if !s.is_empty() {
                out.insert(k.clone(), s);
            }
        }
    }
    out
}

pub async fn create_payment(
    http: &reqwest::Client,
    crypto: &Crypto,
    cfg: &EpayConfig,
    out_trade_no: &str,
    name: &str,
    money: &str,
    pay_type: &str,
    notify_url: &str,
    return_url: &str,
    client_ip: &str,
    device: &str,
) -> Result<Value, AppError> {
    let mut common = EpayParams::new();
    common.insert("pid".to_string(), cfg.pid.clone());
    common.insert("type".to_string(), pay_type.to_string());
    common.insert("out_trade_no".to_string(), out_trade_no.to_string());
    common.insert("notify_url".to_string(), notify_url.to_string());
    common.insert("return_url".to_string(), return_url.to_string());
    common.insert("name".to_string(), name.to_string());
    common.insert("money".to_string(), money.to_string());

    let root = epay_base(&cfg.api_url);

    if cfg.version == "v1" {
        let key = crypto.decrypt(&cfg.key_enc).map_err(AppError::internal)?;
        if cfg.mode == "submit" {
            let sig = sign_v1(&common, &key);
            common.insert("sign".to_string(), sig);
            common.insert("sign_type".to_string(), "MD5".to_string());
            let qs: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(common.iter())
                .finish();
            return Ok(json!({ "kind": "redirect", "url": format!("{root}/submit.php?{qs}") }));
        }
        common.insert("clientip".to_string(), client_ip.to_string());
        common.insert("device".to_string(), device.to_string());
        let sig = sign_v1(&common, &key);
        common.insert("sign".to_string(), sig);
        common.insert("sign_type".to_string(), "MD5".to_string());
        let r = post_form(http, &format!("{root}/mapi.php"), &common).await?;
        let code = r.get("code").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
        if code != Some(1) {
            let msg = r
                .get("msg")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| r.to_string());
            return Err(AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", t_vars("pay.epayOrderFailed", &[("message", &msg)])));
        }
        if let Some(u) = r.get("payurl").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            return Ok(json!({ "kind": "redirect", "url": u }));
        }
        if let Some(q) = r.get("qrcode").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            return Ok(json!({ "kind": "qrcode", "content": q }));
        }
        if let Some(u) = r.get("urlscheme").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            return Ok(json!({ "kind": "redirect", "url": u }));
        }
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", t("pay.epayNoUrl")));
    }

    // v2
    let priv_key = crypto
        .decrypt(&cfg.merchant_private_key_enc)
        .map_err(AppError::internal)?;
    if cfg.mode == "submit" {
        common.insert("timestamp".to_string(), Utc::now().timestamp().to_string());
        let sig = sign_v2(&common, &priv_key)?;
        common.insert("sign".to_string(), sig);
        common.insert("sign_type".to_string(), "RSA".to_string());
        return Ok(json!({
            "kind": "form",
            "action": format!("{root}/api/pay/submit"),
            "fields": common,
        }));
    }
    common.insert("method".to_string(), "web".to_string());
    common.insert("device".to_string(), device.to_string());
    common.insert("clientip".to_string(), client_ip.to_string());
    common.insert("timestamp".to_string(), Utc::now().timestamp().to_string());
    let sig = sign_v2(&common, &priv_key)?;
    common.insert("sign".to_string(), sig);
    common.insert("sign_type".to_string(), "RSA".to_string());

    let r = post_form(http, &format!("{root}/api/pay/create"), &common).await?;
    let code = r.get("code").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
    if code != Some(0) {
        let msg = r
            .get("msg")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| r.to_string());
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", t_vars("pay.epayOrderFailed", &[("message", &msg)])));
    }
    if r.get("sign").and_then(|v| v.as_str()).is_some() && !cfg.platform_public_key.is_empty() {
        let rp = value_to_params(&r);
        if !verify_v2(&rp, &cfg.platform_public_key) {
            return Err(AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", t("pay.epayBadSign")));
        }
    }
    let pay_type_res = r.get("pay_type").and_then(|v| v.as_str()).unwrap_or("");
    let pay_info = r.get("pay_info").and_then(|v| v.as_str()).unwrap_or("");
    match pay_type_res {
        "jump" | "urlscheme" => Ok(json!({ "kind": "redirect", "url": pay_info })),
        "qrcode" => Ok(json!({ "kind": "qrcode", "content": pay_info })),
        "html" => Ok(json!({ "kind": "html", "html": pay_info })),
        other => {
            if pay_info.starts_with("http://") || pay_info.starts_with("https://") {
                Ok(json!({ "kind": "redirect", "url": pay_info }))
            } else {
                Err(AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", t_vars("pay.epayUnsupported", &[("type", other)])))
            }
        }
    }
}

pub fn verify_notify(crypto: &Crypto, cfg: &EpayConfig, params: &EpayParams) -> bool {
    if params.get("pid").map(String::as_str).unwrap_or("") != cfg.pid {
        return false;
    }
    if cfg.version == "v1" {
        let Ok(key) = crypto.decrypt(&cfg.key_enc) else { return false };
        let Some(sig) = params.get("sign").filter(|s| !s.is_empty()) else { return false };
        let expected = sign_v1(params, &key);
        return constant_time_eq(expected.as_bytes(), sig.to_ascii_lowercase().as_bytes());
    }
    if cfg.platform_public_key.is_empty() {
        return false;
    }
    let Some(ts) = params.get("timestamp").and_then(|s| s.parse::<i64>().ok()) else {
        return false;
    };
    if ts <= 0 || (Utc::now().timestamp() - ts).abs() > 3600 {
        return false;
    }
    verify_v2(params, &cfg.platform_public_key)
}

pub async fn query_paid(
    http: &reqwest::Client,
    crypto: &Crypto,
    cfg: &EpayConfig,
    out_trade_no: &str,
) -> Result<(bool, Option<String>, Option<String>, Value), AppError> {
    let root = epay_base(&cfg.api_url);
    if cfg.version == "v1" {
        let key = crypto.decrypt(&cfg.key_enc).map_err(AppError::internal)?;
        let qs: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("act", "order"),
                ("pid", cfg.pid.as_str()),
                ("key", key.as_str()),
                ("out_trade_no", out_trade_no),
            ])
            .finish();
        let res = http
            .get(format!("{root}/api.php?{qs}"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| AppError::internal(e.to_string()))?;
        let r: Value = res.json().await.unwrap_or(Value::Null);
        let code = r.get("code").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
        let status = r.get("status").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
        let paid = code == Some(1) && status == Some(1);
        let trade_no = r.get("trade_no").and_then(|v| v.as_str()).map(ToString::to_string);
        let money = r.get("money").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_f64().map(|f| format!("{f:.2}"))));
        return Ok((paid, trade_no, money, r));
    }
    let priv_key = crypto
        .decrypt(&cfg.merchant_private_key_enc)
        .map_err(AppError::internal)?;
    let mut p = EpayParams::new();
    p.insert("pid".to_string(), cfg.pid.clone());
    p.insert("out_trade_no".to_string(), out_trade_no.to_string());
    p.insert("timestamp".to_string(), Utc::now().timestamp().to_string());
    let sig = sign_v2(&p, &priv_key)?;
    p.insert("sign".to_string(), sig);
    p.insert("sign_type".to_string(), "RSA".to_string());
    let r = post_form(http, &format!("{root}/api/pay/query"), &p).await?;
    if !cfg.platform_public_key.is_empty() {
        let rp = value_to_params(&r);
        if !verify_v2(&rp, &cfg.platform_public_key) {
            return Err(AppError::new(StatusCode::BAD_GATEWAY, "EPAY_ERROR", t("pay.epayBadSign")));
        }
    }
    let code = r.get("code").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
    let status = r.get("status").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
    let paid = code == Some(0) && status == Some(1);
    let trade_no = r.get("trade_no").and_then(|v| v.as_str()).map(ToString::to_string);
    let money = r.get("money").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_f64().map(|f| format!("{f:.2}"))));
    Ok((paid, trade_no, money, r))
}
