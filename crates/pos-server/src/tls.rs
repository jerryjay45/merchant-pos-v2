//! The server's certificate and secret, and the code that carries them to a till.

use std::{fs, path::Path, sync::Arc};

use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{ring, verify_tls12_signature, verify_tls13_signature, CryptoProvider},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme,
};

/// Ring rather than the newer default: it builds on the shop's Windows and Linux PCs without extra
/// tools. What it lacks (post-quantum key exchange) does not matter on a shop's own network.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn fingerprint(certificate: &[u8]) -> String {
    let digest = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .map(|s| s.common.hash_provider.hash(certificate));
    digest.map_or_else(String::new, |d| hex(d.as_ref()))
}

fn other(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Who the server is: made once, then kept beside the data.
pub struct Identity {
    certificate: Vec<u8>,
    key: Vec<u8>,
    secret: String,
}

impl Identity {
    /// The one saved in `folder`, or a new one saved there.
    pub fn load_or_create(folder: &Path) -> Result<Identity, String> {
        let (cert, key, secret) = (folder.join("certificate.der"), folder.join("key.der"), folder.join("secret"));
        if secret.exists() {
            let read = |p: &Path| fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
            let text = String::from_utf8(read(&secret)?).map_err(other)?;
            return Ok(Identity { certificate: read(&cert)?, key: read(&key)?, secret: text.trim().into() });
        }
        let made = Identity::new()?;
        fs::create_dir_all(folder).map_err(other)?;
        fs::write(&cert, &made.certificate).map_err(other)?;
        write_private(&key, &made.key).map_err(other)?;
        // last: its presence says the other two are complete
        write_private(&secret, made.secret.as_bytes()).map_err(other)?;
        Ok(made)
    }

    /// A new one, kept nowhere.
    pub fn new() -> Result<Identity, String> {
        let signed = rcgen::generate_simple_self_signed(vec!["merchantpos".to_string()]).map_err(other)?;
        let mut secret = [0; 16];
        provider().secure_random.fill(&mut secret).map_err(|_| "no random numbers".to_string())?;
        Ok(Identity { certificate: signed.cert.der().to_vec(), key: signed.key_pair.serialize_der(), secret: hex(&secret) })
    }

    /// What a till needs to connect: the secret and the certificate's fingerprint.
    pub fn code(&self) -> String {
        format!("{}-{}", self.secret, fingerprint(&self.certificate))
    }

    pub(crate) fn secret(&self) -> &str {
        &self.secret
    }

    pub(crate) fn server_config(&self) -> Result<Arc<ServerConfig>, String> {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()));
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(other)?
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(self.certificate.clone())], key)
            .map_err(other)?;
        Ok(Arc::new(config))
    }
}

/// Readable by this user only, where the system has such a thing.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

/// Accepts the one certificate the connection code names, whoever signed it.
#[derive(Debug)]
struct Pinned {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("this is not the server the connection code was made for".into()))
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The till's side: (secret, TLS settings) from a connection code.
pub(crate) fn client_config(code: &str) -> Result<(String, Arc<ClientConfig>), String> {
    let (secret, fingerprint) = code.trim().split_once('-').filter(|(s, f)| s.len() == 32 && f.len() == 64).ok_or("That connection code isn't complete.")?;
    let provider = provider();
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { fingerprint: fingerprint.into(), provider }))
        .with_no_client_auth();
    Ok((secret.into(), Arc::new(config)))
}
