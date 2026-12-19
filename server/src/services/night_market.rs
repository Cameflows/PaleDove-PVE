use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rand::rngs::OsRng;
use rand::Rng;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::DbTx;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::services::models::{NightMarketOfferRow, NightMarketPeriodRow, PlanRow};
use crate::shared::{iso, money_str, opt_iso};
use crate::state::AppState;

const CONFIG_KEY: &str = "nightMarket";
const HOUR_MS: i64 = 3_600_000;
pub const NIGHT_QUALITIES: &[&str] = &["SELECT", "DELUXE", "PREMIUM", "EXCLUSIVE"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NightDrawRules {
    pub guarantee_enabled: bool,
    pub guarantee_count: i32,
    pub guarantee_quality: String,
    pub quality_probabilities: HashMap<String, i32>,
}

impl Default for NightDrawRules {
    fn default() -> Self {
        let mut qp = HashMap::new();
        qp.insert("SELECT".to_string(), 25);
        qp.insert("DELUXE".to_string(), 25);
        qp.insert("PREMIUM".to_string(), 25);
        qp.insert("EXCLUSIVE".to_string(), 25);
        Self {
            guarantee_enabled: true,
            guarantee_count: 2,
            guarantee_quality: "PREMIUM".to_string(),
            quality_probabilities: qp,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NightPrize {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub plan_id: i32,
    pub cycle: String,
    pub quality: String,
    #[serde(default = "default_dmin")]
    pub discount_min: i32,
    #[serde(default = "default_dmax")]
    pub discount_max: i32,
    #[serde(default = "default_dmode")]
    pub discount_mode: String,
    pub group_key: String,
    #[serde(default = "default_period1")]
    pub eligible_from_period: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_dmin() -> i32 { 10 }
fn default_dmax() -> i32 { 49 }
fn default_dmode() -> String { "ONCE".to_string() }
fn default_period1() -> i32 { 1 }
fn default_true() -> bool { true }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NightConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_now_iso")]
    pub starts_at: String,
    #[serde(default = "default_refresh_h")]
    pub refresh_hours: i32,
    #[serde(default = "default_active_h")]
    pub active_hours: i32,
    #[serde(default)]
    pub draw_rules: NightDrawRules,
    #[serde(default)]
    pub prizes: Vec<NightPrize>,
}

fn default_now_iso() -> String { iso(Utc::now()) }
fn default_refresh_h() -> i32 { 720 }
fn default_active_h() -> i32 { 336 }

impl Default for NightConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            starts_at: iso(Utc::now()),
            refresh_hours: 720,
            active_hours: 336,
            draw_rules: NightDrawRules::default(),
            prizes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NightPrizeSnapshot {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub plan_id: i32,
    pub cycle: String,
    pub quality: String,
    #[serde(default = "default_dmin")]
    pub discount_min: i32,
    #[serde(default = "default_dmax")]
    pub discount_max: i32,
    #[serde(default = "default_dmode")]
    pub discount_mode: String,
    pub group_key: String,
    #[serde(default = "default_period1")]
    pub eligible_from_period: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub product_name: String,
    pub plan_name: String,
    pub original_price: String,
    pub cpu: i32,
    pub memory: i32,
    pub disk: i32,
}

fn quality_index(q: &str) -> Option<usize> {
    NIGHT_QUALITIES.iter().position(|x| *x == q)
}

pub fn valid_night_draw_rules(rules: &NightDrawRules) -> bool {
    if !(1..=6).contains(&rules.guarantee_count) || quality_index(&rules.guarantee_quality).is_none() {
        return false;
    }
    let mut sum = 0;
    for &q in NIGHT_QUALITIES {
        let Some(&p) = rules.quality_probabilities.get(q) else { return false };
        if !(0..=100).contains(&p) {
            return false;
        }
        sum += p;
    }
    sum == 100
}

fn meets_guarantee(quality: &str, rules: &NightDrawRules) -> bool {
    match (quality_index(quality), quality_index(&rules.guarantee_quality)) {
        (Some(a), Some(b)) => a >= b,
        _ => false,
    }
}

fn high_quality(q: &str) -> bool {
    matches!(q, "PREMIUM" | "EXCLUSIVE")
}

pub fn can_complete_night_draw(
    catalog: &[NightPrizeSnapshot],
    rules: &NightDrawRules,
    selected: &[NightPrizeSnapshot],
) -> bool {
    if !valid_night_draw_rules(rules) || selected.len() > 6 {
        return false;
    }
    let mut ids = HashSet::new();
    let mut taken: HashMap<&str, usize> = HashMap::new();
    for p in selected {
        if !ids.insert(p.id.as_str()) {
            return false;
        }
        if rules.quality_probabilities.get(&p.quality).copied().unwrap_or(0) <= 0 {
            return false;
        }
        let c = taken.entry(p.group_key.as_str()).or_insert(0);
        *c += 1;
        if *c > 2 {
            return false;
        }
    }
    let mut groups: HashMap<&str, (usize, usize)> = HashMap::new();
    for p in catalog {
        if ids.contains(p.id.as_str())
            || rules.quality_probabilities.get(&p.quality).copied().unwrap_or(0) <= 0
        {
            continue;
        }
        ids.insert(p.id.as_str());
        let entry = groups.entry(p.group_key.as_str()).or_insert((0, 0));
        entry.0 += 1;
        if meets_guarantee(&p.quality, rules) {
            entry.1 += 1;
        }
    }
    let mut capacity = 0usize;
    let mut guarantee_cap = 0usize;
    for (gk, (total, guar)) in groups {
        let avail = 2usize.saturating_sub(taken.get(gk).copied().unwrap_or(0));
        capacity += avail.min(total);
        guarantee_cap += avail.min(guar);
    }
    let already_g = selected
        .iter()
        .filter(|p| meets_guarantee(&p.quality, rules))
        .count();
    let needed = if rules.guarantee_enabled {
        (rules.guarantee_count.max(0) as usize).saturating_sub(already_g)
    } else {
        0
    };
    let rem = 6 - selected.len();
    capacity >= rem && needed <= rem && guarantee_cap >= needed
}

pub fn night_catalog_stats(catalog: &[NightPrizeSnapshot], rules: &NightDrawRules) -> Value {
    let mut seen = HashSet::new();
    let mut eligible = Vec::new();
    for p in catalog {
        if rules.quality_probabilities.get(&p.quality).copied().unwrap_or(0) > 0
            && seen.insert(p.id.as_str())
        {
            eligible.push(p);
        }
    }
    let mut groups: HashMap<&str, (usize, usize)> = HashMap::new();
    for p in &eligible {
        let g = groups.entry(p.group_key.as_str()).or_insert((0, 0));
        g.0 += 1;
        if meets_guarantee(&p.quality, rules) {
            g.1 += 1;
        }
    }
    let guarantee_capacity: usize = groups.values().map(|&(_, g)| g.min(2)).sum();
    let group_capacity: usize = groups.values().map(|&(t, _)| t.min(2)).sum();
    json!({
        "eligibleCount": eligible.len(),
        "highQualityCount": eligible.iter().filter(|p| high_quality(&p.quality)).count(),
        "guaranteeEligibleCount": eligible.iter().filter(|p| meets_guarantee(&p.quality, rules)).count(),
        "guaranteeCapacity": guarantee_capacity,
        "groupCapacity": group_capacity,
        "eligibleIds": eligible.iter().map(|p| p.id.clone()).collect::<Vec<_>>(),
    })
}

pub struct DrawnCard {
    pub position: i32,
    pub snapshot: Value,
    pub original_price: Decimal,
    pub discount_percent: i32,
    pub amount: Decimal,
}

pub fn draw_night_prizes(
    catalog: &[NightPrizeSnapshot],
    rules: &NightDrawRules,
    fixed: &[(i32, NightPrizeSnapshot)],
) -> Result<Vec<DrawnCard>, AppError> {
    let mut selected: Vec<NightPrizeSnapshot> = fixed.iter().map(|(_, p)| p.clone()).collect();
    if !can_complete_night_draw(catalog, rules, &[]) || !can_complete_night_draw(catalog, rules, &selected) {
        return Err(AppError::bad_request(t("night.invalidCatalog")));
    }
    let mut unique_map = HashMap::new();
    let mut unique = Vec::new();
    for p in catalog {
        if unique_map.insert(p.id.clone(), ()).is_none() {
            unique.push(p.clone());
        }
    }
    let mut rng = OsRng;
    while selected.len() < 6 {
        let candidates: Vec<&NightPrizeSnapshot> = unique
            .iter()
            .filter(|prize| {
                let mut probe = selected.clone();
                probe.push((*prize).clone());
                can_complete_night_draw(&unique, rules, &probe)
            })
            .collect();
        let qualities: Vec<&str> = NIGHT_QUALITIES
            .iter()
            .copied()
            .filter(|q| candidates.iter().any(|p| p.quality == *q))
            .collect();
        let total_w: i32 = qualities
            .iter()
            .map(|q| rules.quality_probabilities.get(*q).copied().unwrap_or(0))
            .sum();
        let mut ticket = rng.gen_range(0..total_w.max(1));
        let mut chosen_q = qualities[0];
        for &q in &qualities {
            ticket -= rules.quality_probabilities.get(q).copied().unwrap_or(0);
            if ticket < 0 {
                chosen_q = q;
                break;
            }
        }
        let pool: Vec<&NightPrizeSnapshot> = candidates
            .into_iter()
            .filter(|p| p.quality == chosen_q)
            .collect();
        let pick = pool[rng.gen_range(0..pool.len())].clone();
        selected.push(pick);
    }
    let fixed_positions: HashSet<i32> = fixed.iter().map(|(pos, _)| *pos).collect();
    let positions: Vec<i32> = (0..6).filter(|p| !fixed_positions.contains(p)).collect();
    let mut drawn: Vec<NightPrizeSnapshot> = selected.into_iter().skip(fixed.len()).collect();
    for i in (1..drawn.len()).rev() {
        let j = rng.gen_range(0..=i);
        drawn.swap(i, j);
    }
    let mut cards = Vec::with_capacity(drawn.len());
    for (idx, prize) in drawn.into_iter().enumerate() {
        let lo = prize.discount_min.min(prize.discount_max);
        let hi = prize.discount_min.max(prize.discount_max);
        let discount_percent = rng.gen_range(lo..=hi);
        let orig = prize.original_price.parse::<Decimal>().unwrap_or(Decimal::ZERO);
        let amount = (orig * Decimal::from(100 - discount_percent) / Decimal::from(100))
            .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
        cards.push(DrawnCard {
            position: positions[idx],
            snapshot: serde_json::to_value(&prize).map_err(AppError::internal)?,
            original_price: orig,
            discount_percent,
            amount,
        });
    }
    Ok(cards)
}

pub async fn lock_night_market_tx(tx: &mut DbTx<'_>) -> Result<(), AppError> {
    let now = Utc::now();
    tx.execute(
        r#"INSERT INTO "Setting" ("key", "value", "updatedAt") VALUES ('nightMarketLock', $1, $2)
           ON CONFLICT ("key") DO UPDATE SET "value" = EXCLUDED."value", "updatedAt" = EXCLUDED."updatedAt""#,
        db_params![json!(0), now],
    )
    .await?;
    Ok(())
}

pub async fn get_night_config_tx(tx: &mut DbTx<'_>) -> Result<NightConfig, AppError> {
    let Some(row) = tx
        .query_opt(r#"SELECT "value" FROM "Setting" WHERE "key" = $1"#, db_params![CONFIG_KEY])
        .await?
    else {
        return Ok(NightConfig::default());
    };
    let val = row.json("value");
    Ok(serde_json::from_value(val).unwrap_or_default())
}

async fn build_catalog_tx(
    tx: &mut DbTx<'_>,
    config: &NightConfig,
    period_number: i32,
) -> Result<Vec<NightPrizeSnapshot>, AppError> {
    let eligible: Vec<&NightPrize> = config
        .prizes
        .iter()
        .filter(|p| p.enabled && p.eligible_from_period <= period_number)
        .collect();
    if eligible.is_empty() {
        return Ok(Vec::new());
    }
    let rows = tx
        .query_all(
            r#"SELECT pl.*, pr."name" AS "productName"
               FROM "Plan" pl
               INNER JOIN "Product" pr ON pr."id" = pl."productId"
               WHERE pl."enabled" = true AND pr."enabled" = true"#,
            db_params![],
        )
        .await?;
    let plans: HashMap<i32, (PlanRow, String)> = rows
        .iter()
        .map(|r| {
            let p = PlanRow::from_row(r);
            (p.id, (p, r.str("productName")))
        })
        .collect();

    let mut out = Vec::new();
    for prize in eligible {
        let Some((plan, prod_name)) = plans.get(&prize.plan_id) else { continue };
        let Some(price) = plan.price_for_cycle(&prize.cycle) else { continue };
        if price <= Decimal::ZERO {
            continue;
        }
        out.push(NightPrizeSnapshot {
            id: prize.id.clone(),
            name: prize.name.clone(),
            description: prize.description.clone(),
            plan_id: prize.plan_id,
            cycle: prize.cycle.clone(),
            quality: prize.quality.clone(),
            discount_min: prize.discount_min,
            discount_max: prize.discount_max,
            discount_mode: prize.discount_mode.clone(),
            group_key: prize.group_key.clone(),
            eligible_from_period: prize.eligible_from_period,
            enabled: prize.enabled,
            product_name: prod_name.clone(),
            plan_name: plan.name.clone(),
            original_price: money_str(price),
            cpu: plan.cpu,
            memory: plan.memory,
            disk: plan.disk,
        });
    }
    Ok(out)
}

fn next_period_info(
    latest: Option<&NightMarketPeriodRow>,
    config: &NightConfig,
    now: DateTime<Utc>,
) -> (i32, DateTime<Utc>) {
    let anchor = latest
        .map(|p| p.refresh_at)
        .or_else(|| DateTime::parse_from_rfc3339(&config.starts_at).ok().map(|d| d.with_timezone(&Utc)))
        .unwrap_or(now);
    let interval_ms = (config.refresh_hours.max(1) as i64) * HOUR_MS;
    let diff = now.timestamp_millis() - anchor.timestamp_millis();
    let skipped = if diff > 0 { diff / interval_ms } else { 0 };
    let num = latest.map(|p| p.number).unwrap_or(0) + 1 + skipped as i32;
    let starts_at = DateTime::from_timestamp_millis(anchor.timestamp_millis() + skipped * interval_ms)
        .unwrap_or(now);
    (num, starts_at)
}

pub fn night_period_dto(p: &NightMarketPeriodRow) -> Value {
    let rules: NightDrawRules = p
        .draw_rules
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    json!({
        "id": p.id,
        "number": p.number,
        "startsAt": iso(p.starts_at),
        "closesAt": iso(p.closes_at),
        "refreshAt": iso(p.refresh_at),
        "drawRules": rules,
    })
}

async fn ensure_period_tx(
    tx: &mut DbTx<'_>,
    config: &NightConfig,
    now: DateTime<Utc>,
) -> Result<(Option<NightMarketPeriodRow>, Option<DateTime<Utc>>), AppError> {
    let latest = tx
        .query_opt(
            r#"SELECT * FROM "NightMarketPeriod" ORDER BY "startsAt" DESC LIMIT 1"#,
            db_params![],
        )
        .await?
        .as_ref()
        .map(NightMarketPeriodRow::from_row);
    if let Some(ref l) = latest {
        if now < l.refresh_at {
            return Ok((Some(l.clone()), Some(l.refresh_at)));
        }
    }
    let (number, starts_at) = next_period_info(latest.as_ref(), config, now);
    if now < starts_at {
        return Ok((None, Some(starts_at)));
    }
    let catalog = build_catalog_tx(tx, config, number).await?;
    if !can_complete_night_draw(&catalog, &config.draw_rules, &[]) {
        return Ok((None, None));
    }
    let closes_at = DateTime::from_timestamp_millis(
        starts_at.timestamp_millis() + (config.active_hours as i64) * HOUR_MS,
    )
    .unwrap_or(starts_at);
    let refresh_at = DateTime::from_timestamp_millis(
        starts_at.timestamp_millis() + (config.refresh_hours as i64) * HOUR_MS,
    )
    .unwrap_or(starts_at);
    let cat_json = serde_json::to_value(&catalog).map_err(AppError::internal)?;
    let rules_json = serde_json::to_value(&config.draw_rules).map_err(AppError::internal)?;
    let row = tx
        .query_one(
            r#"INSERT INTO "NightMarketPeriod" ("number", "startsAt", "closesAt", "refreshAt", "currentAct", "catalog", "drawRules")
               VALUES ($1, $2, $3, $4, 2, $5, $6)
               RETURNING *"#,
            db_params![number, starts_at, closes_at, refresh_at, cat_json, rules_json],
        )
        .await?;
    let period = NightMarketPeriodRow::from_row(&row);
    let next_at = period.refresh_at;
    Ok((Some(period), Some(next_at)))
}

async fn load_pool_offers_tx(
    tx: &mut DbTx<'_>,
    pool_id: i32,
) -> Result<Vec<(NightMarketOfferRow, Option<(i32, String, Option<DateTime<Utc>>)>, Option<i32>)>, AppError> {
    let rows = tx
        .query_all(
            r#"SELECT o.*, inv."status" AS "invStatus", inv."expiresAt" AS "invExpiresAt", ord."instanceId" AS "ordInstanceId"
               FROM "NightMarketOffer" o
               LEFT JOIN "Invoice" inv ON inv."id" = o."invoiceId"
               LEFT JOIN "Order" ord ON ord."id" = o."orderId"
               WHERE o."poolId" = $1
               ORDER BY o."position" ASC"#,
            db_params![pool_id],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let offer = NightMarketOfferRow::from_row(&r);
        let inv = offer.invoice_id.and_then(|iid| {
            r.opt_str("invStatus")
                .map(|st| (iid, st, r.opt_datetime("invExpiresAt")))
        });
        let inst_id = r.opt_i32("ordInstanceId");
        out.push((offer, inv, inst_id));
    }
    Ok(out)
}

fn offer_dto(
    offer: &NightMarketOfferRow,
    inv: Option<&(i32, String, Option<DateTime<Utc>>)>,
    inst_id: Option<i32>,
    now: DateTime<Utc>,
    admin_reveal: bool,
) -> Value {
    let prize: NightPrizeSnapshot =
        serde_json::from_value(offer.snapshot.clone()).unwrap_or_else(|_| NightPrizeSnapshot {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            plan_id: 0,
            cycle: "MONTHLY".to_string(),
            quality: "SELECT".to_string(),
            discount_min: 10,
            discount_max: 49,
            discount_mode: "ONCE".to_string(),
            group_key: String::new(),
            eligible_from_period: 1,
            enabled: true,
            product_name: String::new(),
            plan_name: String::new(),
            original_price: money_str(offer.original_price),
            cpu: 0,
            memory: 0,
            disk: 0,
        });
    let pending_inv = inv.is_some_and(|(_, st, exp)| {
        st == "PROCESSING" || (st == "PENDING" && exp.is_none_or(|e| e > now))
    });
    let mut obj = json!({
        "id": offer.id,
        "position": offer.position,
        "quality": prize.quality,
        "revealedAt": opt_iso(offer.revealed_at),
        "purchasedAt": opt_iso(offer.purchased_at),
        "invoiceId": if admin_reveal { offer.invoice_id } else if pending_inv { inv.map(|(id, _, _)| *id) } else { None },
        "instanceId": inst_id,
    });
    if admin_reveal || offer.revealed_at.is_some() {
        obj["prize"] = serde_json::to_value(&prize).unwrap_or(Value::Null);
        obj["discountPercent"] = json!(offer.discount_percent);
        obj["amount"] = json!(money_str(offer.amount));
    }
    if admin_reveal {
        obj["invoiceStatus"] = json!(inv.map(|(_, st, _)| st.as_str()));
    }
    obj
}

pub async fn admin_night_market(state: &AppState) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let config = get_night_config_tx(&mut tx).await?;
            let now = Utc::now();
            let period = if config.enabled {
                ensure_period_tx(&mut tx, &config, now).await?.0
            } else {
                tx.query_opt(
                    r#"SELECT * FROM "NightMarketPeriod" ORDER BY "startsAt" DESC LIMIT 1"#,
                    db_params![],
                )
                .await?
                .as_ref()
                .map(NightMarketPeriodRow::from_row)
            };
            let latest = match period {
                Some(p) => Some(p),
                None => tx
                    .query_opt(
                        r#"SELECT * FROM "NightMarketPeriod" ORDER BY "startsAt" DESC LIMIT 1"#,
                        db_params![],
                    )
                    .await?
                    .as_ref()
                    .map(NightMarketPeriodRow::from_row),
            };
            let (draft_num, draft_starts) = next_period_info(latest.as_ref(), &config, now);
            let catalog = build_catalog_tx(&mut tx, &config, draft_num).await?;
            tx.commit().await?;
            let mut stats = night_catalog_stats(&catalog, &config.draw_rules);
            if let Some(obj) = stats.as_object_mut() {
                obj.insert("config".to_string(), serde_json::to_value(&config).unwrap_or(Value::Null));
                obj.insert("period".to_string(), latest.as_ref().map(night_period_dto).unwrap_or(Value::Null));
                obj.insert("draftPeriodNumber".to_string(), json!(draft_num));
                obj.insert("draftStartsAt".to_string(), json!(iso(draft_starts)));
            }
            Ok(stats)
        })
        .await
}

pub async fn save_night_config(state: &AppState, config: NightConfig) -> Result<(), AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let prev = get_night_config_tx(&mut tx).await?;
            let now = Utc::now();
            if prev.enabled {
                let _ = ensure_period_tx(&mut tx, &prev, now).await?;
            }
            let latest = tx
                .query_opt(
                    r#"SELECT * FROM "NightMarketPeriod" ORDER BY "startsAt" DESC LIMIT 1"#,
                    db_params![],
                )
                .await?
                .as_ref()
                .map(NightMarketPeriodRow::from_row);
            let (draft_num, _) = next_period_info(latest.as_ref(), &config, now);
            let catalog = build_catalog_tx(&mut tx, &config, draft_num).await?;
            if config.enabled && !can_complete_night_draw(&catalog, &config.draw_rules, &[]) {
                return Err(AppError::bad_request(t("night.invalidCatalog")));
            }
            let val = serde_json::to_value(&config).map_err(AppError::internal)?;
            tx.execute(
                r#"INSERT INTO "Setting" ("key", "value", "updatedAt") VALUES ($1, $2, $3)
                   ON CONFLICT ("key") DO UPDATE SET "value" = EXCLUDED."value", "updatedAt" = EXCLUDED."updatedAt""#,
                db_params![CONFIG_KEY, val, now],
            )
            .await?;
            if config.enabled {
                let _ = ensure_period_tx(&mut tx, &config, now).await?;
            }
            tx.commit().await?;
            Ok(())
        })
        .await?;
    state.settings.invalidate_key(CONFIG_KEY).await;
    Ok(())
}

