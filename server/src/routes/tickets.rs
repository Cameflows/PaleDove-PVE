use std::collections::HashMap;

use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{DbRow, DbTx, Param};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::middleware::{check_rate_limit, log_activity, AdminUser, ConsoleUser, ReqCtx};
use crate::services::mailer::send_ticket_email;
use crate::services::models::UserRow;
use crate::services::serializers::to_avatar;
use crate::services::ticket_files::{
    read_ticket_file, remove_ticket_file, save_ticket_file, SavedTicketFile,
};
use crate::shared::{
    iso, opt_iso, ticket_number, TICKET_CATEGORIES, TICKET_MAX_FILES, TICKET_MAX_FILE_BYTES,
    TICKET_PRIORITIES, TICKET_STATUSES,
};
use crate::state::AppState;

const DAILY_BYTES: i64 = 200 * 1024 * 1024;
const MULTIPART_BODY_LIMIT: usize = 60 * 1024 * 1024;

fn default_page() -> i64 {
    1
}
fn default_page_size() -> i64 {
    20
}

fn clean_file_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c == '\\' || c == '/' || (c as u32) < 0x20 || (c as u32) == 0x7f {
                '_'
            } else {
                c
            }
        })
        .collect();
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() > 200 {
        chars[chars.len() - 200..].iter().collect()
    } else {
        cleaned
    }
}

async fn cleanup_files(st: &AppState, files: &[SavedTicketFile]) {
    for f in files {
        let _ = remove_ticket_file(&st.config.upload_dir, &f.storage_key).await;
    }
}

async fn parse_fields_and_files(
    st: &AppState,
    req: Request,
) -> Result<(Value, Vec<SavedTicketFile>), AppError> {
    let is_multipart = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"));

    if !is_multipart {
        let Json(val) = Json::<Value>::from_request(req, st)
            .await
            .map_err(|_| AppError::bad_request(t("err.badRequest")))?;
        return Ok((val, Vec::new()));
    }

    let mut mp = Multipart::from_request(req, st)
        .await
        .map_err(|_| AppError::bad_request(t("ticket.invalidForm")))?;
    let mut values = serde_json::Map::new();
    let mut files: Vec<SavedTicketFile> = Vec::new();
    let mut parts_seen = 0usize;
    let mut fields_seen = 0usize;

    let res: Result<(), AppError> = async {
        while let Some(field) = mp
            .next_field()
            .await
            .map_err(|_| AppError::bad_request(t("ticket.invalidForm")))?
        {
            parts_seen += 1;
            if parts_seen > 25 {
                return Err(AppError::bad_request(t("ticket.invalidForm")));
            }
            if let Some(raw_fname) = field.file_name().map(ToString::to_string) {
                if raw_fname.is_empty() {
                    let _ = field.bytes().await;
                    continue;
                }
                if files.len() >= TICKET_MAX_FILES {
                    return Err(AppError::bad_request(t("ticket.fileCount")));
                }
                let mut field = field;
                let mut data = Vec::new();
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|_| AppError::bad_request(t("ticket.fileSize")))?
                {
                    if data.len().saturating_add(chunk.len()) > TICKET_MAX_FILE_BYTES {
                        return Err(AppError::bad_request(t("ticket.fileSize")));
                    }
                    data.extend_from_slice(&chunk);
                }
                let fname = clean_file_name(&raw_fname);
                files.push(save_ticket_file(&st.config.upload_dir, &fname, &data).await?);
            } else {
                fields_seen += 1;
                if fields_seen > 20 {
                    return Err(AppError::bad_request(t("ticket.invalidForm")));
                }
                let name = field
                    .name()
                    .ok_or_else(|| AppError::bad_request(t("ticket.invalidForm")))?
                    .to_string();
                if values.contains_key(&name) {
                    return Err(AppError::bad_request(t("ticket.invalidForm")));
                }
                let text = field
                    .text()
                    .await
                    .map_err(|_| AppError::bad_request(t("ticket.invalidForm")))?;
                if text.len() > 80_000 {
                    return Err(AppError::bad_request(t("ticket.invalidForm")));
                }
                values.insert(name, Value::String(text));
            }
        }
        Ok(())
    }
    .await;

    if let Err(e) = res {
        cleanup_files(st, &files).await;
        return Err(e);
    }
    Ok((Value::Object(values), files))
}

