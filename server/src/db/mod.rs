use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::postgres::{PgArgumentBuffer, PgArguments, PgPoolOptions, PgRow, PgTypeInfo};
use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow};
use sqlx::{Arguments, Column, PgPool, Postgres, Row, Sqlite, SqlitePool, Transaction, ValueRef};

use crate::config::AppConfig;

#[derive(Debug, Clone)]
pub enum Param {
    Null,
    NullBool,
    NullInt,
    NullBigInt,
    NullFloat,
    NullDecimal,
    NullDateTime,
    NullJson,
    NullBytes,
    Bool(bool),
    Int(i32),
    BigInt(i64),
    Float(f64),
    Decimal(Decimal),
    Text(String),
    DateTime(DateTime<Utc>),
    Json(Value),
    Bytes(Vec<u8>),
}

impl From<bool> for Param {
    fn from(v: bool) -> Self { Self::Bool(v) }
}
impl From<Option<bool>> for Param {
    fn from(v: Option<bool>) -> Self { v.map_or(Self::NullBool, Self::Bool) }
}
impl From<i32> for Param {
    fn from(v: i32) -> Self { Self::Int(v) }
}
impl From<Option<i32>> for Param {
    fn from(v: Option<i32>) -> Self { v.map_or(Self::NullInt, Self::Int) }
}
impl From<i64> for Param {
    fn from(v: i64) -> Self { Self::BigInt(v) }
}
impl From<Option<i64>> for Param {
    fn from(v: Option<i64>) -> Self { v.map_or(Self::NullBigInt, Self::BigInt) }
}
impl From<usize> for Param {
    fn from(v: usize) -> Self { Self::BigInt(v as i64) }
}
impl From<f64> for Param {
    fn from(v: f64) -> Self { Self::Float(v) }
}
impl From<Option<f64>> for Param {
    fn from(v: Option<f64>) -> Self { v.map_or(Self::NullFloat, Self::Float) }
}
impl From<Decimal> for Param {
    fn from(v: Decimal) -> Self { Self::Decimal(v) }
}
impl From<Option<Decimal>> for Param {
    fn from(v: Option<Decimal>) -> Self { v.map_or(Self::NullDecimal, Self::Decimal) }
}
impl From<String> for Param {
    fn from(v: String) -> Self { Self::Text(v) }
}
impl From<Option<String>> for Param {
    fn from(v: Option<String>) -> Self { v.map_or(Self::Null, Self::Text) }
}
impl From<&str> for Param {
    fn from(v: &str) -> Self { Self::Text(v.to_string()) }
}
impl From<Option<&str>> for Param {
    fn from(v: Option<&str>) -> Self { v.map_or(Self::Null, |s| Self::Text(s.to_string())) }
}
impl From<&String> for Param {
    fn from(v: &String) -> Self { Self::Text(v.clone()) }
}
impl From<Option<&String>> for Param {
    fn from(v: Option<&String>) -> Self { v.map_or(Self::Null, |s| Self::Text(s.clone())) }
}
impl From<DateTime<Utc>> for Param {
    fn from(v: DateTime<Utc>) -> Self { Self::DateTime(v) }
}
impl From<Option<DateTime<Utc>>> for Param {
    fn from(v: Option<DateTime<Utc>>) -> Self { v.map_or(Self::NullDateTime, Self::DateTime) }
}
impl From<Value> for Param {
    fn from(v: Value) -> Self { Self::Json(v) }
}
impl From<Option<Value>> for Param {
    fn from(v: Option<Value>) -> Self { v.map_or(Self::NullJson, Self::Json) }
}
impl From<Vec<u8>> for Param {
    fn from(v: Vec<u8>) -> Self { Self::Bytes(v) }
}
impl From<Option<Vec<u8>>> for Param {
    fn from(v: Option<Vec<u8>>) -> Self { v.map_or(Self::NullBytes, Self::Bytes) }
}

#[macro_export]
macro_rules! db_params {
    () => { Vec::<$crate::db::Param>::new() };
    ($($x:expr),+ $(,)?) => { vec![$($crate::db::Param::from($x)),+] };
}

/// Wrapper binding text/NULL with PG UNKNOWN OID (0) so PostgreSQL can
/// infer and coerce values into both TEXT/VARCHAR and custom ENUM columns
/// (such as Prisma-created `"Role"`, `"InstanceStatus"`, `"InvoiceType"`, etc.).
struct PgUnknownText<'a>(&'a str);

