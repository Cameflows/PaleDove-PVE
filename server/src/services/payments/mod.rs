pub mod epay;
pub mod fx;
pub mod heleket;
pub mod stripe;

use std::collections::HashMap;

use chrono::Utc;
use rand::rngs::OsRng;
use rand::Rng;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{is_message_key, run_with_locale, t, t_vars, Locale};
use crate::services::aff::add_aff_credit_tx;
use crate::services::models::{change_balance_tx, PaymentRow};
use crate::services::payments::epay::{EpayConfig, EpayParams};
use crate::services::payments::stripe::StripeSession;
use crate::shared::{decimal_from_f64, money_str};
use crate::state::AppState;

pub const PAYMENT_TTL_SECS: i64 = 24 * 3600;
pub const EPAY_METHODS: &[&str] = &["alipay", "wxpay", "qqpay"];
const CHANNELS_KEY: &str = "payment.channels";
const LEGACY_KEY: &str = "payment.config";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpayMethodCfg {
    pub method: String,
    pub enabled: bool,
    #[serde(default)]
    pub fee_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PayChannelConfig {
    #[serde(rename_all = "camelCase")]
    Epay {
        id: String,
        name: String,
        enabled: bool,
        #[serde(default)]
        sort: i32,
        #[serde(default = "default_min")]
        min_amount: f64,
        #[serde(default)]
        max_amount: f64,
        #[serde(default)]
        fee_fixed: f64,
        #[serde(default = "default_v1")]
        version: String,
        #[serde(default = "default_submit")]
        mode: String,
        #[serde(default)]
        api_url: String,
        #[serde(default)]
        pid: String,
        #[serde(default)]
        key_enc: String,
        #[serde(default)]
        merchant_private_key_enc: String,
        #[serde(default)]
        platform_public_key: String,
        #[serde(default)]
        methods: Vec<EpayMethodCfg>,
    },
    #[serde(rename_all = "camelCase")]
    Stripe {
        id: String,
        name: String,
        enabled: bool,
        #[serde(default)]
        sort: i32,
        #[serde(default = "default_min")]
        min_amount: f64,
        #[serde(default)]
        max_amount: f64,
        #[serde(default)]
        fee_fixed: f64,
        #[serde(default)]
        fee_percent: f64,
        #[serde(default = "default_cny")]
        currency: String,
        #[serde(default)]
        secret_key_enc: String,
        #[serde(default)]
        webhook_secret_enc: String,
    },
    #[serde(rename_all = "camelCase")]
    Heleket {
        id: String,
        name: String,
        enabled: bool,
        #[serde(default)]
        sort: i32,
        #[serde(default = "default_min")]
        min_amount: f64,
        #[serde(default)]
        max_amount: f64,
        #[serde(default)]
        fee_fixed: f64,
        #[serde(default)]
        fee_percent: f64,
        #[serde(default = "default_usd")]
        currency: String,
        #[serde(default)]
        merchant_id: String,
        #[serde(default)]
        api_key_enc: String,
        #[serde(default = "default_lifetime")]
        lifetime: i32,
    },
}

fn default_min() -> f64 { 1.0 }
fn default_v1() -> String { "v1".to_string() }
fn default_submit() -> String { "submit".to_string() }
fn default_cny() -> String { "CNY".to_string() }
fn default_usd() -> String { "USD".to_string() }
fn default_lifetime() -> i32 { 3600 }

impl PayChannelConfig {
    pub fn id(&self) -> &str {
        match self {
            Self::Epay { id, .. } | Self::Stripe { id, .. } | Self::Heleket { id, .. } => id,
        }
    }
    pub fn name(&self) -> &str {
        match self {
            Self::Epay { name, .. } | Self::Stripe { name, .. } | Self::Heleket { name, .. } => name,
        }
    }
    pub fn enabled(&self) -> bool {
        match self {
            Self::Epay { enabled, .. }
            | Self::Stripe { enabled, .. }
            | Self::Heleket { enabled, .. } => *enabled,
        }
    }
    pub fn sort(&self) -> i32 {
        match self {
            Self::Epay { sort, .. } | Self::Stripe { sort, .. } | Self::Heleket { sort, .. } => *sort,
        }
    }
    pub fn gateway_type(&self) -> &'static str {
        match self {
            Self::Epay { .. } => "epay",
            Self::Stripe { .. } => "stripe",
            Self::Heleket { .. } => "heleket",
        }
    }
    pub fn configured(&self) -> bool {
        match self {
            Self::Epay {
                api_url,
                pid,
                version,
                key_enc,
                merchant_private_key_enc,
                platform_public_key,
                ..
            } => {
                !api_url.is_empty()
                    && !pid.is_empty()
                    && if version == "v1" {
                        !key_enc.is_empty()
                    } else {
                        !merchant_private_key_enc.is_empty() && !platform_public_key.is_empty()
                    }
            }
            Self::Stripe {
                secret_key_enc,
                webhook_secret_enc,
                currency,
                ..
            } => !secret_key_enc.is_empty() && !webhook_secret_enc.is_empty() && !currency.is_empty(),
            Self::Heleket {
                merchant_id,
                api_key_enc,
                currency,
                ..
            } => !merchant_id.is_empty() && !api_key_enc.is_empty() && !currency.is_empty(),
        }
    }
}

