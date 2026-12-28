//! Files straight from one OneSync to another, over QUIC.
//!
//! One side offers a folder ([`server`]), the other one uses it like any other storage
//! (`storage::onesync`). Compared with file transfer over SSH, a small file needs one question
//! and one answer instead of several, checksums are calculated where the file is, and requests
//! do not wait for each other.
//!
//! - Every request has a stream of its own: a message with the question and possibly data, then
//!   a message with the answer and possibly data.
//! - A message is its length in four bytes and an [`Ask`] or [`Answer`] as JSON.
//! - Everything is encrypted with TLS 1.3. The server proves that it has the key named in the
//!   access code, and the client proves with the first request that it knows the secret there.

pub mod server;

use crate::error::{Error, Result};
use crate::i18n::Text;
use crate::storage::{Entry, Kind};
use crate::text;
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use quinn::{IdleTimeout, RecvStream, SendStream, TransportConfig, VarInt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{aws_lc_rs::default_provider, verify_tls13_signature_with_raw_key, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

/// Not registered for anything else.
pub const PORT: u16 = 4820;
const PROTOCOL: &[u8] = b"onesync/1";
/// Questions and answers are small. Listings and contents travel behind them.
const LONGEST_MESSAGE: usize = 1 << 20;
/// Contents are handled in pieces of this size.
pub(crate) const PIECE: usize = 1 << 20;

// ---------------------------------------------------------------- messages

/// A version of a file, to notice changes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub size: u64,
    pub mtime: i64,
}

impl Version {
    pub fn of(e: &Entry) -> Self {
        Self { size: e.size, mtime: e.mtime }
    }
    pub fn entry(&self) -> Entry {
        Entry { name: String::new(), kind: Kind::File, size: self.size, mtime: self.mtime, attrs: 0, tag: None }
    }
}

/// How a finished file is to look.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Look {
    pub size: u64,
    pub mtime: i64,
    pub attrs: u32,
}

impl Look {
    pub fn of(e: &Entry) -> Self {
        Self { size: e.size, mtime: e.mtime, attrs: e.attrs }
    }
}

/// All paths are relative to the folder named in `Hello`. `temp` are names that the server has
/// given to unfinished files.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// Always the first one. `secret` as in the access code, `folder` within the offered one.
    Hello { secret: String, folder: String },
    RootExists,
    CreateRoot,
    Free,
    /// Followed by a listing in the answer.
    List { dir: String },
    /// Everything: a listing for every folder.
    Tree,
    Stat { rel: String },
    /// The answer has the contents, and a byte that tells whether it was still that version at
    /// the end.
    Read { rel: String, version: Option<Version>, at: u64, len: Option<u64> },
    /// Checksum of a file or of one part. `stored` asks what the disk has, not the cache.
    Hash { rel: String, version: Option<Version>, at: u64, len: u64, stored: bool },
    /// A complete file, whose contents follow. The answer comes when it is on the disk.
    Put { rel: String, look: Look, hash: String, over: Option<Version> },
    /// Begin a file that arrives in parts.
    Begin { rel: String, size: u64 },
    /// Go on with it.
    Resume { temp: String, size: u64 },
    /// The contents follow.
    Write { temp: String, at: u64, len: u64 },
    /// Take a part from another file.
    TakeOver { rel: String, version: Version, temp: String, at: u64, len: u64 },
    Flush { temp: String },
    Finish { temp: String, rel: String, look: Look, over: Option<Version> },
    Discard { temp: String },
    Rename { from: String, to: String, replace: bool },
    DeleteFile { rel: String },
    DeleteDir { rel: String },
    CreateDir { rel: String },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Done,
    Welcome { program: String, case_insensitive: bool },
    Yes(bool),
    Item(Option<Item>),
    Number(Option<u64>),
    Text(String),
    /// This many bytes follow.
    Data { len: u64 },
    Failed { kind: Failure, text: String },
}