pub async fn get_user_night_market(state: &AppState, user_id: i32) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let now = Utc::now();
            let config = get_night_config_tx(&mut tx).await?;
            if !config.enabled {
                tx.commit().await?;
                return Ok(json!({
                    "state": "disabled",
                    "serverTime": iso(now),
                    "period": Value::Null,
                    "offers": [],
                    "nextStartsAt": Value::Null,
                }));
            }
            let (period_opt, next_at) = ensure_period_tx(&mut tx, &config, now).await?;
            let Some(period) = period_opt else {
                tx.commit().await?;
                return Ok(json!({
                    "state": if next_at.is_some() { "scheduled" } else { "unavailable" },
                    "serverTime": iso(now),
                    "period": Value::Null,
                    "offers": [],
                    "nextStartsAt": opt_iso(next_at),
                }));
            };
            let open = now >= period.starts_at && now < period.closes_at;
            let mut pool_id = tx
                .query_opt(
                    r#"SELECT "id" FROM "NightMarketPool" WHERE "userId" = $1 AND "periodId" = $2"#,
                    db_params![user_id, period.id],
                )
                .await?
                .map(|r| r.i32("id"));
            if pool_id.is_none() && open {
                let catalog: Vec<NightPrizeSnapshot> =
                    serde_json::from_value(period.catalog.clone()).unwrap_or_default();
                let rules: NightDrawRules = period
                    .draw_rules
                    .as_ref()
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let cards = draw_night_prizes(&catalog, &rules, &[])?;
                let pid = tx
                    .query_one(
                        r#"INSERT INTO "NightMarketPool" ("userId", "periodId", "createdAt") VALUES ($1, $2, $3) RETURNING "id""#,
                        db_params![user_id, period.id, now],
                    )
                    .await?
                    .i32("id");
                for card in cards {
                    tx.execute(
                        r#"INSERT INTO "NightMarketOffer" ("poolId", "position", "snapshot", "discountPercent", "originalPrice", "amount")
                           VALUES ($1, $2, $3, $4, $5, $6)"#,
                        db_params![pid, card.position, card.snapshot, card.discount_percent, card.original_price, card.amount],
                    )
                    .await?;
                }
                pool_id = Some(pid);
            }
            let offers = match pool_id {
                Some(pid) => load_pool_offers_tx(&mut tx, pid)
                    .await?
                    .iter()
                    .map(|(o, inv, inst_id)| offer_dto(o, inv.as_ref(), *inst_id, now, false))
                    .collect(),
                None => Vec::new(),
            };
            tx.commit().await?;
            Ok(json!({
                "state": if open { "open" } else { "closed" },
                "serverTime": iso(now),
                "period": night_period_dto(&period),
                "nextStartsAt": iso(period.refresh_at),
                "offers": offers,
            }))
        })
        .await
}

