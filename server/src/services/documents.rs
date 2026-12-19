use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::error::AppError;
use crate::i18n::t;
use crate::services::legal::{default_legal_text, fill_legal, DEFAULT_PRIVACY, DEFAULT_TERMS, LEGAL_KINDS};
use crate::settings::default_setting_json;
use crate::shared::iso;
use crate::state::AppState;

pub const DOCUMENTS_LOCK: &str = "settings:legal";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentCategoryDTO {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentDTO {
    pub id: String,
    pub kind: Option<String>,
    pub slug: String,
    pub title: String,
    pub content: String,
    pub category_id: String,
    #[serde(default)]
    pub order: i32,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub pinned: bool,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentInput {
    pub title: String,
    pub slug: String,
    pub content: String,
    pub category_id: String,
    #[serde(default)]
    pub order: i32,
    #[serde(default = "default_true")]
    pub published: bool,
    #[serde(default)]
    pub pinned: bool,
}

fn default_true() -> bool {
    true
}

fn normalize_content(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

fn parse_categories(legal: &Value) -> Vec<DocumentCategoryDTO> {
    legal
        .get("categories")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

fn parse_custom_docs(legal: &Value) -> Vec<DocumentDTO> {
    legal
        .get("documents")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

pub fn managed_documents(legal: &Value) -> Vec<DocumentDTO> {
    let mut docs = Vec::new();
    for (order, &kind) in LEGAL_KINDS.iter().enumerate() {
        let meta = legal.get("documentMeta").and_then(|m| m.get(kind));
        let title = meta
            .and_then(|m| m.get("title"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| t(&format!("legal.{kind}")));
        let category_id = meta
            .and_then(|m| m.get("categoryId"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("general")
            .to_string();
        let meta_order = meta
            .and_then(|m| m.get("order"))
            .and_then(|v| v.as_i64())
            .map(|n| n as i32)
            .unwrap_or(order as i32);
        let pinned = meta
            .and_then(|m| m.get("pinned"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let raw_content = legal
            .get(kind)
            .and_then(|d| d.get("content"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let updated_at = legal
            .get(kind)
            .and_then(|d| d.get("updatedAt"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        docs.push(DocumentDTO {
            id: kind.to_string(),
            kind: Some(kind.to_string()),
            slug: kind.to_string(),
            title,
            content: if raw_content.is_empty() {
                default_legal_text(kind).to_string()
            } else {
                raw_content.to_string()
            },
            category_id,
            order: meta_order,
            published: true,
            pinned,
            updated_at,
        });
    }
    docs.extend(parse_custom_docs(legal));
    docs.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| a.slug.cmp(&b.slug))
    });
    docs
}

pub async fn admin_documents(state: &AppState) -> Value {
    let legal = state
        .settings
        .get_setting("legal", false)
        .await
        .unwrap_or_else(|_| default_setting_json("legal"));
    let mut cats = parse_categories(&legal);
    cats.sort_by_key(|c| c.order);
    json!({
        "documents": managed_documents(&legal),
        "categories": cats,
        "requireAgree": legal.get("requireAgree").and_then(|v| v.as_bool()).unwrap_or(false),
        "defaults": { "terms": DEFAULT_TERMS, "privacy": DEFAULT_PRIVACY },
    })
}

pub async fn public_documents(state: &AppState) -> Value {
    let legal = state
        .settings
        .get_setting("legal", false)
        .await
        .unwrap_or_else(|_| default_setting_json("legal"));
    let docs: Vec<DocumentDTO> = managed_documents(&legal)
        .into_iter()
        .filter(|d| d.published)
        .collect();
    let mut cats: Vec<DocumentCategoryDTO> = parse_categories(&legal)
        .into_iter()
        .filter(|c| docs.iter().any(|d| d.category_id == c.id))
        .collect();
    cats.sort_by_key(|c| c.order);
    let doc_summaries: Vec<Value> = docs
        .into_iter()
        .map(|d| {
            json!({
                "id": d.id,
                "kind": d.kind,
                "slug": d.slug,
                "title": d.title,
                "categoryId": d.category_id,
                "order": d.order,
                "published": d.published,
                "pinned": d.pinned,
                "updatedAt": d.updated_at,
            })
        })
        .collect();
    json!({
        "documents": doc_summaries,
        "categories": cats,
    })
}

pub async fn public_document(
    state: &AppState,
    slug: &str,
    base_url: &str,
) -> Result<DocumentDTO, AppError> {
    let legal = state
        .settings
        .get_setting("legal", false)
        .await
        .unwrap_or_else(|_| default_setting_json("legal"));
    let site = state.settings.site().await;
    let mut doc = managed_documents(&legal)
        .into_iter()
        .find(|d| d.slug == slug && d.published)
        .ok_or_else(|| AppError::not_found(t("documents.notFound")))?;
    doc.content = fill_legal(&doc.content, &site.site_name, base_url);
    Ok(doc)
}

pub async fn save_document(
    state: &AppState,
    id: Option<&str>,
    input: DocumentInput,
) -> Result<(DocumentDTO, bool), AppError> {
    state
        .kv
        .with_app_lock(DOCUMENTS_LOCK, 15_000, || async {
            let legal = state
                .settings
                .get_setting("legal", true)
                .await
                .map_err(AppError::internal)?;
            let docs = managed_documents(&legal);
            let current = id.and_then(|i| docs.iter().find(|d| d.id == i)).cloned();
            if id.is_some() && current.is_none() {
                return Err(AppError::not_found(t("documents.notFound")));
            }
            if docs
                .iter()
                .any(|d| d.slug == input.slug && id.is_none_or(|i| d.id != i))
            {
                return Err(AppError::conflict(t("documents.slugTaken")));
            }
            let cats = parse_categories(&legal);
            if !cats.iter().any(|c| c.id == input.category_id) {
                return Err(AppError::bad_request(t("documents.categoryMissing")));
            }
            let custom_docs = parse_custom_docs(&legal);
            if current.is_none() && custom_docs.len() >= 200 {
                return Err(AppError::bad_request(t("documents.limit")));
            }
            if let Some(ref cur) = current {
                if let Some(ref kind) = cur.kind {
                    if input.slug != *kind || !input.published {
                        return Err(AppError::bad_request(t("documents.builtinProtected")));
                    }
                }
            }
            let content = normalize_content(&input.content);
            if content.is_empty() {
                return Err(AppError::bad_request(t("documents.contentRequired")));
            }
            let content_changed = current
                .as_ref()
                .is_none_or(|c| normalize_content(&c.content) != content);
            let newly_published = current
                .as_ref()
                .is_some_and(|c| !c.published && input.published);
            let changed = content_changed || newly_published;
            let title_changed = current.as_ref().is_none_or(|c| c.title != input.title);
            let updated_at = if changed || title_changed {
                Some(iso(Utc::now()))
            } else {
                current.as_ref().and_then(|c| c.updated_at.clone())
            };
            let doc = DocumentDTO {
                id: current
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_else(|| Uuid::new_v4().to_string()),
                kind: current.as_ref().and_then(|c| c.kind.clone()),
                slug: input.slug,
                title: input.title,
                content: content.clone(),
                category_id: input.category_id,
                order: input.order,
                published: input.published,
                pinned: input.pinned,
                updated_at: updated_at.clone(),
            };
            if let Some(ref kind) = doc.kind {
                let stored_content = if content == default_legal_text(kind).trim() {
                    ""
                } else {
                    content.as_str()
                };
                let mut meta = legal
                    .get("documentMeta")
                    .and_then(|v| v.as_object())
                    .cloned()
                    .unwrap_or_default();
                meta.insert(
                    kind.clone(),
                    json!({
                        "title": doc.title,
                        "categoryId": doc.category_id,
                        "order": doc.order,
                        "pinned": doc.pinned,
                    }),
                );
                let mut patch = serde_json::Map::new();
                patch.insert(
                    kind.clone(),
                    json!({ "content": stored_content, "updatedAt": updated_at.unwrap_or_default() }),
                );
                patch.insert("documentMeta".to_string(), Value::Object(meta));
                state
                    .settings
                    .set_setting("legal", Value::Object(patch))
                    .await
                    .map_err(AppError::internal)?;
            } else {
                let next_docs: Vec<DocumentDTO> = if current.is_some() {
                    custom_docs
                        .into_iter()
                        .map(|item| if item.id == doc.id { doc.clone() } else { item })
                        .collect()
                } else {
                    let mut v = custom_docs;
                    v.push(doc.clone());
                    v
                };
                state
                    .settings
                    .set_setting("legal", json!({ "documents": next_docs }))
                    .await
                    .map_err(AppError::internal)?;
            }
            Ok((doc, changed))
        })
        .await
}

pub async fn delete_document(state: &AppState, id: &str) -> Result<DocumentDTO, AppError> {
    state
        .kv
        .with_app_lock(DOCUMENTS_LOCK, 15_000, || async {
            let legal = state
                .settings
                .get_setting("legal", true)
                .await
                .map_err(AppError::internal)?;
            let doc = managed_documents(&legal)
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(|| AppError::not_found(t("documents.notFound")))?;
            if doc.kind.is_some() {
                return Err(AppError::bad_request(t("documents.builtinProtected")));
            }
            let next_docs: Vec<DocumentDTO> = parse_custom_docs(&legal)
                .into_iter()
                .filter(|d| d.id != id)
                .collect();
            state
                .settings
                .set_setting("legal", json!({ "documents": next_docs }))
                .await
                .map_err(AppError::internal)?;
            Ok(doc)
        })
        .await
}

pub async fn save_document_category(
    state: &AppState,
    id: Option<&str>,
    name: String,
    order: i32,
) -> Result<DocumentCategoryDTO, AppError> {
    state
        .kv
        .with_app_lock(DOCUMENTS_LOCK, 15_000, || async {
            let legal = state
                .settings
                .get_setting("legal", true)
                .await
                .map_err(AppError::internal)?;
            let cats = parse_categories(&legal);
            if let Some(cid) = id {
                if !cats.iter().any(|c| c.id == cid) {
                    return Err(AppError::not_found(t("documents.categoryMissing")));
                }
            }
            let lower = name.to_lowercase();
            if cats
                .iter()
                .any(|c| id.is_none_or(|cid| c.id != cid) && c.name.to_lowercase() == lower)
            {
                return Err(AppError::conflict(t("documents.categoryTaken")));
            }
            if id.is_none() && cats.len() >= 50 {
                return Err(AppError::bad_request(t("documents.categoryLimit")));
            }
            let cat = DocumentCategoryDTO {
                id: id.map(ToString::to_string).unwrap_or_else(|| Uuid::new_v4().to_string()),
                name,
                order,
            };
            let next: Vec<DocumentCategoryDTO> = if id.is_some() {
                cats.into_iter()
                    .map(|c| if c.id == cat.id { cat.clone() } else { c })
                    .collect()
            } else {
                let mut v = cats;
                v.push(cat.clone());
                v
            };
            state
                .settings
                .set_setting("legal", json!({ "categories": next }))
                .await
                .map_err(AppError::internal)?;
            Ok(cat)
        })
        .await
}

pub async fn delete_document_category(state: &AppState, id: &str) -> Result<(), AppError> {
    state
        .kv
        .with_app_lock(DOCUMENTS_LOCK, 15_000, || async {
            let legal = state
                .settings
                .get_setting("legal", true)
                .await
                .map_err(AppError::internal)?;
            let cats = parse_categories(&legal);
            if !cats.iter().any(|c| c.id == id) {
                return Err(AppError::not_found(t("documents.categoryMissing")));
            }
            if id == "general" {
                return Err(AppError::bad_request(t("documents.defaultCategoryProtected")));
            }
            if managed_documents(&legal).iter().any(|d| d.category_id == id) {
                return Err(AppError::bad_request(t("documents.categoryInUse")));
            }
            let next: Vec<DocumentCategoryDTO> =
                cats.into_iter().filter(|c| c.id != id).collect();
            state
                .settings
                .set_setting("legal", json!({ "categories": next }))
                .await
                .map_err(AppError::internal)?;
            Ok(())
        })
        .await
}