/// One item of a listing. The names are short because there are many of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    n: String,
    /// `f`ile, `d`irectory or anything else.
    k: char,
    #[serde(default, skip_serializing_if = "is_zero")]
    s: u64,
    #[serde(default)]
    m: i64,
    #[serde(default)]
    a: u32,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl From<Entry> for Item {
    fn from(e: Entry) -> Self {
        let k = match e.kind {
            Kind::File => 'f',
            Kind::Folder => 'd',
            Kind::Special => '?',
        };
        Self { n: e.name, k, s: e.size, m: e.mtime, a: e.attrs }
    }
}

impl From<Item> for Entry {
    fn from(i: Item) -> Self {
        let kind = match i.k {
            'f' => Kind::File,
            'd' => Kind::Folder,
            _ => Kind::Special,
        };
        Entry { name: i.n, kind, size: i.s, mtime: i.m, attrs: i.a, tag: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Device,
    Network,
    Denied,
    Locked,
    Full,
    Missing,
    Stale,
    Other,
}

impl From<&Error> for Answer {
    fn from(e: &Error) -> Self {
        let (kind, text) = match e {
            Error::DeviceNotFound(t) => (Failure::Device, t.store()),
            Error::Network(t) => (Failure::Network, t.store()),
            Error::AccessDenied(p) => (Failure::Denied, p.clone()),
            Error::Locked(p) => (Failure::Locked, p.clone()),
            Error::DiskFull(p) => (Failure::Full, p.clone()),
            Error::NotFound(t) => (Failure::Missing, t.store()),
            Error::Stale(p) => (Failure::Stale, p.clone()),
            Error::Cancelled => (Failure::Other, Error::Cancelled.text().store()),
            Error::Other(t) => (Failure::Other, t.store()),
        };
        Answer::Failed { kind, text }
    }
}

impl Answer {
    /// Turns a failure on the other side into the same error here.
    pub fn check(self) -> Result<Self> {
        let Answer::Failed { kind, text } = self else { return Ok(self) };
        Err(match kind {
            // Its disk is gone, not the connection. Trying again within seconds does not help.
            Failure::Device | Failure::Network => Error::DeviceNotFound(Text::restore(&text)),
            Failure::Denied => Error::AccessDenied(text),
            Failure::Locked => Error::Locked(text),
            Failure::Full => Error::DiskFull(text),
            Failure::Missing => Error::NotFound(Text::restore(&text)),
            Failure::Stale => Error::Stale(text),
            Failure::Other => Error::Other(Text::restore(&text)),
        })
    }
}

/// A broken connection, as an error that is worth another attempt.
pub(crate) fn broken(e: impl std::fmt::Display) -> Error {
    Error::Network(e.to_string().into())
}

pub(crate) async fn send(to: &mut SendStream, message: &impl Serialize) -> Result<()> {
    let text = serde_json::to_vec(message).map_err(broken)?;
    let mut all = Vec::with_capacity(4 + text.len());
    all.extend((text.len() as u32).to_le_bytes());
    all.extend(text);
    to.write_all(&all).await.map_err(broken)
}

pub(crate) async fn receive<T: for<'a> Deserialize<'a>>(from: &mut RecvStream) -> Result<T> {
    let mut len = [0; 4];
    from.read_exact(&mut len).await.map_err(broken)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > LONGEST_MESSAGE {
        return Err(broken("message too long"));
    }
    let mut text = vec![0; len];
    from.read_exact(&mut text).await.map_err(broken)?;
    serde_json::from_slice(&text).map_err(broken)
}

// ---------------------------------------------------------------- who is who

/// What the user copies from the server to the client: the fingerprint of its key and the
/// secret, which are never sent over a line that has not been checked.
#[derive(Clone, PartialEq)]
pub struct Code {
    pub key: [u8; 32],
    pub secret: [u8; 20],
}

impl Code {
    pub fn new(key: &[u8]) -> Result<Self> {
        let mut secret = [0; 20];
        SystemRandom::new().fill(&mut secret).map_err(|_| Error::other(text!("error.internal")))?;
        Ok(Self { key: *blake3::hash(key).as_bytes(), secret })
    }

    pub fn parse(text: &str) -> Result<Self> {
        // It may have been broken into lines on its way.
        let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = URL_SAFE_NO_PAD.decode(text).ok().filter(|b| b.len() == 52);
        let bytes = bytes.ok_or_else(|| Error::other(text!("error.access_code")))?;
        let (key, secret) = bytes.split_at(32);
        Ok(Self { key: key.try_into().expect("32 bytes"), secret: secret.try_into().expect("20 bytes") })
    }

    pub fn secret_text(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.secret)
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&URL_SAFE_NO_PAD.encode([&self.key[..], &self.secret].concat()))
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(default_provider())
}

/// Accepts exactly the server that the access code names.
#[derive(Debug)]
struct Pinned {
    key: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        key: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match blake3::hash(key).as_bytes() == &self.key {
            true => Ok(ServerCertVerified::assertion()),
            false => Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)),
        }
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("only TLS 1.3".into()))
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        key: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let key = SubjectPublicKeyInfoDer::from(key.as_ref());
        verify_tls13_signature_with_raw_key(message, &key, signed, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
    /// The key itself, without a certificate around it.
    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

pub(crate) fn client_config(code: &Code) -> Result<quinn::ClientConfig> {
    let internal = |e: &dyn std::fmt::Display| Error::other(e.to_string());
    let provider = provider();
    let verifier = Arc::new(Pinned { key: code.key, provider: provider.clone() });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| internal(&e))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![PROTOCOL.into()];
    let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls).map_err(|e| internal(&e))?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic));
    config.transport_config(Arc::new(transport()));
    Ok(config)
}