async fn read_admin_user_night_tx(tx: &mut DbTx<'_>, user_id: i32) -> Result<Value, AppError> {
    let user = tx
        .query_opt(r#"SELECT "role" FROM "User" WHERE "id" = $1"#, db_params![user_id])
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let role = user.str("role");
    let now = Utc::now();
    let config = get_night_config_tx(tx).await?;
    let (period, next_at) = if config.enabled {
        ensure_period_tx(tx, &config, now).await?
    } else {
        let p = tx
            .query_opt(
                r#"SELECT * FROM "NightMarketPeriod" ORDER BY "startsAt" DESC LIMIT 1"#,
                db_params![],
            )
            .await?
            .as_ref()
            .map(NightMarketPeriodRow::from_row);
        (p, None)
    };
    let pool_row = if let Some(ref p) = period {
        tx.query_opt(
            r#"SELECT "id", "createdAt" FROM "NightMarketPool" WHERE "userId" = $1 AND "periodId" = $2"#,
            db_params![user_id, p.id],
        )
        .await?
    } else {
        None
    };
    let pool_id = pool_row.as_ref().map(|r| r.i32("id"));
    let generated_at = pool_row.as_ref().map(|r| r.datetime("createdAt"));
    let open = config.enabled
        && period
            .as_ref()
            .is_some_and(|p| now >= p.starts_at && now < p.closes_at);
    let raw_offers = match pool_id {
        Some(pid) => load_pool_offers_tx(tx, pid).await?,
        None => Vec::new(),
    };
    let has_processing = raw_offers
        .iter()
        .any(|(_, inv, _)| inv.as_ref().is_some_and(|(_, st, _)| st == "PROCESSING"));
    let all_purchased =
        raw_offers.len() == 6 && raw_offers.iter().all(|(o, _, _)| o.purchased_at.is_some());
    let reset_blocked = if role != "USER" {
        Some("role")
    } else if !open {
        Some("closed")
    } else if has_processing {
        Some("processing")
    } else if all_purchased {
        Some("purchased")
    } else {
        None
    };
    let state_str = if !config.enabled {
        "disabled"
    } else if open {
        "open"
    } else if period.is_some() {
        "closed"
    } else if next_at.is_some() {
        "scheduled"
    } else {
        "unavailable"
    };
    let offers_json: Vec<Value> = raw_offers
        .iter()
        .map(|(o, inv, inst_id)| offer_dto(o, inv.as_ref(), *inst_id, now, true))
        .collect();
    Ok(json!({
        "state": state_str,
        "serverTime": iso(now),
        "period": period.as_ref().map(night_period_dto),
        "nextStartsAt": opt_iso(period.as_ref().map(|p| p.refresh_at).or(next_at)),
        "poolId": pool_id,
        "generatedAt": opt_iso(generated_at),
        "offers": offers_json,
        "resetBlockedReason": reset_blocked,
    }))
}

pub async fn admin_user_night_market(state: &AppState, user_id: i32) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let res = read_admin_user_night_tx(&mut tx, user_id).await?;
            tx.commit().await?;
            Ok(res)
        })
        .await
}

