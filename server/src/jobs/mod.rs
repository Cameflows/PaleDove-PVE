use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::JoinHandle;

use crate::db_params;
use crate::i18n::t;
use crate::services::aff::settle_aff;
use crate::services::lifecycle::{
    align_legacy_traffic_resets, check_nodes, collect_all_nodes, run_expiry_checks,
    run_traffic_resets,
};
use crate::services::mailer::send_queued_mail;
use crate::services::operations::run_task;
use crate::services::payments::expire_stale_payments;
use crate::state::AppState;

/// 执行单个任务；同一实例串行执行，锁被占用时返回 false 由调度器延迟重试。
pub async fn process_task(state: &AppState, task_id: i32) -> bool {
    let row = match state
        .db
        .query_opt(
            r#"SELECT "instanceId", "type" FROM "Task" WHERE "id" = $1"#,
            db_params![task_id],
        )
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return true,
        Err(e) => {
            tracing::error!(task_id, error = %e, "failed to query task");
            return true;
        }
    };
    let Some(instance_id) = row.opt_i32("instanceId") else {
        run_task(state, task_id).await;
        return true;
    };
    let task_type = row.str("type");
    let ttl_ms: u64 = if task_type == "MIGRATE" {
        8 * 60 * 60_000
    } else {
        45 * 60_000
    };
    let lock_key = format!("inst-exec:{instance_id}");
    let token = match state.kv.acquire_lock(&lock_key, ttl_ms).await {
        Ok(Some(tok)) => tok,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(task_id, error = %e, "failed to acquire task lock");
            return false;
        }
    };
    run_task(state, task_id).await;
    state.kv.release_lock(&lock_key, &token).await;
    true
}

pub struct WorkerHandle {
    shutdown_tx: watch::Sender<bool>,
    handles: Vec<JoinHandle<()>>,
}

impl WorkerHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for h in self.handles {
            let _ = h.await;
        }
    }
}

async fn recover_interrupted_tasks(state: &AppState) {
    let Ok(running) = state
        .db
        .query_all(
            r#"SELECT "id", "instanceId", "type" FROM "Task" WHERE "status" = 'RUNNING'"#,
            db_params![],
        )
        .await
    else {
        return;
    };
    let now = Utc::now();
    for r in running {
        let id = r.i32("id");
        let inst_id = r.opt_i32("instanceId");
        let task_type = r.str("type");
        if let Some(iid) = inst_id {
            if state
                .kv
                .get(&format!("lock:inst-exec:{iid}"))
                .await
                .ok()
                .flatten()
                .is_some()
            {
                continue;
            }
        }
        let _ = state
            .db
            .execute(
                r#"UPDATE "Task" SET "status" = 'FAILED', "error" = $1, "finishedAt" = $2 WHERE "id" = $3"#,
                db_params![t("task.interrupted"), now, id],
            )
            .await;
        if let Some(iid) = inst_id {
            if matches!(task_type.as_str(), "CREATE" | "REINSTALL" | "DELETE") {
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                        db_params![t("task.interruptedRetry"), now, iid],
                    )
                    .await;
            } else if matches!(task_type.as_str(), "MIGRATE" | "SWITCH_NODE") {
                let _ = state
                    .db
                    .execute(
                        r#"UPDATE "Instance" SET "status" = 'ERROR', "lastError" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
                        db_params![t("migrate.interrupted"), now, iid],
                    )
                    .await;
            }
        }
        tracing::warn!(task_id = id, "marked interrupted task as failed after restart");
    }

    if let Ok(queued) = state
        .db
        .query_all(
            r#"SELECT "id" FROM "Task" WHERE "status" = 'QUEUED' ORDER BY "id" ASC"#,
            db_params![],
        )
        .await
    {
        for r in queued {
            state.enqueue_task(r.i32("id"));
        }
    }
}

async fn run_cron_job(state: &AppState, name: &str) {
    // Multi-replica safety when backed by Redis: distributed lock tuned per job cadence
    let lock_key = format!("cron:{name}");
    let ttl_ms = match name {
        "collect-metrics" => 15_000,
        "check-nodes" => 110_000,
        "traffic-reset" | "settle-aff" => 55_000,
        _ => 55_000,
    };
    let lock_tok = if !state.kv.is_memory() {
        match state.kv.acquire_lock(&lock_key, ttl_ms).await {
            Ok(Some(tok)) => Some(tok),
            _ => return,
        }
    } else {
        None
    };

    match name {
        "collect-metrics" => collect_all_nodes(state).await,
        "check-nodes" => check_nodes(state).await,
        "traffic-reset" => run_traffic_resets(state).await,
        "expiry" => run_expiry_checks(state).await,
        "payments-expire" => {
            let cutoff = Utc::now() - chrono::Duration::days(7);
            let _ = state
                .db
                .execute(
                    r#"DELETE FROM "PasswordResetToken" WHERE "expiresAt" < $1"#,
                    db_params![cutoff],
                )
                .await;
            let _ = state
                .db
                .execute(
                    r#"DELETE FROM "EmailVerificationToken" WHERE "expiresAt" < $1"#,
                    db_params![cutoff],
                )
                .await;
            if let Err(e) = expire_stale_payments(state).await {
                tracing::warn!(job = name, error = %e.message, "expire_stale_payments failed");
            }
        }
        "aff-settle" => {
            if let Err(e) = settle_aff(state, None).await {
                tracing::warn!(job = name, error = %e.message, "settle_aff failed");
            }
        }
        "mail-queue" => send_queued_mail(state).await,
        _ => {}
    }

    if let Some(tok) = lock_tok {
        state.kv.release_lock(&lock_key, &tok).await;
    }
}

