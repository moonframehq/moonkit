use {
    crate::{Error, Result},
    serde::{Deserialize, Serialize},
};

/// Encoded screenshot and declared pixel dimensions. Validate after decoding.
#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct Picture {
    /// Standard base64 retained for forwarding to the model.
    pub png: String,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// Require the decoded PNG header to match both dimensions before use.
    /// This checks only the header prefix described by [png_size].
    pub fn validate_png(&self, decoded: &[u8]) -> Result<()> {
        match png_size(decoded) {
            Some(size) if size == (self.width, self.height) => Ok(()),
            _ => Err(Error::NotPng),
        }
    }
}

/// Read the first 24 bytes, checking the signature, 13-byte IHDR marker and
/// per-axis bounds (1 through 16,384). No CRC, pixel or file integrity check.
#[must_use]
pub fn png_size(decoded: &[u8]) -> Option<(u32, u32)> {
    let dimensions = decoded.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let (width, rest) = dimensions.split_first_chunk::<4>()?;
    let height = rest.first_chunk::<4>()?;
    match (u32::from_be_bytes(*width), u32::from_be_bytes(*height)) {
        size @ (1..=16_384, 1..=16_384) => Some(size),
        _ => None,
    }
}
