use std::sync::OnceLock;

use axum::extract::{Path, State};
use axum::routing::{get, patch};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::db_params;
use crate::error::AppError;
use crate::i18n::{t, t_vars};
use crate::middleware::{check_rate_limit, log_activity, ConsoleUser, ReqCtx};
use crate::services::models::SshKeyRow;
use crate::shared::iso;
use crate::state::AppState;

const MAX_KEYS: i64 = 20;

pub struct ParsedSshKey {
    pub r#type: String,
    pub public_key: String,
    pub comment: String,
    pub fingerprint: String,
    pub bits: Option<u32>,
}

fn read_wire_string(buf: &[u8], offset: usize) -> Result<(&[u8], usize), ()> {
    if offset + 4 > buf.len() {
        return Err(());
    }
    let len = u32::from_be_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]]) as usize;
    if offset + 4 + len > buf.len() {
        return Err(());
    }
    Ok((&buf[offset + 4..offset + 4 + len], offset + 4 + len))
}

pub fn parse_public_key(line: &str) -> Result<ParsedSshKey, AppError> {
    static TYPE_RE: OnceLock<Regex> = OnceLock::new();
    static B64_RE: OnceLock<Regex> = OnceLock::new();
    let type_re = TYPE_RE.get_or_init(|| {
        Regex::new(r"^(ssh-(rsa|ed25519|dss)|ecdsa-sha2-nistp(256|384|521)|sk-(ssh-ed25519|ecdsa-sha2-nistp256)@openssh\.com)$").unwrap()
    });
    let b64_re = B64_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9+/]+={0,2}$").unwrap());

    let mut parts = line.trim().split_whitespace();
    let key_type = parts.next().unwrap_or("");
    let data = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    if key_type.is_empty() || data.is_empty() || !type_re.is_match(key_type) || !b64_re.is_match(data) {
        return Err(AppError::bad_request(t("v.sshKey")));
    }
    let blob = STANDARD
        .decode(data)
        .map_err(|_| AppError::bad_request(t("v.sshKey")))?;
    let (inner, next) = read_wire_string(&blob, 0).map_err(|_| AppError::bad_request(t("v.sshKey")))?;
    if inner != key_type.as_bytes() {
        return Err(AppError::bad_request(t("v.sshKey")));
    }
    let bits = if key_type == "ssh-rsa" {
        let (_, after_e) = read_wire_string(&blob, next).map_err(|_| AppError::bad_request(t("v.sshKey")))?;
        let (n, _) = read_wire_string(&blob, after_e).map_err(|_| AppError::bad_request(t("v.sshKey")))?;
        let mut i = 0;
        while i < n.len() && n[i] == 0 {
            i += 1;
        }
        if i < n.len() {
            let leading = n[i].leading_zeros();
            Some(((n.len() - i) as u32) * 8 - leading)
        } else {
            Some(0)
        }
    } else {
        None
    };
    let comment = rest.join(" ");
    let public_key = if comment.is_empty() {
        format!("{key_type} {data}")
    } else {
        format!("{key_type} {data} {comment}")
    };
    let digest = Sha256::digest(&blob);
    let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(digest));
    Ok(ParsedSshKey {
        r#type: key_type.to_string(),
        public_key,
        comment,
        fingerprint,
        bits,
    })
}

fn view_key(k: &SshKeyRow) -> Value {
    let bits = parse_public_key(&k.public_key).ok().and_then(|p| p.bits);
    json!({
        "id": k.id,
        "name": k.name,
        "type": k.r#type,
        "bits": bits,
        "fingerprint": k.fingerprint,
        "publicKey": k.public_key,
        "createdAt": iso(k.created_at),
    })
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/ssh-keys", get(list_keys).post(add_key))
        .route("/api/ssh-keys/{id}", patch(rename_key).delete(delete_key))
}