fn method_label(method: &str) -> String {
    let key = format!("pay.channel.{method}");
    if is_message_key(&key) {
        t(&key)
    } else {
        method.to_string()
    }
}

pub async fn pay_channels(state: &AppState) -> Result<Vec<PayChannelConfig>, AppError> {
    let raw = state
        .settings
        .get_internal(CHANNELS_KEY)
        .await
        .map_err(AppError::internal)?;
    let mut channels: Vec<PayChannelConfig> = if let Some(val) = raw {
        if val.get("migrated").and_then(|v| v.as_bool()) == Some(true) {
            val.get("channels")
                .and_then(|c| serde_json::from_value(c.clone()).ok())
                .unwrap_or_default()
        } else {
            migrate_legacy(state).await?
        }
    } else {
        migrate_legacy(state).await?
    };
    channels.sort_by_key(|c| c.sort());
    Ok(channels)
}

async fn migrate_legacy(state: &AppState) -> Result<Vec<PayChannelConfig>, AppError> {
    let legacy = state
        .settings
        .get_internal(LEGACY_KEY)
        .await
        .map_err(AppError::internal)?;
    let mut out = Vec::new();
    if let Some(p) = legacy {
        let min_a = p.get("minAmount").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let max_a = p.get("maxAmount").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if let Some(e) = p.get("epay").and_then(|v| v.as_object()) {
            let api_url = e.get("apiUrl").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let pid = e.get("pid").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !api_url.is_empty() || !pid.is_empty() {
                let on: Vec<String> = e
                    .get("channels")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter(|c| c.get("enabled").and_then(|b| b.as_bool()) == Some(true))
                            .filter_map(|c| c.get("id").and_then(|x| x.as_str()).map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(PayChannelConfig::Epay {
                    id: "legacy-epay".to_string(),
                    name: e.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(ToString::to_string).unwrap_or_else(|| method_label("epay")),
                    enabled: e.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
                    sort: 0,
                    min_amount: min_a,
                    max_amount: max_a,
                    fee_fixed: 0.0,
                    version: "v1".to_string(),
                    mode: "submit".to_string(),
                    api_url,
                    pid,
                    key_enc: e.get("key").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    merchant_private_key_enc: String::new(),
                    platform_public_key: String::new(),
                    methods: EPAY_METHODS
                        .iter()
                        .map(|m| EpayMethodCfg {
                            method: (*m).to_string(),
                            enabled: on.iter().any(|x| x == m),
                            fee_percent: 0.0,
                        })
                        .collect(),
                });
            }
        }
        if let Some(s) = p.get("stripe").and_then(|v| v.as_object()) {
            let sk = s.get("secretKey").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !sk.is_empty() {
                out.push(PayChannelConfig::Stripe {
                    id: "legacy-stripe".to_string(),
                    name: s.get("name").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).unwrap_or("Stripe").to_string(),
                    enabled: s.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
                    sort: 1,
                    min_amount: min_a,
                    max_amount: max_a,
                    fee_fixed: 0.0,
                    fee_percent: 0.0,
                    currency: s.get("currency").and_then(|v| v.as_str()).unwrap_or("CNY").to_ascii_uppercase(),
                    secret_key_enc: sk,
                    webhook_secret_enc: s.get("webhookSecret").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                });
            }
        }
        if let Some(h) = p.get("heleket").and_then(|v| v.as_object()) {
            let mid = h.get("merchantId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !mid.is_empty() {
                out.push(PayChannelConfig::Heleket {
                    id: "legacy-heleket".to_string(),
                    name: h.get("name").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(ToString::to_string).unwrap_or_else(|| method_label("heleket")),
                    enabled: h.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
                    sort: 2,
                    min_amount: min_a,
                    max_amount: max_a,
                    fee_fixed: 0.0,
                    fee_percent: 0.0,
                    currency: h.get("currency").and_then(|v| v.as_str()).unwrap_or("USD").to_ascii_uppercase(),
                    merchant_id: mid,
                    api_key_enc: h.get("apiKey").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    lifetime: h.get("lifetime").and_then(|v| v.as_i64()).unwrap_or(3600) as i32,
                });
            }
        }
    }
    save_pay_channels(state, &out).await?;
    Ok(out)
}