pub async fn reset_user_night_market(
    state: &AppState,
    user_id: i32,
    period_id: i32,
    offer_ids: &[i32],
) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let cur = read_admin_user_night_tx(&mut tx, user_id).await?;
            if let Some(reason) = cur.get("resetBlockedReason").and_then(|v| v.as_str()) {
                return Err(AppError::conflict(t(&format!("night.resetBlocked.{reason}"))));
            }
            let cur_period_id = cur.get("period").and_then(|p| p.get("id")).and_then(|v| v.as_i64());
            let cur_offers = cur.get("offers").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            if cur_period_id != Some(period_id as i64)
                || cur_offers.len() != offer_ids.len()
                || cur_offers
                    .iter()
                    .any(|o| !offer_ids.contains(&(o["id"].as_i64().unwrap_or(-1) as i32)))
            {
                return Err(AppError::conflict(t("night.resetStale")));
            }
            let period_row = tx
                .query_one(r#"SELECT * FROM "NightMarketPeriod" WHERE "id" = $1"#, db_params![period_id])
                .await?;
            let period = NightMarketPeriodRow::from_row(&period_row);
            let mut retained: Vec<(i32, NightPrizeSnapshot)> = Vec::new();
            let mut replace_ids: Vec<i32> = Vec::new();
            let mut pending_invoices: Vec<i32> = Vec::new();
            for o in &cur_offers {
                let oid = o["id"].as_i64().unwrap_or(0) as i32;
                if o.get("purchasedAt").and_then(|v| v.as_str()).is_some() {
                    let pos = o["position"].as_i64().unwrap_or(0) as i32;
                    let prize: NightPrizeSnapshot =
                        serde_json::from_value(o["prize"].clone()).map_err(AppError::internal)?;
                    retained.push((pos, prize));
                } else {
                    if o.get("invoiceStatus").and_then(|v| v.as_str()) == Some("PAID") {
                        return Err(AppError::conflict(t("night.resetBlocked.processing")));
                    }
                    if o.get("invoiceStatus").and_then(|v| v.as_str()) == Some("PENDING") {
                        if let Some(iid) = o.get("invoiceId").and_then(|v| v.as_i64()) {
                            pending_invoices.push(iid as i32);
                        }
                    }
                    replace_ids.push(oid);
                }
            }
            let now = Utc::now();
            let mut canceled = 0usize;
            for iid in &pending_invoices {
                let n = tx
                    .execute(
                        r#"UPDATE "Invoice" SET "status" = 'CANCELED', "updatedAt" = $1
                           WHERE "id" = $2 AND "userId" = $3 AND "status" = 'PENDING'"#,
                        db_params![now, *iid, user_id],
                    )
                    .await?;
                canceled += n as usize;
            }
            if canceled != pending_invoices.len() {
                return Err(AppError::conflict(t("night.resetBlocked.processing")));
            }
            let catalog: Vec<NightPrizeSnapshot> =
                serde_json::from_value(period.catalog.clone()).unwrap_or_default();
            let rules: NightDrawRules = period
                .draw_rules
                .as_ref()
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let cards = draw_night_prizes(&catalog, &rules, &retained)?;
            let pool_id = match cur.get("poolId").and_then(|v| v.as_i64()) {
                Some(pid) => pid as i32,
                None => tx
                    .query_one(
                        r#"INSERT INTO "NightMarketPool" ("userId", "periodId", "createdAt") VALUES ($1, $2, $3) RETURNING "id""#,
                        db_params![user_id, period.id, now],
                    )
                    .await?
                    .i32("id"),
            };
            for rid in replace_ids {
                tx.execute(
                    r#"DELETE FROM "NightMarketOffer" WHERE "poolId" = $1 AND "id" = $2"#,
                    db_params![pool_id, rid],
                )
                .await?;
            }
            for card in cards {
                tx.execute(
                    r#"INSERT INTO "NightMarketOffer" ("poolId", "position", "snapshot", "discountPercent", "originalPrice", "amount")
                       VALUES ($1, $2, $3, $4, $5, $6)"#,
                    db_params![pool_id, card.position, card.snapshot, card.discount_percent, card.original_price, card.amount],
                )
                .await?;
            }
            let market = read_admin_user_night_tx(&mut tx, user_id).await?;
            tx.commit().await?;
            Ok(json!({
                "market": market,
                "canceledInvoices": canceled,
                "retainedOffers": retained.len(),
            }))
        })
        .await
}

