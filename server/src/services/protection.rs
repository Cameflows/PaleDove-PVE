//! Sample sustained usage in the metrics worker. Only temporary limits are durable.
//! A lost sample resets observation, while a lost worker must never strand a cap.
use super::models::InstanceRow;
use super::spec::{cpu_limit_value, disk_limits, format_rate, is_volume_slot, nic_rate_mbs};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::t;
use crate::pve::types::{
    detect_qemu_root_key, parse_pve_metadata, PveApi, PveConfig, PveGuestType, PveInstanceFull,
};
use crate::shared::parse_ipv6_list;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rule {
    enabled: bool,
    threshold: i32,
    duration_minutes: i32,
    limit: i32,
    recovery_minutes: i32,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    cpu: Option<Rule>,
    disk: Option<Rule>,
    network: Option<Rule>,
}

fn bandwidth([rx, tx]: [i32; 2]) -> i32 {
    if rx > 0 && tx > 0 {
        rx.min(tx)
    } else {
        rx.max(tx)
    }
}

pub fn validate(
    raw: Option<&Value>,
    vm: bool,
    cores: i32,
    allowance: Option<i32>,
    disk: [i32; 2],
    net: [i32; 2],
) -> Result<Option<Value>, AppError> {
    let Some(raw) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let invalid = || AppError::bad_request(t("limits.protectionInvalid"));
    let rules: Rules = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    for rule in [rules.cpu, rules.disk, rules.network].into_iter().flatten() {
        if !(1..=100).contains(&rule.threshold)
            || !(1..=10080).contains(&rule.duration_minutes)
            || !(1..=10080).contains(&rule.recovery_minutes)
            || rule.limit < 1
        {
            return Err(invalid());
        }
    }
    if let Some(r) = rules.cpu {
        if r.limit > 100 {
            return Err(invalid());
        }
        if vm && r.enabled && cpu_limit_value(cores, Some(r.limit)) > 128.0 {
            return Err(AppError::bad_request(t("limits.qemuCpu")));
        }
        if r.enabled
            && (r.limit >= r.threshold || r.limit >= allowance.filter(|v| *v > 0).unwrap_or(100))
        {
            return Err(AppError::bad_request(t("limits.protectionCpu")));
        }
    }
    if rules
        .disk
        .is_some_and(|r| r.enabled && (!vm || r.limit >= disk[0].max(disk[1])))
    {
        return Err(AppError::bad_request(t("limits.protectionDisk")));
    }
    if rules
        .network
        .is_some_and(|r| r.enabled && r.limit >= bandwidth(net))
    {
        return Err(AppError::bad_request(t("limits.protectionNetwork")));
    }
    Ok(Some(json!(rules)))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cap {
    pub limit: i32,
    pub until: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProtectionState {
    pub cpu: Option<Cap>,
    pub disk: Option<Cap>,
    pub network: Option<Cap>,
}

pub fn capped(base: i32, limit: i32) -> i32 {
    if base > 0 {
        base.min(limit)
    } else {
        limit
    }
}

impl ProtectionState {
    pub fn from_json(value: Option<Value>) -> Self {
        value
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }
    pub fn is_empty(&self) -> bool {
        self.cpu.is_none() && self.disk.is_none() && self.network.is_none()
    }
    pub fn cpu_allowance(&self, base: Option<i32>) -> Option<i32> {
        self.cpu
            .as_ref()
            .map(|cap| capped(base.unwrap_or(0), cap.limit))
            .or(base)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Sample {
    at: i64,
    uptime: Option<i64>,
    vmid: i32,
    node: i32,
    disk: [Option<i64>; 2],
    net: [Option<i64>; 2],
    rules: Rules,
    since: [Option<i64>; 3],
    bases: [i32; 3],
}

fn rate(now: Option<i64>, prev: Option<i64>, ms: i64) -> Option<f64> {
    let (cur, old) = (now?, prev?);
    (ms > 0 && cur >= old && old >= 0).then(|| (cur - old) as f64 * 1000.0 / ms as f64)
}

fn usage(bytes: Option<f64>, base: i32, scale: f64) -> f64 {
    if base <= 0 {
        return 0.0;
    }
    bytes.unwrap_or_default() * 100.0 / (base as f64 * scale)
}

fn step(
    rule: Option<Rule>,
    cap: &Option<Cap>,
    since: &mut Option<i64>,
    percent: f64,
    start: i64,
    now: i64,
) -> Option<Cap> {
    let Some(rule) = rule.filter(|r| r.enabled) else {
        *since = None;
        return None;
    };
    if let Some(active) = cap {
        *since = None;
        return (active.until > now).then_some(Cap {
            limit: rule.limit,
            until: active.until,
        });
    }
    if !percent.is_finite() || percent < rule.threshold as f64 {
        *since = None;
        return None;
    }
    if now - *since.get_or_insert(start) < i64::from(rule.duration_minutes) * 60_000 {
        return None;
    }
    *since = None;
    Some(Cap {
        limit: rule.limit,
        until: now + i64::from(rule.recovery_minutes) * 60_000,
    })
}

impl Sample {
    fn evaluate(
        &mut self,
        previous: Option<&Self>,
        caps: &ProtectionState,
        cpu: f64,
        host: Option<[Option<f64>; 2]>,
        max_gap: i64,
    ) -> ProtectionState {
        let prev = previous.filter(|p| {
            self.at > p.at
                && self.at - p.at <= max_gap
                && self.vmid == p.vmid
                && self.node == p.node
                && self.uptime >= p.uptime
        });
        let (mut disk, mut net) = (0.0_f64, 0.0_f64);
        let mut interval = self.at;
        if let Some(p) = prev {
            let dt = self.at - p.at;
            if self.rules.cpu == p.rules.cpu {
                self.since[0] = p.since[0]
            }
            if self.rules.disk == p.rules.disk && self.bases[..2] == p.bases[..2] {
                self.since[1] = p.since[1];
                for i in 0..2 {
                    disk = disk.max(usage(
                        rate(self.disk[i], p.disk[i], dt),
                        self.bases[i],
                        1_048_576.0,
                    ));
                }
            }
            if self.rules.network == p.rules.network && self.bases[2] == p.bases[2] {
                self.since[2] = p.since[2];
                for i in 0..2 {
                    let speed = match host {
                        Some(h) => h[i],
                        None => rate(self.net[i], p.net[i], dt),
                    };
                    net = net.max(usage(speed, self.bases[2], 125_000.0));
                }
            }
            interval = p.at;
        }
        ProtectionState {
            cpu: step(
                self.rules.cpu,
                &caps.cpu,
                &mut self.since[0],
                cpu,
                self.at,
                self.at,
            ),
            disk: step(
                self.rules.disk,
                &caps.disk,
                &mut self.since[1],
                disk,
                interval,
                self.at,
            ),
            network: step(
                self.rules.network,
                &caps.network,
                &mut self.since[2],
                net,
                if host.is_some() { self.at } else { interval },
                self.at,
            ),
        }
    }
}

// PVE canonicalizes key order and numeric formatting when reading a config back.
fn same_rate(raw: &str, key: &str, target: Option<f64>) -> bool {
    let value = raw.split(',').find_map(|p| p.strip_prefix(key));
    match (value, target) {
        (None, None) => true,
        (Some(s), Some(rate)) => s.parse::<f64>().is_ok_and(|n| (n - rate).abs() < 1e-6),
        _ => false,
    }
}

// Preserve all unrelated PVE options, including MAC, bridge, VLAN, backup and IOPS.
fn patch(
    inst: &InstanceRow,
    old: &ProtectionState,
    cfg: &PveConfig,
) -> Result<PveConfig, AppError> {
    let mut set = PveConfig::new();
    let caps = &inst.protection_state;
    if old.cpu.is_some() || caps.cpu.is_some() {
        let target = cpu_limit_value(inst.cpu, caps.cpu_allowance(inst.cpu_allowance));
        let current = cfg
            .get("cpulimit")
            .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
            .unwrap_or_default();
        if (target - current).abs() > 1e-6 {
            set.insert("cpulimit".into(), json!(target));
        }
    }
    let missing = || AppError::conflict("PVE resource configuration unavailable");
    if old.network.is_some() || caps.network.is_some() {
        let rate = format_rate(nic_rate_mbs(inst));
        let v6 = !parse_ipv6_list(inst.public_ipv6.as_deref()).is_empty();
        for key in ["net0", "net1"] {
            if key == "net1" && !v6 {
                continue;
            }
            let raw = cfg.get(key).and_then(Value::as_str).ok_or_else(missing)?;
            if same_rate(raw, "rate=", nic_rate_mbs(inst)) {
                continue;
            }
            let parts: Vec<_> = raw.split(',').filter(|s| !s.starts_with("rate=")).collect();
            let target = parts.join(",") + &rate;
            if target != raw {
                set.insert(key.into(), json!(target));
            }
        }
    }
    if old.disk.is_some() || caps.disk.is_some() {
        let io = disk_limits(inst);
        let root = detect_qemu_root_key(cfg);
        if !cfg.contains_key(&root) {
            return Err(missing());
        }
        for (k, v) in cfg {
            if k != &root && !(k.starts_with("scsi") && is_volume_slot(k)) {
                continue;
            }
            let raw = v.as_str().ok_or_else(missing)?;
            if raw.contains("media=cdrom") || raw.contains(":cloudinit") {
                continue;
            }
            if same_rate(raw, "mbps_rd=", io.mbps_rd.map(f64::from))
                && same_rate(raw, "mbps_wr=", io.mbps_wr.map(f64::from))
            {
                continue;
            }
            let mut parts: Vec<String> = raw
                .split(',')
                .filter(|s| !s.starts_with("mbps_rd=") && !s.starts_with("mbps_wr="))
                .map(str::to_owned)
                .collect();
            if let Some(rd) = io.mbps_rd {
                parts.push(format!("mbps_rd={rd}"))
            }
            if let Some(wr) = io.mbps_wr {
                parts.push(format!("mbps_wr={wr}"))
            }
            let target = parts.join(",");
            if raw != target {
                set.insert(k.clone(), json!(target));
            }
        }
    }
    if !set.is_empty() {
        if let Some(digest) = cfg.get("digest") {
            set.insert("digest".into(), digest.clone());
        }
    }
    Ok(set)
}

async fn save(
    state: &AppState,
    inst: &InstanceRow,
    caps: &ProtectionState,
) -> Result<(), AppError> {
    let value = (!caps.is_empty()).then(|| json!(caps));
    let affected = state.db.execute(
        r#"UPDATE "Instance" SET "protectionState" = $1 WHERE "id" = $2 AND "nodeId" = $3 AND "vmid" = $4"#,
        db_params![value, inst.id, inst.node_id, inst.vmid],
    ).await?;
    if affected != 1 {
        return Err(AppError::conflict(
            "Instance moved during protection update",
        ));
    }
    Ok(())
}

pub(super) async fn collect(
    state: &AppState,
    pve: &dyn PveApi,
    inst: &InstanceRow,
    remote: &PveInstanceFull,
    now: i64,
    host: Option<[Option<f64>; 2]>,
) -> Result<(), AppError> {
    let old = &inst.protection_state;
    let rules: Rules = inst
        .resource_protection
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let key = format!("protection:sample:{}", inst.id);
    let active = [rules.cpu, rules.disk, rules.network]
        .into_iter()
        .flatten()
        .any(|r| r.enabled);
    if !active && old.is_empty() {
        let _ = state.kv.del(&key).await;
        return Ok(());
    }
    let rf = inst.pve_ref();
    let (id, name) = parse_pve_metadata(Some(&remote.description));
    if remote.template
        || rf.vmid != Some(remote.vmid)
        || rf.guest_type != Some(remote.guest_type)
        || id != Some(inst.id)
        || name.as_deref() != Some(inst.name.as_str())
    {
        let _ = state.kv.del(&key).await;
        return Err(AppError::conflict("PVE ownership mismatch"));
    }
    let st = remote
        .state
        .as_ref()
        .ok_or_else(|| AppError::conflict("Missing PVE metrics"))?;
    let running = inst.status == "RUNNING" && st.status == "Running";
    let prev: Option<Sample> = state
        .kv
        .get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok());
    let (rx, tx) = super::metrics::sum_counters(Some(st), inst.mac_address.as_deref());
    let mut sample = Sample {
        at: now,
        uptime: st.uptime,
        vmid: remote.vmid,
        node: inst.node_id,
        disk: [st.disk_read_bytes, st.disk_write_bytes],
        net: [Some(rx), Some(tx)],
        bases: [
            inst.disk_read,
            inst.disk_write,
            bandwidth([inst.bandwidth_in, inst.bandwidth_out]),
        ],
        rules,
        ..Sample::default()
    };
    let interval = state.config.metrics_interval_sec.max(10);
    let cpu = if running {
        st.cpu_ratio.unwrap_or_default() * 100.0
    } else {
        0.0
    };
    let desired = sample.evaluate(
        prev.as_ref().filter(|_| running),
        old,
        cpu,
        host,
        interval as i64 * 1500,
    );
    if running && active {
        let _ = state
            .kv
            .set_ex(&key, &json!(sample).to_string(), interval * 2)
            .await;
    } else {
        let _ = state.kv.del(&key).await;
    }
    if desired.is_empty() && old.is_empty() {
        return Ok(());
    }
    if (desired.disk.is_some() || old.disk.is_some()) && remote.guest_type != PveGuestType::Qemu {
        return Err(AppError::conflict("Unsupported PVE disk limits"));
    }
    let mut target = inst.clone();
    target.protection_state = desired.clone();
    let changes = patch(&target, old, &remote.config)?;
    // Record new limits before the PUT. Keep expired limits until restoration
    // succeeds, so a timeout or restart can be reconciled on the next sample.
    let pending = ProtectionState {
        cpu: desired.cpu.clone().or_else(|| old.cpu.clone()),
        disk: desired.disk.clone().or_else(|| old.disk.clone()),
        network: desired.network.clone().or_else(|| old.network.clone()),
    };
    if pending != *old {
        save(state, inst, &pending).await?;
    }
    if !changes.is_empty() {
        pve.update_config(&rf, changes, &[]).await?;
    }
    if desired != pending {
        save(state, inst, &desired).await?;
    }
    if desired != *old {
        tracing::info!(
            instance_id = inst.id,
            ?desired,
            "resource protection updated"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(limit: i32) -> Rule {
        Rule {
            enabled: true,
            threshold: 90,
            duration_minutes: 2,
            limit,
            recovery_minutes: 30,
        }
    }

    fn sample(minute: i64) -> Sample {
        Sample {
            at: minute * 60_000,
            rules: Rules {
                cpu: Some(rule(20)),
                disk: Some(rule(5)),
                network: Some(rule(10)),
            },
            bases: [100, 50, 100],
            disk: [None, Some(minute * 45 * 60 * 1_048_576)],
            net: [Some(minute * 90 * 60 * 125_000), None],
            ..Default::default()
        }
    }

    #[test]
    fn sustained_usage_expires_independently_and_cannot_extend_its_own_cap() {
        let empty = ProtectionState::default();
        let mut a = sample(0);
        assert_eq!(a.evaluate(None, &empty, 94.0, None, 90000), empty);
        let mut b = sample(1);
        assert_eq!(b.evaluate(Some(&a), &empty, 99.0, None, 90000), empty);
        let mut c = sample(2);
        let limited = c.evaluate(Some(&b), &empty, 90.0, None, 90000);
        assert_eq!(limited.disk.as_ref().unwrap().limit, 5);
        assert_eq!(limited.network.as_ref().unwrap().limit, 10);
        assert_eq!(limited.cpu.as_ref().unwrap().until, 32 * 60000);
        let mut d = sample(3);
        d.rules.network = None;
        let during = d.evaluate(Some(&c), &limited, 0.0, None, 90000);
        assert!(during.network.is_none());
        assert_eq!(during.disk, limited.disk);
        assert_eq!(during.cpu, limited.cpu);
        assert_eq!(
            sample(32).evaluate(None, &during, 100.0, None, 90000),
            empty
        );
    }

    #[test]
    fn discontinuous_or_reset_counters_cannot_trigger() {
        let empty = ProtectionState::default();
        let mut a = sample(0);
        a.evaluate(None, &empty, 95.0, None, 90000);
        let mut b = sample(1);
        b.evaluate(Some(&a), &empty, 95.0, None, 90000);
        assert_eq!(
            sample(3).evaluate(Some(&b), &empty, 95.0, None, 90000),
            empty
        );
        let mut reset = sample(2);
        reset.disk = [None, Some(1)];
        reset.net = [Some(1), None];
        assert_eq!(reset.evaluate(Some(&b), &empty, 89.0, None, 90000), empty);
        assert_eq!(
            sample(3).evaluate(Some(&reset), &empty, 100.0, None, 90000),
            empty
        );
        let mut changed = sample(2);
        changed.rules.cpu.as_mut().unwrap().threshold = 91;
        changed.bases = [0; 3];
        assert_eq!(changed.evaluate(Some(&b), &empty, 95.0, None, 90000), empty);
    }

    #[test]
    fn unsupported_or_ineffective_rules_are_rejected() {
        assert!(validate(Some(&json!({"cpu":rule(60)})), true, 256, None, [0; 2], [0; 2]).is_err());
        let disk = json!({"disk":rule(5)});
        assert!(validate(Some(&disk), false, 2, None, [20, 20], [0, 0]).is_err());
        assert!(validate(Some(&disk), true, 2, None, [0, 0], [0, 0]).is_err());
        assert!(validate(Some(&disk), true, 2, None, [10, 0], [0, 0]).is_ok());
        assert!(validate(
            Some(&json!({"network":rule(10)})),
            true,
            2,
            None,
            [0, 0],
            [10, 100]
        )
        .is_err());
        assert!(validate(
            Some(&json!({"cpu":rule(20)})),
            true,
            2,
            Some(15),
            [0, 0],
            [0, 0]
        )
        .is_err());
        assert!(validate(
            Some(&json!({"cpu":{"enabled":true}})),
            true,
            2,
            None,
            [0, 0],
            [0, 0]
        )
        .is_err());
    }
}
