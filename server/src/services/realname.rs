use std::collections::BTreeMap;
use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{NaiveDate, Utc};
use regex::Regex;
use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey};
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use rsa::{RsaPrivateKey, RsaPublicKey};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::crypto::{hmac_sha256, random_bytes};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::services::models::RealNameRow;
use crate::settings::RealnameSettings;
use crate::state::AppState;

pub const ALIPAY_GATEWAY: &str = "https://openapi.alipay.com/gateway.do";
pub const CERTIFY_TTL_MS: i64 = 23 * 3_600_000;
pub const REUSE_MS: i64 = 30 * 60_000;

const WEIGHTS: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
const CHECK: &[u8; 11] = b"10X98765432";

pub fn normalize_id(id: &str) -> String {
    id.trim().to_ascii_uppercase()
}

pub fn id_number_error(raw: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let id = normalize_id(raw);
    if !RE.get_or_init(|| Regex::new(r"^\d{17}[\dX]$").unwrap()).is_match(&id) {
        return Some(t("realname.idFormat"));
    }
    let first = id.as_bytes()[0];
    if !(b'1'..=b'8').contains(&first) {
        return Some(t("realname.idRegion"));
    }
    let y: i32 = id[6..10].parse().unwrap_or(0);
    let m: u32 = id[10..12].parse().unwrap_or(0);
    let d: u32 = id[12..14].parse().unwrap_or(0);
    let Some(birth) = NaiveDate::from_ymd_opt(y, m, d) else {
        return Some(t("realname.idBirth"));
    };
    if y < 1900 || birth > Utc::now().date_naive() {
        return Some(t("realname.idBirth"));
    }
    let sum: u32 = WEIGHTS
        .iter()
        .enumerate()
        .map(|(i, w)| w * ((id.as_bytes()[i] - b'0') as u32))
        .sum();
    if CHECK[(sum % 11) as usize] != id.as_bytes()[17] {
        return Some(t("realname.idChecksum"));
    }
    None
}

pub fn real_name_error(raw: &str) -> Option<String> {
    static CN_RE: OnceLock<Regex> = OnceLock::new();
    static EN_RE: OnceLock<Regex> = OnceLock::new();
    let n = raw.trim();
    if CN_RE
        .get_or_init(|| Regex::new(r"^[\u{4e00}-\u{9fa5}]+([·•][\u{4e00}-\u{9fa5}]+)*$").unwrap())
        .is_match(n)
    {
        let chars_no_dot = n.chars().filter(|&c| c != '·' && c != '•').count();
        if chars_no_dot >= 2 && n.chars().count() <= 20 {
            return None;
        }
    }
    if EN_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z .'-]{1,49}$").unwrap())
        .is_match(n)
    {
        return None;
    }
    Some(t("realname.nameInvalid"))
}

pub fn mask_name(name: &str) -> String {
    let c: Vec<char> = name.trim().chars().collect();
    if c.is_empty() {
        return "*".into();
    }
    if c.len() <= 2 {
        return format!("{}*", c[0]);
    }
    format!("{}{}{}", c[0], "*".repeat(c.len() - 2), c[c.len() - 1])
}

pub fn mask_id(id: &str) -> String {
    if id.len() <= 7 {
        return "*".repeat(id.len());
    }
    format!("{}{}{}", &id[..3], "*".repeat(id.len() - 7), &id[id.len() - 4..])
}

pub fn id_number_hash(app_secret: &str, id: &str) -> String {
    let key = format!("realname:{app_secret}");
    hex::encode(hmac_sha256(key.as_bytes(), normalize_id(id).as_bytes()))
}

pub async fn is_real_name_approved(state: &AppState, user_id: i32) -> Result<bool, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT "status" FROM "RealNameVerification" WHERE "userId" = $1"#,
            db_params![user_id],
        )
        .await?;
    Ok(row.map(|r| r.str("status") == "APPROVED").unwrap_or(false))
}

// ───────── Alipay RSA2 Certify ─────────

