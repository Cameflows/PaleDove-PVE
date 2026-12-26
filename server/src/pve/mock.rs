use std::collections::HashMap;

use async_trait::async_trait;
use rand::rngs::OsRng;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;

use crate::kv::KvStore;
use crate::pve::types::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MockGuest {
    vmid: i32,
    name: String,
    guest_type: PveGuestType,
    status: String,
    disk_gb: i32,
    config: PveConfig,
    snapshots: Vec<String>,
    rx: i64,
    tx: i64,
    #[serde(default)]
    disk_read: i64,
    #[serde(default)]
    disk_write: i64,
    #[serde(default)]
    cpu_ratio: Option<f64>,
    #[serde(default)]
    nic_bytes: Option<HashMap<String, [i64; 2]>>,
    created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MockState {
    pools: Vec<PveStoragePool>,
    networks: Vec<PveNetwork>,
    guests: HashMap<i32, MockGuest>,
    net_rx: i64,
    net_tx: i64,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            pools: vec![
                PveStoragePool {
                    name: "local-lvm".into(),
                    driver: "lvmthin".into(),
                    status: "Available".into(),
                    active: true,
                    enabled: true,
                    shared: false,
                    content: vec!["images".into(), "rootdir".into()],
                    total: 500 * 1024 * 1024 * 1024,
                    used: 64 * 1024 * 1024 * 1024,
                    avail: 436 * 1024 * 1024 * 1024,
                    path: None,
                    source: Some("pve/data".into()),
                },
                PveStoragePool {
                    name: "local".into(),
                    driver: "dir".into(),
                    status: "Available".into(),
                    active: true,
                    enabled: true,
                    shared: false,
                    content: vec!["vztmpl".into(), "iso".into(), "import".into(), "snippets".into()],
                    total: 100 * 1024 * 1024 * 1024,
                    used: 12 * 1024 * 1024 * 1024,
                    avail: 88 * 1024 * 1024 * 1024,
                    path: Some("/var/lib/vz".into()),
                    source: Some("/var/lib/vz".into()),
                },
            ],
            networks: vec![
                PveNetwork {
                    iface: "vmbr0".into(),
                    kind: "bridge".into(),
                    active: true,
                    autostart: true,
                    cidr: Some("203.0.113.10/24".into()),
                    address: Some("203.0.113.10".into()),
                    netmask: Some("255.255.255.0".into()),
                    gateway: Some("203.0.113.1".into()),
                    bridge_ports: Some("eth0".into()),
                    comments: None,
                },
                PveNetwork {
                    iface: "vmbr1".into(),
                    kind: "bridge".into(),
                    active: true,
                    autostart: true,
                    cidr: Some("10.88.0.1/16".into()),
                    address: Some("10.88.0.1".into()),
                    netmask: Some("255.255.0.0".into()),
                    gateway: None,
                    bridge_ports: None,
                    comments: Some("PaleDove NAT bridge".into()),
                },
            ],
            guests: HashMap::new(),
            net_rx: 0,
            net_tx: 0,
        }
    }
}

pub struct MockPveClient {
    endpoint: String,
    pve_node: String,
    kv: KvStore,
}

impl MockPveClient {
    pub fn new(endpoint: String, pve_node: String, kv: KvStore) -> Self {
        let node = if pve_node.trim().is_empty() { "pve".into() } else { pve_node };
        Self { endpoint, pve_node: node, kv }
    }

    fn store_key(&self) -> String {
        format!("mock-pve:{}", self.endpoint)
    }

