use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::Db;
use crate::db_params;
use crate::error::AppError;

const RULE_META_PREFIX: &str = "__paledove_audit_meta__:";
const MAX_COMMAND_LENGTH: usize = 240;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAuditRuleDTO {
    pub id: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database_id: Option<i32>,
    pub name: String,
    pub category: String,
    pub risk: String,
    pub evidence: String,
    pub matches: Vec<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case_sensitive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAuditProcessDTO {
    pub pid: i64,
    pub ppid: Option<i64>,
    pub user: String,
    pub stat: String,
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub elapsed: String,
    pub command: String,
    pub args: String,
    pub findings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAuditConnectionDTO {
    pub protocol: String,
    pub state: String,
    pub local: String,
    pub peer: String,
    pub process: Option<String>,
    pub pid: Option<i64>,
    pub evidence: String,
    pub findings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAuditStartupItemDTO {
    pub source: String,
    pub command: String,
    pub findings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAuditFindingDTO {
    pub pid: i64,
    pub process: String,
    pub rule_id: String,
    pub category: String,
    pub risk: String,
    pub command: String,
    pub evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAuditSummaryDTO {
    pub risk_level: String,
    pub process_count: usize,
    pub connection_count: usize,
    pub listening_count: usize,
    pub startup_item_count: usize,
    pub finding_count: usize,
}

struct BuiltinRuleDef {
    id: &'static str,
    name: &'static str,
    category: &'static str,
    risk: &'static str,
    evidence: &'static str,
    matches: &'static [&'static str],
    pattern: &'static str,
}

const BUILTIN_RULES: &[BuiltinRuleDef] = &[
    BuiltinRuleDef {
        id: "mining.xmrig",
        name: "XMRig",
        category: "MINING",
        risk: "HIGH",
        evidence: "xmrig",
        matches: &["xmrig"],
        pattern: r"(?:^|[\\/\s])xmrig(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "mining.cpu",
        name: "CPU miners",
        category: "MINING",
        risk: "HIGH",
        evidence: "cpuminer",
        matches: &["cpuminer", "minerd", "cgminer", "bfgminer"],
        pattern: r"(?:^|[\\/\s])(?:cpuminer|minerd|cgminer|bfgminer)(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "mining.gpu",
        name: "GPU miners",
        category: "MINING",
        risk: "HIGH",
        evidence: "miner",
        matches: &["ethminer", "nbminer", "t-rex", "lolminer", "ccminer", "phoenixminer", "nanominer"],
        pattern: r"(?:^|[\\/\s])(?:ethminer|nbminer|t-rex|lolminer|ccminer|phoenixminer|nanominer)(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "mining.protocol",
        name: "Mining protocols",
        category: "MINING",
        risk: "MEDIUM",
        evidence: "stratum",
        matches: &["stratum", "cryptonight", "kawpow", "nicehash", "nanopool"],
        pattern: r"(?:stratum|cryptonight|kawpow|nicehash|nanopool)",
    },
    BuiltinRuleDef {
        id: "packet.flood",
        name: "Packet generators",
        category: "PACKET",
        risk: "HIGH",
        evidence: "packet tool",
        matches: &["hping3", "nping", "tcpreplay", "packeth", "mz", "sendip", "pktgen"],
        pattern: r"(?:^|[\\/\s])(?:hping3|nping|tcpreplay|packeth|mz|sendip|pktgen)(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "scanner.network",
        name: "Network scanners",
        category: "SCANNER",
        risk: "HIGH",
        evidence: "scanner",
        matches: &["nmap", "masscan", "zmap", "rustscan", "nikto", "sqlmap", "nuclei", "gobuster", "dirb", "ffuf", "amass", "zgrab", "httpx"],
        pattern: r"(?:^|[\\/\s])(?:nmap|masscan|zmap|rustscan|nikto|sqlmap|nuclei|gobuster|dirb|ffuf|amass|zgrab|httpx)(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "scanner.password",
        name: "Credential scanners",
        category: "SCANNER",
        risk: "HIGH",
        evidence: "password scanner",
        matches: &["hydra", "medusa", "msfconsole", "metasploit"],
        pattern: r"(?:^|[\\/\s])(?:hydra|medusa|msfconsole|metasploit)(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "ddos.tools",
        name: "DDoS tools",
        category: "DDOS",
        risk: "HIGH",
        evidence: "ddos tool",
        matches: &["slowloris", "torshammer", "goldeneye", "hulk", "xerxes", "mhddos", "loic", "hoic", "udp-flood", "tcp-flood", "syn-flood"],
        pattern: r"(?:^|[\\/\s])(?:slowloris|torshammer|goldeneye|hulk|xerxes|mhddos|loic|hoic|udp[_-]?flood|tcp[_-]?flood|syn[_-]?flood)(?:$|[\s.-])",
    },
    BuiltinRuleDef {
        id: "proxy.core",
        name: "Proxy cores",
        category: "PROXY",
        risk: "LOW",
        evidence: "proxy core",
        matches: &["xray", "v2ray", "sing-box", "clash", "frp", "gost", "shadowsocks", "brook", "trojan", "hysteria", "ngrok", "3proxy", "tinyproxy", "squid", "privoxy", "microsocks", "redsocks", "haproxy", "tor"],
        pattern: r"(?:^|[\\/\s])(?:xray|xray-core|v2ray|v2ray-plugin|sing-box|singbox|clash|clash-meta|frpc|frps|gost|ss-server|shadowsocks|brook|trojan|hysteria|ngrok|3proxy|tinyproxy|squid|privoxy|microsocks|redsocks|haproxy|tor)(?:$|[\s.-])",
    },
];

pub fn get_builtin_audit_rule_library() -> Vec<InstanceAuditRuleDTO> {
    BUILTIN_RULES
        .iter()
        .map(|r| InstanceAuditRuleDTO {
            id: r.id.to_string(),
            source: "BUILTIN".to_string(),
            database_id: None,
            name: r.name.to_string(),
            category: r.category.to_string(),
            risk: r.risk.to_string(),
            evidence: r.evidence.to_string(),
            matches: r.matches.iter().map(|s| (*s).to_string()).collect(),
            enabled: true,
            target_types: Some(vec!["process".to_string(), "startup".to_string()]),
            match_type: Some("regex".to_string()),
            pattern_text: Some(r.pattern.to_string()),
            case_sensitive: Some(false),
            description: None,
            recommendation: None,
        })
        .collect()
}

pub fn decode_custom_rule(
    id: i32,
    rule_key: String,
    name: String,
    category: String,
    risk: String,
    matches_val: Value,
    enabled: bool,
) -> InstanceAuditRuleDTO {
    let raw_matches: Vec<String> = matches_val
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let meta: Value = raw_matches
        .iter()
        .find(|s| s.starts_with(RULE_META_PREFIX))
        .and_then(|s| serde_json::from_str(&s[RULE_META_PREFIX.len()..]).ok())
        .unwrap_or(Value::Null);
    let matches: Vec<String> = raw_matches
        .into_iter()
        .filter(|s| !s.starts_with(RULE_META_PREFIX))
        .collect();
    let target_types = meta
        .get("targetTypes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_else(|| vec!["process".to_string()]);
    let match_type = meta
        .get("matchType")
        .and_then(|v| v.as_str())
        .unwrap_or("contains")
        .to_string();
    let pattern_text = meta
        .get("patternText")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .or_else(|| matches.first().cloned());
    let case_sensitive = meta
        .get("caseSensitive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let description = meta
        .get("description")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    let recommendation = meta
        .get("recommendation")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    InstanceAuditRuleDTO {
        id: rule_key,
        source: "CUSTOM".to_string(),
        database_id: Some(id),
        name,
        category,
        risk,
        evidence: "custom".to_string(),
        matches,
        enabled,
        target_types: Some(target_types),
        match_type: Some(match_type),
        pattern_text,
        case_sensitive: Some(case_sensitive),
        description,
        recommendation,
    }
}

pub fn encode_custom_rule_matches(
    matches: &[String],
    target_types: Option<&[String]>,
    match_type: Option<&str>,
    pattern_text: Option<&str>,
    case_sensitive: Option<bool>,
    description: Option<&str>,
    recommendation: Option<&str>,
) -> Vec<String> {
    let meta = serde_json::json!({
        "targetTypes": target_types,
        "matchType": match_type,
        "patternText": pattern_text,
        "caseSensitive": case_sensitive,
        "description": description,
        "recommendation": recommendation,
    });
    let mut out = Vec::with_capacity(matches.len() + 1);
    out.push(format!("{RULE_META_PREFIX}{meta}"));
    out.extend(matches.iter().cloned());
    out
}

pub async fn load_audit_rule_library(db: &Db, include_disabled: bool) -> Result<Vec<InstanceAuditRuleDTO>, AppError> {
    let rows = if include_disabled {
        db.query_all(
            r#"SELECT * FROM "InstanceAuditRule" ORDER BY "id" ASC"#,
            db_params![],
        )
        .await?
    } else {
        db.query_all(
            r#"SELECT * FROM "InstanceAuditRule" WHERE "enabled" = true ORDER BY "id" ASC"#,
            db_params![],
        )
        .await?
    };
    let mut out = get_builtin_audit_rule_library();
    for r in rows {
        out.push(decode_custom_rule(
            r.i32("id"),
            r.str("ruleKey"),
            r.str("name"),
            r.str("category"),
            r.str("risk"),
            r.json("matches"),
            r.bool("enabled"),
        ));
    }
    Ok(out)
}

pub fn redact_audit_command(input: &str) -> String {
    static RE_QS: OnceLock<Regex> = OnceLock::new();
    static RE_KV: OnceLock<Regex> = OnceLock::new();
    let re_qs = RE_QS.get_or_init(|| {
        Regex::new(r"(?i)([?&](?:token|secret|key|password|passwd|auth)=)[^&\s]+").unwrap()
    });
    let re_kv = RE_KV.get_or_init(|| {
        Regex::new(r"(?i)((?:pass(?:word|wd)?|token|secret|api[_-]?key|private[_-]?key)\s*(?:=|:)\s*|(?:pass(?:word|wd)?|token|secret|api[_-]?key|private[_-]?key)\s+)[^\s&]+").unwrap()
    });
    let s1 = re_qs.replace_all(input, "${1}[redacted]");
    let s2 = re_kv.replace_all(&s1, "${1}[redacted]");
    s2.chars().take(MAX_COMMAND_LENGTH).collect()
}

fn normalize_command(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_audit_processes(stdout: &str, limit: usize) -> Vec<InstanceAuditProcessDTO> {
    static FULL_RE: OnceLock<Regex> = OnceLock::new();
    static COMPACT_RE: OnceLock<Regex> = OnceLock::new();
    let full_re = FULL_RE.get_or_init(|| {
        Regex::new(r"^(\d+)\s+(\d+)\s+(\S+)\s+(\S+)\s+([\d.]+)\s+([\d.]+)\s+(\S+)\s+(\S+)(?:\s+(.*))?$").unwrap()
    });
    let compact_re = COMPACT_RE.get_or_init(|| Regex::new(r"^(\d+)\s+(\S+)(?:\s+(.*))?$").unwrap());
    let mut rows = Vec::new();
    for raw_line in stdout.lines() {
        let raw = raw_line.trim();
        if raw.is_empty() {
            continue;
        }
        if let Some(c) = full_re.captures(raw) {
            let cmd = c[8].to_string();
            let args = normalize_command(c.get(9).map(|m| m.as_str()).unwrap_or(&cmd));
            rows.push(InstanceAuditProcessDTO {
                pid: c[1].parse().unwrap_or(0),
                ppid: c[2].parse().ok(),
                user: c[3].to_string(),
                stat: c[4].to_string(),
                cpu_percent: c[5].parse().ok(),
                memory_percent: c[6].parse().ok(),
                elapsed: c[7].to_string(),
                command: cmd,
                args,
                findings: Vec::new(),
            });
        } else if let Some(c) = compact_re.captures(raw) {
            let cmd = c[2].to_string();
            let args = normalize_command(c.get(3).map(|m| m.as_str()).unwrap_or(&cmd));
            rows.push(InstanceAuditProcessDTO {
                pid: c[1].parse().unwrap_or(0),
                ppid: None,
                user: String::new(),
                stat: String::new(),
                cpu_percent: None,
                memory_percent: None,
                elapsed: String::new(),
                command: cmd,
                args,
                findings: Vec::new(),
            });
        } else {
            continue;
        }
        if rows.len() >= limit {
            break;
        }
    }
    rows
}

pub fn parse_audit_connections(stdout: &str, limit: usize) -> Vec<InstanceAuditConnectionDTO> {
    static HDR_RE: OnceLock<Regex> = OnceLock::new();
    static PROTO_RE: OnceLock<Regex> = OnceLock::new();
    static PID_RE: OnceLock<Regex> = OnceLock::new();
    let hdr_re = HDR_RE.get_or_init(|| Regex::new(r"(?i)^(Netid|Proto|Active|State\s)").unwrap());
    let proto_re = PROTO_RE.get_or_init(|| Regex::new(r"(?i)^(tcp|udp|unix|sctp)").unwrap());
    let pid_re = PID_RE.get_or_init(|| Regex::new(r"(?i)(?:^|[,\s])pid=(\d+)").unwrap());
    let states: HashSet<&str> = [
        "ESTAB", "ESTABLISHED", "LISTEN", "UNCONN", "TIME-WAIT", "SYN-SENT", "SYN-RECV",
        "CLOSE-WAIT", "FIN-WAIT-1", "FIN-WAIT-2", "CLOSING", "LAST-ACK", "CLOSED",
    ]
    .into_iter()
    .collect();

    let mut rows = Vec::new();
    for raw_line in stdout.lines() {
        let raw = raw_line.trim();
        if raw.is_empty() || hdr_re.is_match(raw) {
            continue;
        }
        let fields: Vec<&str> = raw.split_whitespace().collect();
        if fields.len() < 3 || !proto_re.is_match(fields[0]) {
            continue;
        }
        let state_idx = fields
            .iter()
            .position(|f| states.contains(f.to_ascii_uppercase().as_str()));
        let local_idx = match state_idx {
            Some(1) => 4,
            Some(i) if i >= 5 => 3,
            _ if fields.len() >= 5 => 3,
            _ => 1,
        };
        let state = state_idx
            .map(|i| fields[i].to_string())
            .unwrap_or_else(|| {
                if fields[0].to_ascii_lowercase().starts_with("udp") {
                    "UNCONN".to_string()
                } else {
                    String::new()
                }
            });
        let local = fields.get(local_idx).copied().unwrap_or("").to_string();
        let peer = fields.get(local_idx + 1).copied().unwrap_or("").to_string();
        let proc_text = if fields.len() > local_idx + 2 {
            fields[local_idx + 2..].join(" ")
        } else {
            String::new()
        };
        let pid = pid_re
            .captures(&proc_text)
            .and_then(|c| c.get(1)?.as_str().parse::<i64>().ok());
        rows.push(InstanceAuditConnectionDTO {
            protocol: fields[0].to_string(),
            state,
            local,
            peer,
            process: if proc_text.is_empty() { None } else { Some(proc_text) },
            pid,
            evidence: redact_audit_command(raw),
            findings: Vec::new(),
        });
        if rows.len() >= limit {
            break;
        }
    }
    rows
}

pub fn parse_audit_startup_items(stdout: &str, limit: usize) -> Vec<InstanceAuditStartupItemDTO> {
    static SEC_RE: OnceLock<Regex> = OnceLock::new();
    let sec_re = SEC_RE.get_or_init(|| Regex::new(r"^\[([^\]]+)\]$").unwrap());
    let mut rows = Vec::new();
    let mut source = "startup".to_string();
    for raw_line in stdout.lines() {
        let raw = raw_line.trim();
        if raw.is_empty() {
            continue;
        }
        if let Some(c) = sec_re.captures(raw) {
            source = c[1].to_string();
            continue;
        }
        rows.push(InstanceAuditStartupItemDTO {
            source: source.clone(),
            command: redact_audit_command(&normalize_command(raw)),
            findings: Vec::new(),
        });
        if rows.len() >= limit {
            break;
        }
    }
    rows
}

fn match_rule(rule: &InstanceAuditRuleDTO, text: &str) -> Option<String> {
    let case_sensitive = rule.case_sensitive == Some(true);
    let mt = rule.match_type.as_deref().unwrap_or("contains");
    if mt == "regex" {
        let pattern = rule
            .pattern_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| rule.matches.first().map(String::as_str).map(str::trim))
            .filter(|s| !s.is_empty())?;
        let pat = if case_sensitive {
            pattern.to_string()
        } else {
            format!("(?i){pattern}")
        };
        let re = Regex::new(&pat).ok()?;
        return re.find(text).map(|m| m.as_str().to_string());
    }
    let candidates: Vec<&str> = if !rule.matches.is_empty() {
        rule.matches
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        rule.pattern_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect()
    };
    let text_trimmed = text.trim();
    let text_lower = if case_sensitive {
        String::new()
    } else {
        text.to_lowercase()
    };
    let text_trimmed_lower = if case_sensitive {
        String::new()
    } else {
        text_trimmed.to_lowercase()
    };
    for pat in candidates {
        if mt == "exact" {
            let ok = if case_sensitive {
                text_trimmed == pat
            } else {
                text_trimmed_lower == pat.to_lowercase()
            };
            if ok {
                return Some(pat.to_string());
            }
        } else {
            let ok = if case_sensitive {
                text.contains(pat)
            } else {
                text_lower.contains(&pat.to_lowercase())
            };
            if ok {
                return Some(pat.to_string());
            }
        }
    }
    None
}

fn severity_rank(v: &str) -> u8 {
    match v {
        "HIGH" | "high" => 3,
        "MEDIUM" | "medium" => 2,
        "LOW" | "low" => 1,
        _ => 0,
    }
}

pub fn analyze_audit_data(
    processes: &mut [InstanceAuditProcessDTO],
    connections: &mut [InstanceAuditConnectionDTO],
    startup_items: &mut [InstanceAuditStartupItemDTO],
    rules: &[InstanceAuditRuleDTO],
) -> (Vec<InstanceAuditFindingDTO>, InstanceAuditSummaryDTO) {
    let active_rules: Vec<&InstanceAuditRuleDTO> = rules.iter().filter(|r| r.enabled).collect();
    let mut findings = Vec::new();
    let has_target = |rule: &InstanceAuditRuleDTO, target: &str| -> bool {
        match &rule.target_types {
            Some(list) => list.iter().any(|t| t == target),
            None => target == "process",
        }
    };

    for proc in processes.iter_mut() {
        let text = format!("{} {}", proc.command, proc.args).trim().to_string();
        for rule in &active_rules {
            if !has_target(rule, "process") {
                continue;
            }
            if let Some(matched) = match_rule(rule, &text) {
                proc.findings.push(rule.name.clone());
                findings.push(InstanceAuditFindingDTO {
                    pid: proc.pid,
                    process: format!("PID {} ({})", proc.pid, proc.command).chars().take(128).collect(),
                    rule_id: rule.id.clone(),
                    category: rule.category.clone(),
                    risk: rule.risk.clone(),
                    command: redact_audit_command(&text),
                    evidence: rule.evidence.clone(),
                    target_type: Some("process".to_string()),
                    rule_name: Some(rule.name.clone()),
                    matched_text: Some(redact_audit_command(&matched)),
                    recommendation: rule.recommendation.clone(),
                    detail: Some(format!("process matched {}", rule.name)),
                });
            }
        }
    }

    for item in startup_items.iter_mut() {
        for rule in &active_rules {
            if !has_target(rule, "startup") {
                continue;
            }
            if let Some(matched) = match_rule(rule, &item.command) {
                item.findings.push(rule.name.clone());
                findings.push(InstanceAuditFindingDTO {
                    pid: 0,
                    process: format!("source {}", item.source).chars().take(128).collect(),
                    rule_id: rule.id.clone(),
                    category: rule.category.clone(),
                    risk: rule.risk.clone(),
                    command: redact_audit_command(&item.command),
                    evidence: rule.evidence.clone(),
                    target_type: Some("startup".to_string()),
                    rule_name: Some(rule.name.clone()),
                    matched_text: Some(redact_audit_command(&matched)),
                    recommendation: rule.recommendation.clone(),
                    detail: Some(format!("startup matched {}", rule.name)),
                });
            }
        }
    }

    for conn in connections.iter_mut() {
        for rule in &active_rules {
            if !has_target(rule, "network") {
                continue;
            }
            if let Some(matched) = match_rule(rule, &conn.evidence) {
                conn.findings.push(rule.name.clone());
                findings.push(InstanceAuditFindingDTO {
                    pid: conn.pid.unwrap_or(0),
                    process: format!("{} {} -> {}", conn.protocol, conn.local, conn.peer)
                        .chars()
                        .take(128)
                        .collect(),
                    rule_id: rule.id.clone(),
                    category: rule.category.clone(),
                    risk: rule.risk.clone(),
                    command: redact_audit_command(&conn.evidence),
                    evidence: rule.evidence.clone(),
                    target_type: Some("network".to_string()),
                    rule_name: Some(rule.name.clone()),
                    matched_text: Some(redact_audit_command(&matched)),
                    recommendation: rule.recommendation.clone(),
                    detail: Some(format!("network matched {}", rule.name)),
                });
            }
        }
    }

    let udp_count = connections
        .iter()
        .filter(|c| c.protocol.to_ascii_lowercase().starts_with("udp"))
        .count();
    if udp_count >= 100 {
        findings.push(InstanceAuditFindingDTO {
            pid: 0,
            process: "network".to_string(),
            rule_id: "anomaly.udp-volume".to_string(),
            category: "ANOMALY".to_string(),
            risk: "MEDIUM".to_string(),
            command: String::new(),
            evidence: format!("UDP connections: {udp_count}"),
            target_type: Some("network".to_string()),
            rule_name: None,
            matched_text: None,
            recommendation: None,
            detail: Some("UDP connection count is unusually high".to_string()),
        });
    }

    for proc in processes
        .iter()
        .filter(|p| p.cpu_percent.unwrap_or(0.0) >= 80.0)
        .take(5)
    {
        findings.push(InstanceAuditFindingDTO {
            pid: proc.pid,
            process: proc.command.clone(),
            rule_id: "anomaly.high-cpu".to_string(),
            category: "ANOMALY".to_string(),
            risk: "MEDIUM".to_string(),
            command: redact_audit_command(&format!("{} {}", proc.command, proc.args)),
            evidence: format!("{}% CPU", proc.cpu_percent.unwrap_or(0.0)),
            target_type: Some("process".to_string()),
            rule_name: None,
            matched_text: None,
            recommendation: None,
            detail: Some("CPU usage is unusually high".to_string()),
        });
    }

    let mut risk_level = "info".to_string();
    for f in &findings {
        if severity_rank(&f.risk) > severity_rank(&risk_level) {
            risk_level = match f.risk.as_str() {
                "HIGH" => "high".to_string(),
                "MEDIUM" => "medium".to_string(),
                _ => "low".to_string(),
            };
        }
    }

    let listening_count = connections
        .iter()
        .filter(|c| c.state.eq_ignore_ascii_case("LISTEN"))
        .count();
    let summary = InstanceAuditSummaryDTO {
        risk_level,
        process_count: processes.len(),
        connection_count: connections.len(),
        listening_count,
        startup_item_count: startup_items.len(),
        finding_count: findings.len(),
    };
    (findings, summary)
}

pub struct AuditCommands {
    pub process: &'static str,
    pub network: &'static str,
    pub startup: &'static str,
}

pub fn build_audit_commands() -> AuditCommands {
    AuditCommands {
        process: "ps -eo pid,ppid,user,stat,pcpu,pmem,etime,comm,args --no-headers 2>/dev/null | head -n 300 || true",
        network: "(ss -H -tunap 2>/dev/null || netstat -tunap 2>/dev/null || true) | head -n 300",
        startup: r#"printf "[systemd]\n"; (systemctl list-units --type=service --state=running --no-legend --no-pager 2>/dev/null | head -n 80 || true); printf "[cron]\n"; (crontab -l 2>/dev/null || true); printf "[rc-local]\n"; (test -f /etc/rc.local && sed -n "1,120p" /etc/rc.local || true); printf "[supervisor]\n"; (command -v supervisorctl >/dev/null 2>&1 && supervisorctl status 2>/dev/null || true); printf "[pm2]\n"; (command -v pm2 >/dev/null 2>&1 && pm2 list --no-color 2>/dev/null || true)"#,
    }
}