impl<'a> sqlx::Type<Postgres> for PgUnknownText<'a> {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(sqlx::postgres::types::Oid(0))
    }
}

impl<'a> sqlx::Encode<'a, Postgres> for PgUnknownText<'a> {
    fn encode_by_ref(
        &self,
        buf: &mut PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <&str as sqlx::Encode<'_, Postgres>>::encode_by_ref(&self.0, buf)
    }
}

fn bind_pg(params: &[Param]) -> PgArguments {
    let mut args = PgArguments::default();
    for p in params {
        match p {
            Param::Null => { let _ = args.add(None::<PgUnknownText<'_>>); }
            Param::NullBool => { let _ = args.add(None::<bool>); }
            Param::NullInt => { let _ = args.add(None::<i32>); }
            Param::NullBigInt => { let _ = args.add(None::<i64>); }
            Param::NullFloat => { let _ = args.add(None::<f64>); }
            Param::NullDecimal => { let _ = args.add(None::<Decimal>); }
            Param::NullDateTime => { let _ = args.add(None::<DateTime<Utc>>); }
            Param::NullJson => { let _ = args.add(None::<sqlx::types::Json<Value>>); }
            Param::NullBytes => { let _ = args.add(None::<Vec<u8>>); }
            Param::Bool(v) => { let _ = args.add(*v); }
            Param::Int(v) => { let _ = args.add(*v); }
            Param::BigInt(v) => { let _ = args.add(*v); }
            Param::Float(v) => { let _ = args.add(*v); }
            Param::Decimal(v) => { let _ = args.add(*v); }
            Param::Text(v) => { let _ = args.add(PgUnknownText(v.as_str())); }
            Param::DateTime(v) => { let _ = args.add(*v); }
            Param::Json(v) => { let _ = args.add(sqlx::types::Json(v.clone())); }
            Param::Bytes(v) => { let _ = args.add(v.as_slice()); }
        }
    }
    args
}

fn bind_sqlite(params: &[Param]) -> SqliteArguments<'static> {
    let mut args = SqliteArguments::default();
    for p in params {
        match p {
            Param::Null
            | Param::NullBool
            | Param::NullInt
            | Param::NullBigInt
            | Param::NullFloat
            | Param::NullDecimal
            | Param::NullDateTime
            | Param::NullJson
            | Param::NullBytes => {
                let _ = args.add(None::<String>);
            }
            Param::Bool(v) => { let _ = args.add(if *v { 1i64 } else { 0i64 }); }
            Param::Int(v) => { let _ = args.add(*v as i64); }
            Param::BigInt(v) => { let _ = args.add(*v); }
            Param::Float(v) => { let _ = args.add(*v); }
            Param::Decimal(v) => { let _ = args.add(v.to_string()); }
            Param::Text(v) => { let _ = args.add(v.clone()); }
            Param::DateTime(v) => {
                // 与 Prisma SQLite 格式保持一致：RFC3339 毫秒 UTC
                let _ = args.add(v.to_rfc3339_opts(chrono::SecondsFormat::Millis, false));
            }
            Param::Json(v) => { let _ = args.add(v.to_string()); }
            Param::Bytes(v) => { let _ = args.add(v.clone()); }
        }
    }
    args
}

/// 将 PostgreSQL 风格的 `$1, $2` 占位符转换为 SQLite 的 `?1, ?2`（忽略单引号字符串内）
pub fn adapt_sql_for_sqlite(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut in_single_quote = false;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'\'' {
            in_single_quote = !in_single_quote;
            out.push('\'');
            i += 1;
            continue;
        }
        if !in_single_quote && ch == b'$' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            out.push('?');
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                out.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }
        // 处理 UTF-8 多字节字符
        let s = &sql[i..];
        let c = s.chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

pub enum DbRow {
    Pg(PgRow),
    Sqlite(SqliteRow),
}

impl DbRow {
    pub fn has_col(&self, col: &str) -> bool {
        match self {
            Self::Pg(r) => r.columns().iter().any(|c| c.name() == col),
            Self::Sqlite(r) => r.columns().iter().any(|c| c.name() == col),
        }
    }

    pub fn is_null(&self, col: &str) -> bool {
        match self {
            Self::Pg(r) => r.try_get_raw(col).map(|v| v.is_null()).unwrap_or(true),
            Self::Sqlite(r) => r.try_get_raw(col).map(|v| v.is_null()).unwrap_or(true),
        }
    }

    pub fn i32(&self, col: &str) -> i32 {
        self.opt_i32(col).unwrap_or(0)
    }

    pub fn opt_i32(&self, col: &str) -> Option<i32> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<i32, _>(col)
                .ok()
                .or_else(|| r.try_get::<i64, _>(col).ok().map(|v| v as i32))
                .or_else(|| r.try_get::<i16, _>(col).ok().map(|v| v as i32)),
            Self::Sqlite(r) => r
                .try_get::<i32, _>(col)
                .ok()
                .or_else(|| r.try_get::<i64, _>(col).ok().map(|v| v as i32)),
        }
    }

    pub fn i64(&self, col: &str) -> i64 {
        self.opt_i64(col).unwrap_or(0)
    }

    pub fn opt_i64(&self, col: &str) -> Option<i64> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<i64, _>(col)
                .ok()
                .or_else(|| r.try_get::<i32, _>(col).ok().map(|v| v as i64))
                .or_else(|| {
                    r.try_get::<Decimal, _>(col)
                        .ok()
                        .and_then(|d| d.trunc().to_string().parse::<i64>().ok())
                }),
            Self::Sqlite(r) => r
                .try_get::<i64, _>(col)
                .ok()
                .or_else(|| r.try_get::<i32, _>(col).ok().map(|v| v as i64)),
        }
    }

    pub fn f64(&self, col: &str) -> f64 {
        self.opt_f64(col).unwrap_or(0.0)
    }

    pub fn opt_f64(&self, col: &str) -> Option<f64> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<f64, _>(col)
                .ok()
                .or_else(|| r.try_get::<Decimal, _>(col).ok().and_then(|d| d.to_string().parse().ok()))
                .or_else(|| r.try_get::<i64, _>(col).ok().map(|v| v as f64)),
            Self::Sqlite(r) => r
                .try_get::<f64, _>(col)
                .ok()
                .or_else(|| r.try_get::<i64, _>(col).ok().map(|v| v as f64))
                .or_else(|| r.try_get::<String, _>(col).ok().and_then(|s| s.parse().ok())),
        }
    }

    pub fn str(&self, col: &str) -> String {
        self.string(col)
    }

    pub fn opt_str(&self, col: &str) -> Option<String> {
        self.opt_string(col)
    }

    pub fn bool(&self, col: &str) -> bool {
        self.opt_bool(col).unwrap_or(false)
    }

    pub fn opt_bool(&self, col: &str) -> Option<bool> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<bool, _>(col)
                .ok()
                .or_else(|| r.try_get::<i32, _>(col).ok().map(|v| v != 0)),
            Self::Sqlite(r) => r
                .try_get::<bool, _>(col)
                .ok()
                .or_else(|| r.try_get::<i64, _>(col).ok().map(|v| v != 0)),
        }
    }

    pub fn string(&self, col: &str) -> String {
        self.opt_string(col).unwrap_or_default()
    }

    pub fn opt_string(&self, col: &str) -> Option<String> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r.try_get::<String, _>(col).ok().or_else(|| {
                r.try_get_raw(col)
                    .ok()
                    .filter(|v| !v.is_null())
                    .and_then(|v| v.as_str().ok().map(str::to_string))
            }),
            Self::Sqlite(r) => r.try_get::<String, _>(col).ok(),
        }
    }

    pub fn decimal(&self, col: &str) -> Decimal {
        self.opt_decimal(col).unwrap_or(Decimal::ZERO)
    }

    pub fn opt_decimal(&self, col: &str) -> Option<Decimal> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<Decimal, _>(col)
                .ok()
                .or_else(|| r.try_get::<f64, _>(col).ok().and_then(|f| Decimal::from_str(&format!("{f}")).ok()))
                .or_else(|| r.try_get::<String, _>(col).ok().and_then(|s| Decimal::from_str(s.trim()).ok())),
            Self::Sqlite(r) => {
                if let Ok(s) = r.try_get::<String, _>(col) {
                    if let Ok(d) = Decimal::from_str(s.trim()) {
                        return Some(d);
                    }
                }
                if let Ok(f) = r.try_get::<f64, _>(col) {
                    if let Ok(d) = Decimal::from_str(&format!("{f:.6}")) {
                        return Some(d.normalize());
                    }
                }
                if let Ok(i) = r.try_get::<i64, _>(col) {
                    return Some(Decimal::from(i));
                }
                None
            }
        }
    }

    pub fn datetime(&self, col: &str) -> DateTime<Utc> {
        self.opt_datetime(col).unwrap_or_else(Utc::now)
    }

    pub fn opt_datetime(&self, col: &str) -> Option<DateTime<Utc>> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<DateTime<Utc>, _>(col)
                .ok()
                .or_else(|| r.try_get::<NaiveDateTime, _>(col).ok().map(|dt| Utc.from_utc_datetime(&dt)))
                .or_else(|| {
                    r.try_get::<NaiveDate, _>(col)
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|dt| Utc.from_utc_datetime(&dt))
                }),
            Self::Sqlite(r) => {
                if let Ok(s) = r.try_get::<String, _>(col) {
                    return parse_flexible_datetime(&s);
                }
                if let Ok(ms) = r.try_get::<i64, _>(col) {
                    return DateTime::from_timestamp_millis(ms);
                }
                if let Ok(dt) = r.try_get::<DateTime<Utc>, _>(col) {
                    return Some(dt);
                }
                None
            }
        }
    }

    pub fn json(&self, col: &str) -> Value {
        self.opt_json(col).unwrap_or(Value::Null)
    }

    pub fn opt_json(&self, col: &str) -> Option<Value> {
        if self.is_null(col) {
            return None;
        }
        match self {
            Self::Pg(r) => r
                .try_get::<sqlx::types::Json<Value>, _>(col)
                .ok()
                .map(|j| j.0)
                .or_else(|| r.try_get::<String, _>(col).ok().and_then(|s| serde_json::from_str(&s).ok())),
            Self::Sqlite(r) => r
                .try_get::<String, _>(col)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok()),
        }
    }
}

