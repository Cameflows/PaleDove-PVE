use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use chrono::Utc;
use http_body_util::BodyExt;
use paledove_server::config::AppConfig;
use paledove_server::crypto::Crypto;
use paledove_server::db::Db;
use paledove_server::db_params;
use paledove_server::jobs::process_task;
use paledove_server::kv::KvStore;
use paledove_server::routes::build_router;
use paledove_server::seed::run_seed;
use paledove_server::services::admin_init::initialize_admin;
use paledove_server::services::agent::{
    body_hash, get_host_report, hmac_hex, issue_agent_install_token, signing_payload,
};
use paledove_server::services::models::{change_balance_tx, InstanceRow};
use paledove_server::services::payments::heleket::{heleket_sign, verify_heleket_webhook};
use paledove_server::services::spec::nic_rate_mbs;
use paledove_server::services::themes::render_entry_html;
use paledove_server::state::AppState;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tower::ServiceExt;

struct TestHarness {
    _dir: TempDir,
    state: AppState,
    app: Router,
    job_rx: mpsc::UnboundedReceiver<i32>,
}

impl TestHarness {
    async fn new(seed_demo: bool) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let base = dir.path().to_path_buf();
        let db_path = base.join("test.db");
        let cfg = Arc::new(AppConfig {
            node_env: "test".into(),
            database_url: format!("file:{}", db_path.display()),
            redis_url: "memory://".into(),
            app_secret: "test-secret-key-for-paledove-integration-tests-12345".into(),
            host: "127.0.0.1".into(),
            port: 0,
            log_level: "warn".into(),
            log_format: "pretty".into(),
            log_requests: false,
            session_ttl_hours: 24,
            cookie_secure: false,
            trust_proxy: false,
            run_api: true,
            run_worker: false,
            panel_url: Some("http://127.0.0.1:3001".into()),
            base_dir: base.clone(),
            web_dist: None,
            upload_dir: base.join("uploads"),
            theme_directory: base.join("themes"),
            panel_certificate_directory: base.join("certs"),
            templates_directory: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("templates"),
            agent_binary_directory: base.join("agent-dist"),
            agent_release_repository: None,
            agent_release_token: None,
            agent_release_cache_directory: None,
            metrics_interval_sec: 60,
            worker_concurrency: 2,
            is_prod: false,
            memory_redis: true,
            admin_username: "admin".into(),
            admin_email: "admin@example.com".into(),
            admin_password: "AdminPassword123!".into(),
            seed_demo,
        });

        let db = Db::connect(&cfg).await.expect("connect sqlite");
        db.init_sqlite_schema().await.expect("init sqlite schema");
        let kv = KvStore::new_memory_ephemeral();
        let (job_tx, job_rx) = mpsc::unbounded_channel();
        let state = AppState::new(cfg, db, kv, job_tx).await;
        let app = build_router(state.clone());

        Self {
            _dir: dir,
            state,
            app,
            job_rx,
        }
    }

    async fn req_json(
        &self,
        method: Method,
        uri: &str,
        cookie: Option<&str>,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-requested-with", "XMLHttpRequest");
        if let Some(c) = cookie {
            builder = builder.header(COOKIE, c);
        }
        if let Some(b) = bearer {
            builder = builder.header(AUTHORIZATION, format!("Bearer {b}"));
        }
        let req = if let Some(v) = body {
            builder
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap()
        } else {
            builder.body(Body::empty()).unwrap()
        };
        let resp = self.app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let set_cookie = resp
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .find(|s| s.starts_with("pd_sid="))
            .map(|s| s.split(';').next().unwrap_or(s).to_string());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        (status, set_cookie, val)
    }

    async fn login(&self, account: &str, password: &str) -> String {
        let (st, cookie, body) = self
            .req_json(
                Method::POST,
                "/api/auth/login",
                None,
                None,
                Some(json!({ "account": account, "password": password })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "login failed: {body}");
        cookie.expect("session cookie")
    }

    async fn signed_agent_req(
        &self,
        method: Method,
        uri: &str,
        node_id: i32,
        secret: &str,
        body: Option<Value>,
    ) -> (StatusCode, bool, Value) {
        let raw = body.map(|v| v.to_string()).unwrap_or_default();
        let ts = Utc::now().timestamp_millis().to_string();
        let nonce = paledove_server::crypto::random_token(16);
        let payload = format!(
            "{}\n{}\n{}\n{}\n{}",
            method.as_str(),
            uri,
            ts,
            nonce,
            paledove_server::crypto::sha256_hex(raw.as_bytes())
        );
        let sig = paledove_server::crypto::hmac_sha256_hex(secret.as_bytes(), payload.as_bytes());
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-paledove-node", node_id.to_string())
            .header("x-paledove-timestamp", ts)
            .header("x-paledove-nonce", nonce.clone())
            .header("x-paledove-signature", sig);
        let req = if !raw.is_empty() {
            builder
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(raw))
                .unwrap()
        } else {
            builder.body(Body::empty()).unwrap()
        };
        let resp = self.app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let resp_sig = resp
            .headers()
            .get("x-paledove-signature")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let expected = paledove_server::crypto::hmac_sha256_hex(
            secret.as_bytes(),
            format!(
                "RESPONSE\n{}\n{}",
                nonce,
                paledove_server::crypto::sha256_hex(&bytes)
            )
            .as_bytes(),
        );
        let verified = !resp_sig.is_empty() && resp_sig == expected;
        let val = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        (status, verified, val)
    }

    async fn drain_tasks(&mut self) {
        while let Ok(tid) = self.job_rx.try_recv() {
            assert!(process_task(&self.state, tid).await, "task {tid} lock busy");
        }
    }
}

