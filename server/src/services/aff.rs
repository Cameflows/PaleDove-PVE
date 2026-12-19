use std::collections::HashSet;

use chrono::Utc;
use rand::rngs::OsRng;
use rand::Rng;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};

use crate::db::DbTx;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::services::models::{change_balance_tx, AffLogRow, OrderRow, UserRow};
use crate::shared::{decimal_from_f64, iso, money_str, opt_iso};
use crate::state::AppState;

const CODE_CHARS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

fn new_code() -> String {
    let mut rng = OsRng;
    (0..8)
        .map(|_| CODE_CHARS[rng.gen_range(0..CODE_CHARS.len())] as char)
        .collect()
}

pub fn mask_name(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= 2 {
        return format!("{}***", chars.first().copied().unwrap_or(' '));
    }
    let head: String = chars.iter().take(2).collect();
    let tail = chars.last().copied().unwrap_or(' ');
    format!("{head}***{tail}")
}

pub async fn ensure_aff_code(state: &AppState, user_id: i32, current: Option<&str>) -> Result<String, AppError> {
    if let Some(c) = current.filter(|s| !s.is_empty()) {
        return Ok(c.to_string());
    }
    for _ in 0..5 {
        let code = new_code();
        let res = state
            .db
            .execute(
                r#"UPDATE "User" SET "affCode" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "affCode" IS NULL"#,
                db_params![code.clone(), Utc::now(), user_id],
            )
            .await;
        match res {
            Ok(n) if n > 0 => return Ok(code),
            Ok(_) => {
                let row = state
                    .db
                    .query_one(r#"SELECT "affCode" FROM "User" WHERE "id" = $1"#, db_params![user_id])
                    .await?;
                if let Some(existing) = row.opt_str("affCode") {
                    return Ok(existing);
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("UNIQUE") || msg.contains("duplicate key") || msg.contains("23505") {
                    continue;
                }
                return Err(e.into());
            }
        }
    }
    Err(AppError::internal("failed to generate aff code"))
}

pub async fn add_aff_credit_tx(tx: &mut DbTx<'_>, user_id: i32, amount: Decimal) -> Result<(), AppError> {
    if amount > Decimal::ZERO {
        tx.execute(
            r#"UPDATE "User" SET "affCredit" = "affCredit" + $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![amount, Utc::now(), user_id],
        )
        .await?;
    }
    Ok(())
}

async fn change_aff_tx(
    tx: &mut DbTx<'_>,
    user_id: i32,
    delta: Decimal,
    log_type: &str,
    invitee_id: Option<i32>,
    order_id: Option<i32>,
    order_amount: Option<Decimal>,
    rate: Option<Decimal>,
    effective_at: Option<chrono::DateTime<Utc>>,
) -> Result<Decimal, AppError> {
    let now = Utc::now();
    let row = tx
        .query_one(
            r#"UPDATE "User" SET "affBalance" = "affBalance" + $1, "updatedAt" = $2 WHERE "id" = $3 RETURNING "affBalance""#,
            db_params![delta, now, user_id],
        )
        .await?;
    let next = row.decimal("affBalance");
    tx.execute(
        r#"INSERT INTO "AffLog" ("userId", "type", "amount", "balanceAfter", "inviteeId", "orderId", "orderAmount", "rate", "status", "effectiveAt", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'SETTLED', $9, $10)"#,
        db_params![user_id, log_type, delta, next, invitee_id, order_id, order_amount, rate, effective_at, now],
    )
    .await?;
    Ok(next)
}

pub async fn award_commission_tx(
    state: &AppState,
    tx: &mut DbTx<'_>,
    order: &OrderRow,
) -> Result<(), AppError> {
    if order.amount <= Decimal::ZERO {
        return Ok(());
    }
    let settings = state.settings.site().await;
    let percent = if order.r#type == "NEW" {
        settings.aff_rate_new
    } else {
        settings.aff_rate_renew
    };
    if !settings.aff_enabled || percent <= 0.0 {
        return Ok(());
    }
    let Some(buyer_row) = tx
        .query_opt(
            r#"SELECT "referrerId", "affCredit" FROM "User" WHERE "id" = $1"#,
            db_params![order.user_id],
        )
        .await?
    else {
        return Ok(());
    };
    let Some(referrer_id) = buyer_row.opt_i32("referrerId") else {
        return Ok(());
    };
    let aff_credit = buyer_row.decimal("affCredit");
    if aff_credit <= Decimal::ZERO {
        return Ok(());
    }
    let Some(ref_row) = tx
        .query_opt(
            r#"SELECT "id", "status", "affBalance" FROM "User" WHERE "id" = $1"#,
            db_params![referrer_id],
        )
        .await?
    else {
        return Ok(());
    };
    if ref_row.str("status") != "ACTIVE" {
        return Ok(());
    }
    let base = order.amount.min(aff_credit);
    let rate = Decimal::try_from(percent).unwrap_or(Decimal::ZERO);
    let commission = (base * rate / Decimal::from(100))
        .round_dp_with_strategy(2, RoundingStrategy::ToZero);
    if commission <= Decimal::ZERO {
        return Ok(());
    }
    let now = Utc::now();
    tx.execute(
        r#"UPDATE "User" SET "affCredit" = "affCredit" - $1, "updatedAt" = $2 WHERE "id" = $3"#,
        db_params![base, now, order.user_id],
    )
    .await?;
    if settings.aff_freeze_days > 0 {
        let aff_bal = ref_row.decimal("affBalance");
        let effective_at = now + chrono::Duration::days(settings.aff_freeze_days as i64);
        tx.execute(
            r#"INSERT INTO "AffLog" ("userId", "type", "amount", "balanceAfter", "inviteeId", "orderId", "orderAmount", "rate", "status", "effectiveAt", "createdAt")
               VALUES ($1, 'EARN', $2, $3, $4, $5, $6, $7, 'PENDING', $8, $9)"#,
            db_params![referrer_id, commission, aff_bal, order.user_id, order.id, base, rate, effective_at, now],
        )
        .await?;
    } else {
        change_aff_tx(
            tx,
            referrer_id,
            commission,
            "EARN",
            Some(order.user_id),
            Some(order.id),
            Some(base),
            Some(rate),
            Some(now),
        )
        .await?;
    }
    Ok(())
}

pub async fn revoke_commission_tx(tx: &mut DbTx<'_>, order_id: i32) -> Result<(), AppError> {
    let Some(earned_row) = tx
        .query_opt(
            r#"SELECT * FROM "AffLog" WHERE "orderId" = $1 AND "type" = 'EARN' LIMIT 1"#,
            db_params![order_id],
        )
        .await?
    else {
        return Ok(());
    };
    let earned = AffLogRow::from_row(&earned_row);
    if earned.status == "CANCELED" {
        return Ok(());
    }
    let already_revoked = tx
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "AffLog" WHERE "orderId" = $1 AND "type" = 'REVOKE'"#,
            db_params![order_id],
        )
        .await?
        .i64("cnt");
    if already_revoked > 0 {
        return Ok(());
    }
    if let (Some(inv_id), Some(ord_amt)) = (earned.invitee_id, earned.order_amount) {
        tx.execute(
            r#"UPDATE "User" SET "affCredit" = "affCredit" + $1, "updatedAt" = $2 WHERE "id" = $3"#,
            db_params![ord_amt, Utc::now(), inv_id],
        )
        .await?;
    }
    if earned.status == "PENDING" {
        let updated = tx
            .execute(
                r#"UPDATE "AffLog" SET "status" = 'CANCELED' WHERE "id" = $1 AND "status" = 'PENDING'"#,
                db_params![earned.id],
            )
            .await?;
        if updated > 0 {
            return Ok(());
        }
    }
    change_aff_tx(
        tx,
        earned.user_id,
        -earned.amount,
        "REVOKE",
        earned.invitee_id,
        Some(order_id),
        earned.order_amount,
        earned.rate,
        None,
    )
    .await?;
    Ok(())
}

