use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike, Utc};
use regex::Regex;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Map, Value};
use sysinfo::{Pid, ProcessesToUpdate, System};

use crate::db::Param;
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{
    check_rate_limit, default_page, default_page_size, log_activity, normalize_page, AdminUser,
    ReqCtx,
};
use crate::services::announcements::email_announcement;
use crate::services::mailer::{is_mail_configured, send_test_email, verify_mail_connection};
use crate::services::models::{AnnouncementRow, NodeRow, OrderRow, TaskRow};
use crate::services::nodes::get_node_resources;
use crate::services::popups::{admin_popup_settings, save_popup_notice, save_popup_promotion};
use crate::services::serializers::{to_activity, to_announcement, to_order, to_task};
use crate::services::site_icon::{download_icon, site_icon_url, ICON_MAX_BYTES};
use crate::settings::{MailSettings, SiteSettings};
use crate::shared::{is_valid_email, iso, money_str, normalize_email_domain};
use crate::state::AppState;

const EMAIL_DOMAIN_MODES: &[&str] = &["OFF", "ALLOW", "DENY"];
const TRANSFER_FEE_MODES: &[&str] = &["NONE", "FIXED", "PERCENT"];
const POPUP_CONTENT_LIMIT: usize = 5000;
const TASK_STATUSES: &[&str] = &["QUEUED", "RUNNING", "SUCCESS", "FAILED"];
const TASK_TYPES: &[&str] = &[
    "CREATE", "START", "STOP", "RESTART", "FORCE_STOP", "REINSTALL", "RESET_PASSWORD",
    "SNAPSHOT_CREATE", "SNAPSHOT_RESTORE", "SNAPSHOT_DELETE", "SUSPEND", "UNSUSPEND",
    "APPLY_LIMITS", "DELETE", "MIGRATE", "SYNC_BASELINE", "REPAIR_NETWORK", "RENAME",
    "SWITCH_NODE",
];
const LOG_MODULES: &[&str] = &[
    "auth", "account", "instance", "billing", "realname", "ticket", "admin", "agent",
];

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn is_valid_http_url(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https?://\S+$").unwrap())
        .is_match(s)
}

fn is_valid_email_domain(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([a-z0-9-]+\.)+[a-z]{2,}$").unwrap())
        .is_match(s)
}

fn subtract_one_month(dt: DateTime<Utc>) -> DateTime<Utc> {
    let (y, m) = if dt.month() == 1 {
        (dt.year() - 1, 12)
    } else {
        (dt.year(), dt.month() - 1)
    };
    let max_day = days_in_month(y, m);
    let d = dt.day().min(max_day);
    Utc.with_ymd_and_hms(y, m, d, dt.hour(), dt.minute(), dt.second())
        .single()
        .unwrap_or(dt - chrono::Duration::days(30))
}

fn days_in_month(y: i32, m: u32) -> u32 {
    let next = if m == 12 {
        chrono::NaiveDate::from_ymd_opt(y + 1, 1, 1)
    } else {
        chrono::NaiveDate::from_ymd_opt(y, m + 1, 1)
    };
    next.and_then(|d| d.pred_opt()).map(|d| d.day()).unwrap_or(28)
}

async fn get_system_info(state: &AppState) -> Value {
    let db_fut = async {
        let start = Instant::now();
        let sql = if state.db.is_sqlite() {
            "SELECT sqlite_version() AS v"
        } else {
            "SELECT current_setting('server_version') AS v"
        };
        let res = tokio::time::timeout(
            Duration::from_millis(2000),
            state.db.query_opt(sql, db_params![]),
        )
        .await;
        match res {
            Ok(Ok(Some(row))) => {
                let ver = row
                    .opt_str("v")
                    .and_then(|s| s.split_whitespace().next().map(ToString::to_string));
                (true, ver, Some(start.elapsed().as_millis() as i64))
            }
            _ => (false, None, None),
        }
    };

    let cache_fut = async {
        if state.kv.is_memory() {
            return (true, None::<String>, None::<i64>);
        }
        let start = Instant::now();
        let res = tokio::time::timeout(
            Duration::from_millis(2000),
            state.kv.redis_info_server(),
        )
        .await;
        match res {
            Ok(Ok(Some(info))) => {
                let ver = info.lines().find_map(|line| {
                    line.strip_prefix("redis_version:")
                        .map(|s| s.trim().to_string())
                });
                (true, ver, Some(start.elapsed().as_millis() as i64))
            }
            Ok(Ok(None)) => (true, None, Some(start.elapsed().as_millis() as i64)),
            _ => (false, None, None),
        }
    };

    let ((db_ok, db_ver, db_ms), (cache_ok, cache_ver, cache_ms)) =
        tokio::join!(db_fut, cache_fut);

    let pid = Pid::from_u32(std::process::id());
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    let rss_bytes = sys.process(pid).map(|p| p.memory()).unwrap_or(0);

    json!({
        "status": if db_ok && cache_ok { "ok" } else { "degraded" },
        "database": {
            "kind": if state.db.is_sqlite() { "SQLite" } else { "PostgreSQL" },
            "version": db_ver,
            "ok": db_ok,
            "latencyMs": db_ms,
        },
        "cache": {
            "kind": if state.kv.is_memory() { "memory" } else { "Redis" },
            "version": cache_ver,
            "ok": cache_ok,
            "latencyMs": cache_ms,
        },
        "queue": if state.kv.is_memory() { "memory" } else { "BullMQ" },
        "worker": state.config.run_worker,
        "uptime": state.started_at.elapsed().as_secs(),
        "memory": rss_bytes,
        "node": format!("rust-{}", env!("CARGO_PKG_VERSION")),
    })
}

