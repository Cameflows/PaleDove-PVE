use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc;

use crate::config::AppConfig;
use crate::crypto::Crypto;
use crate::db::Db;
use crate::kv::KvStore;
use crate::pve::certs::PanelCertStore;
use crate::pve::PveRegistry;
use crate::settings::SettingsStore;

#[derive(Debug, Clone)]
pub struct CapturedMail {
    pub to: String,
    pub subject: String,
    pub html: String,
    pub text: String,
}

pub type MailCaptureFn = Arc<dyn Fn(CapturedMail) + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub db: Db,
    pub kv: KvStore,
    pub crypto: Crypto,
    pub settings: SettingsStore,
    pub certs: PanelCertStore,
    pub pve: PveRegistry,
    pub http: reqwest::Client,
    pub mail_capture: Arc<Mutex<Option<MailCaptureFn>>>,
    pub job_tx: mpsc::UnboundedSender<i32>,
    pub started_at: Instant,
}

impl AppState {
    pub async fn new(
        config: Arc<AppConfig>,
        db: Db,
        kv: KvStore,
        job_tx: mpsc::UnboundedSender<i32>,
    ) -> Self {
        let crypto = Crypto::new(&config.app_secret);
        let settings = SettingsStore::new(db.clone(), kv.clone()).await;
        let certs = PanelCertStore::new(config.panel_certificate_directory.clone());
        let pve = PveRegistry::new(db.clone(), crypto.clone(), kv.clone());
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .user_agent("PaleDove")
            .build()
            .expect("reqwest client");
        Self {
            config,
            db,
            kv,
            crypto,
            settings,
            certs,
            pve,
            http,
            mail_capture: Arc::new(Mutex::new(None)),
            job_tx,
            started_at: Instant::now(),
        }
    }

    pub fn set_mail_capture(&self, capture: Option<MailCaptureFn>) {
        if let Ok(mut guard) = self.mail_capture.lock() {
            *guard = capture;
        }
    }

    pub fn enqueue_task(&self, task_id: i32) {
        let _ = self.job_tx.send(task_id);
    }
}
