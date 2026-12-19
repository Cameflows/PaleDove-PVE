use chrono::Utc;
use rand::rngs::OsRng;
use rand::Rng;
use rust_decimal::Decimal;
use serde_json::{json, Value};

use crate::db::{Db, DbTx};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::services::models::CouponRow;
use crate::services::serializers::{discount_of, recurring_discount, renewal_price};
use crate::shared::{iso, money_str, BILLING_CYCLES};
use crate::state::AppState;

pub use crate::services::serializers::{
    discount_of as calc_discount_of, recurring_discount as calc_recurring_discount,
};

pub fn normalize_coupon_code(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}

pub fn generate_coupon_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = OsRng;
    (0..8)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

fn id_list(v: Option<&Value>) -> Option<Vec<i32>> {
    let arr = v?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|x| x.as_i64())
            .filter(|&x| x >= i32::MIN as i64 && x <= i32::MAX as i64)
            .map(|x| x as i32)
            .collect(),
    )
}

fn cycle_list(v: Option<&Value>) -> Option<Vec<String>> {
    let arr = v?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|x| x.as_str())
            .filter(|s| BILLING_CYCLES.contains(s))
            .map(ToString::to_string)
            .collect(),
    )
}

pub struct CouponTarget<'a> {
    pub user_id: i32,
    pub kind: &'a str, // "NEW" | "RENEW"
    pub product_id: Option<i32>,
    pub plan_id: Option<i32>,
    pub cycle: &'a str,
    pub amount: Decimal,
    pub periods: i32,
}