pub async fn save_pay_channels(state: &AppState, channels: &[PayChannelConfig]) -> Result<(), AppError> {
    let val = json!({ "migrated": true, "channels": channels });
    state
        .settings
        .set_internal(CHANNELS_KEY, &val)
        .await
        .map_err(AppError::internal)?;
    Ok(())
}

pub fn masked_channel(c: &PayChannelConfig) -> Value {
    match c {
        PayChannelConfig::Epay {
            id, name, enabled, sort, min_amount, max_amount, fee_fixed,
            version, mode, api_url, pid, key_enc, merchant_private_key_enc, platform_public_key, methods,
        } => json!({
            "type": "epay", "id": id, "name": name, "enabled": enabled, "sort": sort,
            "minAmount": min_amount, "maxAmount": max_amount, "feeFixed": fee_fixed,
            "version": version, "mode": mode, "apiUrl": api_url, "pid": pid,
            "platformPublicKey": platform_public_key, "methods": methods,
            "hasKey": !key_enc.is_empty(), "hasPrivateKey": !merchant_private_key_enc.is_empty(),
        }),
        PayChannelConfig::Stripe {
            id, name, enabled, sort, min_amount, max_amount, fee_fixed,
            fee_percent, currency, secret_key_enc, webhook_secret_enc,
        } => json!({
            "type": "stripe", "id": id, "name": name, "enabled": enabled, "sort": sort,
            "minAmount": min_amount, "maxAmount": max_amount, "feeFixed": fee_fixed,
            "feePercent": fee_percent, "currency": currency,
            "hasSecretKey": !secret_key_enc.is_empty(), "hasWebhookSecret": !webhook_secret_enc.is_empty(),
        }),
        PayChannelConfig::Heleket {
            id, name, enabled, sort, min_amount, max_amount, fee_fixed,
            fee_percent, currency, merchant_id, api_key_enc, lifetime,
        } => json!({
            "type": "heleket", "id": id, "name": name, "enabled": enabled, "sort": sort,
            "minAmount": min_amount, "maxAmount": max_amount, "feeFixed": fee_fixed,
            "feePercent": fee_percent, "currency": currency, "merchantId": merchant_id,
            "lifetime": lifetime, "hasApiKey": !api_key_enc.is_empty(),
        }),
    }
}

pub fn payment_callbacks(base: &str) -> Value {
    json!({
        "epayNotify": format!("{base}/api/pay/epay/notify"),
        "stripeWebhook": format!("{base}/api/pay/stripe/webhook"),
        "heleketNotify": format!("{base}/api/pay/heleket/notify"),
    })
}

struct PayOptionRaw {
    channel_id: String,
    channel_name: String,
    method: String,
    label: String,
    fee_percent: f64,
    fee_fixed: f64,
    min_amount: f64,
    max_amount: f64,
    currency: String,
}

fn channel_options(c: &PayChannelConfig) -> Vec<PayOptionRaw> {
    match c {
        PayChannelConfig::Epay {
            id, name, fee_fixed, min_amount, max_amount, methods, ..
        } => methods
            .iter()
            .filter(|m| m.enabled)
            .map(|m| PayOptionRaw {
                channel_id: id.clone(),
                channel_name: name.clone(),
                method: m.method.clone(),
                label: method_label(&m.method),
                fee_percent: m.fee_percent,
                fee_fixed: *fee_fixed,
                min_amount: *min_amount,
                max_amount: *max_amount,
                currency: "CNY".to_string(),
            })
            .collect(),
        PayChannelConfig::Stripe {
            id, name, fee_percent, fee_fixed, min_amount, max_amount, currency, ..
        } => vec![PayOptionRaw {
            channel_id: id.clone(),
            channel_name: name.clone(),
            method: "stripe".to_string(),
            label: name.clone(),
            fee_percent: *fee_percent,
            fee_fixed: *fee_fixed,
            min_amount: *min_amount,
            max_amount: *max_amount,
            currency: currency.clone(),
        }],
        PayChannelConfig::Heleket {
            id, name, fee_percent, fee_fixed, min_amount, max_amount, currency, ..
        } => vec![PayOptionRaw {
            channel_id: id.clone(),
            channel_name: name.clone(),
            method: "heleket".to_string(),
            label: name.clone(),
            fee_percent: *fee_percent,
            fee_fixed: *fee_fixed,
            min_amount: *min_amount,
            max_amount: *max_amount,
            currency: currency.clone(),
        }],
    }
}

