//! The computer's encrypted connections against the console's.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, LazyLock};
use std::thread;
use std::time::Duration;

use console_sim::{Console, Pairing};
use nxbridge_core::tls::{Fingerprint, Identity, TlsConnector};
use nxbridge_core::{Client, Options, Remote, download, upload};
use rustls::client::ResolvesClientCert;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme, StreamOwned};
use tempfile::TempDir;

struct Bench {
    console: Console,
    switch: Identity,
    pc: Identity,
    sd: TempDir,
}

impl Bench {
    fn new() -> Self {
        let [switch, pc, other] = std::array::from_fn(|_| Identity::generate().unwrap());
        let sd = TempDir::new().unwrap();
        let pairing = Pairing {
            cert: switch.cert().to_vec(),
            key: switch.key().to_vec(),
            peers: vec![Fingerprint::of(other.cert()).0, Fingerprint::of(pc.cert()).0],
        };
        let console = Console::start_paired(sd.path(), 1, pairing).unwrap();
        Self { console, switch, pc, sd }
    }

    fn client(&self, addr: SocketAddr, pc: &Identity) -> Client<TlsConnector> {
        let switch = Fingerprint::of(self.switch.cert());
        Client::new(TlsConnector::new(addr, switch, pc, Duration::from_secs(3)).unwrap())
    }

    /// Whatever came before, paired computers must still be served.
    fn assert_still_works(&self) {
        let mut c = self.client(self.console.addr, &self.pc);
        c.reconnect().unwrap();
        c.ping().unwrap();
    }
}

/// All tests share one console, which serves them one after another: its TLS
/// library must not run on several threads.
fn bench() -> &'static Bench {
    static BENCH: LazyLock<Bench> = LazyLock::new(Bench::new);
    &BENCH
}

#[test]
fn paired_devices_transfer_files() {
    let b = bench();
    let dir = TempDir::new().unwrap();
    let data: Vec<u8> = (0..3_000_000_u32).map(|i| (i * 31 + i / 251) as u8).collect();
    fs::write(dir.path().join("source"), &data).unwrap();

    let mut c = b.client(b.console.addr, &b.pc);
    upload(&mut c, &dir.path().join("source"), "/データ.bin", 2).unwrap();
    assert!(fs::read(b.sd.path().join("データ.bin")).unwrap() == data);
    c.reconnect().unwrap();
    download(&mut c, "/データ.bin", &dir.path().join("back"), Options::default()).unwrap();
    assert!(fs::read(dir.path().join("back")).unwrap() == data);
    fs::remove_file(b.sd.path().join("データ.bin")).unwrap();
}

#[test]
fn an_unpaired_computer_is_refused() {
    let b = bench();
    let stranger = Identity::generate().unwrap();
    assert!(b.client(b.console.addr, &stranger).reconnect().is_err());
    b.assert_still_works();
}

#[derive(Debug)]
struct AcceptAnything;

impl ServerCertVerifier for AcceptAnything {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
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
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

/// Shows these certificates, whether or not the key belongs to them.
#[derive(Debug)]
struct Show(Option<Arc<CertifiedKey>>);

impl ResolvesClientCert for Show {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.0.clone()
    }
    fn has_certs(&self) -> bool {
        self.0.is_some()
    }
}

/// Tries to get an answer from the console as an attacker would.
fn attack(addr: SocketAddr, certs: &[&Identity], key: &Identity) -> io::Result<()> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let der = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.key().to_vec()));
    let key = provider.key_provider.load_private_key(der).unwrap();
    let certs: Vec<_> = certs.iter().map(|i| CertificateDer::from(i.cert().to_vec())).collect();
    let shown = (!certs.is_empty()).then(|| Arc::new(CertifiedKey::new(certs, key)));
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnything))
        .with_client_cert_resolver(Arc::new(Show(shown)));
    let tcp = TcpStream::connect(addr)?;
    tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
    let name = ServerName::IpAddress(addr.ip().into());
    let mut tls = StreamOwned::new(ClientConnection::new(Arc::new(config), name).unwrap(), tcp);
    tls.write_all(&[6, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0])?;
    tls.write_all(b"NXBR\x01\x00")?;
    tls.read_exact(&mut [0; 20])
}

#[test]
fn only_the_holder_of_a_paired_key_gets_an_answer() {
    let b = bench();
    let stranger = Identity::generate().unwrap();
    // Shows that the attack works when nothing is wrong.
    attack(b.console.addr, &[&b.pc], &b.pc).unwrap();

    for (what, certs, key) in [
        ("no certificate", &[][..], &stranger),
        ("another certificate", &[&stranger], &stranger),
        ("a copied certificate", &[&b.pc], &stranger),
        ("a copied certificate behind its own", &[&stranger, &b.pc], &stranger),
        ("the console's certificate", &[&b.switch], &stranger),
    ] {
        assert!(attack(b.console.addr, certs, key).is_err(), "{what}");
    }
    b.assert_still_works();
}

/// Passes one connection on, changing the byte at `position` of what the
/// computer sends.
fn meddler(console: SocketAddr, position: usize) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut pc, _) = listener.accept().unwrap();
        let mut console = TcpStream::connect(console).unwrap();
        let (mut from, mut to) = (console.try_clone().unwrap(), pc.try_clone().unwrap());
        thread::spawn(move || {
            let _ = io::copy(&mut from, &mut to);
            let _ = to.shutdown(std::net::Shutdown::Both);
        });
        let (mut buf, mut seen) = ([0; 4096], 0);
        while let Ok(n @ 1..) = pc.read(&mut buf) {
            if (seen..seen + n).contains(&position) {
                buf[position - seen] ^= 0x10;
            }
            seen += n;
            if console.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = console.shutdown(std::net::Shutdown::Both);
    });
    addr
}

#[test]
fn meddling_with_the_connection_is_noticed() {
    let b = bench();
    // Handshake and greeting together take about 900 bytes. Lengths are left
    // alone at first, as enlarging one only makes the console wait.
    for position in (5..700).step_by(29) {
        let mut c = b.client(meddler(b.console.addr, position), &b.pc);
        assert!(c.reconnect().and_then(|()| c.ping()).is_err(), "byte {position}");
    }
    let mut c = b.client(meddler(b.console.addr, usize::MAX), &b.pc);
    c.reconnect().and_then(|()| c.ping()).unwrap();
    drop(c);
    b.assert_still_works();
}

#[test]
fn unencrypted_requests_get_no_answer() {
    let b = bench();
    let mut tcp = TcpStream::connect(b.console.addr).unwrap();
    tcp.write_all(b"\x06\x00\x00\x00\x01\x00\x00\x00\x01\x00\x00\x00NXBR\x01\x00").unwrap();
    tcp.shutdown(std::net::Shutdown::Write).unwrap();
    let mut got = Vec::new();
    let _ = tcp.read_to_end(&mut got);
    // At most a TLS alert.
    assert!(got.len() <= 7 && !got.windows(4).any(|w| w == b"NXBR"), "{got:?}");
    b.assert_still_works();
}
