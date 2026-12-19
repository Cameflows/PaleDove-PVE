use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use rust_decimal::prelude::*;
use rust_decimal::Decimal;
use serde_json::{json, Map, Value};

use crate::crypto::md5_hex;
use crate::pve::types::endpoint_address;
use crate::services::models::*;
use crate::shared::{
    boot_options, has_ipv6_mode, is_avatar_style, is_nat_type, is_public_ipv4_mode, iso, money_str,
    node_allows_image, node_image_ids, opt_iso, opt_money_str, parse_ipv6_list, product_node_option,
    BILLING_CYCLES, DEFAULT_AVATAR_STYLE,
};
use crate::time::traffic_cycle_start;

pub fn has_password(u: &UserRow) -> bool {
    !u.password_hash.starts_with("oauth$")
}

pub fn to_avatar(email: &str, avatar_style: &str, avatar_variant: i32) -> Value {
    let style = if is_avatar_style(avatar_style) {
        avatar_style
    } else {
        DEFAULT_AVATAR_STYLE
    };
    let seed = md5_hex(email.trim().to_ascii_lowercase().as_bytes());
    json!({
        "style": style,
        "seed": seed,
        "variant": avatar_variant,
    })
}

pub fn to_me(u: &UserRow, impersonated_by: Option<(i32, &str)>) -> Value {
    json!({
        "id": u.id,
        "email": u.email,
        "username": u.username,
        "name": u.name,
        "avatar": to_avatar(&u.email, &u.avatar_style, u.avatar_variant),
        "role": u.role,
        "balance": money_str(u.balance),
        "createdAt": iso(u.created_at),
        "locale": u.locale,
        "country": u.country,
        "theme": u.theme,
        "totpEnabled": u.totp_enabled_at.is_some(),
        "hasPassword": has_password(u),
        "announceEmail": u.announce_email,
        "balanceAlert": u.balance_alert,
        "alertEmail": u.alert_email,
        "impersonatedBy": impersonated_by.map(|(id, username)| json!({ "id": id, "username": username })),
    })
}

pub fn to_task(
    t: &TaskRow,
    instance_name: Option<&str>,
    user: Option<(i32, &str)>,
) -> Value {
    json!({
        "id": t.id,
        "type": t.r#type,
        "status": t.status,
        "error": t.error,
        "createdAt": iso(t.created_at),
        "startedAt": opt_iso(t.started_at),
        "finishedAt": opt_iso(t.finished_at),
        "instanceId": t.instance_id,
        "instanceName": instance_name,
        "user": user.map(|(id, username)| json!({ "id": id, "username": username })),
    })
}

pub fn traffic_used_bytes(traffic_in: i64, traffic_out: i64, mode: &str) -> i64 {
    match mode {
        "IN" => traffic_in,
        "OUT" => traffic_out,
        "BOTH" => traffic_in.saturating_add(traffic_out),
        "MAX" => traffic_in.max(traffic_out),
        _ => traffic_out,
    }
}

pub fn discount_of(coupon_type: &str, value: Decimal, max_discount: Option<Decimal>, amount: Decimal) -> Decimal {
    let mut discount = if coupon_type == "PERCENT" {
        (amount * value / Decimal::from(100))
            .round_dp_with_strategy(2, RoundingStrategy::ToZero)
    } else {
        value
    };
    if coupon_type == "PERCENT" {
        if let Some(max_d) = max_discount {
            if discount > max_d {
                discount = max_d;
            }
        }
    }
    if discount > amount {
        amount
    } else {
        discount
    }
}

pub fn recurring_discount(
    coupon_type: &str,
    value: Decimal,
    max_discount: Option<Decimal>,
    unit_price: Decimal,
    periods: i32,
) -> Decimal {
    discount_of(coupon_type, value, max_discount, unit_price) * Decimal::from(periods)
}

pub fn renewal_price(
    price: Decimal,
    night_renew_price: Option<Decimal>,
    coupon: Option<(&str, Decimal, Option<Decimal>)>,
) -> Decimal {
    if let Some(nrp) = night_renew_price {
        return nrp;
    }
    if let Some((ctype, cval, cmax)) = coupon {
        let d = recurring_discount(ctype, cval, cmax, price, 1);
        return (price - d).max(Decimal::ZERO);
    }
    price
}

pub fn product_tags(tags: Option<&Value>) -> Vec<String> {
    tags.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn plan_matching_nodes<'a>(plan: &PlanRow, nodes: &'a [NodeRow]) -> Vec<&'a NodeRow> {
    nodes
        .iter()
        .filter(|n| {
            is_public_ipv4_mode(&n.network_mode) == !is_nat_type(&plan.r#type)
                && if plan.ipv6_count > 0 {
                    has_ipv6_mode(&n.network_mode)
                } else {
                    n.network_mode != "IPV6_ONLY"
                }
        })
        .collect()
}

