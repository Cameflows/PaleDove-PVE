use chrono::Utc;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};

use crate::crypto::{generate_password, random_id};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_for, t_vars, t_vars_for, Locale};
use crate::services::aff::mask_name;
use crate::services::gateway::sync_sites_safe;
use crate::services::models::{
    change_balance_tx, find_image_by_id, find_node_by_id, find_plan_by_id, find_product_by_id,
    find_user_by_id, ImageRow, InstanceRow, NodeRow, PortMappingRow, UserRow,
};
use crate::services::portmap::remove_port_mapping;
use crate::services::realname::is_real_name_approved;
use crate::services::tasks::{create_task_record_tx, dispatch_task, has_active_task, EnqueueOptions};
use crate::services::vpc::detach_instance;
use crate::shared::{decimal_round2, is_vm_type, iso, money_str, node_allows_image};
use crate::state::AppState;

/// 校验重装使用的镜像：已启用、匹配实例类型、宿主机允许使用
pub async fn resolve_reinstall_image(
    state: &AppState,
    inst: &InstanceRow,
    image_id: i32,
) -> Result<ImageRow, AppError> {
    let image = find_image_by_id(&state.db, image_id)
        .await?
        .filter(|i| i.enabled)
        .ok_or_else(|| AppError::bad_request(t("image.notAvailable")))?;
    let ok = if is_vm_type(&inst.r#type) {
        image.for_vm
    } else {
        image.for_container
    };
    if !ok {
        return Err(AppError::bad_request(t("image.typeMismatch")));
    }
    let node = find_node_by_id(&state.db, inst.node_id)
        .await?
        .ok_or_else(|| AppError::bad_request(t("image.notOnNode")))?;
    if !node_allows_image(node.image_ids.as_ref(), node.arch.as_deref(), image.id, &image.arch) {
        return Err(AppError::bad_request(t("image.notOnNode")));
    }
    Ok(image)
}

/// 实例快照：转移记录里保存当时的配置、地区、系统和续费价格
pub fn transfer_spec(
    inst: &InstanceRow,
    node: &NodeRow,
    image_name: Option<&str>,
    product_name: Option<&str>,
    plan_name: Option<&str>,
) -> Value {
    json!({
        "name": inst.name,
        "type": inst.r#type,
        "cpu": inst.cpu,
        "memory": inst.memory,
        "disk": inst.disk,
        "bandwidthIn": inst.bandwidth_in,
        "bandwidthOut": inst.bandwidth_out,
        "traffic": inst.traffic,
        "trafficMode": inst.traffic_mode,
        "region": node.region,
        "country": node.country,
        "image": image_name,
        "product": product_name,
        "plan": plan_name,
        "cycle": inst.billing_cycle,
        "price": money_str(inst.price),
        "expiresAt": iso(inst.expires_at),
    })
}

/// 用户转移实例的手续费：固定金额，或实例续费价格的百分比（向上取到分）；管理员操作不收取
pub async fn transfer_fee(state: &AppState, price: Decimal, by_admin: bool) -> Decimal {
    if by_admin {
        return Decimal::ZERO;
    }
    let site = state.settings.site().await;
    let val = Decimal::try_from(site.transfer_fee_value).unwrap_or(Decimal::ZERO);
    match site.transfer_fee_mode.as_str() {
        "FIXED" => decimal_round2(val),
        "PERCENT" => (price * val / Decimal::from(100))
            .round_dp_with_strategy(2, RoundingStrategy::AwayFromZero),
        _ => Decimal::ZERO,
    }
}

async fn find_recipient(
    state: &AppState,
    account: &str,
    inst: &InstanceRow,
    node: &NodeRow,
) -> Result<UserRow, AppError> {
    let value = account.trim();
    let lower = value.to_ascii_lowercase();
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "User" WHERE "username" = $1 OR "email" = $2 LIMIT 1"#,
            db_params![value, lower],
        )
        .await?;
    let user = row
        .as_ref()
        .map(UserRow::from_row)
        .filter(|u| u.role == "USER")
        .ok_or_else(|| AppError::not_found(t("transfer.targetNotFound")))?;
    if user.status != "ACTIVE" {
        return Err(AppError::bad_request(t("transfer.targetDisabled")));
    }
    if user.id == inst.user_id {
        return Err(AppError::bad_request(t("transfer.sameOwner")));
    }
    if node.require_real_name && !is_real_name_approved(state, user.id).await? {
        return Err(AppError::bad_request(t("transfer.targetRealName")));
    }
    Ok(user)
}