fn spawn_task_runner(
    state: AppState,
    sem: Arc<Semaphore>,
    inflight: Arc<Mutex<HashSet<i32>>>,
    task_id: i32,
) {
    {
        let Ok(mut set) = inflight.lock() else { return };
        if !set.insert(task_id) {
            return;
        }
    }
    tokio::spawn(async move {
        let permit = match sem.acquire_owned().await {
            Ok(p) => p,
            Err(_) => {
                if let Ok(mut set) = inflight.lock() {
                    set.remove(&task_id);
                }
                return;
            }
        };
        let done = process_task(&state, task_id).await;
        drop(permit);
        if let Ok(mut set) = inflight.lock() {
            set.remove(&task_id);
        }
        if !done {
            let st_retry = state.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                st_retry.enqueue_task(task_id);
            });
        }
    });
}

pub async fn start_workers(
    state: AppState,
    mut rx: mpsc::UnboundedReceiver<i32>,
) -> WorkerHandle {
    recover_interrupted_tasks(&state).await;
    align_legacy_traffic_resets(&state).await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut handles: Vec<JoinHandle<()>> = Vec::new();

    // 1. Instance task worker loop + periodic DB QUEUED sweep (supports multi-process API/Worker split)
    let concurrency = state.config.worker_concurrency.max(1);
    let sem = Arc::new(Semaphore::new(concurrency));
    let inflight: Arc<Mutex<HashSet<i32>>> = Arc::new(Mutex::new(HashSet::new()));
    {
        let st = state.clone();
        let mut sd = shutdown_rx.clone();
        let sem_c = sem.clone();
        let inf_c = inflight.clone();
        handles.push(tokio::spawn(async move {
            let mut sweep = tokio::time::interval(Duration::from_secs(5));
            sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = sd.changed() => {
                        if *sd.borrow() {
                            break;
                        }
                    }
                    maybe_id = rx.recv() => {
                        match maybe_id {
                            Some(task_id) => {
                                spawn_task_runner(st.clone(), sem_c.clone(), inf_c.clone(), task_id);
                            }
                            None => break,
                        }
                    }
                    _ = sweep.tick() => {
                        if let Ok(rows) = st
                            .db
                            .query_all(
                                r#"SELECT "id" FROM "Task" WHERE "status" = 'QUEUED' ORDER BY "id" ASC LIMIT 50"#,
                                db_params![],
                            )
                            .await
                        {
                            for r in rows {
                                spawn_task_runner(st.clone(), sem_c.clone(), inf_c.clone(), r.i32("id"));
                            }
                        }
                    }
                }
            }
            // Wait for running task permits before returning
            let _ = sem_c.acquire_many(concurrency as u32).await;
        }));
    }

    // 2. Scheduled cron jobs (each runs non-overlapping on its own interval)
    let cron_jobs: Vec<(&'static str, Duration)> = vec![
        (
            "collect-metrics",
            Duration::from_secs(state.config.metrics_interval_sec.max(10)),
        ),
        ("check-nodes", Duration::from_secs(60)),
        ("traffic-reset", Duration::from_secs(10 * 60)),
        ("expiry", Duration::from_secs(5 * 60)),
        ("payments-expire", Duration::from_secs(30 * 60)),
        ("aff-settle", Duration::from_secs(10 * 60)),
        ("mail-queue", Duration::from_secs(60)),
    ];

    for (name, every) in cron_jobs {
        let st = state.clone();
        let mut sd = shutdown_rx.clone();
        handles.push(tokio::spawn(async move {
            let mut timer = tokio::time::interval(every);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = sd.changed() => {
                        if *sd.borrow() {
                            break;
                        }
                    }
                    _ = timer.tick() => {
                        run_cron_job(&st, name).await;
                    }
                }
            }
        }));
    }

    tracing::debug!(concurrency, scheduler_count = 7, "background task worker and cron scheduler ready");
    WorkerHandle {
        shutdown_tx,
        handles,
    }
}