fn node_allowed_images(n: &NodeRow, images: Option<&[ImageRow]>) -> Option<Vec<i32>> {
    let ids = node_image_ids(n.image_ids.as_ref());
    let Some(imgs) = images else {
        return ids;
    };
    if ids.is_none() && n.arch.as_deref().unwrap_or("").is_empty() {
        return ids;
    }
    Some(
        imgs.iter()
            .filter(|img| node_allows_image(n.image_ids.as_ref(), n.arch.as_deref(), img.id, &img.arch))
            .map(|img| img.id)
            .collect(),
    )
}

pub fn to_plan(
    plan: &PlanRow,
    product_nodes: &[NodeRow],
    product_node_options: Option<&Value>,
    active_instances: i32,
    images: Option<&[ImageRow]>,
) -> Value {
    let nodes = plan_matching_nodes(plan, product_nodes);
    let mut prices = Map::new();
    if let Some(p) = plan.price_monthly {
        prices.insert("MONTHLY".into(), Value::String(money_str(p)));
    }
    if let Some(p) = plan.price_quarterly {
        prices.insert("QUARTERLY".into(), Value::String(money_str(p)));
    }
    if let Some(p) = plan.price_semiannual {
        prices.insert("SEMIANNUAL".into(), Value::String(money_str(p)));
    }
    if let Some(p) = plan.price_annual {
        prices.insert("ANNUAL".into(), Value::String(money_str(p)));
    }

    let mut regions: Vec<String> = Vec::new();
    let mut region_set = HashSet::new();
    for n in &nodes {
        if n.enabled && region_set.insert(n.region.clone()) {
            regions.push(n.region.clone());
        }
    }

    let mut region_info = Map::new();
    for reg in &regions {
        let list: Vec<&&NodeRow> = nodes
            .iter()
            .filter(|n| n.enabled && &n.region == reg)
            .collect();
        let ids_per_node: Vec<Option<Vec<i32>>> = list
            .iter()
            .map(|n| node_allowed_images(n, images))
            .collect();
        let img_ids = if ids_per_node.iter().any(|x| x.is_none()) {
            Value::Null
        } else {
            let mut merged: Vec<i32> = Vec::new();
            let mut seen = HashSet::new();
            for opt in ids_per_node.into_iter().flatten() {
                for id in opt {
                    if seen.insert(id) {
                        merged.push(id);
                    }
                }
            }
            json!(merged)
        };
        let real_name = list.iter().all(|n| n.require_real_name);
        let mult = list
            .iter()
            .map(|n| product_node_option(product_node_options, n.id).traffic_multiplier)
            .fold(f64::INFINITY, f64::min);
        let traffic_multiplier = if mult.is_finite() { mult } else { 1.0 };
        region_info.insert(
            reg.clone(),
            json!({
                "imageIds": img_ids,
                "realName": real_name,
                "trafficMultiplier": traffic_multiplier,
            }),
        );
    }

    let stock_left = plan.stock.map(|s| (s - active_instances).max(0));

    json!({
        "id": plan.id,
        "productId": plan.product_id,
        "name": plan.name,
        "description": plan.description,
        "type": plan.r#type,
        "cpu": plan.cpu,
        "cpuAllowance": plan.cpu_allowance,
        "cpuPriority": plan.cpu_priority,
        "processLimit": plan.process_limit,
        "memory": plan.memory,
        "swap": plan.swap,
        "disk": plan.disk,
        "diskRead": plan.disk_read,
        "diskWrite": plan.disk_write,
        "diskReadIops": plan.disk_read_iops,
        "diskWriteIops": plan.disk_write_iops,
        "resourceProtection": plan.resource_protection,
        "bandwidthIn": plan.bandwidth_in,
        "bandwidthOut": plan.bandwidth_out,
        "traffic": plan.traffic,
        "trafficMode": plan.traffic_mode,
        "overLimitAction": plan.over_limit_action,
        "throttleRate": plan.throttle_rate,
        "trafficResetPrice": plan.traffic_reset_price.map(money_str),
        "portLimit": plan.port_limit,
        "siteLimit": plan.site_limit,
        "snapshotLimit": plan.snapshot_limit,
        "ipv6Count": plan.ipv6_count,
        "storagePool": plan.storage_pool,
        "prices": Value::Object(prices),
        "stockLeft": stock_left,
        "regions": regions,
        "regionInfo": Value::Object(region_info),
    })
}

