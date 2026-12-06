use crate::{Hello, HelloReply, ServerMsg, keys};
use anyhow::{Context, Result, bail};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::Aead};
use hkdf::Hkdf;
use serde::{Serialize, de::DeserializeOwned};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::{
    io::{Read, Write},
    net::TcpStream,
};

const MAX_FRAME: usize = 64 * 1024 * 1024;

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    rand::fill(&mut b[..]);
    b
}

// ---------- plain (pre-handshake) framing ----------

fn write_plain<T: Serialize>(s: &mut TcpStream, msg: &T) -> Result<()> {
    let data = postcard::to_stdvec(msg)?;
    s.write_all(&(data.len() as u32).to_be_bytes())?;
    s.write_all(&data)?;
    Ok(())
}

fn read_plain<T: DeserializeOwned>(s: &mut TcpStream) -> Result<T> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > 4096 {
        bail!("handshake message too large");
    }
    let mut buf = vec![0u8; len];
    s.read_exact(&mut buf)?;
    Ok(postcard::from_bytes(&buf)?)
}

// ---------- encrypted channel ----------

struct Half {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl Half {
    fn new(key: [u8; 32]) -> Self {
        Self { cipher: ChaCha20Poly1305::new((&key).into()), counter: 0 }
    }
    fn nonce(&mut self) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        n
    }
}

pub struct SecureWriter {
    stream: TcpStream,
    half: Half,
}

pub struct SecureReader {
    stream: TcpStream,
    half: Half,
}

impl SecureWriter {
    pub fn send_raw(&mut self, data: &[u8]) -> Result<()> {
        let nonce = self.half.nonce();
        let ct = self
            .half
            .cipher
            .encrypt((&nonce).into(), data)
            .map_err(|_| anyhow::anyhow!("encrypt failed"))?;
        self.stream.write_all(&(ct.len() as u32).to_be_bytes())?;
        self.stream.write_all(&ct)?;
        Ok(())
    }
    pub fn send<T: Serialize>(&mut self, msg: &T) -> Result<()> {
        self.send_raw(&postcard::to_stdvec(msg)?)
    }
}

impl SecureReader {
    pub fn recv_raw(&mut self) -> Result<Vec<u8>> {
        let mut len = [0u8; 4];
        self.stream.read_exact(&mut len)?;
        let len = u32::from_be_bytes(len) as usize;
        if len > MAX_FRAME {
            bail!("frame too large");
        }
        let mut ct = vec![0u8; len];
        self.stream.read_exact(&mut ct)?;
        let nonce = self.half.nonce();
        self.half
            .cipher
            .decrypt((&nonce).into(), ct.as_slice())
            .map_err(|_| anyhow::anyhow!("decryption failed (wrong PIN/token or tampering)"))
    }
    pub fn recv<T: DeserializeOwned>(&mut self) -> Result<T> {
        Ok(postcard::from_bytes(&self.recv_raw()?)?)
    }
}

/// Split a shared secret into the two per-direction keys.
fn derive(secret: &[u8], salt: &[u8]) -> ([u8; 32], [u8; 32]) {
    let hk = Hkdf::<Sha256>::new(Some(salt), secret);
    let mut c2h = [0u8; 32];
    let mut h2c = [0u8; 32];
    hk.expand(b"lanview c2h", &mut c2h).unwrap();
    hk.expand(b"lanview h2c", &mut h2c).unwrap();
    (c2h, h2c)
}

fn channel(stream: TcpStream, send_key: [u8; 32], recv_key: [u8; 32]) -> Result<(SecureReader, SecureWriter)> {
    let r = SecureReader { stream: stream.try_clone()?, half: Half::new(recv_key) };
    let w = SecureWriter { stream, half: Half::new(send_key) };
    Ok((r, w))
}

// ---------- client side ----------

pub struct ClientSession {
    pub reader: SecureReader,
    pub writer: SecureWriter,
}

