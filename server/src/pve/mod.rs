pub mod certs;
pub mod client;
pub mod mock;
pub mod types;

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::RwLock;

use crate::crypto::Crypto;
use crate::db::Db;
use crate::kv::KvStore;
use crate::pve::client::HttpPveClient;
use crate::pve::mock::MockPveClient;
use crate::pve::types::{
    ExecResult, PveApi, PveConfig, PveError, PveInstance, PveInstanceCreate, PveInstanceFull,
    PveInstanceState, PveMigrationTarget, PveNetwork, PveNetworkCreate, PveNetworkState, PveRef,
    PveResources, PveServer, PveStoragePool, PveStoragePoolCreate, PveVncTicket, TerminalHandle,
};
use crate::services::agent::guest_exec::{exec_via_host_parts, guest_agent_unavailable};

#[derive(Debug, Clone)]
pub struct NodeConn {
    pub id: i32,
    pub endpoint: String,
    pub pve_node: String,
    pub pve_token_id: String,
    pub pve_token_secret_enc: Option<String>,
    pub server_fingerprint: Option<String>,
}

struct FallbackPveClient {
    inner: Arc<dyn PveApi>,
    node_id: i32,
    db: Db,
    kv: KvStore,
    crypto: Crypto,
}

#[async_trait]
impl PveApi for FallbackPveClient {
    fn endpoint(&self) -> &str { self.inner.endpoint() }
    fn pve_node(&self) -> &str { self.inner.pve_node() }
    async fn get_server(&self) -> Result<PveServer, PveError> { self.inner.get_server().await }
    async fn get_resources(&self) -> Result<PveResources, PveError> { self.inner.get_resources().await }
    async fn list_storage_pools(&self) -> Result<Vec<PveStoragePool>, PveError> { self.inner.list_storage_pools().await }
    async fn get_storage_pool(&self, pool: &str) -> Result<PveStoragePool, PveError> { self.inner.get_storage_pool(pool).await }
    async fn create_storage_pool(&self, req: PveStoragePoolCreate) -> Result<(), PveError> { self.inner.create_storage_pool(req).await }
    async fn delete_storage_pool(&self, name: &str) -> Result<(), PveError> { self.inner.delete_storage_pool(name).await }
    async fn list_networks(&self) -> Result<Vec<PveNetwork>, PveError> { self.inner.list_networks().await }
    async fn get_network(&self, iface: &str) -> Result<PveNetwork, PveError> { self.inner.get_network(iface).await }
    async fn create_network(&self, req: PveNetworkCreate) -> Result<(), PveError> { self.inner.create_network(req).await }
    async fn delete_network(&self, iface: &str) -> Result<(), PveError> { self.inner.delete_network(iface).await }
    async fn get_network_state(&self, iface: &str) -> Result<PveNetworkState, PveError> { self.inner.get_network_state(iface).await }
    async fn next_vmid(&self) -> Result<i32, PveError> { self.inner.next_vmid().await }
    async fn list_instances(&self) -> Result<Vec<PveInstanceFull>, PveError> { self.inner.list_instances().await }
    async fn list_metrics(&self, disk_io: bool) -> Result<Vec<PveInstanceFull>, PveError> { self.inner.list_metrics(disk_io).await }
    async fn get_instance(&self, rf: &PveRef) -> Result<PveInstance, PveError> { self.inner.get_instance(rf).await }
    async fn get_instance_state(&self, rf: &PveRef) -> Result<PveInstanceState, PveError> { self.inner.get_instance_state(rf).await }
    async fn instance_exists(&self, rf: &PveRef) -> Result<bool, PveError> { self.inner.instance_exists(rf).await }
    async fn create_instance(&self, req: PveInstanceCreate) -> Result<(), PveError> { self.inner.create_instance(req).await }
    async fn update_config(&self, rf: &PveRef, set: PveConfig, del: &[String]) -> Result<(), PveError> { self.inner.update_config(rf, set, del).await }
    async fn resize_disk(&self, rf: &PveRef, disk: &str, size_gb: i32) -> Result<(), PveError> { self.inner.resize_disk(rf, disk, size_gb).await }
    async fn set_state(&self, rf: &PveRef, action: &str, force: bool, timeout: u64) -> Result<(), PveError> { self.inner.set_state(rf, action, force, timeout).await }
    async fn delete_instance(&self, rf: &PveRef, purge: bool, preserve_disks: &[String]) -> Result<(), PveError> { self.inner.delete_instance(rf, purge, preserve_disks).await }
    async fn migrate_instance(&self, rf: &PveRef, target: PveMigrationTarget) -> Result<(), PveError> { self.inner.migrate_instance(rf, target).await }
    async fn attach_volume(&self, rf: &PveRef, slot: &str, spec: &str) -> Result<String, PveError> { self.inner.attach_volume(rf, slot, spec).await }
    async fn detach_volume(&self, rf: &PveRef, slot: &str, delete_volume: bool) -> Result<(), PveError> { self.inner.detach_volume(rf, slot, delete_volume).await }
    async fn list_snapshots(&self, rf: &PveRef) -> Result<Vec<String>, PveError> { self.inner.list_snapshots(rf).await }
    async fn create_snapshot(&self, rf: &PveRef, snapshot: &str, description: Option<&str>) -> Result<(), PveError> { self.inner.create_snapshot(rf, snapshot, description).await }
    async fn delete_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError> { self.inner.delete_snapshot(rf, snapshot).await }
    async fn restore_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError> { self.inner.restore_snapshot(rf, snapshot).await }

