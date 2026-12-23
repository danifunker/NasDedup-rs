//! The encrypted connection between an agent and its hub (docs/PLAN.md, decision D2). Begun from
//! MiSTerKVMS's `secure.rs`, and gone its own way since.
//!
//! - The hub has a permanent key pair, its [`Identity`].
//! - **Pairing.** The hub makes a one-time [`Code`] of 100 random bits, which the user carries
//!   to the agent. Both use it as the key of a Noise `NNpsk0` handshake, so whoever
//!   does not know the code can neither pose as the hub nor join it, and learns nothing.
//!   Inside, the agent is given the hub's public key and a [`DeviceKey`] of its own.
//! - **Every later connection** is a Noise `NKpsk0` handshake with that key and the hub's public
//!   key: each side proves itself, and each connection has fresh session keys. The
//!   agent only says the ID of its key in the clear, which is random.
//!
//! A [`Channel`] then carries messages: JSON, compressed, in encrypted pieces of up to 64 KiB.
//! What a message may take is limited on both sides, since even a paired machine may be broken.

use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};

/// The port a hub takes agents on, unless told otherwise.
pub const PORT: u16 = 8425;

const MAGIC: &[u8; 4] = b"NDDP";
const VERSION: u8 = 1;
const PAIRING: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
const PAIRED: &str = "Noise_NKpsk0_25519_ChaChaPoly_BLAKE2s";

/// The largest message of the Noise protocol, and what of it is ours.
const PIECE: usize = 65535;
const ROOM: usize = PIECE - 16;

/// A message on the wire, and unpacked.
const MOST_PACKED: usize = 128 << 20;
const MOST: u64 = 512 << 20;

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    getrandom::fill(&mut out).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    Ok(out)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// 32 bytes that are never printed, and in a file are in hex.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret([u8; 32]);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex(&self.0))
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        unhex(&text)
            .map(Secret)
            .ok_or_else(|| serde::de::Error::custom("not a key"))
    }
}

/// The hub's permanent key pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    private: Secret,
    public: Secret,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let pair = Builder::new(PAIRED.parse()?).generate_keypair()?;
        let key = |bytes: Vec<u8>| {
            let bytes = bytes.try_into();
            bytes.map(Secret).ok().context("a key of the wrong length")
        };
        Ok(Identity {
            private: key(pair.private)?,
            public: key(pair.public)?,
        })
    }

    /// What an agent remembers the hub by.
    pub fn public(&self) -> Secret {
        self.public.clone()
    }
}

/// An agent's own key, as the hub issued it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceKey {
    /// Says which key it is; not a secret.
    pub id: String,
    pub key: Secret,
}

impl DeviceKey {
    pub fn generate() -> Result<Self> {
        Ok(DeviceKey {
            id: hex(&random::<16>()?),
            key: Secret(random()?),
        })
    }
}

/// A one-time code for pairing: 20 letters and digits, those that look alike left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code([u8; 20]);

const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

impl Code {
    pub fn generate() -> Result<Self> {
        // 256 is a multiple of 32, so every letter is as likely.
        let pick = |b: u8| LETTERS[b as usize % LETTERS.len()];
        Ok(Code(random::<20>()?.map(pick)))
    }

    /// As it was typed: small letters, spaces and dashes do not matter.
    pub fn parse(text: &str) -> Option<Self> {
        let letters: Vec<u8> = text
            .bytes()
            .filter(|b| !matches!(b, b'-' | b' '))
            .map(|b| b.to_ascii_uppercase())
            .collect();
        let known = letters.iter().all(|b| LETTERS.contains(b));
        letters.try_into().ok().filter(|_| known).map(Code)
    }

    fn key(&self) -> [u8; 32] {
        let mut sha = Sha256::new();
        sha.update(b"nasdedup pairing 1");
        sha.update(self.0);
        sha.finalize().into()
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<_> = self.0.chunks(4).map(String::from_utf8_lossy).collect();
        f.write_str(&parts.join("-"))
    }
}

fn write_piece(to: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let len = u16::try_from(data.len()).map_err(io::Error::other)?;
    to.write_all(&[&len.to_be_bytes()[..], data].concat())
}

fn read_piece(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0; 2];
    from.read_exact(&mut len)?;
    let mut out = vec![0; u16::from_be_bytes(len) as usize];
    from.read_exact(&mut out)?;
    Ok(out)
}

/// What a connection opens with, in the clear.
fn opening(id: Option<&[u8; 16]>) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.push(VERSION);
    out.push(id.is_some().into());
    out.extend(id.unwrap_or(&[0; 16]));
    out
}

/// An encrypted connection.
pub struct Channel<S> {
    stream: S,
    noise: TransportState,
}

