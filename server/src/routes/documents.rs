use std::sync::OnceLock;

use axum::extract::{Path, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{log_activity, AdminUser, ReqCtx};
use crate::services::announcements::email_announcement;
use crate::services::documents::{
    admin_documents, delete_document, delete_document_category, public_document, public_documents,
    save_document, save_document_category, DocumentInput, DOCUMENTS_LOCK,
};
use crate::services::legal::LEGAL_MAX_LENGTH;
use crate::state::AppState;

fn valid_slug(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    !s.is_empty()
        && s.len() <= 80
        && RE
            .get_or_init(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").unwrap())
            .is_match(s)
}

// ───────── Public ─────────

async fn get_public_documents(State(st): State<AppState>) -> Json<Value> {
    Json(public_documents(&st).await)
}

async fn get_public_document(
    State(st): State<AppState>,
    ctx: ReqCtx,
    Path(slug): Path<String>,
) -> Result<Json<Value>, AppError> {
    let trimmed = slug.trim();
    if !valid_slug(trimmed) {
        return Err(AppError::bad_request(t("documents.invalidSlug")));
    }
    let doc = public_document(&st, trimmed, &ctx.0.panel_url(&st)).await?;
    Ok(Json(json!(doc)))
}

// ───────── Admin ─────────

async fn admin_get_documents(
    State(st): State<AppState>,
    AdminUser(_): AdminUser,
) -> Json<Value> {
    Json(admin_documents(&st).await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegalSettingsBody {
    require_agree: bool,
}

async fn admin_patch_settings(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<LegalSettingsBody>,
) -> Result<Json<Value>, AppError> {
    let patch_val = json!({ "requireAgree": body.require_agree });
    st.kv
        .with_app_lock(DOCUMENTS_LOCK, 15_000, || async {
            let _ = st.settings.get_setting("legal", true).await;
            st.settings
                .set_setting("legal", patch_val.clone())
                .await
                .map_err(AppError::internal)?;
            Ok(())
        })
        .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.legal",
        Some(&patch_val.to_string()),
    )
    .await;
    Ok(Json(admin_documents(&st).await))
}

#[derive(Deserialize)]
struct CategoryBody {
    name: String,
    order: i32,
}

fn validate_cat(body: &CategoryBody) -> Result<String, AppError> {
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 60 || !(-10_000..=10_000).contains(&body.order) {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    Ok(name)
}

async fn admin_post_category(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<CategoryBody>,
) -> Result<Json<Value>, AppError> {
    let name = validate_cat(&body)?;
    let cat = save_document_category(&st, None, name, body.order).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.legal",
        Some(&json!({ "action": "category.create", "title": cat.name }).to_string()),
    )
    .await;
    Ok(Json(json!(cat)))
}

async fn admin_patch_category(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    Json(body): Json<CategoryBody>,
) -> Result<Json<Value>, AppError> {
    if id.is_empty() || id.len() > 80 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let name = validate_cat(&body)?;
    let cat = save_document_category(&st, Some(&id), name, body.order).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.legal",
        Some(&json!({ "action": "category.update", "title": cat.name }).to_string()),
    )
    .await;
    Ok(Json(json!(cat)))
}

async fn admin_delete_category(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    if id.is_empty() || id.len() > 80 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    delete_document_category(&st, &id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.legal",
        Some(&json!({ "action": "category.delete", "id": id }).to_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocBody {
    title: String,
    slug: String,
    content: String,
    category_id: String,
    order: i32,
    published: bool,
    pinned: bool,
    #[serde(default)]
    announce: bool,
    #[serde(default)]
    announce_email: bool,
}

async fn upsert_doc(
    st: AppState,
    ctx: ReqCtx,
    admin_id: i32,
    id: Option<String>,
    body: DocBody,
) -> Result<Json<Value>, AppError> {
    let title = body.title.trim().to_string();
    let slug = body.slug.trim().to_string();
    if title.is_empty()
        || title.chars().count() > 120
        || body.content.chars().count() > LEGAL_MAX_LENGTH
        || body.category_id.is_empty()
        || body.category_id.len() > 80
        || !(-10_000..=10_000).contains(&body.order)
    {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    if !valid_slug(&slug) {
        return Err(AppError::bad_request(t("documents.invalidSlug")));
    }
    let is_create = id.is_none();
    let (doc, changed) = save_document(
        &st,
        id.as_deref(),
        DocumentInput {
            title,
            slug,
            content: body.content,
            category_id: body.category_id,
            order: body.order,
            published: body.published,
            pinned: body.pinned,
        },
    )
    .await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin_id),
        "admin.legal",
        Some(
            &json!({
                "action": if is_create { "document.create" } else { "document.update" },
                "id": doc.id,
                "title": doc.title,
            })
            .to_string(),
        ),
    )
    .await;
    if body.announce && changed && doc.published {
        let base = ctx.0.panel_url(&st);
        let url = match doc.kind.as_deref() {
            Some(k) => format!("{base}/{k}"),
            None => format!("{base}/help/{}", doc.slug),
        };
        let a_title = t_vars("legal.announcementTitle", &[("what", &doc.title)]);
        let a_body = t_vars(
            "legal.announcementBody",
            &[("what", &doc.title), ("links", &format!("{}：{url}", doc.title))],
        );
        let now = Utc::now();
        st.db
            .execute(
                r#"INSERT INTO "Announcement" ("title", "content", "pinned", "published", "level", "createdAt", "updatedAt")
                   VALUES ($1, $2, false, true, 'INFO', $3, $4)"#,
                db_params![a_title.clone(), a_body.clone(), now, now],
            )
            .await?;
        log_activity(
            &st,
            Some(&ctx.0.ip),
            Some(admin_id),
            "admin.announcement_create",
            Some(&a_title),
        )
        .await;
        if body.announce_email {
            let st2 = st.clone();
            tokio::spawn(async move {
                email_announcement(&st2, &a_title, &a_body, &base).await;
            });
        }
    }
    Ok(Json(json!(doc)))
}

async fn admin_post_doc(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Json(body): Json<DocBody>,
) -> Result<Json<Value>, AppError> {
    upsert_doc(st, ctx, admin.id, None, body).await
}

async fn admin_patch_doc(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
    Json(body): Json<DocBody>,
) -> Result<Json<Value>, AppError> {
    if id.is_empty() || id.len() > 80 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    upsert_doc(st, ctx, admin.id, Some(id), body).await
}

async fn admin_delete_doc(
    State(st): State<AppState>,
    ctx: ReqCtx,
    AdminUser(admin): AdminUser,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    if id.is_empty() || id.len() > 80 {
        return Err(AppError::bad_request(t("err.badRequest")));
    }
    let doc = delete_document(&st, &id).await?;
    log_activity(
        &st,
        Some(&ctx.0.ip),
        Some(admin.id),
        "admin.legal",
        Some(&json!({ "action": "document.delete", "id": doc.id, "title": doc.title }).to_string()),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/public/documents", get(get_public_documents))
        .route("/api/public/documents/{slug}", get(get_public_document))
        .route(
            "/api/admin/documents",
            get(admin_get_documents).post(admin_post_doc),
        )
        .route("/api/admin/documents/settings", patch(admin_patch_settings))
        .route("/api/admin/documents/categories", post(admin_post_category))
        .route(
            "/api/admin/documents/categories/{id}",
            patch(admin_patch_category).delete(admin_delete_category),
        )
        .route(
            "/api/admin/documents/{id}",
            patch(admin_patch_doc).delete(admin_delete_doc),
        )
}
