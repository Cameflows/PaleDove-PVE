use chrono::Utc;

use crate::db::Db;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::shared::PLAN_STOCK_MAX;

#[derive(Debug, Clone)]
pub enum PlanStockChange {
    Adjust { delta: i32 },
    Set { stock: Option<i32>, expected_stock: Option<i32> },
}

/// 在数据库中直接增减，范围条件与更新一起执行，防止并发覆盖或减成负数。
pub async fn change_plan_stock(db: &Db, id: i32, change: PlanStockChange) -> Result<(), AppError> {
    let now = Utc::now();
    let updated = match &change {
        PlanStockChange::Adjust { delta } => {
            let min_stock = (-delta).max(0);
            let max_stock = PLAN_STOCK_MAX - (*delta).max(0);
            db.execute(
                r#"UPDATE "Plan" SET "stock" = "stock" + $1, "updatedAt" = $2
                   WHERE "id" = $3 AND "stock" IS NOT NULL AND "stock" >= $4 AND "stock" <= $5"#,
                db_params![*delta, now, id, min_stock, max_stock],
            )
            .await?
        }
        PlanStockChange::Set { stock, expected_stock } => match expected_stock {
            Some(exp) => {
                db.execute(
                    r#"UPDATE "Plan" SET "stock" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "stock" = $4"#,
                    db_params![*stock, now, id, *exp],
                )
                .await?
            }
            None => {
                db.execute(
                    r#"UPDATE "Plan" SET "stock" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "stock" IS NULL"#,
                    db_params![*stock, now, id],
                )
                .await?
            }
        },
    };
    if updated > 0 {
        return Ok(());
    }

    let current = db
        .query_opt(r#"SELECT "stock" FROM "Plan" WHERE "id" = $1"#, db_params![id])
        .await?
        .ok_or_else(|| AppError::not_found(t("plan.notFound")))?;
    if matches!(change, PlanStockChange::Set { .. }) {
        return Err(AppError::conflict(t("plan.stockChanged")));
    }
    if current.opt_i32("stock").is_none() {
        return Err(AppError::conflict(t("plan.stockUnlimited")));
    }
    Err(AppError::conflict(t("plan.stockRange")))
}