    async fn load(&self) -> MockState {
        self.kv
            .get(&self.store_key())
            .await
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    async fn save(&self, st: &MockState) {
        if let Ok(raw) = serde_json::to_string(st) {
            let _ = self.kv.set(&self.store_key(), &raw).await;
        }
    }

    fn config_digest(cfg: &PveConfig) -> String {
        let mut keys: Vec<&String> = cfg.keys().filter(|k| k.as_str() != "digest").collect();
        keys.sort();
        let mut buf = String::new();
        for k in keys {
            buf.push_str(k);
            buf.push('=');
            buf.push_str(&value_to_string(&cfg[k]));
            buf.push('\n');
        }
        crate::crypto::sha256_hex(buf.as_bytes())[..40].to_string()
    }

    fn find_vmid(st: &MockState, rf: &PveRef) -> Result<i32, PveError> {
        if let Some(id) = rf.vmid {
            if st.guests.contains_key(&id) {
                return Ok(id);
            }
        }
        if !rf.name.is_empty() {
            if let Some(g) = st.guests.values().find(|g| g.name == rf.name || g.vmid.to_string() == rf.name) {
                return Ok(g.vmid);
            }
        }
        Err(PveError::new(format!("Mock instance '{}' not found", rf.label()), 404))
    }

    fn guest_to_full(g: &MockGuest) -> PveInstanceFull {
        let running = g.status == "Running";
        let mem_mb = g
            .config
            .get("memory")
            .and_then(|v| value_to_string(v).parse::<i64>().ok())
            .unwrap_or(512);
        let mem_total = mem_mb * 1024 * 1024;
        let disk_total = g.disk_gb as i64 * 1024 * 1024 * 1024;
        let mut rng = rand::thread_rng();
        let cpu_ratio = if running { rng.gen_range(0.02..0.28) } else { 0.0 };
        let mem_used = if running { (mem_total as f64 * rng.gen_range(0.15..0.55)) as i64 } else { 0 };
        let mut addrs = Vec::new();
        for key in ["net0", "ipconfig0", "net1", "ipconfig1"] {
            if let Some(v) = g.config.get(key).map(value_to_string) {
                for part in v.split(',') {
                    if let Some(ip_cidr) = part.strip_prefix("ip=") {
                        let (a, m) = ip_cidr.split_once('/').unwrap_or((ip_cidr, "24"));
                        if crate::ip::is_ipv4(a) {
                            addrs.push(PveNetworkAddress { family: "inet".into(), address: a.into(), netmask: m.into(), scope: "global".into() });
                        }
                    } else if let Some(ip6_cidr) = part.strip_prefix("ip6=") {
                        let (a, m) = ip6_cidr.split_once('/').unwrap_or((ip6_cidr, "64"));
                        if crate::ip::is_ipv6(a) {
                            addrs.push(PveNetworkAddress { family: "inet6".into(), address: a.into(), netmask: m.into(), scope: "global".into() });
                        }
                    }
                }
            }
        }
        let mut disk_map = HashMap::new();
        disk_map.insert("root".into(), PveDiskUsage { usage: disk_total / 5, total: Some(disk_total) });
        let network = if running {
            let mut m = HashMap::new();
            m.insert(
                "eth0".into(),
                PveNicState {
                    addresses: addrs,
                    counters: PveNetworkCounters {
                        bytes_received: g.rx,
                        bytes_sent: g.tx,
                        packets_received: g.rx / 1200,
                        packets_sent: g.tx / 1200,
                    },
                    hwaddr: "bc:24:11:00:00:01".into(),
                    host_name: format!("{}{}i0", if g.guest_type == PveGuestType::Lxc { "veth" } else { "tap" }, g.vmid),
                    mtu: 1500,
                    state: "up".into(),
                    kind: "broadcast".into(),
                },
            );
            Some(m)
        } else {
            None
        };
        let description = g.config.get("description").map(value_to_string).unwrap_or_default();
        let cpus = g
            .config
            .get("cores")
            .and_then(|v| value_to_string(v).parse::<f64>().ok())
            .filter(|v| *v > 0.0)
            .unwrap_or(1.0);
        let mut config = g.config.clone();
        config.insert("digest".into(), json!(Self::config_digest(&g.config)));
        PveInstanceFull {
            vmid: g.vmid,
            name: g.name.clone(),
            guest_type: g.guest_type,
            kind: g.guest_type.instance_type().into(),
            status: g.status.clone(),
            template: false,
            description,
            config,
            created_at: g.created_at.clone(),
            state: Some(PveInstanceState {
                status: g.status.clone(),
                cpu_ratio: Some(if running { g.cpu_ratio.unwrap_or(cpu_ratio) } else { 0.0 }),
                cpus: Some(cpus),
                disk_read_bytes: Some(g.disk_read),
                disk_write_bytes: Some(g.disk_write),
                nic_bytes: g.nic_bytes.clone(),
                disk: Some(disk_map),
                memory: PveMemoryState {
                    usage: mem_used,
                    usage_peak: mem_used,
                    total: Some(mem_total),
                    swap_usage: 0,
                    swap_usage_peak: 0,
                },
                network,
                pid: if running { 1000 + g.vmid as i64 } else { 0 },
                processes: if running { 24 } else { 0 },
                uptime: if running { Some(3600) } else { Some(0) },
                cpu: PveCpuState { usage: 0, allocated_time: None },
            }),
        }
    }
}

#[async_trait]
impl PveApi for MockPveClient {
    fn endpoint(&self) -> &str { &self.endpoint }
    fn pve_node(&self) -> &str { &self.pve_node }

