use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use base64::Engine;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use md5::{Digest as Md5Digest, Md5};
use rand::rngs::OsRng;
use rand::Rng;
use sha1::Sha1;
use sha2::Sha256;

// 密钥派生的盐值沿用项目改名前的取值：改动会导致已加密的数据（支付密钥、实例密码、PVE Token 等）无法解密
const KEY_SALT: &[u8] = b"inculark";
const KEY_INFO: &[u8] = b"secret-encryption";

#[derive(Clone)]
pub struct Crypto {
    enc_key: [u8; 32],
    app_secret: String,
}

impl Crypto {
    pub fn new(app_secret: &str) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(KEY_SALT), app_secret.as_bytes());
        let mut enc_key = [0u8; 32];
        hk.expand(KEY_INFO, &mut enc_key)
            .expect("HKDF expand 32 bytes");
        Self {
            enc_key,
            app_secret: app_secret.to_string(),
        }
    }

    /// AES-256-GCM 加密，与原 Node.js 实现的 `v1:<iv_b64>:<tag_b64>:<ct_b64>` 格式完全一致
    pub fn encrypt(&self, plain: &str) -> anyhow::Result<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.enc_key)
            .map_err(|e| anyhow::anyhow!("cipher init: {e}"))?;
        let mut iv = [0u8; 12];
        OsRng.fill(&mut iv);
        let nonce = Nonce::from_slice(&iv);
        let ct_with_tag = cipher
            .encrypt(nonce, plain.as_bytes())
            .map_err(|e| anyhow::anyhow!("encrypt failed: {e}"))?;
        if ct_with_tag.len() < 16 {
            anyhow::bail!("encrypt output too short");
        }
        let split = ct_with_tag.len() - 16;
        let (ct, tag) = ct_with_tag.split_at(split);
        Ok(format!(
            "v1:{}:{}:{}",
            B64.encode(iv),
            B64.encode(tag),
            B64.encode(ct)
        ))
    }

    pub fn decrypt(&self, payload: &str) -> anyhow::Result<String> {
        let parts: Vec<&str> = payload.split(':').collect();
        if parts.len() != 4 || parts[0] != "v1" || parts[1].is_empty() || parts[2].is_empty() {
            anyhow::bail!("decrypt failed: malformed payload");
        }
        let iv = B64.decode(parts[1])?;
        let tag = B64.decode(parts[2])?;
        let ct = B64.decode(parts[3])?;
        if iv.len() != 12 || tag.len() != 16 {
            anyhow::bail!("decrypt failed: invalid iv/tag length");
        }
        let mut combined = Vec::with_capacity(ct.len() + tag.len());
        combined.extend_from_slice(&ct);
        combined.extend_from_slice(&tag);
        let cipher = Aes256Gcm::new_from_slice(&self.enc_key)
            .map_err(|e| anyhow::anyhow!("cipher init: {e}"))?;
        let plain = cipher
            .decrypt(Nonce::from_slice(&iv), combined.as_slice())
            .map_err(|_| anyhow::anyhow!("decrypt failed: authentication failed"))?;
        Ok(String::from_utf8(plain)?)
    }

    pub fn hmac_app(&self, input: &str) -> String {
        hmac_sha256_hex(self.app_secret.as_bytes(), input.as_bytes())
    }
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("argon2 hash failed: {e}"))?
        .to_string();
    Ok(hash)
}

pub fn verify_password(hashed: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hashed) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn sha256_hex(input: impl AsRef<[u8]>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_ref());
    hex::encode(hasher.finalize())
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC can take key of any size");
    mac.update(data);
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    out
}

pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    hex::encode(hmac_sha256(key, data))
}

pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    OsRng.fill(buf.as_mut_slice());
    buf
}

pub fn md5_hex(input: impl AsRef<[u8]>) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_ref());
    hex::encode(hasher.finalize())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill(buf.as_mut_slice());
    B64URL.encode(buf)
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill(buf.as_mut_slice());
    hex::encode(buf)
}

const LOWER: &[u8] = b"abcdefghijkmnpqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGITS: &[u8] = b"23456789";

pub fn generate_password(length: usize) -> String {
    let len = length.max(8);
    let mut all = Vec::with_capacity(LOWER.len() + UPPER.len() + DIGITS.len());
    all.extend_from_slice(LOWER);
    all.extend_from_slice(UPPER);
    all.extend_from_slice(DIGITS);

    let mut rng = OsRng;
    let mut chars = vec![
        LOWER[rng.gen_range(0..LOWER.len())],
        UPPER[rng.gen_range(0..UPPER.len())],
        DIGITS[rng.gen_range(0..DIGITS.len())],
    ];
    while chars.len() < len {
        chars.push(all[rng.gen_range(0..all.len())]);
    }
    for i in (1..chars.len()).rev() {
        let j = rng.gen_range(0..=i);
        chars.swap(i, j);
    }
    String::from_utf8(chars).unwrap()
}

