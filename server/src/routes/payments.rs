use std::collections::BTreeMap;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::crypto::random_id;
use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{check_rate_limit, log_activity, AdminUser, ConsoleUser, ReqCtx};
use crate::services::models::PaymentRow;
use crate::services::payments::epay::{sign_v2, EpayParams};
use crate::services::payments::fx::cny_rate;
use crate::services::payments::stripe::verify_stripe_webhook;
use crate::services::payments::{
    admin_complete_payment, confirm_heleket_order, confirm_stripe_session, create_payment,
    expire_stale_payments, handle_epay_notify, masked_channel, pay_channels, payment_callbacks,
    payment_name_lookup, payment_options, refresh_payment, save_pay_channels,
    stripe_webhook_secrets, verify_heleket_notify, EpayMethodCfg, PayChannelConfig, EPAY_METHODS,
};
use crate::services::serializers::to_payment;
use crate::shared::money_str;
use crate::state::AppState;

const PAYMENT_STATUSES: &[&str] = &["PENDING", "PAID", "EXPIRED", "FAILED"];

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}

// ───────── User Payment Endpoints ─────────

async fn get_payment_options(
    State(st): State<AppState>,
    ConsoleUser(_): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(payment_options(&st).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserPaymentsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
}

async fn list_user_payments(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Query(q): Query<UserPaymentsQuery>,
) -> Result<Json<Value>, AppError> {
    let _ = expire_stale_payments(&st).await;
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut conds = vec![r#""userId" = $1"#.to_string()];
    let mut params: Vec<Param> = vec![Param::from(user.id)];
    if let Some(s) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !PAYMENT_STATUSES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#""status" = ${}"#, params.len()));
    }
    let where_sql = conds.join(" AND ");
    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" FROM "Payment" WHERE {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");
    let offset = (page - 1) * page_size;
    params.push(Param::from(page_size));
    let p_lim = format!("${}", params.len());
    params.push(Param::from(offset));
    let p_off = format!("${}", params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT * FROM "Payment" WHERE {where_sql} ORDER BY "id" DESC LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &params,
        )
        .await?;
    let mut items = Vec::with_capacity(rows.len());
    for r in &rows {
        let p = PaymentRow::from_row(r);
        let (method_name, channel_name) = payment_name_lookup(&st, &p).await;
        items.push(to_payment(&p, &method_name, channel_name.as_deref(), None));
    }
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatePaymentBody {
    channel_id: String,
    method: String,
    amount: Value,
    #[serde(default = "default_pc")]
    device: String,
}

fn default_pc() -> String {
    "pc".to_string()
}

async fn post_create_payment(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<CreatePaymentBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "payment-create", &user.id.to_string(), 10, 60).await?;
    let cid = body.channel_id.trim();
    let method = body.method.trim();
    if cid.is_empty() || cid.len() > 64 || method.is_empty() || method.len() > 16 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !matches!(body.device.as_str(), "pc" | "mobile") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let amount = match &body.amount {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|&a| a.is_finite() && a > 0.0)
    .ok_or_else(|| AppError::bad_request(t("v.amount")))?;

    let base = ctx.0.panel_url(&st);
    let result = create_payment(
        &st,
        user.id,
        &user.email,
        cid,
        method,
        amount,
        &body.device,
        &base,
        &ctx.0.ip,
    )
    .await?;
    let fee_s = result.get("fee").and_then(|v| v.as_str()).unwrap_or("0");
    let fee_f: f64 = fee_s.parse().unwrap_or(0.0);
    let fee_tag = if fee_f > 0.0 {
        format!(" (+{fee_s})")
    } else {
        String::new()
    };
    let amt_s = result.get("amount").and_then(|v| v.as_str()).unwrap_or("");
    let no_s = result.get("no").and_then(|v| v.as_str()).unwrap_or("");
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "billing.recharge_create",
        Some(&format!("{method} {amt_s}{fee_tag} {no_s}")),
    )
    .await;
    Ok(Json(result))
}

