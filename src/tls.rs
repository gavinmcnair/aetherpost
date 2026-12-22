//! SSL proxying: our own root certificate, a certificate for each host made on the fly, and the
//! rules for which hosts are opened.
//!
//! The root key never leaves `~/.config/aetherpost/ca/` (mode 0600). A program only trusts
//! the certificates made here once the user has installed `ca.pem` as a trusted authority.

use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

const CA_NAME: &str = "Aetherpost Root CA";

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The certificate authority that signs what the proxy shows to programs
pub struct Ca {
    issuer: Issuer<'static, KeyPair>,
    pem: String,
    der: CertificateDer<'static>,
}

fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, CA_NAME);
    params.distinguished_name.push(DnType::OrganizationName, "Aetherpost");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(3650);
    params
}

impl Ca {
    /// A new authority, and its private key as PEM
    pub fn create() -> io::Result<(Ca, String)> {
        let key = KeyPair::generate().map_err(other)?;
        let key_pem = key.serialize_pem();
        let cert = ca_params().self_signed(&key).map_err(other)?;
        let ca = Ca { pem: cert.pem(), der: cert.der().clone(), issuer: Issuer::new(ca_params(), key) };
        Ok((ca, key_pem))
    }

    /// An authority from the files made by `create`. Programs check a certificate against the
    /// name and key of its issuer, so the stored certificate stays the one that is published.
    pub fn from_pem(cert_pem: &str, key_pem: &str) -> io::Result<Ca> {
        let key = KeyPair::from_pem(key_pem).map_err(other)?;
        let der = CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(other)?;
        Ok(Ca { pem: cert_pem.to_string(), der, issuer: Issuer::new(ca_params(), key) })
    }

    /// Reads the authority in this folder, making one the first time
    pub fn load_or_create(dir: &Path) -> io::Result<Ca> {
        let (cert_path, key_path) = (dir.join("ca.pem"), dir.join("ca.key"));
        if let (Ok(cert), Ok(key)) = (std::fs::read_to_string(&cert_path), std::fs::read_to_string(&key_path)) {
            return Ca::from_pem(&cert, &key);
        }
        std::fs::create_dir_all(dir)?;
        let (ca, key_pem) = Ca::create()?;
        write_private(&key_path, &key_pem)?;
        std::fs::write(&cert_path, &ca.pem)?;
        Ok(ca)
    }

    /// The hash of the public key, in the form Chromium takes for `--ignore-certificate-errors-spki-list`
    pub fn spki_hash(&self) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA256, &rcgen::PublicKeyData::subject_public_key_info(self.issuer.key()));
        crate::request::base64(digest.as_ref())
    }

    /// The certificate to install as trusted, as PEM
    pub fn pem(&self) -> &str {
        &self.pem
    }

    pub fn der(&self) -> &CertificateDer<'static> {
        &self.der
    }

    /// What a server for this host shows
    pub fn server_config(&self, host: &str) -> io::Result<Arc<ServerConfig>> {
        let mut params = CertificateParams::default();
        params.subject_alt_names = vec![match host.parse::<IpAddr>() {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(host.to_string().try_into().map_err(other)?),
        }];
        params.distinguished_name.push(DnType::CommonName, host);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let now = OffsetDateTime::now_utc();
        // within what browsers accept for a certificate (398 days)
        params.not_before = now - Duration::days(1);
        params.not_after = now + Duration::days(300);
        let key = KeyPair::generate().map_err(other)?;
        let cert = params.signed_by(&key, &self.issuer).map_err(other)?;
        let chain = vec![cert.der().clone(), self.der.clone()];
        let private = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(other)?
            .with_no_client_auth()
            .with_single_cert(chain, private)
            .map_err(other)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    file.write_all(text.as_bytes())
}

/// Which hosts are opened
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub enabled: bool,
    /// Only these hosts, when there are any: `example.com`, `*.example.com`, `*`
    pub include: Vec<String>,
    /// Never these, whatever the list above says
    pub exclude: Vec<String>,
}

pub fn host_matches(pattern: &str, host: &str) -> bool {
    let (pattern, host) = (pattern.trim().to_ascii_lowercase(), host.to_ascii_lowercase());
    match pattern.strip_prefix("*.") {
        Some(domain) => host.ends_with(&format!(".{domain}")),
        None => pattern == "*" || pattern == host,
    }
}

