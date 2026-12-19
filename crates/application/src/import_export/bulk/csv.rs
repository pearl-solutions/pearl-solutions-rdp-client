//! A single physical line per record. All profile fields forbid control
//! characters. Quoted commas and doubled quotes are supported.

use domain::{ConnectionOptions, ProfileDraft, Protocol};

use super::{ImportError, MAX_LINE_BYTES, Parsed, port};

const COLUMNS: [&str; 6] = ["host", "name", "port", "username", "domain", "protocol"];
const HEADER: &str =
    "Use host plus optional name, port, username, domain and protocol. Remove other columns.";
const QUOTES: &str = "Invalid CSV quoting or multiline field. Skipped the rest of this file.";

fn fields(mut line: &str) -> Result<Vec<String>, &'static str> {
    if line.len() > MAX_LINE_BYTES || line.chars().any(char::is_control) {
        return Err("Invalid or oversized row. Skipped the rest of this file.");
    }
    let mut values = Vec::new();
    loop {
        if values.len() == COLUMNS.len() {
            return Err("Too many CSV fields. Skipped the rest of this file.");
        }
        let field = if let Some(mut rest) = line.strip_prefix('"') {
            let mut field = String::new();
            loop {
                let (part, after) = rest.split_once('"').ok_or(QUOTES)?;
                field.push_str(part);
                if let Some(next) = after.strip_prefix('"') {
                    field.push('"');
                    rest = next;
                } else {
                    line = after;
                    break;
                }
            }
            field
        } else {
            let end = line.find(',').unwrap_or(line.len());
            let (field, after) = line.split_at(end);
            if field.contains('"') {
                return Err(QUOTES);
            }
            line = after;
            field.to_owned()
        };
        values.push(field.trim().to_owned());
        if line.is_empty() {
            return Ok(values);
        }
        line = line.strip_prefix(',').ok_or(QUOTES)?;
    }
}

fn draft(header: &[String], values: &[String]) -> Parsed {
    if values.len() != header.len() {
        return Err("Field count differs from the CSV header.");
    }
    let get = |name| {
        header
            .iter()
            .position(|key| key == name)
            .map_or("", |i| values[i].as_str())
    };
    let protocol = match get("protocol").to_ascii_lowercase().as_str() {
        "" | "rdp" => Protocol::Rdp,
        "ssh" => Protocol::Ssh,
        "ftp" | "ftps" => Protocol::Ftp,
        _ => return Err("Expected RDP, SSH or FTPS."),
    };
    let mut draft = ProfileDraft::new(protocol);
    draft.host = get("host").to_owned();
    draft.name = match get("name") {
        "" => draft.host.clone(),
        name => name.to_owned(),
    };
    if !get("port").is_empty() {
        draft.port = port(get("port"))?;
    }
    draft.username = get("username").to_owned();
    if !get("domain").is_empty() {
        let ConnectionOptions::Rdp(rdp) = &mut draft.options else {
            return Err("Only RDP uses a domain.");
        };
        rdp.domain = Some(get("domain").to_owned());
    }
    Ok(draft)
}

pub(super) fn parse(
    bytes: &[u8],
    mut push: impl FnMut(Option<usize>, Parsed) -> Result<(), ImportError>,
) -> Result<(), ImportError> {
    let Ok(text) = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)) else {
        return push(None, Err("Expected a UTF-8 CSV file."));
    };
    let mut lines = text.lines();
    let Ok(mut header) = fields(lines.next().unwrap_or_default()) else {
        return push(Some(1), Err(HEADER));
    };
    for key in &mut header {
        key.make_ascii_lowercase();
    }
    if !header.iter().any(|key| key == "host")
        || header
            .iter()
            .enumerate()
            .any(|(i, key)| !COLUMNS.contains(&key.as_str()) || header[..i].contains(key))
    {
        return push(Some(1), Err(HEADER));
    }
    let mut empty = true;
    for (index, line) in lines.enumerate() {
        if line.is_empty() {
            continue;
        }
        empty = false;
        match fields(line) {
            Ok(values) => push(Some(index + 2), draft(&header, &values))?,
            // Never interpret fragments of a broken quoted field as hosts.
            Err(reason) => return push(Some(index + 2), Err(reason)),
        }
    }
    if empty {
        return push(None, Err("The CSV file contains no records."));
    }
    Ok(())
}