async fn get_user_payment(
    State(st): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Path(no): Path<String>,
) -> Result<Json<Value>, AppError> {
    if no.is_empty() || no.len() > 64 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let row = st
        .db
        .query_opt(
            r#"SELECT * FROM "Payment" WHERE "no" = $1 AND "userId" = $2"#,
            db_params![no, user.id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("pay.notFound")))?;
    let payment = PaymentRow::from_row(&row);
    let fresh = refresh_payment(&st, payment).await;
    let (method_name, channel_name) = payment_name_lookup(&st, &fresh).await;
    Ok(Json(to_payment(
        &fresh,
        &method_name,
        channel_name.as_deref(),
        None,
    )))
}

// ───────── Public Gateway Webhooks / Callbacks ─────────

async fn stripe_webhook(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let secrets = stripe_webhook_secrets(&st).await;
    if secrets.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "STRIPE_NOT_CONFIGURED" })),
        )
            .into_response();
    }
    let raw = String::from_utf8_lossy(&body);
    let sig_header = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok());
    let mut verified: Option<(String, crate::services::payments::stripe::StripeEvent)> = None;
    let mut last_err = String::new();
    for (cid, secret) in &secrets {
        match verify_stripe_webhook(&raw, sig_header, secret, 300) {
            Ok(ev) => {
                verified = Some((cid.clone(), ev));
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let Some((matched_cid, event)) = verified else {
        tracing::warn!("stripe webhook rejected: {last_err}");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "INVALID_SIGNATURE" })),
        )
            .into_response();
    };
    if matches!(
        event.r#type.as_str(),
        "checkout.session.completed" | "checkout.session.async_payment_succeeded"
    ) {
        let Ok(session) = serde_json::from_value::<crate::services::payments::stripe::StripeSession>(
            event.data.object,
        ) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "INVALID_PAYLOAD" })),
            )
                .into_response();
        };
        if let Err(e) = confirm_stripe_session(&st, &session, Some(&matched_cid)).await {
            tracing::error!("stripe webhook failed: {}", e.message);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "FAILED" })),
            )
                .into_response();
        }
    }
    Json(json!({ "received": true })).into_response()
}

async fn heleket_notify(State(st): State<AppState>, body: Bytes) -> Response {
    let val: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    if !verify_heleket_notify(&st, &val).await {
        tracing::warn!(
            order_id = ?val.get("order_id"),
            "heleket notify rejected"
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "INVALID_SIGNATURE" })),
        )
            .into_response();
    }
    let order_id = val.get("order_id").and_then(|v| v.as_str()).unwrap_or("");
    if let Err(e) = confirm_heleket_order(&st, order_id).await {
        tracing::error!("heleket notify failed: {}", e.message);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "FAILED" })),
        )
            .into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

fn parse_epay_params(
    method: &Method,
    query: &BTreeMap<String, String>,
    body: &Bytes,
) -> EpayParams {
    if *method == Method::POST && !body.is_empty() {
        let mut map = BTreeMap::new();
        for (k, v) in url::form_urlencoded::parse(body) {
            map.insert(k.into_owned(), v.into_owned());
        }
        if !map.is_empty() {
            return map;
        }
    }
    query.clone()
}

async fn epay_notify(
    State(st): State<AppState>,
    method: Method,
    Query(query): Query<BTreeMap<String, String>>,
    body: Bytes,
) -> Response {
    let params = parse_epay_params(&method, &query, &body);
    match handle_epay_notify(&st, &params).await {
        Ok(Some(_)) => (
            StatusCode::OK,
            [("content-type", "text/plain; charset=utf-8")],
            "success",
        )
            .into_response(),
        Ok(None) => {
            tracing::warn!("epay notify rejected");
            (
                StatusCode::OK,
                [("content-type", "text/plain; charset=utf-8")],
                "fail",
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("epay notify failed: {}", e.message);
            (
                StatusCode::OK,
                [("content-type", "text/plain; charset=utf-8")],
                "fail",
            )
                .into_response()
        }
    }
}

async fn epay_return(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Query(params): Query<BTreeMap<String, String>>,
) -> Redirect {
    let payment = match handle_epay_notify(&st, &params).await {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("epay return failed: {}", e.message);
            None
        }
    };
    let base = ctx.0.panel_url(&st);
    static NO_RE: OnceLock<Regex> = OnceLock::new();
    let re = NO_RE.get_or_init(|| Regex::new(r"^P\d{20}$").unwrap());
    let no = payment
        .map(|p| p.no)
        .or_else(|| {
            params
                .get("out_trade_no")
                .filter(|s| re.is_match(s))
                .cloned()
        })
        .unwrap_or_default();
    let dest = if no.is_empty() {
        format!("{base}/console/billing")
    } else {
        format!("{base}/console/billing?payment={no}")
    };
    Redirect::temporary(&dest)
}

