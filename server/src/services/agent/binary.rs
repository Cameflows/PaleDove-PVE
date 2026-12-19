use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crypto::sha256_hex;
use axum::http::StatusCode;
use crate::error::AppError;
use crate::i18n::t;
use crate::shared::{compare_host_agent_releases, HOST_AGENT_RELEASE};
use crate::state::AppState;

pub const AGENT_ARCHES: &[&str] = &["amd64", "arm64"];
pub const MAX_AGENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentFileMeta {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentManifest {
    pub version: String,
    pub files: HashMap<String, AgentFileMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradeInstruction {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

pub fn agent_binary_name(arch: &str) -> String {
    format!("paledove-agent-linux-{arch}")
}

fn agent_binary_path(state: &AppState, arch: &str) -> PathBuf {
    state.config.agent_binary_directory.join(agent_binary_name(arch))
}

#[derive(PartialEq, Eq)]
struct LocalManifestSig {
    dir: PathBuf,
    sums_meta: Option<(u64, Option<SystemTime>)>,
    ver_meta: Option<(u64, Option<SystemTime>)>,
    bin_metas: Vec<(String, Option<(u64, Option<SystemTime>)>)>,
}

fn file_sig(path: &PathBuf) -> Option<(u64, Option<SystemTime>)> {
    fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()))
}

fn local_manifest(state: &AppState) -> AgentManifest {
    let dir = &state.config.agent_binary_directory;
    let sums_file = dir.join("SHA256SUMS");
    if !sums_file.exists() {
        return AgentManifest {
            version: HOST_AGENT_RELEASE.to_string(),
            files: HashMap::new(),
        };
    }
    let version_file = dir.join("VERSION");
    let sig = LocalManifestSig {
        dir: dir.clone(),
        sums_meta: file_sig(&sums_file),
        ver_meta: file_sig(&version_file),
        bin_metas: AGENT_ARCHES
            .iter()
            .map(|a| ((*a).to_string(), file_sig(&agent_binary_path(state, a))))
            .collect(),
    };
    static CACHE: OnceLock<Mutex<Option<(LocalManifestSig, AgentManifest)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ref cached_sig, ref manifest)) = *guard {
            if *cached_sig == sig {
                return manifest.clone();
            }
        }
    }

    let version = fs::read_to_string(&version_file)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| HOST_AGENT_RELEASE.to_string());

    static LINE_RE: OnceLock<Regex> = OnceLock::new();
    let re = LINE_RE.get_or_init(|| Regex::new(r"^([0-9a-f]{64})\s+\*?paledove-agent-linux-(\w+)$").unwrap());

    let mut files = HashMap::new();
    if let Ok(content) = fs::read_to_string(&sums_file) {
        for line in content.lines() {
            let Some(caps) = re.captures(line.trim()) else { continue };
            let digest = &caps[1];
            let arch = &caps[2];
            if !AGENT_ARCHES.contains(&arch) {
                continue;
            }
            let path = agent_binary_path(state, arch);
            if let Ok(meta) = fs::metadata(&path) {
                let size = meta.len();
                if size > 0 && size <= MAX_AGENT_BYTES {
                    if let Ok(bytes) = fs::read(&path) {
                        if sha256_hex(&bytes) == digest {
                            files.insert(
                                arch.to_string(),
                                AgentFileMeta {
                                    name: agent_binary_name(arch),
                                    sha256: digest.to_string(),
                                    size,
                                },
                            );
                        }
                    }
                }
            }
        }
    }
    let manifest = AgentManifest { version, files };
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((sig, manifest.clone()));
    }
    manifest
}