pub fn parse_flexible_datetime(s: &str) -> Option<DateTime<Utc>> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(Utc.from_utc_datetime(&ndt));
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S") {
        return Some(Utc.from_utc_datetime(&ndt));
    }
    if let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0).map(|dt| Utc.from_utc_datetime(&dt));
    }
    if let Ok(ms) = trimmed.parse::<i64>() {
        return DateTime::from_timestamp_millis(ms);
    }
    None
}

#[derive(Clone)]
pub enum Db {
    Pg(PgPool),
    Sqlite(SqlitePool),
}

impl Db {
    pub async fn connect(cfg: &AppConfig) -> anyhow::Result<Self> {
        if cfg.is_sqlite() {
            let opts = if let Some(path) = cfg.sqlite_path() {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
                    .foreign_keys(true)
                    .busy_timeout(std::time::Duration::from_secs(5))
            } else {
                SqliteConnectOptions::from_str("sqlite::memory:")?
                    .foreign_keys(true)
            };
            let pool = SqlitePoolOptions::new()
                .max_connections(if cfg.sqlite_path().is_none() { 1 } else { 8 })
                .connect_with(opts)
                .await?;
            Ok(Self::Sqlite(pool))
        } else {
            let pool = PgPoolOptions::new()
                .max_connections(20)
                .connect(&cfg.database_url)
                .await?;
            Ok(Self::Pg(pool))
        }
    }

