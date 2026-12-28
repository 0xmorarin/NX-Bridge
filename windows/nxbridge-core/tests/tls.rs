use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nxbridge_core::frame::{Frame, Kind, MAGIC, VERSION, read_frame, write_frame};
use nxbridge_core::tls::{Fingerprint, Identity, TlsConnector};
use nxbridge_core::{Client, Remote, RemoteError};
use rustls::crypto::{WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime};
use rustls::server::ResolvesServerCert;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, ServerConfig, ServerConnection,
    SignatureScheme, StreamOwned, client::danger::HandshakeSignatureValid,
};

#[derive(Debug)]
struct OnlyThisPc(Fingerprint, WebPkiSupportedAlgorithms);

impl ClientCertVerifier for OnlyThisPc {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        if Fingerprint::of(cert) == self.0 {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure))
        }
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        unreachable!()
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, signature, &self.1)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.supported_schemes()
    }
}

/// A console that presents `identity`, accepts only `pc`, and answers pings.
fn console(identity: &Identity, pc: Fingerprint) -> SocketAddr {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = OnlyThisPc(pc, provider.signature_verification_algorithms);
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(identity.key().to_vec()));
    let key = provider.key_provider.load_private_key(key).unwrap();
    // Built by hand because the usual way checks that the two belong together.
    let certified = CertifiedKey::new(vec![CertificateDer::from(identity.cert().to_vec())], key);
    let resolver: Arc<dyn ResolvesServerCert> = Arc::new(SingleCertAndKey::from(certified));
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(Arc::new(verifier))
        .with_cert_resolver(resolver);
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let _ = answer(StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), tcp));
        }
    });
    addr
}

fn answer(mut s: StreamOwned<ServerConnection, TcpStream>) -> io::Result<()> {
    loop {
        let req = read_frame(&mut s)?;
        let mut payload = vec![0, 0];
        if req.kind == Kind::Hello {
            payload.extend_from_slice(&MAGIC);
            payload.extend_from_slice(&VERSION.to_le_bytes());
        }
        write_frame(&mut s, &Frame { id: req.id, kind: req.kind, reply: true, payload })?;
    }
}

fn client(addr: SocketAddr, console: Fingerprint, pc: &Identity) -> Client<TlsConnector> {
    Client::new(TlsConnector::new(addr, console, pc, Duration::from_secs(2)).unwrap())
}

#[test]
fn paired_devices_connect() {
    let (switch, pc) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let addr = console(&switch, Fingerprint::of(pc.cert()));
    let mut c = client(addr, Fingerprint::of(switch.cert()), &pc);
    c.reconnect().unwrap();
    c.ping().unwrap();
    c.reconnect().unwrap();
    c.ping().unwrap();
}

#[test]
fn an_impostor_console_is_refused() {
    let [real, impostor, pc] = std::array::from_fn(|_| Identity::generate().unwrap());
    let addr = console(&impostor, Fingerprint::of(pc.cert()));
    let mut c = client(addr, Fingerprint::of(real.cert()), &pc);
    assert!(matches!(c.reconnect(), Err(RemoteError::Failed(_))));
    assert_eq!(c.ping(), Err(RemoteError::Disconnected));
}

#[test]
fn a_copied_certificate_without_its_key_is_refused() {
    let [real, other, pc] = std::array::from_fn(|_| Identity::generate().unwrap());
    // Shows the real console's certificate but signs with another key.
    let copied = Identity::from_der(real.cert().to_vec(), other.key().to_vec());
    let addr = console(&copied, Fingerprint::of(pc.cert()));
    let mut c = client(addr, Fingerprint::of(real.cert()), &pc);
    assert!(matches!(c.reconnect(), Err(RemoteError::Failed(why)) if why.contains("ignature")));
}

#[test]
fn an_unpaired_pc_is_refused() {
    let [switch, pc, stranger] = std::array::from_fn(|_| Identity::generate().unwrap());
    let addr = console(&switch, Fingerprint::of(pc.cert()));
    let mut c = client(addr, Fingerprint::of(switch.cert()), &stranger);
    assert!(c.reconnect().is_err());
}

#[test]
fn an_unencrypted_peer_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for mut tcp in listener.incoming().flatten() {
            let _ = io::copy(&mut &b"HTTP/1.1 200 OK\r\n\r\n"[..], &mut tcp);
        }
    });
    let pc = Identity::generate().unwrap();
    assert!(client(addr, Fingerprint([0; 32]), &pc).reconnect().is_err());
}
