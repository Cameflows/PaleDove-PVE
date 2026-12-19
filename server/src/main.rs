use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use paledove_server::config::AppConfig;
use paledove_server::db::Db;
use paledove_server::jobs::start_workers;
use paledove_server::kv::KvStore;
use paledove_server::routes::build_router;
use paledove_server::seed::run_seed;
use paledove_server::services::admin_init::initialize_admin;
use paledove_server::services::market_ping::recover_listing_pings;
use paledove_server::state::AppState;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

fn init_tracing(cfg: &AppConfig) {
    let level = cfg.log_level.as_str();
    let default_filter = format!("paledove_server={level},tower_http=info,sqlx=warn");
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(default_filter));

    if cfg.log_format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .compact()
            .init();
    }
}

fn find_pg_migrations_dir(cfg: &AppConfig) -> PathBuf {
    let candidates = [
        cfg.base_dir.join("migrations"),
        cfg.base_dir.join("prisma").join("migrations"),
        cfg.base_dir.join("sql").join("migrations"),
    ];
    for c in &candidates {
        if c.is_dir() {
            return c.clone();
        }
    }
    candidates[0].clone()
}

async fn run_migrations(db: &Db, cfg: &AppConfig) -> anyhow::Result<()> {
    if db.is_sqlite() {
        db.init_sqlite_schema().await?;
    } else {
        let dir = find_pg_migrations_dir(cfg);
        db.run_pg_migrations(&dir).await?;
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let started = Instant::now();
    let cfg = Arc::new(AppConfig::load()?);
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "start".to_string());

    match cmd.as_str() {
        "migrate" => {
            let db = Db::connect(&cfg).await?;
            run_migrations(&db, &cfg).await?;
            println!("✔ 数据库迁移完成");
            return Ok(());
        }
        "seed" => {
            let db = Db::connect(&cfg).await?;
            if db.is_sqlite() {
                db.init_sqlite_schema().await?;
            }
            run_seed(&db, &cfg).await?;
            return Ok(());
        }
        "init" | "init-admin" => {
            let db = Db::connect(&cfg).await?;
            if db.is_sqlite() {
                db.init_sqlite_schema().await?;
            }
            let res = initialize_admin(&db, &cfg).await?;
            if res.created {
                println!("✔ 已创建管理员 {} / {}", res.username, res.email);
            } else {
                println!("• 数据库中已有管理员 ({})，跳过初始化", res.username);
            }
            return Ok(());
        }
        "start" | "serve" => {}
        other => {
            eprintln!("Unknown subcommand: {other}. Supported: start (default), migrate, seed, init-admin");
            std::process::exit(2);
        }
    }

    init_tracing(&cfg);
    tracing::info!("正在启动 PaleDove Rust 后端，检查运行环境");

    if cfg.memory_redis {
        if cfg.is_prod {
            tracing::warn!("生产环境正在使用内存缓存与队列，请配置 REDIS_URL");
        }
        if !cfg.run_worker {
            tracing::warn!("内存队列无法跨进程共享，RUN_WORKER=false 时排队任务不会执行");
        }
    }

    let db = Db::connect(&cfg).await?;
    if db.is_sqlite() {
        if cfg.is_prod {
            tracing::warn!("生产环境正在使用 SQLite，请配置 PostgreSQL");
        }
        db.init_sqlite_schema().await?;
    }
    let kv = KvStore::connect(&cfg).await?;
    let (job_tx, job_rx) = mpsc::unbounded_channel();
    let state = AppState::new(cfg.clone(), db, kv, job_tx).await;

    let cert_ready = match state.certs.get().await {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(
                reason = %e.message,
                "面板客户端证书未就绪，如需使用 Caddy 建站反代请将 client.crt 和 client.key 放入 PANEL_CERT_DIR"
            );
            false
        }
    };

    let worker_handle = if cfg.run_worker {
        tracing::info!("正在恢复任务队列与定时调度");
        Some(start_workers(state.clone(), job_rx).await)
    } else {
        drop(job_rx);
        None
    };

    if cfg.run_worker || cfg.run_api {
        let st_ping = state.clone();
        tokio::spawn(async move {
            if let Err(e) = recover_listing_pings(&st_ping).await {
                tracing::warn!(error = %e.message, "恢复上架拨测失败");
            }
        });
    }

    if cfg.run_api {
        let addr_str = format!("{}:{}", cfg.host, cfg.port);
        let listener = tokio::net::TcpListener::bind(&addr_str).await?;
        let local_addr = listener.local_addr()?;

        if cfg.is_prod && cfg.panel_url.is_none() {
            tracing::warn!("PANEL_URL 未配置，找回密码与验证邮箱的邮件无法发送，请在 .env 中设置");
        }

        let app = build_router(state.clone());
        let display_host = match cfg.host.as_str() {
            "0.0.0.0" => "127.0.0.1".to_string(),
            "::" => "[::1]".to_string(),
            h if h.contains(':') => format!("[{h}]"),
            h => h.to_string(),
        };
        tracing::info!(
            address = %format!("http://{display_host}:{}", local_addr.port()),
            env = %cfg.node_env,
            worker = cfg.run_worker,
            concurrency = cfg.worker_concurrency,
            sqlite = state.db.is_sqlite(),
            memory_redis = cfg.memory_redis,
            certificate = cert_ready,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "PaleDove Rust 后端已就绪"
        );

        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    } else {
        tracing::info!(
            env = %cfg.node_env,
            worker = cfg.run_worker,
            concurrency = cfg.worker_concurrency,
            "PaleDove Rust Worker 已就绪（RUN_API=false）"
        );
        shutdown_signal().await;
    }

    tracing::info!("正在关闭服务");
    if let Some(wh) = worker_handle {
        if tokio::time::timeout(std::time::Duration::from_secs(30), wh.shutdown())
            .await
            .is_err()
        {
            tracing::warn!("后台任务关闭超时（30s），继续退出");
        }
    }
    tracing::info!("服务已安全关闭");
    Ok(())
}