// ───────── Admin: Payment Channels & Payments ─────────

async fn channels_view(st: &AppState, base: &str) -> Result<Value, AppError> {
    let chs = pay_channels(st).await?;
    let masked: Vec<Value> = chs.iter().map(masked_channel).collect();
    Ok(json!({
        "channels": masked,
        "urls": payment_callbacks(base),
    }))
}

fn valid_currency(s: &str) -> Result<String, AppError> {
    let t_s = s.trim();
    if t_s.len() != 3 || !t_s.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(AppError::bad_request(t("pay.currencyFormat")));
    }
    Ok(t_s.to_ascii_uppercase())
}

fn parse_percent(v: Option<&Value>) -> Result<f64, AppError> {
    let n = v
        .and_then(|x| x.as_f64())
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    if !n.is_finite() || n < 0.0 {
        return Err(AppError::bad_request(t("pay.feeNegative")));
    }
    if n > 100.0 {
        return Err(AppError::bad_request(t("pay.feeMax")));
    }
    Ok(n)
}

fn enc_secret(
    st: &AppState,
    plain: Option<&str>,
    current: Option<&str>,
) -> Result<String, AppError> {
    if let Some(p) = plain.map(str::trim).filter(|s| !s.is_empty()) {
        st.crypto.encrypt(p).map_err(AppError::internal)
    } else {
        Ok(current.unwrap_or("").to_string())
    }
}