pub async fn payment_options(state: &AppState) -> Result<Value, AppError> {
    let channels: Vec<PayChannelConfig> = pay_channels(state)
        .await?
        .into_iter()
        .filter(|c| c.enabled() && c.configured())
        .collect();
    let mut raw_opts: Vec<PayOptionRaw> = channels.iter().flat_map(channel_options).collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for o in &raw_opts {
        *counts.entry(o.label.clone()).or_insert(0) += 1;
    }
    for o in &mut raw_opts {
        if counts.get(&o.label).copied().unwrap_or(0) > 1
            && EPAY_METHODS.contains(&o.method.as_str())
        {
            o.label = format!("{} · {}", o.label, o.channel_name);
        }
    }
    let mut out = Vec::with_capacity(raw_opts.len());
    for o in raw_opts {
        let rate = fx::peek_cny_rate(state, &o.currency).await;
        out.push(json!({
            "channelId": o.channel_id,
            "method": o.method,
            "label": o.label,
            "feePercent": o.fee_percent,
            "feeFixed": o.fee_fixed,
            "minAmount": o.min_amount,
            "maxAmount": o.max_amount,
            "currency": o.currency,
            "rate": rate,
        }));
    }
    Ok(json!({
        "enabled": !out.is_empty(),
        "options": out,
    }))
}

pub fn fee_of(amount: Decimal, percent: f64, fixed: f64) -> Decimal {
    let p = Decimal::try_from(percent).unwrap_or(Decimal::ZERO);
    let f = Decimal::try_from(fixed).unwrap_or(Decimal::ZERO);
    (amount * p / Decimal::from(100) + f)
        .round_dp_with_strategy(2, RoundingStrategy::AwayFromZero)
}

pub fn foreign_charge(cny: Decimal, rate: f64, decimals: u32) -> Decimal {
    let r = Decimal::try_from(rate).unwrap_or(Decimal::ONE);
    (cny * r).round_dp_with_strategy(decimals, RoundingStrategy::AwayFromZero)
}

fn payment_no() -> String {
    let stamp = Utc::now().format("%Y%m%d%H%M%S");
    let rand_n: u32 = OsRng.gen_range(0..1_000_000);
    format!("P{stamp}{rand_n:06}")
}

fn back_url(base: &str, no: &str, canceled: bool) -> String {
    if canceled {
        format!("{base}/console/billing?payment={no}&canceled=1")
    } else {
        format!("{base}/console/billing?payment={no}")
    }
}

pub async fn payment_name_lookup(
    state: &AppState,
    p: &PaymentRow,
) -> (String, Option<String>) {
    let channels = pay_channels(state).await.unwrap_or_default();
    let cid = p
        .channel_id
        .clone()
        .unwrap_or_else(|| format!("legacy-{}", p.gateway));
    let ch = channels.iter().find(|c| c.id() == cid);
    let method = p.channel.as_deref().unwrap_or(&p.gateway);
    let ch_name = ch.map(|c| c.name().to_string());
    (method_label(method), ch_name)
}

