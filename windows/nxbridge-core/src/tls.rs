//! Encrypted connections between paired devices.
//!
//! TLS 1.3 with a certificate on both sides. Certificates are self-signed and
//! are recognised by fingerprint, exchanged when the devices are paired; no
//! certificate authority is involved.

use std::fmt;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme,
    StreamOwned,
};
use sha2::{Digest as _, Sha256};

use crate::Connect;

/// Largest TLS record sent, so that the console can use small buffers.
const MAX_RECORD: usize = 4096;

/// SHA-256 of a device's certificate.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(cert: &[u8]) -> Self {
        Self(Sha256::digest(cert).into())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// This device's certificate and private key.
pub struct Identity {
    cert: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    pub fn generate() -> io::Result<Self> {
        // The console supports no other curve.
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(io::Error::other)?;
        let cert = rcgen::CertificateParams::default().self_signed(&key).map_err(io::Error::other)?;
        Ok(Self { cert: cert.der().to_vec(), key: key.serialize_der() })
    }

    /// Restores an identity from a DER certificate and its PKCS #8 key.
    pub fn from_der(cert: Vec<u8>, key: Vec<u8>) -> Self {
        Self { cert, key }
    }

    /// Whether the certificate belongs to the key. Storing one of them can have
    /// been interrupted.
    pub fn is_complete(&self) -> bool {
        // A P-256 key as it stands in a certificate. All of them are made here,
        // so there is no other place in them where it could be.
        rcgen::KeyPair::try_from(&self.key[..]).is_ok_and(|key| {
            let public = rcgen::PublicKeyData::der_bytes(&key);
            public.len() == 65 && self.cert.windows(public.len()).any(|part| part == public)
        })
    }

    pub fn cert(&self) -> &[u8] {
        &self.cert
    }

    /// The private key. Anyone who has it can act as this device.
    pub fn key(&self) -> &[u8] {
        &self.key
    }
}

#[derive(Debug)]
struct Pinned {
    expected: Fingerprint,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // The fingerprint covers the whole certificate, so there is nothing
        // else to check. Expiry is ignored: the console's clock may be wrong.
        if Fingerprint::of(cert) == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.2 is not supported".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, signature, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Connects to one paired console.
pub struct TlsConnector {
    addr: SocketAddr,
    timeout: Duration,
    config: Arc<ClientConfig>,
}

impl TlsConnector {
    /// `timeout` applies to connecting and to each read and write.
    pub fn new(
        addr: SocketAddr,
        console: Fingerprint,
        identity: &Identity,
        timeout: Duration,
    ) -> io::Result<Self> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let verifier = Pinned { expected: console, provider: provider.clone() };
        let cert = CertificateDer::from(identity.cert.clone());
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(identity.key.clone()));
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_client_auth_cert(vec![cert], key)
            .map_err(io::Error::other)?;
        config.enable_sni = false;
        config.max_fragment_size = Some(MAX_RECORD);
        config.resumption = rustls::client::Resumption::disabled();
        Ok(Self { addr, timeout, config: Arc::new(config) })
    }
}

impl Connect for TlsConnector {
    type Stream = StreamOwned<ClientConnection, TcpStream>;

    fn connect(&mut self) -> io::Result<Self::Stream> {
        let mut tcp = TcpStream::connect_timeout(&self.addr, self.timeout)?;
        tcp.set_read_timeout(Some(self.timeout))?;
        tcp.set_write_timeout(Some(self.timeout))?;
        tcp.set_nodelay(true)?;
        let name = ServerName::IpAddress(self.addr.ip().into());
        let mut tls = ClientConnection::new(self.config.clone(), name).map_err(io::Error::other)?;
        while tls.is_handshaking() {
            tls.complete_io(&mut tcp)?;
        }
        Ok(StreamOwned::new(tls, tcp))
    }
}
