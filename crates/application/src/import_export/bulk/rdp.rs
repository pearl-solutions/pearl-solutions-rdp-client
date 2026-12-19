//! Strict subset of the Windows RDP settings file format. Parse only
//! connection identity and display dimensions, never command or sharing options.

use std::net::Ipv6Addr;

use domain::{ConnectionOptions, ProfileDraft, Protocol};
use zeroize::Zeroizing;

use super::{MAX_LINE_BYTES, Parsed, port};

const MALFORMED: &str = "Invalid RDP setting.";
const ADDRESS: &str = "Expected a full address with an optional port.";

fn address(value: &str) -> Result<(&str, Option<u16>), &'static str> {
    if let Some(bracketed) = value.strip_prefix('[') {
        let (host, suffix) = bracketed.split_once(']').ok_or(ADDRESS)?;
        host.parse::<Ipv6Addr>().map_err(|_| ADDRESS)?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(port(suffix.strip_prefix(':').ok_or(ADDRESS)?)?)
        };
        return Ok((host, port));
    }
    if value.parse::<Ipv6Addr>().is_ok() {
        return Ok((value, None));
    }
    match value.split_once(':') {
        Some((host, number)) => Ok((host, Some(port(number)?))),
        None => Ok((value, None)),
    }
}

pub(super) fn parse(bytes: &[u8], name: &str) -> Parsed {
    const ENCODING: &str = "Expected UTF-8 or UTF-16 with a byte order mark.";
    let decoded;
    let text = match bytes {
        [0xff, 0xfe, raw @ ..] | [0xfe, 0xff, raw @ ..] => {
            let (pairs, trailing) = raw.as_chunks::<2>();
            if !trailing.is_empty() {
                return Err(ENCODING);
            }
            let units = pairs.iter().map(|pair| {
                if bytes[0] == 0xff {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            });
            decoded = Zeroizing::new(
                char::decode_utf16(units)
                    .collect::<Result<String, _>>()
                    .map_err(|_| ENCODING)?,
            );
            decoded.as_str()
        }
        _ => {
            std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).map_err(|_| ENCODING)?
        }
    };
    let mut draft = ProfileDraft::new(Protocol::Rdp);
    let ConnectionOptions::Rdp(options) = &mut draft.options else {
        return Err(MALFORMED);
    };
    let mut address_port = None;
    let mut explicit_port = None;
    let mut seen = std::collections::HashSet::new();
    for (index, line) in text.lines().enumerate() {
        if index >= 512 || line.len() > MAX_LINE_BYTES || line.chars().any(char::is_control) {
            return Err("Invalid or oversized RDP settings.");
        }
        if line.trim().is_empty() {
            continue;
        }
        let (key, rest) = line.split_once(':').ok_or(MALFORMED)?;
        let (kind, value) = rest.split_once(':').ok_or(MALFORMED)?;
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() || key.len() > 128 || !matches!(kind, "i" | "s" | "b") {
            return Err(MALFORMED);
        }
        if key.starts_with("password") || key.contains("token") || key.contains("secret") {
            return Err("Remove saved credentials from this RDP file before importing.");
        }
        let value = value.trim();
        let expected = match key.as_str() {
            "full address" | "username" | "domain" => "s",
            "server port" | "desktopwidth" | "desktopheight" => "i",
            // Unknown settings never affect a profile, including gateway,
            // certificate, redirection, shell and RemoteApp settings.
            _ => continue,
        };
        if kind != expected || !seen.insert(key.clone()) {
            return Err("Wrong type or duplicate RDP setting.");
        }
        match key.as_str() {
            "full address" => {
                let (host, number) = address(value)?;
                draft.host = host.to_owned();
                address_port = number;
            }
            "server port" => explicit_port = Some(port(value)?),
            "username" => draft.username = value.to_owned(),
            "domain" => options.domain = (!value.is_empty()).then(|| value.to_owned()),
            "desktopwidth" => options.width = value.parse().map_err(|_| MALFORMED)?,
            "desktopheight" => options.height = value.parse().map_err(|_| MALFORMED)?,
            _ => return Err(MALFORMED),
        }
    }
    if draft.host.is_empty() {
        return Err(ADDRESS);
    }
    if matches!((address_port, explicit_port), (Some(a), Some(b)) if a != b) {
        return Err("Conflicting RDP port settings.");
    }
    draft.port = address_port.or(explicit_port).unwrap_or(draft.port);
    draft.name = if name.is_empty() {
        draft.host.clone()
    } else {
        name.to_owned()
    };
    Ok(draft)
}
