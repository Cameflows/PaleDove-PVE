use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Serialize;
use tokio::sync::RwLock;
use x509_parser::oid_registry::Oid;
use x509_parser::prelude::*;

use crate::crypto::sha256_hex;
use crate::error::AppError;
use crate::i18n::{t, t_vars};

const OID_CLIENT_AUTH: &str = "1.3.6.1.5.5.7.3.2";

#[derive(Debug, Clone)]
pub struct ClientCertificate {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub fingerprint: String,
    pub subject: String,
    pub valid_from: DateTime<Utc>,
    pub valid_to: DateTime<Utc>,
    pub key_algorithm: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelCertificateDto {
    pub certificate: String,
    pub fingerprint: String,
    pub subject: String,
    pub valid_from: String,
    pub valid_to: String,
    pub key_algorithm: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelCertificateStatusDto {
    pub certificate_path: String,
    pub private_key_path: String,
    pub certificate: Option<PanelCertificateDto>,
    pub error: Option<String>,
}

impl ClientCertificate {
    pub fn to_dto(&self) -> PanelCertificateDto {
        PanelCertificateDto {
            certificate: self.cert_pem.clone(),
            fingerprint: self.fingerprint.clone(),
            subject: self.subject.clone(),
            valid_from: self.valid_from.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            valid_to: self.valid_to.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            key_algorithm: self.key_algorithm.clone(),
        }
    }
}

#[derive(Clone)]
pub struct PanelCertStore {
    cert_dir: PathBuf,
    cached: Arc<RwLock<Option<(String, String, ClientCertificate)>>>,
}

impl PanelCertStore {
    pub fn new(cert_dir: PathBuf) -> Self {
        Self {
            cert_dir,
            cached: Arc::new(RwLock::new(None)),
        }
    }

    pub fn paths(&self) -> (PathBuf, PathBuf) {
        (self.cert_dir.join("client.crt"), self.cert_dir.join("client.key"))
    }

    pub async fn status(&self) -> PanelCertificateStatusDto {
        let (cert_path, key_path) = self.paths();
        match self.get().await {
            Ok(cert) => PanelCertificateStatusDto {
                certificate_path: cert_path.display().to_string(),
                private_key_path: key_path.display().to_string(),
                certificate: Some(cert.to_dto()),
                error: None,
            },
            Err(err) => PanelCertificateStatusDto {
                certificate_path: cert_path.display().to_string(),
                private_key_path: key_path.display().to_string(),
                certificate: None,
                error: Some(err.message),
            },
        }
    }

    pub async fn get(&self) -> Result<ClientCertificate, AppError> {
        let (cert_path, key_path) = self.paths();
        let cert_pem = read_pem(&cert_path).await?;
        let key_pem = read_pem(&key_path).await?;

        if let Some((c_pem, k_pem, cert)) = self.cached.read().await.as_ref() {
            if c_pem == &cert_pem && k_pem == &key_pem {
                check_validity(cert.valid_from, cert.valid_to)?;
                return Ok(cert.clone());
            }
        }

        let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
            .map_err(|_| unavailable(t("cert.invalidCert")))?;
        let _priv_key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
            .map_err(|_| unavailable(t("cert.invalidKey")))?;

        // 校验证书与私钥是否匹配（通过 rustls CertifiedKey 构造校验）
        let provider = rustls::crypto::ring::default_provider();
        let signing_key = provider
            .key_provider
            .load_private_key(
                PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
                    .map_err(|_| unavailable(t("cert.invalidKey")))?,
            )
            .map_err(|_| unavailable(t("cert.invalidKey")))?;
        let certified = rustls::sign::CertifiedKey::new(vec![cert_der.clone()], signing_key);
        if certified.keys_match().is_err() {
            return Err(unavailable(t("cert.keyMismatch")));
        }

        let (_, x509) = X509Certificate::from_der(cert_der.as_ref())
            .map_err(|_| unavailable(t("cert.invalidCert")))?;

        let valid_from = DateTime::from_timestamp(x509.validity().not_before.timestamp(), 0)
            .unwrap_or_else(Utc::now);
        let valid_to = DateTime::from_timestamp(x509.validity().not_after.timestamp(), 0)
            .unwrap_or_else(Utc::now);
        check_validity(valid_from, valid_to)?;

        if let Ok(Some(eku)) = x509.extended_key_usage() {
            let client_auth_oid = Oid::from_str(OID_CLIENT_AUTH).ok();
            let has_client_auth = eku.value.client_auth
                || eku.value.any
                || client_auth_oid
                    .as_ref()
                    .map(|oid| eku.value.other.iter().any(|o| o == oid))
                    .unwrap_or(false);
            if !has_client_auth {
                return Err(unavailable(t("cert.notClientAuth")));
            }
        }

        let fingerprint = sha256_hex(cert_der.as_ref());
        let subject = x509.subject().to_string();
        let key_algorithm = describe_public_key(&x509);

        let value = ClientCertificate {
            cert_pem: cert_pem.clone(),
            key_pem: key_pem.clone(),
            cert_der: cert_der.as_ref().to_vec(),
            fingerprint,
            subject,
            valid_from,
            valid_to,
            key_algorithm,
        };
        *self.cached.write().await = Some((cert_pem, key_pem, value.clone()));
        Ok(value)
    }
}

fn unavailable(msg: String) -> AppError {
    AppError::new(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "PANEL_CERTIFICATE_UNAVAILABLE",
        msg,
    )
}

async fn read_pem(path: &Path) -> Result<String, AppError> {
    match tokio::fs::read_to_string(path).await {
        Ok(s) => Ok(s),
        Err(e) => {
            let p = path.display().to_string();
            let key = if e.kind() == std::io::ErrorKind::NotFound {
                "cert.fileMissing"
            } else {
                "cert.fileUnreadable"
            };
            Err(unavailable(t_vars(key, &[("path", &p)])))
        }
    }
}

fn check_validity(valid_from: DateTime<Utc>, valid_to: DateTime<Utc>) -> Result<(), AppError> {
    let now = Utc::now();
    if valid_from > now {
        return Err(unavailable(t("cert.notYetValid")));
    }
    if valid_to <= now {
        return Err(unavailable(t("cert.expired")));
    }
    Ok(())
}

fn describe_public_key(x509: &X509Certificate<'_>) -> String {
    match x509.public_key().parsed() {
        Ok(x509_parser::public_key::PublicKey::RSA(rsa)) => {
            format!("RSA {}", rsa.key_size())
        }
        Ok(x509_parser::public_key::PublicKey::EC(ec)) => {
            format!("EC {}", ec.key_size())
        }
        Ok(x509_parser::public_key::PublicKey::Unknown(_)) => "ED25519".to_string(),
        _ => x509.public_key().algorithm.algorithm.to_id_string(),
    }
}