/// 转移前检查：接收方是否可用与手续费
pub async fn check_transfer(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    target: Option<&str>,
    by_admin: bool,
) -> Result<Value, AppError> {
    let fee = transfer_fee(state, inst.price, by_admin).await;
    let trimmed = target.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Ok(json!({
            "fee": money_str(fee),
            "recipient": null,
            "error": null,
        }));
    }
    match find_recipient(state, trimmed, inst, node).await {
        Ok(user) => {
            let username = if by_admin || user.username == trimmed {
                user.username
            } else {
                mask_name(&user.username)
            };
            Ok(json!({
                "fee": money_str(fee),
                "recipient": { "username": username },
                "error": null,
            }))
        }
        Err(err) => Ok(json!({
            "fee": money_str(fee),
            "recipient": null,
            "error": err.message,
        })),
    }
}

/// 用接收者自己的语言发站内信
pub async fn notify(
    state: &AppState,
    user_id: i32,
    user_locale: Option<&str>,
    build: impl FnOnce(Locale) -> (String, String),
) -> Result<(), AppError> {
    let locale = user_locale
        .and_then(Locale::normalize)
        .unwrap_or(Locale::ZhCn);
    let (title, content) = build(locale);
    state
        .db
        .execute(
            r#"INSERT INTO "Message" ("userId", "title", "content", "createdAt") VALUES ($1, $2, $3, $4)"#,
            db_params![user_id, title, content, Utc::now()],
        )
        .await?;
    Ok(())
}

pub struct TransferOptions<'a> {
    pub actor_id: i32,
    pub by_admin: bool,
    pub target: &'a str,
    pub mode: &'a str, // "KEEP" | "REINSTALL"
    pub image_id: Option<i32>,
    pub remark: Option<&'a str>,
    pub market: bool,
}

