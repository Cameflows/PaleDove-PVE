use anyhow::bail;
use chrono::Utc;

use crate::config::AppConfig;
use crate::crypto::hash_password;
use crate::db::Db;
use crate::db_params;
use crate::shared::{is_valid_email, is_valid_username};

const PLACEHOLDER_PASSWORDS: &[&str] = &[
    "admin123456",
    "replace-with-a-strong-admin-password",
    "change-me-to-a-long-random-string",
];

#[derive(Debug, Clone)]
pub struct AdminInitResult {
    pub created: bool,
    pub username: String,
    pub email: String,
}

/// 仅在数据库中完全没有管理员时创建；已有账号不读取或比较环境变量中的密码。
pub async fn initialize_admin(db: &Db, cfg: &AppConfig) -> anyhow::Result<AdminInitResult> {
    let mut tx = db.begin().await?;
    if !db.is_sqlite() {
        let _ = tx
            .query_opt(
                "SELECT 1 AS locked FROM pg_advisory_xact_lock(1885432933, 1)",
                db_params![],
            )
            .await?;
    }
    if let Some(existing) = tx
        .query_opt(
            r#"SELECT "username", "email" FROM "User" WHERE "role" = 'ADMIN' LIMIT 1"#,
            db_params![],
        )
        .await?
    {
        tx.commit().await?;
        return Ok(AdminInitResult {
            created: false,
            username: existing.str("username"),
            email: existing.str("email"),
        });
    }

    let username = cfg.admin_username.trim().to_ascii_lowercase();
    let email = cfg.admin_email.trim().to_ascii_lowercase();
    if !is_valid_username(&username) || !is_valid_email(&email) {
        bail!("首次初始化管理员时，请设置有效的 ADMIN_USERNAME（3 至 32 位字母、数字或下划线，以字母开头）和 ADMIN_EMAIL。");
    }

    let password = if !cfg.admin_password.is_empty() {
        cfg.admin_password.clone()
    } else if cfg.is_prod {
        String::new()
    } else {
        "admin123456".to_string()
    };

    if cfg.is_prod
        && (password.len() < 12
            || password.len() > 128
            || PLACEHOLDER_PASSWORDS.contains(&password.as_str()))
    {
        bail!("数据库中尚无管理员，请在 .env 设置 12 至 128 个字符的 ADMIN_PASSWORD，不能使用示例占位符。");
    }

    if tx
        .query_opt(
            r#"SELECT "id" FROM "User" WHERE "username" = $1 OR "email" = $2 LIMIT 1"#,
            db_params![username.clone(), email.clone()],
        )
        .await?
        .is_some()
    {
        bail!("ADMIN_USERNAME 或 ADMIN_EMAIL 已被普通用户使用，请为首次初始化的管理员设置其他用户名和邮箱。");
    }

    let pw_hash = hash_password(&password)?;
    let now = Utc::now();
    tx.execute(
        r#"INSERT INTO "User" ("username", "email", "role", "passwordHash", "createdAt", "updatedAt")
           VALUES ($1, $2, 'ADMIN', $3, $4, $5)"#,
        db_params![username.clone(), email.clone(), pw_hash, now, now],
    )
    .await?;
    tx.commit().await?;

    Ok(AdminInitResult {
        created: true,
        username,
        email,
    })
}
