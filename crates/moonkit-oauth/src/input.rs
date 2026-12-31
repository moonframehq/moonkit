use {
    crate::{Error, JsonError, Result},
    serde::de::DeserializeOwned,
};

/// Maximum bytes accepted in an OAuth response or Google client file.
pub const MAX_JSON_BYTES: usize = 1024 * 1024;

/// Maximum bytes accepted in a loopback request target, including the query.
pub const MAX_TARGET_BYTES: usize = 16 * 1024;

pub(crate) fn json<T: DeserializeOwned>(bytes: &[u8], error: fn(JsonError) -> Error) -> Result<T> {
    if bytes.len() > MAX_JSON_BYTES {
        return Err(Error::TooLarge);
    }
    serde_json::from_slice(bytes).map_err(|cause| error(cause.into()))
}

pub(crate) fn reply<T: DeserializeOwned>(status: u16, body: &[u8]) -> Result<T> {
    if !(200..300).contains(&status) {
        return Err(Error::refused(status, body));
    }
    json(body, Error::Reply)
}
