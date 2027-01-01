use url::{Host, Url};

use crate::{Error, Result};

pub(crate) fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(addr)) => addr.is_loopback(),
        Some(Host::Ipv6(addr)) => addr.is_loopback(),
        Some(Host::Domain("localhost")) => true,
        _ => false,
    }
}

/// Normalize an API root for comparison and credential binding. The host
/// must still apply its network policy and refuse redirects before sending.
pub fn normalize_base_url(input: &str) -> Result<String> {
    let input = input.trim();
    if input.chars().any(char::is_control) || input.contains('\\') {
        return Err(Error::InvalidBaseUrl);
    }
    let url = Url::parse(input).map_err(|_| Error::InvalidBaseUrl)?;
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && loopback(&url)))
    {
        return Err(Error::InvalidBaseUrl);
    }
    let path = url.path().trim_end_matches('/').to_ascii_lowercase();
    if path.ends_with("/chat/completions") || path.ends_with("/responses") {
        return Err(Error::CompletionEndpoint);
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}
