//! Single-stream compression codecs: recognise one from its magic bytes and
//! wrap a reader in the matching decoder. Streaming only; nothing is buffered
//! beyond what the decoder itself needs.

use std::io::Read;

use anyhow::{bail, Result};
use nasdedup_core::handler::Confidence;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::Gzip => "gzip",
            Codec::Bzip2 => "bzip2",
            Codec::Xz => "xz",
            Codec::Zstd => "zstd",
        }
    }

    /// Whether this build can decode the codec (its cargo feature is on).
    pub fn available(self) -> bool {
        match self {
            Codec::Gzip => cfg!(feature = "gzip"),
            Codec::Bzip2 => cfg!(feature = "bzip2"),
            Codec::Xz => cfg!(feature = "xz"),
            Codec::Zstd => cfg!(feature = "zstd"),
        }
    }
}

/// The codec a stream starts with, by content; the name only raises a `Maybe`.
pub fn sniff(head: &[u8], name: &str) -> (Option<Codec>, Confidence) {
    let by_magic = if head.starts_with(&[0x1f, 0x8b]) {
        Some(Codec::Gzip)
    } else if head.starts_with(b"BZh") {
        Some(Codec::Bzip2)
    } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        Some(Codec::Xz)
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Some(Codec::Zstd)
    } else {
        None
    };
    if by_magic.is_some() {
        return (by_magic, Confidence::Yes);
    }
    let lower = name.to_ascii_lowercase();
    let by_name = [
        (".gz", Codec::Gzip),
        (".tgz", Codec::Gzip),
        (".bz2", Codec::Bzip2),
        (".xz", Codec::Xz),
        (".zst", Codec::Zstd),
    ]
    .iter()
    .find(|(ext, _)| lower.ends_with(ext))
    .map(|(_, c)| *c);
    match by_name {
        Some(c) => (Some(c), Confidence::Maybe),
        None => (None, Confidence::No),
    }
}

/// Wrap `src` in a decoder for `codec`.
pub fn decoder<'a>(codec: Codec, src: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    match codec {
        #[cfg(feature = "gzip")]
        Codec::Gzip => Ok(Box::new(flate2::read::MultiGzDecoder::new(src))),
        #[cfg(feature = "bzip2")]
        Codec::Bzip2 => Ok(Box::new(bzip2::read::MultiBzDecoder::new(src))),
        #[cfg(feature = "xz")]
        Codec::Xz => Ok(Box::new(liblzma::read::XzDecoder::new_multi_decoder(src))),
        #[cfg(feature = "zstd")]
        Codec::Zstd => Ok(Box::new(zstd::stream::read::Decoder::new(src)?)),
        #[allow(unreachable_patterns)]
        other => {
            // Only reached when a feature is off; the source is dropped unread.
            drop(src);
            bail!("{} support was not built into this binary", other.name())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const PLAIN: &[u8] = b"the same bytes through every codec, the same bytes through every codec";

    fn round_trip(codec: Codec, packed: Vec<u8>) {
        assert_eq!(sniff(&packed, "x.bin"), (Some(codec), Confidence::Yes));
        let mut out = Vec::new();
        decoder(codec, &packed[..])
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, PLAIN);
    }

    #[cfg(feature = "gzip")]
    #[test]
    fn gzip() {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(PLAIN).unwrap();
        round_trip(Codec::Gzip, enc.finish().unwrap());
    }

    #[cfg(feature = "bzip2")]
    #[test]
    fn bzip2() {
        let mut enc = ::bzip2::write::BzEncoder::new(Vec::new(), ::bzip2::Compression::default());
        enc.write_all(PLAIN).unwrap();
        round_trip(Codec::Bzip2, enc.finish().unwrap());
    }

    #[cfg(feature = "xz")]
    #[test]
    fn xz() {
        let mut enc = liblzma::write::XzEncoder::new(Vec::new(), 6);
        enc.write_all(PLAIN).unwrap();
        round_trip(Codec::Xz, enc.finish().unwrap());
    }

    #[cfg(feature = "zstd")]
    #[test]
    fn zstd() {
        round_trip(Codec::Zstd, ::zstd::encode_all(PLAIN, 3).unwrap());
    }

    #[test]
    fn the_name_alone_is_only_a_maybe() {
        assert_eq!(
            sniff(b"plain text", "notes.txt.gz"),
            (Some(Codec::Gzip), Confidence::Maybe)
        );
        assert_eq!(sniff(b"plain text", "notes.txt"), (None, Confidence::No));
    }
}