    pub async fn connect_sqlite_memory() -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await?;
        let db = Self::Sqlite(pool);
        db.init_sqlite_schema().await?;
        Ok(db)
    }

    pub fn is_sqlite(&self) -> bool {
        matches!(self, Self::Sqlite(_))
    }

    pub async fn ping(&self) -> anyhow::Result<()> {
        match self {
            Self::Pg(pool) => {
                sqlx::query("SELECT 1").execute(pool).await?;
            }
            Self::Sqlite(pool) => {
                sqlx::query("SELECT 1").execute(pool).await?;
            }
        }
        Ok(())
    }

    /// 初始化 SQLite schema（幂等 `CREATE TABLE IF NOT EXISTS` + 补齐 PVE 增量列）
    pub async fn init_sqlite_schema(&self) -> anyhow::Result<()> {
        let Self::Sqlite(pool) = self else {
            return Ok(());
        };
        let init_sql = include_str!("../../sql/sqlite_init.sql");
        for stmt in split_sql_statements(init_sql) {
            if stmt.is_empty() {
                continue;
            }
            sqlx::query(&stmt).execute(pool).await?;
        }
        // 兼容旧版 dev.db：增量补齐 PVE 列（纯新增，不破坏任何已有数据）
        self.ensure_sqlite_column("Node", "pveNode", "TEXT NOT NULL DEFAULT 'pve'").await?;
        self.ensure_sqlite_column("Node", "ksmMode", "TEXT NOT NULL DEFAULT 'host'").await?;
        self.ensure_sqlite_column("Node", "trafficSource", "TEXT NOT NULL DEFAULT 'agent'").await?;
        self.ensure_sqlite_column("Node", "protectionMode", "TEXT NOT NULL DEFAULT 'panel'").await?;
        self.ensure_sqlite_column("Node", "protectionDiskAgent", "BOOLEAN NOT NULL DEFAULT FALSE").await?;
        self.ensure_sqlite_column("Node", "protectionHandover", "TEXT NOT NULL DEFAULT 'NONE'").await?;
        self.ensure_sqlite_column("Node", "protectionGeneration", "BIGINT NOT NULL DEFAULT 1").await?;
        self.ensure_sqlite_column("Node", "protectionRuleVersion", "BIGINT NOT NULL DEFAULT 1").await?;
        self.ensure_sqlite_column("Node", "protectionSyncedVersion", "BIGINT").await?;
        self.ensure_sqlite_column("Node", "protectionSyncedAt", "DATETIME").await?;
        self.ensure_sqlite_column("Node", "protectionReportedAt", "DATETIME").await?;
        self.ensure_sqlite_column("Node", "protectionError", "TEXT").await?;
        self.ensure_sqlite_column("Node", "pveTokenId", "TEXT NOT NULL DEFAULT ''").await?;
        self.ensure_sqlite_column("Node", "pveTokenSecretEnc", "TEXT").await?;
        self.ensure_sqlite_column("Node", "templateStorage", "TEXT NOT NULL DEFAULT 'local'").await?;
        self.ensure_sqlite_column("Node", "storageMeta", "TEXT").await?;
        self.ensure_sqlite_column("Node", "pveVersion", "TEXT").await?;
        self.ensure_sqlite_column("Image", "vmSource", "TEXT").await?;
        self.ensure_sqlite_column("Instance", "vmid", "INTEGER").await?;
        self.ensure_sqlite_column("Plan", "resourceProtection", "TEXT").await?;
        self.ensure_sqlite_column("Instance", "resourceProtection", "TEXT").await?;
        self.ensure_sqlite_column("Instance", "protectionState", "TEXT").await?;
        self.ensure_sqlite_column("Instance", "protectionRuntime", "TEXT").await?;
        self.ensure_sqlite_column("NodeEgress", "country", "TEXT").await?;
        self.ensure_sqlite_column("NodeEgress", "tags", "TEXT").await?;
        self.ensure_sqlite_column("NodeEgress", "services", "TEXT").await?;
        self.ensure_sqlite_column("Volume", "slot", "TEXT").await?;
        let _ = sqlx::query(r#"CREATE UNIQUE INDEX IF NOT EXISTS "Instance_nodeId_vmid_key" ON "Instance"("nodeId", "vmid")"#)
            .execute(pool)
            .await;
        Ok(())
    }

    async fn ensure_sqlite_column(&self, table: &str, col: &str, def: &str) -> anyhow::Result<()> {
        let Self::Sqlite(pool) = self else {
            return Ok(());
        };
        let rows = sqlx::query(&format!(r#"PRAGMA table_info("{table}")"#))
            .fetch_all(pool)
            .await?;
        let exists = rows.iter().any(|r| {
            r.try_get::<String, _>("name")
                .map(|n| n == col)
                .unwrap_or(false)
        });
        if !exists {
            sqlx::query(&format!(r#"ALTER TABLE "{table}" ADD COLUMN "{col}" {def}"#))
                .execute(pool)
                .await?;
        }
        Ok(())
    }

    /// 执行 PostgreSQL 增量迁移（与 Prisma `_prisma_migrations` 表兼容）
    pub async fn run_pg_migrations(&self, migrations_dir: &Path) -> anyhow::Result<()> {
        let Self::Pg(pool) = self else {
            return self.init_sqlite_schema().await;
        };
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS "_prisma_migrations" (
                "id" VARCHAR(36) PRIMARY KEY NOT NULL,
                "checksum" VARCHAR(64) NOT NULL,
                "finished_at" TIMESTAMPTZ,
                "migration_name" VARCHAR(255) NOT NULL,
                "logs" TEXT,
                "rolled_back_at" TIMESTAMPTZ,
                "started_at" TIMESTAMPTZ NOT NULL DEFAULT now(),
                "applied_steps_count" INTEGER NOT NULL DEFAULT 0
            )
            "#,
        )
        .execute(pool)
        .await?;

        if !migrations_dir.exists() {
            return Ok(());
        }
        let mut entries: Vec<_> = std::fs::read_dir(migrations_dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir() && e.path().join("migration.sql").is_file())
            .collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            let already: Option<(String,)> = sqlx::query_as(
                r#"SELECT "id" FROM "_prisma_migrations" WHERE "migration_name" = $1 AND "rolled_back_at" IS NULL AND "finished_at" IS NOT NULL LIMIT 1"#,
            )
            .bind(&name)
            .fetch_optional(pool)
            .await?;
            if already.is_some() {
                continue;
            }
            let sql_text = std::fs::read_to_string(entry.path().join("migration.sql"))?;
            let checksum = crate::crypto::sha256_hex(sql_text.as_bytes());
            let mut tx = pool.begin().await?;
            for stmt in split_sql_statements(&sql_text) {
                if !stmt.is_empty() {
                    sqlx::query(&stmt).execute(&mut *tx).await?;
                }
            }
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                r#"INSERT INTO "_prisma_migrations" ("id", "checksum", "finished_at", "migration_name", "applied_steps_count") VALUES ($1, $2, now(), $3, 1)"#,
            )
            .bind(id)
            .bind(checksum)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            tracing::info!(scope = "DB", migration = %name, "已应用数据库迁移");
        }
        Ok(())
    }

    pub async fn fetch_all(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<Vec<DbRow>, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(pool) => {
                let rows = sqlx::query_with(sql, bind_pg(params)).fetch_all(pool).await?;
                Ok(rows.into_iter().map(DbRow::Pg).collect())
            }
            Self::Sqlite(pool) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let rows = sqlx::query_with(&adapted, bind_sqlite(params))
                    .fetch_all(pool)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Sqlite).collect())
            }
        }
    }

    pub async fn query_all(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<Vec<DbRow>, sqlx::Error> {
        self.fetch_all(sql, params).await
    }

    pub async fn fetch_optional(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<Option<DbRow>, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(pool) => {
                let row = sqlx::query_with(sql, bind_pg(params))
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(DbRow::Pg))
            }
            Self::Sqlite(pool) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let row = sqlx::query_with(&adapted, bind_sqlite(params))
                    .fetch_optional(pool)
                    .await?;
                Ok(row.map(DbRow::Sqlite))
            }
        }
    }

    pub async fn query_opt(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<Option<DbRow>, sqlx::Error> {
        self.fetch_optional(sql, params).await
    }

    pub async fn fetch_one(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<DbRow, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(pool) => {
                let row = sqlx::query_with(sql, bind_pg(params)).fetch_one(pool).await?;
                Ok(DbRow::Pg(row))
            }
            Self::Sqlite(pool) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let row = sqlx::query_with(&adapted, bind_sqlite(params))
                    .fetch_one(pool)
                    .await?;
                Ok(DbRow::Sqlite(row))
            }
        }
    }

    pub async fn query_one(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<DbRow, sqlx::Error> {
        self.fetch_one(sql, params).await
    }

    pub async fn execute(&self, sql: &str, params: impl AsRef<[Param]>) -> Result<u64, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(pool) => {
                let r = sqlx::query_with(sql, bind_pg(params)).execute(pool).await?;
                Ok(r.rows_affected())
            }
            Self::Sqlite(pool) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let r = sqlx::query_with(&adapted, bind_sqlite(params))
                    .execute(pool)
                    .await?;
                Ok(r.rows_affected())
            }
        }
    }

    pub async fn begin(&self) -> Result<DbTx<'_>, sqlx::Error> {
        match self {
            Self::Pg(pool) => Ok(DbTx::Pg(pool.begin().await?)),
            Self::Sqlite(pool) => Ok(DbTx::Sqlite(pool.begin().await?)),
        }
    }

    /// 跨库大小写不敏感模糊匹配 SQL 条件：`LOWER("col") LIKE LOWER($N)`
    pub fn ilike_expr(col: &str, placeholder: usize) -> String {
        format!(r#"LOWER({col}) LIKE LOWER(${placeholder})"#)
    }

    pub fn close_hint(&self) -> &'static str {
        if self.is_sqlite() { "SQLite" } else { "PostgreSQL" }
    }
}