fn build_channel_from_body(
    st: &AppState,
    id: String,
    obj: &serde_json::Map<String, Value>,
    cur: Option<&PayChannelConfig>,
) -> Result<(PayChannelConfig, Option<String>, Option<String>), AppError> {
    let ty = obj
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 32)
        .ok_or_else(|| AppError::bad_request(t("pay.nameRequired")))?
        .to_string();
    let enabled = obj
        .get("enabled")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let sort = obj
        .get("sort")
        .and_then(|v| v.as_i64())
        .filter(|&s| (0..=9999).contains(&s))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))? as i32;
    let min_amount = obj
        .get("minAmount")
        .and_then(|v| v.as_f64())
        .filter(|&x| x.is_finite() && x >= 0.01 && x <= 1_000_000.0)
        .ok_or_else(|| AppError::bad_request(t("pay.minAmountMin")))?;
    let max_amount = obj
        .get("maxAmount")
        .and_then(|v| v.as_f64())
        .filter(|&x| x.is_finite() && (0.0..=10_000_000.0).contains(&x))
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let fee_fixed = obj
        .get("feeFixed")
        .and_then(|v| v.as_f64())
        .filter(|&x| x.is_finite() && (0.0..=10_000.0).contains(&x))
        .ok_or_else(|| AppError::bad_request(t("pay.feeNegative")))?;

    match ty {
        "epay" => {
            let version = obj
                .get("version")
                .and_then(|v| v.as_str())
                .filter(|v| matches!(*v, "v1" | "v2"))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
                .to_string();
            let mode = obj
                .get("mode")
                .and_then(|v| v.as_str())
                .filter(|m| matches!(*m, "submit" | "api"))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
                .to_string();
            let api_url_raw = obj
                .get("apiUrl")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if api_url_raw.len() > 255
                || (!api_url_raw.is_empty()
                    && !api_url_raw.starts_with("http://")
                    && !api_url_raw.starts_with("https://"))
            {
                return Err(AppError::bad_request(t("pay.urlFormat")));
            }
            let api_url = api_url_raw.trim_end_matches('/').to_string();
            let pid = obj
                .get("pid")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if pid.len() > 64 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let platform_public_key = obj
                .get("platformPublicKey")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if platform_public_key.len() > 8192 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let raw_methods = obj
                .get("methods")
                .and_then(|v| v.as_array())
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            let mut parsed_methods = Vec::new();
            for m in raw_methods {
                let mo = m
                    .as_object()
                    .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
                let method = mo
                    .get("method")
                    .and_then(|v| v.as_str())
                    .filter(|x| EPAY_METHODS.contains(x))
                    .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
                    .to_string();
                let en = mo
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
                let fp = parse_percent(mo.get("feePercent"))?;
                parsed_methods.push(EpayMethodCfg {
                    method,
                    enabled: en,
                    fee_percent: fp,
                });
            }
            let methods: Vec<EpayMethodCfg> = EPAY_METHODS
                .iter()
                .map(|m| {
                    parsed_methods
                        .iter()
                        .find(|x| x.method == *m)
                        .cloned()
                        .unwrap_or(EpayMethodCfg {
                            method: (*m).to_string(),
                            enabled: false,
                            fee_percent: 0.0,
                        })
                })
                .collect();
            let (old_key, old_priv) = match cur {
                Some(PayChannelConfig::Epay {
                    key_enc,
                    merchant_private_key_enc,
                    ..
                }) => (Some(key_enc.as_str()), Some(merchant_private_key_enc.as_str())),
                _ => (None, None),
            };
            let key_in = obj.get("key").and_then(|v| v.as_str());
            if key_in.is_some_and(|s| s.trim().len() > 256) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let priv_in = obj.get("merchantPrivateKey").and_then(|v| v.as_str());
            if priv_in.is_some_and(|s| s.len() > 8192) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let cfg = PayChannelConfig::Epay {
                id,
                name,
                enabled,
                sort,
                min_amount,
                max_amount,
                fee_fixed,
                version,
                mode,
                api_url,
                pid,
                key_enc: enc_secret(st, key_in, old_key)?,
                merchant_private_key_enc: enc_secret(st, priv_in, old_priv)?,
                platform_public_key,
                methods,
            };
            Ok((cfg, None, None))
        }
        "stripe" => {
            let fee_percent = parse_percent(obj.get("feePercent"))?;
            let currency = valid_currency(
                obj.get("currency")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AppError::bad_request(t("pay.currencyFormat")))?,
            )?;
            let sk_in = obj
                .get("secretKey")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let wh_in = obj
                .get("webhookSecret")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if sk_in.as_ref().is_some_and(|s| s.len() > 256)
                || wh_in.as_ref().is_some_and(|s| s.len() > 256)
            {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let (old_sk, old_wh) = match cur {
                Some(PayChannelConfig::Stripe {
                    secret_key_enc,
                    webhook_secret_enc,
                    ..
                }) => (Some(secret_key_enc.as_str()), Some(webhook_secret_enc.as_str())),
                _ => (None, None),
            };
            let cfg = PayChannelConfig::Stripe {
                id,
                name,
                enabled,
                sort,
                min_amount,
                max_amount,
                fee_fixed,
                fee_percent,
                currency,
                secret_key_enc: enc_secret(st, sk_in.as_deref(), old_sk)?,
                webhook_secret_enc: enc_secret(st, wh_in.as_deref(), old_wh)?,
            };
            Ok((cfg, sk_in, wh_in))
        }
        "heleket" => {
            let fee_percent = parse_percent(obj.get("feePercent"))?;
            let currency = valid_currency(
                obj.get("currency")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AppError::bad_request(t("pay.currencyFormat")))?,
            )?;
            let merchant_id = obj
                .get("merchantId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if merchant_id.len() > 64 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let lifetime = obj
                .get("lifetime")
                .and_then(|v| v.as_i64())
                .filter(|&l| (300..=43200).contains(&l))
                .ok_or_else(|| AppError::bad_request(t("pay.lifetimeRange")))?
                as i32;
            let ak_in = obj
                .get("apiKey")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if ak_in.is_some_and(|s| s.len() > 512) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            let old_ak = match cur {
                Some(PayChannelConfig::Heleket { api_key_enc, .. }) => Some(api_key_enc.as_str()),
                _ => None,
            };
            let cfg = PayChannelConfig::Heleket {
                id,
                name,
                enabled,
                sort,
                min_amount,
                max_amount,
                fee_fixed,
                fee_percent,
                currency,
                merchant_id,
                api_key_enc: enc_secret(st, ak_in, old_ak)?,
                lifetime,
            };
            Ok((cfg, None, None))
        }
        _ => Err(AppError::bad_request(t("err.badRequest"))),
    }
}