pub fn random_id(length: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = OsRng;
    let mut out = String::with_capacity(length);
    for _ in 0..length {
        out.push(ALPHABET[rng.gen_range(0..ALPHABET.len())] as char);
    }
    out
}

/// 随机 MAC 地址（使用 Proxmox VE 官方的 bc:24:11 前缀）
pub fn random_mac() -> String {
    let mut b = [0u8; 3];
    OsRng.fill(&mut b);
    format!("bc:24:11:{:02x}:{:02x}:{:02x}", b[0], b[1], b[2])
}

// ───────── TOTP (RFC 6238) ─────────

const BASE32_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
pub const TOTP_PERIOD: u64 = 30;

pub fn base32_encode(data: &[u8]) -> String {
    let mut bits: u32 = 0;
    let mut value: u32 = 0;
    let mut out = String::new();
    for &b in data {
        value = (value << 8) | (b as u32);
        bits += 8;
        while bits >= 5 {
            out.push(BASE32_ALPHABET[((value >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((value << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn base32_decode(s: &str) -> anyhow::Result<Vec<u8>> {
    let clean: String = s
        .trim_end_matches('=')
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let mut bits: u32 = 0;
    let mut value: u32 = 0;
    let mut out = Vec::new();
    for ch in clean.bytes() {
        let idx = BASE32_ALPHABET
            .iter()
            .position(|&c| c == ch)
            .ok_or_else(|| anyhow::anyhow!("invalid base32 character"))?;
        value = (value << 5) | (idx as u32);
        bits += 5;
        if bits >= 8 {
            out.push(((value >> (bits - 8)) & 255) as u8);
            bits -= 8;
        }
    }
    Ok(out)
}

pub fn generate_totp_secret() -> String {
    let mut buf = [0u8; 20];
    OsRng.fill(&mut buf);
    base32_encode(&buf)
}

pub fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    type HmacSha1 = Hmac<Sha1>;
    let mut mac = <HmacSha1 as Mac>::new_from_slice(secret).expect("HMAC-SHA1");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = (h[h.len() - 1] & 0x0f) as usize;
    let code = (((h[off] & 0x7f) as u32) << 24)
        | ((h[off + 1] as u32) << 16)
        | ((h[off + 2] as u32) << 8)
        | (h[off + 3] as u32);
    let modulus = 10u32.pow(digits);
    format!("{:0width$}", code % modulus, width = digits as usize)
}

pub fn totp_step_now() -> i64 {
    (chrono::Utc::now().timestamp() as u64 / TOTP_PERIOD) as i64
}

pub fn verify_totp(secret_base32: &str, code: &str, window: i64) -> Option<i64> {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secret = base32_decode(secret_base32).ok()?;
    let cur = totp_step_now();
    for d in -window..=window {
        let step = cur + d;
        if step >= 0 && hotp(&secret, step as u64, 6) == code {
            return Some(step);
        }
    }
    None
}

pub fn otpauth_url(secret: &str, account: &str, issuer: &str) -> String {
    let label = urlencoding_component(&format!("{issuer}:{account}"));
    let iss = urlencoding_component(issuer);
    format!("otpauth://totp/{label}?secret={secret}&issuer={iss}&algorithm=SHA1&digits=6&period={TOTP_PERIOD}")
}

pub fn generate_recovery_codes(n: usize) -> Vec<String> {
    (0..n)
        .map(|_| {
            let h = random_hex(4);
            format!("{}-{}", &h[0..4], &h[4..8])
        })
        .collect()
}

pub fn urlencoding_component(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_gcm_roundtrip_and_v1_format() {
        let c = Crypto::new("test-secret-key-at-least-16-chars");
        let enc = c.encrypt("hello-proxmox-ve").unwrap();
        assert!(enc.starts_with("v1:"));
        assert_eq!(enc.split(':').count(), 4);
        assert_eq!(c.decrypt(&enc).unwrap(), "hello-proxmox-ve");
    }

    #[test]
    fn argon2_roundtrip() {
        let h = hash_password("Admin@123456").unwrap();
        assert!(verify_password(&h, "Admin@123456"));
        assert!(!verify_password(&h, "wrong"));
    }

    #[test]
    fn totp_roundtrip() {
        let sec = generate_totp_secret();
        let raw = base32_decode(&sec).unwrap();
        let step = totp_step_now();
        let code = hotp(&raw, step as u64, 6);
        assert_eq!(verify_totp(&sec, &code, 1), Some(step));
    }
}
