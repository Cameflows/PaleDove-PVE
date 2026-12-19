use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::DateTime;
use regex::Regex;
use reqwest::redirect::Policy;
use url::Url;

use crate::error::AppError;
use crate::i18n::{t, t_vars};

pub const ICON_MAX_BYTES: usize = 512 * 1024;

pub fn site_icon_url(data: &str, updated_at: &str) -> Option<String> {
    if data.is_empty() {
        return None;
    }
    let ts = DateTime::parse_from_rfc3339(updated_at)
        .map(|d| d.timestamp_millis())
        .unwrap_or(0);
    Some(format!("/api/site/icon?v={ts}"))
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 0
        || a == 10
        || (a == 100 && (64..=127).contains(&b))
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 198 && (18..=19).contains(&b))
        || a >= 224
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_private_v4(v4);
    }
    let segs = ip.segments();
    ip.is_unspecified()
        || ip.is_loopback()
        || (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80
        || (segs[0] & 0xff00) == 0xff00
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

pub async fn assert_public_host(hostname: &str) -> Result<(), AppError> {
    let name = hostname
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if name == "localhost"
        || name.ends_with(".localhost")
        || name.ends_with(".internal")
        || name.ends_with(".local")
    {
        return Err(AppError::bad_request(t("icon.privateHost")));
    }
    if let Ok(ip) = name.parse::<IpAddr>() {
        if is_private_ip(ip) {
            return Err(AppError::bad_request(t("icon.privateHost")));
        }
        return Ok(());
    }
    let addrs = tokio::net::lookup_host((name.as_str(), 80))
        .await
        .map_err(|e| AppError::bad_request(t_vars("icon.downloadFailed", &[("message", &e.to_string())])))?;
    for sock in addrs {
        if is_private_ip(sock.ip()) {
            return Err(AppError::bad_request(t("icon.privateHost")));
        }
    }
    Ok(())
}

pub fn sniff_image(buf: &[u8]) -> Option<&'static str> {
    if buf.len() >= 8 && buf[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("image/png");
    }
    if buf.len() >= 3 && buf[0] == 0xff && buf[1] == 0xd8 && buf[2] == 0xff {
        return Some("image/jpeg");
    }
    if buf.len() >= 6 && (&buf[..6] == b"GIF87a" || &buf[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if buf.len() >= 12 && &buf[..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if buf.len() >= 4 && buf[..4] == [0, 0, 1, 0] {
        return Some("image/x-icon");
    }
    let head = String::from_utf8_lossy(&buf[..buf.len().min(2048)]);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    static SVG_RE: OnceLock<Regex> = OnceLock::new();
    let re = SVG_RE.get_or_init(|| {
        Regex::new(r"(?is)^(?:<\?xml[^>]*>\s*)?(?:<!--.*?-->\s*)*(?:<!DOCTYPE[^>]*>\s*)?<svg[\s>]")
            .unwrap()
    });
    if re.is_match(head) {
        return Some("image/svg+xml");
    }
    None
}

pub struct DecodedIcon {
    pub mime: String,
    pub data: String,
    pub source: String,
}

pub async fn download_icon(raw: &str, max_bytes: usize) -> Result<DecodedIcon, AppError> {
    let mut url = Url::parse(raw.trim()).map_err(|_| AppError::bad_request(t("icon.badUrl")))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(AppError::bad_request(t("icon.httpOnly")));
    }
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(AppError::internal)?;

    let mut res_opt = None;
    for _ in 0..4 {
        if url.scheme() != "https" && url.scheme() != "http" {
            return Err(AppError::bad_request(t("icon.privateHost")));
        }
        let host = url
            .host_str()
            .ok_or_else(|| AppError::bad_request(t("icon.badUrl")))?;
        assert_public_host(host).await?;
        let res = client
            .get(url.as_str())
            .header("accept", "image/*")
            .send()
            .await
            .map_err(|e| {
                AppError::bad_request(t_vars("icon.downloadFailed", &[("message", &e.to_string())]))
            })?;
        let status = res.status().as_u16();
        let loc = res
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        if (300..400).contains(&status) {
            if let Some(l) = loc {
                url = url
                    .join(&l)
                    .map_err(|_| AppError::bad_request(t("icon.badUrl")))?;
                continue;
            }
        }
        res_opt = Some(res);
        break;
    }
    let mut res = res_opt.ok_or_else(|| AppError::bad_request(t("icon.tooManyRedirects")))?;
    if !res.status().is_success() {
        return Err(AppError::bad_request(t_vars(
            "icon.downloadFailed",
            &[("message", &format!("HTTP {}", res.status().as_u16()))],
        )));
    }
    if res.content_length().is_some_and(|n| n as usize > max_bytes) {
        return Err(AppError::bad_request(t_vars(
            "icon.tooLarge",
            &[("kb", &(max_bytes / 1024).to_string())],
        )));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| AppError::bad_request(t_vars("icon.downloadFailed", &[("message", &e.to_string())])))?
    {
        if buf.len() + chunk.len() > max_bytes {
            return Err(AppError::bad_request(t_vars(
                "icon.tooLarge",
                &[("kb", &(max_bytes / 1024).to_string())],
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    let mime = sniff_image(&buf).ok_or_else(|| AppError::bad_request(t("icon.notImage")))?;
    Ok(DecodedIcon {
        mime: mime.to_string(),
        data: B64.encode(&buf),
        source: url.to_string(),
    })
}

pub fn decode_icon(base64_in: &str, max_bytes: usize) -> Result<DecodedIcon, AppError> {
    let cleaned = match base64_in.strip_prefix("data:") {
        Some(rest) => rest.split_once(',').map(|(_, b)| b).unwrap_or(base64_in),
        None => base64_in,
    };
    let buf = B64
        .decode(cleaned.trim())
        .map_err(|_| AppError::bad_request(t("icon.notImage")))?;
    if buf.is_empty() {
        return Err(AppError::bad_request(t("icon.empty")));
    }
    if buf.len() > max_bytes {
        return Err(AppError::bad_request(t_vars(
            "icon.tooLarge",
            &[("kb", &(max_bytes / 1024).to_string())],
        )));
    }
    let mime = sniff_image(&buf).ok_or_else(|| AppError::bad_request(t("icon.notImage")))?;
    Ok(DecodedIcon {
        mime: mime.to_string(),
        data: B64.encode(&buf),
        source: String::new(),
    })
}