async fn validate_channel(
    st: &AppState,
    c: &PayChannelConfig,
    stripe_sk: Option<&str>,
    stripe_wh: Option<&str>,
) -> Result<(), AppError> {
    let (min_a, max_a) = match c {
        PayChannelConfig::Epay {
            min_amount,
            max_amount,
            ..
        }
        | PayChannelConfig::Stripe {
            min_amount,
            max_amount,
            ..
        }
        | PayChannelConfig::Heleket {
            min_amount,
            max_amount,
            ..
        } => (*min_amount, *max_amount),
    };
    if max_a > 0.0 && min_a > max_a {
        return Err(AppError::bad_request(t("pay.minGtMax")));
    }
    if let Some(sk) = stripe_sk {
        static SK_RE: OnceLock<Regex> = OnceLock::new();
        let re = SK_RE.get_or_init(|| Regex::new(r"^(sk|rk)_(live|test)_").unwrap());
        if !re.is_match(sk) {
            return Err(AppError::bad_request(t("pay.stripeKeyFormat")));
        }
    }
    if let Some(wh) = stripe_wh {
        if !wh.starts_with("whsec_") {
            return Err(AppError::bad_request(t("pay.stripeWebhookFormat")));
        }
    }
    if let PayChannelConfig::Epay {
        version,
        merchant_private_key_enc,
        platform_public_key,
        ..
    } = c
    {
        if version == "v2" && !merchant_private_key_enc.is_empty() {
            let mut probe = EpayParams::new();
            probe.insert("a".to_string(), "1".to_string());
            let pem = st
                .crypto
                .decrypt(merchant_private_key_enc)
                .map_err(|_| AppError::bad_request(t("pay.privateKeyFormat")))?;
            sign_v2(&probe, &pem).map_err(|_| AppError::bad_request(t("pay.privateKeyFormat")))?;
        }
        if version == "v2" && !platform_public_key.is_empty() {
            if !crate::services::payments::epay::validate_public_key_pem(platform_public_key) {
                return Err(AppError::bad_request(t("pay.publicKeyFormat")));
            }
        }
    }
    if !c.enabled() {
        return Ok(());
    }
    if !c.configured() {
        let key = match c {
            PayChannelConfig::Epay { version, .. } => {
                if version == "v1" {
                    "pay.incompleteEpayV1"
                } else {
                    "pay.incompleteEpayV2"
                }
            }
            PayChannelConfig::Stripe { .. } => "pay.incompleteStripe",
            PayChannelConfig::Heleket { .. } => "pay.incompleteHeleket",
        };
        return Err(AppError::bad_request(t(key)));
    }
    if let PayChannelConfig::Epay { methods, .. } = c {
        if !methods.iter().any(|m| m.enabled) {
            return Err(AppError::bad_request(t("pay.methodRequired")));
        }
    }
    let currency = match c {
        PayChannelConfig::Stripe { currency, .. } | PayChannelConfig::Heleket { currency, .. } => {
            Some(currency.as_str())
        }
        PayChannelConfig::Epay { .. } => None,
    };
    if let Some(cur) = currency {
        if cur != "CNY" {
            if let Err(e) = cny_rate(st, cur).await {
                return Err(AppError::bad_request(t_vars(
                    "pay.fxUnavailable",
                    &[("currency", cur), ("message", &e.message)],
                )));
            }
        }
    }
    Ok(())
}