async fn fetch_github_manifest(state: &AppState, repo: &str) -> Result<AgentManifest, AppError> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=100");
    let mut req = state
        .http
        .get(&url)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "paledove-panel")
        .header("x-github-api-version", "2022-11-28");
    if let Some(tok) = state.config.agent_release_token.as_deref() {
        req = req.bearer_auth(tok);
    }
    let res = req
        .send()
        .await
        .map_err(|_| AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")))?;
    if !res.status().is_success() {
        return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")));
    }
    let list: Vec<Value> = res
        .json()
        .await
        .map_err(|_| AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")))?;
    let rel = list
        .into_iter()
        .find(|item| {
            !item.get("draft").and_then(|v| v.as_bool()).unwrap_or(true)
                && !item.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(true)
                && item
                    .get("tag_name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.starts_with("agent-v"))
        })
        .ok_or_else(|| AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")))?;
    let version = rel["tag_name"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches("agent-v")
        .to_string();
    let assets = rel
        .get("assets")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut files = HashMap::new();
    for &arch in AGENT_ARCHES {
        let name = agent_binary_name(arch);
        let rel_name = format!(
            "paledove-agent-{}-v{version}",
            if arch == "amd64" { "x86_64" } else { "aarch64" }
        );
        let Some(asset) = assets.iter().find(|a| {
            let n = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
            n == rel_name || n == name
        }) else {
            return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")));
        };
        let size = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let digest = asset
            .get("digest")
            .and_then(|v| v.as_str())
            .and_then(|d| d.strip_prefix("sha256:"))
            .unwrap_or("")
            .to_ascii_lowercase();
        let asset_id = asset.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        if size == 0 || size > MAX_AGENT_BYTES || asset_id == 0 {
            return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")));
        }
        let sha256 = if digest.len() == 64 {
            digest
        } else {
            let bytes = download_github_asset(state, repo, asset_id, size).await?;
            sha256_hex(&bytes)
        };
        let _ = state
            .kv
            .set_ex(
                &format!("agent:release:asset:{version}:{arch}"),
                &asset_id.to_string(),
                86400,
            )
            .await;
        files.insert(
            arch.to_string(),
            AgentFileMeta { name, sha256, size },
        );
    }
    let manifest = AgentManifest { version, files };
    if let Ok(raw) = serde_json::to_string(&manifest) {
        let _ = state.kv.set_ex("agent:release:manifest", &raw, 300).await;
    }
    Ok(manifest)
}

async fn download_github_asset(
    state: &AppState,
    repo: &str,
    asset_id: u64,
    expected_size: u64,
) -> Result<Vec<u8>, AppError> {
    let url = format!("https://api.github.com/repos/{repo}/releases/assets/{asset_id}");
    let mut req = state
        .http
        .get(&url)
        .header("accept", "application/octet-stream")
        .header("user-agent", "paledove-panel")
        .header("x-github-api-version", "2022-11-28");
    if let Some(tok) = state.config.agent_release_token.as_deref() {
        req = req.bearer_auth(tok);
    }
    let res = req
        .send()
        .await
        .map_err(|_| AppError::new(StatusCode::BAD_GATEWAY, "AGENT_DOWNLOAD_FAILED", t("agent.downloadFailed")))?;
    if !res.status().is_success() {
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "AGENT_DOWNLOAD_FAILED", t("agent.downloadFailed")));
    }
    let bytes = res
        .bytes()
        .await
        .map_err(|_| AppError::new(StatusCode::BAD_GATEWAY, "AGENT_DOWNLOAD_FAILED", t("agent.downloadFailed")))?
        .to_vec();
    if bytes.len() as u64 != expected_size {
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "AGENT_DOWNLOAD_FAILED", t("agent.downloadFailed")));
    }
    Ok(bytes)
}

pub async fn agent_manifest(state: &AppState) -> AgentManifest {
    if let Some(repo) = state.config.agent_release_repository.clone() {
        if let Ok(Some(raw)) = state.kv.get("agent:release:manifest").await {
            if let Ok(m) = serde_json::from_str::<AgentManifest>(&raw) {
                return m;
            }
        }
        static REFRESHING: OnceLock<AtomicBool> = OnceLock::new();
        let flag = REFRESHING.get_or_init(|| AtomicBool::new(false));
        if !flag.swap(true, Ordering::AcqRel) {
            let st = state.clone();
            tokio::spawn(async move {
                let _ = fetch_github_manifest(&st, &repo).await;
                flag.store(false, Ordering::Release);
            });
        }
        return AgentManifest {
            version: HOST_AGENT_RELEASE.to_string(),
            files: HashMap::new(),
        };
    }
    local_manifest(state)
}

