use chrono::{Duration, Timelike, Utc};
use rust_decimal::Decimal;
use serde_json::json;

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::services::bandwidth::sample_node_bandwidth;
use crate::services::coupons::calc_renewal_price;
use crate::services::invoices::{create_renew_invoice, expire_overdue_invoices_db, pay_invoice};
use crate::services::mailer::send_business_notice;
use crate::services::metrics::collect_node;
use crate::services::models::{
    change_balance_tx, find_instance_by_id, find_user_by_id, CouponRow, InstanceRow, NodeRow,
};
use crate::services::node_architecture::cache_node_architecture;
use crate::services::payments::expire_stale_payments;
use crate::services::tasks::{enqueue_task, has_active_task, EnqueueOptions};
use crate::shared::{iso, money_str};
use crate::state::AppState;
use crate::time::next_traffic_reset;

pub async fn reset_traffic(
    state: &AppState,
    instance_id: i32,
    advance_cycle: bool,
) -> Result<(), AppError> {
    let inst = find_instance_by_id(&state.db, instance_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("instance.notFound")))?;
    let now = Utc::now();
    let next_reset = if advance_cycle {
        next_traffic_reset(now, inst.created_at)
    } else {
        inst.traffic_reset_at
    };
    let old_rate = crate::services::spec::base_nic_rate_mbs(&inst);
    state
        .db
        .execute(
            r#"UPDATE "Instance"
               SET "trafficIn" = 0, "trafficOut" = 0, "trafficThrottled" = false, "trafficResetAt" = $1, "updatedAt" = $2
               WHERE "id" = $3"#,
            db_params![next_reset, now, inst.id],
        )
        .await?;
    let _ = state.kv.del(&format!("traffic-suspend:{}", inst.id)).await;
    if inst.traffic_throttled {
        crate::services::protection::bump_node_version(&state.db, inst.node_id).await;
        let _ = enqueue_task(
            state,
            EnqueueOptions::new(inst.id, "APPLY_LIMITS")
                .with_payload(json!({ "netChanged": true, "oldNetRate": old_rate }))
                .non_exclusive(),
        )
        .await;
    }
    if inst.status == "SUSPENDED" && inst.suspend_reason.as_deref() == Some("TRAFFIC") {
        let _ = enqueue_task(state, EnqueueOptions::new(inst.id, "UNSUSPEND").non_exclusive()).await;
    }
    Ok(())
}

pub async fn purchase_traffic_reset(state: &AppState, inst: &InstanceRow) -> Result<Decimal, AppError> {
    let price = inst
        .traffic_reset_price
        .ok_or_else(|| AppError::bad_request(t("traffic.resetUnavailable")))?;
    if inst.traffic <= 0 {
        return Err(AppError::bad_request(t("traffic.unlimited")));
    }
    if matches!(inst.status.as_str(), "DELETED" | "DELETING" | "CREATING")
        || (inst.status == "SUSPENDED" && inst.suspend_reason.as_deref() != Some("TRAFFIC"))
    {
        return Err(AppError::bad_request(t("traffic.resetBadStatus")));
    }
    if price > Decimal::ZERO {
        let mut tx = state.db.begin().await?;
        change_balance_tx(
            &mut tx,
            inst.user_id,
            -price,
            "TRAFFIC",
            &t_vars("log.trafficReset", &[("hostname", &inst.hostname)]),
        )
        .await?;
        tx.commit().await?;
    }
    if let Err(e) = reset_traffic(state, inst.id, false).await {
        if price > Decimal::ZERO {
            if let Ok(mut tx) = state.db.begin().await {
                let _ = change_balance_tx(
                    &mut tx,
                    inst.user_id,
                    price,
                    "REFUND",
                    &t_vars("log.trafficResetRefund", &[("hostname", &inst.hostname)]),
                )
                .await;
                let _ = tx.commit().await;
            }
        }
        return Err(e);
    }
    Ok(price)
}

pub async fn align_legacy_traffic_resets(state: &AppState) {
    let Ok(rows) = state
        .db
        .query_all(
            r#"SELECT "id", "createdAt", "trafficResetAt" FROM "Instance" WHERE "status" NOT IN ('DELETED', 'DELETING')"#,
            db_params![],
        )
        .await
    else {
        return;
    };
    let is_midnight = |dt: chrono::DateTime<Utc>| {
        dt.hour() == 0 && dt.minute() == 0 && dt.second() == 0 && dt.timestamp_subsec_millis() == 0
    };
    let mut count = 0usize;
    for r in rows {
        let id = r.i32("id");
        let created = r.datetime("createdAt");
        let reset = r.datetime("trafficResetAt");
        if !is_midnight(reset) || is_midnight(created) {
            continue;
        }
        let aligned = next_traffic_reset(reset - Duration::milliseconds(1), created);
        if aligned == reset {
            continue;
        }
        if state
            .db
            .execute(
                r#"UPDATE "Instance" SET "trafficResetAt" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                db_params![aligned, Utc::now(), id],
            )
            .await
            .is_ok()
        {
            count += 1;
        }
    }
    if count > 0 {
        tracing::info!("aligned traffic reset time to opening time for {count} instances");
    }
}

