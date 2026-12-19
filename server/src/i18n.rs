use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, OnceLock, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Locale {
    ZhCn,
    ZhTw,
    En,
}

impl Locale {
    pub const DEFAULT: Self = Self::ZhCn;

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::En => "en",
        }
    }

    pub fn normalize(raw: &str) -> Option<Self> {
        Self::parse(Some(raw))
    }

    pub fn from_accept_language(raw: &str) -> Option<Self> {
        Self::parse(Some(raw))
    }

    pub fn parse(raw: Option<&str>) -> Option<Self> {
        let s = raw?.trim();
        if s.is_empty() {
            return None;
        }
        for part in s.split(',') {
            let tag = part.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if tag.is_empty() {
                continue;
            }
            if tag.starts_with("zh-tw")
                || tag.starts_with("zh-hk")
                || tag.starts_with("zh-mo")
                || tag.starts_with("zh-hant")
            {
                return Some(Self::ZhTw);
            }
            if tag.starts_with("zh") {
                return Some(Self::ZhCn);
            }
            if tag.starts_with("en") {
                return Some(Self::En);
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct LocaleState {
    pub locale: Locale,
    pub explicit: bool,
}

tokio::task_local! {
    static LOCALE_CTX: Arc<RwLock<LocaleState>>;
}

pub async fn run_with_locale<F, R>(locale: Locale, explicit: bool, fut: F) -> R
where
    F: Future<Output = R>,
{
    let state = Arc::new(RwLock::new(LocaleState { locale, explicit }));
    LOCALE_CTX.scope(state, fut).await
}

pub fn with_locale_sync<T>(locale: LocaleState, f: impl FnOnce() -> T) -> T {
    LOCALE_CTX.sync_scope(Arc::new(RwLock::new(locale)), f)
}

pub fn current_locale() -> Locale {
    LOCALE_CTX
        .try_with(|s| s.read().map(|g| g.locale).unwrap_or(Locale::DEFAULT))
        .unwrap_or(Locale::DEFAULT)
}

pub fn current_locale_state() -> Option<LocaleState> {
    LOCALE_CTX
        .try_with(|s| s.read().ok().map(|g| g.clone()))
        .ok()
        .flatten()
}

pub fn set_current_locale(locale: Locale) {
    let _ = LOCALE_CTX.try_with(|s| {
        if let Ok(mut g) = s.write() {
            g.locale = locale;
        }
    });
}

struct Dicts {
    zh_cn: HashMap<String, String>,
    zh_tw: HashMap<String, String>,
    en: HashMap<String, String>,
}

fn dicts() -> &'static Dicts {
    static DICTS: OnceLock<Dicts> = OnceLock::new();
    DICTS.get_or_init(|| Dicts {
        zh_cn: serde_json::from_str(include_str!("../locales/zh-CN.json"))
            .expect("valid zh-CN.json"),
        zh_tw: serde_json::from_str(include_str!("../locales/zh-TW.json"))
            .expect("valid zh-TW.json"),
        en: serde_json::from_str(include_str!("../locales/en.json")).expect("valid en.json"),
    })
}

pub fn is_message_key(key: &str) -> bool {
    dicts().zh_cn.contains_key(key)
}

pub fn lookup(locale: Locale, key: &str) -> &str {
    let d = dicts();
    let map = match locale {
        Locale::ZhCn => &d.zh_cn,
        Locale::ZhTw => &d.zh_tw,
        Locale::En => &d.en,
    };
    map.get(key)
        .or_else(|| d.zh_cn.get(key))
        .map(String::as_str)
        .unwrap_or(key)
}

pub fn t(key: &str) -> String {
    lookup(current_locale(), key).to_string()
}

pub fn t_for(locale: Locale, key: &str) -> String {
    lookup(locale, key).to_string()
}

pub fn t_vars(key: &str, vars: &[(&str, &str)]) -> String {
    t_vars_for(current_locale(), key, vars)
}

pub fn t_vars_for(locale: Locale, key: &str, vars: &[(&str, &str)]) -> String {
    let mut out = lookup(locale, key).to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// Suspend reason localized label
pub fn suspend_reason_label(locale: Locale, reason: &str) -> &'static str {
    match (locale, reason) {
        (Locale::En, "EXPIRED") => "Expired",
        (Locale::En, "TRAFFIC") => "Traffic exceeded",
        (Locale::En, "ADMIN") => "Suspended by admin",
        (Locale::ZhTw, "EXPIRED") => "已到期",
        (Locale::ZhTw, "TRAFFIC") => "流量超額",
        (Locale::ZhTw, "ADMIN") => "管理員停用",
        (_, "EXPIRED") => "已到期",
        (_, "TRAFFIC") => "流量超额",
        (_, "ADMIN") => "管理员封禁",
        _ => "未知",
    }
}

/// Billing cycle localized label
pub fn billing_cycle_label(locale: Locale, cycle: &str) -> &'static str {
    match (locale, cycle) {
        (Locale::En, "MONTHLY") => "Monthly",
        (Locale::En, "QUARTERLY") => "Quarterly",
        (Locale::En, "SEMIANNUAL") => "Semi-annually",
        (Locale::En, "ANNUAL") => "Annually",
        (Locale::ZhTw, "MONTHLY") => "月付",
        (Locale::ZhTw, "QUARTERLY") => "季付",
        (Locale::ZhTw, "SEMIANNUAL") => "半年付",
        (Locale::ZhTw, "ANNUAL") => "年付",
        (_, "MONTHLY") => "月付",
        (_, "QUARTERLY") => "季付",
        (_, "SEMIANNUAL") => "半年付",
        (_, "ANNUAL") => "年付",
        _ => "月付",
    }
}

pub fn instance_type_label(locale: Locale, ty: &str) -> &'static str {
    match (locale, ty) {
        (Locale::En, "KVM_IPV4") => "KVM Dedicated IPv4",
        (Locale::ZhTw, "KVM_IPV4") => "KVM 獨立 IPv4",
        (_, "KVM_IPV4") => "KVM 独立 IPv4",
        (_, "KVM_NAT") => "KVM NAT",
        _ => "LXC NAT",
    }
}

pub fn port_protocol_label(proto: &str) -> &'static str {
    match proto {
        "TCP_UDP" => "TCP + UDP",
        "UDP" => "UDP",
        _ => "TCP",
    }
}
