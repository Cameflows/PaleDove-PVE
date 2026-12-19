use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use redis::aio::ConnectionManager;
use redis::{AsyncCommands, Script};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, RwLock};

use crate::config::AppConfig;
use crate::error::AppError;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum MemValue {
    Str(String),
    Set(HashSet<String>),
    Hash(HashMap<String, String>),
    List(VecDeque<String>),
    ZSet(Vec<(f64, String)>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MemEntry {
    val: MemValue,
    exp: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct MemState {
    entries: HashMap<String, MemEntry>,
}

impl MemState {
    fn is_expired(e: &MemEntry, now: u64) -> bool {
        e.exp.map(|t| t <= now).unwrap_or(false)
    }

    fn get_valid(&mut self, key: &str) -> Option<&MemEntry> {
        let now = now_ms();
        let expired = self
            .entries
            .get(key)
            .map(|e| Self::is_expired(e, now))
            .unwrap_or(false);
        if expired {
            self.entries.remove(key);
            return None;
        }
        self.entries.get(key)
    }

    fn get_valid_mut(&mut self, key: &str) -> Option<&mut MemEntry> {
        let now = now_ms();
        let expired = self
            .entries
            .get(key)
            .map(|e| Self::is_expired(e, now))
            .unwrap_or(false);
        if expired {
            self.entries.remove(key);
            return None;
        }
        self.entries.get_mut(key)
    }
}

struct MemoryStore {
    state: RwLock<MemState>,
    persist_path: Option<PathBuf>,
    dirty: std::sync::atomic::AtomicBool,
}

impl MemoryStore {
    fn new(persist_path: Option<PathBuf>) -> Arc<Self> {
        let state = persist_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<MemState>(&raw).ok())
            .unwrap_or_default();
        let store = Arc::new(Self {
            state: RwLock::new(state),
            persist_path,
            dirty: std::sync::atomic::AtomicBool::new(false),
        });
        if store.persist_path.is_some() {
            let weak = Arc::downgrade(&store);
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(2));
                loop {
                    interval.tick().await;
                    let Some(s) = weak.upgrade() else { break };
                    if s.dirty.swap(false, std::sync::atomic::Ordering::AcqRel) {
                        s.flush_disk().await;
                    }
                }
            });
        }
        store
    }

    fn mark_dirty(&self) {
        if self.persist_path.is_some() {
            self.dirty.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    async fn flush_disk(&self) {
        let Some(path) = &self.persist_path else { return };
        let snapshot = {
            let mut st = self.state.write().await;
            let now = now_ms();
            st.entries.retain(|_, e| !MemState::is_expired(e, now));
            serde_json::to_string(&*st).ok()
        };
        if let Some(json) = snapshot {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }
}

enum KvInner {
    Redis {
        conn: ConnectionManager,
        url: String,
    },
    Memory(Arc<MemoryStore>),
}

#[derive(Clone)]
pub struct KvStore {
    inner: Arc<KvInner>,
    pubsub: Arc<RwLock<HashMap<String, broadcast::Sender<String>>>>,
}

impl KvStore {
    pub async fn connect(cfg: &AppConfig) -> anyhow::Result<Self> {
        let pubsub = Arc::new(RwLock::new(HashMap::new()));
        if cfg.memory_redis {
            let path = if cfg.node_env == "test" {
                None
            } else {
                Some(cfg.base_dir.join("data").join("memory-redis.json"))
            };
            return Ok(Self {
                inner: Arc::new(KvInner::Memory(MemoryStore::new(path))),
                pubsub,
            });
        }
        let client = redis::Client::open(cfg.redis_url.as_str())?;
        let conn = ConnectionManager::new(client).await?;
        Ok(Self {
            inner: Arc::new(KvInner::Redis {
                conn,
                url: cfg.redis_url.clone(),
            }),
            pubsub,
        })
    }

    pub fn new_memory_ephemeral() -> Self {
        Self {
            inner: Arc::new(KvInner::Memory(MemoryStore::new(None))),
            pubsub: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn is_memory(&self) -> bool {
        matches!(self.inner.as_ref(), KvInner::Memory(_))
    }

    pub async fn redis_info_server(&self) -> anyhow::Result<Option<String>> {
        match self.inner.as_ref() {
            KvInner::Memory(_) => Ok(None),
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let info: String = redis::cmd("INFO").arg("server").query_async(&mut c).await?;
                Ok(Some(info))
            }
        }
    }

    pub async fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.get(key).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                Ok(match st.get_valid(key) {
                    Some(MemEntry { val: MemValue::Str(s), .. }) => Some(s.clone()),
                    _ => None,
                })
            }
        }
    }

    pub async fn mget(&self, keys: &[String]) -> anyhow::Result<Vec<Option<String>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.get(keys).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let mut out = Vec::with_capacity(keys.len());
                for k in keys {
                    let v = match st.get_valid(k) {
                        Some(MemEntry { val: MemValue::Str(s), .. }) => Some(s.clone()),
                        _ => None,
                    };
                    out.push(v);
                }
                Ok(out)
            }
        }
    }

    pub async fn set(&self, key: &str, val: &str) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.set(key, val).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                st.entries.insert(
                    key.to_string(),
                    MemEntry { val: MemValue::Str(val.to_string()), exp: None },
                );
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn set_ex(&self, key: &str, val: &str, ttl_secs: u64) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.set_ex(key, val, ttl_secs).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                st.entries.insert(
                    key.to_string(),
                    MemEntry {
                        val: MemValue::Str(val.to_string()),
                        exp: Some(now_ms() + ttl_secs * 1000),
                    },
                );
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn set_px_nx(&self, key: &str, val: &str, ttl_ms: u64) -> anyhow::Result<bool> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let res: Option<String> = redis::cmd("SET")
                    .arg(key)
                    .arg(val)
                    .arg("PX")
                    .arg(ttl_ms)
                    .arg("NX")
                    .query_async(&mut c)
                    .await?;
                Ok(res.is_some())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if st.get_valid(key).is_some() {
                    return Ok(false);
                }
                st.entries.insert(
                    key.to_string(),
                    MemEntry {
                        val: MemValue::Str(val.to_string()),
                        exp: Some(now_ms() + ttl_ms),
                    },
                );
                m.mark_dirty();
                Ok(true)
            }
        }
    }

    pub async fn set_nx_ex(&self, key: &str, val: &str, ttl_secs: u64) -> anyhow::Result<bool> {
        self.set_px_nx(key, val, ttl_secs * 1000).await
    }

    pub async fn llen(&self, key: &str) -> anyhow::Result<usize> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let n: usize = c.llen(key).await?;
                Ok(n)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                Ok(match st.get_valid(key) {
                    Some(MemEntry { val: MemValue::List(l), .. }) => l.len(),
                    _ => 0,
                })
            }
        }
    }

    pub async fn with_app_lock<F, Fut, T>(
        &self,
        key: &str,
        ttl_ms: u64,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, AppError>>,
    {
        let deadline = now_ms() + 10_000;
        loop {
            match self.acquire_lock(key, ttl_ms).await {
                Ok(Some(token)) => {
                    let res = f().await;
                    self.release_lock(key, &token).await;
                    return res;
                }
                Ok(None) => {}
                Err(e) => return Err(AppError::internal(format!("lock error: {e}"))),
            }
            if now_ms() > deadline {
                return Err(AppError::conflict(crate::i18n::t("task.busy")));
            }
            let jitter = 100 + (rand::random::<u64>() % 150);
            tokio::time::sleep(Duration::from_millis(jitter)).await;
        }
    }

    pub async fn del(&self, key: &str) -> anyhow::Result<()> {
        self.del_many(&[key.to_string()]).await
    }

    pub async fn del_returning(&self, key: &str) -> anyhow::Result<u64> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let n: u64 = c.del(key).await?;
                Ok(n)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let now = now_ms();
                let removed = match st.entries.remove(key) {
                    Some(e) if !MemState::is_expired(&e, now) => 1,
                    _ => 0,
                };
                if removed > 0 {
                    m.mark_dirty();
                }
                Ok(removed)
            }
        }
    }

    pub async fn del_many(&self, keys: &[String]) -> anyhow::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.del(keys).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                for k in keys {
                    st.entries.remove(k);
                }
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn expire(&self, key: &str, ttl_secs: u64) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.expire(key, ttl_secs as i64).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if let Some(e) = st.get_valid_mut(key) {
                    e.exp = Some(now_ms() + ttl_secs * 1000);
                    m.mark_dirty();
                }
                Ok(())
            }
        }
    }

    pub async fn incr(&self, key: &str) -> anyhow::Result<i64> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.incr(key, 1i64).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let (next, exp) = match st.get_valid(key) {
                    Some(MemEntry { val: MemValue::Str(s), exp }) => {
                        (s.parse::<i64>().unwrap_or(0) + 1, *exp)
                    }
                    _ => (1, None),
                };
                st.entries.insert(
                    key.to_string(),
                    MemEntry { val: MemValue::Str(next.to_string()), exp },
                );
                m.mark_dirty();
                Ok(next)
            }
        }
    }

    pub async fn keys(&self, pattern: &str) -> anyhow::Result<Vec<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.keys(pattern).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let now = now_ms();
                st.entries.retain(|_, e| !MemState::is_expired(e, now));
                Ok(st
                    .entries
                    .keys()
                    .filter(|k| glob_match(pattern, k))
                    .cloned()
                    .collect())
            }
        }
    }

    pub async fn sadd(&self, key: &str, member: &str) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.sadd(key, member).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                match st.get_valid_mut(key) {
                    Some(MemEntry { val: MemValue::Set(s), .. }) => {
                        s.insert(member.to_string());
                    }
                    _ => {
                        let mut s = HashSet::new();
                        s.insert(member.to_string());
                        st.entries.insert(
                            key.to_string(),
                            MemEntry { val: MemValue::Set(s), exp: None },
                        );
                    }
                }
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn srem(&self, key: &str, members: &[String]) -> anyhow::Result<()> {
        if members.is_empty() {
            return Ok(());
        }
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.srem(key, members).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if let Some(MemEntry { val: MemValue::Set(s), .. }) = st.get_valid_mut(key) {
                    for item in members {
                        s.remove(item);
                    }
                    m.mark_dirty();
                }
                Ok(())
            }
        }
    }

    pub async fn smembers(&self, key: &str) -> anyhow::Result<Vec<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.smembers(key).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                Ok(match st.get_valid(key) {
                    Some(MemEntry { val: MemValue::Set(s), .. }) => s.iter().cloned().collect(),
                    _ => Vec::new(),
                })
            }
        }
    }

    pub async fn rpush(&self, key: &str, val: &str) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.rpush(key, val).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                match st.get_valid_mut(key) {
                    Some(MemEntry { val: MemValue::List(l), .. }) => l.push_back(val.to_string()),
                    _ => {
                        let mut l = VecDeque::new();
                        l.push_back(val.to_string());
                        st.entries.insert(
                            key.to_string(),
                            MemEntry { val: MemValue::List(l), exp: None },
                        );
                    }
                }
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn lpop(&self, key: &str) -> anyhow::Result<Option<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.lpop(key, None).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if let Some(MemEntry { val: MemValue::List(l), .. }) = st.get_valid_mut(key) {
                    let v = l.pop_front();
                    if v.is_some() {
                        m.mark_dirty();
                    }
                    return Ok(v);
                }
                Ok(None)
            }
        }
    }

    pub async fn lrange(&self, key: &str, start: isize, stop: isize) -> anyhow::Result<Vec<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.lrange(key, start, stop).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let Some(MemEntry { val: MemValue::List(l), .. }) = st.get_valid(key) else {
                    return Ok(Vec::new());
                };
                let len = l.len() as isize;
                if len == 0 {
                    return Ok(Vec::new());
                }
                let s = if start < 0 { (len + start).max(0) } else { start } as usize;
                let e = if stop < 0 { len + stop } else { stop.min(len - 1) };
                if e < s as isize || s >= l.len() {
                    return Ok(Vec::new());
                }
                Ok(l.iter().skip(s).take(e as usize - s + 1).cloned().collect())
            }
        }
    }

    pub async fn ltrim(&self, key: &str, start: isize, stop: isize) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.ltrim(key, start, stop).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if let Some(MemEntry { val: MemValue::List(l), .. }) = st.get_valid_mut(key) {
                    let len = l.len() as isize;
                    if len > 0 {
                        let s = if start < 0 { (len + start).max(0) } else { start } as usize;
                        let e = if stop < 0 { len + stop } else { stop.min(len - 1) };
                        if e < s as isize || s >= l.len() {
                            l.clear();
                        } else {
                            let kept: VecDeque<String> =
                                l.iter().skip(s).take(e as usize - s + 1).cloned().collect();
                            *l = kept;
                        }
                        m.mark_dirty();
                    }
                }
                Ok(())
            }
        }
    }

    pub async fn zadd(&self, key: &str, score: f64, member: &str) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.zadd(key, member, score).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                match st.get_valid_mut(key) {
                    Some(MemEntry { val: MemValue::ZSet(z), .. }) => {
                        z.retain(|(_, item)| item != member);
                        z.push((score, member.to_string()));
                        z.sort_by(|a, b| a.0.total_cmp(&b.0));
                    }
                    _ => {
                        st.entries.insert(
                            key.to_string(),
                            MemEntry { val: MemValue::ZSet(vec![(score, member.to_string())]), exp: None },
                        );
                    }
                }
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn zrangebyscore(&self, key: &str, min: f64, max: f64) -> anyhow::Result<Vec<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.zrangebyscore(key, min, max).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let Some(MemEntry { val: MemValue::ZSet(z), .. }) = st.get_valid(key) else {
                    return Ok(Vec::new());
                };
                Ok(z.iter()
                    .filter(|(s, _)| *s >= min && *s <= max)
                    .map(|(_, v)| v.clone())
                    .collect())
            }
        }
    }

    pub async fn zremrangebyscore(&self, key: &str, min: f64, max: f64) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.zrembyscore(key, min, max).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if let Some(MemEntry { val: MemValue::ZSet(z), .. }) = st.get_valid_mut(key) {
                    z.retain(|(s, _)| *s < min || *s > max);
                    m.mark_dirty();
                }
                Ok(())
            }
        }
    }

    pub async fn hset(&self, key: &str, field: &str, val: &str) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.hset(key, field, val).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                match st.get_valid_mut(key) {
                    Some(MemEntry { val: MemValue::Hash(h), .. }) => {
                        h.insert(field.to_string(), val.to_string());
                    }
                    _ => {
                        let mut h = HashMap::new();
                        h.insert(field.to_string(), val.to_string());
                        st.entries.insert(
                            key.to_string(),
                            MemEntry { val: MemValue::Hash(h), exp: None },
                        );
                    }
                }
                m.mark_dirty();
                Ok(())
            }
        }
    }

    pub async fn hget(&self, key: &str, field: &str) -> anyhow::Result<Option<String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.hget(key, field).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                Ok(match st.get_valid(key) {
                    Some(MemEntry { val: MemValue::Hash(h), .. }) => h.get(field).cloned(),
                    _ => None,
                })
            }
        }
    }

    pub async fn hgetall(&self, key: &str) -> anyhow::Result<HashMap<String, String>> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                Ok(c.hgetall(key).await?)
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                Ok(match st.get_valid(key) {
                    Some(MemEntry { val: MemValue::Hash(h), .. }) => h.clone(),
                    _ => HashMap::new(),
                })
            }
        }
    }

    pub async fn hdel(&self, key: &str, field: &str) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let _: () = c.hdel(key, field).await?;
                Ok(())
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                if let Some(MemEntry { val: MemValue::Hash(h), .. }) = st.get_valid_mut(key) {
                    h.remove(field);
                    m.mark_dirty();
                }
                Ok(())
            }
        }
    }

    // ───────── Distributed Lock ─────────

    pub async fn acquire_lock(&self, key: &str, ttl_ms: u64) -> anyhow::Result<Option<String>> {
        let token = crate::crypto::random_id(16);
        let full_key = format!("lock:{key}");
        if self.set_px_nx(&full_key, &token, ttl_ms).await? {
            Ok(Some(token))
        } else {
            Ok(None)
        }
    }

    pub async fn release_lock(&self, key: &str, token: &str) {
        let full_key = format!("lock:{key}");
        match self.inner.as_ref() {
            KvInner::Redis { conn, .. } => {
                let mut c = conn.clone();
                let script = Script::new(
                    "if redis.call('get', KEYS[1]) == ARGV[1] then return redis.call('del', KEYS[1]) else return 0 end",
                );
                let _: Result<i32, _> = script.key(&full_key).arg(token).invoke_async(&mut c).await;
            }
            KvInner::Memory(m) => {
                let mut st = m.state.write().await;
                let matches = matches!(
                    st.entries.get(&full_key),
                    Some(MemEntry { val: MemValue::Str(v), .. }) if v == token
                );
                if matches {
                    st.entries.remove(&full_key);
                    m.mark_dirty();
                }
            }
        }
    }

    pub async fn with_lock<F, Fut, T>(
        &self,
        key: &str,
        ttl_ms: u64,
        wait_ms: u64,
        f: F,
    ) -> anyhow::Result<T>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<T>>,
    {
        let deadline = now_ms() + wait_ms;
        loop {
            if let Some(token) = self.acquire_lock(key, ttl_ms).await? {
                let res = f().await;
                self.release_lock(key, &token).await;
                return res;
            }
            if now_ms() > deadline {
                anyhow::bail!("timed out waiting for lock: {key}");
            }
            let jitter = 100 + (rand::random::<u64>() % 150);
            tokio::time::sleep(Duration::from_millis(jitter)).await;
        }
    }

    // ───────── Pub / Sub ─────────

    pub async fn publish(&self, channel: &str, msg: &str) {
        if let Some(tx) = self.pubsub.read().await.get(channel) {
            let _ = tx.send(msg.to_string());
        }
        if let KvInner::Redis { conn, .. } = self.inner.as_ref() {
            let mut c = conn.clone();
            let _: Result<(), _> = c.publish(channel, msg).await;
        }
    }

    pub async fn subscribe(&self, channel: &str) -> broadcast::Receiver<String> {
        let mut map = self.pubsub.write().await;
        if let Some(tx) = map.get(channel) {
            return tx.subscribe();
        }
        let (tx, rx) = broadcast::channel(64);
        map.insert(channel.to_string(), tx.clone());
        drop(map);

        if let KvInner::Redis { url, .. } = self.inner.as_ref() {
            let url = url.clone();
            let ch = channel.to_string();
            tokio::spawn(async move {
                loop {
                    if let Ok(client) = redis::Client::open(url.as_str()) {
                        if let Ok(mut pubsub) = client.get_async_pubsub().await {
                            if pubsub.subscribe(&ch).await.is_ok() {
                                use futures_util::StreamExt;
                                let mut stream = pubsub.on_message();
                                while let Some(msg) = stream.next().await {
                                    if let Ok(payload) = msg.get_payload::<String>() {
                                        let _ = tx.send(payload);
                                    }
                                }
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            });
        }
        rx
    }

    // ───────── Cache & Rate Limit ─────────

    pub async fn cache_get_json<T: serde::de::DeserializeOwned>(&self, tag: &str, key: &str) -> Option<T> {
        let full = format!("cache:{tag}:{key}");
        let raw = self.get(&full).await.ok()??;
        serde_json::from_str(&raw).ok()
    }

    pub async fn cache_set_json<T: Serialize>(&self, tag: &str, key: &str, ttl_secs: u64, val: &T) {
        let full = format!("cache:{tag}:{key}");
        if let Ok(raw) = serde_json::to_string(val) {
            let _ = self.set_ex(&full, &raw, ttl_secs).await;
        }
    }

    pub async fn invalidate_cache(&self, tags: &[&str]) {
        for tag in tags {
            if let Ok(keys) = self.keys(&format!("cache:{tag}:*")).await {
                let _ = self.del_many(&keys).await;
            }
        }
    }

    pub async fn rate_limit(&self, bucket: &str, max: i64, window_secs: u64) -> Result<(), AppError> {
        let key = format!("ratelimit:{bucket}");
        let count = self.incr(&key).await.unwrap_or(1);
        if count == 1 {
            let _ = self.expire(&key, window_secs).await;
        }
        if count > max {
            return Err(AppError::rate_limited());
        }
        Ok(())
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_idx, mut match_idx) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
