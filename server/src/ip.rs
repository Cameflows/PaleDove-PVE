use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr};

use rand::rngs::OsRng;
use rand::Rng;

use crate::i18n::t_vars;

pub fn is_ipv4(ip: &str) -> bool {
    let parts: Vec<&str> = ip.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.bytes().all(|b| b.is_ascii_digit())
                && (*p == "0" || !p.starts_with('0'))
                && p.parse::<u16>().map(|n| n <= 255).unwrap_or(false)
        })
}

pub fn is_ipv6(ip: &str) -> bool {
    ip.parse::<Ipv6Addr>().is_ok()
}

pub fn ip_to_u32(ip: &str) -> anyhow::Result<u32> {
    if !is_ipv4(ip) {
        anyhow::bail!("{}", t_vars("ip.invalid", &[("ip", ip)]));
    }
    let addr: Ipv4Addr = ip.parse()?;
    Ok(u32::from(addr))
}

pub fn u32_to_ip(n: u32) -> String {
    Ipv4Addr::from(n).to_string()
}

#[derive(Debug, Clone)]
pub struct Cidr {
    pub address: String,
    pub prefix: u8,
    pub network: u32,
    pub broadcast: u32,
}

pub fn parse_cidr(cidr: &str) -> anyhow::Result<Cidr> {
    let trimmed = cidr.trim();
    let (address, prefix) = match trimmed.split_once('/') {
        Some((a, p)) => {
            let p_num = p
                .parse::<u8>()
                .map_err(|_| anyhow::anyhow!("{}", t_vars("ip.invalidPrefix", &[("value", cidr)])))?;
            if p_num > 32 {
                anyhow::bail!("{}", t_vars("ip.invalidPrefix", &[("value", cidr)]));
            }
            (a, p_num)
        }
        None => (trimmed, 32),
    };
    let ip = ip_to_u32(address)?;
    let mask = if prefix == 0 {
        0u32
    } else {
        !0u32 << (32 - prefix)
    };
    let network = ip & mask;
    let broadcast = network | !mask;
    Ok(Cidr {
        address: address.to_string(),
        prefix,
        network,
        broadcast,
    })
}

pub fn cidr_contains(cidr: &str, ip: &str) -> anyhow::Result<bool> {
    let c = parse_cidr(cidr)?;
    let n = ip_to_u32(ip)?;
    Ok(n >= c.network && n <= c.broadcast)
}

pub fn expand_ip_input(input: &str, max: usize) -> anyhow::Result<Vec<String>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut push_range = |start: u32, end: u32, label: &str| -> anyhow::Result<()> {
        if end < start {
            anyhow::bail!("{}", t_vars("ip.invalidRange", &[("value", label)]));
        }
        let count = (end - start) as usize + 1;
        if result.len() + count > max {
            let max_s = max.to_string();
            anyhow::bail!("{}", t_vars("ip.tooMany", &[("max", &max_s)]));
        }
        for n in start..=end {
            let ip = u32_to_ip(n);
            if seen.insert(ip.clone()) {
                result.push(ip);
            }
        }
        Ok(())
    };

    for raw in input.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        if item.contains('/') {
            let c = parse_cidr(item)?;
            let usable = c.prefix < 31;
            let s = if usable { c.network + 1 } else { c.network };
            let e = if usable { c.broadcast - 1 } else { c.broadcast };
            push_range(s, e, item)?;
        } else if let Some((a, b)) = item.split_once('-') {
            let start = ip_to_u32(a)?;
            let end = if b.contains('.') {
                ip_to_u32(b)?
            } else {
                let prefix3: Vec<&str> = a.split('.').take(3).collect();
                ip_to_u32(&format!("{}.{b}", prefix3.join(".")))?
            };
            push_range(start, end, item)?;
        } else {
            let n = ip_to_u32(item)?;
            push_range(n, n, item)?;
        }
    }
    Ok(result)
}

pub fn allocate_from_cidr(cidr: &str, used: &HashSet<String>, reserve_head: u32) -> anyhow::Result<Option<String>> {
    let c = parse_cidr(cidr)?;
    let gateway = ip_to_u32(&c.address)?;
    let min_ip = c.network.saturating_add(reserve_head);
    if c.broadcast <= min_ip + 1 {
        return Ok(None);
    }
    for n in (min_ip + 1..c.broadcast).rev() {
        if n == gateway {
            continue;
        }
        let ip = u32_to_ip(n);
        if !used.contains(&ip) {
            return Ok(Some(ip));
        }
    }
    Ok(None)
}