pub async fn settle_aff(state: &AppState, user_id: Option<i32>) -> Result<usize, AppError> {
    let now = Utc::now();
    let due = if let Some(uid) = user_id {
        state
            .db
            .query_all(
                r#"SELECT "id" FROM "AffLog" WHERE "status" = 'PENDING' AND "effectiveAt" <= $1 AND "userId" = $2"#,
                db_params![now, uid],
            )
            .await?
    } else {
        state
            .db
            .query_all(
                r#"SELECT "id" FROM "AffLog" WHERE "status" = 'PENDING' AND "effectiveAt" <= $1"#,
                db_params![now],
            )
            .await?
    };
    let mut n = 0;
    for r in due {
        let id = r.i32("id");
        let mut tx = state.db.begin().await?;
        let changed = tx
            .execute(
                r#"UPDATE "AffLog" SET "status" = 'SETTLED' WHERE "id" = $1 AND "status" = 'PENDING'"#,
                db_params![id],
            )
            .await?;
        if changed > 0 {
            let log_row = tx
                .query_one(r#"SELECT "userId", "amount" FROM "AffLog" WHERE "id" = $1"#, db_params![id])
                .await?;
            let uid = log_row.i32("userId");
            let amt = log_row.decimal("amount");
            let u_row = tx
                .query_one(
                    r#"UPDATE "User" SET "affBalance" = "affBalance" + $1, "updatedAt" = $2 WHERE "id" = $3 RETURNING "affBalance""#,
                    db_params![amt, Utc::now(), uid],
                )
                .await?;
            let bal = u_row.decimal("affBalance");
            tx.execute(
                r#"UPDATE "AffLog" SET "balanceAfter" = $1 WHERE "id" = $2"#,
                db_params![bal, id],
            )
            .await?;
            tx.commit().await?;
            n += 1;
        }
    }
    Ok(n)
}

pub async fn withdraw_aff(state: &AppState, user_id: i32) -> Result<(Decimal, Decimal), AppError> {
    let settings = state.settings.site().await;
    if !settings.aff_enabled {
        return Err(AppError::bad_request(t("aff.disabled")));
    }
    let lock_key = format!("aff:{user_id}");
    state
        .kv
        .with_app_lock(&lock_key, 30_000, || async {
            let _ = settle_aff(state, Some(user_id)).await;
            let min_withdraw = decimal_from_f64(settings.aff_min_withdraw);
            let mut tx = state.db.begin().await?;
            let row = tx
                .query_one(r#"SELECT "affBalance" FROM "User" WHERE "id" = $1"#, db_params![user_id])
                .await?;
            let aff_balance = crate::shared::decimal_round2(row.decimal("affBalance"));
            if aff_balance <= Decimal::ZERO || aff_balance < min_withdraw {
                return Err(AppError::bad_request(t_vars(
                    "aff.belowMin",
                    &[("min", &format!("{}{}", settings.currency, money_str(min_withdraw)))],
                )));
            }
            let now = Utc::now();
            let updated = tx
                .execute(
                    r#"UPDATE "User" SET "affBalance" = 0, "updatedAt" = $1 WHERE "id" = $2 AND ROUND("affBalance", 2) = $3"#,
                    db_params![now, user_id, aff_balance],
                )
                .await?;
            if updated == 0 {
                return Err(AppError::bad_request(t("aff.changed")));
            }
            tx.execute(
                r#"INSERT INTO "AffLog" ("userId", "type", "amount", "balanceAfter", "status", "createdAt")
                   VALUES ($1, 'WITHDRAW', $2, $3, 'SETTLED', $4)"#,
                db_params![user_id, -aff_balance, Decimal::ZERO, now],
            )
            .await?;
            let balance = change_balance_tx(&mut tx, user_id, aff_balance, "AFF", &t("aff.withdrawLog")).await?;
            tx.commit().await?;
            Ok((aff_balance, balance))
        })
        .await
}

pub async fn aff_summary(state: &AppState, user: &UserRow) -> Result<Value, AppError> {
    let settings = state.settings.site().await;
    let _ = settle_aff(state, Some(user.id)).await;
    let fresh = state
        .db
        .query_one(r#"SELECT "affBalance" FROM "User" WHERE "id" = $1"#, db_params![user.id])
        .await?;
    let earned = state
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "sum" FROM "AffLog"
               WHERE "userId" = $1 AND (("type" = 'EARN' AND "status" = 'SETTLED') OR "type" = 'REVOKE')"#,
            db_params![user.id],
        )
        .await?;
    let pending = state
        .db
        .query_one(
            r#"SELECT COALESCE(SUM("amount"), 0) AS "sum" FROM "AffLog"
               WHERE "userId" = $1 AND "type" = 'EARN' AND "status" = 'PENDING'"#,
            db_params![user.id],
        )
        .await?;
    let invited = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "User" WHERE "referrerId" = $1"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let paid = state
        .db
        .query_one(
            r#"SELECT COUNT(DISTINCT "inviteeId") AS "cnt" FROM "AffLog" WHERE "userId" = $1 AND "type" = 'EARN' AND "inviteeId" IS NOT NULL"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    let code = if settings.aff_enabled {
        Some(ensure_aff_code(state, user.id, user.aff_code.as_deref()).await?)
    } else {
        None
    };
    Ok(json!({
        "enabled": settings.aff_enabled,
        "rateNew": settings.aff_rate_new,
        "rateRenew": settings.aff_rate_renew,
        "freezeDays": settings.aff_freeze_days,
        "minWithdraw": settings.aff_min_withdraw,
        "code": code,
        "balance": money_str(fresh.decimal("affBalance")),
        "pending": money_str(pending.decimal("sum")),
        "total": money_str(earned.decimal("sum")),
        "invited": invited,
        "paidInvitees": paid,
    }))
}

pub async fn aff_logs(state: &AppState, user_id: i32, page: i64, page_size: i64) -> Result<(Vec<Value>, i64), AppError> {
    let _ = settle_aff(state, Some(user_id)).await;
    let offset = (page - 1) * page_size;
    let total = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "AffLog" WHERE "userId" = $1 AND "type" = 'EARN'"#,
            db_params![user_id],
        )
        .await?
        .i64("cnt");
    let rows = state
        .db
        .query_all(
            r#"SELECT a.*, u."username" AS "inviteeUsername", o."no" AS "orderNo", o."type" AS "orderType"
               FROM "AffLog" a
               LEFT JOIN "User" u ON u."id" = a."inviteeId"
               LEFT JOIN "Order" o ON o."id" = a."orderId"
               WHERE a."userId" = $1 AND a."type" = 'EARN'
               ORDER BY a."id" DESC
               LIMIT $2 OFFSET $3"#,
            db_params![user_id, page_size, offset],
        )
        .await?;
    let revoked_rows = state
        .db
        .query_all(
            r#"SELECT "orderId" FROM "AffLog" WHERE "userId" = $1 AND "type" = 'REVOKE' AND "orderId" IS NOT NULL"#,
            db_params![user_id],
        )
        .await?;
    let revoked_set: HashSet<i32> = revoked_rows.into_iter().filter_map(|r| r.opt_i32("orderId")).collect();

    let items = rows
        .iter()
        .map(|r| {
            let l = AffLogRow::from_row(r);
            let is_revoked = l.order_id.is_some_and(|oid| revoked_set.contains(&oid));
            json!({
                "id": l.id,
                "type": l.r#type,
                "status": if is_revoked { "REVOKED" } else { l.status.as_str() },
                "amount": money_str(l.amount),
                "orderNo": r.opt_str("orderNo"),
                "orderType": r.opt_str("orderType"),
                "invitee": r.opt_str("inviteeUsername").map(|u| mask_name(&u)),
                "orderAmount": l.order_amount.map(money_str),
                "rate": l.rate.map(|x| x.normalize().to_string()),
                "createdAt": iso(l.created_at),
                "effectiveAt": opt_iso(l.effective_at),
            })
        })
        .collect();
    Ok((items, total))
}
