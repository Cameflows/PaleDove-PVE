use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, RwLock};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::Connector;

use crate::crypto::sha256_hex;
use crate::i18n::{t, t_vars};
use crate::pve::types::*;

/// 自定义 TLS 证书校验器：支持 PVE 自签名证书的 SHA-256 指纹固定（未指定指纹时允许自签名连接，与 Node 版行为一致）
#[derive(Debug)]
struct PinnedCertVerifier {
    expected_fp: Option<String>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if let Some(expected) = &self.expected_fp {
            let actual = sha256_hex(end_entity.as_ref());
            if &actual != expected {
                let msg = t_vars(
                    "pve.fingerprintMismatch",
                    &[
                        ("expected", &expected[..16.min(expected.len())]),
                        ("actual", &actual[..16.min(actual.len())]),
                    ],
                );
                return Err(TlsError::General(msg));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn build_pve_tls_config(fingerprint: Option<&str>) -> ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let expected_fp = normalize_fingerprint(fingerprint);
    let verifier = Arc::new(PinnedCertVerifier {
        expected_fp,
        provider: provider.clone(),
    });
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth()
}

/// 探测远端 PVE HTTPS 端点的服务端证书 SHA-256 指纹（64 位小写十六进制）
pub async fn fetch_server_fingerprint(endpoint: &str) -> Result<String, PveError> {
    let url = url::Url::parse(endpoint).map_err(|e| PveError::new(e.to_string(), 400))?;
    let host = url
        .host_str()
        .ok_or_else(|| PveError::new("invalid endpoint host", 400))?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url.port().unwrap_or(8006);
    let tcp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect((host, port)))
        .await
        .map_err(|_| PveError::new(t("pve.connectFailed"), 504))?
        .map_err(|e| PveError::new(e.to_string(), 502))?;

    let tls_cfg = Arc::new(build_pve_tls_config(None));
    let connector = TlsConnector::from(tls_cfg);
    let server_name = if let Ok(ip) = host.parse::<IpAddr>() {
        ServerName::IpAddress(ip.into())
    } else {
        ServerName::try_from(host.to_string())
            .map_err(|_| PveError::new("invalid server name", 400))?
    };
    let tls_stream = tokio::time::timeout(Duration::from_secs(10), connector.connect(server_name, tcp))
        .await
        .map_err(|_| PveError::new(t("pve.connectFailed"), 504))?
        .map_err(|e| PveError::new(e.to_string(), 502))?;

    let (_, conn) = tls_stream.get_ref();
    let cert = conn
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or_else(|| PveError::new("no peer certificate", 502))?;
    Ok(sha256_hex(cert.as_ref()))
}

#[derive(Clone)]
struct CachedGuest {
    vmid: i32,
    guest_type: PveGuestType,
}

pub struct HttpPveClient {
    endpoint: String,
    pve_node: String,
    auth_header: String,
    fingerprint: Option<String>,
    http: reqwest::Client,
    by_vmid: RwLock<HashMap<i32, CachedGuest>>,
    by_name: RwLock<HashMap<String, CachedGuest>>,
}

// PVE may encode VMIDs and /proc counters as decimal strings.
fn nonnegative_integer(v: &Value) -> Option<i64> {
    v.as_i64().filter(|n| *n >= 0).or_else(|| {
        let s = v.as_str()?;
        s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse().ok()).flatten()
    })
}

fn summary_vmid(v: &Value) -> Option<i32> {
    i32::try_from(nonnegative_integer(v.get("vmid")?)?).ok().filter(|n| *n > 0)
}

fn device_name(g: &PveInstanceFull, index: usize) -> String {
    let prefix = if g.guest_type == PveGuestType::Qemu { "tap" } else { "veth" };
    format!("{prefix}{}i{index}", g.vmid)
}

fn needs_netstat(g: &PveInstanceFull) -> bool {
    !g.template && g.status == "Running" && g.config.contains_key("net0") &&
        (0..2).any(|i| g.config.contains_key(&format!("net{i}"))
            && !g.state.as_ref().and_then(|s| s.nic_bytes.as_ref())
                .is_some_and(|m| m.contains_key(&device_name(g, i))))
}

impl HttpPveClient {
    // /netstat is one node-wide read (Sys.Audit). Use a single complete
    // sample per guest. Never substitute aggregate counters that include VPC.
    async fn supplement_nics(&self, guests: &mut [PveInstanceFull]) {
        if !guests.iter().any(needs_netstat) {
            return;
        }
        let rows = self.call(reqwest::Method::GET, &self.node_path("/netstat"), None).await;
        let mut samples = HashMap::new();
        if let Ok(Value::Array(rows)) = rows {
            for row in rows {
                let Some(vmid) = summary_vmid(&row) else { continue };
                let index = match row.get("dev").and_then(Value::as_str) {
                    Some("net0") => 0,
                    Some("net1") => 1,
                    _ => continue,
                };
                let bytes = row.get("in").and_then(nonnegative_integer)
                    .zip(row.get("out").and_then(nonnegative_integer)).map(|(rx, tx)| [rx, tx]);
                // An ambiguous or malformed interface invalidates this sample.
                samples.entry((vmid, index)).and_modify(|v| *v = None).or_insert(bytes);
            }
        }
        for g in guests.iter_mut().filter(|g| needs_netstat(g)) {
            let counters = (0..2).filter(|i| g.config.contains_key(&format!("net{i}")))
                .map(|i| Some((device_name(g, i), (*samples.get(&(g.vmid, i))?)?)))
                .collect::<Option<HashMap<_, _>>>();
            if let Some(state) = g.state.as_mut() {
                state.nic_bytes = counters;
            }
        }
    }