async fn list_keys(
    State(state): State<AppState>,
    ConsoleUser(user): ConsoleUser,
) -> Result<Json<Value>, AppError> {
    let rows = state
        .db
        .query_all(
            r#"SELECT * FROM "SshKey" WHERE "userId" = $1 ORDER BY "id" ASC"#,
            db_params![user.id],
        )
        .await?;
    let items: Vec<Value> = rows.iter().map(|r| view_key(&SshKeyRow::from_row(r))).collect();
    Ok(Json(Value::Array(items)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddKeyBody {
    #[serde(default)]
    name: Option<String>,
    public_key: String,
}

async fn add_key(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Json(body): Json<AddKeyBody>,
) -> Result<Json<Value>, AppError> {
    check_rate_limit(&state, "ssh-key-add", &ctx.ip, 20, 60).await?;
    let pk_raw = body.public_key.trim();
    if pk_raw.is_empty() {
        return Err(AppError::bad_request(t("sshKey.required")));
    }
    if pk_raw.len() > 16_000 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    if let Some(ref n) = body.name {
        if n.trim().chars().count() > 64 {
            return Err(AppError::bad_request(t("v.tooLong")));
        }
    }
    let key = parse_public_key(pk_raw)?;
    let cnt = state
        .db
        .query_one(
            r#"SELECT COUNT(*) AS cnt FROM "SshKey" WHERE "userId" = $1"#,
            db_params![user.id],
        )
        .await?
        .i64("cnt");
    if cnt >= MAX_KEYS {
        let n = MAX_KEYS.to_string();
        return Err(AppError::conflict(t_vars("sshKey.limit", &[("n", &n)])));
    }
    let dup = state
        .db
        .query_opt(
            r#"SELECT "id" FROM "SshKey" WHERE "userId" = $1 AND "fingerprint" = $2"#,
            db_params![user.id, key.fingerprint.clone()],
        )
        .await?
        .is_some();
    if dup {
        return Err(AppError::conflict(t("sshKey.duplicate")));
    }
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            if !key.comment.is_empty() {
                Some(key.comment.chars().take(64).collect())
            } else {
                None
            }
        })
        .unwrap_or_else(|| key.r#type.clone());
    let row = state
        .db
        .query_one(
            r#"INSERT INTO "SshKey" ("userId", "name", "publicKey", "type", "fingerprint", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6)
               RETURNING *"#,
            db_params![
                user.id,
                name.clone(),
                key.public_key,
                key.r#type,
                key.fingerprint.clone(),
                Utc::now()
            ],
        )
        .await?;
    let k = SshKeyRow::from_row(&row);
    log_activity(
        &state,
        Some(&ctx.ip),
        Some(user.id),
        "account.ssh_key_add",
        Some(&format!("{} {}", name, key.fingerprint)),
    )
    .await;
    Ok(Json(view_key(&k)))
}

#[derive(Deserialize)]
struct RenameBody {
    name: String,
}

async fn rename_key(
    State(state): State<AppState>,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
    Json(body): Json<RenameBody>,
) -> Result<Json<Value>, AppError> {
    let name = body.name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request(t("sshKey.nameRequired")));
    }
    if name.chars().count() > 64 {
        return Err(AppError::bad_request(t("v.tooLong")));
    }
    let exists = state
        .db
        .query_opt(
            r#"SELECT "id" FROM "SshKey" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![id, user.id],
        )
        .await?
        .is_some();
    if !exists {
        return Err(AppError::not_found(t("sshKey.notFound")));
    }
    let row = state
        .db
        .query_one(
            r#"UPDATE "SshKey" SET "name" = $1 WHERE "id" = $2 RETURNING *"#,
            db_params![name, id],
        )
        .await?;
    Ok(Json(view_key(&SshKeyRow::from_row(&row))))
}

async fn delete_key(
    State(state): State<AppState>,
    ReqCtx(ctx): ReqCtx,
    ConsoleUser(user): ConsoleUser,
    Path(id): Path<i32>,
) -> Result<Json<Value>, AppError> {
    let row = state
        .db
        .query_opt(
            r#"SELECT * FROM "SshKey" WHERE "id" = $1 AND "userId" = $2"#,
            db_params![id, user.id],
        )
        .await?
        .map(|r| SshKeyRow::from_row(&r))
        .ok_or_else(|| AppError::not_found(t("sshKey.notFound")))?;
    state
        .db
        .execute(r#"DELETE FROM "SshKey" WHERE "id" = $1"#, db_params![row.id])
        .await?;
    log_activity(
        &state,
        Some(&ctx.ip),
        Some(user.id),
        "account.ssh_key_delete",
        Some(&format!("{} {}", row.name, row.fingerprint)),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}
