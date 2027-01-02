//! Attachment bytes, named by what they are rather than where they came from.

use {
    serde::{Deserialize, Serialize},
    sha2::{Digest, Sha256},
    std::{
        fmt,
        io::{self, Read},
        str::FromStr,
    },
};

/// The length and SHA-256 of an attachment's bytes, which also names its
/// snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    len: u64,
    sha256: Sha,
}

impl Content {
    /// Digests everything `reader` yields, 64 KiB at a time. Blocking: in
    /// async code, feed a [`ContentHasher`] instead.
    pub fn read(mut reader: impl Read) -> io::Result<Self> {
        let mut hasher = ContentHasher::default();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => return Ok(hasher.finish()),
                Ok(count) => hasher.update(chunk.get(..count).unwrap_or_default()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
                Err(error) => return Err(error),
            }
        }
    }

    /// Digests bytes that are already in memory.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = ContentHasher::default();
        hasher.update(bytes);
        hasher.finish()
    }

    #[must_use]
    pub fn len(self) -> u64 {
        self.len
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub fn sha256(self) -> [u8; 32] {
        self.sha256.0
    }
}

/// Digests an attachment as it is copied into its snapshot, so its bytes
/// are never all in memory.
#[derive(Clone, Default)]
pub struct ContentHasher {
    len: u64,
    hash: Sha256,
}

impl ContentHasher {
    pub fn update(&mut self, chunk: &[u8]) {
        self.len += chunk.len() as u64;
        self.hash.update(chunk);
    }

    #[must_use]
    pub fn finish(self) -> Content {
        Content {
            len: self.len,
            sha256: Sha(self.hash.finalize().into()),
        }
    }
}

/// Reads stored bytes and fails with [`io::ErrorKind::InvalidData`], instead
/// of ending, if they are not the ones `expected` names. A hard reset can
/// leave a snapshot short or damaged. Act on the bytes only once this ended.
pub struct VerifiedReader<R> {
    inner: R,
    hasher: ContentHasher,
    expected: Content,
}

impl<R: Read> VerifiedReader<R> {
    pub fn new(inner: R, expected: Content) -> Self {
        Self {
            inner,
            hasher: ContentHasher::default(),
            expected,
        }
    }
}

impl<R: Read> Read for VerifiedReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let count = self.inner.read(buffer)?;
        if count == 0 && self.hasher.clone().finish() != self.expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.hasher.update(buffer.get(..count).unwrap_or_default());
        Ok(count)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidDigest {
    #[error("The digest is not 64 lowercase hexadecimal digits")]
    Hex,
    #[error("The fingerprint has an unknown version")]
    Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub(super) struct Sha(pub(super) [u8; 32]);

impl fmt::Display for Sha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for Sha {
    type Err = InvalidDigest;

    fn from_str(text: &str) -> Result<Self, InvalidDigest> {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(InvalidDigest::Hex),
        };
        let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
            return Err(InvalidDigest::Hex);
        };
        let bytes = pairs
            .iter()
            .map(|[high, low]| Ok(digit(*high)? << 4 | digit(*low)?))
            .collect::<Result<Vec<u8>, InvalidDigest>>()?;
        bytes.try_into().map(Self).map_err(|_| InvalidDigest::Hex)
    }
}

impl TryFrom<String> for Sha {
    type Error = InvalidDigest;

    fn try_from(text: String) -> Result<Self, InvalidDigest> {
        text.parse()
    }
}

impl From<Sha> for String {
    fn from(sha: Sha) -> Self {
        sha.to_string()
    }
}