async fn validate_and_calc(
    state: &AppState,
    coupon: CouponRow,
    target: &CouponTarget<'_>,
    has_product_plan_match: bool,
    paid_orders: i64,
    user_uses: i64,
) -> Result<(CouponRow, Decimal), AppError> {
    if !coupon.enabled {
        return Err(AppError::bad_request(t("coupon.notFound")));
    }
    let now = Utc::now();
    if coupon.starts_at.is_some_and(|s| s > now) {
        return Err(AppError::bad_request(t("coupon.notStarted")));
    }
    if coupon.expires_at.is_some_and(|e| e <= now) {
        return Err(AppError::bad_request(t("coupon.expired")));
    }
    if coupon.max_uses.is_some_and(|max| coupon.used_count >= max) {
        return Err(AppError::bad_request(t("coupon.exhausted")));
    }
    if coupon.scope != "ALL" && coupon.scope != target.kind {
        return Err(AppError::bad_request(t(if coupon.scope == "NEW" {
            "coupon.newOnly"
        } else {
            "coupon.renewOnly"
        })));
    }
    let products_opt = id_list(coupon.product_ids.as_ref()).filter(|v| !v.is_empty());
    if let Some(ref products) = products_opt {
        if target.product_id.is_none_or(|pid| !products.contains(&pid)) {
            return Err(AppError::bad_request(t("coupon.productMismatch")));
        }
    }
    if let Some(plans) = id_list(coupon.plan_ids.as_ref()).filter(|v| !v.is_empty()) {
        if !target.plan_id.is_some_and(|pid| plans.contains(&pid)) {
            if products_opt.is_none() || target.plan_id.is_none() || has_product_plan_match {
                return Err(AppError::bad_request(t("coupon.planMismatch")));
            }
        }
    }
    if let Some(cycles) = cycle_list(coupon.cycles.as_ref()) {
        if !cycles.iter().any(|c| c == target.cycle) {
            return Err(AppError::bad_request(t("coupon.cycleMismatch")));
        }
    }
    if target.amount <= Decimal::ZERO {
        return Err(AppError::bad_request(t("coupon.freeOrder")));
    }
    if let Some(min_amt) = coupon.min_amount {
        if target.amount < min_amt {
            let site = state.settings.site().await;
            return Err(AppError::bad_request(t_vars(
                "coupon.minAmount",
                &[("amount", &format!("{}{}", site.currency, money_str(min_amt)))],
            )));
        }
    }
    if coupon.new_user_only && paid_orders > 0 {
        return Err(AppError::bad_request(t("coupon.newUserOnly")));
    }
    if coupon.per_user.is_some_and(|limit| user_uses >= limit as i64) {
        return Err(AppError::bad_request(t("coupon.userLimit")));
    }
    let periods = target.periods.max(1);
    let discount = if coupon.mode == "RECURRING" {
        recurring_discount(
            &coupon.r#type,
            coupon.value,
            coupon.max_discount,
            target.amount / Decimal::from(periods),
            periods,
        )
    } else {
        discount_of(&coupon.r#type, coupon.value, coupon.max_discount, target.amount)
    };
    Ok((coupon, discount))
}

pub async fn quote_coupon_db(
    state: &AppState,
    db: &Db,
    raw_code: &str,
    target: &CouponTarget<'_>,
) -> Result<(CouponRow, Decimal), AppError> {
    let code = normalize_coupon_code(raw_code);
    let row = db
        .query_opt(r#"SELECT * FROM "Coupon" WHERE "code" = $1"#, db_params![code])
        .await?
        .ok_or_else(|| AppError::bad_request(t("coupon.notFound")))?;
    let coupon = CouponRow::from_row(&row);
    let mut has_prod_plan = false;
    if let Some(plans) = id_list(coupon.plan_ids.as_ref()) {
        if !plans.is_empty() {
            if let Some(prod_id) = target.product_id {
                let prod_plans = db
                    .query_all(
                        r#"SELECT "id" FROM "Plan" WHERE "productId" = $1"#,
                        db_params![prod_id],
                    )
                    .await?;
                has_prod_plan = prod_plans.iter().any(|r| plans.contains(&r.i32("id")));
            }
        }
    }
    let paid_orders = if coupon.new_user_only {
        db.query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Order" WHERE "userId" = $1 AND "status" = 'PAID'"#,
            db_params![target.user_id],
        )
        .await?
        .i64("cnt")
    } else {
        0
    };
    let user_uses = if coupon.per_user.is_some() {
        db.query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "CouponUsage" WHERE "couponId" = $1 AND "userId" = $2"#,
            db_params![coupon.id, target.user_id],
        )
        .await?
        .i64("cnt")
    } else {
        0
    };
    validate_and_calc(state, coupon, target, has_prod_plan, paid_orders, user_uses).await
}

pub async fn quote_coupon_tx(
    state: &AppState,
    tx: &mut DbTx<'_>,
    raw_code: &str,
    target: &CouponTarget<'_>,
) -> Result<(CouponRow, Decimal), AppError> {
    let code = normalize_coupon_code(raw_code);
    let row = tx
        .query_opt(r#"SELECT * FROM "Coupon" WHERE "code" = $1"#, db_params![code])
        .await?
        .ok_or_else(|| AppError::bad_request(t("coupon.notFound")))?;
    let coupon = CouponRow::from_row(&row);
    let mut has_prod_plan = false;
    if let Some(plans) = id_list(coupon.plan_ids.as_ref()) {
        if !plans.is_empty() {
            if let Some(prod_id) = target.product_id {
                let prod_plans = tx
                    .query_all(
                        r#"SELECT "id" FROM "Plan" WHERE "productId" = $1"#,
                        db_params![prod_id],
                    )
                    .await?;
                has_prod_plan = prod_plans.iter().any(|r| plans.contains(&r.i32("id")));
            }
        }
    }
    let paid_orders = if coupon.new_user_only {
        tx.query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Order" WHERE "userId" = $1 AND "status" = 'PAID'"#,
            db_params![target.user_id],
        )
        .await?
        .i64("cnt")
    } else {
        0
    };
    let user_uses = if coupon.per_user.is_some() {
        tx.query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "CouponUsage" WHERE "couponId" = $1 AND "userId" = $2"#,
            db_params![coupon.id, target.user_id],
        )
        .await?
        .i64("cnt")
    } else {
        0
    };
    validate_and_calc(state, coupon, target, has_prod_plan, paid_orders, user_uses).await
}

