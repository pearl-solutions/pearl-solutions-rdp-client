//! Preview and import of external, non-secret connection lists (ADR 0026).
//! The file contents never leave the blocking worker. Confirmation consumes
//! the validated snapshot, without reading the files a second time.

mod csv;
mod rdp;

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use domain::{ConnectionOptions, ConnectionProfile, ProfileDraft, Protocol};
use time::OffsetDateTime;
use zeroize::Zeroizing;

use super::{ImportError, MAX_IMPORT_BYTES, MAX_PROFILES, imported_options};

/// Upper bound on file handles opened over the course of one selection.
pub const MAX_FILES: usize = 128;
const MAX_LINE_BYTES: usize = 4096;
type Parsed = Result<ProfileDraft, &'static str>;

/// Outcome of one source record. No unvalidated fields appear in errors.
pub enum RowStatus {
    /// A valid, new connection.
    Ready(ConnectionProfile),
    /// The same endpoint and account already exist.
    Duplicate(ConnectionProfile),
    /// An invalid record or file, with a display-safe explanation.
    Invalid(String),
}

/// Source locations are one-based. A whole-file error has no row number.
pub struct PreviewRow {
    /// Position of this file in the selection.
    pub file: usize,
    /// Physical CSV line when applicable.
    pub line: Option<usize>,
    /// Outcome of parsing, validation and duplicate detection.
    pub status: RowStatus,
}

/// Immutable preview. Only valid entries from this snapshot can be committed.
#[derive(Default)]
pub struct BulkPreview {
    rows: Vec<PreviewRow>,
    ready: usize,
    duplicates: usize,
}

impl BulkPreview {
    /// Entries in selection order.
    pub fn rows(&self) -> &[PreviewRow] {
        &self.rows
    }

    /// Number of profiles eligible for import.
    pub fn ready(&self) -> usize {
        self.ready
    }

    /// Number of duplicates, both in this selection and in the catalog.
    pub fn duplicates(&self) -> usize {
        self.duplicates
    }

    /// Recheck against the current catalog under the storage lock. A
    /// duplicate skipped at preview time never becomes an insertion.
    pub(crate) fn into_profiles(self, catalog: &[ConnectionProfile]) -> Vec<ConnectionProfile> {
        let mut known: HashSet<_> = catalog.iter().map(identity).collect();
        self.rows
            .into_iter()
            .filter_map(|row| match row.status {
                RowStatus::Ready(profile) if known.insert(identity(&profile)) => Some(profile),
                _ => None,
            })
            .collect()
    }
}

// RDP account names are compared without case. SSH and FTPS usernames
// can be case-sensitive. Normalize IP literals without resolving names.
fn identity(profile: &ConnectionProfile) -> (Protocol, String, u16, String) {
    let host = profile.host.trim_end_matches('.');
    let host = host
        .parse::<IpAddr>()
        .map_or_else(|_| host.to_ascii_lowercase(), |ip| ip.to_string());
    let account = if let ConnectionOptions::Rdp(rdp) = &profile.options {
        match rdp.domain.as_deref().filter(|d| !d.is_empty()) {
            Some(domain) => format!("{domain}\\{}", profile.username).to_lowercase(),
            None => profile.username.to_lowercase(),
        }
    } else {
        profile.username.clone()
    };
    (profile.protocol(), host, profile.port, account)
}

fn port(value: &str) -> Result<u16, &'static str> {
    value
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0 && value.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("Expected a port from 1 to 65535.")
}

fn validate(parsed: Parsed, now: OffsetDateTime) -> Result<ConnectionProfile, String> {
    let mut draft = parsed.map_err(str::to_owned)?;
    // Same import policy and domain validation as plan_import. External
    // formats also cannot request the graphics pipeline (ADR 0017).
    draft.options = imported_options(draft.options);
    if let ConnectionOptions::Rdp(options) = &mut draft.options {
        options.graphics_pipeline = false;
    }
    draft.into_new_profile(now).map_err(|err| err.to_string())
}

fn read_file(path: &Path, remaining: &mut usize) -> Result<Zeroizing<Vec<u8>>, ImportError> {
    let unreadable = |_| ImportError::Bulk("Cannot read a selected file.");
    let meta = path.symlink_metadata().map_err(unreadable)?;
    if !meta.is_file() {
        return Err(ImportError::Bulk("Select regular files only."));
    }
    if meta.len() > *remaining as u64 {
        return Err(ImportError::TooLarge);
    }
    let file = File::open(path).map_err(unreadable)?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(*remaining as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    *remaining = remaining.checked_sub(bytes.len()).ok_or(ImportError::TooLarge)?;
    Ok(bytes)
}

/// Runs on a blocking worker, with one byte and row budget for the selection.
pub(crate) fn preview(paths: &[PathBuf], catalog: &[ConnectionProfile]) -> Result<BulkPreview, ImportError> {
    if paths.is_empty() || paths.len() > MAX_FILES {
        return Err(ImportError::Bulk("Select between 1 and 128 files."));
    }
    let now = OffsetDateTime::now_utc();
    let mut remaining = MAX_IMPORT_BYTES;
    let mut known: HashSet<_> = catalog.iter().map(identity).collect();
    let mut result = BulkPreview::default();
    for (index, path) in paths.iter().enumerate() {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
        let csv = extension.eq_ignore_ascii_case("csv");
        if !csv && !extension.eq_ignore_ascii_case("rdp") {
            return Err(ImportError::Bulk("Select only .rdp and .csv files."));
        }
        let bytes = read_file(path, &mut remaining)?;
        let mut push = |line, parsed| {
            if result.rows.len() >= MAX_PROFILES {
                return Err(ImportError::TooManyEntries);
            }
            let status = match validate(parsed, now) {
                Ok(profile) if known.insert(identity(&profile)) => {
                    result.ready += 1;
                    RowStatus::Ready(profile)
                }
                Ok(profile) => {
                    result.duplicates += 1;
                    RowStatus::Duplicate(profile)
                }
                Err(reason) => RowStatus::Invalid(reason),
            };
            result.rows.push(PreviewRow {
                file: index + 1,
                line,
                status,
            });
            Ok(())
        };
        if csv {
            csv::parse(&bytes, &mut push)?;
        } else {
            let name = path.file_stem().and_then(|n| n.to_str()).unwrap_or_default();
            push(None, rdp::parse(&bytes, name))?;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