async fn admin_get_channels(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(channels_view(&st, &ctx.0.panel_url(&st)).await?))
}

async fn admin_post_channel(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let mut channels = pay_channels(&st).await?;
    let id = random_id(12);
    let (c, sk, wh) = build_channel_from_body(&st, id, obj, None)?;
    validate_channel(&st, &c, sk.as_deref(), wh.as_deref()).await?;
    let cname = c.name().to_string();
    channels.push(c);
    save_pay_channels(&st, &channels).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.pay_channel_create",
        Some(&cname),
    )
    .await;
    Ok(Json(channels_view(&st, &ctx.0.panel_url(&st)).await?))
}

async fn admin_put_channel(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    let mut channels = pay_channels(&st).await?;
    let idx = channels
        .iter()
        .position(|c| c.id() == id)
        .ok_or_else(|| AppError::not_found(t("pay.channelNotFound")))?;
    let req_ty = obj
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    if channels[idx].gateway_type() != req_ty {
        return Err(AppError::bad_request(t("pay.typeLocked")));
    }
    let (c, sk, wh) = build_channel_from_body(&st, id, obj, Some(&channels[idx]))?;
    validate_channel(&st, &c, sk.as_deref(), wh.as_deref()).await?;
    let cname = c.name().to_string();
    channels[idx] = c;
    save_pay_channels(&st, &channels).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.pay_channel_update",
        Some(&cname),
    )
    .await;
    Ok(Json(channels_view(&st, &ctx.0.panel_url(&st)).await?))
}

#[derive(Deserialize)]
struct ToggleBody {
    enabled: bool,
}

async fn admin_toggle_channel(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    Json(body): Json<ToggleBody>,
) -> Result<Json<Value>, AppError> {
    let mut channels = pay_channels(&st).await?;
    let idx = channels
        .iter()
        .position(|c| c.id() == id)
        .ok_or_else(|| AppError::not_found(t("pay.channelNotFound")))?;
    match &mut channels[idx] {
        PayChannelConfig::Epay { enabled, .. }
        | PayChannelConfig::Stripe { enabled, .. }
        | PayChannelConfig::Heleket { enabled, .. } => *enabled = body.enabled,
    }
    if body.enabled {
        validate_channel(&st, &channels[idx], None, None).await?;
    }
    let cname = channels[idx].name().to_string();
    save_pay_channels(&st, &channels).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        if body.enabled {
            "admin.pay_channel_enable"
        } else {
            "admin.pay_channel_disable"
        },
        Some(&cname),
    )
    .await;
    Ok(Json(channels_view(&st, &ctx.0.panel_url(&st)).await?))
}