pub enum DbTx<'a> {
    Pg(Transaction<'a, Postgres>),
    Sqlite(Transaction<'a, Sqlite>),
}

impl<'a> DbTx<'a> {
    pub fn is_sqlite(&self) -> bool {
        matches!(self, Self::Sqlite(_))
    }

    pub async fn fetch_all(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<Vec<DbRow>, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(tx) => {
                let rows = sqlx::query_with(sql, bind_pg(params))
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Pg).collect())
            }
            Self::Sqlite(tx) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let rows = sqlx::query_with(&adapted, bind_sqlite(params))
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Sqlite).collect())
            }
        }
    }

    pub async fn query_all(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<Vec<DbRow>, sqlx::Error> {
        self.fetch_all(sql, params).await
    }

    pub async fn fetch_optional(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<Option<DbRow>, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(tx) => {
                let row = sqlx::query_with(sql, bind_pg(params))
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(DbRow::Pg))
            }
            Self::Sqlite(tx) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let row = sqlx::query_with(&adapted, bind_sqlite(params))
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(DbRow::Sqlite))
            }
        }
    }

    pub async fn query_opt(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<Option<DbRow>, sqlx::Error> {
        self.fetch_optional(sql, params).await
    }

    pub async fn fetch_one(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<DbRow, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(tx) => {
                let row = sqlx::query_with(sql, bind_pg(params))
                    .fetch_one(&mut **tx)
                    .await?;
                Ok(DbRow::Pg(row))
            }
            Self::Sqlite(tx) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let row = sqlx::query_with(&adapted, bind_sqlite(params))
                    .fetch_one(&mut **tx)
                    .await?;
                Ok(DbRow::Sqlite(row))
            }
        }
    }

    pub async fn query_one(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<DbRow, sqlx::Error> {
        self.fetch_one(sql, params).await
    }

    pub async fn execute(&mut self, sql: &str, params: impl AsRef<[Param]>) -> Result<u64, sqlx::Error> {
        let params = params.as_ref();
        match self {
            Self::Pg(tx) => {
                let r = sqlx::query_with(sql, bind_pg(params))
                    .execute(&mut **tx)
                    .await?;
                Ok(r.rows_affected())
            }
            Self::Sqlite(tx) => {
                let adapted = adapt_sql_for_sqlite(sql);
                let r = sqlx::query_with(&adapted, bind_sqlite(params))
                    .execute(&mut **tx)
                    .await?;
                Ok(r.rows_affected())
            }
        }
    }

    pub async fn commit(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Pg(tx) => tx.commit().await,
            Self::Sqlite(tx) => tx.commit().await,
        }
    }

    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Pg(tx) => tx.rollback().await,
            Self::Sqlite(tx) => tx.rollback().await,
        }
    }
}