/// Settings of the connection that both sides share.
pub(crate) fn transport() -> TransportConfig {
    let mut t = TransportConfig::default();
    // Fast lines that are long have a lot of data under way.
    t.receive_window(VarInt::from_u32(64 << 20)).stream_receive_window(VarInt::from_u32(16 << 20)).send_window(64 << 20);
    t.max_concurrent_bidi_streams(VarInt::from_u32(256)).max_concurrent_uni_streams(VarInt::from_u32(0));
    t.keep_alive_interval(Some(Duration::from_secs(5)));
    t.max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(30_000))));
    t
}

/// A socket with room for what arrives while the program does something else. One for `[::]`
/// also accepts IPv4.
pub(crate) fn socket(address: SocketAddr) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::for_address(address), Type::DGRAM, Some(Protocol::UDP))?;
    if address.is_ipv6() {
        s.set_only_v6(false)?;
    }
    // Smaller than wanted is slower, but no error.
    let _ = (s.set_recv_buffer_size(8 << 20), s.set_send_buffer_size(8 << 20));
    s.bind(&address.into())?;
    Ok(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_codes_survive_copying() {
        let c = Code::new(b"some key").unwrap();
        let text = c.to_string();
        assert_eq!(text.len(), 70);
        assert!(Code::parse(&format!(" {}\r\n{} ", &text[..30], &text[30..])).unwrap() == c);
        for bad in ["", "abc", &text[1..], &format!("{text}AAAA"), "ä"] {
            assert!(Code::parse(bad).is_err(), "{bad}");
        }
        assert!(Code::new(b"some key").unwrap().secret != c.secret);
    }

    #[test]
    fn errors_arrive_as_what_they_were() {
        for e in [
            Error::AccessDenied("a".into()),
            Error::Locked("b".into()),
            Error::DiskFull("c".into()),
            Error::NotFound("d".into()),
            Error::Stale("e".into()),
            Error::other(text!("error.copy_differs", path = "f")),
        ] {
            let sent = serde_json::to_string(&Answer::from(&e)).unwrap();
            let back = serde_json::from_str::<Answer>(&sent).unwrap().check().unwrap_err();
            assert_eq!(std::mem::discriminant(&back), std::mem::discriminant(&e));
            assert_eq!(back.to_string(), e.to_string());
        }
    }
}