    async fn get_server(&self) -> Result<PveServer, PveError> {
        Ok(PveServer {
            pve_node: self.pve_node.clone(),
            version: "8.3.2-mock".into(),
            release: "8.3".into(),
            kernel: "6.8.12-4-pve".into(),
            arch: "x86_64".into(),
            os_name: Some("Proxmox VE".into()),
            os_version: Some("8.3.2".into()),
            nodes: vec![self.pve_node.clone()],
            cluster_name: None,
        })
    }

    async fn get_resources(&self) -> Result<PveResources, PveError> {
        let mut rng = rand::thread_rng();
        let total_mem = 64_i64 * 1024 * 1024 * 1024;
        let used_mem = (total_mem as f64 * rng.gen_range(0.18..0.35)) as i64;
        Ok(PveResources {
            cpu_percent: Some(12.5),
            ksm_shared: Some(128 * 1024 * 1024),
            cpu: PveCpuInfo {
                total: 16,
                sockets: 1,
                cores_per_socket: 8,
                model: "AMD EPYC 7763 64-Core Processor (Mock)".into(),
                mhz: Some(2450),
                architecture: "x86_64".into(),
            },
            memory: PveMemInfo { total: total_mem, used: used_mem },
            swap: Some(PveMemInfo { total: 8 * 1024 * 1024 * 1024, used: 0 }),
            uptime: Some(86400 * 14),
            load: Some(PveLoadAvg { avg1: 0.42, avg5: 0.38, avg15: 0.31 }),
            disks: vec![PveDiskInfo {
                name: "nvme0n1".into(),
                model: "Mock NVMe SSD".into(),
                kind: "nvme".into(),
                size: 1000 * 1024 * 1024 * 1024,
                ssd: Some(true),
            }],
            nics: vec![PveNicInfo {
                name: "vmbr0".into(),
                kind: "bridge".into(),
                active: true,
                cidr: Some("203.0.113.10/24".into()),
                address: Some("203.0.113.10".into()),
                bridge_ports: Some("eth0".into()),
            }],
        })
    }

    async fn list_storage_pools(&self) -> Result<Vec<PveStoragePool>, PveError> {
        Ok(self.load().await.pools)
    }

    async fn get_storage_pool(&self, pool: &str) -> Result<PveStoragePool, PveError> {
        self.load()
            .await
            .pools
            .into_iter()
            .find(|p| p.name == pool)
            .ok_or_else(|| PveError::new(format!("Storage pool '{pool}' not found"), 404))
    }

    async fn create_storage_pool(&self, req: PveStoragePoolCreate) -> Result<(), PveError> {
        let mut st = self.load().await;
        if st.pools.iter().any(|p| p.name == req.storage) {
            return Err(PveError::new("Storage pool already exists", 409));
        }
        let source = req.pool.clone().or_else(|| {
            req.vgname.clone().map(|vg| {
                req.thinpool.as_ref().map(|tp| format!("{vg}/{tp}")).unwrap_or(vg)
            })
        }).or_else(|| req.path.clone());
        st.pools.push(PveStoragePool {
            name: req.storage,
            driver: req.kind,
            status: "Available".into(),
            active: true,
            enabled: true,
            shared: false,
            content: req.content.unwrap_or_else(|| "images,rootdir".into()).split(',').map(String::from).collect(),
            total: 200 * 1024 * 1024 * 1024,
            used: 0,
            avail: 200 * 1024 * 1024 * 1024,
            path: req.path,
            source,
        });
        self.save(&st).await;
        Ok(())
    }

    async fn delete_storage_pool(&self, name: &str) -> Result<(), PveError> {
        let mut st = self.load().await;
        st.pools.retain(|p| p.name != name);
        self.save(&st).await;
        Ok(())
    }

    async fn list_networks(&self) -> Result<Vec<PveNetwork>, PveError> {
        Ok(self.load().await.networks)
    }