async fn admin_delete_channel(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let mut channels = pay_channels(&st).await?;
    let idx = channels
        .iter()
        .position(|c| c.id() == id)
        .ok_or_else(|| AppError::not_found(t("pay.channelNotFound")))?;
    let cname = channels[idx].name().to_string();
    channels.remove(idx);
    save_pay_channels(&st, &channels).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.pay_channel_delete",
        Some(&cname),
    )
    .await;
    Ok(Json(channels_view(&st, &ctx.0.panel_url(&st)).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminPaymentsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    gateway: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn admin_list_payments(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<AdminPaymentsQuery>,
) -> Result<Json<Value>, AppError> {
    let _ = expire_stale_payments(&st).await;
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(s) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !PAYMENT_STATUSES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"p."status" = ${}"#, params.len()));
    }
    if let Some(gw) = q.gateway.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(gw.to_string()));
        conds.push(format!(r#"p."gateway" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let p = format!("${}", params.len());
        conds.push(format!(
            r#"(LOWER(p."no") LIKE {p} OR LOWER(COALESCE(p."externalId", '')) LIKE {p} OR LOWER(u."username") LIKE {p} OR LOWER(u."email") LIKE {p})"#
        ));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let and_prefix = if conds.is_empty() { "WHERE" } else { "AND" };
    let base_from = r#"FROM "Payment" p INNER JOIN "User" u ON u."id" = p."userId""#;

    let total = st
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {base_from} {where_sql}"#), &params)
        .await?
        .i64("cnt");
    let paid = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(p."amount"), 0) AS "amt", COALESCE(SUM(p."fee"), 0) AS "fee", COUNT(*) AS "cnt"
                   {base_from} {where_sql} {and_prefix} p."status" = 'PAID'"#
            ),
            &params,
        )
        .await?;
    let pending = st
        .db
        .query_one(
            &format!(
                r#"SELECT COALESCE(SUM(p."amount"), 0) AS "amt", COUNT(*) AS "cnt"
                   {base_from} {where_sql} {and_prefix} p."status" = 'PENDING'"#
            ),
            &params,
        )
        .await?;

    let offset = (page - 1) * page_size;
    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let p_lim = format!("${}", list_params.len());
    list_params.push(Param::from(offset));
    let p_off = format!("${}", list_params.len());
    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT p.*, u."username" AS "uName"
                   {base_from} {where_sql}
                   ORDER BY p."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &list_params,
        )
        .await?;
    let mut items = Vec::with_capacity(rows.len());
    for r in &rows {
        let p = PaymentRow::from_row(r);
        let un = r.str("uName");
        let (method_name, channel_name) = payment_name_lookup(&st, &p).await;
        items.push(to_payment(
            &p,
            &method_name,
            channel_name.as_deref(),
            Some((p.user_id, &un)),
        ));
    }

    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
        "paidAmount": money_str(paid.decimal("amt")),
        "feeAmount": money_str(paid.decimal("fee")),
        "paidCount": paid.i64("cnt"),
        "pendingCount": pending.i64("cnt"),
        "pendingAmount": money_str(pending.decimal("amt")),
    })))
}

async fn admin_post_complete_payment(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    admin_complete_payment(&st, id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.payment_complete",
        Some(&id.to_string()),
    )
    .await;
    let row = st
        .db
        .query_one(
            r#"SELECT p.*, u."username" AS "uName"
               FROM "Payment" p
               INNER JOIN "User" u ON u."id" = p."userId"
               WHERE p."id" = $1"#,
            db_params![id],
        )
        .await?;
    let p = PaymentRow::from_row(&row);
    let un = row.str("uName");
    let (method_name, channel_name) = payment_name_lookup(&st, &p).await;
    Ok(Json(to_payment(
        &p,
        &method_name,
        channel_name.as_deref(),
        Some((p.user_id, &un)),
    )))
}

pub fn router() -> Router<AppState> {
    Router::new()
        // User payment endpoints
        .route("/api/payments/options", get(get_payment_options))
        .route(
            "/api/payments",
            get(list_user_payments).post(post_create_payment),
        )
        .route("/api/payments/{no}", get(get_user_payment))
        // Public gateway webhooks / callbacks
        .route("/api/pay/stripe/webhook", post(stripe_webhook))
        .route("/api/pay/heleket/notify", post(heleket_notify))
        .route("/api/pay/heleket/webhook", post(heleket_notify))
        .route("/api/pay/epay/notify", get(epay_notify).post(epay_notify))
        .route("/api/pay/epay/return", get(epay_return))
        // Admin payment channels & payment records
        .route(
            "/api/admin/pay-channels",
            get(admin_get_channels).post(admin_post_channel),
        )
        .route(
            "/api/admin/pay-channels/{id}",
            put(admin_put_channel).delete(admin_delete_channel),
        )
        .route(
            "/api/admin/pay-channels/{id}/enabled",
            put(admin_toggle_channel),
        )
        .route("/api/admin/payments", get(admin_list_payments))
        .route(
            "/api/admin/payments/{id}/complete",
            post(admin_post_complete_payment),
        )
}
