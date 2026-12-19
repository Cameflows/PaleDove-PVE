use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ciborium::Value as CborValue;
use ed25519_dalek::{Signature as EdSignature, VerifyingKey as EdVerifyingKey};
use p256::ecdsa::{signature::Verifier as _, Signature as P256Signature, VerifyingKey as P256VerifyingKey};
use p256::EncodedPoint;
use rsa::pkcs1v15::{Signature as RsaSignature, VerifyingKey as RsaVerifyingKey};
use rsa::{BigUint, RsaPublicKey};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::crypto::{hmac_sha256, random_bytes};

pub fn user_handle_b64(app_secret: &str, user_id: i32) -> String {
    let mac = hmac_sha256(app_secret.as_bytes(), format!("passkey-user:{user_id}").as_bytes());
    URL_SAFE_NO_PAD.encode(&mac[..16])
}

pub fn generate_challenge() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes(32))
}

pub fn build_registration_options(
    rp_name: &str,
    rp_id: &str,
    user_email: &str,
    user_display_name: &str,
    user_id_b64: &str,
    exclude_credentials: &[(String, Vec<String>)],
) -> (String, Value) {
    let challenge = generate_challenge();
    let exclude: Vec<Value> = exclude_credentials
        .iter()
        .map(|(id, transports)| {
            json!({
                "id": id,
                "type": "public-key",
                "transports": transports,
            })
        })
        .collect();
    let opts = json!({
        "challenge": challenge,
        "rp": { "name": rp_name, "id": rp_id },
        "user": {
            "id": user_id_b64,
            "name": user_email,
            "displayName": user_display_name,
        },
        "pubKeyCredParams": [
            { "alg": -8, "type": "public-key" },
            { "alg": -7, "type": "public-key" },
            { "alg": -257, "type": "public-key" }
        ],
        "timeout": 60000,
        "attestation": "none",
        "excludeCredentials": exclude,
        "authenticatorSelection": {
            "residentKey": "required",
            "requireResidentKey": true,
            "userVerification": "preferred",
        },
        "extensions": { "credProps": true },
    });
    (challenge, opts)
}

pub fn build_authentication_options(rp_id: &str) -> (String, Value) {
    let challenge = generate_challenge();
    let opts = json!({
        "challenge": challenge,
        "timeout": 60000,
        "rpId": rp_id,
        "userVerification": "preferred",
        "allowCredentials": [],
    });
    (challenge, opts)
}

#[derive(Debug, Deserialize)]
struct ClientDataJson {
    r#type: String,
    challenge: String,
    origin: String,
}

#[derive(Debug)]
pub struct VerifiedRegistration {
    pub credential_id: String,
    pub public_key_cose: Vec<u8>,
    pub counter: u32,
    pub device_type: &'static str,
    pub backed_up: bool,
    pub transports: Vec<String>,
}

#[derive(Debug)]
pub struct VerifiedAuthentication {
    pub new_counter: u32,
    pub backed_up: bool,
}

fn decode_b64url(s: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .map_err(|e| format!("invalid base64url: {e}"))
}