#[derive(Debug, Clone)]
pub struct CertifyConfig {
    pub app_id: String,
    pub private_key: String,
    pub alipay_public_key: String,
    pub gateway: String,
    pub biz_code: String,
}

#[derive(Debug)]
pub struct AlipayError {
    pub message: String,
    pub code: String,
    pub sub_code: String,
}

impl AlipayError {
    pub fn new(message: impl Into<String>, code: impl Into<String>, sub_code: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: code.into(),
            sub_code: sub_code.into(),
        }
    }
}

pub fn certify_config(state: &AppState, s: &RealnameSettings) -> Option<CertifyConfig> {
    if !s.enabled || s.app_id.is_empty() || s.private_key_enc.is_empty() || s.alipay_public_key.is_empty() {
        return None;
    }
    let pk = state.crypto.decrypt(&s.private_key_enc).ok()?;
    Some(CertifyConfig {
        app_id: s.app_id.clone(),
        private_key: pk,
        alipay_public_key: s.alipay_public_key.clone(),
        gateway: if s.gateway.is_empty() {
            ALIPAY_GATEWAY.to_string()
        } else {
            s.gateway.clone()
        },
        biz_code: if s.biz_code.is_empty() {
            "FACE".to_string()
        } else {
            s.biz_code.clone()
        },
    })
}

fn wrap_pem(key: &str, label: &str) -> String {
    let k = key.trim();
    if k.contains("-----BEGIN") {
        return k.to_string();
    }
    let cleaned: String = k.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in cleaned.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----"));
    out
}

fn parse_rsa_private_key(key: &str) -> Result<RsaPrivateKey, String> {
    let pem_pkcs8 = wrap_pem(key, "PRIVATE KEY");
    if let Ok(k) = RsaPrivateKey::from_pkcs8_pem(&pem_pkcs8) {
        return Ok(k);
    }
    let pem_pkcs1 = wrap_pem(key, "RSA PRIVATE KEY");
    RsaPrivateKey::from_pkcs1_pem(&pem_pkcs1).map_err(|e| format!("invalid RSA private key: {e}"))
}

fn parse_rsa_public_key(key: &str) -> Result<RsaPublicKey, String> {
    let pem_spki = wrap_pem(key, "PUBLIC KEY");
    if let Ok(k) = RsaPublicKey::from_public_key_pem(&pem_spki) {
        return Ok(k);
    }
    let pem_pkcs1 = wrap_pem(key, "RSA PUBLIC KEY");
    RsaPublicKey::from_pkcs1_pem(&pem_pkcs1).map_err(|e| format!("invalid RSA public key: {e}"))
}

pub fn sign_params(params: &BTreeMap<String, String>, private_key: &str) -> Result<String, String> {
    let content = params
        .iter()
        .filter(|(k, v)| k.as_str() != "sign" && !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let pk = parse_rsa_private_key(private_key)?;
    let signing_key = SigningKey::<Sha256>::new(pk);
    let sig = signing_key.sign(content.as_bytes());
    Ok(STANDARD.encode(sig.to_bytes()))
}

fn verify_rsa2(public_key: &str, raw: &str, sign_b64: &str) -> bool {
    let Ok(pk) = parse_rsa_public_key(public_key) else {
        return false;
    };
    let Ok(sig_bytes) = STANDARD.decode(sign_b64.trim()) else {
        return false;
    };
    let Ok(sig) = Signature::try_from(sig_bytes.as_slice()) else {
        return false;
    };
    let vk = VerifyingKey::<Sha256>::new(pk);
    vk.verify(raw.as_bytes(), &sig).is_ok()
}

fn alipay_timestamp() -> String {
    let bj = Utc::now() + chrono::Duration::hours(8);
    bj.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn request_params(cfg: &CertifyConfig, method: &str, biz: &Value) -> Result<BTreeMap<String, String>, AlipayError> {
    let mut params = BTreeMap::new();
    params.insert("app_id".into(), cfg.app_id.clone());
    params.insert("method".into(), method.into());
    params.insert("format".into(), "JSON".into());
    params.insert("charset".into(), "utf-8".into());
    params.insert("sign_type".into(), "RSA2".into());
    params.insert("timestamp".into(), alipay_timestamp());
    params.insert("version".into(), "1.0".into());
    params.insert("biz_content".into(), biz.to_string());
    let sig = sign_params(&params, &cfg.private_key)
        .map_err(|e| AlipayError::new(e, "", ""))?;
    params.insert("sign".into(), sig);
    Ok(params)
}

pub fn raw_node<'a>(text: &'a str, node: &str) -> Option<&'a str> {
    let needle = format!("\"{node}\"");
    let at = text.find(&needle)?;
    let rest = &text[at + needle.len()..];
    let rel_start = rest.find('{')?;
    let start = at + needle.len() + rel_start;
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = start;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_str {
            if ch == b'\\' {
                i += 2;
                continue;
            } else if ch == b'"' {
                in_str = false;
            }
        } else if ch == b'"' {
            in_str = true;
        } else if ch == b'{' {
            depth += 1;
        } else if ch == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(&text[start..=i]);
            }
        }
        i += 1;
    }
    None
}

