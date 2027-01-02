const OPEN: &str = "<sheprd";
const CLOSE: &str = "</sheprd>";
pub(crate) fn split(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if !text.strip_prefix(OPEN)?.starts_with(' ') {
        return None;
    }
    let tag_end = text.find(">\n")?;
    let close = text.find(CLOSE)?;
    let body = text.get(tag_end + 2..close)?;
    let sum = attribute(&text[..tag_end], "sum")?;
    if sum != format!("{:016x}", checksum(body)) {
        return None;
    }
    let end = close + CLOSE.len();
    Some((&text[..end], text[end..].trim_start()))
}
pub(crate) fn checksum(body: &str) -> u64 {
    body.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = tag.split_once(&format!(" {name}=\""))?;
    Some(rest.split_once('"')?.0)
}
