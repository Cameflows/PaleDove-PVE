use chrono::Utc;
use serde_json::Value;

use crate::db::Db;
use crate::db_params;
use crate::kv::KvStore;
use crate::shared::normalize_arch;

/// 架构是宿主机的持久属性；仅收到非空的新值时更新，离线或缺少字段不会清除。
pub async fn cache_node_architecture(
    db: &Db,
    kv: &KvStore,
    node_id: i32,
    input: Option<&str>,
    only_if_unknown: bool,
) -> Option<String> {
    let arch = normalize_arch(input)?;
    let now = Utc::now();
    let changed = if only_if_unknown {
        db.execute(
            r#"UPDATE "Node" SET "arch" = $1, "updatedAt" = $2 WHERE "id" = $3 AND "arch" IS NULL"#,
            db_params![arch.clone(), now, node_id],
        )
        .await
        .unwrap_or(0)
    } else {
        db.execute(
            r#"UPDATE "Node" SET "arch" = $1, "updatedAt" = $2 WHERE "id" = $3 AND ("arch" IS NULL OR "arch" <> $4)"#,
            db_params![arch.clone(), now, node_id, arch.clone()],
        )
        .await
        .unwrap_or(0)
    };
    if changed > 0 {
        kv.invalidate_cache(&["catalog"]).await;
    }
    if only_if_unknown && changed == 0 {
        if let Ok(Some(row)) = db
            .query_opt(r#"SELECT "arch" FROM "Node" WHERE "id" = $1"#, db_params![node_id])
            .await
        {
            return normalize_arch(row.opt_str("arch").as_deref());
        }
    }
    Some(arch)
}

/// 兼容旧宿主机：从最后一次 Agent 心跳恢复架构，不依赖宿主机当前在线。
pub async fn resolve_node_arch(db: &Db, kv: &KvStore, node_id: i32, current_arch: Option<&str>) -> Option<String> {
    if let Some(saved) = normalize_arch(current_arch) {
        return Some(saved);
    }
    let key = format!("node:host:{node_id}");
    let reported = kv
        .get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("arch").and_then(|a| a.as_str()).map(ToString::to_string));
    cache_node_architecture(db, kv, node_id, reported.as_deref(), true).await
}