async fn get_stats(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    let now_local = Local::now();
    let now = now_local.with_timezone(&Utc);
    let today = Local
        .with_ymd_and_hms(now_local.year(), now_local.month(), now_local.day(), 0, 0, 0)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(now);
    let month = Local
        .with_ymd_and_hms(now_local.year(), now_local.month(), 1, 0, 0, 0)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(today);
    let since = today - chrono::Duration::days(29);
    let (lm_y, lm_m) = if now_local.month() == 1 {
        (now_local.year() - 1, 12)
    } else {
        (now_local.year(), now_local.month() - 1)
    };
    let last_month_start = Local
        .with_ymd_and_hms(lm_y, lm_m, 1, 0, 0, 0)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|| subtract_one_month(month));
    let last_month_now = subtract_one_month(now);
    let three_days_ago = now - chrono::Duration::days(3);

    let sys_fut = get_system_info(&st);

    let users = st
        .db
        .query_one(r#"SELECT COUNT(*) AS "cnt" FROM "User""#, db_params![])
        .await?
        .i64("cnt");
    let users_today = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "User" WHERE "createdAt" >= $1"#,
            db_params![today],
        )
        .await?
        .i64("cnt");
    let users_active = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "User" WHERE "status" = 'ACTIVE'"#,
            db_params![],
        )
        .await?
        .i64("cnt");

    let mut inst_by_status = Map::new();
    for r in st
        .db
        .query_all(
            r#"SELECT "status", COUNT(*) AS "cnt" FROM "Instance" GROUP BY "status""#,
            db_params![],
        )
        .await?
    {
        inst_by_status.insert(r.str("status"), json!(r.i64("cnt")));
    }

    let nodes_total = st
        .db
        .query_one(r#"SELECT COUNT(*) AS "cnt" FROM "Node""#, db_params![])
        .await?
        .i64("cnt");
    let nodes_online = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Node" WHERE "status" = 'ONLINE'"#,
            db_params![],
        )
        .await?
        .i64("cnt");

    let r_today = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "s" FROM "Order" WHERE "status" = 'PAID' AND "createdAt" >= $1"#,
            db_params![today],
        )
        .await?
        .opt_decimal("s")
        .unwrap_or(Decimal::ZERO);
    let r_month = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "s" FROM "Order" WHERE "status" = 'PAID' AND "createdAt" >= $1"#,
            db_params![month],
        )
        .await?
        .opt_decimal("s")
        .unwrap_or(Decimal::ZERO);
    let r_last_month = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "s" FROM "Order" WHERE "status" = 'PAID' AND "createdAt" >= $1 AND "createdAt" < $2"#,
            db_params![last_month_start, last_month_now],
        )
        .await?
        .opt_decimal("s")
        .unwrap_or(Decimal::ZERO);
    let r_total = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "s" FROM "Order" WHERE "status" = 'PAID'"#,
            db_params![],
        )
        .await?
        .opt_decimal("s")
        .unwrap_or(Decimal::ZERO);
    let r_recharge = st
        .db
        .query_one(
            r#"SELECT SUM("amount") AS "s" FROM "BalanceLog"
               WHERE "type" IN ('RECHARGE', 'REDEEM') AND "createdAt" >= $1"#,
            db_params![month],
        )
        .await?
        .opt_decimal("s")
        .unwrap_or(Decimal::ZERO);

    let mut daily_map: BTreeMap<String, f64> = BTreeMap::new();
    let paid_since = st
        .db
        .query_all(
            r#"SELECT "createdAt", "amount" FROM "Order" WHERE "status" = 'PAID' AND "createdAt" >= $1"#,
            db_params![since],
        )
        .await?;
    for r in paid_since {
        let day = r.datetime("createdAt").format("%Y-%m-%d").to_string();
        let amt = r.decimal("amount").to_f64().unwrap_or(0.0);
        *daily_map.entry(day).or_insert(0.0) += amt;
    }
    let revenue_daily: Vec<Value> = (0..30)
        .map(|i| {
            let day = (since + chrono::Duration::days(i))
                .format("%Y-%m-%d")
                .to_string();
            let amt = daily_map.get(&day).copied().unwrap_or(0.0);
            json!({ "date": day, "amount": amt })
        })
        .collect();

    let recent_order_rows = st
        .db
        .query_all(
            r#"SELECT o.*, u."username" AS "uName",
                      i."hostname" AS "iHost", i."type" AS "iType",
                      pl."name" AS "plName", pr."name" AS "prName"
               FROM "Order" o
               INNER JOIN "User" u ON u."id" = o."userId"
               LEFT JOIN "Instance" i ON i."id" = o."instanceId"
               LEFT JOIN "Plan" pl ON pl."id" = o."planId"
               LEFT JOIN "Product" pr ON pr."id" = pl."productId"
               ORDER BY o."id" DESC LIMIT 8"#,
            db_params![],
        )
        .await?;
    let recent_orders: Vec<Value> = recent_order_rows
        .iter()
        .map(|r| {
            let o = OrderRow::from_row(r);
            let u_name = r.str("uName");
            let inst = match (r.opt_str("iHost"), r.opt_str("iType")) {
                (Some(h), Some(ty)) => Some((h, ty)),
                _ => None,
            };
            let plan = match (r.opt_str("plName"), r.opt_str("prName")) {
                (Some(pn), Some(prn)) => Some((pn, prn)),
                _ => None,
            };
            to_order(
                &o,
                Some((o.user_id, &u_name)),
                inst.as_ref().map(|(h, ty)| (h.as_str(), ty.as_str())),
                plan.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
            )
        })
        .collect();

    let failed_task_rows = st
        .db
        .query_all(
            r#"SELECT tk.*, i."name" AS "iName", u."id" AS "uId", u."username" AS "uName"
               FROM "Task" tk
               LEFT JOIN "Instance" i ON i."id" = tk."instanceId"
               LEFT JOIN "User" u ON u."id" = tk."userId"
               WHERE tk."status" = 'FAILED' AND tk."createdAt" >= $1
               ORDER BY tk."id" DESC LIMIT 8"#,
            db_params![three_days_ago],
        )
        .await?;
    let failed_tasks: Vec<Value> = failed_task_rows
        .iter()
        .map(|r| {
            let tk = TaskRow::from_row(r);
            let i_name = r.opt_str("iName");
            let u_pair = r.opt_i32("uId").and_then(|uid| r.opt_str("uName").map(|n| (uid, n)));
            to_task(
                &tk,
                i_name.as_deref(),
                u_pair.as_ref().map(|(uid, n)| (*uid, n.as_str())),
            )
        })
        .collect();

    let node_rows: Vec<NodeRow> = st
        .db
        .query_all(
            r#"SELECT * FROM "Node" ORDER BY "sortOrder" ASC, "id" ASC LIMIT 20"#,
            db_params![],
        )
        .await?
        .iter()
        .map(NodeRow::from_row)
        .collect();
    let alloc_rows = st
        .db
        .query_all(
            r#"SELECT "nodeId", COUNT(*) AS "cnt",
                      COALESCE(SUM("cpu"), 0) AS "cpu",
                      COALESCE(SUM("memory"), 0) AS "memory",
                      COALESCE(SUM("disk"), 0) AS "disk"
               FROM "Instance" WHERE "status" <> 'DELETED'
               GROUP BY "nodeId""#,
            db_params![],
        )
        .await?;
    let mut alloc_map: HashMap<i32, (i64, i64, i64, i64)> = HashMap::new();
    for r in alloc_rows {
        alloc_map.insert(
            r.i32("nodeId"),
            (r.i64("cnt"), r.i64("cpu"), r.i64("memory"), r.i64("disk")),
        );
    }

    let cap_futs: Vec<_> = node_rows
        .iter()
        .map(|n| {
            let st_c = st.clone();
            let node_c = n.clone();
            async move {
                if node_c.status != "ONLINE" || node_c.endpoint.is_empty() {
                    return Value::Null;
                }
                match tokio::time::timeout(
                    Duration::from_millis(2500),
                    get_node_resources(&st_c, &node_c),
                )
                .await
                {
                    Ok(Ok(r)) => json!({
                        "cpu": r.pointer("/cpu/cores").cloned().unwrap_or(json!(0)),
                        "memory": r.pointer("/memory/total").cloned().unwrap_or(json!(0)),
                        "disk": r.pointer("/storage/total").cloned().unwrap_or(Value::Null),
                    }),
                    _ => Value::Null,
                }
            }
        })
        .collect();
    let capacities = futures_util::future::join_all(cap_futs).await;

    let node_usage: Vec<Value> = node_rows
        .iter()
        .enumerate()
        .map(|(idx, n)| {
            let (cnt, cpu, mem, disk) = alloc_map.get(&n.id).copied().unwrap_or((0, 0, 0, 0));
            json!({
                "id": n.id,
                "name": n.name,
                "region": n.region,
                "status": n.status,
                "enabled": n.enabled,
                "instanceCount": cnt,
                "allocated": { "cpu": cpu, "memory": mem, "disk": disk },
                "capacity": capacities[idx],
            })
        })
        .collect();

    let pending_sites = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "SiteBinding" WHERE "status" IN ('PENDING', 'ERROR')"#,
            db_params![],
        )
        .await?
        .i64("cnt");
    let pay_today = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Payment" WHERE "createdAt" >= $1"#,
            db_params![today],
        )
        .await?
        .i64("cnt");
    let pay_paid_today = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Payment" WHERE "createdAt" >= $1 AND "status" = 'PAID'"#,
            db_params![today],
        )
        .await?
        .i64("cnt");
    let pay_pending = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Payment" WHERE "status" = 'PENDING'"#,
            db_params![],
        )
        .await?
        .i64("cnt");
    let tickets_open = st
        .db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Ticket" WHERE "status" = 'OPEN'"#,
            db_params![],
        )
        .await?
        .i64("cnt");

    let system = sys_fut.await;

    Ok(Json(json!({
        "users": users,
        "usersToday": users_today,
        "usersActive": users_active,
        "payments": { "todayPaid": pay_paid_today, "todayTotal": pay_today, "pending": pay_pending },
        "ticketsOpen": tickets_open,
        "instances": Value::Object(inst_by_status),
        "nodes": { "total": nodes_total, "online": nodes_online },
        "revenue": {
            "today": money_str(r_today),
            "month": money_str(r_month),
            "lastMonth": money_str(r_last_month),
            "total": money_str(r_total),
            "monthRecharge": money_str(r_recharge),
        },
        "revenueDaily": revenue_daily,
        "recentOrders": recent_orders,
        "failedTasks": failed_tasks,
        "nodeUsage": node_usage,
        "pendingSites": pending_sites,
        "system": system,
    })))
}

