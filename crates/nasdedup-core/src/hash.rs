//! Whole-file hashing: SHA-256 for identity, CRC32 for matching archive members
//! by their stored checksum, and a content sniff of the first block, all in one
//! streaming pass.

use std::io::{self, Read};

use sha2::{Digest, Sha256};

/// Read size for hashing. Large enough for sequential throughput on spinning disks.
const BLOCK: usize = 1 << 20;

/// How much of the head the type sniffer sees.
pub const SNIFF_LEN: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashResult {
    pub sha256: [u8; 32],
    pub crc32: u32,
    pub bytes: u64,
    pub detected_type: Option<String>,
}

/// Hash a stream to its end.
pub fn hash_reader(src: impl Read) -> io::Result<HashResult> {
    hash_reader_with(src, &mut |_| {})
}

/// Hash a stream to its end and show each block to `each` on the way, so that whoever else needs
/// the bytes does not have to read them again.
pub fn hash_reader_with(mut src: impl Read, each: &mut dyn FnMut(&[u8])) -> io::Result<HashResult> {
    let mut sha = Sha256::new();
    let mut crc = crc32fast::Hasher::new();
    let mut buf = vec![0u8; BLOCK];
    let mut bytes = 0u64;
    let mut detected_type = None;
    loop {
        let n = read_full(&mut src, &mut buf)?;
        if n == 0 {
            break;
        }
        if bytes == 0 {
            detected_type = sniff(&buf[..n.min(SNIFF_LEN)]);
        }
        // First, so that it can work on this block while we hash it.
        each(&buf[..n]);
        sha.update(&buf[..n]);
        crc.update(&buf[..n]);
        bytes += n as u64;
        if n < buf.len() {
            break;
        }
    }
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(&sha.finalize());
    Ok(HashResult {
        sha256,
        crc32: crc.finalize(),
        bytes,
        detected_type,
    })
}

/// The media type of a file from its first bytes, or `None` for an empty head.
pub fn sniff(head: &[u8]) -> Option<String> {
    if head.is_empty() {
        return None;
    }
    Some(
        file_format::FileFormat::from_bytes(head)
            .media_type()
            .to_string(),
    )
}

/// Read the head of a stream for [`sniff`], without hashing.
pub fn sniff_reader(mut src: impl Read) -> io::Result<Option<String>> {
    let mut buf = vec![0u8; SNIFF_LEN];
    let n = read_full(&mut src, &mut buf)?;
    Ok(sniff(&buf[..n]))
}

// Fill `buf` unless the stream ends first, so a short read is never mistaken for EOF.
pub(crate) fn read_full(src: &mut (impl Read + ?Sized), buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match src.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        let r = hash_reader(&b"abc"[..]).unwrap();
        assert_eq!(
            hex(&r.sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(r.crc32, 0x3524_41c2);
        assert_eq!(r.bytes, 3);
    }

    #[test]
    fn an_empty_stream_hashes_and_has_no_type() {
        let r = hash_reader(&b""[..]).unwrap();
        assert_eq!(
            hex(&r.sha256),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(r.detected_type, None);
    }

    #[test]
    fn a_stream_longer_than_one_block_is_hashed_whole() {
        let data = vec![7u8; BLOCK * 2 + 123];
        let whole = hash_reader(&data[..]).unwrap();
        assert_eq!(whole.bytes, data.len() as u64);
        let mut sha = Sha256::new();
        sha.update(&data);
        assert_eq!(&whole.sha256[..], &sha.finalize()[..]);
    }

    #[test]
    fn a_png_head_is_recognised_by_content() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        assert_eq!(sniff(png).as_deref(), Some("image/png"));
    }
}