async fn check_posting_tx(
    tx: &mut DbTx<'_>,
    user_id: i32,
    files: &[SavedTicketFile],
    admin: bool,
) -> Result<(), AppError> {
    let now = Utc::now();
    tx.execute(
        r#"UPDATE "User" SET "updatedAt" = $1 WHERE "id" = $2"#,
        db_params![now, user_id],
    )
    .await?;
    if !admin {
        let hour_ago = now - Duration::hours(1);
        let cnt = tx
            .query_one(
                r#"SELECT COUNT(*) AS "cnt" FROM "TicketMessage" WHERE "authorId" = $1 AND "createdAt" >= $2"#,
                db_params![user_id, hour_ago],
            )
            .await?
            .i64("cnt");
        if cnt >= 30 {
            return Err(AppError::conflict(t("ticket.postLimit")));
        }
    }
    if !files.is_empty() {
        let day_ago = now - Duration::hours(24);
        let used = tx
            .query_one(
                r#"SELECT COALESCE(SUM(a."size"), 0) AS "sum"
                   FROM "TicketAttachment" a
                   INNER JOIN "TicketMessage" m ON m."id" = a."messageId"
                   WHERE m."authorId" = $1 AND a."createdAt" >= $2"#,
                db_params![user_id, day_ago],
            )
            .await?
            .i64("sum");
        let incoming: i64 = files.iter().map(|f| f.size as i64).sum();
        if used + incoming > DAILY_BYTES {
            return Err(AppError::conflict(t("ticket.dailyLimit")));
        }
    }
    Ok(())
}

fn spawn_ticket_notify(
    st: AppState,
    ticket_id: i32,
    subject: String,
    ticket_user_id: i32,
    content: String,
    admin: bool,
    base_url: String,
) {
    tokio::spawn(async move {
        let rows = if admin {
            st.db
                .query_all(
                    r#"SELECT "email", "locale" FROM "User" WHERE "status" = 'ACTIVE' AND "id" = $1"#,
                    db_params![ticket_user_id],
                )
                .await
        } else {
            st.db
                .query_all(
                    r#"SELECT "email", "locale" FROM "User" WHERE "status" = 'ACTIVE' AND "role" = 'ADMIN'"#,
                    db_params![],
                )
                .await
        };
        if let Ok(recipients) = rows {
            for r in recipients {
                let email = r.str("email");
                let locale = r.opt_str("locale");
                if let Err(e) = send_ticket_email(
                    &st,
                    &email,
                    locale.as_deref(),
                    ticket_id,
                    &subject,
                    &content,
                    !admin,
                    &base_url,
                )
                .await
                {
                    tracing::warn!("ticket email failed for {email}: {}", e.message);
                }
            }
        }
    });
}

async fn hydrate_ticket_summaries(
    st: &AppState,
    rows: &[DbRow],
    admin: bool,
) -> Result<Vec<Value>, AppError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = rows.iter().map(|r| r.i32("id").to_string()).collect();
    let in_clause = ids.join(",");
    let msg_counts: HashMap<i32, i64> = st
        .db
        .query_all(
            &format!(
                r#"SELECT "ticketId", COUNT(*) AS "cnt" FROM "TicketMessage" WHERE "ticketId" IN ({in_clause}) GROUP BY "ticketId""#
            ),
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| (r.i32("ticketId"), r.i64("cnt")))
        .collect();
    let att_counts: HashMap<i32, i64> = st
        .db
        .query_all(
            &format!(
                r#"SELECT "ticketId", COUNT(*) AS "cnt" FROM "TicketAttachment" WHERE "ticketId" IN ({in_clause}) GROUP BY "ticketId""#
            ),
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| (r.i32("ticketId"), r.i64("cnt")))
        .collect();
    let last_msgs: HashMap<i32, (String, bool)> = st
        .db
        .query_all(
            &format!(
                r#"SELECT m."ticketId", m."content", m."isAdmin"
                   FROM "TicketMessage" m
                   INNER JOIN (
                       SELECT "ticketId", MAX("id") AS "maxId"
                       FROM "TicketMessage"
                       WHERE "ticketId" IN ({in_clause})
                       GROUP BY "ticketId"
                   ) latest ON latest."maxId" = m."id""#
            ),
            db_params![],
        )
        .await?
        .into_iter()
        .map(|r| {
            let content: String = r.str("content").chars().take(200).collect();
            (r.i32("ticketId"), (content, r.bool("isAdmin")))
        })
        .collect();

    Ok(rows
        .iter()
        .map(|r| {
            let id = r.i32("id");
            let email = r.str("uEmail");
            let mut u_obj = serde_json::Map::new();
            u_obj.insert("id".into(), json!(r.i32("userId")));
            u_obj.insert("username".into(), json!(r.str("uUsername")));
            u_obj.insert("name".into(), json!(r.opt_str("uName")));
            u_obj.insert(
                "avatar".into(),
                to_avatar(&email, &r.str("uAvatarStyle"), r.i32("uAvatarVariant")),
            );
            if admin {
                u_obj.insert("email".into(), json!(email));
            }
            let last_reply = last_msgs
                .get(&id)
                .map(|(c, is_adm)| json!({ "content": c, "isAdmin": is_adm }));
            json!({
                "id": id,
                "number": ticket_number(id),
                "subject": r.str("subject"),
                "category": r.str("category"),
                "priority": r.str("priority"),
                "status": r.str("status"),
                "resourceRef": r.opt_i32("resourceRef"),
                "resourceName": r.opt_str("resourceName"),
                "createdAt": iso(r.datetime("createdAt")),
                "updatedAt": iso(r.datetime("updatedAt")),
                "lastReplyAt": iso(r.datetime("lastReplyAt")),
                "closedAt": opt_iso(r.opt_datetime("closedAt")),
                "user": Value::Object(u_obj),
                "counts": {
                    "messages": msg_counts.get(&id).copied().unwrap_or(0),
                    "attachments": att_counts.get(&id).copied().unwrap_or(0),
                },
                "lastReply": last_reply,
            })
        })
        .collect())
}

