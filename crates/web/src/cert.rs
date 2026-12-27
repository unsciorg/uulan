//! The gateway's two certificates, both made here and vouched for by nobody.
//!
//! The page's is kept on disk, so that a browser that was told to trust it once doesn't ask
//! again. WebTransport's is checked by its hash, which the page learns over HTTPS; browsers
//! accept such a one for two weeks at most, so it is made anew all the time and never stored.

use anyhow::{Context, Result};
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, PublicKeyData as _};
use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use time::OffsetDateTime;
use tokio_rustls::rustls::{self, pki_types};
use uulan_host_core::log;
use wtransport::tls::{Certificate, CertificateChain, PrivateKey, Sha256DigestFmt};
use wtransport::Identity;

const FILE: &str = "web-identity.pem";
/// Safari refuses certificates that are valid for longer than 825 days.
const PAGE_DAYS: i64 = 820;
/// A new one in time, even if the computer runs on for weeks.
const PAGE_RENEWAL: Duration = Duration::from_secs(780 * 86_400);
const QUIC_DAYS: i64 = 13;
/// How long a WebTransport certificate is used.
pub const QUIC_RENEWAL: Duration = Duration::from_secs(4 * 86_400);

struct Made {
    cert: Vec<u8>,
    key: Vec<u8>,
}

pub struct Certs {
    page: Made,
    quic: RefCell<Made>,
}

impl Certs {
    pub fn load(dir: &Path) -> Result<Certs> {
        let path = dir.join(FILE);
        let page = match read(&path) {
            Some(m) => m,
            None => {
                let m = make(PAGE_DAYS)?;
                // Not kept: the browsers ask again next time, nothing else.
                if let Err(e) = write(&path, &m) {
                    log(format!("web: {}: {e:#}", path.display()));
                }
                m
            }
        };
        Ok(Certs { page, quic: RefCell::new(make(QUIC_DAYS)?) })
    }

    /// For HTTPS.
    pub fn tls(&self) -> Result<Arc<rustls::ServerConfig>> {
        let key = pki_types::PrivatePkcs8KeyDer::from(self.page.key.clone());
        // ring, not aws-lc: it builds everywhere uulan does, without a C toolchain of its own.
        #[allow(deprecated)]
        let crypto = rustls::crypto::ring::default_provider();
        let mut c = rustls::ServerConfig::builder_with_provider(Arc::new(crypto))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![self.page.cert.clone().into()], key.into())?;
        c.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(c))
    }

    /// For WebTransport, now.
    pub fn for_quic(&self) -> Identity {
        let m = self.quic.borrow();
        let cert = Certificate::from_der(m.cert.clone()).expect("made here");
        Identity::new(CertificateChain::single(cert), PrivateKey::from_der_pkcs8(m.key.clone()))
    }

    pub fn renew_quic(&self) -> Result<()> {
        *self.quic.borrow_mut() = make(QUIC_DAYS)?;
        Ok(())
    }

    /// The SHA-256 of WebTransport's, as hex digits.
    pub fn quic_hash(&self) -> String {
        let cert = Certificate::from_der(self.quic.borrow().cert.clone()).expect("made here");
        cert.hash().fmt(Sha256DigestFmt::DottedHex).replace(':', "")
    }
}

fn make(days: i64) -> Result<Made> {
    let mut p = CertificateParams::new(vec!["uulan.local".into(), "localhost".into()])?;
    p.distinguished_name.push(DnType::CommonName, "uulan");
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // An hour back, for a phone whose clock is behind.
    p.not_before = OffsetDateTime::now_utc() - time::Duration::hours(1);
    p.not_after = p.not_before + time::Duration::days(days);
    // Browsers take only ECDSA P-256 by hash.
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    debug_assert!(!key.der_bytes().is_empty());
    let cert = p.self_signed(&key)?;
    Ok(Made { cert: cert.der().to_vec(), key: key.serialize_der() })
}

fn read(path: &Path) -> Option<Made> {
    use pki_types::pem::PemObject;
    let made = std::fs::metadata(path).ok()?.modified().ok()?;
    if SystemTime::now().duration_since(made).is_ok_and(|age| age > PAGE_RENEWAL) {
        return None;
    }
    let pem = std::fs::read(path).ok()?;
    let cert = pki_types::CertificateDer::from_pem_slice(&pem).ok()?;
    let key = pki_types::PrivatePkcs8KeyDer::from_pem_slice(&pem).ok()?;
    let m = Made { cert: cert.to_vec(), key: key.secret_pkcs8_der().to_vec() };
    // Damaged: made anew.
    let ok = rustls::crypto::ring::sign::any_supported_type(&pki_types::PrivatePkcs8KeyDer::from(m.key.clone()).into()).is_ok();
    ok.then_some(m)
}

fn write(path: &Path, m: &Made) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().context("no directory")?)?;
    let _ = std::fs::remove_file(path);
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    // The key is this user's only. (Windows: %APPDATA% is.)
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut f = open.open(path)?;
    f.write_all(pem("CERTIFICATE", &m.cert).as_bytes())?;
    f.write_all(pem("PRIVATE KEY", &m.key).as_bytes())?;
    Ok(())
}

fn pem(label: &str, der: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = format!("-----BEGIN {label}-----\n");
    // 48 bytes make a line of 64 characters.
    for line in der.chunks(48) {
        for c in line.chunks(3) {
            let v = c.iter().fold(0u32, |v, b| v << 8 | *b as u32) << (8 * (3 - c.len()));
            for i in 0..4 {
                s.push(if i <= c.len() { DIGITS[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        s.push('\n');
    }
    s + &format!("-----END {label}-----\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pages_certificate_is_kept_and_webtransports_is_not() {
        let dir = std::env::temp_dir().join(format!("uulan-web-cert-{}", std::process::id()));
        let a = Certs::load(&dir).unwrap();
        let b = Certs::load(&dir).unwrap();
        assert!(a.page.cert == b.page.cert && a.page.key == b.page.key);
        assert_ne!(a.quic_hash(), b.quic_hash());
        assert_eq!(a.quic_hash().len(), 64);
        let before = a.quic_hash();
        a.renew_quic().unwrap();
        assert_ne!(before, a.quic_hash());
        a.tls().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(dir.join(FILE), "not a certificate").unwrap();
        assert_ne!(Certs::load(&dir).unwrap().page.cert, a.page.cert);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