fn verify_client_data(
    client_data_bytes: &[u8],
    expected_type: &str,
    expected_challenge: &str,
    expected_origin: &str,
) -> Result<(), String> {
    let cd: ClientDataJson =
        serde_json::from_slice(client_data_bytes).map_err(|e| format!("bad clientDataJSON: {e}"))?;
    if cd.r#type != expected_type {
        return Err(format!("unexpected clientData type: {}", cd.r#type));
    }
    if cd.challenge != expected_challenge {
        return Err("challenge mismatch".into());
    }
    if cd.origin.trim_end_matches('/') != expected_origin.trim_end_matches('/') {
        return Err(format!("origin mismatch: {}", cd.origin));
    }
    Ok(())
}

fn verify_rp_id_and_flags(auth_data: &[u8], expected_rp_id: &str) -> Result<(u8, u32), String> {
    if auth_data.len() < 37 {
        return Err("authenticatorData too short".into());
    }
    let expected_hash = Sha256::digest(expected_rp_id.as_bytes());
    if auth_data[..32] != expected_hash[..] {
        return Err("rpIdHash mismatch".into());
    }
    let flags = auth_data[32];
    // UP (User Present) bit 0 must be set
    if flags & 0x01 == 0 {
        return Err("user present flag not set".into());
    }
    let counter = u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
    Ok((flags, counter))
}

pub fn verify_registration(
    response_json: &Value,
    expected_challenge: &str,
    expected_origin: &str,
    expected_rp_id: &str,
) -> Result<VerifiedRegistration, String> {
    if let Some(ty) = response_json.get("type").and_then(|v| v.as_str()) {
        if ty != "public-key" {
            return Err("invalid credential type".into());
        }
    }
    let resp = response_json
        .get("response")
        .and_then(|v| v.as_object())
        .ok_or("missing response")?;
    let client_data_b64 = resp
        .get("clientDataJSON")
        .and_then(|v| v.as_str())
        .ok_or("missing clientDataJSON")?;
    let att_obj_b64 = resp
        .get("attestationObject")
        .and_then(|v| v.as_str())
        .ok_or("missing attestationObject")?;

    let client_data = decode_b64url(client_data_b64)?;
    verify_client_data(&client_data, "webauthn.create", expected_challenge, expected_origin)?;

    let att_bytes = decode_b64url(att_obj_b64)?;
    let cbor: CborValue =
        ciborium::de::from_reader(att_bytes.as_slice()).map_err(|e| format!("bad attestationObject CBOR: {e}"))?;
    let map = cbor.as_map().ok_or("attestationObject not a CBOR map")?;
    let auth_data = map
        .iter()
        .find_map(|(k, v)| (k.as_text() == Some("authData")).then(|| v.as_bytes()).flatten())
        .ok_or("missing authData")?;

    let (flags, counter) = verify_rp_id_and_flags(auth_data, expected_rp_id)?;
    // AT (Attested credential data) bit 6 must be set
    if flags & 0x40 == 0 {
        return Err("missing attested credential data".into());
    }
    if auth_data.len() < 55 {
        return Err("attested credential data truncated".into());
    }
    // bytes 37..53 = AAGUID (16 bytes), bytes 53..55 = credentialIdLength
    let cred_len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    let cred_end = 55 + cred_len;
    if auth_data.len() < cred_end {
        return Err("credentialId truncated".into());
    }
    let cred_id_bytes = &auth_data[55..cred_end];
    let cred_id = URL_SAFE_NO_PAD.encode(cred_id_bytes);
    if let Some(resp_id) = response_json.get("id").and_then(|v| v.as_str()) {
        if resp_id != cred_id {
            return Err("credential id mismatch".into());
        }
    }

    // Remaining bytes start with COSE_Key (possibly followed by extensions)
    let mut cursor = std::io::Cursor::new(&auth_data[cred_end..]);
    let cose_val: CborValue =
        ciborium::de::from_reader(&mut cursor).map_err(|e| format!("bad COSE key CBOR: {e}"))?;
    let consumed = cursor.position() as usize;
    let public_key_cose = auth_data[cred_end..cred_end + consumed].to_vec();
    // Validate we can parse the COSE public key right now
    parse_cose_key(&cose_val)?;

    let be = (flags & 0x08) != 0; // Backup Eligible
    let bs = (flags & 0x10) != 0; // Backup State
    if bs && !be {
        return Err("invalid backup flags (BS set without BE)".into());
    }
    let transports: Vec<String> = resp
        .get("transports")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();

    Ok(VerifiedRegistration {
        credential_id: cred_id,
        public_key_cose,
        counter,
        device_type: if be { "multiDevice" } else { "singleDevice" },
        backed_up: bs,
        transports,
    })
}

enum CosePublicKey {
    Es256(P256VerifyingKey),
    EdDsa(EdVerifyingKey),
    Rs256(RsaVerifyingKey<Sha256>),
}

fn cbor_get_int<'a>(map: &'a [(CborValue, CborValue)], key: i128) -> Option<&'a CborValue> {
    map.iter().find_map(|(k, v)| {
        let ki: i128 = k.as_integer()?.into();
        (ki == key).then_some(v)
    })
}