pub fn client_connect_pin(mut stream: TcpStream, pin: &str) -> Result<ClientSession> {
    let (state, msg) = Spake2::<Ed25519Group>::start_a(
        &Password::new(pin.as_bytes()),
        &Identity::new(b"lanview-viewer"),
        &Identity::new(b"lanview-host"),
    );
    write_plain(&mut stream, &Hello::Pair { spake: msg })?;
    let reply: HelloReply = read_plain(&mut stream)?;
    let host_msg = match reply {
        HelloReply::Pair { spake } => spake,
        HelloReply::Rejected(why) => bail!("host rejected: {why}"),
        _ => bail!("unexpected reply"),
    };
    let secret = state.finish(&host_msg).map_err(|e| anyhow::anyhow!("pake: {e:?}"))?;
    let (c2h, h2c) = derive(&secret, b"lanview pair");
    finish_client(stream, c2h, h2c)
}

pub fn client_connect_token(mut stream: TcpStream, id: [u8; 16], token: [u8; 32]) -> Result<ClientSession> {
    let nonce_c = random::<16>();
    write_plain(&mut stream, &Hello::Token { id, nonce: nonce_c })?;
    let nonce_h = match read_plain::<HelloReply>(&mut stream)? {
        HelloReply::Token { nonce } => nonce,
        HelloReply::Rejected(why) => bail!("host rejected: {why}"),
        _ => bail!("unexpected reply"),
    };
    let salt = [nonce_c, nonce_h].concat();
    let (c2h, h2c) = derive(&token, &salt);
    finish_client(stream, c2h, h2c)
}

fn finish_client(stream: TcpStream, c2h: [u8; 32], h2c: [u8; 32]) -> Result<ClientSession> {
    let (mut reader, mut writer) = channel(stream, c2h, h2c)?;
    writer.send_raw(b"viewer-ok")?;
    let proof = reader.recv_raw().context("host did not accept our proof (wrong PIN?)")?;
    if proof != b"host-ok" {
        bail!("bad host proof");
    }
    Ok(ClientSession { reader, writer })
}

// ---------- host side ----------

pub struct HostSession {
    pub reader: SecureReader,
    pub writer: SecureWriter,
    pub paired_now: bool,
}

/// Run the handshake for one incoming connection.
/// `pin` is `None` when PIN pairing is currently locked out.
pub fn host_accept(mut stream: TcpStream, pin: Option<&str>) -> Result<HostSession> {
    let hello: Hello = read_plain(&mut stream)?;
    match hello {
        Hello::Pair { spake } => {
            let Some(pin) = pin else {
                write_plain(&mut stream, &HelloReply::Rejected("too many wrong PINs, try later".into()))?;
                bail!("pairing locked out");
            };
            let (state, msg) = Spake2::<Ed25519Group>::start_b(
                &Password::new(pin.as_bytes()),
                &Identity::new(b"lanview-viewer"),
                &Identity::new(b"lanview-host"),
            );
            write_plain(&mut stream, &HelloReply::Pair { spake: msg })?;
            let secret = state.finish(&spake).map_err(|e| anyhow::anyhow!("pake: {e:?}"))?;
            let (c2h, h2c) = derive(&secret, b"lanview pair");
            let (mut reader, mut writer) = finish_host(stream, c2h, h2c)?;
            // Pairing succeeded: hand out a token for passwordless reconnects.
            let id = random::<16>();
            let token = random::<32>();
            keys::add_host_token(id, token)?;
            writer.send(&ServerMsg::NewToken { id, token })?;
            let _ = &mut reader;
            Ok(HostSession { reader, writer, paired_now: true })
        }
        Hello::Token { id, nonce } => {
            let Some((_, token)) = keys::load_host_tokens().into_iter().find(|(i, _)| *i == id) else {
                write_plain(&mut stream, &HelloReply::Rejected("unknown device, pair with the PIN".into()))?;
                bail!("unknown token id");
            };
            let nonce_h = random::<16>();
            write_plain(&mut stream, &HelloReply::Token { nonce: nonce_h })?;
            let salt = [nonce, nonce_h].concat();
            let (c2h, h2c) = derive(&token, &salt);
            let (reader, writer) = finish_host(stream, c2h, h2c)?;
            Ok(HostSession { reader, writer, paired_now: false })
        }
    }
}

fn finish_host(stream: TcpStream, c2h: [u8; 32], h2c: [u8; 32]) -> Result<(SecureReader, SecureWriter)> {
    let (mut reader, mut writer) = channel(stream, h2c, c2h)?;
    let proof = reader.recv_raw()?; // fails here if the PIN/token was wrong
    if proof != b"viewer-ok" {
        bail!("bad viewer proof");
    }
    writer.send_raw(b"host-ok")?;
    Ok((reader, writer))
}
