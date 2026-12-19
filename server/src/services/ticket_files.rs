use std::path::{Path, PathBuf};

use chrono::Utc;
use tokio::fs;

use crate::crypto::random_token;
use crate::error::AppError;
use crate::i18n::t;
use crate::shared::TICKET_MAX_FILE_BYTES;

pub fn ticket_file_mime(file_name: &str) -> Option<&'static str> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| format!(".{}", s.to_ascii_lowercase()));
    match ext.as_deref() {
        Some(".png") => Some("image/png"),
        Some(".jpg" | ".jpeg") => Some("image/jpeg"),
        Some(".gif") => Some("image/gif"),
        Some(".webp") => Some("image/webp"),
        Some(".txt" | ".log" | ".out" | ".toml" | ".ini" | ".conf" | ".cfg" | ".env"
            | ".properties" | ".sh") => Some("text/plain"),
        Some(".json") => Some("application/json"),
        Some(".yaml" | ".yml") => Some("text/yaml"),
        Some(".xml") => Some("application/xml"),
        Some(".md") => Some("text/markdown"),
        Some(".csv") => Some("text/csv"),
        Some(".pdf") => Some("application/pdf"),
        Some(".ofd") => Some("application/ofd"),
        _ => {
            if file_name.to_ascii_lowercase().ends_with("dockerfile") {
                Some("text/plain")
            } else {
                None
            }
        }
    }
}

fn resolve_key(root: &Path, key: &str) -> Result<PathBuf, AppError> {
    if key.is_empty()
        || key.contains('\0')
        || key.starts_with('/')
        || key.starts_with('\\')
        || key.contains("..")
    {
        return Err(AppError::internal("Invalid attachment storage key"));
    }
    let full = root.join(key);
    if !full.starts_with(root) {
        return Err(AppError::internal("Invalid attachment storage key"));
    }
    Ok(full)
}

pub async fn remove_ticket_file(root: &Path, key: &str) -> Result<(), AppError> {
    let path = resolve_key(root, key)?;
    match fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::internal(e)),
    }
}

pub struct SavedTicketFile {
    pub file_name: String,
    pub mime_type: String,
    pub storage_key: String,
    pub size: i32,
}

pub async fn save_ticket_file(
    root: &Path,
    file_name: &str,
    data: &[u8],
) -> Result<SavedTicketFile, AppError> {
    let mime_type = ticket_file_mime(file_name)
        .ok_or_else(|| AppError::bad_request(t("ticket.fileType")))?;
    if data.is_empty() {
        return Err(AppError::bad_request(t("ticket.invalidForm")));
    }
    if data.len() > TICKET_MAX_FILE_BYTES {
        return Err(AppError::bad_request(t("ticket.fileSize")));
    }
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| format!(".{}", s.to_ascii_lowercase()))
        .unwrap_or_else(|| ".txt".to_string());
    let ym = Utc::now().format("%Y-%m");
    let storage_key = format!("tickets/{ym}/{}{ext}", random_token(24));
    let path = resolve_key(root, &storage_key)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .await
            .map_err(AppError::internal)?;
    }
    if let Err(e) = fs::write(&path, data).await {
        let _ = remove_ticket_file(root, &storage_key).await;
        return Err(AppError::internal(e));
    }
    Ok(SavedTicketFile {
        file_name: file_name.to_string(),
        mime_type: mime_type.to_string(),
        storage_key,
        size: data.len() as i32,
    })
}

pub async fn read_ticket_file(root: &Path, key: &str) -> Result<Vec<u8>, AppError> {
    let path = resolve_key(root, key)?;
    fs::read(&path)
        .await
        .map_err(|_| AppError::not_found(t("ticket.fileMissing")))
}