    async fn get_network(&self, iface: &str) -> Result<PveNetwork, PveError> {
        self.load()
            .await
            .networks
            .into_iter()
            .find(|n| n.iface == iface)
            .ok_or_else(|| PveError::new(format!("Network '{iface}' not found"), 404))
    }

    async fn create_network(&self, req: PveNetworkCreate) -> Result<(), PveError> {
        let mut st = self.load().await;
        if st.networks.iter().any(|n| n.iface == req.iface) {
            return Ok(());
        }
        st.networks.push(PveNetwork {
            iface: req.iface,
            kind: "bridge".into(),
            active: true,
            autostart: req.autostart,
            cidr: req.cidr,
            address: None,
            netmask: None,
            gateway: None,
            bridge_ports: None,
            comments: req.comments,
        });
        self.save(&st).await;
        Ok(())
    }

    async fn delete_network(&self, iface: &str) -> Result<(), PveError> {
        let mut st = self.load().await;
        st.networks.retain(|n| n.iface != iface);
        self.save(&st).await;
        Ok(())
    }

    async fn get_network_state(&self, _iface: &str) -> Result<PveNetworkState, PveError> {
        let mut st = self.load().await;
        let (rx_delta, tx_delta): (i64, i64) = {
            let mut rng = OsRng;
            (rng.gen_range(20_000..450_000), rng.gen_range(20_000..650_000))
        };
        st.net_rx += rx_delta;
        st.net_tx += tx_delta;
        self.save(&st).await;
        Ok(PveNetworkState {
            state: Some("up".into()),
            mtu: Some(1500),
            bytes_received: Some(st.net_rx),
            bytes_sent: Some(st.net_tx),
            rate: None,
        })
    }

    async fn next_vmid(&self) -> Result<i32, PveError> {
        let st = self.load().await;
        let mut id = 100;
        while st.guests.contains_key(&id) {
            id += 1;
        }
        Ok(id)
    }

    async fn list_instances(&self) -> Result<Vec<PveInstanceFull>, PveError> {
        let st = self.load().await;
        Ok(st.guests.values().map(Self::guest_to_full).collect())
    }

    async fn get_instance(&self, rf: &PveRef) -> Result<PveInstance, PveError> {
        let st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        let full = Self::guest_to_full(&st.guests[&vmid]);
        Ok(PveInstance {
            vmid: full.vmid,
            name: full.name,
            guest_type: full.guest_type,
            kind: full.kind,
            status: full.status,
            template: full.template,
            description: full.description,
            config: full.config,
            created_at: full.created_at,
        })
    }