#[tokio::test]
async fn public_endpoints_and_seed_idempotency() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed 1");
    // Second run must be completely idempotent
    run_seed(&h.state.db, &h.state.config).await.expect("seed 2");
    let init2 = initialize_admin(&h.state.db, &h.state.config)
        .await
        .expect("init admin again");
    assert!(!init2.created);

    let (st, _, health) = h.req_json(Method::GET, "/api/health", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["ok"], json!(true));

    let (st, _, cfg) = h.req_json(Method::GET, "/api/public/config", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cfg["siteName"], json!("PaleDove"));
    assert_eq!(cfg["theme"], json!("default"));

    let (st, _, plans) = h.req_json(Method::GET, "/api/public/plans", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(plans.as_array().unwrap().len(), 4);

    let (st, _, products) = h.req_json(Method::GET, "/api/public/products", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(products.as_array().unwrap().len(), 3);

    let (st, _, images) = h.req_json(Method::GET, "/api/public/images", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(images.as_array().unwrap().len(), 15);

    let (st, _, legal) = h.req_json(Method::GET, "/api/public/legal/terms", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(legal["content"].is_string());

    let (st, _, docs) = h.req_json(Method::GET, "/api/public/documents", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(docs["categories"].is_array());

    let (st, _, theme) = h.req_json(Method::GET, "/api/public/theme", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(theme["theme"], json!("default"));

    let (st, _, nf) = h.req_json(Method::GET, "/api/no-such-route", None, None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(nf["error"], json!("NOT_FOUND"));
}

#[tokio::test]
async fn auth_tokens_ssh_keys_and_admin_settings() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");

    // Register new user
    let (st, reg_cookie, reg_body) = h
        .req_json(
            Method::POST,
            "/api/auth/register",
            None,
            None,
            Some(json!({
                "email": "alice@example.com",
                "username": "alice",
                "password": "Password123!"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "register: {reg_body}");
    let cookie = reg_cookie.expect("register cookie");

    let (st, _, me) = h
        .req_json(Method::GET, "/api/auth/me", Some(&cookie), None, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me["user"]["username"], json!("alice"));

    // Create API token and authenticate with Bearer
    let (st, _, tok) = h
        .req_json(
            Method::POST,
            "/api/tokens",
            Some(&cookie),
            None,
            Some(json!({ "name": "ci-token" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "token create: {tok}");
    let raw_token = tok["token"].as_str().expect("raw token");
    assert!(raw_token.starts_with("pd_"));

    let (st, _, me_bearer) = h
        .req_json(Method::GET, "/api/auth/me", None, Some(raw_token), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me_bearer["user"]["username"], json!("alice"));

    // SSH Key CRUD
    let (st, _, key) = h
        .req_json(
            Method::POST,
            "/api/ssh-keys",
            Some(&cookie),
            None,
            Some(json!({
                "name": "laptop",
                "publicKey": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl alice@laptop"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "ssh key create: {key}");
    let key_id = key["id"].as_i64().unwrap();
    let (st, _, _) = h
        .req_json(Method::DELETE, &format!("/api/ssh-keys/{key_id}"), Some(&cookie), None, None)
        .await;
    assert_eq!(st, StatusCode::OK);

    // Admin login, stats, settings update, users list
    let admin_cookie = h.login("admin", "AdminPassword123!").await;
    let (st, _, stats) = h
        .req_json(Method::GET, "/api/admin/stats", Some(&admin_cookie), None, None)
        .await;
    assert_eq!(st, StatusCode::OK, "stats: {stats}");
    assert_eq!(stats["system"]["status"], json!("ok"));
    assert_eq!(stats["system"]["database"]["kind"], json!("SQLite"));

    let (st, _, updated) = h
        .req_json(
            Method::PUT,
            "/api/admin/settings",
            Some(&admin_cookie),
            None,
            Some(json!({ "siteName": "PaleDove Rust", "marketEnabled": true })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "settings: {updated}");
    assert_eq!(updated["siteName"], json!("PaleDove Rust"));
    assert_eq!(updated["marketEnabled"], json!(true));

    let (st, _, users) = h
        .req_json(Method::GET, "/api/admin/users?q=alice", Some(&admin_cookie), None, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(users["total"], json!(1));
}

#[tokio::test]
async fn purchase_mock_pve_lifecycle_and_tickets() {
    let mut h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");

    let demo_cookie = h.login("demo", "demo123456").await;

    // Fetch plans & images
    let (_, _, plans) = h
        .req_json(Method::GET, "/api/store/plans", Some(&demo_cookie), None, None)
        .await;
    let plan = &plans.as_array().unwrap()[0];
    let plan_id = plan["id"].as_i64().unwrap();
    let region = plan["regions"][0].as_str().unwrap().to_string();

    let (_, _, images) = h
        .req_json(Method::GET, "/api/store/images", Some(&demo_cookie), None, None)
        .await;
    let image_id = images.as_array().unwrap()[0]["id"].as_i64().unwrap();

    // Purchase LXC NAT instance -> creates pending invoice
    let (st, _, inv) = h
        .req_json(
            Method::POST,
            "/api/store/orders",
            Some(&demo_cookie),
            None,
            Some(json!({
                "planId": plan_id,
                "region": region,
                "imageId": image_id,
                "cycle": "MONTHLY",
                "hostname": "rust-test-01",
                "password": "TestPassword123"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "purchase: {inv}");
    let inv_id = inv["invoice"]["id"].as_i64().unwrap();

    // Pay invoice with demo balance -> enqueues CREATE task
    let (st, _, paid) = h
        .req_json(
            Method::POST,
            &format!("/api/invoices/{inv_id}/pay"),
            Some(&demo_cookie),
            None,
            Some(json!({})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "pay invoice: {paid}");
    let inst_id = paid["invoice"]["instanceId"]
        .as_i64()
        .or_else(|| paid["instanceId"].as_i64())
        .expect("instanceId");

    // Execute queued CREATE task via MockPveClient
    h.drain_tasks().await;
    {
        use paledove_server::services::models::{find_instance_by_id, find_node_by_id};
        let row = find_instance_by_id(&h.state.db, inst_id as i32).await.unwrap().unwrap();
        let node = find_node_by_id(&h.state.db, row.node_id).await.unwrap().unwrap();
        let pve = h.state.pve.get(&node.to_conn()).await;
        let cfg = pve.get_instance(&row.pve_ref()).await.unwrap().config;
        assert_eq!(row.r#type, "LXC_NAT");
        assert_eq!(cfg["cpulimit"].as_f64(), Some(0.5));
        assert_eq!(cfg["cpuunits"], 100);
    }

    let (st, _, inst) = h
        .req_json(
            Method::GET,
            &format!("/api/instances/{inst_id}"),
            Some(&demo_cookie),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "get instance: {inst}");
    assert_eq!(inst["status"], json!("RUNNING"));
    assert!(inst["vmid"].as_i64().is_some());

    // Power STOP -> START
    let (st, _, _) = h
        .req_json(
            Method::POST,
            &format!("/api/instances/{inst_id}/power"),
            Some(&demo_cookie),
            None,
            Some(json!({ "action": "stop" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    h.drain_tasks().await;

    let (_, _, inst) = h
        .req_json(
            Method::GET,
            &format!("/api/instances/{inst_id}"),
            Some(&demo_cookie),
            None,
            None,
        )
        .await;
    assert_eq!(inst["status"], json!("STOPPED"));

    // Snapshot create
    let (st, _, snap) = h
        .req_json(
            Method::POST,
            &format!("/api/instances/{inst_id}/snapshots"),
            Some(&demo_cookie),
            None,
            Some(json!({ "name": "snap1", "description": "before upgrade" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "snapshot: {snap}");
    h.drain_tasks().await;

    // Create ticket
    let (st, _, ticket) = h
        .req_json(
            Method::POST,
            "/api/tickets",
            Some(&demo_cookie),
            None,
            Some(json!({
                "subject": "Need help with rust backend",
                "category": "container",
                "priority": "NORMAL",
                "content": "Everything is blazingly fast!",
                "resourceRef": inst_id
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "ticket create: {ticket}");
    assert!(ticket["id"].as_i64().is_some());

    // Delete instance
    let (st, _, _) = h
        .req_json(
            Method::DELETE,
            &format!("/api/instances/{inst_id}"),
            Some(&demo_cookie),
            None,
            Some(json!({ "confirm": "rust-test-01" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    h.drain_tasks().await;

    let (st, _, _) = h
        .req_json(
            Method::GET,
            &format!("/api/instances/{inst_id}"),
            Some(&demo_cookie),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let db_status = h
        .state
        .db
        .query_one(
            r#"SELECT "status" FROM "Instance" WHERE "id" = $1"#,
            db_params![inst_id as i32],
        )
        .await
        .unwrap()
        .str("status");
    assert_eq!(db_status, "DELETED");
}

#[tokio::test]
async fn agent_hmac_protocol_registration_and_report() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");

    let node_row = h
        .state
        .db
        .query_one(r#"SELECT "id" FROM "Node" ORDER BY "id" ASC LIMIT 1"#, db_params![])
        .await
        .unwrap();
    let node_id = node_row.i32("id");

    let (install_tok, _) = issue_agent_install_token(&h.state, node_id)
        .await
        .expect("issue install token");

    // Redeem one-time install token via GET /api/agent/install-config
    let cfg_req = Request::builder()
        .method(Method::GET)
        .uri("/api/agent/install-config")
        .header("x-paledove-install-token", &install_tok)
        .body(Body::empty())
        .unwrap();
    let cfg_resp = h.app.clone().oneshot(cfg_req).await.unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    let cfg_txt = String::from_utf8(cfg_resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    let mut parsed_node_id = None;
    let mut parsed_secret = None;
    for line in cfg_txt.lines() {
        if let Some(v) = line.strip_prefix("NODE_ID=") {
            parsed_node_id = v.trim().parse::<i32>().ok();
        }
        if let Some(v) = line.strip_prefix("AGENT_SECRET=") {
            parsed_secret = Some(v.trim().to_string());
        }
    }
    assert_eq!(parsed_node_id, Some(node_id));
    let secret = parsed_secret.expect("AGENT_SECRET");

    let admin = h.login("admin", "AdminPassword123!").await;
    let url = format!("/api/admin/nodes/{node_id}/ksm");
    let (code, _, _) = h.req_json(Method::PUT, &url, None, None, Some(json!({"mode":"on"}))).await;
    assert!(!code.is_success());
    let (code, _, data) = h.req_json(Method::PUT, &url, Some(&admin), None, Some(json!({"mode":"on"}))).await;
    assert_eq!(code, StatusCode::OK, "{data}");
    assert_eq!(data["ksmMode"], "on");

    // Signed POST /api/agent/nodes/report
    let report_body = json!({
        "version": 3,
        "release": "0.9.0",
        "arch": "x86_64",
        "cpu": 12.5,
        "capabilities": ["ksm-v1"],
        "ksm": {"supported":true, "run":0, "savedBytes":8192},
        "load": [0.15, 0.20, 0.18],
        "uptime": 3600,
        "firewall": { "backend": "nftables", "active": true }
    })
    .to_string();
    let ts = Utc::now().timestamp_millis().to_string();
    let nonce = "testnonce1234567890abcdef";
    let path = "/api/agent/nodes/report";
    let sig = hmac_hex(
        &secret,
        &signing_payload("POST", path, &ts, nonce, &body_hash(report_body.as_bytes())),
    );

    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(CONTENT_TYPE, "application/json")
        .header("x-paledove-node", node_id.to_string())
        .header("x-paledove-timestamp", &ts)
        .header("x-paledove-nonce", nonce)
        .header("x-paledove-signature", &sig)
        .body(Body::from(report_body))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let has_resp_sig = resp.headers().contains_key("x-paledove-signature");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(st, StatusCode::OK, "agent report: {body}");
    assert!(has_resp_sig, "expected signed agent response");
    assert_eq!(body["ok"], json!(true));
    assert!(body["interval"].is_number());
    assert_eq!(body["ksm"]["enabled"], true);
    // Old agents must receive a signed empty list and retire their transient overrides.
    let path = "/api/agent/nodes/vm-limits";
    let nonce = "retired-limits-123456";
    let signature = hmac_hex(&secret, &signing_payload("GET", path, &ts, nonce, &body_hash(&[])));
    let req = Request::builder().uri(path)
        .header("x-paledove-node", node_id.to_string())
        .header("x-paledove-timestamp", &ts)
        .header("x-paledove-nonce", nonce)
        .header("x-paledove-signature", signature)
        .body(Body::empty()).unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().contains_key("x-paledove-signature"));
    assert!(resp.into_body().collect().await.unwrap().to_bytes().is_empty());
    let report = get_host_report(&h.state.kv, node_id).await.unwrap();
    assert_eq!(report.ksm.unwrap()["savedBytes"], 8192);
    let (code, _, data) = h.req_json(Method::PUT, &url, Some(&admin), None, Some(json!({"mode":"host"}))).await;
    assert_eq!(code, StatusCode::OK, "{data}");
    assert_eq!(data["ksmMode"], "host");
}

#[tokio::test]
async fn real_dev_db_readonly_copy_and_secret_decryption_compat() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        manifest_dir.join("data").join("dev.db"),
        manifest_dir.join("../server/data/dev.db"),
    ];
    let Some(src_db) = candidates.into_iter().find(|p| p.is_file()) else {
        // No dev.db present in CI/clean checkout
        return;
    };
    let env_candidates = [
        manifest_dir.join(".env"),
        manifest_dir.join("../server/.env"),
    ];
    let app_secret = env_candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|raw| {
            raw.lines().find_map(|line| {
                let l = line.trim();
                let val = l.strip_prefix("APP_SECRET=")?;
                Some(val.trim_matches('"').trim_matches('\'').to_string())
            })
        });

    let dir = TempDir::new().expect("tempdir");
    let dst_db = dir.path().join("dev-copy.db");
    std::fs::copy(&src_db, &dst_db).expect("copy dev.db");

    let cfg = AppConfig {
        node_env: "test".into(),
        database_url: format!("file:{}", dst_db.display()),
        redis_url: "memory://".into(),
        app_secret: app_secret.clone().unwrap_or_else(|| "fallback-secret-123456".into()),
        host: "127.0.0.1".into(),
        port: 0,
        log_level: "warn".into(),
        log_format: "pretty".into(),
        log_requests: false,
        session_ttl_hours: 24,
        cookie_secure: false,
        trust_proxy: false,
        run_api: true,
        run_worker: false,
        panel_url: None,
        base_dir: dir.path().to_path_buf(),
        web_dist: None,
        upload_dir: dir.path().join("uploads"),
        theme_directory: dir.path().join("themes"),
        panel_certificate_directory: dir.path().join("certs"),
        templates_directory: dir.path().join("templates"),
        agent_binary_directory: dir.path().join("agent"),
        agent_release_repository: None,
        agent_release_token: None,
        agent_release_cache_directory: None,
        metrics_interval_sec: 60,
        worker_concurrency: 2,
        is_prod: false,
        memory_redis: true,
        admin_username: "admin".into(),
        admin_email: "admin@example.com".into(),
        admin_password: String::new(),
        seed_demo: false,
    };

    let db = Db::connect(&cfg).await.expect("open copied dev.db");
    db.init_sqlite_schema().await.expect("ensure compat columns");

    let users = db
        .query_all(r#"SELECT "id", "username", "role", "totpSecretEnc" FROM "User""#, db_params![])
        .await
        .expect("query real User table");
    assert!(!users.is_empty(), "expected at least one user in dev.db");

    let nodes = db
        .query_all(
            r#"SELECT "id", "name", "pveTokenSecretEnc", "agentTokenEnc" FROM "Node""#,
            db_params![],
        )
        .await
        .expect("query real Node table");

    if let Some(secret) = app_secret.filter(|s| s.len() >= 16) {
        let crypto = Crypto::new(&secret);
        for u in &users {
            if let Some(enc) = u.opt_str("totpSecretEnc").filter(|s| s.starts_with("v1:")) {
                crypto
                    .decrypt(&enc)
                    .expect("decrypt existing User.totpSecretEnc");
            }
        }
        for n in &nodes {
            if let Some(enc) = n.opt_str("pveTokenSecretEnc").filter(|s| s.starts_with("v1:")) {
                crypto
                    .decrypt(&enc)
                    .expect("decrypt existing Node.pveTokenSecretEnc");
            }
            if let Some(enc) = n.opt_str("agentTokenEnc").filter(|s| s.starts_with("v1:")) {
                crypto
                    .decrypt(&enc)
                    .expect("decrypt existing Node.agentTokenEnc");
            }
        }
    }
}

#[tokio::test]
async fn regression_ssh_keys_string_vpc_member_dto_balance_hydration_and_transfer_cancels_invoices() {
    let mut h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");

    let demo_cookie = h.login("demo", "demo123456").await;
    let admin_cookie = h.login("admin", "AdminPassword123!").await;

    // Enable VPCs and transfers in site settings so user can create VPC & transfer
    let (st, _, _) = h
        .req_json(
            Method::PUT,
            "/api/admin/settings",
            Some(&admin_cookie),
            None,
            Some(json!({ "vpcEnabled": true, "transferEnabled": true })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // Register recipient user bob
    let (st, _, reg_bob) = h
        .req_json(
            Method::POST,
            "/api/auth/register",
            None,
            None,
            Some(json!({
                "email": "bob@example.com",
                "username": "bob",
                "password": "Password123!"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "register bob: {reg_bob}");

    let (_, _, plans) = h
        .req_json(Method::GET, "/api/store/plans", Some(&demo_cookie), None, None)
        .await;
    let plan = &plans.as_array().unwrap()[0];
    let plan_id = plan["id"].as_i64().unwrap();
    let region = plan["regions"][0].as_str().unwrap().to_string();

    let (_, _, images) = h
        .req_json(Method::GET, "/api/store/images", Some(&demo_cookie), None, None)
        .await;
    let image_id = images.as_array().unwrap()[0]["id"].as_i64().unwrap();

    // 1) Order with newline-delimited sshKeys String (matching web/src/components/SshKeys.tsx)
    let ssh_keys_str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl k1@host\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl k2@host";
    let (st, _, inv) = h
        .req_json(
            Method::POST,
            "/api/store/orders",
            Some(&demo_cookie),
            None,
            Some(json!({
                "planId": plan_id,
                "region": region,
                "imageId": image_id,
                "cycle": "MONTHLY",
                "hostname": "ssh-vpc-01",
                "password": "TestPassword123",
                "sshKeys": ssh_keys_str
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "order with string sshKeys: {inv}");
    let inv_id = inv["invoice"]["id"].as_i64().unwrap();

    let (st, _, paid) = h
        .req_json(
            Method::POST,
            &format!("/api/invoices/{inv_id}/pay"),
            Some(&demo_cookie),
            None,
            Some(json!({})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "pay invoice: {paid}");
    let inst_id = paid["invoice"]["instanceId"]
        .as_i64()
        .or_else(|| paid["instanceId"].as_i64())
        .expect("instanceId");
    h.drain_tasks().await;

    // 2) Verify GET /api/billing/logs hydrates `order` details on PURCHASE log
    let (st, _, logs) = h
        .req_json(Method::GET, "/api/billing/logs", Some(&demo_cookie), None, None)
        .await;
    assert_eq!(st, StatusCode::OK, "billing logs: {logs}");
    let purchase_log = logs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == json!("PURCHASE"))
        .expect("PURCHASE balance log");
    assert_eq!(purchase_log["order"]["hostname"], json!("ssh-vpc-01"));
    assert_eq!(purchase_log["order"]["cycle"], json!("MONTHLY"));

    // 3) Create VPC and attach instance -> verify VpcMemberDTO uses `instanceId`
    let inst_row = h
        .state
        .db
        .query_one(
            r#"SELECT "nodeId" FROM "Instance" WHERE "id" = $1"#,
            db_params![inst_id as i32],
        )
        .await
        .unwrap();
    let node_id = inst_row.i32("nodeId");

    let (st, _, vpc) = h
        .req_json(
            Method::POST,
            "/api/vpcs",
            Some(&demo_cookie),
            None,
            Some(json!({ "name": "priv-net", "nodeId": node_id })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "create vpc: {vpc}");
    let vpc_id = vpc["id"].as_i64().unwrap();

    let (st, _, attached) = h
        .req_json(
            Method::POST,
            &format!("/api/vpcs/{vpc_id}/instances"),
            Some(&demo_cookie),
            None,
            Some(json!({ "instanceId": inst_id })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "attach vpc: {attached}");
    let members = attached["vpc"]["members"].as_array().expect("vpc members array");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["instanceId"], json!(inst_id));
    assert!(members[0].get("id").is_none(), "VpcMemberDTO must expose instanceId, not id");

    // 4) Create a pending RENEW invoice, then transfer instance -> invoice must be CANCELED
    let (st, _, renew_inv) = h
        .req_json(
            Method::POST,
            &format!("/api/instances/{inst_id}/renew"),
            Some(&demo_cookie),
            None,
            Some(json!({ "periods": 1 })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "create renew invoice: {renew_inv}");
    let renew_inv_id = renew_inv["invoice"]["id"].as_i64().unwrap();

    let (st, _, xfer) = h
        .req_json(
            Method::POST,
            &format!("/api/instances/{inst_id}/transfer"),
            Some(&demo_cookie),
            None,
            Some(json!({
                "target": "bob",
                "mode": "KEEP",
                "confirm": "ssh-vpc-01"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "transfer instance: {xfer}");

    let inv_status = h
        .state
        .db
        .query_one(
            r#"SELECT "status" FROM "Invoice" WHERE "id" = $1"#,
            db_params![renew_inv_id as i32],
        )
        .await
        .unwrap()
        .str("status");
    assert_eq!(inv_status, "CANCELED", "transfer must cancel pending instance invoices");

    // Paying that canceled invoice must fail
    let (st, _, _) = h
        .req_json(
            Method::POST,
            &format!("/api/invoices/{renew_inv_id}/pay"),
            Some(&demo_cookie),
            None,
            Some(json!({})),
        )
        .await;
    assert_ne!(st, StatusCode::OK);
}

#[tokio::test]
async fn regression_agent_report_float_uptime_and_extended_fields() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");

    let node_id = h
        .state
        .db
        .query_one(r#"SELECT "id" FROM "Node" ORDER BY "id" ASC LIMIT 1"#, db_params![])
        .await
        .unwrap()
        .i32("id");

    let (install_tok, _) = issue_agent_install_token(&h.state, node_id)
        .await
        .expect("issue install token");
    let cfg_req = Request::builder()
        .method(Method::GET)
        .uri("/api/agent/install-config")
        .header("x-paledove-install-token", &install_tok)
        .body(Body::empty())
        .unwrap();
    let cfg_resp = h.app.clone().oneshot(cfg_req).await.unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    let cfg_txt =
        String::from_utf8(cfg_resp.into_body().collect().await.unwrap().to_bytes().to_vec())
            .unwrap();
    let secret = cfg_txt
        .lines()
        .find_map(|l| l.strip_prefix("AGENT_SECRET=").map(|v| v.trim().to_string()))
        .expect("AGENT_SECRET");

    let report_body = json!({
        "version": 3,
        "release": "1.2.3",
        "arch": "x86_64",
        "cpu": 23.456,
        "cores": 16,
        "load": [0.42, 0.35, 0.28],
        "uptime": 12345.67,
        "disk": { "used": 1000, "total": 5000 },
        "pve": { "version": "8.3.2", "node": "pve1" },
        "trafficAccounting": { "active": true, "backend": "nftables" },
        "firewall": { "backend": "nftables", "active": true }
    })
    .to_string();
    let ts = Utc::now().timestamp_millis().to_string();
    let nonce = "floatuptimenonce987654321";
    let path = "/api/agent/nodes/report";
    let sig = hmac_hex(
        &secret,
        &signing_payload("POST", path, &ts, nonce, &body_hash(report_body.as_bytes())),
    );
    let req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(CONTENT_TYPE, "application/json")
        .header("x-paledove-node", node_id.to_string())
        .header("x-paledove-timestamp", &ts)
        .header("x-paledove-nonce", nonce)
        .header("x-paledove-signature", &sig)
        .body(Body::from(report_body))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let rep = get_host_report(&h.state.kv, node_id)
        .await
        .expect("HostReportDTO must deserialize float uptime and extended fields");
    assert!(rep.online);
    assert!((rep.uptime - 12345.67).abs() < 1e-6);
    assert_eq!(rep.cores, Some(16));
    assert!(rep.disk.is_some());
    assert!(rep.pve.is_some());
    assert!(rep.traffic_accounting.is_some());
}

#[tokio::test]
async fn regression_themes_manifest_dollar_escape_and_builtin_open_redirect() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");
    let admin_cookie = h.login("admin", "AdminPassword123!").await;

    // 1) Install a theme directory using theme.json (not paledove-theme.json)
    let theme_dir = h.state.config.theme_directory.join("demo-custom");
    std::fs::create_dir_all(theme_dir.join("dist")).unwrap();
    std::fs::write(
        theme_dir.join("theme.json"),
        json!({
            "name": "Demo Custom",
            "short": "demo-custom",
            "version": "1.0.0",
            "areas": ["public"]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        theme_dir.join("dist").join("index.html"),
        "<!doctype html><html><head><title>PaleDove</title></head><body>Hi</body></html>",
    )
    .unwrap();

    let (st, _, themes) = h
        .req_json(Method::GET, "/api/admin/themes", Some(&admin_cookie), None, None)
        .await;
    assert_eq!(st, StatusCode::OK, "list themes: {themes}");
    let found = themes["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["short"] == json!("demo-custom"));
    assert!(found, "theme.json directory must be discovered: {themes}");

    // 2) Render entry HTML with `$1`, `$&`, `$$` in customTitle & customCss -> must NOT regex-expand
    h.state
        .settings
        .set_setting(
            "themes",
            json!({
                "customTitle": "Price $100 $& Deal",
                "customCss": "body::after { content: '$1 $& $$'; }"
            }),
        )
        .await
        .unwrap();
    let rendered = render_entry_html(
        &h.state,
        &theme_dir.join("dist").join("index.html"),
        Some("public"),
        Some("demo-custom"),
    )
    .await
    .expect("render_entry_html");
    assert!(
        rendered.contains("<title>Price $100 $&amp; Deal</title>"),
        "customTitle dollar patterns corrupted: {rendered}"
    );
    assert!(
        rendered.contains("content: '$1 $& $$';"),
        "customCss dollar patterns corrupted: {rendered}"
    );

    // 3) Open redirect protection on /__builtin/
    let req = Request::builder()
        .method(Method::GET)
        .uri("/__builtin/%5Cevil.com")
        .body(Body::empty())
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    let loc = resp
        .headers()
        .get(axum::http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(loc, "/admin/themes", "backslash open redirect must fall back: {loc}");

    let req2 = Request::builder()
        .method(Method::GET)
        .uri("/__builtin///evil.com")
        .body(Body::empty())
        .unwrap();
    let resp2 = h.app.clone().oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::FOUND);
    let loc2 = resp2
        .headers()
        .get(axum::http::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        loc2.starts_with('/') && !loc2.starts_with("//") && !loc2.contains('\\'),
        "redirect must be safe same-origin path: {loc2}"
    );
}

#[tokio::test]
async fn regression_aff_logs_admin_negative_balance_and_overdraft_guard() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");
    let admin_cookie = h.login("admin", "AdminPassword123!").await;

    // 1) Admin affiliate logs type whitelist accepts EARN, REVOKE, WITHDRAW
    for ty in ["EARN", "REVOKE", "WITHDRAW"] {
        let (st, _, body) = h
            .req_json(
                Method::GET,
                &format!("/api/admin/aff/logs?type={ty}"),
                Some(&admin_cookie),
                None,
                None,
            )
            .await;
        assert_eq!(st, StatusCode::OK, "aff logs type={ty}: {body}");
    }

    // 2) Register zero-balance user -> user debit fails with 402 & localized message; admin negative adjust succeeds
    let (st, _, reg) = h
        .req_json(
            Method::POST,
            "/api/auth/register",
            None,
            None,
            Some(json!({
                "email": "carol@example.com",
                "username": "carol",
                "password": "Password123!"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let carol_id = reg["user"]["id"].as_i64().unwrap() as i32;

    let mut tx = h.state.db.begin().await.unwrap();
    let err = change_balance_tx(&mut tx, carol_id, Decimal::new(-1000, 2), "PURCHASE", "overdraft")
        .await
        .expect_err("user overdraft must fail");
    let _ = tx.rollback().await;
    assert_eq!(err.status, StatusCode::PAYMENT_REQUIRED);
    assert_ne!(err.message, "err.insufficientBalance", "must resolve i18n key");

    let (st, _, adj) = h
        .req_json(
            Method::POST,
            &format!("/api/admin/users/{carol_id}/balance"),
            Some(&admin_cookie),
            None,
            Some(json!({ "amount": "-25.50", "type": "ADJUST", "description": "chargeback" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "admin negative adjust: {adj}");
    assert_eq!(adj["balance"], json!("-25.50"));
}

#[test]
fn regression_heleket_preserve_order_and_unlimited_bandwidth_throttle() {
    // 1) Heleket webhook verification with keys in non-alphabetical wire order
    let api_key = "test-heleket-secret-key";
    let unsigned = r#"{"uuid":"inv-1","order_id":"ord-99","amount":"12.50","currency":"USDT","status":"paid"}"#;
    let sign = heleket_sign(unsigned, api_key);
    let wire = format!(
        r#"{{"uuid":"inv-1","order_id":"ord-99","amount":"12.50","currency":"USDT","status":"paid","sign":"{sign}"}}"#
    );
    let parsed: Value = serde_json::from_str(&wire).unwrap();
    assert!(
        verify_heleket_webhook(&parsed, api_key),
        "Heleket webhook signature must preserve JSON key order"
    );

    // 2) Throttling works even when plan bandwidthOut/bandwidthIn == 0 (unlimited)
    let mut inst = InstanceRow {
        id: 1,
        name: "ct-1".into(),
        vmid: Some(100),
        hostname: "ct-1".into(),
        user_id: 1,
        plan_id: None,
        node_id: 1,
        image_id: None,
        r#type: "LXC_NAT".into(),
        status: "RUNNING".into(),
        suspend_reason: None,
        suspend_note: None,
        cpu: 1,
        cpu_allowance: None,
        cpu_priority: None,
        process_limit: None,
        memory: 512,
        swap: 0,
        swap_enabled: false,
        egress_id: None,
        disk: 10,
        disk_read: 0,
        disk_write: 0,
        disk_read_iops: 0,
        disk_write_iops: 0,
        resource_protection: None,
        protection_state: Default::default(),
        protection_runtime: None,
        bandwidth_in: 0,
        bandwidth_out: 0,
        traffic: 100,
        traffic_mode: "BOTH".into(),
        over_limit_action: "THROTTLE".into(),
        throttle_rate: 10,
        traffic_reset_price: None,
        port_limit: 10,
        site_limit: 5,
        snapshot_limit: 2,
        storage_pool: None,
        privileged: false,
        nesting: false,
        boot: None,
        private_ip: None,
        ipv6: None,
        public_ipv6: None,
        ipv6_prefixes: None,
        mac_address: None,
        ssh_port: None,
        root_password: None,
        traffic_in: 0,
        traffic_out: 0,
        traffic_throttled: true,
        last_rx_counter: 0,
        last_tx_counter: 0,
        traffic_counters: None,
        traffic_anchor_day: 1,
        traffic_reset_at: Utc::now(),
        billing_cycle: "MONTHLY".into(),
        price: Decimal::ZERO,
        night_renew_price: None,
        expires_at: Utc::now(),
        auto_renew: false,
        vpc_id: None,
        vpc_ip: None,
        coupon_id: None,
        remark: None,
        last_error: None,
        provisioned_at: None,
        last_reinstall_at: None,
        free_switch_at: None,
        node_switched_at: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        deleted_at: None,
    };
    assert_eq!(nic_rate_mbs(&inst), Some(1.25));
    inst.traffic_throttled = false;
    assert_eq!(nic_rate_mbs(&inst), None);
}

#[tokio::test]
async fn protection_plan_to_mock_pve_and_recovery() {
    use paledove_server::services::{
        metrics::collect_node,
        models::{find_instance_by_id, find_node_by_id},
    };
    let mut h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    h.state.db.init_sqlite_schema().await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let demo = h.login("demo", "demo123456").await;
    let (_, _, plans) = h
        .req_json(Method::GET, "/api/store/plans", Some(&demo), None, None)
        .await;
    let plan = plans
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["type"] == "KVM_NAT")
        .unwrap();
    let id = plan["id"].as_i64().unwrap();
    let plan_url = format!("/api/admin/plans/{id}");
    for body in [
        json!({"cpuAllowance": -1}), json!({"cpuAllowance": 101}), json!({"cpuAllowance": 1.5}),
        json!({"cpuPriority": 11}), json!({"cpuPriority": -1}), json!({"cpu": 0}),
        json!({"cpu": 200, "cpuAllowance": 75}),
    ] {
        assert_eq!(h.req_json(Method::PATCH, &plan_url, Some(&admin), None, Some(body)).await.0, StatusCode::BAD_REQUEST);
    }
    let rule = |limit| {
        json!({
            "enabled":true, "threshold":90, "durationMinutes":1, "limit":limit, "recoveryMinutes":30
        })
    };
    let rules = json!({"cpu":rule(20), "disk":rule(5), "network":rule(10)});
    let (status, _, _) = h
        .req_json(
            Method::PATCH,
            &plan_url,
            Some(&admin),
            None,
            Some(json!({"resourceProtection":rules})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "must have a disk rate baseline"
    );
    let (status, _, saved) = h
        .req_json(
            Method::PATCH,
            &plan_url,
            Some(&admin),
            None,
            Some(json!({"diskRead":50, "diskWrite":3, "resourceProtection":rules})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["resourceProtection"], rules);
    let image_id = h
        .state
        .db
        .query_one(
            r#"SELECT "id" FROM "Image" WHERE "forVm" = true LIMIT 1"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let (status, _, invoice) = h
        .req_json(
            Method::POST,
            "/api/store/orders",
            Some(&demo),
            None,
            Some(json!({
                "planId":id, "region":plan["regions"][0], "imageId":image_id, "cycle":"MONTHLY",
                "hostname":"auto-protection", "password":"TestPassword123"
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{invoice}");
    let inv_id = invoice["invoice"]["id"].as_i64().unwrap();
    let (status, _, paid) = h
        .req_json(
            Method::POST,
            &format!("/api/invoices/{inv_id}/pay"),
            Some(&demo),
            None,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    let inst_id = paid["invoice"]["instanceId"]
        .as_i64()
        .or_else(|| paid["instanceId"].as_i64())
        .unwrap() as i32;
    h.drain_tasks().await;
    let inst = find_instance_by_id(&h.state.db, inst_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inst.status, "RUNNING", "{:?}", inst.last_error);
    assert_eq!(inst.resource_protection, Some(rules.clone()));
    let node = find_node_by_id(&h.state.db, inst.node_id)
        .await
        .unwrap()
        .unwrap();
    let pve = h.state.pve.get(&node.to_conn()).await;
    let rf = inst.pve_ref();
    let mock_key = format!("mock-pve:{}", pve.endpoint());
    let guest = inst.vmid.unwrap().to_string();
    let read_json = |key: String| {
        let kv = h.state.kv.clone();
        async move { serde_json::from_str::<Value>(&kv.get(&key).await.unwrap().unwrap()).unwrap() }
    };
    let mut mock = read_json(mock_key.clone()).await;
    let vm = &mut mock["guests"][&guest];
    vm["cpu_ratio"] = json!(0.95);
    vm["config"]["scsi1"] = json!("local-lvm:vm-data,size=8G,backup=0,iops_wr=100");
    vm["config"]["net2"] = json!("virtio,bridge=vmbr9,rate=25");
    h.state.kv.set(&mock_key, &mock.to_string()).await.unwrap();
    collect_node(&h.state, &node).await.unwrap();
    let sample_key = format!("protection:sample:{inst_id}");
    // net2 is a private network. Simulate two consecutive intervals of
    // public-v1 counters so the rate comes from eth0 alone.
    let traffic_key = paledove_server::services::agent::host_traffic::host_traffic_key(inst_id);
    let public_pair = |now: i64, bytes: i64| {
        let point = |t: i64, tx: i64| json!({
            "t": t, "name": inst.name,
            "interfaces": {"eth0": {"generation":"test", "rx":0, "tx":tx}}
        });
        json!({
            "prev": point(now - 10_000, bytes - 125_000_000),
            "cur": point(now, bytes)
        }).to_string()
    };
    let now = Utc::now().timestamp_millis();
    let mut first = read_json(sample_key.clone()).await;
    first["at"] = json!(now - 10_000);
    h.state.kv.set(&sample_key, &first.to_string()).await.unwrap();
    h.state.kv.set(&traffic_key, &public_pair(now, 125_000_000)).await.unwrap();
    collect_node(&h.state, &node).await.unwrap();
    let mut sample = read_json(sample_key.clone()).await;
    // Advance one consecutive interval without waiting a minute in real time.
    let start = Utc::now().timestamp_millis() - 61_000;
    sample["at"] = json!(start);
    sample["since"][0] = json!(start);
    assert!(sample["since"][2].is_number(), "public traffic should start the timer");
    sample["since"][2] = json!(start);
    h.state.kv.set(&traffic_key, &public_pair(Utc::now().timestamp_millis(), 250_000_000)).await.unwrap();
    h.state
        .kv
        .set(&sample_key, &sample.to_string())
        .await
        .unwrap();
    mock["guests"][&guest]["disk_read"] = json!(3200_i64 * 1_048_576);
    h.state.kv.set(&mock_key, &mock.to_string()).await.unwrap();
    collect_node(&h.state, &node).await.unwrap();
    let cfg = pve.get_instance(&rf).await.unwrap().config;
    assert_eq!(cfg["cpulimit"], json!(0.4));
    assert!(cfg["net0"].as_str().unwrap().contains("rate=1.25"));
    assert_eq!(cfg["net2"], "virtio,bridge=vmbr9,rate=25");
    assert!(cfg["scsi0"].as_str().unwrap().contains("mbps_rd=5"));
    assert_eq!(
        cfg["scsi1"],
        "local-lvm:vm-data,size=8G,backup=0,iops_wr=100,mbps_rd=5,mbps_wr=3"
    );
    assert_eq!(cfg["cpuunits"], 100);
    let active = find_instance_by_id(&h.state.db, inst_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.cpu_allowance, None);
    assert_eq!(active.disk_read, 50);
    assert_eq!(active.bandwidth_out, 100);
    assert!(active.protection_state.network.is_some());
    // Remove the transient sample, expire CPU and disk, and disable network via the admin API.
    h.state.kv.del(&sample_key).await.unwrap();
    let mut expired = json!(active.protection_state);
    expired["cpu"]["until"] = json!(1);
    expired["disk"]["until"] = json!(1);
    h.state
        .db
        .execute(
            r#"UPDATE "Instance" SET "protectionState"=$1, "trafficThrottled"=true WHERE "id"=$2"#,
            db_params![expired, inst_id],
        )
        .await
        .unwrap();
    let mut edited = rules.clone();
    edited["network"]["enabled"] = json!(false);
    let (status, _, updated) = h
        .req_json(
            Method::PATCH,
            &format!("/api/admin/instances/{inst_id}"),
            Some(&admin),
            None,
            Some(json!({"resourceProtection":edited})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["resourceProtection"], edited);
    // Refuse a VMID that no longer belongs to this panel instance.
    let mut mock = read_json(mock_key.clone()).await;
    let desc = mock["guests"][&guest]["config"]["description"].take();
    mock["guests"][&guest]["config"]["description"] = json!("paledove-id: 999999");
    h.state.kv.set(&mock_key, &mock.to_string()).await.unwrap();
    collect_node(&h.state, &node).await.unwrap();
    assert_eq!(
        pve.get_instance(&rf).await.unwrap().config["cpulimit"],
        json!(0.4)
    );
    mock["guests"][&guest]["config"]["description"] = desc;
    h.state.kv.set(&mock_key, &mock.to_string()).await.unwrap();
    collect_node(&h.state, &node).await.unwrap();
    let cfg = pve.get_instance(&rf).await.unwrap().config;
    assert_eq!(cfg["cpulimit"], json!(0.0));
    assert!(
        cfg["net0"].as_str().unwrap().contains("rate=0.25"),
        "monthly limit retained"
    );
    assert!(cfg["scsi0"].as_str().unwrap().contains("mbps_rd=50"));
    assert!(cfg["scsi1"].as_str().unwrap().contains("mbps_wr=3"));
    assert!(find_instance_by_id(&h.state.db, inst_id)
        .await
        .unwrap()
        .unwrap()
        .protection_state
        .is_empty());
    // KSM permission belongs to the guest, independent of host KSM policy.
    let ksm = format!("/api/admin/instances/{inst_id}/ksm");
    assert_eq!(h.req_json(Method::GET, &ksm, None, None, None).await.0, StatusCode::UNAUTHORIZED);
    let (status, _, data) = h.req_json(Method::GET, &ksm, Some(&admin), None, None).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["allow"], true);
    let (status, _, data) = h.req_json(Method::PUT, &ksm, Some(&admin), None, Some(json!({"allow":false}))).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let mut expected_cfg = pve.get_instance(&rf).await.unwrap().config;
    assert_eq!(expected_cfg["allow-ksm"], 0);
    expected_cfg.insert("net0".into(), json!("virtio,bridge=vmbr0,tag=22,firewall=1"));
    pve.update_config(&rf, [("net0".into(), expected_cfg["net0"].clone())].into(), &[]).await.unwrap();
    // Apply and clear a live CPU cap without any host agent.
    let url = format!("/api/admin/instances/{inst_id}");
    for (allowance, priority, expected, weight) in [
        (Some(1), Some(0), 0.02, 1),
        (Some(75), Some(4), 1.5, 40),
        (Some(100), None, 2.0, 100),
        (None, None, 0.0, 100),
    ] {
        let body = json!({"cpuAllowance": allowance, "cpuPriority": priority, "resourceProtection": null});
        let (status, _, data) = h.req_json(Method::PATCH, &url, Some(&admin), None, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{data}");
        h.drain_tasks().await;
        let cfg = pve.get_instance(&rf).await.unwrap().config;
        assert_eq!(cfg["cpulimit"].as_f64(), Some(expected));
        assert_eq!(cfg["cpuunits"], weight);
        for (k, v) in &expected_cfg {
            if k != "cpuunits" && k != "cpulimit" && k != "digest" {
                assert_eq!(cfg.get(k), Some(v), "CPU update changed {k}");
            }
        }
        assert_eq!(cfg["net2"], "virtio,bridge=vmbr9,rate=25");
    }

    let batch = "/api/admin/instances/batch";
    for (pct, expected_ok) in [(0, 0), (25, 1)] {
        let payload = json!({"ids":[inst_id],"action":"config","config":{"cpu":4,"cpuAllowance":pct,"cpuPriority":7}});
        let (status, _, data) = h.req_json(Method::POST, batch, Some(&admin), None, Some(payload)).await;
        assert_eq!(status, StatusCode::OK, "{data}");
        assert_eq!(data["ok"], expected_ok, "{data}");
        h.drain_tasks().await;
    }
    let cfg = pve.get_instance(&rf).await.unwrap().config;
    assert_eq!(cfg["cpulimit"].as_f64(), Some(1.0));
    assert_eq!(cfg["cpuunits"], 70);
    assert_eq!(cfg["cores"], 4);
    assert_eq!(cfg["net0"], expected_cfg["net0"]);
    pve.update_config(&rf, [("description".into(), json!("unmanaged"))].into(), &[]).await.unwrap();
    let (status, _, _) = h.req_json(Method::PUT, &ksm, Some(&admin), None, Some(json!({"allow":true}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(pve.get_instance(&rf).await.unwrap().config["allow-ksm"], 0);
}

#[tokio::test]
async fn protection_http_metrics_requests_full_qemu_status_only_when_needed() {
    use axum::{extract::RawQuery, routing::get, Json};
    use paledove_server::pve::NodeConn;
    let h = TestHarness::new(false).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router=Router::new()
        .route("/api2/json/nodes/pve/lxc",get(||async {Json(json!({"data":[]}))}))
        .route("/api2/json/nodes/pve/qemu",get(|RawQuery(query):RawQuery|async move {
            let mut vm=json!({"vmid":104, "cpu":0.93, "status":"running", "netin":42, "netout":72});
            if query.as_deref()==Some("full=1") {
                vm["diskread"]=json!(5_000_000_000_i64);
                vm["diskwrite"]=json!(7_000_000_000_i64);
                vm["nics"]=json!({
                    "tap104i0":{"netin":10,"netout":20},
                    "tap104i1":{"netin":11,"netout":12},
                    "tap104i2":{"netin":5_000_000_000_i64,"netout":8_000_000_000_i64}
                });
            }
            Json(json!({"data":[vm]}))
        }))
        .route("/api2/json/nodes/pve/qemu/104/config",get(||async {
            Json(json!({"data":{"description":"paledove-id: 4\npaledove-name: vm4","scsi0":"local:disk,size=10G"}}))
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = h
        .state
        .pve
        .get(&NodeConn {
            id: 1,
            endpoint: format!("http://{addr}"),
            pve_node: "pve".into(),
            pve_token_id: "test@pve!local".into(),
            pve_token_secret_enc: None,
            server_fingerprint: None,
        })
        .await;
    let basic = client.list_metrics(false).await.unwrap();
    assert_eq!(basic.len(), 1);
    assert_eq!(basic[0].state.as_ref().unwrap().disk_read_bytes, None);
    let full = client.list_metrics(true).await.unwrap();
    assert_eq!(full.len(), 1);
    let state = full[0].state.as_ref().unwrap();
    assert_eq!(state.disk_read_bytes, Some(5_000_000_000));
    assert_eq!(state.disk_write_bytes, Some(7_000_000_000));
    assert_eq!(state.nic_bytes.as_ref().unwrap()["tap104i0"], [10,20]);
    assert_eq!(state.nic_bytes.as_ref().unwrap()["tap104i2"], [5_000_000_000,8_000_000_000]);
    assert_eq!(state.cpu_ratio, Some(0.93));
    server.abort();
}

#[tokio::test]
async fn new_nodes_default_to_native_traffic() {
    use paledove_server::services::models::find_node_by_id;
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let (status, _, data) = h.req_json(Method::POST, "/api/admin/nodes", Some(&admin), None,
        Some(json!({"name":"native-test", "country":"US", "address":"mock://native", "installAgent":false}))).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    let id = data["node"]["id"].as_i64().unwrap() as i32;
    let node = find_node_by_id(&h.state.db, id).await.unwrap().unwrap();
    assert_eq!(node.traffic_source, "pve");
    assert!(!node.install_agent);
}

#[tokio::test]
async fn native_pve_http_cpu_ksm_and_netstat() {
    use axum::{extract::Path, routing::get, Json};
    use paledove_server::pve::{types::PveRef, NodeConn};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let h = TestHarness::new(false).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let hits = count.clone();
    let router = Router::new()
        .route("/api2/json/nodes/pve/status", get(|| async {
            Json(json!({"data":{"cpu":0.125,"ksm":{"shared":"4194304"}}}))
        }))
        .route("/api2/json/nodes/pve/lxc", get(|| async {
            Json(json!({"data":[{"vmid":"101","status":"running","netin":9000000,"netout":9000000}]}))
        }))
        .route("/api2/json/nodes/pve/qemu", get(|| async {
            Json(json!({"data":[{"vmid":102,"status":"running"}]}))
        }))
        .route("/api2/json/nodes/pve/netstat", get(move || {
            let n = hits.fetch_add(1, Ordering::SeqCst);
            async move {
                let mut rows = json!([
                    {"vmid":"101","dev":"net0","in":"4294967296","out":300},
                    {"vmid":101,"dev":"net1","in":200,"out":"100"},
                    {"vmid":101,"dev":"net2","in":9000000,"out":9000000},
                    {"vmid":102,"dev":"net0","in":10,"out":20},
                    {"vmid":"101x","dev":"net0","in":10,"out":20}
                ]);
                match n {
                    0 => (),
                    1 => rows[1]["in"] = json!(-1),
                    2 => rows[1]["in"] = json!(0.5),
                    3 => rows[2]["dev"] = json!("net0"),
                    4 => return (StatusCode::FORBIDDEN, Json(json!({}))),
                    _ => return (StatusCode::NOT_FOUND, Json(json!({}))),
                }
                (StatusCode::OK, Json(json!({"data":rows})))
            }
        }))
        .route("/api2/json/nodes/pve/{kind}/{id}/config", get(|Path((kind, _)): Path<(String, i32)>| async move {
            let cfg = if kind == "lxc" {
                json!({"net0":"eth0","net1":"eth1","net2":"vpc"})
            } else {
                json!({"net0":"virtio"})
            };
            Json(json!({"data":cfg}))
        }).put(|Path((kind, id)): Path<(String, i32)>, Json(body): Json<Value>| async move {
            assert!(matches!((kind.as_str(), id), ("lxc", 101) | ("qemu", 102)));
            assert_eq!(body, json!({"cpulimit":0.01,"cpuunits":1}));
            Json(json!({"data": if kind == "lxc" { Some("UPID:test") } else { None }}))
        }))
        .route("/api2/json/nodes/pve/tasks/{upid}/status", get(|| async {
            Json(json!({"data":{"status":"stopped","exitstatus":"test failure"}}))
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = h.state.pve.get(&NodeConn {
        id: 1,
        endpoint: format!("http://{addr}"),
        pve_node: "pve".into(),
        pve_token_id: "test@pve!local".into(),
        pve_token_secret_enc: None,
        server_fingerprint: None,
    }).await;
    let res = client.get_resources().await.unwrap();
    assert_eq!(res.cpu_percent, Some(12.5));
    assert_eq!(res.ksm_shared, Some(4194304));
    client.list_metrics(false).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let full = client.list_metrics(true).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let lxc = full[0].state.as_ref().unwrap().nic_bytes.as_ref().unwrap();
    assert_eq!(lxc.len(), 2);
    assert_eq!(lxc["veth101i0"], [4294967296, 300]);
    assert_eq!(lxc["veth101i1"], [200, 100]);
    assert_eq!(full[1].state.as_ref().unwrap().nic_bytes.as_ref().unwrap()["tap102i0"], [10, 20]);
    for _ in 0..5 {
        let guests = client.list_metrics(true).await.unwrap();
        assert!(guests[0].state.as_ref().unwrap().nic_bytes.is_none());
    }
    for (id, ty) in [(101,"LXC_NAT"),(102,"KVM_NAT")] {
        let rf = PveRef::from_instance(Some(id), "", ty);
        let set = [("cpulimit".into(), json!(0.01)), ("cpuunits".into(), json!(1))].into();
        let result = client.update_config(&rf, set, &[]).await;
        if id == 101 {
            assert_eq!(result.unwrap_err().message, "test failure");
        } else {
            result.unwrap();
        }
    }
    server.abort();
}

#[tokio::test]
async fn public_traffic_ignores_vpc_daily_quota_and_bandwidth_cap() {
    use paledove_server::services::{
        agent::host_traffic::{
            host_traffic_key, save_host_traffic, traffic_targets, HostTrafficSample,
        },
        metrics::collect_node,
        models::{find_instance_by_id, find_node_by_id},
    };
    let mut h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let db = &h.state.db;
    let node_id=db.query_one(r#"SELECT "id" FROM "Node" WHERE "networkMode" IN ('NAT','NAT_IPV6') ORDER BY "id" LIMIT 1"#,db_params![]).await.unwrap().i32("id");
    let user_id = db
        .query_one(
            r#"SELECT "id" FROM "User" WHERE "username"='demo'"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let image_id = db
        .query_one(
            r#"SELECT "id" FROM "Image" WHERE "forContainer"=true ORDER BY "id" LIMIT 1"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let (code,_,data)=h.req_json(Method::POST,"/api/admin/instances",Some(&admin),None,Some(json!({
        "userId":user_id, "nodeId":node_id, "imageId":image_id, "type":"LXC_NAT",
        "hostname":"vpc-traffic", "bandwidthIn":100,"bandwidthOut":100,"traffic":1,"trafficMode":"BOTH",
        "expiresAt":(Utc::now()+chrono::Duration::days(5)).to_rfc3339(),
        "resourceProtection":{"network":{"enabled":true,"threshold":90,"limit":10,"durationMinutes":1,"recoveryMinutes":30}}
    }))).await;
    assert_eq!(code, StatusCode::OK, "{data}");
    let id = data["instanceId"].as_i64().unwrap() as i32;
    h.drain_tasks().await;
    let db = &h.state.db;
    let inst = find_instance_by_id(db, id).await.unwrap().unwrap();
    assert_eq!(inst.status, "RUNNING", "{:?}", inst.last_error);
    let vpc = db
        .query_one(
            r#"INSERT INTO "Vpc" ("userId","nodeId","name","cidr","network","createdAt")
        VALUES ($1,$2,'network-test','10.235.77.0/24','vmbr9999',$3) RETURNING "id""#,
            db_params![user_id, node_id, Utc::now()],
        )
        .await
        .unwrap()
        .i32("id");
    db.execute(
        r#"UPDATE "Instance" SET "vpcId"=$1, "vpcIp"='10.235.77.2' WHERE "id"=$2"#,
        db_params![vpc, id],
    )
    .await
    .unwrap();
    let targets = traffic_targets(&h.state, node_id, "pve").await.unwrap();
    assert!(targets["excludeCidrs"]
        .as_array()
        .unwrap()
        .contains(&json!("10.235.77.0/24")));
    let sample = |n: i64| -> HostTrafficSample {
        serde_json::from_value(json!({
            "name":inst.name,"scope":"public-v1","interfaces":{
                "eth0":{"generation":"a","rx":n*10,"tx":n*20},
                "eth1":{"generation":"b","rx":n*3,"tx":n*4},
                "eth2":{"generation":"c","rx":n*3_000_000_000_i64,"tx":n*2_000_000_000_i64},
                "net2":{"generation":"d","rx":n*3_000_000_000_i64,"tx":n*2_000_000_000_i64},
                "total":{"generation":"e","rx":n*3_000_000_000_i64,"tx":n*2_000_000_000_i64}
            }
        }))
        .unwrap()
    };
    for n in [1, 2, 2] {
        save_host_traffic(&h.state, node_id, vec![sample(n)], n * 10000)
            .await
            .unwrap();
    }
    let updated = find_instance_by_id(db, id).await.unwrap().unwrap();
    assert_eq!((updated.traffic_in, updated.traffic_out), (13, 24));
    assert!(!updated.traffic_throttled);
    let daily = db
        .query_one(
            r#"SELECT "rx","tx" FROM "TrafficDaily" WHERE "instanceId"=$1"#,
            db_params![id],
        )
        .await
        .unwrap();
    assert_eq!((daily.i64("rx"), daily.i64("tx")), (13, 24));
    // Agent offline: a large PVE aggregate may be entirely private traffic.
    h.state.kv.del(&host_traffic_key(id)).await.unwrap();
    let node = find_node_by_id(db, node_id).await.unwrap().unwrap();
    let pve = h.state.pve.get(&node.to_conn()).await;
    let mock_key = format!("mock-pve:{}", pve.endpoint());
    let read = |key: String| {
        let kv = h.state.kv.clone();
        async move { serde_json::from_str::<Value>(&kv.get(&key).await.unwrap().unwrap()).unwrap() }
    };
    collect_node(&h.state, &node).await.unwrap();
    let key = format!("protection:sample:{id}");
    let mut previous = read(key.clone()).await;
    previous["at"] = json!(Utc::now().timestamp_millis() - 61_000);
    h.state.kv.set(&key, &previous.to_string()).await.unwrap();
    let mut mock = read(mock_key.clone()).await;
    mock["guests"][inst.vmid.unwrap().to_string()]["rx"] = json!(3_000_000_000_i64);
    h.state.kv.set(&mock_key, &mock.to_string()).await.unwrap();
    collect_node(&h.state, &node).await.unwrap();
    let after = find_instance_by_id(db, id).await.unwrap().unwrap();
    assert!(after.protection_state.network.is_none());
    assert_eq!((after.traffic_in, after.traffic_out), (13, 24));
}

#[tokio::test]
async fn pve_only_traffic_separates_vpc_and_never_double_charges() {
    use paledove_server::services::{
        agent::host_traffic::{save_host_traffic, HostTrafficSample},
        metrics::collect_node,
        models::{find_instance_by_id, find_node_by_id},
    };
    let mut h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let db = &h.state.db;
    let node_id = db
        .query_one(
            r#"SELECT "id" FROM "Node" WHERE "networkMode"='NAT' LIMIT 1"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let user_id = db
        .query_one(
            r#"SELECT "id" FROM "User" WHERE "username"='demo'"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let image_id = db
        .query_one(
            r#"SELECT "id" FROM "Image" WHERE "forVm"=true LIMIT 1"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let url = format!("/api/admin/nodes/{node_id}/traffic-source");
    let (bad, _, _) = h
        .req_json(
            Method::PUT,
            &url,
            Some(&admin),
            None,
            Some(json!({"source":"total"})),
        )
        .await;
    assert_eq!(bad, StatusCode::BAD_REQUEST);
    let (code, _, v) = h
        .req_json(
            Method::PUT,
            &url,
            Some(&admin),
            None,
            Some(json!({"source":"pve"})),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let (code,_,data)=h.req_json(Method::POST,"/api/admin/instances",Some(&admin),None,Some(json!({
        "userId":user_id,"nodeId":node_id,"imageId":image_id,"type":"KVM_NAT","trafficMode":"BOTH",
        "hostname":"native-traffic","bandwidthIn":100,"bandwidthOut":100,"traffic":1,
        "expiresAt":(Utc::now()+chrono::Duration::days(5)).to_rfc3339(),
        "resourceProtection":{"network":{"enabled":true,"threshold":90,"limit":10,"durationMinutes":1,"recoveryMinutes":30}}
    }))).await;
    assert_eq!(code, StatusCode::OK, "{data}");
    let id = data["instanceId"].as_i64().unwrap() as i32;
    h.drain_tasks().await;
    let db = &h.state.db;
    let inst = find_instance_by_id(db, id).await.unwrap().unwrap();
    let node = find_node_by_id(db, node_id).await.unwrap().unwrap();
    assert_eq!(node.traffic_source, "pve");
    let pve = h.state.pve.get(&node.to_conn()).await;
    let key = format!("mock-pve:{}", pve.endpoint());
    let vmid = inst.vmid.unwrap();
    let mut mock =
        serde_json::from_str::<Value>(&h.state.kv.get(&key).await.unwrap().unwrap()).unwrap();
    let guest = &mut mock["guests"][vmid.to_string()];
    guest["config"]["net1"] = json!("virtio,bridge=vmbr0");
    guest["config"]["net2"] = json!("virtio,bridge=vmbr1001");
    let nics = |rx: i64, tx: i64, private: i64| {
        json!({
            (format!("tap{vmid}i0")):[rx,tx],
            (format!("tap{vmid}i1")):[rx/2,tx/2],
            (format!("tap{vmid}i2")):[private,private],
            "tap999999i0":[private,private]
        })
    };
    let sample = |data: Value| {
        let kv = h.state.kv.clone();
        let key = key.clone();
        let state = h.state.clone();
        let node = node.clone();
        async move {
            kv.set(&key, &data.to_string()).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(4)).await;
            collect_node(&state, &node).await.unwrap();
            find_instance_by_id(&state.db, id).await.unwrap().unwrap()
        }
    };
    mock["guests"][vmid.to_string()]["nic_bytes"] = nics(1000, 2000, 5000);
    let first = sample(mock.clone()).await;
    assert_eq!((first.traffic_in, first.traffic_out), (0, 0));
    mock["guests"][vmid.to_string()]["rx"] = json!(60_000_000_000_i64);
    mock["guests"][vmid.to_string()]["nic_bytes"] = nics(1000, 2000, 60_000_000_000);
    let private = sample(mock.clone()).await;
    assert_eq!((private.traffic_in, private.traffic_out), (0, 0));
    assert!(!private.traffic_throttled);
    mock["guests"][vmid.to_string()]["nic_bytes"] = nics(1200, 2400, 90_000_000_000);
    let public = sample(mock.clone()).await;
    assert_eq!((public.traffic_in, public.traffic_out), (300, 600));
    let agent:HostTrafficSample=serde_json::from_value(json!({
        "name":inst.name,"scope":"public-v1","interfaces":{"eth0":{"generation":"a","rx":8888,"tx":9999}}
    })).unwrap();
    save_host_traffic(
        &h.state,
        node_id,
        vec![agent],
        Utc::now().timestamp_millis() + 1000,
    )
    .await
    .unwrap();
    let same = sample(mock.clone()).await;
    assert_eq!((same.traffic_in, same.traffic_out), (300, 600));
    mock["guests"][vmid.to_string()]["nic_bytes"] = Value::Null;
    let paused = sample(mock.clone()).await;
    assert_eq!(paused.traffic_in, 300);
    let (_, _, res) = h
        .req_json(
            Method::GET,
            &format!("/api/admin/nodes/{node_id}/resources"),
            Some(&admin),
            None,
            None,
        )
        .await;
    assert_eq!(res["trafficSource"], "pve", "{res}");
    assert_eq!(res["trafficPaused"], json!([id]));
    mock["guests"][vmid.to_string()]["nic_bytes"] = nics(9000, 12000, 120_000_000_000);
    let resumed = sample(mock.clone()).await;
    assert_eq!((resumed.traffic_in, resumed.traffic_out), (300, 600));
    mock["guests"][vmid.to_string()]["nic_bytes"] = nics(10, 10, 130_000_000_000);
    let reset = sample(mock.clone()).await;
    assert_eq!((reset.traffic_in, reset.traffic_out), (300, 600));
    let daily = db
        .query_one(
            r#"SELECT "rx","tx" FROM "TrafficDaily" WHERE "instanceId"=$1"#,
            db_params![id],
        )
        .await
        .unwrap();
    assert_eq!((daily.i64("rx"), daily.i64("tx")), (300, 600));
    let (code, _, _) = h
        .req_json(
            Method::PUT,
            &url,
            Some(&admin),
            None,
            Some(json!({"source":"agent"})),
        )
        .await;
    assert_eq!(code, StatusCode::OK);
    let switched = find_instance_by_id(db, id).await.unwrap().unwrap();
    assert!(switched.traffic_counters.is_none());
    assert_eq!((switched.traffic_in, switched.traffic_out), (300, 600));
}

fn theme_zip(manifest: Value, extra: &[(&str, &str)]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, ZipWriter};
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut add = |name: &str, content: &str| {
        writer.start_file(format!("pkg/{name}"), SimpleFileOptions::default()).unwrap();
        writer.write_all(content.as_bytes()).unwrap();
    };
    add("theme.json", &manifest.to_string());
    add("dist/index.html", "<html><head><title>PaleDove</title></head><body>Front</body></html>");
    for (name, content) in extra {
        add(name, content);
    }
    writer.finish().unwrap().into_inner()
}

async fn theme_upload(h: &TestHarness, admin: &str, action: &str, bytes: &[u8]) -> (StatusCode, Value) {
    let mut body = b"--test\r\nContent-Disposition: form-data; name=\"file\"; filename=\"demo.zip\"\r\nContent-Type: application/zip\r\n\r\n".to_vec();
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n--test--\r\n");
    let req = Request::builder().method(Method::POST)
        .uri(format!("/api/admin/themes/{action}"))
        .header(COOKIE, admin)
        .header("x-requested-with", "XMLHttpRequest")
        .header(CONTENT_TYPE, "multipart/form-data; boundary=test")
        .body(Body::from(body)).unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn theme_page(h: &TestHarness, path: &str, cookie: &str) -> String {
    let req = Request::builder().uri(path).header(COOKIE, cookie).body(Body::empty()).unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{path}");
    if path.contains("/preview?") {
        assert_eq!(resp.headers()["x-frame-options"], "SAMEORIGIN");
        assert!(!resp.headers().contains_key(SET_COOKIE));
    }
    String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

#[tokio::test]
async fn theme_install_preview_assign_upgrade_and_recovery() {
    let mut h = TestHarness::new(true).await;
    let web = h._dir.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("index.html"), r#"<html><head><title>PaleDove</title><meta content="old" name="description"></head><body>Builtin</body></html>"#).unwrap();
    Arc::make_mut(&mut h.state.config).web_dist = Some(web);
    h.app = build_router(h.state.clone());
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let a = json!({
        "short": "Alpha", "name": "A", "version": "1", "areas": ["public", "auth"],
        "routes": ["/", "/login"], "excludeRoutes": ["/help"],
        "entries": {"auth":"dist/login.html"},
        "configuration": { "type":"managed", "data":[
            {"key":"title", "name":"Title", "type":"string", "required":true},
            {"key":"accent", "name":"Color", "type":"color", "default":"#abc"},
            {"key":"enabled", "name":"Show", "type":"switch"},
            {"key":"items", "name":"Products", "type":"products"}
        ]}
    });
    let files = [("dist/login.html", r#"<html><head><script src="/assets/app.js"></script></head><body>Sign in</body></html>"#), ("dist/assets/app.js", "Alpha")];
    let zip = theme_zip(a.clone(), &files);
    let (status, info) = theme_upload(&h, &admin, "inspect", &zip).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert!(info["replaces"].is_null());
    assert_eq!(info["revision"], "new");
    assert_eq!(info["files"], 4);
    assert!(!h.state.config.theme_directory.join("Alpha").exists());
    let (status, installed) = theme_upload(&h, &admin, "upload", &zip).await;
    assert_eq!(status, StatusCode::OK, "{installed}");
    assert_eq!(theme_upload(&h, &admin, "upload?expected=new", &zip).await.0, StatusCode::CONFLICT);
    let preview = "/api/admin/themes/Alpha/preview?area=auth";
    assert_eq!(h.req_json(Method::GET, preview, None, None, None).await.0, StatusCode::UNAUTHORIZED);
    let page = theme_page(&h, preview, &admin).await;
    assert!(page.contains("/themes/Alpha/dist/assets/app.js"));
    assert!(page.contains("Sign in") && page.contains("replaceState") && page.contains("/login"));
    assert!(theme_page(&h, "/login", "").await.contains("Builtin"));
    let settings = "/api/admin/themes/Alpha/settings";
    for bad in [json!({"title":""}), json!({"title":"A","accent":"red;"}), json!({"title":"A","enabled":"false"})] {
        assert_eq!(h.req_json(Method::PUT, settings, Some(&admin), None, Some(bad)).await.0, StatusCode::BAD_REQUEST);
    }
    let inputs = json!({"title":"Example","enabled":true,"items":[1,1,99999]});
    let (status, _, data) = h.req_json(Method::PUT, settings, Some(&admin), None, Some(inputs)).await;
    assert_eq!(status, StatusCode::OK, "{data}");
    assert_eq!(data["publicValues"]["items"], json!([1]));
    let b = json!({"name":"B","short":"Beta","areas":["console"], "configuration":{"type":"raw","data":"<p>Config</p>"}});
    assert_eq!(theme_upload(&h, &admin, "upload", &theme_zip(b, &[])).await.0, StatusCode::OK);
    let raw = json!({"hero": "Beta", "options": [1, 2]});
    let (status, _, result) = h.req_json(Method::POST, "/api/admin/theme/settings?theme=Beta", Some(&admin), None, Some(raw.clone())).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["values"], raw);
    for area_themes in [json!({"console":"Beta"}), json!({"public":"Alpha","auth":"Alpha"})] {
        let (status, _, result) = h.req_json(Method::PUT, "/api/admin/themes/areas", Some(&admin), None, Some(json!({"areaThemes":area_themes}))).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["areaThemes"]["console"], "Beta");
    }
    let (_, _, beta) = h.req_json(Method::GET, "/api/public/theme?area=console", None, None, None).await;
    assert_eq!(beta["settings"], raw);
    assert_eq!(beta["areas"], json!(["console"]));
    assert_eq!(beta["routes"], json!([]));
    assert_eq!(beta["excludeRoutes"], json!([]));
    assert_eq!(beta["areaRules"]["auth"]["entry"], "dist/login.html");
    assert_eq!(h.req_json(Method::GET, "/api/public/theme?short=Missing", None, None, None).await.0, StatusCode::NOT_FOUND);
    assert!(theme_page(&h, "/login", "").await.contains("Sign in"));
    assert!(theme_page(&h, "/help", "").await.contains("Builtin"));
    assert!(theme_page(&h, "/console/dashboard", "").await.contains("Beta"));
    let (_, info) = theme_upload(&h, &admin, "inspect", &zip).await;
    assert_eq!(info["replaces"], "1");
    assert_eq!(info["assignedAreas"], json!(["public", "auth"]));
    let mut v2 = a.clone();
    v2["short"] = json!("alpha");
    v2["version"] = json!("2");
    let expected = format!("upload?expected={}", info["revision"].as_str().unwrap());
    assert_eq!(theme_upload(&h, &admin, &expected, &theme_zip(v2, &files)).await.0, StatusCode::OK);
    let (_, _, alpha) = h.req_json(Method::GET, "/api/public/theme?area=auth", None, None, None).await;
    assert_eq!(alpha["theme"], "alpha");
    assert_eq!(alpha["settings"]["title"], "Example");
    assert_eq!(h.req_json(Method::DELETE, "/api/admin/themes/alpha", Some(&admin), None, None).await.0, StatusCode::CONFLICT);
    let custom = json!({"customTitle":"Example", "customDescription":"New", "customCss":"body{color:red}", "customHead":"<script>appHead()</script>", "customBody":"<p>appBody</p>"});
    let style = json!({"accent":"#2563eb", "radius":10, "areas":["admin"]});
    for (route, payload) in [("custom", custom), ("appearance", style)] {
        assert_eq!(h.req_json(Method::PUT, &format!("/api/admin/themes/{route}"), Some(&admin), None, Some(payload)).await.0, StatusCode::OK);
    }
    let page = theme_page(&h, "/admin", "").await;
    for marker in ["appHead", "appBody", "pd-custom-css", "pd-appearance", "--pd-radius:10px", "#2563eb", "New"] {
        assert!(page.contains(marker), "missing {marker}: {page}");
    }
    assert!(!page.contains("old"));
    for path in ["/", "/admin", "/login"] {
        let page = theme_page(&h, path, "pd_builtin_ui=1").await;
        assert!(page.contains("Builtin"));
        for marker in ["appHead", "appBody", "pd-custom-css", "pd-appearance", "Example"] {
            assert!(!page.contains(marker), "{page}");
        }
    }
    let dir = h.state.config.theme_directory.join("alpha");
    std::fs::remove_file(dir.join("dist/index.html")).unwrap();
    assert!(theme_page(&h, "/", "").await.contains("Builtin"));
    std::fs::write(dir.join("dist/index.html"), "Front").unwrap();
    assert_eq!(h.req_json(Method::PUT, "/api/admin/themes/active", Some(&admin), None, Some(json!({"short":"default"}))).await.0, StatusCode::OK);
    assert_eq!(h.req_json(Method::DELETE, "/api/admin/themes/alpha", Some(&admin), None, None).await.0, StatusCode::OK);
    assert!(!dir.exists());
}

#[tokio::test]
async fn theme_package_checks_and_official_starter() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let starter: Value = serde_json::from_str(include_str!("../../docs/theme-starter/paledove-theme.json")).unwrap();
    let pack = theme_zip(starter, &[("preview.svg", "<svg/>")]);
    let (status, result) = theme_upload(&h, &admin, "upload", &pack).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let mut bad = json!({"short":"AuroraStarter","name":"Invalid"});
    for pack in [
        theme_zip(json!({"short":"Demo","name":"Demo","preview":"missing.png"}), &[]),
        theme_zip(bad.clone(), &[("dist/assets", "file"), ("dist/assets/app.js", "conflict")]),
    ] {
        assert_eq!(theme_upload(&h, &admin, "inspect", &pack).await.0, StatusCode::BAD_REQUEST);
    }
    for file in ["../escape", "dist/INDEX.html", "paledove-theme.json", "D:/file", "dist/file:alt"] {
        let pack = theme_zip(bad.clone(), &[(file, "invalid")]);
        assert_eq!(theme_upload(&h, &admin, "upload", &pack).await.0, StatusCode::BAD_REQUEST, "{file}");
    }
    for cfg in [
        json!({"type":"invalid"}),
        json!({"type":"managed","data":[{"type":"select","key":"x","name":"X"}]}),
        json!({"data":[{"key":"x","type":"string","name":"X"},{"key":"x","type":"switch","name":"Y"}]}),
        json!({"type":"redirect","data":"//invalid.test"}),
    ] {
        bad["configuration"] = cfg;
        let pack = theme_zip(bad.clone(), &[]);
        for action in ["inspect", "upload"] {
            assert_eq!(theme_upload(&h, &admin, action, &pack).await.0, StatusCode::BAD_REQUEST);
        }
    }
    let (_, _, original) = h.req_json(Method::GET, "/api/public/theme?short=AuroraStarter", None, None, None).await;
    assert!(original["settings"]["heroHeadline"].is_string());
    assert!(!h.state.config.theme_directory.join("escape").exists());
}

#[tokio::test]
async fn agent_local_resource_protection_handover_isolation_and_baseline_compat() {
    use paledove_server::services::{
        agent::{clear_host_report, issue_agent_token},
        metrics::collect_node,
        models::{find_instance_by_id, find_node_by_id},
        node_ops::{instance_drift, repair_network, sync_baseline},
        protection::{Cap, ProtectionState},
    };

    let mut h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.unwrap();
    let admin = h.login("admin", "AdminPassword123!").await;
    let db = &h.state.db;

    let node_id = db
        .query_one(
            r#"SELECT "id" FROM "Node" WHERE "networkMode" IN ('NAT','NAT_IPV6') ORDER BY "id" LIMIT 1"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");
    let user_id = db
        .query_one(r#"SELECT "id" FROM "User" WHERE "username"='demo'"#, db_params![])
        .await
        .unwrap()
        .i32("id");
    let vm_image_id = db
        .query_one(
            r#"SELECT "id" FROM "Image" WHERE "forVm"=true ORDER BY "id" LIMIT 1"#,
            db_params![],
        )
        .await
        .unwrap()
        .i32("id");

    // 1. 创建带 CPU、硬盘与网络防护规则的 KVM 实例
    let rules = json!({
        "cpu": {"enabled": true, "threshold": 90, "durationMinutes": 1, "limit": 20, "recoveryMinutes": 30},
        "disk": {"enabled": true, "threshold": 90, "durationMinutes": 1, "limit": 5, "recoveryMinutes": 30},
        "network": {"enabled": true, "threshold": 90, "durationMinutes": 1, "limit": 10, "recoveryMinutes": 30}
    });
    let (status, _, created) = h
        .req_json(
            Method::POST,
            "/api/admin/instances",
            Some(&admin),
            None,
            Some(json!({
                "userId": user_id,
                "nodeId": node_id,
                "imageId": vm_image_id,
                "type": "KVM_NAT",
                "hostname": "agent-prot-vm",
                "cpu": 4,
                "cpuAllowance": 50,
                "memory": 1024,
                "disk": 20,
                "diskRead": 50,
                "diskWrite": 50,
                "bandwidthIn": 100,
                "bandwidthOut": 100,
                "traffic": 100,
                "trafficMode": "OUT",
                "expiresAt": (Utc::now() + chrono::Duration::days(30)).to_rfc3339(),
                "resourceProtection": rules
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let inst_id = created["instanceId"].as_i64().unwrap() as i32;
    h.drain_tasks().await;
    let inst = find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap();
    assert_eq!(inst.status, "RUNNING", "{:?}", inst.last_error);

    // 2. 签发宿主机 Agent 密钥；未签名请求必须被拒绝
    let secret = issue_agent_token(&h.state, node_id).await.unwrap();
    let (unauth_st, _, _) = h
        .req_json(Method::GET, "/api/agent/nodes/protection", None, None, None)
        .await;
    assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);

    // 3. 模拟宿主机 Agent 携带 resource-protection-v1 上报心跳 -> 面板自动发起 TO_AGENT 交接（generation=2）
    let hb_body = json!({
        "version": 3,
        "release": "0.0.1",
        "cpu": 12.5,
        "cores": 8,
        "load": [0.5, 0.4, 0.3],
        "uptime": 3600.0,
        "pve": {"available":true,"node":"pve"},
        "capabilities": ["heartbeat", "signed-requests", "resource-protection-v1"]
    });
    let mut wrong_host = hb_body.clone();
    wrong_host["pve"]["node"] = json!("other");
    let (_, _, rejected) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/report", node_id, &secret, Some(wrong_host))
        .await;
    assert_eq!(rejected["protection"]["mode"], "panel", "{rejected}");
    assert_eq!(rejected["protection"]["generation"], 1);
    let (hb_st, hb_ok, hb_resp) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/report", node_id, &secret, Some(hb_body.clone()))
        .await;
    assert_eq!(hb_st, StatusCode::OK, "{hb_resp}");
    assert!(hb_ok, "heartbeat response must be HMAC-signed");
    assert_eq!(hb_resp["protection"]["mode"], "takeover");
    assert_eq!(hb_resp["protection"]["generation"], 2);

    // 4. 在 TO_AGENT 交接期间，面板绝不执行 CPU/网络防护，但仍独立保留硬盘防护！
    let node_handover = find_node_by_id(&h.state.db, node_id).await.unwrap().unwrap();
    assert_eq!(node_handover.protection_handover, "TO_AGENT");
    assert!(!node_handover.panel_manages_cpu_net_protection());

    // 5. Agent 拉取经过签名的完整规则
    let (r_st, r_ok, rules_resp) = h
        .signed_agent_req(Method::GET, "/api/agent/nodes/protection", node_id, &secret, None)
        .await;
    assert_eq!(r_st, StatusCode::OK, "{rules_resp}");
    assert!(r_ok, "rules response must be HMAC-signed");
    assert_eq!(rules_resp["mode"], "takeover");
    assert_eq!(rules_resp["diskManaged"], false);
    assert_eq!(rules_resp["generation"], 2);
    let rule_ver = rules_resp["version"].as_i64().unwrap();
    let inst_rule = rules_resp["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["instanceId"] == inst_id)
        .expect("instance rule present");
    assert_eq!(inst_rule["cores"], 4);
    assert_eq!(inst_rule["cpuAllowance"], 50);
    assert_eq!(inst_rule["publicNics"], json!(["net0"]));

    // 先写入一个由面板管理的硬盘临时限速，验证 Agent 上报绝不覆盖 disk 状态！
    let disk_cap = ProtectionState {
        cpu: None,
        disk: Some(Cap { limit: 5, until: Utc::now().timestamp_millis() + 600_000 }),
        network: None,
    };
    h.state
        .db
        .execute(
            r#"UPDATE "Instance" SET "protectionState" = $1 WHERE "id" = $2"#,
            db_params![json!(disk_cap), inst_id],
        )
        .await
        .unwrap();

    // 6. Agent 完成本地 PVE 限速并确认 TAKEOVER（CPU=20% => 0.8 核，Network=10 Mbps => 1.25 MB/s）
    let pve = h.state.pve.get(&node_handover.to_conn()).await;
    let rf = inst.pve_ref();
    let cur_cfg = pve.get_instance(&rf).await.unwrap().config;
    let capped_net0 = paledove_server::services::spec::replace_nic_rate(
        cur_cfg["net0"].as_str().unwrap(),
        Some(1.25),
    );
    pve.update_config(
        &rf,
        [("cpulimit".into(), json!(0.8)), ("net0".into(), json!(capped_net0.clone()))].into(),
        &[],
    )
    .await
    .unwrap();

    let until_ms = Utc::now().timestamp_millis() + 1_800_000;
    let report1 = json!({
        "generation": 2,
        "ruleVersion": rule_ver,
        "seq": 10,
        "reportedAt": Utc::now().timestamp_millis(),
        "handoverAck": {"action": "TAKEOVER", "generation": 2, "ruleVersion": rule_ver},
        "instances": [{
            "instanceId": inst_id,
            "vmid": inst.vmid,
            "name": inst.name,
            "ruleVersion": rule_ver,
            "seq": 10,
            "sampledAt": Utc::now().timestamp_millis(),
            "cpu": {"status": "LIMITED", "usagePercent": 93.5, "appliedLimit": 20, "effectiveLimit": 0.8, "normalLimit": 50, "triggeredAt": Utc::now().timestamp_millis(), "until": until_ms, "reason": "sustained CPU"},
            "disk": {"status":"NORMAL"},
            "network": {"status": "LIMITED", "usagePercent": 96.0, "currentMbps": 96.0, "appliedLimit": 10, "normalLimit": 100, "triggeredAt": Utc::now().timestamp_millis(), "until": until_ms, "reason": "sustained net"}
        }],
        "events": [{
            "eventKey": "evt-cpu-1",
            "instanceId": inst_id,
            "vmid": inst.vmid,
            "name": inst.name,
            "kind": "cpu",
            "action": "TRIGGERED",
            "limitValue": 20,
            "usagePercent": 93.5,
            "reason": "sustained CPU",
            "occurredAt": Utc::now().timestamp_millis()
        }]
    });
    let (st1, ok1, resp1) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret, Some(report1))
        .await;
    assert_eq!(st1, StatusCode::OK, "{resp1}");
    assert!(ok1);
    assert_eq!(resp1["handoverCompleted"], "agent");

    let node_agent = find_node_by_id(&h.state.db, node_id).await.unwrap().unwrap();
    assert_eq!(node_agent.protection_mode, "agent");
    assert_eq!(node_agent.protection_handover, "NONE");

    let inst_after = find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap();
    assert_eq!(inst_after.protection_state.cpu.as_ref().unwrap().limit, 20);
    assert_eq!(inst_after.protection_state.network.as_ref().unwrap().limit, 10);
    // Rust 管理的 disk 防护状态必须原样保留！
    assert_eq!(inst_after.protection_state.disk.as_ref().unwrap().limit, 5);

    // 7. 乱序/重复旧 seq 状态上报不得覆盖更新状态
    let stale_seq_report = json!({
        "generation": 2,
        "ruleVersion": rule_ver,
        "seq": 5,
        "instances": [{
            "instanceId": inst_id,
            "vmid": inst.vmid,
            "name": inst.name,
            "ruleVersion": rule_ver,
            "seq": 5,
            "cpu": {"status": "NORMAL"}
        }]
    });
    let (st_old, _, resp_old) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret, Some(stale_seq_report))
        .await;
    assert_eq!(st_old, StatusCode::OK, "{resp_old}");
    assert_eq!(resp_old["ignoredInstances"], 1);
    let inst_still = find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap();
    assert_eq!(inst_still.protection_state.cpu.as_ref().unwrap().limit, 20);
    let (_, _, resumed) = h
        .signed_agent_req(Method::GET, "/api/agent/nodes/protection", node_id, &secret, None)
        .await;
    assert_eq!(resumed["lastSeq"], 10);
    for (vmid, seq) in [(999_999, 11), (inst.vmid.unwrap(), 10)] {
        let (_, _, invalid) = h
            .signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret,
                Some(json!({
                    "generation": 2, "ruleVersion": rule_ver, "seq": seq,
                    "commandResults": [{"id":"expired", "instanceId":inst_id, "status":"FAILED"}],
                    "instances": [{"instanceId":inst_id, "vmid":vmid, "name":inst.name,
                                   "cpu":{"status":"NORMAL"}}]
                }))).await;
        assert_eq!(invalid["ignoredInstances"], 1, "{invalid}");
    }
    assert!(find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap().protection_state.cpu.is_some());

    // 原有 Agent 在线升级。单独交接硬盘，保留当前限制及 CPU/网络代次。
    let mut hb_body = hb_body;
    hb_body["capabilities"].as_array_mut().unwrap().push(json!("disk-protection-v1"));
    let (_, _, hb_disk) = h.signed_agent_req(Method::POST, "/api/agent/nodes/report", node_id, &secret, Some(hb_body.clone())).await;
    assert_eq!(hb_disk["protection"]["generation"], 2);
    let (_, _, disk_rules) = h.signed_agent_req(Method::GET, "/api/agent/nodes/protection", node_id, &secret, None).await;
    assert_eq!(disk_rules["diskManaged"], true, "{disk_rules}");
    let disk_rule = disk_rules["instances"].as_array().unwrap().iter().find(|v| v["instanceId"] == inst_id).unwrap();
    assert_eq!(disk_rule["diskRead"], 50);
    assert_eq!(disk_rule["diskWrite"], 50);
    assert_eq!(disk_rule["disk"]["threshold"], 90);
    assert_eq!(disk_rule["initialCaps"]["disk"]["limit"], 5);
    let node_agent = find_node_by_id(&h.state.db, node_id).await.unwrap().unwrap();
    assert!(node_agent.agent_manages_disk());
    let root = paledove_server::pve::types::detect_qemu_root_key(&cur_cfg);
    let raw = cur_cfg[&root].as_str().unwrap().replace("mbps_rd=50","mbps_rd=3").replace("mbps_wr=50","mbps_wr=3");
    assert!(raw.contains("mbps_rd=3"), "{raw}");
    pve.update_config(&rf, [(root.clone(),json!(raw))].into(), &[]).await.unwrap();

    // 8. 面板尚未收到新的临时限额时，其他资源修改不能覆盖 PVE 当前值。
    let (p_st, _, p_body) = h
        .req_json(
            Method::PATCH,
            &format!("/api/admin/instances/{inst_id}"),
            Some(&admin),
            None,
            Some(json!({"memory": 2048})),
        )
        .await;
    assert_eq!(p_st, StatusCode::OK, "{p_body}");
    h.drain_tasks().await;
    let cfg_mem = pve.get_instance(&rf).await.unwrap().config;
    assert_eq!(cfg_mem["memory"], 2048);
    assert_eq!(cfg_mem[&root], raw);
    assert_eq!(cfg_mem["cpulimit"].as_f64(), Some(0.8), "memory edit must not lift Agent CPU cap");
    assert!(cfg_mem["net0"].as_str().unwrap().contains("rate=1.25"), "memory edit must not lift Agent network cap");

    // 9. 基线漂移检查、基线同步与网络修复均不得将 Agent 临时限速误判为漂移或解除限速
    let inst_fresh = find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap();
    let full_remote = pve.list_instances().await.unwrap().into_iter().find(|g| g.vmid == inst_fresh.vmid.unwrap()).unwrap();
    let drifts = instance_drift(&inst_fresh, &node_agent, None, &full_remote);
    assert!(
        !drifts.iter().any(|d| d.key == "cpulimit" || d.key == "net0"),
        "Agent temporary limits must not be flagged as drift: {drifts:?}"
    );
    sync_baseline(&h.state, &inst_fresh, &node_agent, None, pve.as_ref()).await.unwrap();
    repair_network(&h.state, &inst_fresh, &node_agent, None, pve.as_ref(), false).await.unwrap();
    let cfg_ops = pve.get_instance(&rf).await.unwrap().config;
    assert_eq!(cfg_ops["cpulimit"].as_f64(), Some(0.8), "sync_baseline must preserve Agent cpulimit");
    assert_eq!(cfg_ops[&root], raw);
    assert!(cfg_ops["net0"].as_str().unwrap().contains("rate=1.25"), "repair_network must preserve Agent rate");

    // 10. Agent 离线期间：面板绝不自动切回 panel 模式，普通切回返回 409，实例详情标注 stale=true
    clear_host_report(&h.state.kv, node_id).await;
    collect_node(&h.state, &node_agent).await.unwrap();
    let node_offline = find_node_by_id(&h.state.db, node_id).await.unwrap().unwrap();
    assert_eq!(node_offline.protection_mode, "agent");
    assert!(node_offline.agent_manages_disk());
    assert_eq!(pve.get_instance(&rf).await.unwrap().config[&root], raw);
    let (sw_off_st, _, _) = h
        .req_json(
            Method::PUT,
            &format!("/api/admin/nodes/{node_id}/protection/mode"),
            Some(&admin),
            None,
            Some(json!({"mode": "panel", "force": false})),
        )
        .await;
    assert_eq!(sw_off_st, StatusCode::CONFLICT, "offline agent must block non-forced mode switch");
    let (det_st, _, det_body) = h
        .req_json(Method::GET, &format!("/api/admin/instances/{inst_id}/protection"), Some(&admin), None, None)
        .await;
    assert_eq!(det_st, StatusCode::OK, "{det_body}");
    assert_eq!(det_body["stale"], true);
    assert_eq!(det_body["agentOnline"], false);
    assert_eq!(det_body["cpu"]["effectiveLimit"], 0.8);
    assert_eq!(det_body["disk"]["source"], "agent");
    assert_eq!(det_body["diskAgentMissing"], false);

    // 降级的在线 Agent 不能触发静默回退，也不能接收硬盘解除命令。
    let mut old_heartbeat = hb_body.clone();
    old_heartbeat["capabilities"] = json!(["heartbeat", "signed-requests", "resource-protection-v1"]);
    let (st, _, _) = h.signed_agent_req(Method::POST, "/api/agent/nodes/report", node_id, &secret, Some(old_heartbeat)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, _, downgraded) = h.req_json(
        Method::GET, &format!("/api/admin/instances/{inst_id}/protection"), Some(&admin), None, None,
    ).await;
    assert_eq!(downgraded["diskAgentMissing"], true, "{downgraded}");
    assert_eq!(downgraded["disk"]["source"], "agent");
    let (blocked_disk, _, _) = h.req_json(
        Method::POST, &format!("/api/admin/instances/{inst_id}/protection/release"),
        Some(&admin), None, Some(json!({"kind":"disk"})),
    ).await;
    assert_eq!(blocked_disk, StatusCode::CONFLICT);

    // 11. Agent 恢复在线 -> 管理员手动解除 CPU 临时限制：必须走签名指令并等待 Agent 确认！
    let _ = h.signed_agent_req(Method::POST, "/api/agent/nodes/report", node_id, &secret, Some(hb_body.clone())).await;
    let (rel_st, _, rel_body) = h
        .req_json(
            Method::POST,
            &format!("/api/admin/instances/{inst_id}/protection/release"),
            Some(&admin),
            None,
            Some(json!({"kind": "cpu"})),
        )
        .await;
    assert_eq!(rel_st, StatusCode::OK, "{rel_body}");
    assert_eq!(rel_body["status"], "PENDING");
    assert_eq!(rel_body["via"], "agent");
    let cmd_id = rel_body["commandId"].as_str().unwrap().to_string();
    let (blocked, _, _) = h.req_json(
        Method::PUT, &format!("/api/admin/nodes/{node_id}/protection/mode"),
        Some(&admin), None, Some(json!({"mode":"panel","force":false})),
    ).await;
    assert_eq!(blocked, StatusCode::CONFLICT, "pending commands must be acknowledged before release");
    // 未收到 Agent 确认前，数据库中的 cpu cap 不得被假装解除！
    assert!(find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap().protection_state.cpu.is_some());

    let (_, _, rules_cmd) = h
        .signed_agent_req(Method::GET, "/api/agent/nodes/protection", node_id, &secret, None)
        .await;
    assert!(rules_cmd["commands"].as_array().unwrap().iter().any(|c| c["id"] == cmd_id));

    let cmd_ack = json!({
        "generation": 2,
        "ruleVersion": rules_cmd["version"],
        "seq": 11,
        "commandResults": [{"id": cmd_id, "instanceId": inst_id, "status": "SUCCEEDED"}],
        "instances": [{
            "instanceId": inst_id,
            "vmid": inst.vmid,
            "name": inst.name,
            "ruleVersion": rules_cmd["version"],
            "seq": 11,
            "cpu": {"status": "NORMAL", "normalLimit": 50}
        }]
    });
    let (ack_st, _, ack_resp) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret, Some(cmd_ack))
        .await;
    assert_eq!(ack_st, StatusCode::OK, "{ack_resp}");
    assert_eq!(ack_resp["completedCommands"], 1);
    assert!(find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap().protection_state.cpu.is_none());

    let (_, _, disk_report) = h.signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret, Some(json!({
        "generation":2,"seq":12,"ruleVersion":rules_cmd["version"],
        "instances":[{"instanceId":inst_id,"name":inst.name,"vmid":inst.vmid,
            "disk":{"status":"LIMITED","appliedLimit":3,"usagePercent":96,"diskRates":[48,25],"until":until_ms}}],
        "events":[{"instanceId":inst_id,"name":inst.name,"vmid":inst.vmid,"eventKey":"disk-1","kind":"disk","action":"TRIGGERED"}]
    }))).await;
    assert_eq!(disk_report["recordedEvents"], 1, "{disk_report}");
    let (_, _, release_disk) = h.req_json(Method::POST, &format!("/api/admin/instances/{inst_id}/protection/release"),
        Some(&admin), None, Some(json!({"kind":"disk"}))).await;
    assert_eq!(release_disk["status"], "PENDING", "{release_disk}");
    let (_, _, detail) = h.req_json(Method::GET, &format!("/api/admin/instances/{inst_id}/protection"), Some(&admin), None, None).await;
    assert_eq!(detail["disk"]["appliedLimit"], 3);
    assert_eq!(detail["disk"]["diskRates"][0], 48.0);
    assert_eq!(detail["disk"]["pendingRelease"], true);
    let (_, _, cmd) = h.signed_agent_req(Method::GET, "/api/agent/nodes/protection", node_id, &secret, None).await;
    assert_eq!(cmd["commands"][0]["kind"], "disk");
    let (_, _, restored) = h.signed_agent_req(Method::POST,"/api/agent/nodes/protection-state",node_id,&secret,Some(json!({
        "generation":2,"seq":13,"ruleVersion":cmd["version"],
        "instances":[{"instanceId":inst_id,"name":inst.name,"vmid":inst.vmid,"disk":{"status":"NORMAL"}}],
        "commandResults":[{"id":release_disk["commandId"],"instanceId":inst_id,"status":"SUCCEEDED"}]
    }))).await;
    assert_eq!(restored["completedCommands"],1);
    assert!(find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap().protection_state.disk.is_none());

    // 12. 优雅释放执行权回面板兼容模式（TO_PANEL -> Agent RELEASE ack -> panel）
    let (sw_st, _, sw_body) = h
        .req_json(
            Method::PUT,
            &format!("/api/admin/nodes/{node_id}/protection/mode"),
            Some(&admin),
            None,
            Some(json!({"mode": "panel", "force": false})),
        )
        .await;
    assert_eq!(sw_st, StatusCode::OK, "{sw_body}");
    assert_eq!(sw_body["handover"], "TO_PANEL");
    assert_eq!(sw_body["generation"], 3);

    // 旧代次（generation=2）上报必须被拒绝（stale=true）
    let (_, _, stale_gen) = h
        .signed_agent_req(
            Method::POST,
            "/api/agent/nodes/protection-state",
            node_id,
            &secret,
            Some(json!({"generation": 2, "seq": 99, "instances": []})),
        )
        .await;
    assert_eq!(stale_gen["stale"], true);
    assert_eq!(stale_gen["accepted"], false);

    let (_, _, release_rules) = h
        .signed_agent_req(Method::GET, "/api/agent/nodes/protection", node_id, &secret, None)
        .await;
    let release_version = release_rules["version"].as_i64().unwrap();
    let (_, _, wrong_ver) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret,
            Some(json!({
                "generation":3, "seq":12, "ruleVersion":release_version - 1,
                "handoverAck":{"action":"RELEASE", "generation":3, "ruleVersion":release_version - 1}
            }))).await;
    assert_eq!(wrong_ver["stale"], true, "{wrong_ver}");
    assert_eq!(find_node_by_id(&h.state.db, node_id).await.unwrap().unwrap().protection_handover, "TO_PANEL");

    // Agent 确认 RELEASE (generation=3)
    let (_, _, rel_ack) = h
        .signed_agent_req(
            Method::POST,
            "/api/agent/nodes/protection-state",
            node_id,
            &secret,
            Some(json!({
                "generation": 3,
                "ruleVersion": release_version,
                "seq": 12,
                "handoverAck": {"action": "RELEASE", "generation": 3, "ruleVersion": release_version}
            })),
        )
        .await;
    assert_eq!(rel_ack["handoverCompleted"], "panel");
    let final_node = find_node_by_id(&h.state.db, node_id).await.unwrap().unwrap();
    assert_eq!(final_node.protection_mode, "panel");
    assert_eq!(final_node.protection_handover, "NONE");
    assert_eq!(final_node.protection_generation, 3);
    assert!(!final_node.agent_manages_disk());
    let (_, _, after_release) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/protection-state", node_id, &secret,
            Some(json!({
                "generation":3, "seq":13, "ruleVersion":release_version,
                "instances":[{"instanceId":inst_id, "vmid":inst.vmid, "name":inst.name, "network":{"status":"NORMAL"}}]
            }))).await;
    assert_eq!(after_release["accepted"], false, "{after_release}");
    assert!(find_instance_by_id(&h.state.db, inst_id).await.unwrap().unwrap().protection_state.network.is_some());

    // 切回 panel 后再次收到带 resource-protection-v1 的心跳，不得违背管理员意愿自动重新接管！
    let (_, _, hb_after) = h
        .signed_agent_req(Method::POST, "/api/agent/nodes/report", node_id, &secret, Some(hb_body))
        .await;
    assert_eq!(hb_after["protection"]["mode"], "panel");
    assert_eq!(hb_after["protection"]["generation"], 3);
}

#[tokio::test]
async fn regression_paginated_query_params_without_flatten() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");
    let admin = h.login("admin", "AdminPassword123!").await;
    let demo = h.login("demo", "demo123456").await;
    for path in [
        "/api/admin/users?page=1&pageSize=20",
        "/api/admin/users/1/instances",
        "/api/admin/instances?page=1&pageSize=20&nodeId=1&userId=1",
        "/api/admin/tasks?page=1&pageSize=20",
        "/api/admin/logs?page=1&pageSize=20&userId=1",
        "/api/admin/realname?page=1&pageSize=20",
        "/api/messages?page=1&pageSize=20",
    ] {
        let (st, _, body) = h.req_json(Method::GET, path, Some(&admin), None, None).await;
        assert_eq!(st, StatusCode::OK, "GET {path} failed: {body}");
        assert!(body.get("items").and_then(|v| v.as_array()).is_some(), "GET {path}: {body}");
    }
    for path in [
        "/api/tasks?page=1&pageSize=20",
        "/api/billing/logs?page=1&pageSize=20",
        "/api/billing/orders?page=1&pageSize=20",
        "/api/logs?page=1&pageSize=20",
    ] {
        let (st, _, body) = h.req_json(Method::GET, path, Some(&demo), None, None).await;
        assert_eq!(st, StatusCode::OK, "GET {path} failed: {body}");
        assert!(body.get("items").and_then(|v| v.as_array()).is_some(), "GET {path}: {body}");
    }
}

#[tokio::test]
async fn egress_metadata_display_in_store_and_redacts_secrets() {
    let h = TestHarness::new(true).await;
    run_seed(&h.state.db, &h.state.config).await.expect("seed");
    let admin = h.login("admin", "AdminPassword123!").await;

    // 找一台绑定到 NAT 产品的节点
    let (_, _, prods_before) = h.req_json(Method::GET, "/api/public/products", None, None, None).await;
    let nat_prod = prods_before
        .as_array()
        .unwrap()
        .iter()
        .find(|p| matches!(p["type"].as_str(), Some("LXC_NAT" | "KVM_NAT")))
        .expect("seeded NAT product")
        .clone();
    let prod_id = nat_prod["id"].as_i64().unwrap() as i32;
    let region = nat_prod["regions"][0].as_str().unwrap().to_string();

    let (_, _, nodes_before) = h
        .req_json(
            Method::GET,
            &format!("/api/public/products/{prod_id}/nodes?region={}", urlencoding::encode(&region)),
            None,
            None,
            None,
        )
        .await;
    let node_id = nodes_before["nodes"][0]["id"].as_i64().unwrap() as i32;

    // 开启节点智能分流并添加带地区、标签与系统内置服务图标的出口
    let (st, _, _) = h
        .req_json(
            Method::PUT,
            &format!("/api/admin/nodes/{node_id}/egress/enabled"),
            Some(&admin),
            None,
            Some(json!({ "enabled": true })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, created) = h
        .req_json(
            Method::POST,
            &format!("/api/admin/nodes/{node_id}/egress"),
            Some(&admin),
            None,
            Some(json!({
                "name": "TW HiNet",
                "type": "SOCKS5",
                "country": "tw",
                "tags": ["原生 IP", "家宽", "动态 IP", "原生 IP"],
                "services": ["claude", "gemini", "openai", "youtube", "invalid-service-key"],
                "enabled": true,
                "sortOrder": 1,
                "proxy": {
                    "host": "198.51.100.8",
                    "port": 1080,
                    "username": "secret-user",
                    "password": "secret-password"
                }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "create egress failed: {created}");
    let item = &created["items"][0];
    assert_eq!(item["country"], json!("TW"));
    assert_eq!(item["tags"], json!(["原生 IP", "家宽", "动态 IP"]));
    assert_eq!(item["services"], json!(["claude", "gemini", "openai", "youtube"]));

    // 公开产品列表应立即返回 regionEgress，且不含任何凭据或端点
    let (st, _, prods_after) = h.req_json(Method::GET, "/api/public/products", None, None, None).await;
    assert_eq!(st, StatusCode::OK);
    let prod = prods_after
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(prod_id))
        .unwrap();
    let reg_eg = prod["regionEgress"][&region].as_array().expect("regionEgress array");
    assert_eq!(reg_eg.len(), 1);
    assert_eq!(reg_eg[0]["name"], json!("TW HiNet"));
    assert_eq!(reg_eg[0]["country"], json!("TW"));
    assert_eq!(reg_eg[0]["tags"], json!(["原生 IP", "家宽", "动态 IP"]));
    assert_eq!(reg_eg[0]["services"], json!(["claude", "gemini", "openai", "youtube"]));
    assert!(reg_eg[0].get("proxy").is_none());
    assert!(reg_eg[0].get("wireguard").is_none());

    // 节点列表也应附带该节点的公开出口信息
    let (st, _, nodes_after) = h
        .req_json(
            Method::GET,
            &format!("/api/public/products/{prod_id}/nodes?region={}", urlencoding::encode(&region)),
            None,
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let node_eg = nodes_after["nodes"][0]["egresses"].as_array().expect("node egresses");
    assert_eq!(node_eg.len(), 1);
    assert_eq!(node_eg[0]["country"], json!("TW"));
}