impl Policy {
    pub fn applies(&self, host: &str) -> bool {
        self.enabled
            && !self.exclude.iter().any(|p| host_matches(p, host))
            && (self.include.is_empty() || self.include.iter().any(|p| host_matches(p, host)))
    }
}

/// Everything the proxy needs to open HTTPS: the rules, the authority and the certificates made
pub struct Tls {
    policy: RwLock<Policy>,
    dir: Option<PathBuf>,
    ca: RwLock<Option<Result<Arc<Ca>, String>>>,
    configs: Mutex<HashMap<String, Arc<ServerConfig>>>,
    extra_roots: Vec<CertificateDer<'static>>,
    client: OnceLock<Result<Arc<ClientConfig>, String>>,
    /// Take whatever certificate a server shows: what is wanted is the traffic, not the proof
    lenient: bool,
    /// Hosts whose program refused the certificate, and when: they pass through unopened for a while
    refused: Mutex<HashMap<String, std::time::Instant>>,
}

/// Accepts any certificate of a server: expired, self-signed, wrong name. The signatures are still
/// checked, so that the handshake itself is sound.
#[derive(Debug)]
struct AcceptAny(rustls::crypto::WebPkiSupportedAlgorithms);

impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// How long a host stays unopened after a program refused its certificate
pub const REFUSED_FOR: std::time::Duration = std::time::Duration::from_secs(600);

impl Tls {
    /// Keeps the authority in this folder, made when first needed
    pub fn new(dir: Option<PathBuf>, policy: Policy) -> Arc<Tls> {
        Arc::new(Tls {
            policy: RwLock::new(policy),
            dir,
            ca: RwLock::new(None),
            configs: Mutex::default(),
            extra_roots: Vec::new(),
            client: OnceLock::new(),
            lenient: true,
            refused: Mutex::new(HashMap::new()),
        })
    }

    /// With a ready authority, and trusting more roots for the servers it talks to (for tests)
    pub fn with_ca(ca: Ca, policy: Policy, extra_roots: Vec<CertificateDer<'static>>) -> Arc<Tls> {
        let tls = Tls {
            policy: RwLock::new(policy),
            dir: None,
            ca: RwLock::new(None),
            configs: Mutex::default(),
            extra_roots,
            client: OnceLock::new(),
            lenient: false,
            refused: Mutex::new(HashMap::new()),
        };
        *tls.ca.write().unwrap() = Some(Ok(Arc::new(ca)));
        Arc::new(tls)
    }

    pub fn policy(&self) -> Policy {
        self.policy.read().unwrap().clone()
    }

    pub fn set_policy(&self, policy: Policy) {
        *self.policy.write().unwrap() = policy;
        // a change of mind about what to open starts afresh
        self.refused.lock().unwrap().clear();
    }

    pub fn applies(&self, host: &str) -> bool {
        self.policy.read().unwrap().applies(host) && !self.is_refused(host)
    }

    /// A program would not take the certificate made for this host (it pins its own, or does
    /// not trust the authority): the host is let through unopened for a while
    pub fn refuse(&self, host: &str) {
        self.refused.lock().unwrap().insert(host.to_ascii_lowercase(), std::time::Instant::now());
    }

    pub fn is_refused(&self, host: &str) -> bool {
        let mut refused = self.refused.lock().unwrap();
        refused.retain(|_, at| at.elapsed() < REFUSED_FOR);
        refused.contains_key(&host.to_ascii_lowercase())
    }

    pub fn ca(&self) -> io::Result<Arc<Ca>> {
        if let Some(made) = self.ca.read().unwrap().clone() {
            return made.map_err(io::Error::other);
        }
        let mut slot = self.ca.write().unwrap();
        let made = slot
            .get_or_insert_with(|| match &self.dir {
                Some(dir) => Ca::load_or_create(dir).map(Arc::new).map_err(|e| e.to_string()),
                None => Err("there is nowhere to keep the certificate authority".into()),
            })
            .clone();
        made.map_err(io::Error::other)
    }