pub async fn create_payment(
    state: &AppState,
    user_id: i32,
    user_email: &str,
    channel_id: &str,
    method: &str,
    amount_f: f64,
    device: &str,
    base: &str,
    client_ip: &str,
) -> Result<Value, AppError> {
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(AppError::bad_request(t("pay.panelUrlMissing")));
    }
    let channels = pay_channels(state).await?;
    let channel = channels
        .into_iter()
        .find(|c| c.id() == channel_id && c.enabled() && c.configured())
        .ok_or_else(|| AppError::bad_request(t("pay.disabled")))?;
    let option = channel_options(&channel)
        .into_iter()
        .find(|o| o.method == method)
        .ok_or_else(|| AppError::bad_request(t("pay.disabled")))?;

    let settings = state.settings.site().await;
    let amount = decimal_from_f64(amount_f);
    let min_dec = decimal_from_f64(option.min_amount);
    let max_dec = decimal_from_f64(option.max_amount);
    if amount < min_dec {
        return Err(AppError::bad_request(t_vars(
            "pay.minAmount",
            &[("amount", &format!("{}{}", settings.currency, option.min_amount))],
        )));
    }
    if option.max_amount > 0.0 && amount > max_dec {
        return Err(AppError::bad_request(t_vars(
            "pay.maxAmount",
            &[("amount", &format!("{}{}", settings.currency, option.max_amount))],
        )));
    }
    let fee = fee_of(amount, option.fee_percent, option.fee_fixed);
    let total_cny = amount + fee;
    let no = payment_no();
    let now = Utc::now();
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "Payment" ("no", "userId", "gateway", "channel", "channelId", "amount", "fee", "payAmount", "currency", "status", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'CNY', 'PENDING', $9, $10)
               RETURNING *"#,
            db_params![
                no.clone(),
                user_id,
                channel.gateway_type(),
                option.method.clone(),
                channel.id(),
                amount,
                fee,
                total_cny,
                now,
                now
            ],
        )
        .await?;
    let payment = PaymentRow::from_row(&row);
    let item_name = t_vars("pay.itemName", &[("site", &settings.site_name)]);

    let res: Result<Value, AppError> = match &channel {
        PayChannelConfig::Stripe {
            currency,
            secret_key_enc,
            ..
        } => {
            let dec = stripe::stripe_decimals(currency);
            let rate = fx::cny_rate(state, currency).await?;
            let charge = foreign_charge(total_cny, rate, dec);
            let mult = Decimal::from(10i64.pow(dec));
            let minor = (charge * mult).round_dp(0).to_string().parse::<i64>().unwrap_or(0);
            let sk = state.crypto.decrypt(secret_key_enc).map_err(AppError::internal)?;
            let (sid, url) = stripe::create_checkout(
                &state.http,
                &sk,
                &payment.no,
                &item_name,
                currency,
                minor,
                &back_url(base, &payment.no, false),
                &back_url(base, &payment.no, true),
                Some(user_email),
            )
            .await?;
            state
                .db
                .execute(
                    r#"UPDATE "Payment" SET "externalId" = $1, "payAmount" = $2, "currency" = $3, "payUrl" = $4, "updatedAt" = $5 WHERE "id" = $6"#,
                    db_params![sid, charge, currency.clone(), url.clone(), Utc::now(), payment.id],
                )
                .await?;
            Ok(json!({ "kind": "redirect", "url": url }))
        }
        PayChannelConfig::Heleket {
            currency,
            merchant_id,
            api_key_enc,
            lifetime,
            ..
        } => {
            let rate = fx::cny_rate(state, currency).await?;
            let charge = foreign_charge(total_cny, rate, 2);
            let key = state.crypto.decrypt(api_key_enc).map_err(AppError::internal)?;
            let inv = heleket::create_invoice(
                &state.http,
                merchant_id,
                &key,
                &payment.no,
                &money_str(charge),
                currency,
                *lifetime,
                &format!("{base}/api/pay/heleket/notify"),
                &back_url(base, &payment.no, true),
                &back_url(base, &payment.no, false),
            )
            .await?;
            let url = inv.url.ok_or_else(|| AppError::internal(t("pay.heleketNoUrl")))?;
            state
                .db
                .execute(
                    r#"UPDATE "Payment" SET "externalId" = $1, "payAmount" = $2, "currency" = $3, "payUrl" = $4, "updatedAt" = $5 WHERE "id" = $6"#,
                    db_params![inv.uuid, charge, currency.clone(), url.clone(), Utc::now(), payment.id],
                )
                .await?;
            Ok(json!({ "kind": "redirect", "url": url }))
        }
        PayChannelConfig::Epay {
            version,
            mode,
            api_url,
            pid,
            key_enc,
            merchant_private_key_enc,
            platform_public_key,
            ..
        } => {
            let cfg = EpayConfig {
                version: version.clone(),
                mode: mode.clone(),
                api_url: api_url.clone(),
                pid: pid.clone(),
                key_enc: key_enc.clone(),
                merchant_private_key_enc: merchant_private_key_enc.clone(),
                platform_public_key: platform_public_key.clone(),
            };
            let action = epay::create_payment(
                &state.http,
                &state.crypto,
                &cfg,
                &payment.no,
                &item_name,
                &money_str(total_cny),
                &option.method,
                &format!("{base}/api/pay/epay/notify"),
                &format!("{base}/api/pay/epay/return"),
                client_ip,
                device,
            )
            .await?;
            if action.get("kind").and_then(|v| v.as_str()) == Some("redirect") {
                if let Some(u) = action.get("url").and_then(|v| v.as_str()) {
                    let _ = state
                        .db
                        .execute(
                            r#"UPDATE "Payment" SET "payUrl" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                            db_params![u, Utc::now(), payment.id],
                        )
                        .await;
                }
            }
            Ok(action)
        }
    };

    match res {
        Ok(action) => Ok(json!({
            "no": payment.no,
            "amount": money_str(amount),
            "fee": money_str(fee),
            "action": action,
        })),
        Err(e) => {
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Payment" SET "status" = 'FAILED', "raw" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![json!({ "error": e.message }), Utc::now(), payment.id],
                )
                .await;
            Err(AppError::bad_request(t_vars(
                "pay.createFailed",
                &[("message", &e.message)],
            )))
        }
    }
}