/// 按分号拆分 SQL 脚本（忽略单引号字符串、双引号标识符、-- 单行注释和 /* */ 块注释）
fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < chars.len() {
        let c = chars[i];
        if !in_single && !in_double {
            if c == '-' && i + 1 < chars.len() && chars[i + 1] == '-' {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
                continue;
            }
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
            i += 1;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
            i += 1;
            continue;
        }
        if c == ';' && !in_single && !in_double {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
            cur.clear();
            i += 1;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

pub fn format_money(d: Decimal) -> String {
    format!("{:.2}", d)
}

pub fn iso_opt(dt: Option<DateTime<Utc>>) -> Option<String> {
    dt.map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

pub fn iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_adaptation_preserves_quotes() {
        let sql = r#"SELECT * FROM "User" WHERE email = $1 AND note = '$2 literal' AND id = $2"#;
        let adapted = adapt_sql_for_sqlite(sql);
        assert_eq!(
            adapted,
            r#"SELECT * FROM "User" WHERE email = ?1 AND note = '$2 literal' AND id = ?2"#
        );
    }

    #[tokio::test]
    async fn sqlite_in_memory_schema_initializes() {
        let db = Db::connect_sqlite_memory().await.unwrap();
        let rows = db
            .fetch_all(r#"SELECT name FROM sqlite_master WHERE type = 'table'"#, &[])
            .await
            .unwrap();
        assert!(rows.len() >= 45);
    }
}