    async fn exec(
        &self,
        rf: &PveRef,
        command: &[String],
        env: Option<&HashMap<String, String>>,
        timeout_sec: u64,
    ) -> Result<ExecResult, PveError> {
        match self.inner.exec(rf, command, env, timeout_sec).await {
            Ok(res) => Ok(res),
            Err(err) if guest_agent_unavailable(&err.message) => {
                exec_via_host_parts(&self.db, &self.kv, &self.crypto, self.node_id, &rf.label(), command, env, timeout_sec)
                    .await
                    .map_err(|e| PveError::new(e.message, 502))
            }
            Err(err) => Err(err),
        }
    }

    async fn set_user_password(&self, rf: &PveRef, username: &str, password: &str) -> Result<(), PveError> {
        match self.inner.set_user_password(rf, username, password).await {
            Ok(()) => Ok(()),
            Err(err) if guest_agent_unavailable(&err.message) => {
                let mut env = HashMap::new();
                env.insert("PD_USER".to_string(), username.to_string());
                env.insert("PD_PW".to_string(), password.to_string());
                let cmd = vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"printf "%s:%s\n" "$PD_USER" "$PD_PW" | chpasswd"#.to_string(),
                ];
                let res = exec_via_host_parts(&self.db, &self.kv, &self.crypto, self.node_id, &rf.label(), &cmd, Some(&env), 60)
                    .await
                    .map_err(|e| PveError::new(e.message, 502))?;
                if res.exit_code != 0 {
                    let msg = if !res.stderr.trim().is_empty() {
                        res.stderr.trim().to_string()
                    } else if !res.stdout.trim().is_empty() {
                        res.stdout.trim().to_string()
                    } else {
                        format!("exit {}", res.exit_code)
                    };
                    return Err(PveError::new(msg.chars().take(300).collect::<String>(), 502));
                }
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    async fn push_file(&self, rf: &PveRef, path: &str, content: &[u8]) -> Result<(), PveError> {
        match self.inner.push_file(rf, path, content).await {
            Ok(()) => Ok(()),
            Err(err) if guest_agent_unavailable(&err.message) || rf.guest_type == Some(types::PveGuestType::Lxc) => {
                use base64::Engine;
                let mut env = HashMap::new();
                env.insert("PD_PATH".to_string(), path.to_string());
                env.insert(
                    "PD_B64".to_string(),
                    base64::engine::general_purpose::STANDARD.encode(content),
                );
                let cmd = vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    r#"mkdir -p "$(dirname "$PD_PATH")" && printf "%s" "$PD_B64" | base64 -d > "$PD_PATH""#.to_string(),
                ];
                let res = exec_via_host_parts(&self.db, &self.kv, &self.crypto, self.node_id, &rf.label(), &cmd, Some(&env), 60)
                    .await
                    .map_err(|e| PveError::new(e.message, 502))?;
                if res.exit_code != 0 {
                    let msg = if !res.stderr.trim().is_empty() {
                        res.stderr.trim().to_string()
                    } else if !res.stdout.trim().is_empty() {
                        res.stdout.trim().to_string()
                    } else {
                        format!("exit {}", res.exit_code)
                    };
                    return Err(PveError::new(msg.chars().take(300).collect::<String>(), 502));
                }
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
    async fn create_vnc_ticket(&self, rf: &PveRef) -> Result<PveVncTicket, PveError> { self.inner.create_vnc_ticket(rf).await }
    async fn open_console(&self, rf: &PveRef, kind: &str, cols: u16, rows: u16, ticket: Option<PveVncTicket>) -> Result<TerminalHandle, PveError> { self.inner.open_console(rf, kind, cols, rows, ticket).await }
    async fn open_terminal(&self, rf: &PveRef, cols: u16, rows: u16) -> Result<TerminalHandle, PveError> { self.inner.open_terminal(rf, cols, rows).await }
}

#[derive(Clone)]
pub struct PveRegistry {
    db: Db,
    crypto: Crypto,
    kv: KvStore,
    clients: Arc<RwLock<HashMap<i32, (String, Arc<dyn PveApi>)>>>,
}

impl PveRegistry {
    pub fn new(db: Db, crypto: Crypto, kv: KvStore) -> Self {
        Self {
            db,
            crypto,
            kv,
            clients: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn create_client(&self, node: &NodeConn, plain_secret: Option<&str>) -> Arc<dyn PveApi> {
        if node.endpoint.starts_with("mock://") {
            return Arc::new(MockPveClient::new(
                node.endpoint.clone(),
                node.pve_node.clone(),
                self.kv.clone(),
            ));
        }
        let secret = match plain_secret {
            Some(s) => s.to_string(),
            None => node
                .pve_token_secret_enc
                .as_deref()
                .and_then(|enc| self.crypto.decrypt(enc).ok())
                .unwrap_or_default(),
        };
        Arc::new(HttpPveClient::new(
            node.endpoint.clone(),
            node.pve_node.clone(),
            node.pve_token_id.clone(),
            secret,
            node.server_fingerprint.clone(),
        ))
    }

    pub async fn get(&self, node: &NodeConn) -> Arc<dyn PveApi> {
        let sig = format!(
            "{}|{}|{}|{}|{}",
            node.endpoint,
            node.pve_node,
            node.pve_token_id,
            node.pve_token_secret_enc.as_deref().unwrap_or(""),
            node.server_fingerprint.as_deref().unwrap_or("")
        );
        if let Some((cached_sig, client)) = self.clients.read().await.get(&node.id) {
            if cached_sig == &sig {
                return client.clone();
            }
        }
        let base = self.create_client(node, None);
        let client: Arc<dyn PveApi> = if node.endpoint.starts_with("mock://") {
            base
        } else {
            Arc::new(FallbackPveClient {
                inner: base,
                node_id: node.id,
                db: self.db.clone(),
                kv: self.kv.clone(),
                crypto: self.crypto.clone(),
            })
        };
        self.clients.write().await.insert(node.id, (sig, client.clone()));
        client
    }

    pub async fn invalidate(&self, node_id: i32) {
        self.clients.write().await.remove(&node_id);
    }

    pub async fn invalidate_all(&self) {
        self.clients.write().await.clear();
    }
}