    pub fn new(
        endpoint: String,
        pve_node: String,
        token_id: String,
        token_secret: String,
        fingerprint: Option<String>,
    ) -> Self {
        let ep = endpoint.trim_end_matches('/').to_string();
        let node = if pve_node.trim().is_empty() {
            "pve".to_string()
        } else {
            pve_node.trim().to_string()
        };
        let tls_cfg = build_pve_tls_config(fingerprint.as_deref());
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls_cfg)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("reqwest client");
        Self {
            endpoint: ep,
            pve_node: node,
            auth_header: format!("PVEAPIToken={token_id}={token_secret}"),
            fingerprint,
            http,
            by_vmid: RwLock::new(HashMap::new()),
            by_name: RwLock::new(HashMap::new()),
        }
    }

    fn node_path(&self, suffix: &str) -> String {
        format!(
            "/api2/json/nodes/{}{suffix}",
            crate::crypto::urlencoding_component(&self.pve_node)
        )
    }

    fn guest_path(&self, gt: PveGuestType, vmid: i32, suffix: &str) -> String {
        format!("{}/{}/{vmid}{suffix}", self.node_path(""), gt.as_str())
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<Value, PveError> {
        let url = format!("{}{path}", self.endpoint);
        let mut req = self
            .http
            .request(method.clone(), &url)
            .header("Authorization", &self.auth_header);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| PveError::new(format!("{}: {e}", t("pve.connectFailed")), 502))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        if status >= 400 {
            let err_msg = parsed
                .as_ref()
                .and_then(|v| {
                    v.get("errors")
                        .and_then(|e| e.as_object())
                        .map(|m| {
                            m.iter()
                                .map(|(k, v)| format!("{k}: {}", value_to_string(v)))
                                .collect::<Vec<_>>()
                                .join("; ")
                        })
                        .or_else(|| v.get("message").and_then(|m| m.as_str()).map(String::from))
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if !text.is_empty() && text.len() < 300 {
                        text.clone()
                    } else {
                        t_vars("pve.requestFailed", &[("status", &status.to_string())])
                    }
                });
            return Err(PveError::new(err_msg, status));
        }
        Ok(parsed
            .and_then(|mut v| v.get_mut("data").map(Value::take))
            .unwrap_or(Value::Null))
    }

    async fn wait_task(&self, upid: &str, timeout_sec: u64) -> Result<(), PveError> {
        if upid.is_empty() {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_sec);
        let path = self.node_path(&format!(
            "/tasks/{}/status",
            crate::crypto::urlencoding_component(upid)
        ));
        let mut transient_errors = 0u32;
        loop {
            let st = match self.call(reqwest::Method::GET, &path, None).await {
                Ok(v) => {
                    transient_errors = 0;
                    v
                }
                Err(e) if (e.status_code == 0 || e.status_code >= 500) && transient_errors < 3 => {
                    transient_errors += 1;
                    tokio::time::sleep(Duration::from_millis(500 * transient_errors as u64)).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if status == "stopped" {
                let exit = st.get("exitstatus").and_then(|v| v.as_str()).unwrap_or("OK");
                if exit == "OK" || exit.starts_with("WARNINGS:") {
                    return Ok(());
                }
                return Err(PveError::new(exit, 500));
            }
            if tokio::time::Instant::now() > deadline {
                return Err(PveError::new(t("pve.taskTimeout"), 504));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn remember(&self, vmid: i32, name: &str, guest_type: PveGuestType) {
        let entry = CachedGuest { vmid, guest_type };
        self.by_vmid.write().await.insert(vmid, entry.clone());
        if !name.is_empty() {
            self.by_name.write().await.insert(name.to_string(), entry);
        }
    }

    async fn resolve_ref(&self, rf: &PveRef) -> Result<CachedGuest, PveError> {
        if let (Some(vmid), Some(gt)) = (rf.vmid, rf.guest_type) {
            return Ok(CachedGuest { vmid, guest_type: gt });
        }
        if let Some(vmid) = rf.vmid {
            if let Some(hit) = self.by_vmid.read().await.get(&vmid).cloned() {
                return Ok(hit);
            }
        }
        if !rf.name.is_empty() {
            if let Some(hit) = self.by_name.read().await.get(&rf.name).cloned() {
                return Ok(hit);
            }
            if let Ok(num) = rf.name.parse::<i32>() {
                if let Some(hit) = self.by_vmid.read().await.get(&num).cloned() {
                    return Ok(hit);
                }
            }
        }
        let all = self.list_instances().await?;
        for inst in all {
            let matches_vmid = rf.vmid.map(|id| id == inst.vmid).unwrap_or(false);
            let matches_name = !rf.name.is_empty()
                && (inst.name == rf.name || inst.vmid.to_string() == rf.name);
            if matches_vmid || matches_name {
                return Ok(CachedGuest {
                    vmid: inst.vmid,
                    guest_type: inst.guest_type,
                });
            }
        }
        Err(PveError::new(
            format!("PVE instance '{}' not found", rf.label()),
            404,
        ))
    }

    async fn resolve_lxc_template(&self, storage: &str, source: &PveImageSource) -> Result<String, PveError> {
        let alias = source.alias.trim();
        if alias.is_empty() {
            return Err(PveError::new(t("pve.imageMissing"), 400));
        }
        let re_volid = regex::Regex::new(r"^[A-Za-z0-9_.-]+:vztmpl/").unwrap();
        if re_volid.is_match(alias) {
            return Ok(alias.to_string());
        }
        let content_path = self.node_path(&format!(
            "/storage/{}/content?content=vztmpl",
            crate::crypto::urlencoding_component(storage)
        ));
        let existing = self
            .call(reqwest::Method::GET, &content_path, None)
            .await
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();

        if alias.starts_with("http://") || alias.starts_with("https://") || source.protocol == "pve-url" {
            let filename = filename_from_url(alias, ".tar.zst");
            let target_vol = format!("{storage}:vztmpl/{filename}");
            if existing
                .iter()
                .any(|e| e.get("volid").and_then(|v| v.as_str()) == Some(target_vol.as_str()))
            {
                return Ok(target_vol);
            }
            let dl_path = self.node_path(&format!(
                "/storage/{}/download-url",
                crate::crypto::urlencoding_component(storage)
            ));
            let upid = self
                .call(
                    reqwest::Method::POST,
                    &dl_path,
                    Some(json!({ "content": "vztmpl", "url": alias, "filename": filename })),
                )
                .await?;
            self.wait_task(upid.as_str().unwrap_or(""), 1800).await?;
            return Ok(target_vol);
        }

        if let Some(hit) = existing.iter().find_map(|e| {
            let vol = e.get("volid").and_then(|v| v.as_str())?;
            let file = vol.rsplit('/').next().unwrap_or("");
            if file == alias
                || file.starts_with(&format!("{alias}_"))
                || file.starts_with(&format!("{alias}-"))
                || file.starts_with(&format!("{alias}."))
            {
                Some(vol.to_string())
            } else {
                None
            }
        }) {
            return Ok(hit);
        }

        let apl = self
            .call(reqwest::Method::GET, &self.node_path("/aplinfo"), None)
            .await
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let picked = apl.iter().rev().find(|a| {
            let tmpl = a.get("template").and_then(|v| v.as_str()).unwrap_or("");
            let pkg = a.get("package").and_then(|v| v.as_str()).unwrap_or("");
            tmpl == alias
                || tmpl.starts_with(&format!("{alias}_"))
                || tmpl.starts_with(&format!("{alias}-"))
                || pkg == alias
        });
        let Some(tmpl_name) = picked.and_then(|a| a.get("template").and_then(|v| v.as_str())) else {
            return Err(PveError::new(
                t_vars("pve.lxcTemplateNotFound", &[("alias", alias), ("storage", storage)]),
                404,
            ));
        };
        let upid = self
            .call(
                reqwest::Method::POST,
                &self.node_path("/aplinfo"),
                Some(json!({ "storage": storage, "template": tmpl_name })),
            )
            .await?;
        self.wait_task(upid.as_str().unwrap_or(""), 1800).await?;
        Ok(format!("{storage}:vztmpl/{tmpl_name}"))
    }

    async fn resolve_kvm_source(
        &self,
        storage: &str,
        source: &PveImageSource,
    ) -> Result<KvmSourceResolved, PveError> {
        let raw = source
            .vm_source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| source.alias.trim());
        if raw.is_empty() {
            return Err(PveError::new(t("pve.imageMissing"), 400));
        }
        let num_str = raw.strip_prefix("template:").unwrap_or(raw);
        if let Ok(vmid) = num_str.parse::<i32>() {
            return Ok(KvmSourceResolved::Clone(vmid));
        }
        let re_local = regex::Regex::new(r"^[A-Za-z0-9_.-]+:(?:import|iso)/").unwrap();
        if re_local.is_match(raw) || raw.starts_with('/') {
            return Ok(KvmSourceResolved::Import(raw.to_string()));
        }
        if raw.starts_with("http://") || raw.starts_with("https://") {
            let filename = filename_from_url(raw, ".qcow2");
            for content in ["import", "iso"] {
                let path = self.node_path(&format!(
                    "/storage/{}/content?content={content}",
                    crate::crypto::urlencoding_component(storage)
                ));
                let items = self
                    .call(reqwest::Method::GET, &path, None)
                    .await
                    .ok()
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();
                let volid = format!("{storage}:{content}/{filename}");
                if items
                    .iter()
                    .any(|e| e.get("volid").and_then(|v| v.as_str()) == Some(volid.as_str()))
                {
                    return Ok(KvmSourceResolved::Import(volid));
                }
            }
            for content in ["import", "iso"] {
                let dl_path = self.node_path(&format!(
                    "/storage/{}/download-url",
                    crate::crypto::urlencoding_component(storage)
                ));
                match self
                    .call(
                        reqwest::Method::POST,
                        &dl_path,
                        Some(json!({ "content": content, "url": raw, "filename": filename })),
                    )
                    .await
                {
                    Ok(upid) => {
                        self.wait_task(upid.as_str().unwrap_or(""), 1800).await?;
                        return Ok(KvmSourceResolved::Import(format!("{storage}:{content}/{filename}")));
                    }
                    Err(e) if content == "import" && e.status_code < 500 => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        let all = self.list_instances().await?;
        if let Some(tmpl) = all.iter().find(|i| {
            i.guest_type == PveGuestType::Qemu
                && i.template
                && (i.name == raw || i.config.get("name").map(value_to_string).as_deref() == Some(raw))
        }) {
            return Ok(KvmSourceResolved::Clone(tmpl.vmid));
        }
        Err(PveError::new(
            t_vars("pve.kvmTemplateNotFound", &[("source", raw)]),
            404,
        ))
    }

    async fn normalize_instance(
        &self,
        gt: PveGuestType,
        summary: &Value,
        cfg: PveConfig,
        addresses: Vec<PveNetworkAddress>,
    ) -> PveInstanceFull {
        let vmid = summary_vmid(summary).unwrap_or(0);
        let description = cfg.get("description").map(value_to_string).unwrap_or_default();
        let (_, panel_name) = parse_pve_metadata(Some(&description));
        let fallback_name = match gt {
            PveGuestType::Qemu => cfg
                .get("name")
                .map(value_to_string)
                .or_else(|| summary.get("name").and_then(|v| v.as_str()).map(String::from)),
            PveGuestType::Lxc => cfg
                .get("hostname")
                .map(value_to_string)
                .or_else(|| summary.get("name").and_then(|v| v.as_str()).map(String::from)),
        }
        .unwrap_or_default();
        let resolved_name = panel_name
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!fallback_name.trim().is_empty()).then_some(fallback_name.trim().to_string()))
            .unwrap_or_else(|| format!("{}-{vmid}", gt.as_str()));

        let status = pve_status_label(summary.get("status").and_then(|v| v.as_str()));
        let running = status == "Running";
        let root_key = if gt == PveGuestType::Lxc {
            "rootfs".to_string()
        } else {
            detect_qemu_root_key(&cfg)
        };
        let maxdisk = summary.get("maxdisk").and_then(|v| v.as_i64()).unwrap_or(0);
        let root_size = if maxdisk > 0 {
            maxdisk
        } else {
            cfg.get(&root_key)
                .map(|v| parse_pve_disk_size_bytes(&value_to_string(v)))
                .unwrap_or(0)
        };
        let net0 = cfg.get("net0").map(value_to_string).unwrap_or_default();
        let re_mac = regex::Regex::new(r"(?i)([0-9a-f]{2}(?::[0-9a-f]{2}){5})").unwrap();
        let mac = re_mac
            .captures(&net0)
            .and_then(|c| c.get(1).map(|m| m.as_str().to_ascii_lowercase()))
            .unwrap_or_default();
        let host_iface = format!("{}{vmid}i0", if gt == PveGuestType::Lxc { "veth" } else { "tap" });

        let mut disk_map = HashMap::new();
        disk_map.insert(
            "root".to_string(),
            PveDiskUsage {
                usage: summary.get("disk").and_then(|v| v.as_i64()).unwrap_or(0),
                total: Some(root_size),
            },
        );
        let network = if running {
            let mut m = HashMap::new();
            m.insert(
                "eth0".to_string(),
                PveNicState {
                    addresses,
                    counters: PveNetworkCounters {
                        bytes_received: summary.get("netin").and_then(|v| v.as_i64()).unwrap_or(0),
                        bytes_sent: summary.get("netout").and_then(|v| v.as_i64()).unwrap_or(0),
                        packets_received: 0,
                        packets_sent: 0,
                    },
                    hwaddr: mac,
                    host_name: host_iface,
                    mtu: 1500,
                    state: "up".to_string(),
                    kind: "broadcast".to_string(),
                },
            );
            Some(m)
        } else {
            None
        };
        let mem_total = summary
            .get("maxmem")
            .and_then(|v| v.as_i64())
            .or_else(|| cfg.get("memory").and_then(|v| value_to_string(v).parse::<i64>().ok()).map(|m| m * 1024 * 1024));
        let state = PveInstanceState {
            status: status.clone(),
            cpu_ratio: Some(if running {
                summary.get("cpu").and_then(|v| v.as_f64()).unwrap_or(0.0)
            } else {
                0.0
            }),
            cpus: summary
                .get("cpus")
                .or_else(|| summary.get("maxcpu"))
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))),
            disk_read_bytes: summary.get("diskread").and_then(Value::as_i64),
            disk_write_bytes: summary.get("diskwrite").and_then(Value::as_i64),
            nic_bytes: summary.get("nics").and_then(Value::as_object).map(|map| {
                map.iter().filter_map(|(key, nic)| {
                    let rx = nonnegative_integer(nic.get("netin")?)?;
                    let tx = nonnegative_integer(nic.get("netout")?)?;
                    Some((key.clone(), [rx, tx]))
                }).collect()
            }),
            disk: Some(disk_map),
            memory: PveMemoryState {
                usage: if running { summary.get("mem").and_then(|v| v.as_i64()).unwrap_or(0) } else { 0 },
                usage_peak: if running { summary.get("mem").and_then(|v| v.as_i64()).unwrap_or(0) } else { 0 },
                total: mem_total,
                swap_usage: if running { summary.get("swap").and_then(|v| v.as_i64()).unwrap_or(0) } else { 0 },
                swap_usage_peak: if running { summary.get("swap").and_then(|v| v.as_i64()).unwrap_or(0) } else { 0 },
            },
            network,
            pid: if running { summary.get("pid").and_then(|v| v.as_i64()).unwrap_or(0) } else { 0 },
            processes: 0,
            uptime: summary.get("uptime").and_then(|v| v.as_i64()),
            cpu: PveCpuState { usage: 0, allocated_time: None },
        };
        let template = summary.get("template").and_then(|v| v.as_i64()) == Some(1)
            || cfg.get("template").and_then(|v| v.as_i64()) == Some(1);
        self.remember(vmid, &resolved_name, gt).await;
        PveInstanceFull {
            vmid,
            name: resolved_name,
            guest_type: gt,
            kind: gt.instance_type().to_string(),
            status,
            template,
            description,
            config: cfg,
            created_at: chrono::Utc::now().to_rfc3339(),
            state: Some(state),
        }
    }

    async fn connect_pve_ws(
        &self,
        path: &str,
    ) -> Result<tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>, PveError> {
        let ws_base = self
            .endpoint
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        let full = format!("{ws_base}{path}");
        let mut req = full
            .into_client_request()
            .map_err(|e| PveError::new(e.to_string(), 502))?;
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&self.auth_header)
                .map_err(|e| PveError::new(e.to_string(), 500))?,
        );
        let tls_cfg = Arc::new(build_pve_tls_config(self.fingerprint.as_deref()));
        let connector = Connector::Rustls(tls_cfg);
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(connector)),
        )
        .await
        .map_err(|_| PveError::new(t("pve.connectFailed"), 504))?
        .map_err(|e| PveError::new(e.to_string(), 502))?;
        Ok(ws)
    }

    async fn open_term_proxy(&self, rf: &PveRef, cols: u16, rows: u16) -> Result<TerminalHandle, PveError> {
        let g = self.resolve_ref(rf).await?;
        let body = if g.guest_type == PveGuestType::Qemu {
            Some(json!({ "serial": "serial0" }))
        } else {
            None
        };
        let data = self
            .call(
                reqwest::Method::POST,
                &self.guest_path(g.guest_type, g.vmid, "/termproxy"),
                body,
            )
            .await?;
        let port = data
            .get("port")
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(0);
        let ticket = data.get("ticket").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if port == 0 || ticket.is_empty() {
            return Err(PveError::new("PVE termproxy returned invalid port or ticket", 502));
        }
        let user = data.get("user").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let ws_path = format!(
            "{}?port={port}&vncticket={}",
            self.guest_path(g.guest_type, g.vmid, "/vncwebsocket"),
            crate::crypto::urlencoding_component(&ticket)
        );
        let ws = self.connect_pve_ws(&ws_path).await?;
        let (mut ws_tx, mut ws_rx) = ws.split();
        let _ = ws_tx.send(WsMsg::Text(format!("{user}:{ticket}\n").into())).await;
        let _ = ws_tx.send(WsMsg::Text(format!("1:{cols}:{rows}:").into())).await;

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<TerminalCmd>();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel::<TerminalEvent>();

        tokio::spawn(async move {
            let mut authed = false;
            let mut keepalive = tokio::time::interval(Duration::from_secs(30));
            keepalive.tick().await;
            loop {
                tokio::select! {
                    _ = keepalive.tick() => {
                        if ws_tx.send(WsMsg::Text("2".into())).await.is_err() {
                            break;
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(TerminalCmd::Input(bytes)) => {
                                let text = String::from_utf8_lossy(&bytes);
                                let frame = format!("0:{}:{text}", text.len());
                                if ws_tx.send(WsMsg::Text(frame.into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(TerminalCmd::Resize { cols, rows }) => {
                                let _ = ws_tx.send(WsMsg::Text(format!("1:{cols}:{rows}:").into())).await;
                            }
                            Some(TerminalCmd::Close) | None => {
                                let _ = ws_tx.close().await;
                                break;
                            }
                        }
                    }
                    msg = ws_rx.next() => {
                        match msg {
                            Some(Ok(WsMsg::Binary(b))) => {
                                let data = b.to_vec();
                                if !authed {
                                    authed = true;
                                    if data.len() >= 2 && data[0] == b'O' && data[1] == b'K' {
                                        if data.len() > 2 {
                                            let _ = evt_tx.send(TerminalEvent::Data(data[2..].to_vec()));
                                        }
                                        continue;
                                    }
                                }
                                let _ = evt_tx.send(TerminalEvent::Data(data));
                            }
                            Some(Ok(WsMsg::Text(t_str))) => {
                                let data = t_str.as_bytes().to_vec();
                                if !authed {
                                    authed = true;
                                    if data.len() >= 2 && data[0] == b'O' && data[1] == b'K' {
                                        if data.len() > 2 {
                                            let _ = evt_tx.send(TerminalEvent::Data(data[2..].to_vec()));
                                        }
                                        continue;
                                    }
                                }
                                let _ = evt_tx.send(TerminalEvent::Data(data));
                            }
                            Some(Ok(WsMsg::Close(_))) | None => {
                                let _ = evt_tx.send(TerminalEvent::Exit(None));
                                break;
                            }
                            Some(Err(e)) => {
                                let _ = evt_tx.send(TerminalEvent::Exit(Some(e.to_string())));
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        Ok(TerminalHandle { tx: cmd_tx, rx: evt_rx })
    }

    async fn open_vnc_console(
        &self,
        rf: &PveRef,
        existing_ticket: Option<PveVncTicket>,
    ) -> Result<TerminalHandle, PveError> {
        let g = self.resolve_ref(rf).await?;
        let ticket = match existing_ticket {
            Some(t) => t,
            None => self.create_vnc_ticket(rf).await?,
        };
        let ws_path = format!(
            "{}?port={}&vncticket={}",
            self.guest_path(g.guest_type, g.vmid, "/vncwebsocket"),
            ticket.port,
            crate::crypto::urlencoding_component(&ticket.ticket)
        );
        let ws = self.connect_pve_ws(&ws_path).await?;
        let (mut ws_tx, mut ws_rx) = ws.split();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<TerminalCmd>();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel::<TerminalEvent>();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(TerminalCmd::Input(bytes)) => {
                                if ws_tx.send(WsMsg::Binary(bytes.into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(TerminalCmd::Resize { .. }) => {}
                            Some(TerminalCmd::Close) | None => {
                                let _ = ws_tx.close().await;
                                break;
                            }
                        }
                    }
                    msg = ws_rx.next() => {
                        match msg {
                            Some(Ok(WsMsg::Binary(b))) => {
                                let _ = evt_tx.send(TerminalEvent::Data(b.to_vec()));
                            }
                            Some(Ok(WsMsg::Text(t_str))) => {
                                let _ = evt_tx.send(TerminalEvent::Data(t_str.as_bytes().to_vec()));
                            }
                            Some(Ok(WsMsg::Close(_))) | None => {
                                let _ = evt_tx.send(TerminalEvent::Exit(None));
                                break;
                            }
                            Some(Err(e)) => {
                                let _ = evt_tx.send(TerminalEvent::Exit(Some(e.to_string())));
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        });
        Ok(TerminalHandle { tx: cmd_tx, rx: evt_rx })
    }
}

enum KvmSourceResolved {
    Clone(i32),
    Import(String),
}

#[async_trait]
impl PveApi for HttpPveClient {
    fn endpoint(&self) -> &str { &self.endpoint }
    fn pve_node(&self) -> &str { &self.pve_node }

    async fn get_server(&self) -> Result<PveServer, PveError> {
        let ver = self.call(reqwest::Method::GET, "/api2/json/version", None).await?;
        let nodes_val = self.call(reqwest::Method::GET, "/api2/json/nodes", None).await.unwrap_or(json!([]));
        let nodes: Vec<String> = nodes_val
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|n| n.get("node").and_then(|v| v.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let status = self.call(reqwest::Method::GET, &self.node_path("/status"), None).await.unwrap_or(json!({}));
        let cluster = self.call(reqwest::Method::GET, "/api2/json/cluster/status", None).await.ok();
        let cluster_name = cluster
            .as_ref()
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.iter().find(|e| e.get("type").and_then(|v| v.as_str()) == Some("cluster")))
            .and_then(|e| e.get("name").and_then(|v| v.as_str()))
            .map(String::from);
        let machine = status
            .pointer("/current-kernel/machine")
            .and_then(|v| v.as_str())
            .unwrap_or("x86_64");
        let arch = if machine.to_ascii_lowercase().contains("aarch64") || machine.to_ascii_lowercase().contains("arm64") {
            "aarch64"
        } else {
            "x86_64"
        };
        let kernel = status
            .pointer("/current-kernel/release")
            .and_then(|v| v.as_str())
            .or_else(|| status.get("kversion").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();
        let version = ver.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let release = ver.get("release").and_then(|v| v.as_str()).unwrap_or("").to_string();
        Ok(PveServer {
            pve_node: self.pve_node.clone(),
            version: version.clone(),
            release,
            kernel,
            arch: arch.to_string(),
            os_name: Some("Proxmox VE".to_string()),
            os_version: Some(version),
            nodes,
            cluster_name,
        })
    }

    async fn get_resources(&self) -> Result<PveResources, PveError> {
        let status = self.call(reqwest::Method::GET, &self.node_path("/status"), None).await?;
        let disks_raw = self
            .call(reqwest::Method::GET, &self.node_path("/disks/list"), None)
            .await
            .unwrap_or(json!([]));
        let nics = self.list_networks().await.unwrap_or_default();
        let machine = status
            .pointer("/current-kernel/machine")
            .and_then(|v| v.as_str())
            .unwrap_or("x86_64");
        let arch = if machine.to_ascii_lowercase().contains("aarch64") || machine.to_ascii_lowercase().contains("arm64") {
            "aarch64"
        } else {
            "x86_64"
        };
        let cpus = status.pointer("/cpuinfo/cpus").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
        let sockets = status.pointer("/cpuinfo/sockets").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
        let cores = status.pointer("/cpuinfo/cores").and_then(|v| v.as_i64()).unwrap_or(cpus as i64) as i32;
        let mhz = status
            .pointer("/cpuinfo/mhz")
            .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .map(|f| f.round() as i32);
        let load = status.get("loadavg").and_then(|v| v.as_array()).map(|a| {
            let get_f = |i: usize| {
                a.get(i)
                    .and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
                    .unwrap_or(0.0)
            };
            PveLoadAvg { avg1: get_f(0), avg5: get_f(1), avg15: get_f(2) }
        });
        let disks = disks_raw
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|d| {
                        let size = d.get("size").and_then(|v| v.as_i64()).unwrap_or(0);
                        if size <= 0 { return None; }
                        let kind = d.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let ssd = if !kind.is_empty() {
                            Some(kind.to_ascii_lowercase().contains("ssd") || kind.to_ascii_lowercase().contains("nvme"))
                        } else {
                            d.get("rpm").and_then(|v| v.as_i64()).map(|r| r == 0)
                        };
                        Some(PveDiskInfo {
                            name: d.get("devpath").and_then(|v| v.as_str()).unwrap_or("").trim_start_matches("/dev/").to_string(),
                            model: d.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            kind,
                            size,
                            ssd,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let nic_infos = nics
            .into_iter()
            .filter(|n| matches!(n.kind.as_str(), "eth" | "bond" | "bridge"))
            .map(|n| PveNicInfo {
                name: n.iface,
                kind: n.kind,
                active: n.active,
                cidr: n.cidr,
                address: n.address,
                bridge_ports: n.bridge_ports,
            })
            .collect();
        Ok(PveResources {
            cpu_percent: status.get("cpu").and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
                .filter(|n| (0.0..=1.0).contains(n)).map(|n| n * 100.0),
            ksm_shared: status.pointer("/ksm/shared").and_then(nonnegative_integer),
            cpu: PveCpuInfo {
                total: cpus,
                sockets,
                cores_per_socket: cores,
                model: status.pointer("/cpuinfo/model").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                mhz,
                architecture: arch.to_string(),
            },
            memory: PveMemInfo {
                total: status.pointer("/memory/total").and_then(|v| v.as_i64()).unwrap_or(0),
                used: status.pointer("/memory/used").and_then(|v| v.as_i64()).unwrap_or(0),
            },
            swap: status.get("swap").map(|sw| PveMemInfo {
                total: sw.get("total").and_then(|v| v.as_i64()).unwrap_or(0),
                used: sw.get("used").and_then(|v| v.as_i64()).unwrap_or(0),
            }),
            uptime: status.get("uptime").and_then(|v| v.as_i64()),
            load,
            disks,
            nics: nic_infos,
        })
    }

    async fn list_storage_pools(&self) -> Result<Vec<PveStoragePool>, PveError> {
        let node_st = self.call(reqwest::Method::GET, &self.node_path("/storage"), None).await?;
        let defs = self.call(reqwest::Method::GET, "/api2/json/storage", None).await.unwrap_or(json!([]));
        let mut def_map = HashMap::new();
        if let Some(arr) = defs.as_array() {
            for d in arr {
                if let Some(name) = d.get("storage").and_then(|v| v.as_str()) {
                    def_map.insert(name.to_string(), d.clone());
                }
            }
        }
        let mut out = Vec::new();
        if let Some(arr) = node_st.as_array() {
            for s in arr {
                let name = s.get("storage").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let def = def_map.get(&name);
                let active = s.get("active").and_then(|v| v.as_i64()).unwrap_or(0) != 0;
                let source = def.and_then(|d| {
                    d.get("pool")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| {
                            d.get("vgname").and_then(|v| v.as_str()).map(|vg| {
                                if let Some(tp) = d.get("thinpool").and_then(|v| v.as_str()) {
                                    format!("{vg}/{tp}")
                                } else {
                                    vg.to_string()
                                }
                            })
                        })
                        .or_else(|| d.get("path").and_then(|v| v.as_str()).map(String::from))
                });
                out.push(PveStoragePool {
                    name,
                    driver: s.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    status: if active { "Available" } else { "Inactive" }.to_string(),
                    active,
                    enabled: s.get("enabled").and_then(|v| v.as_i64()).unwrap_or(1) != 0,
                    shared: s.get("shared").and_then(|v| v.as_i64()).unwrap_or(0) != 0,
                    content: s
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .split(',')
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .map(String::from)
                        .collect(),
                    total: s.get("total").and_then(|v| v.as_i64()).unwrap_or(0),
                    used: s.get("used").and_then(|v| v.as_i64()).unwrap_or(0),
                    avail: s.get("avail").and_then(|v| v.as_i64()).unwrap_or(0),
                    path: def.and_then(|d| d.get("path").and_then(|v| v.as_str()).map(String::from)),
                    source,
                });
            }
        }
        Ok(out)
    }

    async fn get_storage_pool(&self, pool: &str) -> Result<PveStoragePool, PveError> {
        self.list_storage_pools()
            .await?
            .into_iter()
            .find(|p| p.name == pool)
            .ok_or_else(|| PveError::new(format!("Storage pool '{pool}' not found"), 404))
    }

    async fn create_storage_pool(&self, req: PveStoragePoolCreate) -> Result<(), PveError> {
        let mut body = serde_json::Map::new();
        body.insert("storage".into(), json!(req.storage));
        body.insert("type".into(), json!(req.kind));
        body.insert("content".into(), json!(req.content.unwrap_or_else(|| "images,rootdir".into())));
        body.insert("nodes".into(), json!(req.nodes.unwrap_or_else(|| self.pve_node.clone())));
        if let Some(v) = req.path { body.insert("path".into(), json!(v)); }
        if let Some(v) = req.pool { body.insert("pool".into(), json!(v)); }
        if let Some(v) = req.vgname { body.insert("vgname".into(), json!(v)); }
        if let Some(v) = req.thinpool { body.insert("thinpool".into(), json!(v)); }
        self.call(reqwest::Method::POST, "/api2/json/storage", Some(Value::Object(body))).await?;
        Ok(())
    }

    async fn delete_storage_pool(&self, name: &str) -> Result<(), PveError> {
        let path = format!("/api2/json/storage/{}", crate::crypto::urlencoding_component(name));
        self.call(reqwest::Method::DELETE, &path, None).await?;
        Ok(())
    }

    async fn list_networks(&self) -> Result<Vec<PveNetwork>, PveError> {
        let val = self.call(reqwest::Method::GET, &self.node_path("/network"), None).await?;
        let mut out = Vec::new();
        if let Some(arr) = val.as_array() {
            for n in arr {
                let address = n.get("address").and_then(|v| v.as_str()).map(String::from);
                let netmask = n.get("netmask").and_then(|v| v.as_str()).map(String::from);
                let cidr = n
                    .get("cidr")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or_else(|| match (&address, &netmask) {
                        (Some(a), Some(m)) => Some(format!("{a}/{}", netmask_to_prefix(m))),
                        _ => None,
                    });
                out.push(PveNetwork {
                    iface: n.get("iface").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    kind: n.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    active: n.get("active").and_then(|v| v.as_i64()).unwrap_or(0) != 0,
                    autostart: n.get("autostart").and_then(|v| v.as_i64()).unwrap_or(0) != 0,
                    cidr,
                    address,
                    netmask,
                    gateway: n.get("gateway").and_then(|v| v.as_str()).map(String::from),
                    bridge_ports: n.get("bridge_ports").and_then(|v| v.as_str()).map(String::from),
                    comments: n.get("comments").and_then(|v| v.as_str()).map(String::from),
                });
            }
        }
        Ok(out)
    }

    async fn get_network(&self, iface: &str) -> Result<PveNetwork, PveError> {
        self.list_networks()
            .await?
            .into_iter()
            .find(|n| n.iface == iface)
            .ok_or_else(|| PveError::new(format!("Network interface '{iface}' not found"), 404))
    }

    async fn create_network(&self, req: PveNetworkCreate) -> Result<(), PveError> {
        let mut body = serde_json::Map::new();
        body.insert("iface".into(), json!(req.iface));
        body.insert("type".into(), json!("bridge"));
        body.insert("autostart".into(), json!(if req.autostart { 1 } else { 0 }));
        if let Some(c) = req.cidr { body.insert("cidr".into(), json!(c)); }
        if let Some(c) = req.comments { body.insert("comments".into(), json!(c)); }
        self.call(reqwest::Method::POST, &self.node_path("/network"), Some(Value::Object(body))).await?;
        let upid = self.call(reqwest::Method::PUT, &self.node_path("/network"), None).await?;
        if let Some(u) = upid.as_str() {
            self.wait_task(u, 60).await?;
        }
        Ok(())
    }

    async fn delete_network(&self, iface: &str) -> Result<(), PveError> {
        let path = self.node_path(&format!("/network/{}", crate::crypto::urlencoding_component(iface)));
        self.call(reqwest::Method::DELETE, &path, None).await?;
        let upid = self.call(reqwest::Method::PUT, &self.node_path("/network"), None).await?;
        if let Some(u) = upid.as_str() {
            self.wait_task(u, 60).await?;
        }
        Ok(())
    }

    async fn get_network_state(&self, _iface: &str) -> Result<PveNetworkState, PveError> {
        if let Ok(rrd) = self.call(reqwest::Method::GET, &self.node_path("/rrddata?timeframe=hour"), None).await {
            if let Some(arr) = rrd.as_array() {
                if let Some(last) = arr.iter().rev().find(|p| p.get("netin").and_then(|v| v.as_f64()).is_some() || p.get("netout").and_then(|v| v.as_f64()).is_some()) {
                    let rx = last.get("netin").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0).round() as i64;
                    let tx = last.get("netout").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0).round() as i64;
                    return Ok(PveNetworkState {
                        state: Some("up".to_string()),
                        mtu: Some(1500),
                        bytes_received: None,
                        bytes_sent: None,
                        rate: Some((rx, tx)),
                    });
                }
            }
        }
        Ok(PveNetworkState {
            state: Some("up".to_string()),
            mtu: Some(1500),
            rate: Some((0, 0)),
            ..Default::default()
        })
    }

    async fn next_vmid(&self) -> Result<i32, PveError> {
        let val = self.call(reqwest::Method::GET, "/api2/json/cluster/nextid", None).await?;
        Ok(val
            .as_i64()
            .or_else(|| val.as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(100) as i32)
    }

    async fn list_instances(&self) -> Result<Vec<PveInstanceFull>, PveError> {
        self.list_metrics(false).await
    }

    async fn list_metrics(&self, full: bool) -> Result<Vec<PveInstanceFull>, PveError> {
        // QEMU only reports per-tap and block counters for full status.
        let qemu_path = if full { "/qemu?full=1" } else { "/qemu" };
        let lxc = self.call(reqwest::Method::GET, &self.node_path("/lxc"), None).await.unwrap_or(json!([]));
        let qemu = match self.call(reqwest::Method::GET, &self.node_path(qemu_path), None).await {
            Ok(list) => list,
            Err(e) if full => {
                // A failed full request must not block other metrics or recovery.
                tracing::warn!("PVE full metrics unavailable: {}", e.message);
                self.call(reqwest::Method::GET, &self.node_path("/qemu"), None).await?
            }
            Err(_) => json!([]),
        };
        let mut out = Vec::new();
        for (gt, list) in [(PveGuestType::Lxc, lxc), (PveGuestType::Qemu, qemu)] {
            if let Some(arr) = list.as_array() {
                for summary in arr {
                    let Some(vmid) = summary_vmid(summary) else { continue };
                    let cfg_val = self
                        .call(reqwest::Method::GET, &self.guest_path(gt, vmid, "/config"), None)
                        .await
                        .unwrap_or(json!({}));
                    let cfg: PveConfig = cfg_val
                        .as_object()
                        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                        .unwrap_or_default();
                    out.push(self.normalize_instance(gt, summary, cfg, Vec::new()).await);
                }
            }
        }
        if full {
            self.supplement_nics(&mut out).await;
        }
        Ok(out)
    }

    async fn get_instance(&self, rf: &PveRef) -> Result<PveInstance, PveError> {
        let g = self.resolve_ref(rf).await?;
        let mut status = self
            .call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/status/current"), None)
            .await?;
        if let Some(obj) = status.as_object_mut() {
            obj.insert("vmid".into(), json!(g.vmid));
        }
        let cfg_val = self
            .call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/config"), None)
            .await?;
        let cfg: PveConfig = cfg_val
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let full = self.normalize_instance(g.guest_type, &status, cfg, Vec::new()).await;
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
        let g = self.resolve_ref(rf).await?;
        let mut status = self
            .call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/status/current"), None)
            .await?;
        if let Some(obj) = status.as_object_mut() {
            obj.insert("vmid".into(), json!(g.vmid));
        }
        let cfg_val = self
            .call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/config"), None)
            .await?;
        let cfg: PveConfig = cfg_val
            .as_object()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let mut addresses = Vec::new();
        if status.get("status").and_then(|v| v.as_str()).map(|s| s.eq_ignore_ascii_case("running")).unwrap_or(false) {
            if g.guest_type == PveGuestType::Lxc {
                if let Ok(ifaces) = self.call(reqwest::Method::GET, &self.guest_path(PveGuestType::Lxc, g.vmid, "/interfaces"), None).await {
                    addresses = parse_lxc_interfaces(&ifaces);
                }
            } else if let Ok(res) = self.call(reqwest::Method::GET, &self.guest_path(PveGuestType::Qemu, g.vmid, "/agent/network-get-interfaces"), None).await {
                if let Some(result) = res.get("result") {
                    addresses = parse_qemu_agent_interfaces(result);
                }
            }
        }
        let mut full = self.normalize_instance(g.guest_type, &status, cfg, addresses).await;
        self.supplement_nics(std::slice::from_mut(&mut full)).await;
        Ok(full.state.unwrap())
    }

    async fn instance_exists(&self, rf: &PveRef) -> Result<bool, PveError> {
        match self.get_instance(rf).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn create_instance(&self, req: PveInstanceCreate) -> Result<(), PveError> {
        if req.guest_type == PveGuestType::Lxc {
            let ostemplate = self.resolve_lxc_template(&req.template_storage, &req.source).await?;
            let mut body = serde_json::Map::new();
            for (k, v) in &req.config {
                body.insert(k.clone(), v.clone());
            }
            body.insert("vmid".into(), json!(req.vmid));
            body.insert("hostname".into(), json!(req.hostname));
            body.insert("ostemplate".into(), json!(ostemplate));
            body.insert("rootfs".into(), json!(format!("{}:{}", req.storage_pool, req.disk_gb)));
            body.insert("start".into(), json!(if req.start { 1 } else { 0 }));
            if let Some(pw) = &req.password {
                body.insert("password".into(), json!(pw));
            }
            if !req.ssh_keys.is_empty() {
                body.insert("ssh-public-keys".into(), json!(format!("{}\n", req.ssh_keys.join("\n"))));
            }
            let upid = self.call(reqwest::Method::POST, &self.node_path("/lxc"), Some(Value::Object(body))).await?;
            self.wait_task(upid.as_str().unwrap_or(""), 1800).await?;
            self.remember(req.vmid, &req.name, PveGuestType::Lxc).await;
            return Ok(());
        }

        let resolved = self.resolve_kvm_source(&req.template_storage, &req.source).await?;
        let mut ci_base = serde_json::Map::new();
        ci_base.insert("ciuser".into(), json!("root"));
        if let Some(pw) = &req.password {
            ci_base.insert("cipassword".into(), json!(pw));
        }
        if !req.ssh_keys.is_empty() {
            ci_base.insert(
                "sshkeys".into(),
                json!(crate::crypto::urlencoding_component(&req.ssh_keys.join("\n"))),
            );
        }

        match resolved {
            KvmSourceResolved::Clone(tmpl_vmid) => {
                let upid = self
                    .call(
                        reqwest::Method::POST,
                        &self.guest_path(PveGuestType::Qemu, tmpl_vmid, "/clone"),
                        Some(json!({
                            "newid": req.vmid,
                            "name": req.name,
                            "full": 1,
                            "storage": req.storage_pool
                        })),
                    )
                    .await?;
                self.wait_task(upid.as_str().unwrap_or(""), 1800).await?;
                let cloned_val = self
                    .call(reqwest::Method::GET, &self.guest_path(PveGuestType::Qemu, req.vmid, "/config"), None)
                    .await?;
                let cloned: PveConfig = cloned_val
                    .as_object()
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default();
                let root_key = detect_qemu_root_key(&cloned);
                let mut patch = serde_json::Map::new();
                for (k, v) in &req.config { patch.insert(k.clone(), v.clone()); }
                for (k, v) in ci_base { patch.insert(k, v); }
                patch.insert("name".into(), json!(req.name));
                patch.insert("agent".into(), json!("enabled=1"));
                patch.insert("serial0".into(), json!("socket"));
                if !cloned.values().any(|v| value_to_string(v).contains(":cloudinit")) {
                    patch.insert("ide2".into(), json!(format!("{}:cloudinit", req.storage_pool)));
                }
                if let (Some(root_val), Some(lim)) = (cloned.get(&root_key), req.disk_limits.as_ref()) {
                    patch.insert(root_key.clone(), json!(replace_disk_io(&value_to_string(root_val), Some(lim))));
                }
                let rf = PveRef { vmid: Some(req.vmid), name: req.name.clone(), guest_type: Some(PveGuestType::Qemu) };
                // A multi-socket template must not multiply the requested vCPU count.
                patch.insert("sockets".into(), json!(1));
                self.update_config(&rf, patch.into_iter().collect(), &[]).await?;
                self.resize_disk(&rf, &root_key, req.disk_gb).await?;
                self.remember(req.vmid, &req.name, PveGuestType::Qemu).await;
                if req.start {
                    self.set_state(&rf, "start", false, 60).await?;
                }
            }
            KvmSourceResolved::Import(import_from) => {
                let scsi0 = append_disk_io(
                    &format!("{}:0,import-from={import_from}", req.storage_pool),
                    req.disk_limits.as_ref(),
                );
                let mut body = serde_json::Map::new();
                body.insert("ostype".into(), json!("l26"));
                body.insert("scsihw".into(), json!("virtio-scsi-pci"));
                body.insert("sockets".into(), json!(1));
                body.insert("balloon".into(), json!(0));
                body.insert("vga".into(), json!("std"));
                body.insert("serial0".into(), json!("socket"));
                body.insert("agent".into(), json!("enabled=1"));
                body.insert("boot".into(), json!("order=scsi0"));
                body.insert("ide2".into(), json!(format!("{}:cloudinit", req.storage_pool)));
                for (k, v) in &req.config { body.insert(k.clone(), v.clone()); }
                for (k, v) in ci_base { body.insert(k, v); }
                body.insert("vmid".into(), json!(req.vmid));
                body.insert("name".into(), json!(req.name));
                body.insert("scsi0".into(), json!(scsi0));
                body.insert("start".into(), json!(0));
                let upid = self.call(reqwest::Method::POST, &self.node_path("/qemu"), Some(Value::Object(body))).await?;
                self.wait_task(upid.as_str().unwrap_or(""), 1800).await?;
                let rf = PveRef { vmid: Some(req.vmid), name: req.name.clone(), guest_type: Some(PveGuestType::Qemu) };
                self.resize_disk(&rf, "scsi0", req.disk_gb).await?;
                self.remember(req.vmid, &req.name, PveGuestType::Qemu).await;
                if req.start {
                    self.set_state(&rf, "start", false, 60).await?;
                }
            }
        }
        Ok(())
    }

    async fn update_config(&self, rf: &PveRef, set: PveConfig, del: &[String]) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let mut body = serde_json::Map::new();
        for (k, v) in &set {
            body.insert(k.clone(), v.clone());
        }
        if !del.is_empty() {
            body.insert("delete".into(), json!(del.join(",")));
        }
        if body.is_empty() {
            return Ok(());
        }
        let result = self.call(
            reqwest::Method::PUT,
            &self.guest_path(g.guest_type, g.vmid, "/config"),
            Some(Value::Object(body)),
        )
        .await?;
        if let Some(upid) = result.as_str().filter(|id| id.starts_with("UPID:")) {
            self.wait_task(upid, 600).await?;
        }
        if let Some(desc) = set.get("description").and_then(|v| v.as_str()) {
            let (_, pname) = parse_pve_metadata(Some(desc));
            if let Some(name) = pname {
                self.remember(g.vmid, &name, g.guest_type).await;
            }
        }
        Ok(())
    }

    async fn resize_disk(&self, rf: &PveRef, disk: &str, size_gb: i32) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        match self
            .call(
                reqwest::Method::PUT,
                &self.guest_path(g.guest_type, g.vmid, "/resize"),
                Some(json!({ "disk": disk, "size": format!("{size_gb}G") })),
            )
            .await
        {
            Ok(upid) => {
                if let Some(u) = upid.as_str() {
                    self.wait_task(u, 600).await?;
                }
                Ok(())
            }
            Err(e) if e.message.to_ascii_lowercase().contains("shrink") => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn set_state(&self, rf: &PveRef, action: &str, force: bool, timeout: u64) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let (ep, body) = match action {
            "start" => ("/status/start", None),
            "stop" if force => ("/status/stop", None),
            "stop" => ("/status/shutdown", Some(json!({ "timeout": timeout, "forceStop": 1 }))),
            "restart" if force && g.guest_type == PveGuestType::Qemu => ("/status/reset", None),
            _ => ("/status/reboot", Some(json!({ "timeout": timeout }))),
        };
        let upid = self
            .call(reqwest::Method::POST, &self.guest_path(g.guest_type, g.vmid, ep), body)
            .await?;
        self.wait_task(upid.as_str().unwrap_or(""), timeout + 120).await
    }

    async fn delete_instance(&self, rf: &PveRef, purge: bool, preserve_disks: &[String]) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        if !preserve_disks.is_empty() {
            let r = PveRef { vmid: Some(g.vmid), name: String::new(), guest_type: Some(g.guest_type) };
            self.update_config(&r, HashMap::new(), preserve_disks).await?;
        }
        let mut qs = Vec::new();
        if purge { qs.push("purge=1"); }
        if g.guest_type == PveGuestType::Qemu && preserve_disks.is_empty() {
            qs.push("destroy-unreferenced-disks=1");
        }
        if g.guest_type == PveGuestType::Lxc {
            qs.push("force=1");
        }
        let path = format!("{}?{}", self.guest_path(g.guest_type, g.vmid, ""), qs.join("&"));
        let upid = self.call(reqwest::Method::DELETE, &path, None).await?;
        self.wait_task(upid.as_str().unwrap_or(""), 600).await?;
        self.by_vmid.write().await.remove(&g.vmid);
        self.by_name.write().await.retain(|_, v| v.vmid != g.vmid);
        Ok(())
    }

    async fn migrate_instance(&self, rf: &PveRef, target: PveMigrationTarget) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let nodes = self.call(reqwest::Method::GET, "/api2/json/nodes", None).await.unwrap_or(json!([]));
        let same_cluster = nodes
            .as_array()
            .map(|arr| arr.iter().any(|n| n.get("node").and_then(|v| v.as_str()) == Some(target.pve_node.as_str())))
            .unwrap_or(false)
            && target.pve_node != self.pve_node;

        if same_cluster {
            let mut body = serde_json::Map::new();
            body.insert("target".into(), json!(target.pve_node));
            if g.guest_type == PveGuestType::Qemu {
                body.insert("with-local-disks".into(), json!(1));
                body.insert("targetstorage".into(), json!(target.target_storage));
            } else if !target.target_storage.is_empty() {
                body.insert("target-storage".into(), json!(target.target_storage));
            }
            let upid = self
                .call(reqwest::Method::POST, &self.guest_path(g.guest_type, g.vmid, "/migrate"), Some(Value::Object(body)))
                .await?;
            return self.wait_task(upid.as_str().unwrap_or(""), 6 * 3600).await;
        }

        let mut ep_parts = vec![
            format!("host={}", target.host),
            format!("port={}", target.port),
            format!("apitoken=PVEAPIToken={}={}", target.token_id, target.token_secret),
        ];
        if let Some(fp) = &target.fingerprint {
            ep_parts.push(format!("fingerprint={}", format_colon_fingerprint(fp)));
        }
        let upid = self
            .call(
                reqwest::Method::POST,
                &self.guest_path(g.guest_type, g.vmid, "/remote_migrate"),
                Some(json!({
                    "target-vmid": target.target_vmid,
                    "target-endpoint": ep_parts.join(","),
                    "target-storage": format!("{}:{}", target.source_storage, target.target_storage),
                    "target-bridge": format!("{}:{}", target.source_bridge, target.target_bridge),
                    "online": 0,
                    "delete": 0
                })),
            )
            .await?;
        self.wait_task(upid.as_str().unwrap_or(""), 6 * 3600).await
    }

    async fn attach_volume(&self, rf: &PveRef, slot: &str, spec: &str) -> Result<String, PveError> {
        let g = self.resolve_ref(rf).await?;
        let mut set = HashMap::new();
        set.insert(slot.to_string(), json!(spec));
        self.update_config(&PveRef { vmid: Some(g.vmid), name: String::new(), guest_type: Some(g.guest_type) }, set, &[]).await?;
        let cfg = self
            .call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/config"), None)
            .await?;
        let actual = cfg.get(slot).map(value_to_string).unwrap_or_else(|| spec.to_string());
        Ok(actual.split(',').next().unwrap_or(&actual).to_string())
    }

    async fn detach_volume(&self, rf: &PveRef, slot: &str, delete_volume: bool) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let before = self
            .call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/config"), None)
            .await?;
        let vol_id = before
            .get(slot)
            .map(value_to_string)
            .unwrap_or_default()
            .split(',')
            .next()
            .unwrap_or("")
            .to_string();
        let gr = PveRef { vmid: Some(g.vmid), name: String::new(), guest_type: Some(g.guest_type) };
        self.update_config(&gr, HashMap::new(), &[slot.to_string()]).await?;
        if !delete_volume || vol_id.is_empty() {
            return Ok(());
        }
        if let Ok(after) = self.call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/config"), None).await {
            if let Some(obj) = after.as_object() {
                let re_unused = regex::Regex::new(r"^unused\d+$").unwrap();
                if let Some((unused_key, _)) = obj.iter().find(|(k, v)| {
                    re_unused.is_match(k) && value_to_string(v).split(',').next() == Some(vol_id.as_str())
                }) {
                    let _ = self.update_config(&gr, HashMap::new(), &[unused_key.clone()]).await;
                }
            }
        }
        Ok(())
    }

    async fn list_snapshots(&self, rf: &PveRef) -> Result<Vec<String>, PveError> {
        let g = self.resolve_ref(rf).await?;
        let snaps = self.call(reqwest::Method::GET, &self.guest_path(g.guest_type, g.vmid, "/snapshot"), None).await?;
        Ok(snaps
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.get("name").and_then(|v| v.as_str()).map(String::from))
                    .filter(|n| !n.is_empty() && n != "current")
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn create_snapshot(&self, rf: &PveRef, snapshot: &str, description: Option<&str>) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let mut body = json!({ "snapname": snapshot });
        if let Some(d) = description.filter(|s| !s.is_empty()) {
            body["description"] = json!(d);
        }
        let upid = self
            .call(reqwest::Method::POST, &self.guest_path(g.guest_type, g.vmid, "/snapshot"), Some(body))
            .await?;
        self.wait_task(upid.as_str().unwrap_or(""), 1800).await
    }

    async fn delete_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let path = self.guest_path(g.guest_type, g.vmid, &format!("/snapshot/{}", crate::crypto::urlencoding_component(snapshot)));
        let upid = self.call(reqwest::Method::DELETE, &path, None).await?;
        self.wait_task(upid.as_str().unwrap_or(""), 600).await
    }

    async fn restore_snapshot(&self, rf: &PveRef, snapshot: &str) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        let path = self.guest_path(
            g.guest_type,
            g.vmid,
            &format!("/snapshot/{}/rollback", crate::crypto::urlencoding_component(snapshot)),
        );
        let upid = self.call(reqwest::Method::POST, &path, None).await?;
        self.wait_task(upid.as_str().unwrap_or(""), 1800).await
    }

    async fn exec(
        &self,
        rf: &PveRef,
        command: &[String],
        env: Option<&HashMap<String, String>>,
        timeout_sec: u64,
    ) -> Result<ExecResult, PveError> {
        let g = self.resolve_ref(rf).await?;
        if g.guest_type == PveGuestType::Lxc {
            return Err(PveError::new("QEMU guest agent not available for LXC container", 501));
        }
        let full_cmd: Vec<String> = match env {
            Some(m) if !m.is_empty() => {
                let mut v = vec!["/usr/bin/env".to_string()];
                for (k, val) in m {
                    v.push(format!("{k}={val}"));
                }
                v.extend(command.iter().cloned());
                v
            }
            _ => command.to_vec(),
        };
        let res = self
            .call(
                reqwest::Method::POST,
                &self.guest_path(PveGuestType::Qemu, g.vmid, "/agent/exec"),
                Some(json!({ "command": full_cmd })),
            )
            .await?;
        let pid = res.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_sec);
        loop {
            let st = self
                .call(
                    reqwest::Method::GET,
                    &self.guest_path(PveGuestType::Qemu, g.vmid, &format!("/agent/exec-status?pid={pid}")),
                    None,
                )
                .await?;
            if st.get("exited").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
                return Ok(ExecResult {
                    exit_code: st.get("exitcode").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    stdout: st.get("out-data").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    stderr: st.get("err-data").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                });
            }
            if tokio::time::Instant::now() > deadline {
                return Err(PveError::new(t("pve.execTimeout"), 504));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn set_user_password(&self, rf: &PveRef, username: &str, password: &str) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        if g.guest_type == PveGuestType::Qemu {
            self.call(
                reqwest::Method::POST,
                &self.guest_path(PveGuestType::Qemu, g.vmid, "/agent/set-user-password"),
                Some(json!({ "username": username, "password": password, "crypted": 0 })),
            )
            .await?;
            return Ok(());
        }
        let mut env = HashMap::new();
        env.insert("PD_USER".to_string(), username.to_string());
        env.insert("PD_PW".to_string(), password.to_string());
        let res = self
            .exec(
                rf,
                &["sh".to_string(), "-c".to_string(), r#"printf "%s:%s\n" "$PD_USER" "$PD_PW" | chpasswd"#.to_string()],
                Some(&env),
                60,
            )
            .await?;
        if res.exit_code != 0 {
            let msg = if !res.stderr.is_empty() { res.stderr } else if !res.stdout.is_empty() { res.stdout } else { format!("exit {}", res.exit_code) };
            return Err(PveError::new(msg.trim().chars().take(300).collect::<String>(), 500));
        }
        Ok(())
    }

    async fn push_file(&self, rf: &PveRef, path: &str, content: &[u8]) -> Result<(), PveError> {
        let g = self.resolve_ref(rf).await?;
        if g.guest_type == PveGuestType::Qemu {
            self.call(
                reqwest::Method::POST,
                &self.guest_path(PveGuestType::Qemu, g.vmid, "/agent/file-write"),
                Some(json!({ "file": path, "content": String::from_utf8_lossy(content) })),
            )
            .await?;
            return Ok(());
        }
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(content);
        let mut env = HashMap::new();
        env.insert("PD_B64".to_string(), b64);
        env.insert("PD_PATH".to_string(), path.to_string());
        let res = self
            .exec(
                rf,
                &["sh".to_string(), "-c".to_string(), r#"printf "%s" "$PD_B64" | base64 -d > "$PD_PATH""#.to_string()],
                Some(&env),
                30,
            )
            .await?;
        if res.exit_code != 0 {
            return Err(PveError::new(
                t_vars("pve.writeFileFailed", &[("status", &res.exit_code.to_string())]),
                500,
            ));
        }
        Ok(())
    }

    async fn create_vnc_ticket(&self, rf: &PveRef) -> Result<PveVncTicket, PveError> {
        let g = self.resolve_ref(rf).await?;
        let data = self
            .call(
                reqwest::Method::POST,
                &self.guest_path(g.guest_type, g.vmid, "/vncproxy"),
                Some(json!({ "websocket": 1, "generate-password": 1 })),
            )
            .await?;
        let port = data
            .get("port")
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(0) as u16;
        let ticket = data.get("ticket").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if port == 0 || ticket.is_empty() {
            return Err(PveError::new("PVE vncproxy returned invalid port or ticket", 502));
        }
        let password = data
            .get("password")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&ticket)
            .to_string();
        Ok(PveVncTicket {
            port,
            ticket,
            password,
            user: data.get("user").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            upid: data.get("upid").and_then(|v| v.as_str()).map(String::from),
        })
    }

    async fn open_console(
        &self,
        rf: &PveRef,
        kind: &str,
        cols: u16,
        rows: u16,
        ticket: Option<PveVncTicket>,
    ) -> Result<TerminalHandle, PveError> {
        if kind == "vga" {
            self.open_vnc_console(rf, ticket).await
        } else {
            self.open_term_proxy(rf, cols, rows).await
        }
    }

    async fn open_terminal(&self, rf: &PveRef, cols: u16, rows: u16) -> Result<TerminalHandle, PveError> {
        self.open_term_proxy(rf, cols, rows).await
    }
}

fn filename_from_url(raw: &str, default_ext: &str) -> String {
    let base = url::Url::parse(raw)
        .ok()
        .and_then(|u| u.path_segments()?.next_back().map(String::from))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("image-{}{default_ext}", &crate::crypto::sha256_hex(raw.as_bytes())[..10]));
    base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect()
}

fn netmask_to_prefix(mask: &str) -> u32 {
    mask.split('.')
        .filter_map(|o| o.parse::<u8>().ok())
        .map(|o| o.count_ones())
        .sum()
}

fn parse_lxc_interfaces(val: &Value) -> Vec<PveNetworkAddress> {
    let mut out = Vec::new();
    if let Some(arr) = val.as_array() {
        for iface in arr {
            if iface.get("name").and_then(|v| v.as_str()) == Some("lo") {
                continue;
            }
            if let Some(inet) = iface.get("inet").and_then(|v| v.as_str()) {
                let (addr, mask) = inet.split_once('/').unwrap_or((inet, "24"));
                if !addr.is_empty() && !addr.starts_with("127.") {
                    out.push(PveNetworkAddress {
                        family: "inet".into(),
                        address: addr.into(),
                        netmask: mask.into(),
                        scope: "global".into(),
                    });
                }
            }
            if let Some(inet6) = iface.get("inet6").and_then(|v| v.as_str()) {
                let (addr, mask) = inet6.split_once('/').unwrap_or((inet6, "64"));
                if !addr.is_empty() && !addr.starts_with("fe80:") && addr != "::1" {
                    out.push(PveNetworkAddress {
                        family: "inet6".into(),
                        address: addr.into(),
                        netmask: mask.into(),
                        scope: "global".into(),
                    });
                }
            }
        }
    }
    out
}

fn parse_qemu_agent_interfaces(val: &Value) -> Vec<PveNetworkAddress> {
    let mut out = Vec::new();
    if let Some(arr) = val.as_array() {
        for iface in arr {
            if iface.get("name").and_then(|v| v.as_str()) == Some("lo") {
                continue;
            }
            if let Some(ips) = iface.get("ip-addresses").and_then(|v| v.as_array()) {
                for a in ips {
                    let ip = a.get("ip-address").and_then(|v| v.as_str()).unwrap_or("");
                    let fam = if a.get("ip-address-type").and_then(|v| v.as_str()) == Some("ipv6") {
                        "inet6"
                    } else {
                        "inet"
                    };
                    if fam == "inet" && ip.starts_with("127.") { continue; }
                    if fam == "inet6" && (ip.starts_with("fe80:") || ip == "::1") { continue; }
                    let prefix = a
                        .get("prefix")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(if fam == "inet6" { 64 } else { 24 });
                    out.push(PveNetworkAddress {
                        family: fam.into(),
                        address: ip.into(),
                        netmask: prefix.to_string(),
                        scope: "global".into(),
                    });
                }
            }
        }
    }
    out
}