pub async fn consume_coupon_tx(
    tx: &mut DbTx<'_>,
    coupon: &CouponRow,
    order_id: i32,
    user_id: i32,
    amount: Decimal,
    discount: Decimal,
) -> Result<(), AppError> {
    let now = Utc::now();
    let updated = if let Some(max) = coupon.max_uses {
        tx.execute(
            r#"UPDATE "Coupon" SET "usedCount" = "usedCount" + 1, "updatedAt" = $1
               WHERE "id" = $2 AND "enabled" = true AND "usedCount" < $3"#,
            db_params![now, coupon.id, max],
        )
        .await?
    } else {
        tx.execute(
            r#"UPDATE "Coupon" SET "usedCount" = "usedCount" + 1, "updatedAt" = $1
               WHERE "id" = $2 AND "enabled" = true"#,
            db_params![now, coupon.id],
        )
        .await?
    };
    if updated == 0 {
        return Err(AppError::bad_request(t("coupon.exhausted")));
    }
    tx.execute(
        r#"INSERT INTO "CouponUsage" ("couponId", "userId", "orderId", "amount", "discount", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6)"#,
        db_params![coupon.id, user_id, order_id, amount, discount, now],
    )
    .await?;
    tx.execute(
        r#"UPDATE "Order" SET "couponId" = $1 WHERE "id" = $2"#,
        db_params![coupon.id, order_id],
    )
    .await?;
    if let Some(limit) = coupon.per_user {
        let count = tx
            .query_one(
                r#"SELECT COUNT(*) AS "cnt" FROM "CouponUsage" WHERE "couponId" = $1 AND "userId" = $2"#,
                db_params![coupon.id, user_id],
            )
            .await?
            .i64("cnt");
        if count > limit as i64 {
            return Err(AppError::bad_request(t("coupon.userLimit")));
        }
    }
    Ok(())
}

pub async fn release_coupon_tx(tx: &mut DbTx<'_>, order_id: i32) -> Result<(), AppError> {
    let Some(usage) = tx
        .query_opt(
            r#"SELECT "id", "couponId" FROM "CouponUsage" WHERE "orderId" = $1"#,
            db_params![order_id],
        )
        .await?
    else {
        return Ok(());
    };
    let uid = usage.i32("id");
    let cid = usage.i32("couponId");
    tx.execute(r#"DELETE FROM "CouponUsage" WHERE "id" = $1"#, db_params![uid])
        .await?;
    tx.execute(
        r#"UPDATE "Coupon" SET "usedCount" = CASE WHEN "usedCount" > 0 THEN "usedCount" - 1 ELSE 0 END, "updatedAt" = $1 WHERE "id" = $2"#,
        db_params![Utc::now(), cid],
    )
    .await?;
    Ok(())
}

pub fn to_coupon_usage_json(
    id: i32,
    user_id: i32,
    username: &str,
    order_no: &str,
    order_type: &str,
    amount: Decimal,
    discount: Decimal,
    created_at: chrono::DateTime<Utc>,
) -> Value {
    json!({
        "id": id,
        "user": { "id": user_id, "username": username },
        "orderNo": order_no,
        "orderType": order_type,
        "amount": money_str(amount),
        "discount": money_str(discount),
        "createdAt": iso(created_at),
    })
}

pub fn calc_renewal_price(
    price: Decimal,
    night_renew_price: Option<Decimal>,
    coupon: Option<&CouponRow>,
) -> Decimal {
    renewal_price(
        price,
        night_renew_price,
        coupon.map(|c| (c.r#type.as_str(), c.value, c.max_discount)),
    )
}