pub async fn load_agent_manifest(state: &AppState) -> Result<AgentManifest, AppError> {
    if let Some(repo) = state.config.agent_release_repository.as_deref() {
        if let Ok(Some(raw)) = state.kv.get("agent:release:manifest").await {
            if let Ok(m) = serde_json::from_str::<AgentManifest>(&raw) {
                return Ok(m);
            }
        }
        return fetch_github_manifest(state, repo).await;
    }
    Ok(local_manifest(state))
}

pub async fn refresh_agent_manifest(state: &AppState) -> Result<AgentManifest, AppError> {
    if let Some(repo) = state.config.agent_release_repository.as_deref() {
        return fetch_github_manifest(state, repo).await;
    }
    let m = local_manifest(state);
    if m.files.is_empty() {
        return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_BINARY_MISSING", t("agent.binaryMissing")));
    }
    Ok(m)
}

pub async fn download_agent_binary(
    state: &AppState,
    arch: &str,
    version: Option<&str>,
    expected_sha: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    if !AGENT_ARCHES.contains(&arch) {
        return Err(AppError::not_found(t("agent.binaryMissing")));
    }
    if let Some(repo) = state.config.agent_release_repository.as_deref() {
        let m = load_agent_manifest(state).await?;
        let file = m
            .files
            .get(arch)
            .ok_or_else(|| AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")))?;
        if version.is_some_and(|v| v != m.version) || expected_sha.is_some_and(|s| s != file.sha256) {
            return Err(AppError::conflict(t("agent.releaseChanged")));
        }
        let cache_dir = state
            .config
            .agent_release_cache_directory
            .clone()
            .unwrap_or_else(|| state.config.base_dir.join("data").join("agent-cache"));
        let cache_file = cache_dir.join(format!("{}-{arch}-{}", m.version, file.sha256));
        if let Ok(cached) = fs::read(&cache_file) {
            if cached.len() as u64 == file.size && sha256_hex(&cached) == file.sha256 {
                return Ok(cached);
            }
        }
        let asset_id: u64 = state
            .kv
            .get(&format!("agent:release:asset:{}:{arch}", m.version))
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| AppError::new(StatusCode::SERVICE_UNAVAILABLE, "AGENT_RELEASE_UNAVAILABLE", t("agent.releaseUnavailable")))?;
        let bytes = download_github_asset(state, repo, asset_id, file.size).await?;
        if sha256_hex(&bytes) != file.sha256 {
            return Err(AppError::new(StatusCode::BAD_GATEWAY, "AGENT_DOWNLOAD_FAILED", t("agent.downloadFailed")));
        }
        if fs::create_dir_all(&cache_dir).is_ok() {
            let tmp = cache_file.with_extension("tmp");
            if fs::write(&tmp, &bytes).is_ok() {
                let _ = fs::rename(&tmp, &cache_file);
            }
        }
        return Ok(bytes);
    }

    let m = local_manifest(state);
    let file = m
        .files
        .get(arch)
        .ok_or_else(|| AppError::not_found(t("agent.binaryMissing")))?;
    if version.is_some_and(|v| v != m.version) || expected_sha.is_some_and(|s| s != file.sha256) {
        return Err(AppError::conflict(t("agent.releaseChanged")));
    }
    let data = fs::read(agent_binary_path(state, arch))
        .map_err(|_| AppError::not_found(t("agent.binaryMissing")))?;
    if data.len() as u64 != file.size || sha256_hex(&data) != file.sha256 {
        return Err(AppError::conflict(t("agent.releaseChanged")));
    }
    Ok(data)
}

pub async fn upgrade_instruction(
    state: &AppState,
    panel_url: &str,
    release: Option<&str>,
    arch: Option<&str>,
) -> Option<UpgradeInstruction> {
    let rel = release.filter(|&r| !r.is_empty() && r != "dev")?;
    let a = arch.filter(|a| AGENT_ARCHES.contains(a))?;
    let m = agent_manifest(state).await;
    let file = m.files.get(a)?;
    if compare_host_agent_releases(&m.version, rel) != Some(1) {
        return None;
    }
    Some(UpgradeInstruction {
        version: m.version.clone(),
        url: format!(
            "{panel_url}/api/agent/binary/{a}?v={}&sha256={}",
            urlencoding::encode(&m.version),
            file.sha256
        ),
        sha256: file.sha256.clone(),
        size: file.size,
    })
}
