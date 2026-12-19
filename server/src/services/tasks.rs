use chrono::Utc;
use serde_json::{json, Value};

use crate::db::{Db, DbTx};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::services::models::TaskRow;
use crate::state::AppState;

pub struct EnqueueOptions {
    pub instance_id: i32,
    pub task_type: String,
    pub payload: Option<Value>,
    pub user_id: Option<i32>,
    /// 默认 true：实例存在进行中的任务时拒绝提交；系统任务可设为 false 排队执行
    pub exclusive: bool,
}

impl EnqueueOptions {
    pub fn new(instance_id: i32, task_type: impl Into<String>) -> Self {
        Self {
            instance_id,
            task_type: task_type.into(),
            payload: None,
            user_id: None,
            exclusive: true,
        }
    }

    pub fn with_payload(mut self, payload: Value) -> Self {
        self.payload = Some(payload);
        self
    }

    pub fn with_user(mut self, user_id: Option<i32>) -> Self {
        self.user_id = user_id;
        self
    }

    pub fn non_exclusive(mut self) -> Self {
        self.exclusive = false;
        self
    }
}

pub async fn has_active_task(db: &Db, instance_id: i32) -> Result<bool, AppError> {
    let row = db
        .query_one(
            r#"SELECT COUNT(*) AS "cnt" FROM "Task" WHERE "instanceId" = $1 AND "status" IN ('QUEUED', 'RUNNING')"#,
            db_params![instance_id],
        )
        .await?;
    Ok(row.i64("cnt") > 0)
}

/// 在事务中创建任务记录（不入队），事务提交后需调用 dispatch_task
pub async fn create_task_record_tx(tx: &mut DbTx<'_>, opts: &EnqueueOptions) -> Result<TaskRow, AppError> {
    let payload = opts.payload.clone().unwrap_or_else(|| json!({}));
    let now = Utc::now();
    let row = tx
        .query_one(
            r#"INSERT INTO "Task" ("instanceId", "userId", "type", "status", "payload", "createdAt")
               VALUES ($1, $2, $3, 'QUEUED', $4, $5)
               RETURNING *"#,
            db_params![opts.instance_id, opts.user_id, opts.task_type.clone(), payload, now],
        )
        .await?;
    Ok(TaskRow::from_row(&row))
}

pub async fn create_task_record(db: &Db, opts: &EnqueueOptions) -> Result<TaskRow, AppError> {
    let payload = opts.payload.clone().unwrap_or_else(|| json!({}));
    let now = Utc::now();
    let row = db
        .query_one(
            r#"INSERT INTO "Task" ("instanceId", "userId", "type", "status", "payload", "createdAt")
               VALUES ($1, $2, $3, 'QUEUED', $4, $5)
               RETURNING *"#,
            db_params![opts.instance_id, opts.user_id, opts.task_type.clone(), payload, now],
        )
        .await?;
    Ok(TaskRow::from_row(&row))
}

pub fn dispatch_task(state: &AppState, task_id: i32) {
    state.enqueue_task(task_id);
}

pub async fn enqueue_task(state: &AppState, opts: EnqueueOptions) -> Result<TaskRow, AppError> {
    let lock_key = format!("task-enqueue:{}", opts.instance_id);
    let task = state
        .kv
        .with_app_lock(&lock_key, 10_000, || async {
            if opts.exclusive && has_active_task(&state.db, opts.instance_id).await? {
                return Err(AppError::conflict(t("task.busy")));
            }
            create_task_record(&state.db, &opts).await
        })
        .await?;
    dispatch_task(state, task.id);
    Ok(task)
}