// ───────── Announcements ─────────

async fn list_announcements(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Vec<Value>>, AppError> {
    let rows = st
        .db
        .query_all(
            r#"SELECT * FROM "Announcement" ORDER BY "pinned" DESC, "id" DESC"#,
            db_params![],
        )
        .await?;
    let out: Vec<Value> = rows
        .iter()
        .map(AnnouncementRow::from_row)
        .map(|a| to_announcement(&a))
        .collect();
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAnnouncementBody {
    title: String,
    content: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default = "default_true")]
    published: bool,
    #[serde(default = "default_info")]
    level: String,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    announce_email: bool,
}

fn default_true() -> bool {
    true
}
fn default_info() -> String {
    "INFO".to_string()
}

async fn create_announcement(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(_): AdminUser,
    Json(body): Json<CreateAnnouncementBody>,
) -> Result<Json<Value>, AppError> {
    let title = body.title.trim().to_string();
    let content = body.content.trim().to_string();
    if title.is_empty() {
        return Err(AppError::bad_request(t("v.titleRequired")));
    }
    if title.chars().count() > 100 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if content.is_empty() {
        return Err(AppError::bad_request(t("v.contentRequired")));
    }
    if content.chars().count() > 10_000 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !matches!(body.level.as_str(), "INFO" | "WARNING" | "CRITICAL") {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let expires_at = match body.expires_at.as_deref() {
        Some(s) if !s.is_empty() => Some(
            DateTime::parse_from_rfc3339(s)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| AppError::bad_request(t("err.badRequest")))?,
        ),
        _ => None,
    };
    let now = Utc::now();
    let row = st
        .db
        .query_one(
            r#"INSERT INTO "Announcement" ("title", "content", "pinned", "published", "level", "expiresAt", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               RETURNING *"#,
            db_params![title, content, body.pinned, body.published, body.level, expires_at, now, now],
        )
        .await?;
    let ann = AnnouncementRow::from_row(&row);
    if body.announce_email && ann.published && ann.expires_at.is_none_or(|e| e > Utc::now()) {
        let st_c = st.clone();
        let t_c = ann.title.clone();
        let c_c = ann.content.clone();
        let base_url = ctx.0.panel_url(&st);
        tokio::spawn(async move {
            email_announcement(&st_c, &t_c, &c_c, &base_url).await;
        });
    }
    Ok(Json(to_announcement(&ann)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchAnnouncementBody {
    title: Option<String>,
    content: Option<String>,
    pinned: Option<bool>,
    published: Option<bool>,
    level: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    expires_at: Option<Option<String>>,
    #[serde(default)]
    announce_email: bool,
}

async fn patch_announcement(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
    Json(body): Json<PatchAnnouncementBody>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let existing = st
        .db
        .query_opt(r#"SELECT * FROM "Announcement" WHERE "id" = $1"#, db_params![id])
        .await?
        .ok_or_else(|| AppError::not_found(t("err.recordNotFound")))?;
    let cur = AnnouncementRow::from_row(&existing);

    let next_title = match body.title {
        Some(s) => {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() {
                return Err(AppError::bad_request(t("v.titleRequired")));
            }
            if trimmed.chars().count() > 100 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            trimmed
        }
        None => cur.title,
    };
    let next_content = match body.content {
        Some(s) => {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() {
                return Err(AppError::bad_request(t("v.contentRequired")));
            }
            if trimmed.chars().count() > 10_000 {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            trimmed
        }
        None => cur.content,
    };
    let next_level = match body.level {
        Some(l) => {
            if !matches!(l.as_str(), "INFO" | "WARNING" | "CRITICAL") {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            l
        }
        None => cur.level,
    };
    let next_expires = match body.expires_at {
        Some(Some(s)) if !s.is_empty() => Some(
            DateTime::parse_from_rfc3339(&s)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|_| AppError::bad_request(t("err.badRequest")))?,
        ),
        Some(_) => None,
        None => cur.expires_at,
    };
    let next_pinned = body.pinned.unwrap_or(cur.pinned);
    let next_published = body.published.unwrap_or(cur.published);

    let row = st
        .db
        .query_one(
            r#"UPDATE "Announcement"
               SET "title" = $1, "content" = $2, "pinned" = $3, "published" = $4,
                   "level" = $5, "expiresAt" = $6, "updatedAt" = $7
               WHERE "id" = $8
               RETURNING *"#,
            db_params![
                next_title,
                next_content,
                next_pinned,
                next_published,
                next_level,
                next_expires,
                Utc::now(),
                id
            ],
        )
        .await?;
    let ann = AnnouncementRow::from_row(&row);
    if body.announce_email && ann.published && ann.expires_at.is_none_or(|e| e > Utc::now()) {
        let st_c = st.clone();
        let t_c = ann.title.clone();
        let c_c = ann.content.clone();
        let base_url = ctx.0.panel_url(&st);
        tokio::spawn(async move {
            email_announcement(&st_c, &t_c, &c_c, &base_url).await;
        });
    }
    Ok(Json(to_announcement(&ann)))
}

async fn delete_announcement(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    if id <= 0 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let n = st
        .db
        .execute(r#"DELETE FROM "Announcement" WHERE "id" = $1"#, db_params![id])
        .await?;
    if n == 0 {
        return Err(AppError::not_found(t("err.recordNotFound")));
    }
    Ok(Json(json!({ "ok": true })))
}

// ───────── Settings ─────────

async fn admin_settings_view(state: &AppState, s: &SiteSettings) -> Value {
    let icon = state.settings.site_icon().await;
    let mail = state.settings.mail().await;
    let mut val = serde_json::to_value(s).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "panelUrl".into(),
            json!(state.config.panel_url.as_deref().unwrap_or("")),
        );
        obj.insert("icon".into(), json!(site_icon_url(&icon.data, &icon.updated_at)));
        obj.insert("iconSource".into(), json!(icon.source));
        obj.insert("mailEnabled".into(), json!(is_mail_configured(&mail)));
    }
    val
}

async fn get_settings_route(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    let s = st.settings.site().await;
    Ok(Json(admin_settings_view(&st, &s).await))
}

async fn get_popups(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Result<Json<Value>, AppError> {
    Ok(Json(admin_popup_settings(&st).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PopupNoticeBody {
    enabled: bool,
    title: String,
    content: String,
}

async fn put_popup_notice(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<PopupNoticeBody>,
) -> Result<Json<Value>, AppError> {
    let title = body.title.trim().to_string();
    let content = body.content.trim().to_string();
    if title.chars().count() > 100 || content.chars().count() > POPUP_CONTENT_LIMIT {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let notice = save_popup_notice(&st, body.enabled, title, content).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.settings",
        Some(&json!({ "section": "popup.notice", "enabled": notice.enabled }).to_string()),
    )
    .await;
    Ok(Json(serde_json::to_value(notice).unwrap_or_else(|_| json!({}))))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PopupPromotionBody {
    enabled: bool,
    title: String,
    plan_id: Option<i32>,
    image_url: String,
}

async fn put_popup_promotion(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<PopupPromotionBody>,
) -> Result<Json<Value>, AppError> {
    let title = body.title.trim().to_string();
    let image_url = body.image_url.trim().to_string();
    if title.chars().count() > 100 || image_url.len() > 1000 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if body.plan_id.is_some_and(|id| id <= 0) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !image_url.is_empty() && !is_valid_http_url(&image_url) {
        return Err(AppError::bad_request(t("popup.imageUrlInvalid")));
    }
    let promo = save_popup_promotion(&st, body.enabled, title, image_url, body.plan_id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.settings",
        Some(
            &json!({
                "section": "popup.promotion",
                "enabled": promo.enabled,
                "planId": promo.plan_id,
            })
            .to_string(),
        ),
    )
    .await;
    Ok(Json(serde_json::to_value(promo).unwrap_or_else(|_| json!({}))))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSiteSettingsBody {
    site_name: Option<String>,
    allow_register: Option<bool>,
    require_email_verification: Option<bool>,
    allow_tickets: Option<bool>,
    signup_bonus: Option<f64>,
    footer: Option<String>,
    email_domain_mode: Option<String>,
    email_domains: Option<Vec<String>>,
    require_dns_check: Option<bool>,
    acme_email: Option<String>,
    grace_days: Option<i32>,
    auto_renew_hours: Option<i32>,
    reinstall_cooldown_minutes: Option<i32>,
    vpc_limit: Option<i32>,
    aff_enabled: Option<bool>,
    aff_rate_new: Option<f64>,
    aff_rate_renew: Option<f64>,
    aff_freeze_days: Option<i32>,
    aff_min_withdraw: Option<f64>,
    market_enabled: Option<bool>,
    market_fee_rate: Option<f64>,
    market_min_days: Option<i32>,
    transfer_fee_mode: Option<String>,
    transfer_fee_value: Option<f64>,
    node_switch_fee: Option<f64>,
    avatar_api_base: Option<String>,
}

async fn put_settings_route(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<UpdateSiteSettingsBody>,
) -> Result<Json<Value>, AppError> {
    let mut patch = Map::new();
    if let Some(ref s) = body.site_name {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 64 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("siteName".into(), json!(trimmed));
    }
    if let Some(v) = body.allow_register {
        patch.insert("allowRegister".into(), json!(v));
    }
    if let Some(v) = body.require_email_verification {
        patch.insert("requireEmailVerification".into(), json!(v));
    }
    if let Some(v) = body.allow_tickets {
        patch.insert("allowTickets".into(), json!(v));
    }
    if let Some(v) = body.signup_bonus {
        if !v.is_finite() || !(0.0..=10_000.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        if (v * 100.0 - (v * 100.0).round()).abs() >= 0.000001 {
            return Err(AppError::bad_request(t("settings.bonusPrecision")));
        }
        patch.insert("signupBonus".into(), json!(v));
    }
    if let Some(ref s) = body.footer {
        if s.chars().count() > 500 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("footer".into(), json!(s));
    }
    if let Some(ref mode) = body.email_domain_mode {
        if !EMAIL_DOMAIN_MODES.contains(&mode.as_str()) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("emailDomainMode".into(), json!(mode));
    }
    if let Some(ref list) = body.email_domains {
        if list.len() > 500 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        for raw in list {
            let norm = normalize_email_domain(raw);
            if !is_valid_email_domain(&norm) {
                return Err(AppError::bad_request(t("settings.emailDomainInvalid")));
            }
            if seen.insert(norm.clone()) {
                unique.push(norm);
            }
        }
        let filtered: Vec<String> = unique
            .iter()
            .filter(|d| !unique.iter().any(|o| o != *d && d.ends_with(&format!(".{o}"))))
            .cloned()
            .collect();
        if !filtered.is_empty()
            && body.email_domain_mode.is_none()
            && st.settings.site().await.email_domain_mode == "OFF"
        {
            patch.insert("emailDomainMode".into(), json!("ALLOW"));
        }
        patch.insert("emailDomains".into(), json!(filtered));
    }
    if let Some(v) = body.require_dns_check {
        patch.insert("requireDnsCheck".into(), json!(v));
    }
    if let Some(ref s) = body.acme_email {
        if !s.is_empty() && !is_valid_email(s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("acmeEmail".into(), json!(s));
    }
    if let Some(v) = body.grace_days {
        if !(0..=365).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("graceDays".into(), json!(v));
    }
    if let Some(v) = body.auto_renew_hours {
        if !(1..=720).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("autoRenewHours".into(), json!(v));
    }
    if let Some(v) = body.reinstall_cooldown_minutes {
        if !(0..=10_080).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("reinstallCooldownMinutes".into(), json!(v));
    }
    if let Some(v) = body.vpc_limit {
        if !(0..=100).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("vpcLimit".into(), json!(v));
    }
    if let Some(v) = body.aff_enabled {
        patch.insert("affEnabled".into(), json!(v));
    }
    if let Some(v) = body.aff_rate_new {
        if !v.is_finite() || !(0.0..=100.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("affRateNew".into(), json!(v));
    }
    if let Some(v) = body.aff_rate_renew {
        if !v.is_finite() || !(0.0..=100.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("affRateRenew".into(), json!(v));
    }
    if let Some(v) = body.aff_freeze_days {
        if !(0..=365).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("affFreezeDays".into(), json!(v));
    }
    if let Some(v) = body.aff_min_withdraw {
        if !v.is_finite() || !(0.0..=100_000.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("affMinWithdraw".into(), json!(v));
    }
    if let Some(v) = body.market_enabled {
        patch.insert("marketEnabled".into(), json!(v));
    }
    if let Some(v) = body.market_fee_rate {
        if !v.is_finite() || !(0.0..=50.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("marketFeeRate".into(), json!(v));
    }
    if let Some(v) = body.market_min_days {
        if !(0..=365).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("marketMinDays".into(), json!(v));
    }
    if let Some(ref mode) = body.transfer_fee_mode {
        if !TRANSFER_FEE_MODES.contains(&mode.as_str()) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("transferFeeMode".into(), json!(mode));
    }
    if let Some(v) = body.transfer_fee_value {
        if !v.is_finite() || !(0.0..=100_000.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("transferFeeValue".into(), json!(v));
    }
    if let Some(v) = body.node_switch_fee {
        if !v.is_finite() || !(0.0..=100_000.0).contains(&v) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        patch.insert("nodeSwitchFee".into(), json!(v));
    }
    if let Some(ref raw) = body.avatar_api_base {
        let s = raw.trim();
        if !s.is_empty() && (s.len() > 255 || !is_valid_http_url(s)) {
            return Err(AppError::bad_request(t("settings.avatarApiInvalid")));
        }
        patch.insert("avatarApiBase".into(), json!(s));
    }

    let patch_val = Value::Object(patch);
    let updated = st
        .settings
        .update_site(patch_val.clone())
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.settings",
        Some(&patch_val.to_string()),
    )
    .await;
    Ok(Json(admin_settings_view(&st, &updated).await))
}

#[derive(Deserialize)]
struct IconBody {
    url: String,
}

async fn put_site_icon(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<IconBody>,
) -> Result<Json<Value>, AppError> {
    let url = body.url.trim();
    if url.is_empty() || url.len() > 2048 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let icon = download_icon(url, ICON_MAX_BYTES).await?;
    st.settings
        .set_setting(
            "siteIcon",
            json!({
                "mime": icon.mime,
                "data": icon.data,
                "source": icon.source,
                "updatedAt": iso(Utc::now()),
            }),
        )
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.site_icon",
        Some(&icon.source),
    )
    .await;
    let s = st.settings.site().await;
    Ok(Json(admin_settings_view(&st, &s).await))
}

async fn delete_site_icon(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
) -> Result<Json<Value>, AppError> {
    st.settings
        .set_setting(
            "siteIcon",
            json!({ "mime": "", "data": "", "source": "", "updatedAt": "" }),
        )
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.site_icon_reset",
        None,
    )
    .await;
    let s = st.settings.site().await;
    Ok(Json(admin_settings_view(&st, &s).await))
}

// ───────── Mail Settings ─────────

async fn mail_view(state: &AppState) -> Value {
    let mail = state.settings.mail().await;
    let mut v = serde_json::to_value(&mail).unwrap_or_else(|_| json!({}));
    if let Some(obj) = v.as_object_mut() {
        obj.remove("passwordEnc");
        obj.insert("hasPassword".into(), json!(!mail.password_enc.is_empty()));
    }
    v
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MailBody {
    enabled: bool,
    host: String,
    port: u16,
    secure: bool,
    user: String,
    password: Option<String>,
    from_name: String,
    from_email: String,
    to: Option<String>,
}

async fn build_mail_settings(
    state: &AppState,
    body: &MailBody,
    force_enabled: bool,
) -> Result<MailSettings, AppError> {
    let host = body.host.trim().to_string();
    let user = body.user.trim().to_string();
    let from_name = body.from_name.trim().to_string();
    let from_email = body.from_email.trim().to_string();
    if host.chars().count() > 255
        || body.port == 0
        || user.chars().count() > 255
        || from_name.chars().count() > 64
        || body.password.as_ref().is_some_and(|p| p.len() > 2000)
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !from_email.is_empty() && !is_valid_email(&from_email) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let enabled = force_enabled || body.enabled;
    if enabled && (host.is_empty() || from_email.is_empty()) {
        return Err(AppError::bad_request(t("mail.configRequired")));
    }
    let current = state.settings.mail().await;
    let password_enc = match body.password.as_deref().filter(|p| !p.is_empty()) {
        Some(pw) => state.crypto.encrypt(pw).map_err(AppError::internal)?,
        None => current.password_enc,
    };
    Ok(MailSettings {
        enabled,
        host,
        port: body.port,
        secure: body.secure,
        user,
        password_enc,
        from_name,
        from_email,
    })
}

async fn get_mail_settings(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Json<Value> {
    Json(mail_view(&st).await)
}

async fn put_mail_settings(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<MailBody>,
) -> Result<Json<Value>, AppError> {
    let next = build_mail_settings(&st, &body, false).await?;
    st.settings
        .set_setting(
            "mail",
            serde_json::to_value(&next).map_err(AppError::internal)?,
        )
        .await
        .map_err(AppError::internal)?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.mail_settings",
        None,
    )
    .await;
    Ok(Json(mail_view(&st).await))
}

async fn post_mail_test(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<MailBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "mail-test", &ctx.0.ip, 3, 60).await?;
    let to = match body.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(addr) => {
            if !is_valid_email(addr) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            addr.to_string()
        }
        None => admin.email.clone(),
    };
    let mail = build_mail_settings(&st, &body, true).await?;
    let base_url = ctx.0.panel_url(&st);
    verify_mail_connection(&st, &mail).await.map_err(|e| {
        AppError::bad_request(t_vars("mail.sendFailed", &[("message", &e.message)]))
    })?;
    send_test_email(&st, &to, &mail, &base_url, admin.locale.as_deref())
        .await
        .map_err(|e| {
            AppError::bad_request(t_vars("mail.sendFailed", &[("message", &e.message)]))
        })?;
    Ok(Json(json!({ "ok": true, "to": to })))
}

// ───────── Tasks / Logs ─────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TasksQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn list_tasks(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<TasksQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();

    if let Some(ref status) = q.status {
        if !status.is_empty() {
            if !TASK_STATUSES.contains(&status.as_str()) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            params.push(Param::from(status.clone()));
            conds.push(format!(r#"tk."status" = ${}"#, params.len()));
        }
    }
    if let Some(ref kind) = q.kind {
        if !kind.is_empty() {
            if !TASK_TYPES.contains(&kind.as_str()) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            params.push(Param::from(kind.clone()));
            conds.push(format!(r#"tk."type" = ${}"#, params.len()));
        }
    }
    if let Some(ref raw_q) = q.q {
        let search = raw_q.trim();
        if search.chars().count() > 100 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        if !search.is_empty() {
            let pat = format!("%{}%", search.to_ascii_lowercase());
            params.push(Param::from(pat));
            let p = params.len();
            conds.push(format!(
                r#"(LOWER(COALESCE(i."name", '')) LIKE ${p} OR LOWER(COALESCE(i."hostname", '')) LIKE ${p} OR LOWER(COALESCE(u."username", '')) LIKE ${p} OR LOWER(COALESCE(tk."error", '')) LIKE ${p})"#
            ));
        }
    }

    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let join_sql = r#"FROM "Task" tk
        LEFT JOIN "Instance" i ON i."id" = tk."instanceId"
        LEFT JOIN "User" u ON u."id" = tk."userId""#;

    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" {join_sql} {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");

    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let lim = list_params.len();
    list_params.push(Param::from(offset));
    let off = list_params.len();

    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT tk.*, i."name" AS "iName", u."id" AS "uId", u."username" AS "uName"
                   {join_sql} {where_sql}
                   ORDER BY tk."id" DESC LIMIT ${lim} OFFSET ${off}"#
            ),
            &list_params,
        )
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let tk = TaskRow::from_row(r);
            let i_name = r.opt_str("iName");
            let u_pair = r.opt_i32("uId").and_then(|uid| r.opt_str("uName").map(|n| (uid, n)));
            to_task(
                &tk,
                i_name.as_deref(),
                u_pair.as_ref().map(|(uid, n)| (*uid, n.as_str())),
            )
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    user_id: Option<i32>,
    #[serde(default)]
    module: Option<String>,
}

async fn list_logs(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
    Query(q): Query<LogsQuery>,
) -> Result<Json<Value>, AppError> {
    let (page, page_size, offset) = normalize_page(q.page, q.page_size);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();

    if let Some(uid) = q.user_id {
        params.push(Param::from(uid));
        conds.push(format!(r#"l."userId" = ${}"#, params.len()));
    }
    if let Some(ref module) = q.module {
        if !module.is_empty() {
            if !LOG_MODULES.contains(&module.as_str()) {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            params.push(Param::from(format!("{module}.%")));
            conds.push(format!(r#"l."action" LIKE ${}"#, params.len()));
        }
    }
    if let Some(ref raw_q) = q.q {
        let search = raw_q.trim();
        if search.chars().count() > 100 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        if !search.is_empty() {
            let pat = format!("%{}%", search.to_ascii_lowercase());
            params.push(Param::from(pat));
            let p = params.len();
            conds.push(format!(
                r#"(LOWER(l."action") LIKE ${p} OR LOWER(COALESCE(l."detail", '')) LIKE ${p} OR LOWER(COALESCE(l."ip", '')) LIKE ${p} OR LOWER(COALESCE(u."username", '')) LIKE ${p})"#
            ));
        }
    }

    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let join_sql = r#"FROM "ActivityLog" l LEFT JOIN "User" u ON u."id" = l."userId""#;

    let total = st
        .db
        .query_one(
            &format!(r#"SELECT COUNT(*) AS "cnt" {join_sql} {where_sql}"#),
            &params,
        )
        .await?
        .i64("cnt");

    let mut list_params = params;
    list_params.push(Param::from(page_size));
    let lim = list_params.len();
    list_params.push(Param::from(offset));
    let off = list_params.len();

    let rows = st
        .db
        .query_all(
            &format!(
                r#"SELECT l."id", l."action", l."detail", l."ip", l."createdAt",
                          u."id" AS "uId", u."username" AS "uName"
                   {join_sql} {where_sql}
                   ORDER BY l."id" DESC LIMIT ${lim} OFFSET ${off}"#
            ),
            &list_params,
        )
        .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let u_pair = r.opt_i32("uId").and_then(|uid| r.opt_str("uName").map(|n| (uid, n)));
            to_activity(
                r.i32("id"),
                &r.str("action"),
                r.opt_str("detail").as_deref(),
                r.opt_str("ip").as_deref(),
                r.datetime("createdAt"),
                u_pair.as_ref().map(|(uid, n)| (*uid, n.as_str())),
            )
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/admin/stats", get(get_stats))
        .route(
            "/api/admin/announcements",
            get(list_announcements).post(create_announcement),
        )
        .route(
            "/api/admin/announcements/{id}",
            patch(patch_announcement).delete(delete_announcement),
        )
        .route(
            "/api/admin/settings",
            get(get_settings_route).put(put_settings_route),
        )
        .route("/api/admin/settings/popups", get(get_popups))
        .route("/api/admin/settings/popups/notice", put(put_popup_notice))
        .route("/api/admin/settings/popups/promotion", put(put_popup_promotion))
        .route(
            "/api/admin/settings/icon",
            put(put_site_icon).delete(delete_site_icon),
        )
        .route(
            "/api/admin/settings/mail",
            get(get_mail_settings).put(put_mail_settings),
        )
        .route("/api/admin/settings/mail/test", post(post_mail_test))
        .route("/api/admin/tasks", get(list_tasks))
        .route("/api/admin/logs", get(list_logs))
}