/// 实例过户：把实例转给另一个用户
pub async fn transfer_instance(
    state: &AppState,
    inst: &InstanceRow,
    node: &NodeRow,
    opts: TransferOptions<'_>,
) -> Result<UserRow, AppError> {
    let recipient = find_recipient(state, opts.target, inst, node).await?;
    let image = if opts.mode == "REINSTALL" {
        let img_id = opts.image_id.or(inst.image_id).unwrap_or(0);
        Some(resolve_reinstall_image(state, inst, img_id).await?)
    } else {
        None
    };
    let previous = find_user_by_id(&state.db, inst.user_id)
        .await?
        .ok_or_else(|| AppError::not_found(t("user.notFound")))?;
    let fee = transfer_fee(state, inst.price, opts.by_admin || opts.market).await;
    let site = state.settings.site().await;
    if fee > previous.balance {
        return Err(AppError::payment_required(t_vars(
            "transfer.feeInsufficient",
            &[("fee", &format!("{}{}", site.currency, money_str(fee)))],
        )));
    }
    let remark = opts
        .remark
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let cur_image_name = if let Some(ref img) = image {
        Some(img.name.clone())
    } else if let Some(iid) = inst.image_id {
        find_image_by_id(&state.db, iid).await?.map(|i| i.name)
    } else {
        None
    };
    let (plan_name, product_name) = if let Some(pid) = inst.plan_id {
        if let Some(plan) = find_plan_by_id(&state.db, pid).await? {
            let prod = find_product_by_id(&state.db, plan.product_id)
                .await?
                .map(|p| p.name);
            (Some(plan.name), prod)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    let spec = transfer_spec(
        inst,
        node,
        cur_image_name.as_deref(),
        product_name.as_deref(),
        plan_name.as_deref(),
    );

    let lock_key = format!("task-enqueue:{}", inst.id);
    let task = state
        .kv
        .with_app_lock(&lock_key, 30_000, || async {
            if has_active_task(&state.db, inst.id).await? {
                return Err(AppError::conflict(t("task.busy")));
            }
            let mut tx = state.db.begin().await?;
            let now = Utc::now();
            if fee > Decimal::ZERO {
                change_balance_tx(
                    &mut tx,
                    inst.user_id,
                    -fee,
                    "TRANSFER",
                    &t_vars(
                        "log.transferFee",
                        &[("hostname", &inst.hostname), ("to", &recipient.username)],
                    ),
                )
                .await?;
            }
            crate::services::invoices::cancel_instance_pending_invoices_tx(&mut tx, inst.id).await?;
            tx.execute(
                r#"UPDATE "Instance" SET "userId" = $1, "autoRenew" = false, "updatedAt" = $2 WHERE "id" = $3"#,
                db_params![recipient.id, now, inst.id],
            )
            .await?;
            tx.execute(
                r#"INSERT INTO "InstanceTransfer" ("instanceId", "hostname", "fromUserId", "toUserId", "mode", "byAdmin", "remark", "fee", "spec", "createdAt")
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"#,
                db_params![
                    inst.id,
                    inst.hostname.clone(),
                    inst.user_id,
                    recipient.id,
                    opts.mode,
                    opts.by_admin,
                    remark.clone(),
                    fee,
                    spec,
                    now
                ],
            )
            .await?;
            let mut removed_sites = false;
            let new_name = format!("pd-{}-{}", recipient.id, random_id(8));
            let created_task = if let Some(ref img) = image {
                let del_sites = tx
                    .execute(
                        r#"DELETE FROM "SiteBinding" WHERE "instanceId" = $1"#,
                        db_params![inst.id],
                    )
                    .await?;
                removed_sites = del_sites > 0;
                let pw_enc = state
                    .crypto
                    .encrypt(&generate_password(16))
                    .map_err(AppError::internal)?;
                create_task_record_tx(
                    &mut tx,
                    &EnqueueOptions::new(inst.id, "REINSTALL")
                        .with_user(Some(opts.actor_id))
                        .with_payload(json!({
                            "imageId": img.id,
                            "password": pw_enc,
                            "sshKeys": [],
                            "rename": new_name,
                        })),
                )
                .await?
            } else {
                create_task_record_tx(
                    &mut tx,
                    &EnqueueOptions::new(inst.id, "RENAME")
                        .with_user(Some(opts.actor_id))
                        .with_payload(json!({ "name": new_name })),
                )
                .await?
            };
            tx.commit().await?;

            // Run PVE/agent cleanups only AFTER the ownership & balance tx commits
            if inst.vpc_id.is_some() {
                if let Err(e) = detach_instance(state, inst, node).await {
                    tracing::warn!("transfer #{}: vpc detach failed: {}", inst.id, e.message);
                }
            }
            if image.is_some() {
                let ports: Vec<PortMappingRow> = state
                    .db
                    .query_all(
                        r#"SELECT * FROM "PortMapping" WHERE "instanceId" = $1 AND "system" = false"#,
                        db_params![inst.id],
                    )
                    .await
                    .unwrap_or_default()
                    .iter()
                    .map(PortMappingRow::from_row)
                    .collect();
                for m in &ports {
                    if let Err(e) = remove_port_mapping(state, inst, m, false).await {
                        tracing::warn!("transfer #{}: portmap #{} remove failed: {}", inst.id, m.id, e.message);
                    }
                }
            }
            if removed_sites {
                sync_sites_safe(state, inst.node_id).await;
            }
            Ok(created_task)
        })
        .await?;

    dispatch_task(state, task.id);

    if !opts.market {
        state
            .db
            .execute(
                r#"UPDATE "MarketListing" SET "status" = 'REMOVED', "endReason" = 'transferred', "updatedAt" = $1
                   WHERE "instanceId" = $2 AND "status" = 'ACTIVE'"#,
                db_params![Utc::now(), inst.id],
            )
            .await?;
        let from_name = if opts.by_admin {
            None
        } else {
            Some(previous.username.as_str())
        };
        let img_name = image.as_ref().map(|i| i.name.as_str());
        let _ = notify(state, recipient.id, recipient.locale.as_deref(), |l| {
            let title = t_vars_for(l, "transfer.msgInTitle", &[("hostname", &inst.hostname)]);
            let mut lines = vec![match from_name {
                Some(from) => t_vars_for(
                    l,
                    "transfer.msgInFrom",
                    &[("hostname", &inst.hostname), ("from", from)],
                ),
                None => t_vars_for(l, "transfer.msgInAdmin", &[("hostname", &inst.hostname)]),
            }];
            lines.push(match img_name {
                Some(name) => t_vars_for(l, "transfer.msgInReinstall", &[("image", name)]),
                None => t_for(l, "transfer.msgInKeep"),
            });
            lines.push(t_for(l, "transfer.msgAutoRenew"));
            if let Some(ref rem) = remark {
                lines.push(t_vars_for(l, "transfer.msgRemark", &[("remark", rem)]));
            }
            (title, lines.join("\n"))
        })
        .await;

        let fee_str = format!("{}{}", site.currency, money_str(fee));
        let _ = notify(state, previous.id, previous.locale.as_deref(), |l| {
            let title = t_vars_for(l, "transfer.msgOutTitle", &[("hostname", &inst.hostname)]);
            let mut lines = vec![if opts.by_admin {
                t_vars_for(l, "transfer.msgOut", &[("hostname", &inst.hostname)])
            } else {
                t_vars_for(
                    l,
                    "transfer.msgOutSelf",
                    &[("hostname", &inst.hostname), ("to", &recipient.username)],
                )
            }];
            if fee > Decimal::ZERO {
                lines.push(t_vars_for(l, "transfer.msgFee", &[("fee", &fee_str)]));
            }
            if let Some(ref rem) = remark {
                lines.push(t_vars_for(l, "transfer.msgRemark", &[("remark", rem)]));
            }
            (title, lines.join("\n"))
        })
        .await;
    }

    Ok(recipient)
}