impl<S: Read + Write> Channel<S> {
    fn open(mut stream: S, mut noise: HandshakeState, first: bool) -> Result<Self> {
        let mut buf = vec![0; PIECE];
        for turn in 0..2 {
            if (turn == 0) == first {
                let n = noise.write_message(&[], &mut buf)?;
                write_piece(&mut stream, &buf[..n])?;
                stream.flush()?;
            } else {
                let piece = read_piece(&mut stream)?;
                noise.read_message(&piece, &mut buf)?;
            }
        }
        Ok(Channel {
            stream,
            noise: noise.into_transport_mode()?,
        })
    }

    pub fn send(&mut self, message: &impl Serialize) -> Result<()> {
        let packed = zstd::encode_all(&serde_json::to_vec(message)?[..], 3)?;
        if packed.len() > MOST_PACKED {
            bail!("a message is too large");
        }
        let len = (packed.len() as u32).to_be_bytes();
        let mut buf = vec![0; PIECE];
        for piece in [&len[..], &packed].concat().chunks(ROOM) {
            let n = self.noise.write_message(piece, &mut buf)?;
            write_piece(&mut self.stream, &buf[..n])?;
        }
        Ok(self.stream.flush()?)
    }

    pub fn receive<T: DeserializeOwned>(&mut self) -> Result<T> {
        let mut first = self.piece()?;
        if first.len() < 4 {
            bail!("a message without a length");
        }
        let mut packed = first.split_off(4);
        let len = u32::from_be_bytes([first[0], first[1], first[2], first[3]]) as usize;
        if len > MOST_PACKED {
            bail!("a message is too large");
        }
        while packed.len() < len {
            let piece = self.piece()?;
            if piece.is_empty() {
                bail!("a message was cut short");
            }
            packed.extend(piece);
        }
        let mut text = Vec::new();
        let unpacked = zstd::Decoder::new(&packed[..])?;
        unpacked.take(MOST + 1).read_to_end(&mut text)?;
        if text.len() as u64 > MOST {
            bail!("a message is too large");
        }
        Ok(serde_json::from_slice(&text)?)
    }

    fn piece(&mut self) -> Result<Vec<u8>> {
        let piece = read_piece(&mut self.stream)?;
        let mut out = vec![0; piece.len()];
        let n = self.noise.read_message(&piece, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn stream(&self) -> &S {
        &self.stream
    }
}

/// The agent's side of pairing.
pub fn pair<S: Read + Write>(mut stream: S, code: &Code) -> Result<Channel<S>> {
    let opening = opening(None);
    stream.write_all(&opening)?;
    let noise = Builder::new(PAIRING.parse()?)
        .prologue(&opening)?
        .psk(0, &code.key())?
        .build_initiator()?;
    // A hub that has no such code hangs up, since it cannot say so in private.
    Channel::open(stream, noise, true)
        .context("the hub did not accept this code; it may be mistyped, used or too old")
}

/// The agent's side of every later connection.
pub fn connect<S: Read + Write>(
    mut stream: S,
    hub: &Secret,
    device: &DeviceKey,
) -> Result<Channel<S>> {
    let id = unhex(&device.id).context("the key's ID is damaged")?;
    let opening = opening(Some(&id));
    stream.write_all(&opening)?;
    let noise = Builder::new(PAIRED.parse()?)
        .prologue(&opening)?
        .psk(0, &device.key.0)?
        .remote_public_key(&hub.0)?
        .build_initiator()?;
    Channel::open(stream, noise, true)
        .context("the hub does not know this computer any more; pair it again")
}

/// Whom a connection says it is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    Pairing,
    /// The ID of its key.
    Paired(String),
}

/// The hub's side: read who calls, then [`Knock::accept_pairing`] or [`Knock::accept`].
pub struct Knock<S> {
    stream: S,
    opening: Vec<u8>,
    pub caller: Caller,
}

impl<S: Read + Write> Knock<S> {
    pub fn hear(mut stream: S) -> Result<Self> {
        let mut said = [0; 22];
        stream.read_exact(&mut said)?;
        if &said[..4] != MAGIC {
            bail!("not an agent");
        }
        if said[4] != VERSION {
            bail!("an agent of another version ({})", said[4]);
        }
        let caller = match said[5] {
            0 => Caller::Pairing,
            _ => Caller::Paired(hex(&said[6..])),
        };
        Ok(Knock {
            stream,
            opening: said.to_vec(),
            caller,
        })
    }

    pub fn accept_pairing(self, code: &Code) -> Result<Channel<S>> {
        let noise = Builder::new(PAIRING.parse()?)
            .prologue(&self.opening)?
            .psk(0, &code.key())?
            .build_responder()?;
        Channel::open(self.stream, noise, false)
    }