pub async fn complete_payment(
    state: &AppState,
    no: &str,
    external_id: Option<&str>,
    money_check: Option<&str>,
    raw: Option<Value>,
) -> Result<bool, AppError> {
    let Some(row) = state
        .db
        .query_opt(
            r#"SELECT p.*, u."locale" AS "userLocale"
               FROM "Payment" p
               INNER JOIN "User" u ON u."id" = p."userId"
               WHERE p."no" = $1"#,
            db_params![no],
        )
        .await?
    else {
        return Ok(false);
    };
    let payment = PaymentRow::from_row(&row);
    if payment.status == "PAID" {
        return Ok(false);
    }
    let payable = payment.amount + payment.fee;
    if let Some(m_str) = money_check {
        let actual = m_str.parse::<Decimal>().unwrap_or(Decimal::ZERO);
        if actual != payable {
            let _ = state
                .db
                .execute(
                    r#"UPDATE "Payment" SET "raw" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                    db_params![json!({ "mismatch": true, "money": m_str }), Utc::now(), payment.id],
                )
                .await;
            return Err(AppError::internal(t_vars(
                "pay.amountMismatch",
                &[("expected", &money_str(payable)), ("actual", m_str)],
            )));
        }
    }
    let locale = row
        .opt_str("userLocale")
        .as_deref()
        .and_then(Locale::normalize)
        .unwrap_or(Locale::DEFAULT);
    let (method_name, _) = payment_name_lookup(state, &payment).await;

    run_with_locale(locale, false, async {
        let mut tx = state.db.begin().await?;
        let now = Utc::now();
        let ext = external_id.map(ToString::to_string).or(payment.external_id.clone());
        let raw_val = raw.or(payment.raw.clone());
        let updated = tx
            .execute(
                r#"UPDATE "Payment"
                   SET "status" = 'PAID', "paidAt" = $1, "externalId" = $2, "raw" = $3, "updatedAt" = $4
                   WHERE "id" = $5 AND "status" <> 'PAID'"#,
                db_params![now, ext, raw_val, now, payment.id],
            )
            .await?;
        if updated == 0 {
            return Ok(false);
        }
        let desc = t_vars("log.recharge", &[("method", &method_name), ("no", &payment.no)]);
        change_balance_tx(&mut tx, payment.user_id, payment.amount, "RECHARGE", &desc).await?;
        add_aff_credit_tx(&mut tx, payment.user_id, payment.amount).await?;
        tx.commit().await?;
        Ok(true)
    })
    .await
}

async fn order_channel(state: &AppState, p: &PaymentRow) -> Result<PayChannelConfig, AppError> {
    let cid = p
        .channel_id
        .clone()
        .unwrap_or_else(|| format!("legacy-{}", p.gateway));
    pay_channels(state)
        .await?
        .into_iter()
        .find(|c| c.id() == cid && c.gateway_type() == p.gateway)
        .ok_or_else(|| AppError::internal(t("pay.channelDeleted")))
}