pub struct ValidatedNightOffer {
    pub offer: NightMarketOfferRow,
    pub prize: NightPrizeSnapshot,
    pub period_id: i32,
    pub closes_at: DateTime<Utc>,
    pub invoice: Option<(i32, String, Option<DateTime<Utc>>)>,
    pub order_instance_id: Option<i32>,
}

pub async fn require_night_offer_tx(
    tx: &mut DbTx<'_>,
    user_id: i32,
    id: i32,
    reveal: bool,
    expect_plan_id: Option<i32>,
    expect_cycle: Option<&str>,
    expect_invoice_id: Option<i32>,
) -> Result<ValidatedNightOffer, AppError> {
    let row = tx
        .query_opt(
            r#"SELECT o.*, p."periodId" AS "poolPeriodId",
                      per."startsAt" AS "perStartsAt", per."closesAt" AS "perClosesAt",
                      inv."status" AS "invStatus", inv."expiresAt" AS "invExpiresAt",
                      ord."instanceId" AS "ordInstanceId"
               FROM "NightMarketOffer" o
               INNER JOIN "NightMarketPool" p ON p."id" = o."poolId"
               INNER JOIN "NightMarketPeriod" per ON per."id" = p."periodId"
               LEFT JOIN "Invoice" inv ON inv."id" = o."invoiceId"
               LEFT JOIN "Order" ord ON ord."id" = o."orderId"
               WHERE o."id" = $1 AND p."userId" = $2"#,
            db_params![id, user_id],
        )
        .await?
        .ok_or_else(|| AppError::not_found(t("night.offerMissing")))?;
    let offer = NightMarketOfferRow::from_row(&row);
    let config = get_night_config_tx(tx).await?;
    let now = Utc::now();
    let starts_at = row.datetime("perStartsAt");
    let closes_at = row.datetime("perClosesAt");
    if !config.enabled || now < starts_at || now >= closes_at {
        return Err(AppError::conflict(t("night.closed")));
    }
    if !reveal && offer.revealed_at.is_none() {
        return Err(AppError::bad_request(t("night.revealFirst")));
    }
    if !reveal && offer.purchased_at.is_some() {
        return Err(AppError::conflict(t("night.purchased")));
    }
    let prize: NightPrizeSnapshot =
        serde_json::from_value(offer.snapshot.clone()).map_err(AppError::internal)?;
    if expect_plan_id.is_some_and(|pid| pid != prize.plan_id)
        || expect_cycle.is_some_and(|c| c != prize.cycle)
    {
        return Err(AppError::bad_request(t("night.mismatch")));
    }
    let inv = offer.invoice_id.and_then(|iid| {
        row.opt_str("invStatus")
            .map(|st| (iid, st, row.opt_datetime("invExpiresAt")))
    });
    if let Some(want_inv) = expect_invoice_id {
        if offer.invoice_id != Some(want_inv)
            || inv.as_ref().map(|(_, s, _)| s.as_str()) != Some("PROCESSING")
        {
            return Err(AppError::conflict(t("night.invoiceMismatch")));
        }
        if inv.as_ref().and_then(|(_, _, exp)| *exp).is_some_and(|e| e <= now) {
            return Err(AppError::conflict(t("night.closed")));
        }
    }
    Ok(ValidatedNightOffer {
        offer,
        prize,
        period_id: row.i32("poolPeriodId"),
        closes_at,
        invoice: inv,
        order_instance_id: row.opt_i32("ordInstanceId"),
    })
}