    pub fn accept(self, identity: &Identity, device: &DeviceKey) -> Result<Channel<S>> {
        let noise = Builder::new(PAIRED.parse()?)
            .prologue(&self.opening)?
            .psk(0, &device.key.0)?
            .local_private_key(&identity.private.0)?
            .build_responder()?;
        Channel::open(self.stream, noise, false)
    }
}

/// Written whole and then put in place, and for this account of the system only.
pub fn write_private(path: &Path, text: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("new");
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    file.write_all(text)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A connection that remembers every byte it carried.
    struct Tapped(TcpStream, Arc<Mutex<Vec<u8>>>);

    impl Read for Tapped {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.lock().unwrap().extend(&buf[..n]);
            Ok(n)
        }
    }

    impl Write for Tapped {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.0.write(buf)?;
            self.1.lock().unwrap().extend(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    fn both() -> (Tapped, TcpStream, Arc<Mutex<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let here = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let tap = Arc::new(Mutex::new(Vec::new()));
        let there = listener.accept().unwrap().0;
        (Tapped(here, Arc::clone(&tap)), there, tap)
    }

    // Milestone 5: "No connection carries index data in the clear".
    #[test]
    fn a_paired_agent_talks_to_its_hub_and_nobody_can_listen() {
        let (identity, key) = (
            Identity::generate().unwrap(),
            DeviceKey::generate().unwrap(),
        );
        let (here, there, tap) = both();
        // Larger than one piece of the protocol, and hard to compress.
        let long: Vec<String> = (0..9000)
            .map(|i| hex(&Sha256::digest([i as u8, 7])))
            .collect();
        let (theirs, sent) = (identity.clone(), long.clone());
        let known = key.clone();
        let hub = std::thread::spawn(move || {
            let knock = Knock::hear(there).unwrap();
            assert_eq!(knock.caller, Caller::Paired(known.id.clone()));
            let mut channel = knock.accept(&theirs, &known).unwrap();
            let heard: Vec<String> = channel.receive().unwrap();
            assert_eq!(heard, sent);
            channel.send(&"thanks for holiday.jpg").unwrap();
        });
        let mut channel = connect(here, &identity.public(), &key).unwrap();
        channel.send(&long).unwrap();
        let answer: String = channel.receive().unwrap();
        assert_eq!(answer, "thanks for holiday.jpg");
        hub.join().unwrap();
        let wire = tap.lock().unwrap();
        for secret in [&b"holiday"[..], long[0].as_bytes(), &key.key.0] {
            assert!(!wire.windows(secret.len()).any(|w| w == secret));
        }
    }

    #[test]
    fn a_wrong_code_key_or_hub_gets_nowhere() {
        let (identity, key) = (
            Identity::generate().unwrap(),
            DeviceKey::generate().unwrap(),
        );
        let answer = |there, with: Option<DeviceKey>| {
            let theirs = identity.clone();
            std::thread::spawn(move || {
                let knock = Knock::hear(there).unwrap();
                let met = match with {
                    Some(key) => knock.accept(&theirs, &key),
                    None => knock.accept_pairing(&Code::generate().unwrap()),
                };
                assert!(met.is_err());
            })
        };
        let (here, there, _) = both();
        let hub = answer(there, None);
        assert!(pair(here, &Code::generate().unwrap()).is_err());
        hub.join().unwrap();
        let (here, there, _) = both();
        let hub = answer(there, Some(DeviceKey::generate().unwrap()));
        assert!(connect(here, &identity.public(), &key).is_err());
        hub.join().unwrap();
        // Another machine that poses as the hub, even with the right device key.
        let (here, there, _) = both();
        let hub = answer(there, Some(key.clone()));
        let other = Identity::generate().unwrap();
        assert!(connect(here, &other.public(), &key).is_err());
        hub.join().unwrap();
    }

    #[test]
    fn a_code_can_be_typed_carelessly() {
        let code = Code::generate().unwrap();
        let shown = code.to_string();
        assert_eq!(shown.len(), 24);
        let typed = format!(" {} ", shown.to_lowercase().replace('-', " "));
        assert_eq!(Code::parse(&typed), Some(code));
        for bad in ["", "ABCD", "0000-0000-0000-0000-0000"] {
            assert_eq!(Code::parse(bad), None);
        }
    }

    #[test]
    fn a_secret_is_not_printed_and_survives_a_file() {
        let key = DeviceKey::generate().unwrap();
        let shown = format!("{key:?}");
        assert!(!shown.contains(&hex(&key.key.0)), "{shown}");
        let text = serde_json::to_string(&key).unwrap();
        assert_eq!(serde_json::from_str::<DeviceKey>(&text).unwrap(), key);
    }
}