pub async fn handle_epay_notify(state: &AppState, params: &EpayParams) -> Result<Option<PaymentRow>, AppError> {
    let no = params.get("out_trade_no").map(String::as_str).unwrap_or("");
    if no.is_empty() {
        return Ok(None);
    }
    let Some(row) = state
        .db
        .query_opt(r#"SELECT * FROM "Payment" WHERE "no" = $1"#, db_params![no])
        .await?
    else {
        return Ok(None);
    };
    let payment = PaymentRow::from_row(&row);
    if payment.gateway != "epay" {
        return Ok(None);
    }
    let PayChannelConfig::Epay {
        version, mode, api_url, pid, key_enc, merchant_private_key_enc, platform_public_key, ..
    } = order_channel(state, &payment).await?
    else {
        return Ok(None);
    };
    let cfg = EpayConfig {
        version, mode, api_url, pid, key_enc, merchant_private_key_enc, platform_public_key,
    };
    if !epay::verify_notify(&state.crypto, &cfg, params) {
        return Ok(None);
    }
    if params.get("trade_status").map(String::as_str) == Some("TRADE_SUCCESS") {
        if let Some(money) = params.get("money") {
            let trade_no = params.get("trade_no").map(String::as_str);
            let _ = complete_payment(
                state,
                &payment.no,
                trade_no,
                Some(money),
                Some(serde_json::to_value(params).unwrap_or(Value::Null)),
            )
            .await?;
        }
    }
    Ok(Some(payment))
}

pub async fn stripe_webhook_secrets(state: &AppState) -> Vec<(String, String)> {
    pay_channels(state)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| match c {
            PayChannelConfig::Stripe { id, enabled, webhook_secret_enc, .. }
                if enabled && !webhook_secret_enc.is_empty() =>
            {
                state.crypto.decrypt(&webhook_secret_enc).ok().map(|s| (id, s))
            }
            _ => None,
        })
        .collect()
}

