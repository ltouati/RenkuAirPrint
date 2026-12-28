// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TofuPolicy {
    /// Accept only certificates matching the pinned SHA-256 fingerprint.
    StrictPinned { expected_sha256: String },
    /// Accept any certificate on first connect and record its SHA-256 fingerprint.
    RecordFirstUse,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrustStore {
    pub pins: BTreeMap<String, String>,
}

impl TrustStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let bytes =
            std::fs::read(path).map_err(|e| format!("failed to read trust store: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid trust store JSON: {e}"))
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            if let Ok(meta) = std::fs::symlink_metadata(parent) {
                if meta.file_type().is_symlink() {
                    return Err("refusing to save trust store into symlink directory".into());
                }
            } else {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create trust store dir: {e}"))?;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("failed to serialize trust store: {e}"))?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let write_res: Result<(), String> = (|| {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| format!("failed to create temp trust store: {e}"))?;
            f.write_all(&json)
                .map_err(|e| format!("failed to write temp trust store: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("failed to sync temp trust store: {e}"))?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("failed to atomically replace trust store: {e}"));
        }
        Ok(())
    }

    pub fn pin(&mut self, printer_key: &str, sha256_hex: &str) {
        self.pins
            .insert(printer_key.to_string(), sha256_hex.to_ascii_lowercase());
    }

    pub fn get(&self, printer_key: &str) -> Option<&str> {
        self.pins.get(printer_key).map(String::as_str)
    }
}

pub fn sha256_fingerprint_hex(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub type ObservedFingerprint = Arc<Mutex<Option<String>>>;

#[derive(Debug)]
struct TofuCertVerifier {
    policy: TofuPolicy,
    observed: ObservedFingerprint,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for TofuCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let fp = sha256_fingerprint_hex(end_entity.as_ref());
        if let Ok(mut guard) = self.observed.lock() {
            *guard = Some(fp.clone());
        }
        match &self.policy {
            TofuPolicy::RecordFirstUse => Ok(ServerCertVerified::assertion()),
            TofuPolicy::StrictPinned { expected_sha256 } => {
                if expected_sha256.eq_ignore_ascii_case(&fp) {
                    Ok(ServerCertVerified::assertion())
                } else {
                    Err(TlsError::General(format!(
                        "printer TLS certificate fingerprint mismatch: expected {expected_sha256}, got {fp}"
                    )))
                }
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn build_tofu_client_config(
    policy: TofuPolicy,
) -> Result<(Arc<ClientConfig>, ObservedFingerprint), String> {
    let provider = Arc::new(rustls_rustcrypto::provider());
    let observed = Arc::new(Mutex::new(None));
    let verifier = Arc::new(TofuCertVerifier {
        policy,
        observed: Arc::clone(&observed),
        provider: Arc::clone(&provider),
    });
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("failed to build rustls config: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok((Arc::new(cfg), observed))
}