    async fn get_instance_state(&self, rf: &PveRef) -> Result<PveInstanceState, PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            if g.status == "Running" {
                let mut rng = OsRng;
                g.rx += rng.gen_range(10_000..150_000);
                g.tx += rng.gen_range(10_000..200_000);
            }
        }
        let full = Self::guest_to_full(&st.guests[&vmid]);
        self.save(&st).await;
        Ok(full.state.unwrap())
    }

    async fn instance_exists(&self, rf: &PveRef) -> Result<bool, PveError> {
        let st = self.load().await;
        Ok(Self::find_vmid(&st, rf).is_ok())
    }

    async fn create_instance(&self, req: PveInstanceCreate) -> Result<(), PveError> {
        let mut st = self.load().await;
        let mut cfg = req.config;
        let root_key = if req.guest_type == PveGuestType::Lxc { "rootfs" } else { "scsi0" };
        let root = cfg.entry(root_key.into())
            .or_insert_with(|| json!(format!("{}:vm-{}-disk-0,size={}G", req.storage_pool, req.vmid, req.disk_gb)));
        if req.guest_type == PveGuestType::Qemu && req.disk_limits.is_some() {
            *root = json!(super::types::replace_disk_io(&super::types::value_to_string(root), req.disk_limits.as_ref()));
        }
        st.guests.insert(
            req.vmid,
            MockGuest {
                vmid: req.vmid,
                name: req.name,
                guest_type: req.guest_type,
                status: if req.start { "Running" } else { "Stopped" }.into(),
                disk_gb: req.disk_gb,
                config: cfg,
                snapshots: Vec::new(),
                rx: 0,
                tx: 0,
                disk_read: 0,
                disk_write: 0,
                cpu_ratio: None,
                nic_bytes: None,
                created_at: chrono::Utc::now().to_rfc3339(),
            },
        );
        self.save(&st).await;
        Ok(())
    }

    async fn update_config(&self, rf: &PveRef, mut set: PveConfig, del: &[String]) -> Result<(), PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            if let Some(expected) = set.remove("digest").and_then(|v| v.as_str().map(ToString::to_string)) {
                let actual = Self::config_digest(&g.config);
                if expected != actual {
                    return Err(PveError::new(
                        "detected modified configuration - file changed by other user? Try again.",
                        400,
                    ));
                }
            }
            for k in del {
                g.config.remove(k);
            }
            for (k, v) in set {
                if k == "description" {
                    if let Some(desc) = v.as_str() {
                        let (_, pname) = parse_pve_metadata(Some(desc));
                        if let Some(n) = pname {
                            g.name = n;
                        }
                    }
                }
                g.config.insert(k, v);
            }
        }
        self.save(&st).await;
        Ok(())
    }

    async fn resize_disk(&self, rf: &PveRef, disk: &str, size_gb: i32) -> Result<(), PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            if size_gb > g.disk_gb {
                g.disk_gb = size_gb;
                let cur = g.config.get(disk).map(value_to_string).unwrap_or_else(|| "local-lvm:disk-0".to_owned());
                let mut parts: Vec<_> = cur.split(',').filter(|p| !p.starts_with("size=")).collect();
                let size = format!("size={size_gb}G");
                parts.push(&size);
                g.config.insert(disk.into(), json!(parts.join(",")));
            }
        }
        self.save(&st).await;
        Ok(())
    }

    async fn set_state(&self, rf: &PveRef, action: &str, _force: bool, _timeout: u64) -> Result<(), PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            g.status = match action {
                "start" | "restart" => "Running".into(),
                _ => "Stopped".into(),
            };
        }
        self.save(&st).await;
        Ok(())
    }

    async fn delete_instance(&self, rf: &PveRef, _purge: bool, _preserve_disks: &[String]) -> Result<(), PveError> {
        let mut st = self.load().await;
        if let Ok(vmid) = Self::find_vmid(&st, rf) {
            st.guests.remove(&vmid);
            self.save(&st).await;
        }
        Ok(())
    }

    async fn migrate_instance(&self, rf: &PveRef, target: PveMigrationTarget) -> Result<(), PveError> {
        let mut src_st = self.load().await;
        let vmid = Self::find_vmid(&src_st, rf)?;
        let mut guest = src_st
            .guests
            .remove(&vmid)
            .ok_or_else(|| PveError::new(format!("Mock instance '{}' not found", rf.label()), 404))?;
        let target_endpoint = if target.host.starts_with("mock://") {
            target.host.clone()
        } else {
            format!("mock://{}", target.host)
        };
        let target_key = format!("mock-pve:{target_endpoint}");
        let next_vmid = if target.target_vmid > 0 {
            target.target_vmid
        } else {
            vmid
        };
        guest.vmid = next_vmid;
        if target_key == self.store_key() {
            src_st.guests.insert(next_vmid, guest);
            self.save(&src_st).await;
            return Ok(());
        }
        let mut dst_st: MockState = self
            .kv
            .get(&target_key)
            .await
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        dst_st.guests.insert(next_vmid, guest);
        if let Ok(raw) = serde_json::to_string(&dst_st) {
            let _ = self.kv.set(&target_key, &raw).await;
        }
        self.save(&src_st).await;
        Ok(())
    }

    async fn attach_volume(&self, rf: &PveRef, slot: &str, spec: &str) -> Result<String, PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        let pool = spec.split(':').next().unwrap_or("local-lvm");
        let vol = format!("{pool}:vm-{vmid}-{slot}");
        if let Some(g) = st.guests.get_mut(&vmid) {
            g.config.insert(slot.into(), json!(spec));
        }
        self.save(&st).await;
        Ok(vol)
    }

    async fn detach_volume(&self, rf: &PveRef, slot: &str, _delete_volume: bool) -> Result<(), PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            g.config.remove(slot);
        }
        self.save(&st).await;
        Ok(())
    }

    async fn list_snapshots(&self, rf: &PveRef) -> Result<Vec<String>, PveError> {
        let st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        Ok(st.guests[&vmid].snapshots.clone())
    }

    async fn create_snapshot(&self, rf: &PveRef, snapshot: &str, _description: Option<&str>) -> Result<(), PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            if !g.snapshots.iter().any(|s| s == snapshot) {
                g.snapshots.push(snapshot.to_string());
            }
        }
        self.save(&st).await;
        Ok(())
    }

    async fn delete_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError> {
        let mut st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if let Some(g) = st.guests.get_mut(&vmid) {
            g.snapshots.retain(|s| s != snapshot);
        }
        self.save(&st).await;
        Ok(())
    }

    async fn restore_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError> {
        let st = self.load().await;
        let vmid = Self::find_vmid(&st, rf)?;
        if !st.guests[&vmid].snapshots.iter().any(|s| s == snapshot) {
            return Err(PveError::new("Snapshot not found", 404));
        }
        Ok(())
    }

    async fn exec(
        &self,
        rf: &PveRef,
        command: &[String],
        _env: Option<&HashMap<String, String>>,
        _timeout_sec: u64,
    ) -> Result<ExecResult, PveError> {
        let st = self.load().await;
        let _ = Self::find_vmid(&st, rf)?;
        Ok(ExecResult {
            exit_code: 0,
            stdout: format!("mock exec ok: {}", command.join(" ")),
            stderr: String::new(),
        })
    }

    async fn set_user_password(&self, rf: &PveRef, _username: &str, _password: &str) -> Result<(), PveError> {
        let st = self.load().await;
        let _ = Self::find_vmid(&st, rf)?;
        Ok(())
    }

    async fn push_file(&self, rf: &PveRef, _path: &str, _content: &[u8]) -> Result<(), PveError> {
        let st = self.load().await;
        let _ = Self::find_vmid(&st, rf)?;
        Ok(())
    }

    async fn create_vnc_ticket(&self, rf: &PveRef) -> Result<PveVncTicket, PveError> {
        let st = self.load().await;
        let _ = Self::find_vmid(&st, rf)?;
        Ok(PveVncTicket {
            port: 5900,
            ticket: "MOCK-PVE-VNC-TICKET".into(),
            password: "mock-password".into(),
            user: "root@pam".into(),
            upid: None,
        })
    }

    async fn open_console(
        &self,
        rf: &PveRef,
        kind: &str,
        cols: u16,
        rows: u16,
        _ticket: Option<PveVncTicket>,
    ) -> Result<TerminalHandle, PveError> {
        if kind == "vga" {
            return Err(PveError::new("Mock node does not simulate VNC graphical display", 400));
        }
        self.open_terminal(rf, cols, rows).await
    }

    async fn open_terminal(&self, rf: &PveRef, _cols: u16, _rows: u16) -> Result<TerminalHandle, PveError> {
        let name = rf.label();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<TerminalCmd>();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel::<TerminalEvent>();
        let _ = evt_tx.send(TerminalEvent::Data(
            format!("Connected to mock Proxmox VE console ({name})\r\nroot@{name}:~# ").into_bytes(),
        ));
        tokio::spawn(async move {
            let mut line = String::new();
            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    TerminalCmd::Input(bytes) => {
                        for ch in String::from_utf8_lossy(&bytes).chars() {
                            if ch == '\r' || ch == '\n' {
                                let trimmed = line.trim();
                                let resp = if trimmed == "exit" {
                                    let _ = evt_tx.send(TerminalEvent::Data(b"\r\nlogout\r\n".to_vec()));
                                    let _ = evt_tx.send(TerminalEvent::Exit(None));
                                    return;
                                } else if trimmed.is_empty() {
                                    format!("\r\nroot@{name}:~# ")
                                } else {
                                    format!("\r\nmock: {trimmed}\r\nroot@{name}:~# ")
                                };
                                line.clear();
                                let _ = evt_tx.send(TerminalEvent::Data(resp.into_bytes()));
                            } else if ch == '\x7f' || ch == '\x08' {
                                if line.pop().is_some() {
                                    let _ = evt_tx.send(TerminalEvent::Data(b"\x08 \x08".to_vec()));
                                }
                            } else {
                                line.push(ch);
                                let _ = evt_tx.send(TerminalEvent::Data(ch.to_string().into_bytes()));
                            }
                        }
                    }
                    TerminalCmd::Resize { .. } => {}
                    TerminalCmd::Close => break,
                }
            }
        });
        Ok(TerminalHandle { tx: cmd_tx, rx: evt_rx })
    }
}
