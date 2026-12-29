use {
    crate::{Error, Request, Result},
    serde::Serialize,
    std::io::{Read, Write},
};

/// Guest vsock endpoint.
pub const PORT: u32 = 7470;
/// Inclusive body limit in bytes, excluding the length prefix.
pub const MAX_REPLY: usize = 64 * 1024 * 1024;

// Both guest listeners reject larger frames without consuming the body.
const MAX_REQUEST: usize = 1024 * 1024;

/// Read one frame and leave any following bytes for the caller.
pub fn read_reply(mut stream: impl Read) -> Result<Vec<u8>> {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header) as usize;
    if size > MAX_REPLY {
        return Err(Error::TooLarge(size));
    }
    let mut data = vec![0; size];
    stream.read_exact(&mut data)?;
    Ok(data)
}

/// Exchange a single request and reply on an already connected stream.
/// Pass the returned bytes to [crate::parse] to check for refusal.
pub fn exchange(stream: impl Read + Write, request: &Request) -> Result<Vec<u8>> {
    exchange_with_auth(stream, request, None)
}

#[derive(Serialize)]
struct Authenticated<'a> {
    #[serde(flatten)]
    request: &'a Request,
    auth: &'a str,
}

/// Add the listener's token at the top level when supplied. The caller sets
/// deadlines and owns authentication policy. This function never retries.
pub fn exchange_with_auth(
    mut stream: impl Read + Write,
    request: &Request,
    auth: Option<&str>,
) -> Result<Vec<u8>> {
    let data = match auth {
        None => serde_json::to_vec(request)?,
        // Authenticated hosts historically serialize a JSON map in key order.
        Some(auth) => serde_json::to_vec(&serde_json::to_value(Authenticated { request, auth })?)?,
    };
    if data.len() > MAX_REQUEST {
        return Err(Error::TooLarge(data.len()));
    }
    let size = data.len() as u32;
    stream.write_all(&size.to_be_bytes())?;
    stream.write_all(&data)?;
    stream.flush()?;
    read_reply(stream)
}