pub async fn run_traffic_resets(state: &AppState) {
    let now = Utc::now();
    let Ok(due) = state
        .db
        .query_all(
            r#"SELECT "id" FROM "Instance" WHERE "trafficResetAt" <= $1 AND "status" NOT IN ('DELETED', 'DELETING') LIMIT 500"#,
            db_params![now],
        )
        .await
    else {
        return;
    };
    for r in &due {
        let id = r.i32("id");
        if let Err(e) = reset_traffic(state, id, true).await {
            tracing::warn!("traffic reset failed #{id}: {}", e.message);
        }
    }
    if !due.is_empty() {
        tracing::info!("traffic cycle reset for {} instances", due.len());
    }
}

pub async fn run_expiry_checks(state: &AppState) {
    let settings = state.settings.site().await;
    let now = Utc::now();

    let _ = expire_overdue_invoices_db(&state.db, None, None, None, None).await;
    let _ = expire_stale_payments(state).await;

    // 1. Auto-renew
    let renew_before = now + Duration::hours(settings.auto_renew_hours as i64);
    if let Ok(to_renew) = state
        .db
        .query_all(
            r#"SELECT "id", "userId", "hostname" FROM "Instance"
               WHERE "autoRenew" = true AND "expiresAt" <= $1
                 AND "status" IN ('RUNNING', 'STOPPED', 'SUSPENDED', 'ERROR')
                 AND "provisionedAt" IS NOT NULL"#,
            db_params![renew_before],
        )
        .await
    {
        for r in to_renew {
            let id = r.i32("id");
            let uid = r.i32("userId");
            let hostname = r.str("hostname");
            if !state
                .kv
                .set_nx_ex(&format!("autorenew:{id}"), "1", 6 * 3600)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            match create_renew_invoice(state, uid, id, 1, None).await {
                Ok(inv) => match pay_invoice(state, inv.inv.id, uid, true).await {
                    Ok(paid) => tracing::info!("auto-renew settled #{id} {hostname} {}", paid.inv.no),
                    Err(e) => {
                        tracing::warn!("auto-renew failed #{id}: {}", e.message);
                        if e.status == 402 {
                            if let (Ok(Some(inst)), Ok(Some(user))) = (
                                find_instance_by_id(&state.db, id).await,
                                find_user_by_id(&state.db, uid).await,
                            ) {
                                let coupon = match inst.coupon_id {
                                    Some(cid) => state
                                        .db
                                        .query_opt(r#"SELECT * FROM "Coupon" WHERE "id" = $1"#, db_params![cid])
                                        .await
                                        .ok()
                                        .flatten()
                                        .as_ref()
                                        .map(CouponRow::from_row),
                                    None => None,
                                };
                                let rp = calc_renewal_price(inst.price, inst.night_renew_price, coupon.as_ref());
                                let bal_s = format!("{}{}", settings.currency, money_str(user.balance));
                                let pr_s = format!("{}{}", settings.currency, money_str(rp));
                                let _ = send_business_notice(
                                    state,
                                    uid,
                                    "lowBalance",
                                    &[("name", &inst.hostname), ("balance", &bal_s), ("price", &pr_s)],
                                    "renewal",
                                    86400,
                                )
                                .await;
                            }
                        }
                    }
                },
                Err(e) => tracing::warn!("auto-renew invoice failed #{id}: {}", e.message),
            }
        }
    }

    // 2. Suspend expired
    let mut suspended = 0usize;
    if let Ok(expired) = state
        .db
        .query_all(
            r#"SELECT "id" FROM "Instance"
               WHERE "expiresAt" <= $1 AND "status" IN ('RUNNING', 'STOPPED', 'ERROR') AND "provisionedAt" IS NOT NULL"#,
            db_params![now],
        )
        .await
    {
        for r in expired {
            let id = r.i32("id");
            if has_active_task(&state.db, id).await.unwrap_or(true) {
                continue;
            }
            if !state
                .kv
                .set_nx_ex(&format!("expire-suspend:{id}"), "1", 1800)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            if enqueue_task(
                state,
                EnqueueOptions::new(id, "SUSPEND")
                    .with_payload(json!({ "reason": "EXPIRED" }))
                    .non_exclusive(),
            )
            .await
            .is_ok()
            {
                suspended += 1;
            }
        }
    }

    // 3. Delete past grace period
    let terminate_before = now - Duration::days(settings.grace_days as i64);
    let mut deleted = 0usize;
    if let Ok(to_del) = state
        .db
        .query_all(
            r#"SELECT "id" FROM "Instance"
               WHERE "expiresAt" <= $1 AND "status" IN ('SUSPENDED', 'STOPPED', 'ERROR', 'RUNNING')"#,
            db_params![terminate_before],
        )
        .await
    {
        for r in to_del {
            let id = r.i32("id");
            if has_active_task(&state.db, id).await.unwrap_or(true) {
                continue;
            }
            if enqueue_task(
                state,
                EnqueueOptions::new(id, "DELETE")
                    .with_payload(json!({ "reason": "expired" }))
                    .non_exclusive(),
            )
            .await
            .is_ok()
            {
                deleted += 1;
            }
        }
    }
    if suspended > 0 || deleted > 0 {
        tracing::info!("expiry: suspended {suspended}, deleted {deleted}");
    }

    // 4. Expiring soon email reminder (within 7 days)
    let soon = now + Duration::days(7);
    if let Ok(rows) = state
        .db
        .query_all(
            r#"SELECT "id", "userId", "hostname", "expiresAt" FROM "Instance"
               WHERE "expiresAt" > $1 AND "expiresAt" <= $2 AND "status" IN ('RUNNING', 'STOPPED', 'SUSPENDED', 'ERROR') AND "provisionedAt" IS NOT NULL"#,
            db_params![now, soon],
        )
        .await
    {
        for r in rows {
            let id = r.i32("id");
            let uid = r.i32("userId");
            let hn = r.str("hostname");
            let exp = iso(r.datetime("expiresAt"));
            let dedupe = format!("{id}:{exp}");
            let _ = send_business_notice(
                state,
                uid,
                "expiring",
                &[("name", &hn), ("time", &exp)],
                &dedupe,
                7 * 86400,
            )
            .await;
        }
    }
}

pub async fn check_nodes(state: &AppState) {
    let Ok(rows) = state
        .db
        .query_all(
            r#"SELECT * FROM "Node" WHERE "enabled" = true AND "status" <> 'PENDING'"#,
            db_params![],
        )
        .await
    else {
        return;
    };
    let nodes: Vec<NodeRow> = rows.iter().map(NodeRow::from_row).collect();
    for node in nodes {
        let pve = state.pve.get(&node.to_conn()).await;
        let now = Utc::now();
        match pve.get_server().await {
            Ok(server) => {
                let next_pve_node = if !server.pve_node.is_empty() {
                    server.pve_node.clone()
                } else {
                    node.pve_node.clone()
                };
                let next_ver = if !server.version.is_empty() {
                    Some(server.version.clone())
                } else {
                    node.pve_version.clone()
                };
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Node" SET "status" = 'ONLINE', "pveNode" = $1, "pveVersion" = $2, "lastCheckedAt" = $3, "lastError" = NULL, "updatedAt" = $4 WHERE "id" = $5"#,
                        db_params![next_pve_node, next_ver, now, now, node.id],
                    )
                    .await;
                cache_node_architecture(&state.db, &state.kv, node.id, Some(&server.arch), false).await;
            }
            Err(e) => {
                if node.status != "OFFLINE" {
                    tracing::warn!("node {} offline: {}", node.name, e.message);
                }
                let clipped: String = e.message.chars().take(500).collect();
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Node" SET "status" = 'OFFLINE', "lastCheckedAt" = $1, "lastError" = $2, "updatedAt" = $3 WHERE "id" = $4"#,
                        db_params![now, clipped, now, node.id],
                    )
                    .await;
            }
        }
    }
}

pub async fn collect_all_nodes(state: &AppState) {
    let Ok(rows) = state
        .db
        .query_all(
            r#"SELECT * FROM "Node" WHERE "enabled" = true AND "status" NOT IN ('OFFLINE', 'PENDING')"#,
            db_params![],
        )
        .await
    else {
        return;
    };
    for r in rows {
        let node = NodeRow::from_row(&r);
        if let Err(e) = collect_node(state, &node).await {
            tracing::warn!("metrics collection failed for {}: {}", node.name, e.message);
        }
        sample_node_bandwidth(state, &node).await;
    }
}