async fn load_ticket_row(
    st: &AppState,
    id: i32,
    user_id: i32,
    admin: bool,
) -> Result<DbRow, AppError> {
    let row = if admin {
        st.db
            .query_opt(
                r#"SELECT t.*, u."username" AS "uUsername", u."name" AS "uName", u."email" AS "uEmail",
                          u."avatarStyle" AS "uAvatarStyle", u."avatarVariant" AS "uAvatarVariant"
                   FROM "Ticket" t
                   INNER JOIN "User" u ON u."id" = t."userId"
                   WHERE t."id" = $1"#,
                db_params![id],
            )
            .await?
    } else {
        st.db
            .query_opt(
                r#"SELECT t.*, u."username" AS "uUsername", u."name" AS "uName", u."email" AS "uEmail",
                          u."avatarStyle" AS "uAvatarStyle", u."avatarVariant" AS "uAvatarVariant"
                   FROM "Ticket" t
                   INNER JOIN "User" u ON u."id" = t."userId"
                   WHERE t."id" = $1 AND t."userId" = $2"#,
                db_params![id, user_id],
            )
            .await?
    };
    row.ok_or_else(|| AppError::not_found(t("ticket.notFound")))
}

// ───────── Scoped Implementations ─────────

async fn impl_stats(st: &AppState, user: &UserRow, admin: bool) -> Result<Json<Value>, AppError> {
    let rows = if admin {
        st.db
            .query_all(
                r#"SELECT "status", COUNT(*) AS "cnt" FROM "Ticket" GROUP BY "status""#,
                db_params![],
            )
            .await?
    } else {
        st.db
            .query_all(
                r#"SELECT "status", COUNT(*) AS "cnt" FROM "Ticket" WHERE "userId" = $1 GROUP BY "status""#,
                db_params![user.id],
            )
            .await?
    };
    let mut counts: HashMap<String, i64> = HashMap::new();
    for r in rows {
        counts.insert(r.str("status"), r.i64("cnt"));
    }
    let mut out = serde_json::Map::new();
    for &s in TICKET_STATUSES {
        out.insert(s.to_string(), json!(counts.get(s).copied().unwrap_or(0)));
    }
    Ok(Json(Value::Object(out)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TicketsQuery {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_page_size")]
    page_size: i64,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    q: Option<String>,
}

async fn impl_list(
    st: &AppState,
    user: &UserRow,
    q: TicketsQuery,
    admin: bool,
) -> Result<Json<Value>, AppError> {
    let page = q.page.max(1);
    let page_size = q.page_size.clamp(1, 100);
    let mut conds: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if !admin {
        params.push(Param::from(user.id));
        conds.push(format!(r#"t."userId" = ${}"#, params.len()));
    }
    if let Some(s) = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !TICKET_STATUSES.contains(&s) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(s.to_string()));
        conds.push(format!(r#"t."status" = ${}"#, params.len()));
    }
    if let Some(c) = q.category.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !TICKET_CATEGORIES.contains(&c) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(c.to_string()));
        conds.push(format!(r#"t."category" = ${}"#, params.len()));
    }
    if let Some(p) = q.priority.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !TICKET_PRIORITIES.contains(&p) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        params.push(Param::from(p.to_string()));
        conds.push(format!(r#"t."priority" = ${}"#, params.len()));
    }
    if let Some(qs) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if qs.chars().count() > 200 {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        let num = qs.strip_prefix('#').unwrap_or(qs).parse::<i32>().ok();
        params.push(Param::from(format!("%{}%", qs.to_lowercase())));
        let lp = format!("${}", params.len());
        let mut ors = vec![format!(r#"LOWER(t."subject") LIKE {lp}"#)];
        if let Some(n) = num.filter(|&n| n > 10000) {
            params.push(Param::from(n - 10000));
            ors.push(format!(r#"t."id" = ${}"#, params.len()));
        }
        if admin {
            ors.push(format!(r#"LOWER(u."email") LIKE {lp}"#));
            ors.push(format!(r#"LOWER(u."username") LIKE {lp}"#));
        }
        conds.push(format!("({})", ors.join(" OR ")));
    }
    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let base_from = r#"FROM "Ticket" t INNER JOIN "User" u ON u."id" = t."userId""#;
    let total = st
        .db
        .query_one(&format!(r#"SELECT COUNT(*) AS "cnt" {base_from} {where_sql}"#), &params)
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
                r#"SELECT t.*, u."username" AS "uUsername", u."name" AS "uName", u."email" AS "uEmail",
                          u."avatarStyle" AS "uAvatarStyle", u."avatarVariant" AS "uAvatarVariant"
                   {base_from} {where_sql}
                   ORDER BY t."lastReplyAt" DESC, t."id" DESC
                   LIMIT {p_lim} OFFSET {p_off}"#
            ),
            &params,
        )
        .await?;
    let items = hydrate_ticket_summaries(st, &rows, admin).await?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "pageSize": page_size,
    })))
}

async fn user_create_ticket(
    State(st): State<AppState>,
    ctx: ReqCtx,
    ConsoleUser(user): ConsoleUser,
    req: Request,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&st, "ticket-create", &user.id.to_string(), 30, 3600).await?;
    if !st.settings.site().await.allow_tickets {
        return Err(AppError::forbidden(t("ticket.disabled")));
    }
    let (fields, files) = parse_fields_and_files(&st, req).await?;
    let res: Result<(i32, String, String), AppError> = async {
        let obj = fields
            .as_object()
            .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
        let subject = obj
            .get("subject")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| {
                let len = s.chars().count();
                (2..=120).contains(&len)
            })
            .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
            .to_string();
        let content = obj
            .get("content")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 20_000)
            .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
            .to_string();
        let category = obj
            .get("category")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("other");
        if !TICKET_CATEGORIES.contains(&category) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        let priority = obj
            .get("priority")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("NORMAL");
        if !TICKET_PRIORITIES.contains(&priority) {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
        let resource_ref = match obj.get("resourceRef") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => {
                let n = s
                    .trim()
                    .parse::<i32>()
                    .map_err(|_| AppError::bad_request(t("err.badRequest")))?;
                if n <= 0 {
                    return Err(AppError::bad_request(t("err.badRequest")));
                }
                Some(n)
            }
            Some(Value::Number(n)) => {
                let k = n
                    .as_i64()
                    .filter(|&x| x > 0 && x <= i32::MAX as i64)
                    .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
                Some(k as i32)
            }
            _ => return Err(AppError::bad_request(t("err.badRequest"))),
        };

        let mut tx = st.db.begin().await?;
        check_posting_tx(&mut tx, user.id, &files, false).await?;
        let open_cnt = tx
            .query_one(
                r#"SELECT COUNT(*) AS "cnt" FROM "Ticket" WHERE "userId" = $1 AND "status" <> 'CLOSED'"#,
                db_params![user.id],
            )
            .await?
            .i64("cnt");
        if open_cnt >= 20 {
            return Err(AppError::conflict(t("ticket.openLimit")));
        }
        let (res_id, res_name) = if let Some(rr) = resource_ref {
            let inst = tx
                .query_opt(
                    r#"SELECT "id", "name" FROM "Instance" WHERE "id" = $1 AND "userId" = $2 AND "status" NOT IN ('DELETED', 'DELETING')"#,
                    db_params![rr, user.id],
                )
                .await?
                .ok_or_else(|| AppError::not_found(t("ticket.resourceMissing")))?;
            (Some(inst.i32("id")), Some(inst.str("name")))
        } else {
            (None, None)
        };
        let now = Utc::now();
        let tid = tx
            .query_one(
                r#"INSERT INTO "Ticket" ("userId", "subject", "category", "priority", "status", "resourceRef", "resourceName", "lastReplyAt", "createdAt", "updatedAt")
                   VALUES ($1, $2, $3, $4, 'OPEN', $5, $6, $7, $8, $9)
                   RETURNING "id""#,
                db_params![
                    user.id,
                    subject.clone(),
                    category,
                    priority,
                    res_id,
                    res_name,
                    now,
                    now,
                    now
                ],
            )
            .await?
            .i32("id");
        let mid = tx
            .query_one(
                r#"INSERT INTO "TicketMessage" ("ticketId", "authorId", "isAdmin", "content", "createdAt")
                   VALUES ($1, $2, false, $3, $4)
                   RETURNING "id""#,
                db_params![tid, user.id, content.clone(), now],
            )
            .await?
            .i32("id");
        for f in &files {
            tx.execute(
                r#"INSERT INTO "TicketAttachment" ("ticketId", "messageId", "fileName", "mimeType", "size", "storageKey", "createdAt")
                   VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
                db_params![
                    tid,
                    mid,
                    f.file_name.clone(),
                    f.mime_type.clone(),
                    f.size,
                    f.storage_key.clone(),
                    now
                ],
            )
            .await?;
        }
        tx.commit().await?;
        Ok((tid, subject, content))
    }
    .await;

    let (tid, subject, content) = match res {
        Ok(x) => x,
        Err(e) => {
            cleanup_files(&st, &files).await;
            return Err(e);
        }
    };
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(user.id),
        "ticket.create",
        Some(&tid.to_string()),
    )
    .await;
    spawn_ticket_notify(
        st.clone(),
        tid,
        subject,
        user.id,
        content,
        false,
        ctx.0.panel_url(&st),
    );
    let row = load_ticket_row(&st, tid, user.id, false).await?;
    let mut items = hydrate_ticket_summaries(&st, &[row], false).await?;
    Ok(Json(items.pop().unwrap_or(Value::Null)))
}

async fn impl_get_one(
    st: &AppState,
    user: &UserRow,
    id: i32,
    admin: bool,
) -> Result<Json<Value>, AppError> {
    let row = load_ticket_row(st, id, user.id, admin).await?;
    let mut base = hydrate_ticket_summaries(st, &[row], admin)
        .await?
        .pop()
        .unwrap_or_else(|| json!({}));

    let msgs = st
        .db
        .query_all(
            r#"SELECT m.*, u."username" AS "aUsername", u."name" AS "aName", u."email" AS "aEmail",
                      u."avatarStyle" AS "aAvatarStyle", u."avatarVariant" AS "aAvatarVariant"
               FROM "TicketMessage" m
               INNER JOIN "User" u ON u."id" = m."authorId"
               WHERE m."ticketId" = $1
               ORDER BY m."id" ASC"#,
            db_params![id],
        )
        .await?;
    let atts = st
        .db
        .query_all(
            r#"SELECT "id", "messageId", "fileName", "mimeType", "size", "createdAt"
               FROM "TicketAttachment"
               WHERE "ticketId" = $1
               ORDER BY "id" ASC"#,
            db_params![id],
        )
        .await?;
    let mut att_by_msg: HashMap<i32, Vec<Value>> = HashMap::new();
    for a in atts {
        let mid = a.i32("messageId");
        att_by_msg.entry(mid).or_default().push(json!({
            "id": a.i32("id"),
            "fileName": a.str("fileName"),
            "mimeType": a.str("mimeType"),
            "size": a.i32("size"),
            "createdAt": iso(a.datetime("createdAt")),
        }));
    }

    let messages_json: Vec<Value> = msgs
        .iter()
        .map(|m| {
            let mid = m.i32("id");
            let is_adm = m.bool("isAdmin");
            let hide_staff = !admin && is_adm;
            let author_id = if hide_staff { None } else { Some(m.i32("authorId")) };
            let author_name = if hide_staff {
                t("ticket.support")
            } else {
                m.opt_str("aName")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| m.str("aUsername"))
            };
            let avatar = if hide_staff {
                Value::Null
            } else {
                to_avatar(
                    &m.str("aEmail"),
                    &m.str("aAvatarStyle"),
                    m.i32("aAvatarVariant"),
                )
            };
            json!({
                "id": mid,
                "content": m.str("content"),
                "createdAt": iso(m.datetime("createdAt")),
                "isAdmin": is_adm,
                "author": {
                    "id": author_id,
                    "username": author_name,
                    "role": if is_adm { "ADMIN" } else { "USER" },
                    "avatar": avatar,
                },
                "attachments": att_by_msg.remove(&mid).unwrap_or_default(),
            })
        })
        .collect();

    if let Some(obj) = base.as_object_mut() {
        obj.insert("messages".into(), json!(messages_json));
    }
    Ok(Json(base))
}

async fn impl_reply(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    req: Request,
    admin: bool,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(st, "ticket-reply", &user.id.to_string(), 30, 60).await?;
    let ticket_row = load_ticket_row(st, id, user.id, admin).await?;
    let ticket_subject = ticket_row.str("subject");
    let ticket_user_id = ticket_row.i32("userId");

    let (fields, files) = parse_fields_and_files(st, req).await?;
    let res: Result<String, AppError> = async {
        let obj = fields
            .as_object()
            .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
        let content = obj
            .get("content")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().count() <= 20_000)
            .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?
            .to_string();
        let close_opt = match obj.get("close") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(Value::String(s)) if s == "1" => Some(true),
            Some(Value::String(s)) if s == "0" => Some(false),
            _ => return Err(AppError::bad_request(t("err.badRequest"))),
        };
        if !admin && close_opt.is_some() {
            return Err(AppError::forbidden(t("err.forbidden")));
        }
        let close = admin && close_opt == Some(true);
        let next_status = if close {
            "CLOSED"
        } else if admin {
            "REPLIED"
        } else {
            "OPEN"
        };

        let mut tx = st.db.begin().await?;
        check_posting_tx(&mut tx, user.id, &files, admin).await?;
        let now = Utc::now();
        let closed_at = if close { Some(now) } else { None };
        let updated = tx
            .execute(
                r#"UPDATE "Ticket" SET "status" = $1, "lastReplyAt" = $2, "closedAt" = $3, "updatedAt" = $4
                   WHERE "id" = $5 AND "status" <> 'CLOSED'"#,
                db_params![next_status, now, closed_at, now, id],
            )
            .await?;
        if updated == 0 {
            return Err(AppError::conflict(t("ticket.closed")));
        }
        let mid = tx
            .query_one(
                r#"INSERT INTO "TicketMessage" ("ticketId", "authorId", "isAdmin", "content", "createdAt")
                   VALUES ($1, $2, $3, $4, $5)
                   RETURNING "id""#,
                db_params![id, user.id, admin, content.clone(), now],
            )
            .await?
            .i32("id");
        for f in &files {
            tx.execute(
                r#"INSERT INTO "TicketAttachment" ("ticketId", "messageId", "fileName", "mimeType", "size", "storageKey", "createdAt")
                   VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
                db_params![
                    id,
                    mid,
                    f.file_name.clone(),
                    f.mime_type.clone(),
                    f.size,
                    f.storage_key.clone(),
                    now
                ],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(content)
    }
    .await;

    let content = match res {
        Ok(c) => c,
        Err(e) => {
            cleanup_files(st, &files).await;
            return Err(e);
        }
    };
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "ticket.reply",
        Some(&id.to_string()),
    )
    .await;
    spawn_ticket_notify(
        st.clone(),
        id,
        ticket_subject,
        ticket_user_id,
        content,
        admin,
        ctx.0.panel_url(st),
    );
    Ok(Json(json!({ "ok": true })))
}

async fn impl_patch(
    st: &AppState,
    ctx: &ReqCtx,
    user: &UserRow,
    id: i32,
    body: Value,
    admin: bool,
) -> Result<Json<Value>, AppError> {
    let cur = load_ticket_row(st, id, user.id, admin).await?;
    let obj = body
        .as_object()
        .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
    if obj.is_empty() {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    for k in obj.keys() {
        let allowed = if admin {
            matches!(k.as_str(), "status" | "priority" | "category")
        } else {
            k == "status"
        };
        if !allowed {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let next_status = match obj.get("status") {
        None => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            let ok = if admin {
                TICKET_STATUSES.contains(&s)
            } else {
                matches!(s, "OPEN" | "CLOSED")
            };
            if !ok {
                return Err(AppError::bad_request(t("err.badRequest")));
            }
            Some(s.to_string())
        }
    };
    let next_priority = match obj.get("priority") {
        None => cur.str("priority"),
        Some(v) => {
            let s = v
                .as_str()
                .filter(|x| TICKET_PRIORITIES.contains(x))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            s.to_string()
        }
    };
    let next_category = match obj.get("category") {
        None => cur.str("category"),
        Some(v) => {
            let s = v
                .as_str()
                .filter(|x| TICKET_CATEGORIES.contains(x))
                .ok_or_else(|| AppError::bad_request(t("err.badRequest")))?;
            s.to_string()
        }
    };

    let mut tx = st.db.begin().await?;
    let now = Utc::now();
    if !admin && next_status.as_deref() == Some("OPEN") {
        tx.execute(
            r#"UPDATE "User" SET "updatedAt" = $1 WHERE "id" = $2"#,
            db_params![now, user.id],
        )
        .await?;
        let cur_st = tx
            .query_one(r#"SELECT "status" FROM "Ticket" WHERE "id" = $1"#, db_params![id])
            .await?
            .str("status");
        if cur_st != "CLOSED" {
            return Err(AppError::conflict(t("ticket.notClosed")));
        }
        let open_cnt = tx
            .query_one(
                r#"SELECT COUNT(*) AS "cnt" FROM "Ticket" WHERE "userId" = $1 AND "status" <> 'CLOSED'"#,
                db_params![user.id],
            )
            .await?
            .i64("cnt");
        if open_cnt >= 20 {
            return Err(AppError::conflict(t("ticket.openLimit")));
        }
    }
    let final_status = next_status.clone().unwrap_or_else(|| cur.str("status"));
    let closed_at = match next_status.as_deref() {
        Some("CLOSED") => Some(now),
        Some(_) => None,
        None => cur.opt_datetime("closedAt"),
    };
    tx.execute(
        r#"UPDATE "Ticket" SET "status" = $1, "priority" = $2, "category" = $3, "closedAt" = $4, "updatedAt" = $5 WHERE "id" = $6"#,
        db_params![final_status, next_priority, next_category, closed_at, now, id],
    )
    .await?;
    tx.commit().await?;
    log_activity(
        st,
        Some(&ctx.0.ip),
        Some(user.id),
        "ticket.status",
        Some(&format!("{id} {body}")),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn admin_delete_ticket(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    load_ticket_row(&st, id, admin.id, true).await?;
    let mut tx = st.db.begin().await?;
    tx.execute(
        r#"UPDATE "Ticket" SET "updatedAt" = $1 WHERE "id" = $2"#,
        db_params![Utc::now(), id],
    )
    .await?;
    let keys: Vec<String> = tx
        .query_all(
            r#"SELECT "storageKey" FROM "TicketAttachment" WHERE "ticketId" = $1"#,
            db_params![id],
        )
        .await?
        .into_iter()
        .map(|r| r.str("storageKey"))
        .collect();
    tx.execute(r#"DELETE FROM "Ticket" WHERE "id" = $1"#, db_params![id])
        .await?;
    tx.commit().await?;
    for k in keys {
        if let Err(e) = remove_ticket_file(&st.config.upload_dir, &k).await {
            tracing::warn!("attachment deletion failed for {k}: {}", e.message);
        }
    }
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "ticket.delete",
        Some(&id.to_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DownloadQuery {
    #[serde(default)]
    download: Option<String>,
}

async fn impl_get_attachment(
    st: &AppState,
    user: &UserRow,
    id: i32,
    att_id: i32,
    q: DownloadQuery,
    admin: bool,
) -> Result<Response, AppError> {
    if let Some(ref d) = q.download {
        if d != "1" {
            return Err(AppError::bad_request(t("err.badRequest")));
        }
    }
    let row = if admin {
        st.db
            .query_opt(
                r#"SELECT "fileName", "mimeType", "storageKey" FROM "TicketAttachment" WHERE "id" = $1 AND "ticketId" = $2"#,
                db_params![att_id, id],
            )
            .await?
    } else {
        st.db
            .query_opt(
                r#"SELECT a."fileName", a."mimeType", a."storageKey"
                   FROM "TicketAttachment" a
                   INNER JOIN "Ticket" t ON t."id" = a."ticketId"
                   WHERE a."id" = $1 AND a."ticketId" = $2 AND t."userId" = $3"#,
                db_params![att_id, id, user.id],
            )
            .await?
    }
    .ok_or_else(|| AppError::not_found(t("ticket.fileMissing")))?;

    let file_name = row.str("fileName");
    let mime_type = row.str("mimeType");
    let storage_key = row.str("storageKey");
    let data = read_ticket_file(&st.config.upload_dir, &storage_key).await?;
    let inline = q.download.is_none()
        && matches!(
            mime_type.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        );
    let encoded_name = urlencoding::encode(&file_name);
    let disp = format!(
        "{}; filename=\"attachment\"; filename*=UTF-8''{}",
        if inline { "inline" } else { "attachment" },
        encoded_name
    );
    let mut res = (StatusCode::OK, data).into_response();
    let h = res.headers_mut();
    if let Ok(hv) = HeaderValue::from_str(&mime_type) {
        h.insert(CONTENT_TYPE, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&disp) {
        h.insert(CONTENT_DISPOSITION, hv);
    }
    h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(res)
}

// ───────── User Wrappers ─────────

async fn user_stats(st: State<AppState>, ConsoleUser(u): ConsoleUser) -> Result<Json<Value>, AppError> {
    impl_stats(&st, &u, false).await
}
async fn user_list(st: State<AppState>, ConsoleUser(u): ConsoleUser, Query(q): Query<TicketsQuery>) -> Result<Json<Value>, AppError> {
    impl_list(&st, &u, q, false).await
}
async fn user_get_one(st: State<AppState>, ConsoleUser(u): ConsoleUser, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
    impl_get_one(&st, &u, id, false).await
}
async fn user_reply(st: State<AppState>, ctx: ReqCtx, ConsoleUser(u): ConsoleUser, Path(id): Path<i32>, req: Request) -> Result<Json<Value>, AppError> {
    impl_reply(&st, &ctx, &u, id, req, false).await
}
async fn user_patch(st: State<AppState>, ctx: ReqCtx, ConsoleUser(u): ConsoleUser, Path(id): Path<i32>, Json(b): Json<Value>) -> Result<Json<Value>, AppError> {
    impl_patch(&st, &ctx, &u, id, b, false).await
}
async fn user_att(st: State<AppState>, ConsoleUser(u): ConsoleUser, Path((id, aid)): Path<(i32, i32)>, Query(q): Query<DownloadQuery>) -> Result<Response, AppError> {
    impl_get_attachment(&st, &u, id, aid, q, false).await
}

// ───────── Admin Wrappers ─────────

async fn admin_stats(st: State<AppState>, AdminUser(u): AdminUser) -> Result<Json<Value>, AppError> {
    impl_stats(&st, &u, true).await
}
async fn admin_list(st: State<AppState>, AdminUser(u): AdminUser, Query(q): Query<TicketsQuery>) -> Result<Json<Value>, AppError> {
    impl_list(&st, &u, q, true).await
}
async fn admin_get_one(st: State<AppState>, AdminUser(u): AdminUser, Path(id): Path<i32>) -> Result<Json<Value>, AppError> {
    impl_get_one(&st, &u, id, true).await
}
async fn admin_reply(st: State<AppState>, ctx: ReqCtx, AdminUser(u): AdminUser, Path(id): Path<i32>, req: Request) -> Result<Json<Value>, AppError> {
    impl_reply(&st, &ctx, &u, id, req, true).await
}
async fn admin_patch(st: State<AppState>, ctx: ReqCtx, AdminUser(u): AdminUser, Path(id): Path<i32>, Json(b): Json<Value>) -> Result<Json<Value>, AppError> {
    impl_patch(&st, &ctx, &u, id, b, true).await
}
async fn admin_att(st: State<AppState>, AdminUser(u): AdminUser, Path((id, aid)): Path<(i32, i32)>, Query(q): Query<DownloadQuery>) -> Result<Response, AppError> {
    impl_get_attachment(&st, &u, id, aid, q, true).await
}

pub fn router() -> Router<AppState> {
    let uploads = Router::new()
        .route("/api/tickets", get(user_list).post(user_create_ticket))
        .route("/api/tickets/{id}/messages", post(user_reply))
        .route("/api/admin/tickets/{id}/messages", post(admin_reply))
        .layer(DefaultBodyLimit::max(MULTIPART_BODY_LIMIT));

    Router::new()
        .merge(uploads)
        .route("/api/tickets/stats", get(user_stats))
        .route("/api/tickets/{id}", get(user_get_one).patch(user_patch))
        .route("/api/tickets/{id}/attachments/{att_id}", get(user_att))
        .route("/api/admin/tickets/stats", get(admin_stats))
        .route("/api/admin/tickets", get(admin_list))
        .route(
            "/api/admin/tickets/{id}",
            get(admin_get_one)
                .patch(admin_patch)
                .delete(admin_delete_ticket),
        )
        .route("/api/admin/tickets/{id}/attachments/{att_id}", get(admin_att))
}