pub fn to_admin_plan(
    plan: &PlanRow,
    product_nodes: &[NodeRow],
    product_node_options: Option<&Value>,
    active_instances: i32,
) -> Value {
    let mut v = to_plan(plan, product_nodes, product_node_options, active_instances, None);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("stock".into(), json!(plan.stock));
        obj.insert("enabled".into(), json!(plan.enabled));
        obj.insert("sortOrder".into(), json!(plan.sort_order));
        obj.insert("activeInstances".into(), json!(active_instances));
    }
    v
}

pub fn to_product(product: &ProductRow, nodes: &[NodeRow]) -> Value {
    let mut region_country: BTreeMap<String, String> = BTreeMap::new();
    let mut regions: Vec<String> = Vec::new();
    for n in nodes {
        if n.enabled && !region_country.contains_key(&n.region) {
            region_country.insert(n.region.clone(), n.country.clone());
            regions.push(n.region.clone());
        }
    }
    json!({
        "id": product.id,
        "name": product.name,
        "type": product.r#type,
        "description": product.description,
        "tags": product_tags(product.tags.as_ref()),
        "regions": regions,
        "regionCountry": region_country,
    })
}

pub fn to_admin_product(
    product: &ProductRow,
    nodes: &[NodeRow],
    plan_count: usize,
    active_instances: i32,
    listed: bool,
) -> Value {
    let mut v = to_product(product, nodes);
    let mut node_options = Map::new();
    let mut modes = Vec::new();
    let mut mode_set = HashSet::new();
    for n in nodes {
        node_options.insert(
            n.id.to_string(),
            serde_json::to_value(product_node_option(product.node_options.as_ref(), n.id)).unwrap_or(Value::Null),
        );
        if mode_set.insert(n.network_mode.clone()) {
            modes.push(n.network_mode.clone());
        }
    }
    if let Some(obj) = v.as_object_mut() {
        obj.insert("enabled".into(), json!(product.enabled));
        obj.insert("sortOrder".into(), json!(product.sort_order));
        obj.insert("nodeIds".into(), json!(nodes.iter().map(|n| n.id).collect::<Vec<_>>()));
        obj.insert("nodeNames".into(), json!(nodes.iter().map(|n| &n.name).collect::<Vec<_>>()));
        obj.insert("privileged".into(), json!(product.privileged));
        obj.insert("nesting".into(), json!(product.nesting));
        obj.insert("boot".into(), serde_json::to_value(boot_options(product.boot.as_ref())).unwrap_or(Value::Null));
        obj.insert("nodeOptions".into(), Value::Object(node_options));
        obj.insert("networkModes".into(), json!(modes));
        obj.insert("planCount".into(), json!(plan_count));
        obj.insert("activeInstances".into(), json!(active_instances));
        obj.insert("listed".into(), json!(listed));
    }
    v
}

pub fn to_image(img: &ImageRow) -> Value {
    json!({
        "id": img.id,
        "name": img.name,
        "family": img.family,
        "forContainer": img.for_container,
        "forVm": img.for_vm,
        "arch": if img.arch == "aarch64" { "aarch64" } else { "x86_64" },
    })
}

pub fn to_admin_image(img: &ImageRow) -> Value {
    let mut v = to_image(img);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("alias".into(), json!(img.alias));
        obj.insert("vmSource".into(), json!(img.vm_source));
        obj.insert("server".into(), json!(img.server));
        obj.insert("protocol".into(), json!(img.protocol));
        obj.insert("cloudInit".into(), json!(img.cloud_init));
        obj.insert("enabled".into(), json!(img.enabled));
        obj.insert("sortOrder".into(), json!(img.sort_order));
    }
    v
}