    /// Makes a new authority in place of the old one; the programs must trust the new file
    pub fn regenerate(&self) -> io::Result<PathBuf> {
        let dir = self.dir.clone().ok_or_else(|| io::Error::other("there is nowhere to keep the certificate authority"))?;
        for name in ["ca.pem", "ca.key"] {
            match std::fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        *self.ca.write().unwrap() = None;
        self.configs.lock().unwrap().clear();
        self.refused.lock().unwrap().clear();
        self.ca()?;
        Ok(dir.join("ca.pem"))
    }

    /// Where `ca.pem` is, once there is one
    pub fn ca_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("ca.pem"))
    }

    /// What to show a program that connects to this host
    pub fn server_config(&self, host: &str) -> io::Result<Arc<ServerConfig>> {
        let key = host.to_ascii_lowercase();
        if let Some(config) = self.configs.lock().unwrap().get(&key) {
            return Ok(config.clone());
        }
        let config = self.ca()?.server_config(&key)?;
        self.configs.lock().unwrap().insert(key, config.clone());
        Ok(config)
    }

    /// How to check the servers we connect to: the roots of this computer
    pub fn client_config(&self) -> io::Result<Arc<ClientConfig>> {
        self.client
            .get_or_init(|| {
                if self.lenient {
                    let provider = provider();
                    let mut config = ClientConfig::builder_with_provider(provider.clone())
                        .with_safe_default_protocol_versions()
                        .map_err(|e| e.to_string())?
                        .dangerous()
                        .with_custom_certificate_verifier(Arc::new(AcceptAny(provider.signature_verification_algorithms)))
                        .with_no_client_auth();
                    config.alpn_protocols = vec![b"http/1.1".to_vec()];
                    return Ok(Arc::new(config));
                }
                let mut roots = RootCertStore::empty();
                for cert in rustls_native_certs::load_native_certs().certs {
                    let _ = roots.add(cert);
                }
                for cert in &self.extra_roots {
                    let _ = roots.add(cert.clone());
                }
                let mut config = ClientConfig::builder_with_provider(provider())
                    .with_safe_default_protocol_versions()
                    .map_err(|e| e.to_string())?
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                config.alpn_protocols = vec![b"http/1.1".to_vec()];
                Ok(Arc::new(config))
            })
            .clone()
            .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_hash_is_a_sha256_in_base64() {
        let (ca, _) = Ca::create().unwrap();
        // 32 bytes in base64
        assert_eq!(ca.spki_hash().len(), 44);
        assert!(ca.spki_hash().ends_with('='));
    }

    #[test]
    fn a_new_authority_replaces_the_old_one() {
        let dir = std::env::temp_dir().join(format!("aetherpost-regen-{}", std::process::id()));
        let tls = Tls::new(Some(dir.clone()), Policy::default());
        let first = tls.ca().unwrap().pem().to_string();
        assert_eq!(tls.ca().unwrap().pem(), first);
        tls.regenerate().unwrap();
        let second = tls.ca().unwrap().pem().to_string();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(dir.join("ca.pem")).unwrap(), second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn patterns() {
        assert!(host_matches("example.com", "Example.com"));
        assert!(!host_matches("example.com", "api.example.com"));
        assert!(host_matches("*.example.com", "api.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
        assert!(host_matches("*", "anything"));
    }

    #[test]
    fn policy_applies() {
        let mut p = Policy { enabled: true, ..Default::default() };
        assert!(p.applies("a.com"));
        p.include = vec!["*.a.com".into()];
        assert!(p.applies("x.a.com") && !p.applies("b.com"));
        p.exclude = vec!["bank.a.com".into()];
        assert!(!p.applies("bank.a.com"));
        p.enabled = false;
        assert!(!p.applies("x.a.com"));
    }

    #[test]
    fn the_authority_survives_a_restart_and_signs_hosts() {
        let dir = std::env::temp_dir().join(format!("aetherpost-ca-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = Ca::load_or_create(&dir).unwrap();
        let second = Ca::load_or_create(&dir).unwrap();
        assert_eq!(first.pem(), second.pem());
        assert!(first.server_config("example.com").is_ok());
        assert!(first.server_config("192.168.1.1").is_ok());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("ca.key")).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