fn parse_cose_key(cbor: &CborValue) -> Result<CosePublicKey, String> {
    let map = cbor.as_map().ok_or("COSE key not a map")?;
    let kty: i128 = cbor_get_int(map, 1)
        .and_then(|v| v.as_integer())
        .ok_or("COSE missing kty")?
        .into();
    let alg: i128 = cbor_get_int(map, 3)
        .and_then(|v| v.as_integer())
        .ok_or("COSE missing alg")?
        .into();

    match (kty, alg) {
        // EC2 + ES256 (-7)
        (2, -7) => {
            let crv: i128 = cbor_get_int(map, -1)
                .and_then(|v| v.as_integer())
                .ok_or("ES256 missing crv")?
                .into();
            if crv != 1 {
                return Err(format!("ES256 unsupported curve crv={crv}"));
            }
            let x = cbor_get_int(map, -2)
                .and_then(|v| v.as_bytes())
                .ok_or("ES256 missing x")?;
            let y = cbor_get_int(map, -3)
                .and_then(|v| v.as_bytes())
                .ok_or("ES256 missing y")?;
            if x.len() != 32 || y.len() != 32 {
                return Err("ES256 coordinate length invalid".into());
            }
            let mut uncompressed = Vec::with_capacity(65);
            uncompressed.push(0x04);
            uncompressed.extend_from_slice(x);
            uncompressed.extend_from_slice(y);
            let point = EncodedPoint::from_bytes(&uncompressed)
                .map_err(|e| format!("ES256 point error: {e}"))?;
            let vk = P256VerifyingKey::from_encoded_point(&point)
                .map_err(|e| format!("ES256 key error: {e}"))?;
            Ok(CosePublicKey::Es256(vk))
        }
        // OKP + EdDSA (-8)
        (1, -8) => {
            let crv: i128 = cbor_get_int(map, -1)
                .and_then(|v| v.as_integer())
                .ok_or("EdDSA missing crv")?
                .into();
            if crv != 6 {
                return Err(format!("EdDSA unsupported curve crv={crv}"));
            }
            let x = cbor_get_int(map, -2)
                .and_then(|v| v.as_bytes())
                .ok_or("EdDSA missing x")?;
            let arr: [u8; 32] = x.as_slice().try_into().map_err(|_| "EdDSA key len != 32")?;
            let vk = EdVerifyingKey::from_bytes(&arr)
                .map_err(|e| format!("EdDSA key error: {e}"))?;
            Ok(CosePublicKey::EdDsa(vk))
        }
        // RSA + RS256 (-257)
        (3, -257) => {
            let n = cbor_get_int(map, -1)
                .and_then(|v| v.as_bytes())
                .ok_or("RS256 missing n")?;
            let e = cbor_get_int(map, -2)
                .and_then(|v| v.as_bytes())
                .ok_or("RS256 missing e")?;
            let pk = RsaPublicKey::new(BigUint::from_bytes_be(n), BigUint::from_bytes_be(e))
                .map_err(|e| format!("RS256 key error: {e}"))?;
            Ok(CosePublicKey::Rs256(RsaVerifyingKey::<Sha256>::new(pk)))
        }
        _ => Err(format!("unsupported COSE key kty={kty} alg={alg}")),
    }
}

pub fn verify_authentication(
    response_json: &Value,
    expected_challenge: &str,
    expected_origin: &str,
    expected_rp_id: &str,
    stored_public_key_b64: &str,
    stored_counter: u32,
) -> Result<VerifiedAuthentication, String> {
    if let Some(ty) = response_json.get("type").and_then(|v| v.as_str()) {
        if ty != "public-key" {
            return Err("invalid credential type".into());
        }
    }
    let resp = response_json
        .get("response")
        .and_then(|v| v.as_object())
        .ok_or("missing response")?;
    let client_data_b64 = resp
        .get("clientDataJSON")
        .and_then(|v| v.as_str())
        .ok_or("missing clientDataJSON")?;
    let auth_data_b64 = resp
        .get("authenticatorData")
        .and_then(|v| v.as_str())
        .ok_or("missing authenticatorData")?;
    let sig_b64 = resp
        .get("signature")
        .and_then(|v| v.as_str())
        .ok_or("missing signature")?;

    let client_data = decode_b64url(client_data_b64)?;
    verify_client_data(&client_data, "webauthn.get", expected_challenge, expected_origin)?;

    let auth_data = decode_b64url(auth_data_b64)?;
    let (flags, counter) = verify_rp_id_and_flags(&auth_data, expected_rp_id)?;
    if (flags & 0x10) != 0 && (flags & 0x08) == 0 {
        return Err("invalid backup flags (BS set without BE)".into());
    }
    if (counter > 0 || stored_counter > 0) && counter <= stored_counter {
        return Err("authenticator counter did not advance".into());
    }

    let sig_bytes = decode_b64url(sig_b64)?;
    let pk_bytes = decode_b64url(stored_public_key_b64)?;
    let cose_val: CborValue =
        ciborium::de::from_reader(pk_bytes.as_slice()).map_err(|e| format!("stored COSE key CBOR: {e}"))?;
    let pk = parse_cose_key(&cose_val)?;

    let client_data_hash = Sha256::digest(&client_data);
    let mut signed_data = Vec::with_capacity(auth_data.len() + 32);
    signed_data.extend_from_slice(&auth_data);
    signed_data.extend_from_slice(&client_data_hash);

    match pk {
        CosePublicKey::Es256(vk) => {
            let sig = P256Signature::from_der(&sig_bytes)
                .map_err(|e| format!("invalid ES256 DER signature: {e}"))?;
            vk.verify(&signed_data, &sig)
                .map_err(|_| "ES256 signature verification failed".to_string())?;
        }
        CosePublicKey::EdDsa(vk) => {
            let sig = EdSignature::from_slice(&sig_bytes)
                .map_err(|e| format!("invalid EdDSA signature: {e}"))?;
            vk.verify_strict(&signed_data, &sig)
                .map_err(|_| "EdDSA signature verification failed".to_string())?;
        }
        CosePublicKey::Rs256(vk) => {
            let sig = RsaSignature::try_from(sig_bytes.as_slice())
                .map_err(|e| format!("invalid RS256 signature: {e}"))?;
            vk.verify(&signed_data, &sig)
                .map_err(|_| "RS256 signature verification failed".to_string())?;
        }
    }

    Ok(VerifiedAuthentication {
        new_counter: counter,
        backed_up: (flags & 0x10) != 0,
    })
}