pub async fn reveal_night_offer(state: &AppState, user_id: i32, id: i32) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let mut v = require_night_offer_tx(&mut tx, user_id, id, true, None, None, None).await?;
            let now = Utc::now();
            if v.offer.revealed_at.is_none() {
                tx.execute(
                    r#"UPDATE "NightMarketOffer" SET "revealedAt" = $1 WHERE "id" = $2"#,
                    db_params![now, id],
                )
                .await?;
                v.offer.revealed_at = Some(now);
            }
            tx.commit().await?;
            Ok(offer_dto(&v.offer, v.invoice.as_ref(), v.order_instance_id, now, false))
        })
        .await
}

pub async fn night_checkout_quote(state: &AppState, user_id: i32, id: i32) -> Result<Value, AppError> {
    state
        .kv
        .with_app_lock("night-market", 30_000, || async {
            let mut tx = state.db.begin().await?;
            lock_night_market_tx(&mut tx).await?;
            let v = require_night_offer_tx(&mut tx, user_id, id, false, None, None, None).await?;
            let now = Utc::now();
            tx.commit().await?;
            Ok(json!({
                "offer": offer_dto(&v.offer, v.invoice.as_ref(), v.order_instance_id, now, false),
                "closesAt": iso(v.closes_at),
            }))
        })
        .await
}