pub async fn call_alipay(
    state: &AppState,
    cfg: &CertifyConfig,
    method: &str,
    biz: &Value,
) -> Result<Value, AlipayError> {
    let params = request_params(cfg, method, biz)?;
    let form: Vec<(&String, &String)> = params.iter().collect();
    let text = state
        .http
        .post(&cfg.gateway)
        .header("content-type", "application/x-www-form-urlencoded;charset=utf-8")
        .form(&form)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| {
            AlipayError::new(
                t_vars("alipay.unreachable", &[("message", &e.to_string())]),
                "",
                "",
            )
        })?
        .text()
        .await
        .map_err(|e| {
            AlipayError::new(
                t_vars("alipay.unreachable", &[("message", &e.to_string())]),
                "",
                "",
            )
        })?;
    let node_name = format!("{}_response", method.replace('.', "_"));
    let raw = raw_node(&text, &node_name)
        .or_else(|| raw_node(&text, "error_response"))
        .ok_or_else(|| AlipayError::new(t("alipay.unrecognized"), "", ""))?;
    let body: Value =
        serde_json::from_str(raw).map_err(|_| AlipayError::new(t("alipay.unrecognized"), "", ""))?;
    let outer: Value =
        serde_json::from_str(&text).map_err(|_| AlipayError::new(t("alipay.unrecognized"), "", ""))?;
    let sign = outer.get("sign").and_then(|v| v.as_str());
    let ok = body.get("code").and_then(|v| v.as_str()) == Some("10000");
    if sign.is_some() || ok {
        let valid = sign
            .map(|s| verify_rsa2(&cfg.alipay_public_key, raw, s))
            .unwrap_or(false);
        if !valid {
            return Err(AlipayError::new(t("alipay.badSignature"), "", ""));
        }
    }
    if !ok {
        let msg = body
            .get("sub_msg")
            .or_else(|| body.get("msg"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");
        return Err(AlipayError::new(
            t_vars("alipay.error", &[("message", msg)]),
            body.get("code").and_then(|v| v.as_str()).unwrap_or(""),
            body.get("sub_code").and_then(|v| v.as_str()).unwrap_or(""),
        ));
    }
    Ok(body)
}

pub async fn initialize_certify(
    state: &AppState,
    cfg: &CertifyConfig,
    real_name: &str,
    id_number: &str,
    return_url: &str,
) -> Result<String, AlipayError> {
    let outer_order_no = format!(
        "PD{}{}",
        Utc::now().timestamp_millis(),
        hex::encode(random_bytes(4))
    );
    let biz = json!({
        "outer_order_no": outer_order_no,
        "biz_code": cfg.biz_code,
        "identity_param": {
            "identity_type": "CERT_INFO",
            "cert_type": "IDENTITY_CARD",
            "cert_name": real_name,
            "cert_no": id_number,
        },
        "merchant_config": { "return_url": return_url },
    });
    let r = call_alipay(state, cfg, "alipay.user.certify.open.initialize", &biz).await?;
    let cid = r
        .get("certify_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AlipayError::new(t("alipay.noCertifyId"), "", ""))?;
    Ok(cid.to_string())
}

pub fn certify_url(cfg: &CertifyConfig, certify_id: &str) -> Option<String> {
    let params = request_params(
        cfg,
        "alipay.user.certify.open.certify",
        &json!({ "certify_id": certify_id }),
    )
    .ok()?;
    let qs = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter())
        .finish();
    Some(format!("{}?{qs}", cfg.gateway))
}

pub async fn query_certify(
    state: &AppState,
    cfg: &CertifyConfig,
    certify_id: &str,
) -> Result<(bool, Option<String>), AlipayError> {
    let r = call_alipay(
        state,
        cfg,
        "alipay.user.certify.open.query",
        &json!({ "certify_id": certify_id }),
    )
    .await?;
    let passed = r.get("passed").and_then(|v| v.as_str()) == Some("T");
    let fail_reason = r
        .get("fail_reason")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    Ok((passed, fail_reason))
}

pub async fn refresh_certify(
    state: &AppState,
    user_id: i32,
    cfg: &CertifyConfig,
) -> Result<Option<RealNameRow>, AppError> {
    let v = state
        .db
        .query_opt(
            r#"SELECT * FROM "RealNameVerification" WHERE "userId" = $1"#,
            db_params![user_id],
        )
        .await?
        .map(|r| RealNameRow::from_row(&r));
    let Some(v) = v else {
        return Ok(None);
    };
    let Some(ref cid) = v.certify_id else {
        return Ok(Some(v));
    };
    if v.status != "PENDING" {
        return Ok(Some(v));
    }
    let now = Utc::now();
    if now.timestamp_millis() - v.submitted_at.timestamp_millis() >= CERTIFY_TTL_MS {
        state
            .db
            .execute(
                r#"UPDATE "RealNameVerification" SET "status" = 'REJECTED', "reason" = $1, "reviewedAt" = $2
                   WHERE "id" = $3 AND "status" = 'PENDING' AND "certifyId" = $4"#,
                db_params![t("realname.expired"), now, v.id, cid],
            )
            .await?;
        let refreshed = state
            .db
            .query_opt(
                r#"SELECT * FROM "RealNameVerification" WHERE "userId" = $1"#,
                db_params![user_id],
            )
            .await?
            .map(|r| RealNameRow::from_row(&r));
        return Ok(refreshed);
    }
    let (passed, _) = query_certify(state, cfg, cid)
        .await
        .map_err(|e| AppError::bad_request(e.message))?;
    if !passed {
        return Ok(Some(v));
    }
    let taken = state
        .db
        .query_opt(
            r#"SELECT "id" FROM "RealNameVerification" WHERE "idNumberHash" = $1 AND "userId" <> $2 AND "status" = 'APPROVED' LIMIT 1"#,
            db_params![v.id_number_hash, user_id],
        )
        .await?
        .is_some();
    if taken {
        state
            .db
            .execute(
                r#"UPDATE "RealNameVerification" SET "status" = 'REJECTED', "reason" = $1, "reviewedAt" = $2
                   WHERE "id" = $3 AND "status" = 'PENDING' AND "certifyId" = $4"#,
                db_params![t("realname.idTaken"), now, v.id, cid],
            )
            .await?;
    } else {
        state
            .db
            .execute(
                r#"UPDATE "RealNameVerification" SET "status" = 'APPROVED', "reason" = NULL, "reviewedAt" = $1
                   WHERE "id" = $2 AND "status" = 'PENDING' AND "certifyId" = $3"#,
                db_params![now, v.id, cid],
            )
            .await?;
    }
    let refreshed = state
        .db
        .query_opt(
            r#"SELECT * FROM "RealNameVerification" WHERE "userId" = $1"#,
            db_params![user_id],
        )
        .await?
        .map(|r| RealNameRow::from_row(&r));
    Ok(refreshed)
}
