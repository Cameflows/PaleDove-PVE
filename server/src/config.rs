use std::env;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub node_env: String,
    pub database_url: String,
    pub redis_url: String,
    pub app_secret: String,
    pub host: String,
    pub port: u16,
    pub log_level: String,
    pub log_format: String,
    pub log_requests: bool,
    pub session_ttl_hours: u64,
    pub cookie_secure: bool,
    pub trust_proxy: bool,
    pub run_api: bool,
    pub run_worker: bool,
    pub panel_url: Option<String>,
    pub base_dir: PathBuf,
    pub web_dist: Option<PathBuf>,
    pub upload_dir: PathBuf,
    pub theme_directory: PathBuf,
    pub panel_certificate_directory: PathBuf,
    pub templates_directory: PathBuf,
    pub agent_binary_directory: PathBuf,
    pub agent_release_repository: Option<String>,
    pub agent_release_token: Option<String>,
    pub agent_release_cache_directory: Option<PathBuf>,
    pub metrics_interval_sec: u64,
    pub worker_concurrency: usize,
    pub is_prod: bool,
    pub memory_redis: bool,
    pub admin_username: String,
    pub admin_email: String,
    pub admin_password: String,
    pub seed_demo: bool,
}

fn parse_bool(key: &str, default: bool) -> bool {
    match env::var(key) {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"),
        Err(_) => default,
    }
}

fn parse_opt_bool(key: &str) -> Option<bool> {
    env::var(key)
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
}

fn resolve_rel(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

impl AppConfig {
    pub fn load() -> anyhow::Result<Self> {
        let _ = dotenvy::dotenv();
        let base_dir = env::current_dir()?;
        Self::from_env_with_base(base_dir)
    }

    pub fn from_env_with_base(base_dir: PathBuf) -> anyhow::Result<Self> {
        let node_env = env::var("NODE_ENV").unwrap_or_else(|_| "development".to_string());
        let is_prod = node_env == "production";

        let database_url = env::var("DATABASE_URL").unwrap_or_else(|_| {
            if is_prod {
                String::new()
            } else {
                "file:./data/dev.db".to_string()
            }
        });
        if database_url.trim().is_empty() {
            anyhow::bail!("DATABASE_URL is required");
        }

        let redis_url = env::var("REDIS_URL").unwrap_or_else(|_| {
            if is_prod {
                "redis://127.0.0.1:6379/0".to_string()
            } else {
                "memory://".to_string()
            }
        });

        let app_secret = env::var("APP_SECRET").unwrap_or_default();
        if app_secret.len() < 16 {
            anyhow::bail!("APP_SECRET must be at least 16 characters");
        }

        let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(3000);
        let log_level = env::var("LOG_LEVEL").unwrap_or_else(|_| "info".to_string());
        let log_format = env::var("LOG_FORMAT").unwrap_or_else(|_| "pretty".to_string());
        let log_requests = parse_bool("LOG_REQUESTS", true);
        let session_ttl_hours = env::var("SESSION_TTL_HOURS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(168);
        let cookie_secure = parse_opt_bool("COOKIE_SECURE").unwrap_or(is_prod);
        let trust_proxy = parse_bool("TRUST_PROXY", false);
        let run_api = parse_bool("RUN_API", true);
        let run_worker = parse_bool("RUN_WORKER", true);

        let panel_url = env::var("PANEL_URL")
            .ok()
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty());

        let web_dist_raw = env::var("WEB_DIST").unwrap_or_else(|_| "../web/dist".to_string());
        let web_dist = if web_dist_raw.trim().is_empty() {
            None
        } else {
            Some(resolve_rel(&base_dir, web_dist_raw.trim()))
        };

        let upload_dir = resolve_rel(
            &base_dir,
            &env::var("UPLOAD_DIR").unwrap_or_else(|_| "data/uploads".to_string()),
        );
        let theme_directory = resolve_rel(
            &base_dir,
            &env::var("THEME_DIR").unwrap_or_else(|_| "data/themes".to_string()),
        );
        let cert_dir_raw = env::var("PANEL_CERT_DIR")
            .or_else(|_| env::var("INCUS_CERT_DIR"))
            .unwrap_or_else(|_| "certs/panel".to_string());
        let panel_certificate_directory = resolve_rel(&base_dir, cert_dir_raw.trim());

        let templates_raw = env::var("TEMPLATES_DIR").unwrap_or_else(|_| "templates".to_string());
        let templates_directory = resolve_rel(&base_dir, templates_raw.trim());

        let agent_dist_raw = env::var("AGENT_DIST")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "../agent/dist".to_string());
        let agent_binary_directory = resolve_rel(&base_dir, agent_dist_raw.trim());

        let agent_release_repository = env::var("AGENT_RELEASE_REPOSITORY")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let agent_release_token = env::var("AGENT_RELEASE_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let agent_release_cache_directory = env::var("AGENT_RELEASE_CACHE_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(|v| resolve_rel(&base_dir, &v));

        let metrics_interval_sec = env::var("METRICS_INTERVAL_SEC")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(60)
            .max(10);
        let worker_concurrency = env::var("WORKER_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(4)
            .max(1);

        let memory_redis = redis_url.is_empty() || redis_url.starts_with("memory:");

        let admin_username = env::var("ADMIN_USERNAME")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "admin".to_string());
        let admin_email = env::var("ADMIN_EMAIL")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "admin@example.com".to_string());
        let admin_password = env::var("ADMIN_PASSWORD").unwrap_or_default();
        let seed_demo = parse_bool("SEED_DEMO", false);

        Ok(Self {
            node_env,
            database_url,
            redis_url,
            app_secret,
            host,
            port,
            log_level,
            log_format,
            log_requests,
            session_ttl_hours,
            cookie_secure,
            trust_proxy,
            run_api,
            run_worker,
            panel_url,
            base_dir,
            web_dist,
            upload_dir,
            theme_directory,
            panel_certificate_directory,
            templates_directory,
            agent_binary_directory,
            agent_release_repository,
            agent_release_token,
            agent_release_cache_directory,
            metrics_interval_sec,
            worker_concurrency,
            is_prod,
            memory_redis,
            admin_username,
            admin_email,
            admin_password,
            seed_demo,
        })
    }

    pub fn is_sqlite(&self) -> bool {
        self.database_url.starts_with("file:") || self.database_url.starts_with("sqlite:")
    }

    pub fn sqlite_path(&self) -> Option<PathBuf> {
        if !self.is_sqlite() {
            return None;
        }
        let stripped = self
            .database_url
            .strip_prefix("sqlite://")
            .or_else(|| self.database_url.strip_prefix("sqlite:"))
            .or_else(|| self.database_url.strip_prefix("file:"))
            .unwrap_or(&self.database_url);
        let path_part = stripped.split('?').next().unwrap_or(stripped);
        if path_part == ":memory:" {
            return None;
        }
        Some(resolve_rel(&self.base_dir, path_part))
    }

    pub fn session_ttl_secs(&self) -> u64 {
        self.session_ttl_hours * 3600
    }
}