pub async fn confirm_stripe_session(
    state: &AppState,
    session: &StripeSession,
    matched_channel_id: Option<&str>,
) -> Result<bool, AppError> {
    if session.payment_status.as_deref() != Some("paid") {
        return Ok(false);
    }
    let Some(no) = session.client_reference_id.as_deref() else {
        return Ok(false);
    };
    let Some(row) = state
        .db
        .query_opt(r#"SELECT * FROM "Payment" WHERE "no" = $1"#, db_params![no])
        .await?
    else {
        return Ok(false);
    };
    let payment = PaymentRow::from_row(&row);
    if payment.gateway != "stripe" || payment.external_id.as_deref() != Some(session.id.as_str()) {
        return Ok(false);
    }
    if let Some(cid) = matched_channel_id {
        let pay_cid = payment
            .channel_id
            .as_deref()
            .unwrap_or("legacy-stripe");
        if pay_cid != cid {
            return Ok(false);
        }
    }
    if let Some(cur) = session.currency.as_deref() {
        if !cur.eq_ignore_ascii_case(&payment.currency) {
            return Ok(false);
        }
    }
    if let Some(actual_minor) = session.amount_total {
        let dec = stripe::stripe_decimals(&payment.currency);
        let mult = Decimal::from(10i64.pow(dec));
        let expected_minor = (payment.pay_amount * mult)
            .round_dp(0)
            .to_string()
            .parse::<i64>()
            .unwrap_or(-1);
        if actual_minor != expected_minor {
            return Ok(false);
        }
    }
    complete_payment(
        state,
        &payment.no,
        None,
        None,
        Some(json!({
            "session": session.id,
            "amount": session.amount_total,
            "currency": session.currency,
            "paymentIntent": session.payment_intent,
        })),
    )
    .await?;
    Ok(true)
}

pub async fn verify_heleket_notify(state: &AppState, body: &Value) -> bool {
    let Some(order_id) = body.get("order_id").and_then(|v| v.as_str()) else {
        return false;
    };
    let Ok(Some(row)) = state
        .db
        .query_opt(r#"SELECT * FROM "Payment" WHERE "no" = $1"#, db_params![order_id])
        .await
    else {
        return false;
    };
    let payment = PaymentRow::from_row(&row);
    if payment.gateway != "heleket" {
        return false;
    }
    let Ok(PayChannelConfig::Heleket { api_key_enc, .. }) = order_channel(state, &payment).await else {
        return false;
    };
    let Ok(api_key) = state.crypto.decrypt(&api_key_enc) else {
        return false;
    };
    heleket::verify_heleket_webhook(body, &api_key)
}

pub async fn confirm_heleket_order(state: &AppState, no: &str) -> Result<bool, AppError> {
    let Some(row) = state
        .db
        .query_opt(r#"SELECT * FROM "Payment" WHERE "no" = $1"#, db_params![no])
        .await?
    else {
        return Ok(false);
    };
    let payment = PaymentRow::from_row(&row);
    if payment.gateway != "heleket" {
        return Ok(false);
    }
    if payment.status == "PAID" {
        return Ok(true);
    }
    let PayChannelConfig::Heleket {
        merchant_id, api_key_enc, ..
    } = order_channel(state, &payment).await?
    else {
        return Ok(false);
    };
    let api_key = state.crypto.decrypt(&api_key_enc).map_err(AppError::internal)?;
    let inv = heleket::query_info(&state.http, &merchant_id, &api_key, &payment.no).await?;
    if inv.order_id != payment.no {
        return Ok(false);
    }
    if !inv.currency.eq_ignore_ascii_case(&payment.currency) {
        return Ok(false);
    }
    let inv_amount = inv.amount.parse::<Decimal>().ok();
    if inv_amount.is_none_or(|a| a != payment.pay_amount) {
        return Ok(false);
    }
    if payment.external_id.as_deref().is_some_and(|e| e != inv.uuid) {
        return Ok(false);
    }
    let st = inv
        .payment_status
        .as_deref()
        .or(inv.status.as_deref())
        .unwrap_or("");
    if !heleket::HELEKET_PAID.contains(&st) {
        return Ok(false);
    }
    complete_payment(
        state,
        &payment.no,
        Some(&inv.uuid),
        None,
        Some(serde_json::to_value(&inv).unwrap_or(Value::Null)),
    )
    .await?;
    Ok(true)
}

pub async fn refresh_payment(state: &AppState, payment: PaymentRow) -> PaymentRow {
    if payment.status != "PENDING" {
        return payment;
    }
    let key = format!("pay:refresh:{}", payment.no);
    if !state.kv.set_nx_ex(&key, "1", 8).await.unwrap_or(false) {
        return payment;
    }
    let _ = async {
        match payment.gateway.as_str() {
            "stripe" => {
                if let Some(ext) = payment.external_id.as_deref() {
                    if let Ok(PayChannelConfig::Stripe { secret_key_enc, .. }) =
                        order_channel(state, &payment).await
                    {
                        if let Ok(sk) = state.crypto.decrypt(&secret_key_enc) {
                            if let Ok(s) = stripe::retrieve_session(&state.http, &sk, ext).await {
                                let _ = confirm_stripe_session(state, &s, None).await;
                            }
                        }
                    }
                }
            }
            "heleket" => {
                let _ = confirm_heleket_order(state, &payment.no).await;
            }
            _ => {
                if let Ok(PayChannelConfig::Epay {
                    version, mode, api_url, pid, key_enc, merchant_private_key_enc, platform_public_key, ..
                }) = order_channel(state, &payment).await
                {
                    let cfg = EpayConfig {
                        version, mode, api_url, pid, key_enc, merchant_private_key_enc, platform_public_key,
                    };
                    if let Ok((true, trade_no, money, raw)) =
                        epay::query_paid(&state.http, &state.crypto, &cfg, &payment.no).await
                    {
                        let _ = complete_payment(
                            state,
                            &payment.no,
                            trade_no.as_deref(),
                            money.as_deref(),
                            Some(raw),
                        )
                        .await;
                    }
                }
            }
        }
    }
    .await;
    state
        .db
        .query_opt(r#"SELECT * FROM "Payment" WHERE "id" = $1"#, db_params![payment.id])
        .await
        .ok()
        .flatten()
        .map(|r| PaymentRow::from_row(&r))
        .unwrap_or(payment)
}

pub async fn admin_complete_payment(state: &AppState, id: i32) -> Result<(), AppError> {
    let row = state
        .db
        .query_opt(r#"SELECT "no" FROM "Payment" WHERE "id" = $1"#, db_params![id])
        .await?
        .ok_or_else(|| AppError::not_found(t("pay.notFound")))?;
    let no = row.str("no");
    complete_payment(state, &no, None, None, Some(json!({ "manual": true }))).await?;
    Ok(())
}

pub async fn expire_stale_payments(state: &AppState) -> Result<u64, AppError> {
    let cutoff = Utc::now() - chrono::Duration::seconds(PAYMENT_TTL_SECS);
    let now = Utc::now();
    Ok(state
        .db
        .execute(
            r#"UPDATE "Payment" SET "status" = 'EXPIRED', "updatedAt" = $1 WHERE "status" = 'PENDING' AND "createdAt" < $2"#,
            db_params![now, cutoff],
        )
        .await?)
}