pub struct InstanceRelations<'a> {
    pub node: &'a NodeRow,
    pub plan: Option<(i32, &'a str)>,
    pub image: Option<(i32, &'a str, &'a str)>,
    pub ip_address: Option<&'a str>,
    pub coupon: Option<(&'a str, Option<&'a str>, &'a str, Decimal, Option<Decimal>)>,
    pub vpc: Option<(i32, &'a str)>,
    pub market_listing: Option<(i32, Decimal)>,
    pub active_task: Option<&'a TaskRow>,
    pub user: Option<(i32, &'a str, &'a str)>,
    pub port_mappings_count: i64,
    pub sites_count: i64,
    pub snapshots_count: i64,
    pub volumes_count: i64,
}

pub fn to_instance(inst: &InstanceRow, rel: &InstanceRelations<'_>) -> Value {
    let nat = inst.r#type != "KVM_IPV4";
    let ipv6_only = nat && rel.node.network_mode == "IPV6_ONLY";
    let pub_v6 = parse_ipv6_list(inst.public_ipv6.as_deref());
    let primary_v6 = pub_v6
        .first()
        .cloned()
        .or_else(|| inst.ipv6.clone());
    let ipv6_list: Vec<String> = if inst.public_ipv6.is_some() {
        pub_v6
    } else if let Some(ref v) = inst.ipv6 {
        vec![v.clone()]
    } else {
        Vec::new()
    };
    let ipv6_prefixes = parse_ipv6_list(inst.ipv6_prefixes.as_deref());
    let public_ip = if ipv6_only {
        None
    } else if nat {
        (!rel.node.public_ip.is_empty()).then_some(rel.node.public_ip.as_str())
    } else {
        rel.ip_address
    };
    let ssh_port = if nat && !ipv6_only {
        inst.ssh_port
    } else {
        Some(22)
    };
    let port_range = if nat && !ipv6_only {
        Some(json!({ "start": rel.node.port_range_start, "end": rel.node.port_range_end }))
    } else {
        None
    };
    let renew = renewal_price(
        inst.price,
        inst.night_renew_price,
        rel.coupon.map(|(_, _, ty, val, max)| (ty, val, max)),
    );
    let period_start = traffic_cycle_start(inst.traffic_reset_at, inst.created_at);

    json!({
        "id": inst.id,
        "vmid": inst.vmid,
        "name": inst.name,
        "hostname": inst.hostname,
        "type": inst.r#type,
        "status": inst.status,
        "suspendReason": inst.suspend_reason,
        "suspendNote": inst.suspend_note,
        "region": rel.node.region,
        "country": rel.node.country,
        "plan": rel.plan.map(|(id, name)| json!({ "id": id, "name": name })),
        "image": rel.image.map(|(id, name, family)| json!({ "id": id, "name": name, "family": family })),
        "cpu": inst.cpu,
        "cpuAllowance": inst.cpu_allowance,
        "cpuPriority": inst.cpu_priority,
        "processLimit": inst.process_limit,
        "memory": inst.memory,
        "swap": inst.swap,
        "swapEnabled": inst.swap_enabled,
        "disk": inst.disk,
        "diskRead": inst.disk_read,
        "diskWrite": inst.disk_write,
        "diskReadIops": inst.disk_read_iops,
        "diskWriteIops": inst.disk_write_iops,
        "resourceProtection": inst.resource_protection,
        "protectionState": inst.protection_state,
        "protectionRuntime": inst.protection_runtime,
        "bandwidthIn": inst.bandwidth_in,
        "bandwidthOut": inst.bandwidth_out,
        "traffic": inst.traffic,
        "trafficMode": inst.traffic_mode,
        "overLimitAction": inst.over_limit_action,
        "throttleRate": inst.throttle_rate,
        "trafficResetPrice": inst.traffic_reset_price.map(money_str),
        "portLimit": inst.port_limit,
        "siteLimit": inst.site_limit,
        "snapshotLimit": inst.snapshot_limit,
        "publicIp": public_ip,
        "hostAnnouncement": if rel.node.announcement.is_empty() { Value::Null } else { json!(rel.node.announcement) },
        "privateIp": inst.private_ip,
        "ipv6": primary_v6,
        "ipv6List": ipv6_list,
        "ipv6Prefixes": ipv6_prefixes,
        "ipv6Only": ipv6_only,
        "sshPort": ssh_port,
        "portRange": port_range,
        "trafficIn": inst.traffic_in,
        "trafficOut": inst.traffic_out,
        "trafficUsed": traffic_used_bytes(inst.traffic_in, inst.traffic_out, &inst.traffic_mode),
        "trafficThrottled": inst.traffic_throttled,
        "trafficPeriodStart": iso(period_start),
        "trafficResetAt": iso(inst.traffic_reset_at),
        "billingCycle": inst.billing_cycle,
        "price": money_str(inst.price),
        "renewPrice": money_str(renew),
        "nightRenewPrice": inst.night_renew_price.map(money_str),
        "renewCoupon": rel.coupon.map(|(code, name, _, _, _)| json!({ "code": code, "name": name })),
        "vpc": rel.vpc.and_then(|(id, name)| inst.vpc_ip.as_ref().map(|ip| json!({ "id": id, "name": name, "ip": ip }))),
        "marketListing": rel.market_listing.map(|(id, price)| json!({ "id": id, "price": money_str(price) })),
        "expiresAt": iso(inst.expires_at),
        "autoRenew": inst.auto_renew,
        "createdAt": iso(inst.created_at),
        "activeTask": rel.active_task.map(|t| to_task(t, None, None)),
        "counts": {
            "portMappings": rel.port_mappings_count,
            "sites": rel.sites_count,
            "snapshots": rel.snapshots_count,
            "volumes": rel.volumes_count,
        },
    })
}

pub fn to_admin_instance(inst: &InstanceRow, rel: &InstanceRelations<'_>) -> Value {
    let mut v = to_instance(inst, rel);
    if let Some(obj) = v.as_object_mut() {
        obj.insert("node".into(), json!({ "id": rel.node.id, "name": rel.node.name }));
        if let Some((id, username, email)) = rel.user {
            obj.insert("user".into(), json!({ "id": id, "username": username, "email": email }));
        }
        obj.insert("remark".into(), json!(inst.remark));
        obj.insert("lastError".into(), json!(inst.last_error));
    }
    v
}

pub fn to_port_mapping(m: &PortMappingRow) -> Value {
    json!({
        "id": m.id,
        "protocol": m.protocol,
        "publicPort": m.public_port,
        "privatePort": m.private_port,
        "description": m.description,
        "system": m.system,
        "createdAt": iso(m.created_at),
    })
}

pub fn to_site(s: &SiteBindingRow) -> Value {
    json!({
        "id": s.id,
        "domain": s.domain,
        "targetPort": s.target_port,
        "https": s.https,
        "status": s.status,
        "lastError": s.last_error,
        "createdAt": iso(s.created_at),
    })
}

pub fn to_snapshot(s: &SnapshotRow) -> Value {
    json!({
        "id": s.id,
        "name": s.name,
        "description": s.description,
        "createdAt": iso(s.created_at),
    })
}

pub fn discount_source(
    discount: Decimal,
    source: Option<&str>,
    coupon_code: Option<&str>,
) -> Option<&'static str> {
    if discount <= Decimal::ZERO {
        return None;
    }
    match source {
        Some("NIGHT_MARKET") => Some("NIGHT_MARKET"),
        Some("COUPON") => Some("COUPON"),
        _ => Some(if coupon_code.is_some() { "COUPON" } else { "OTHER" }),
    }
}

pub fn to_order(
    o: &OrderRow,
    user: Option<(i32, &str)>,
    instance: Option<(&str, &str)>,
    plan: Option<(&str, &str)>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(o.id));
    obj.insert("no".into(), json!(o.no));
    obj.insert("type".into(), json!(o.r#type));
    obj.insert("cycle".into(), json!(o.cycle));
    obj.insert("amount".into(), json!(money_str(o.amount)));
    obj.insert("discount".into(), json!(money_str(o.discount)));
    obj.insert(
        "discountSource".into(),
        json!(discount_source(
            o.discount,
            o.discount_source.as_deref(),
            o.coupon_code.as_deref()
        )),
    );
    obj.insert("couponCode".into(), json!(o.coupon_code));
    obj.insert("status".into(), json!(o.status));
    obj.insert("description".into(), json!(o.description));
    obj.insert("createdAt".into(), json!(iso(o.created_at)));
    obj.insert("instanceId".into(), json!(o.instance_id));
    obj.insert(
        "instance".into(),
        json!(instance.map(|(h, ty)| json!({ "hostname": h, "type": ty }))),
    );
    obj.insert(
        "plan".into(),
        json!(plan.map(|(name, product)| json!({ "name": name, "product": product }))),
    );
    if let Some((uid, uname)) = user {
        obj.insert("user".into(), json!({ "id": uid, "username": uname }));
    }
    Value::Object(obj)
}

pub fn to_invoice(
    i: &InvoiceRow,
    instance: Option<(&str, &str, Option<&str>)>,
    plan: Option<(&str, &str)>,
    user: Option<(i32, &str, &str, Option<Decimal>)>,
) -> Value {
    let p = i.payload.as_object();
    let coupon_code = p
        .and_then(|o| o.get("appliedCouponCode").or_else(|| o.get("couponCode")))
        .and_then(|v| v.as_str());
    let periods = if i.r#type == "RENEW" {
        p.and_then(|o| o.get("periods"))
            .and_then(|v| v.as_i64())
            .filter(|&n| n > 0)
    } else {
        None
    };
    let raw_cycle = p
        .and_then(|o| o.get("purchaseConfig"))
        .and_then(|pc| pc.get("cycle"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            p.and_then(|o| o.get("cycle"))
                .and_then(|v| v.as_str())
                .filter(|c| BILLING_CYCLES.contains(c))
        })
        .or_else(|| instance.and_then(|(_, _, bc)| bc));
    let order_no = p
        .and_then(|o| o.get("orderNo"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let night_market = p.and_then(|o| o.get("nightMarket"));
    let ds = i
        .discount_source
        .as_deref()
        .or_else(|| p.and_then(|o| o.get("discountSource")).and_then(|v| v.as_str()))
        .or_else(|| if night_market.is_some() { Some("NIGHT_MARKET") } else { None });

    let mut obj = Map::new();
    obj.insert("id".into(), json!(i.id));
    obj.insert("no".into(), json!(i.no));
    obj.insert("type".into(), json!(i.r#type));
    obj.insert("status".into(), json!(i.status));
    obj.insert("amount".into(), json!(money_str(i.amount)));
    obj.insert("discount".into(), json!(money_str(i.discount)));
    obj.insert(
        "discountSource".into(),
        json!(discount_source(i.discount, ds, coupon_code)),
    );
    obj.insert("couponCode".into(), json!(coupon_code));
    obj.insert("description".into(), json!(i.description));
    obj.insert("instanceId".into(), json!(i.instance_id));
    obj.insert(
        "instance".into(),
        json!(instance.map(|(h, ty, _)| json!({ "hostname": h, "type": ty }))),
    );
    obj.insert(
        "plan".into(),
        json!(plan.map(|(name, prod)| json!({ "name": name, "product": prod }))),
    );
    obj.insert("periods".into(), json!(periods));
    obj.insert(
        "cycle".into(),
        if i.r#type == "TRAFFIC_RESET" {
            Value::Null
        } else {
            json!(raw_cycle)
        },
    );
    obj.insert("orderNo".into(), json!(order_no));
    obj.insert(
        "purchaseConfig".into(),
        if i.r#type == "PURCHASE" {
            p.and_then(|o| o.get("purchaseConfig")).cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    obj.insert("nightMarket".into(), night_market.cloned().unwrap_or(Value::Null));
    if let Some((uid, uname, uemail, ubal)) = user {
        let mut uo = Map::new();
        uo.insert("id".into(), json!(uid));
        uo.insert("username".into(), json!(uname));
        uo.insert("email".into(), json!(uemail));
        if let Some(b) = ubal {
            uo.insert("balance".into(), json!(money_str(b)));
        }
        obj.insert("user".into(), Value::Object(uo));
    }
    obj.insert("expiresAt".into(), json!(opt_iso(i.expires_at)));
    obj.insert("paidAt".into(), json!(opt_iso(i.paid_at)));
    obj.insert("createdAt".into(), json!(iso(i.created_at)));
    obj.insert("updatedAt".into(), json!(iso(i.updated_at)));
    Value::Object(obj)
}

pub fn to_balance_log(l: &BalanceLogRow, user: Option<(i32, &str)>) -> Value {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"(?i)\s*[，,]\s*(?:订单|訂單|单号|單號|order|ref)\s+([0-9A-Za-z_-]{6,})$").unwrap()
    });
    let (desc, ref_no) = match l.description.as_deref() {
        Some(d) => match re.captures(d) {
            Some(caps) => {
                let m = caps.get(0).unwrap();
                (Some(d[..m.start()].to_string()), Some(caps[1].to_string()))
            }
            None => (Some(d.to_string()), None),
        },
        None => (None, None),
    };
    let mut obj = Map::new();
    obj.insert("id".into(), json!(l.id));
    obj.insert("type".into(), json!(l.r#type));
    obj.insert("amount".into(), json!(money_str(l.amount)));
    obj.insert("balanceAfter".into(), json!(money_str(l.balance_after)));
    obj.insert("description".into(), json!(desc));
    obj.insert("ref".into(), json!(ref_no));
    obj.insert("createdAt".into(), json!(iso(l.created_at)));
    if let Some((uid, uname)) = user {
        obj.insert("user".into(), json!({ "id": uid, "username": uname }));
    }
    Value::Object(obj)
}

pub fn to_redeem_code(c: &RedeemCodeRow, used_by: Option<(i32, &str)>) -> Value {
    json!({
        "id": c.id,
        "code": c.code,
        "amount": money_str(c.amount),
        "maxUses": c.max_uses,
        "usedCount": c.used_count,
        "usedBy": used_by.map(|(id, username)| json!({ "id": id, "username": username })),
        "usedAt": opt_iso(c.used_at),
        "expiresAt": opt_iso(c.expires_at),
        "remark": c.remark,
        "createdAt": iso(c.created_at),
    })
}

pub fn to_announcement(a: &AnnouncementRow) -> Value {
    json!({
        "id": a.id,
        "title": a.title,
        "content": a.content,
        "pinned": a.pinned,
        "published": a.published,
        "level": a.level,
        "expiresAt": opt_iso(a.expires_at),
        "createdAt": iso(a.created_at),
        "updatedAt": iso(a.updated_at),
    })
}

pub fn to_admin_user(u: &UserRow, instance_count: i64, oauth: Vec<Value>) -> Value {
    json!({
        "emailVerifiedAt": opt_iso(u.email_verified_at),
        "id": u.id,
        "email": u.email,
        "username": u.username,
        "name": u.name,
        "avatar": to_avatar(&u.email, &u.avatar_style, u.avatar_variant),
        "oauth": oauth,
        "role": u.role,
        "status": u.status,
        "balance": money_str(u.balance),
        "remark": u.remark,
        "instanceCount": instance_count,
        "lastLoginAt": opt_iso(u.last_login_at),
        "lastLoginIp": u.last_login_ip,
        "createdAt": iso(u.created_at),
        "twoFactorEnabled": u.totp_enabled_at.is_some(),
    })
}

pub fn to_node(
    n: &NodeRow,
    instance_count: i64,
    ip_total: i64,
    ip_used: i64,
    site_count: i64,
) -> Value {
    json!({
        "id": n.id,
        "name": n.name,
        "region": n.region,
        "country": n.country,
        "description": n.description,
        "networkMode": n.network_mode,
        "address": endpoint_address(&n.endpoint),
        "endpoint": n.endpoint,
        "serverFingerprint": n.server_fingerprint,
        "pveNode": n.pve_node,
        "pveTokenId": n.pve_token_id,
        "hasPveToken": n.pve_token_secret_enc.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "storagePool": n.storage_pool,
        "templateStorage": n.template_storage,
        "publicIp": n.public_ip,
        "publicIpv6": n.public_ipv6,
        "natNetwork": n.nat_network,
        "natCidr": n.nat_cidr,
        "natListenAddress": n.nat_listen_address,
        "natListenAddressV6": n.nat_listen_address_v6,
        "ipv6Subnet": n.ipv6_subnet,
        "ipv6Parent": n.ipv6_parent,
        "ipv6PrefixLength": n.ipv6_prefix_length,
        "portRangeStart": n.port_range_start,
        "portRangeEnd": n.port_range_end,
        "publicNicMode": n.public_nic_mode,
        "publicNicParent": n.public_nic_parent,
        "dnsServers": n.dns_servers,
        "apiPort": n.api_port,
        "storageDriver": n.storage_driver,
        "storageSource": n.storage_source,
        "storageSize": n.storage_size,
        "natCidrInstall": n.nat_cidr_install,
        "installTokenExpires": opt_iso(n.install_token_expires),
        "installedAt": opt_iso(n.installed_at),
        "pveVersion": n.pve_version,
        "arch": n.arch,
        "caddyStatus": n.caddy_status,
        "caddyAdminPort": n.caddy_admin_port,
        "caddyError": n.caddy_error,
        "caddyVersion": n.caddy_version,
        "trafficLimit": n.traffic_limit,
        "trafficResetDay": n.traffic_reset_day,
        "trafficMode": n.traffic_mode,
        "maxInstances": n.max_instances,
        "pingEnabled": n.ping_enabled,
        "installAgent": n.install_agent,
        "installFirewall": n.install_firewall,
        "enableFirewallRules": n.enable_firewall_rules,
        "announcement": n.announcement,
        "egressEnabled": n.egress_enabled,
        "requireRealName": n.require_real_name,
        "imageIds": node_image_ids(n.image_ids.as_ref()),
        "enabled": n.enabled,
        "status": n.status,
        "protectionMode": n.protection_mode,
        "protectionHandover": n.protection_handover,
        "protectionGeneration": n.protection_generation,
        "protectionRuleVersion": n.protection_rule_version,
        "protectionSyncedVersion": n.protection_synced_version,
        "protectionSyncedAt": opt_iso(n.protection_synced_at),
        "protectionReportedAt": opt_iso(n.protection_reported_at),
        "protectionError": n.protection_error,
        "lastCheckedAt": opt_iso(n.last_checked_at),
        "lastError": n.last_error,
        "sortOrder": n.sort_order,
        "createdAt": iso(n.created_at),
        "instanceCount": instance_count,
        "ipStats": { "total": ip_total, "used": ip_used },
        "siteCount": site_count,
    })
}

pub fn to_proxy_site(p: &ProxySiteRow, node_name: &str) -> Value {
    json!({
        "id": p.id,
        "node": { "id": p.node_id, "name": node_name },
        "domain": p.domain,
        "upstream": p.upstream,
        "https": p.https,
        "remark": p.remark,
        "status": p.status,
        "lastError": p.last_error,
        "createdAt": iso(p.created_at),
    })
}

pub fn to_payment(
    p: &PaymentRow,
    method_name: &str,
    channel_name: Option<&str>,
    user: Option<(i32, &str)>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(p.id));
    obj.insert("no".into(), json!(p.no));
    obj.insert("gateway".into(), json!(p.gateway));
    obj.insert("channel".into(), json!(p.channel));
    obj.insert("methodName".into(), json!(method_name));
    obj.insert("channelName".into(), json!(channel_name));
    obj.insert("amount".into(), json!(money_str(p.amount)));
    obj.insert("fee".into(), json!(money_str(p.fee)));
    obj.insert("payAmount".into(), json!(money_str(p.pay_amount)));
    obj.insert("currency".into(), json!(p.currency));
    obj.insert("status".into(), json!(p.status));
    if user.is_some() {
        if let Some(ref ext) = p.external_id {
            if !ext.is_empty() {
                obj.insert("externalId".into(), json!(ext));
            }
        }
    }
    obj.insert("paidAt".into(), json!(opt_iso(p.paid_at)));
    obj.insert("createdAt".into(), json!(iso(p.created_at)));
    if let Some((uid, uname)) = user {
        obj.insert("user".into(), json!({ "id": uid, "username": uname }));
    }
    Value::Object(obj)
}

pub fn to_ip_address(
    ip: &IpAddressRow,
    instance: Option<(i32, &str, &str)>,
) -> Value {
    json!({
        "id": ip.id,
        "nodeId": ip.node_id,
        "address": ip.address,
        "prefix": ip.prefix,
        "gateway": ip.gateway,
        "disabled": ip.disabled,
        "remark": ip.remark,
        "instance": instance.map(|(id, name, hostname)| json!({ "id": id, "name": name, "hostname": hostname })),
        "createdAt": iso(ip.created_at),
    })
}

pub fn to_activity(
    id: i32,
    action: &str,
    detail: Option<&str>,
    ip: Option<&str>,
    created_at: DateTime<Utc>,
    user: Option<(i32, &str)>,
) -> Value {
    json!({
        "id": id,
        "action": action,
        "detail": detail,
        "ip": ip,
        "createdAt": iso(created_at),
        "user": user.map(|(uid, uname)| json!({ "id": uid, "username": uname })),
    })
}

pub fn to_coupon(c: &CouponRow, total_discount: Option<Decimal>) -> Value {
    let id_list = |v: Option<&Value>| -> Option<Vec<i32>> {
        let arr = v?.as_array()?;
        Some(arr.iter().filter_map(|x| x.as_i64().map(|n| n as i32)).collect())
    };
    let cycle_list = |v: Option<&Value>| -> Option<Vec<String>> {
        let arr = v?.as_array()?;
        Some(
            arr.iter()
                .filter_map(|x| x.as_str())
                .filter(|s| BILLING_CYCLES.contains(s))
                .map(ToString::to_string)
                .collect(),
        )
    };
    json!({
        "id": c.id,
        "code": c.code,
        "name": c.name,
        "type": if c.r#type == "AMOUNT" { "AMOUNT" } else { "PERCENT" },
        "value": money_str(c.value),
        "scope": if matches!(c.scope.as_str(), "RENEW" | "ALL") { c.scope.as_str() } else { "NEW" },
        "productIds": id_list(c.product_ids.as_ref()),
        "planIds": id_list(c.plan_ids.as_ref()),
        "cycles": cycle_list(c.cycles.as_ref()),
        "minAmount": c.min_amount.map(money_str),
        "maxDiscount": c.max_discount.map(money_str),
        "maxUses": c.max_uses,
        "perUser": c.per_user,
        "mode": if c.mode == "RECURRING" { "RECURRING" } else { "ONCE" },
        "newUserOnly": c.new_user_only,
        "usedCount": c.used_count,
        "totalDiscount": opt_money_str(total_discount),
        "startsAt": opt_iso(c.starts_at),
        "expiresAt": opt_iso(c.expires_at),
        "enabled": c.enabled,
        "remark": c.remark,
        "createdAt": iso(c.created_at),
    })
}

pub fn to_passkey(p: &PasskeyRow) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "deviceType": if p.device_type == "multiDevice" { "multiDevice" } else { "singleDevice" },
        "backedUp": p.backed_up,
        "createdAt": iso(p.created_at),
        "lastUsedAt": opt_iso(p.last_used_at),
    })
}

pub fn map_users_by_id(users: &[UserRow]) -> HashMap<i32, &UserRow> {
    users.iter().map(|u| (u.id, u)).collect()
}