// ───────── IPv6 ─────────

#[derive(Debug, Clone, Copy)]
pub struct Ipv6Cidr {
    pub network: u128,
    pub prefix: u8,
}

pub fn ipv6_to_u128(ip: &str) -> anyhow::Result<u128> {
    if ip.contains('.') {
        anyhow::bail!("{}", t_vars("ip.badIpv6", &[("ip", ip)]));
    }
    let addr: Ipv6Addr = ip
        .parse()
        .map_err(|_| anyhow::anyhow!("{}", t_vars("ip.badIpv6", &[("ip", ip)])))?;
    Ok(u128::from(addr))
}

pub fn u128_to_ipv6(n: u128) -> String {
    Ipv6Addr::from(n).to_string()
}

pub fn parse_ipv6_cidr(cidr: &str) -> anyhow::Result<Ipv6Cidr> {
    let trimmed = cidr.trim();
    let (addr_part, prefix_part) = trimmed
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("{}", t_vars("ip.badIpv6Cidr", &[("cidr", cidr)])))?;
    let prefix: u8 = prefix_part
        .parse()
        .map_err(|_| anyhow::anyhow!("{}", t_vars("ip.badIpv6Cidr", &[("cidr", cidr)])))?;
    if !(1..=128).contains(&prefix) {
        anyhow::bail!("{}", t_vars("ip.badIpv6Cidr", &[("cidr", cidr)]));
    }
    let ip = ipv6_to_u128(addr_part)?;
    let mask = if prefix == 128 {
        u128::MAX
    } else {
        !0u128 << (128 - prefix)
    };
    Ok(Ipv6Cidr {
        network: ip & mask,
        prefix,
    })
}

pub fn format_ipv6_cidr(c: Ipv6Cidr) -> String {
    format!("{}/{}", u128_to_ipv6(c.network), c.prefix)
}

pub fn allocate_ipv6(cidr: &str, used: &HashSet<String>) -> anyhow::Result<Option<String>> {
    let c = parse_ipv6_cidr(cidr)?;
    let host_bits = 128 - c.prefix;
    if host_bits < 2 {
        return Ok(None);
    }
    let mut rng = OsRng;
    for _ in 0..64 {
        let rand_val: u128 = rng.r#gen();
        let offset = if host_bits == 128 {
            rand_val.max(2)
        } else {
            let size = 1u128 << host_bits;
            (rand_val % (size - 2)) + 2
        };
        let ip = u128_to_ipv6(c.network.wrapping_add(offset));
        if !used.contains(&ip) {
            return Ok(Some(ip));
        }
    }
    Ok(None)
}

pub fn allocate_ipv6_prefix(cidr: &str, prefix: u8, used: &[String]) -> anyhow::Result<Option<String>> {
    let pool = parse_ipv6_cidr(cidr)?;
    if prefix < pool.prefix || prefix > 128 {
        return Ok(None);
    }
    let shift = 128 - prefix;
    let size = 1u128 << shift;
    let pool_size = if pool.prefix == 0 {
        u128::MAX
    } else {
        1u128 << (128 - pool.prefix)
    };
    let end = pool.network.saturating_add(pool_size);

    let mut ranges: Vec<(u128, u128)> = Vec::new();
    for v in used {
        let spec = if v.contains('/') {
            v.clone()
        } else {
            format!("{v}/128")
        };
        if let Ok(parsed) = parse_ipv6_cidr(&spec) {
            let r_size = 1u128 << (128 - parsed.prefix);
            let r_end = parsed.network.saturating_add(r_size);
            if r_end > pool.network && parsed.network < end {
                ranges.push((parsed.network, r_end));
            }
        }
    }
    ranges.sort_by_key(|&(s, _)| s);

    let mut start = pool
        .network
        .saturating_add(if prefix == 128 { 2 } else { size });
    for (r_start, r_end) in ranges {
        if start.saturating_add(size) <= r_start {
            break;
        }
        if start < r_end {
            let rel = r_end.saturating_sub(pool.network);
            let aligned = rel.div_ceil(size).saturating_mul(size);
            start = pool.network.saturating_add(aligned);
        }
    }
    if start.saturating_add(size) <= end {
        Ok(Some(format!("{}/{}", u128_to_ipv6(start), prefix)))
    } else {
        Ok(None)
    }
}
