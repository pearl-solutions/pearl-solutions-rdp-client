//! Interface languages: string catalogues, locale resolution and lookup.
//!
//! Every user-visible text of the UI goes through [`t`], [`tf`] or [`tn`].
//! The key is the English text itself (gettext style). Catalogues are
//! `locales/<code>.po` files embedded at compile time; `en.po` lists every
//! key. A text missing from a catalogue falls back to English, then to the
//! key, so a lookup never fails.
//! When one English text has two meanings (an action and a state), the
//! key adds a context before `|` (`"import row|Duplicate"`) and `en.po`
//! gives the English text.
//!
//! Placeholders are named (`{name}`, `{count}`). Only the catalogue text is
//! a template: argument values are inserted as they are and never scanned
//! for placeholders, so untrusted text is never used as a format string.
//!
//! The current language is per thread: the UI thread sets it at start-up
//! and when the user changes it. Other threads see English. Texts are only
//! composed on the UI thread.
//!
//! To add a language: add `locales/<code>.po` (a copy of `en.po`) and one
//! entry to [`LANGUAGES`], with its plural rule.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::sync::OnceLock;

use domain::{FailureKind, ProfileColor, SessionFailure, SessionStatus};

/// An interface language.
pub(crate) struct LanguageInfo {
    /// ISO 639-1 code, as stored in `ui-prefs.json`.
    pub(crate) code: &'static str,
    /// Name of the language in itself (shown in the setting).
    pub(crate) native_name: &'static str,
    /// Catalogue source.
    pub(crate) source: &'static str,
    /// Plural form index (0 = one, 1 = other) for a count.
    plural: fn(u64) -> usize,
}

/// One for 1 only (English, Spanish, German).
fn plural_one(n: u64) -> usize {
    usize::from(n != 1)
}

/// One for 0 and 1 (French).
fn plural_zero_one(n: u64) -> usize {
    usize::from(n > 1)
}

/// Supported languages. English, the first, is the base language.
pub(crate) const LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo {
        code: "en",
        native_name: "English",
        source: include_str!("../locales/en.po"),
        plural: plural_one,
    },
    LanguageInfo {
        code: "fr",
        native_name: "Français",
        source: include_str!("../locales/fr.po"),
        plural: plural_zero_one,
    },
    LanguageInfo {
        code: "es",
        native_name: "Español",
        source: include_str!("../locales/es.po"),
        plural: plural_one,
    },
    LanguageInfo {
        code: "de",
        native_name: "Deutsch",
        source: include_str!("../locales/de.po"),
        plural: plural_one,
    },
];

/// Index of English in [`LANGUAGES`].
const ENGLISH: usize = 0;

thread_local! {
    static CURRENT: Cell<usize> = const { Cell::new(ENGLISH) };
}

/// Language of `tag`, a locale such as `fr-FR`, `fr_CA.UTF-8` or `es-419`:
/// only the language subtag counts. `None` when it is not supported.
pub(crate) fn resolve_locale(tag: &str) -> Option<usize> {
    let primary = tag.trim().split(['-', '_', '.', '@']).next()?;
    LANGUAGES
        .iter()
        .position(|l| l.code.eq_ignore_ascii_case(primary))
}

/// First supported language among the operating system's preferred ones,
/// else English.
fn system_language() -> usize {
    sys_locale::get_locales()
        .find_map(|tag| resolve_locale(&tag))
        .unwrap_or(ENGLISH)
}

/// Sets the language of the current thread: `code` from the preferences,
/// or `None` (or an unsupported code) to follow the operating system.
pub(crate) fn set_language(code: Option<&str>) {
    let index = code.and_then(resolve_locale).unwrap_or_else(system_language);
    CURRENT.with(|c| c.set(index));
}

/// Sets the current thread's language by index (tests).
#[cfg(test)]
pub(crate) fn set_language_index(index: usize) {
    CURRENT.with(|c| c.set(index.min(LANGUAGES.len() - 1)));
}

/// Code of the current thread's language.
#[cfg(test)]
pub(crate) fn current_code() -> &'static str {
    LANGUAGES[CURRENT.with(Cell::get)].code
}

/// A translated entry: one form, or one per plural category.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) plural: Option<String>,
    pub(crate) forms: Vec<String>,
}

/// A parsed catalogue: entries by key.
pub(crate) type Catalogue = HashMap<String, Entry>;

/// Parses a catalogue: the subset of the gettext PO format made of
/// comments (`#`), `msgid`, `msgid_plural`, `msgstr` and `msgstr[n]`, with
/// continuation lines and the escapes `\\`, `\"`, `\n` and `\t`. The header
/// (empty `msgid`) is skipped; an empty translation is kept but never used
/// (lookups fall back to English). Returns the entries and the sorted line
/// numbers of malformed lines, which are skipped: an entry without a
/// translation or with a key seen before is reported at its `msgid` line.
pub(crate) fn parse(source: &str) -> (Catalogue, Vec<usize>) {
    #[derive(PartialEq)]
    enum Field {
        None,
        Id,
        Plural,
        Str(usize),
    }
    let mut catalogue = Catalogue::new();
    let mut errors = Vec::new();
    let mut id: Option<String> = None;
    let mut id_line = 0;
    let mut entry = Entry::default();
    let mut field = Field::None;

    let mut finish = |id: &mut Option<String>, entry: &mut Entry, errors: &mut Vec<usize>, line: usize| {
        let entry = std::mem::take(entry);
        if let Some(key) = id.take().filter(|k| !k.is_empty()) {
            if entry.forms.is_empty() || catalogue.contains_key(&key) {
                errors.push(line);
            } else {
                catalogue.insert(key, entry);
            }
        }
    };

    for (index, raw) in source.lines().enumerate() {
        let number = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (keyword, rest) = match line.find(' ') {
            Some(at) if !line.starts_with('"') => (&line[..at], line[at..].trim_start()),
            _ => ("", line),
        };
        let Some(text) = unquote(rest) else {
            errors.push(number);
            field = Field::None;
            continue;
        };
        match keyword {
            "msgid" => {
                finish(&mut id, &mut entry, &mut errors, id_line);
                id = Some(text);
                id_line = number;
                field = Field::Id;
            }
            "msgid_plural" if field == Field::Id => {
                entry.plural = Some(text);
                field = Field::Plural;
            }
            "msgstr" if id.is_some() && entry.plural.is_none() && entry.forms.is_empty() => {
                entry.forms.push(text);
                field = Field::Str(0);
            }
            k if k.starts_with("msgstr[") && id.is_some() && entry.plural.is_some() => {
                let n = k["msgstr[".len()..]
                    .strip_suffix(']')
                    .and_then(|n| n.parse::<usize>().ok());
                if n == Some(entry.forms.len()) {
                    entry.forms.push(text);
                    field = Field::Str(entry.forms.len() - 1);
                } else {
                    errors.push(number);
                    field = Field::None;
                }
            }
            "" => match field {
                Field::Id => {
                    if let Some(id) = &mut id {
                        id.push_str(&text);
                    }
                }
                Field::Plural => {
                    if let Some(plural) = &mut entry.plural {
                        plural.push_str(&text);
                    }
                }
                Field::Str(n) => entry.forms[n].push_str(&text),
                Field::None => errors.push(number),
            },
            _ => {
                errors.push(number);
                field = Field::None;
            }
        }
    }
    finish(&mut id, &mut entry, &mut errors, id_line);
    errors.sort_unstable();
    (catalogue, errors)
}

/// Contents of a quoted PO string, unescaped.
fn unquote(text: &str) -> Option<String> {
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(match chars.next()? {
                'n' => '\n',
                't' => '\t',
                '"' => '"',
                '\\' => '\\',
                _ => return None,
            }),
            '"' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// Every catalogue, parsed once, in the order of [`LANGUAGES`].
fn catalogues() -> &'static [Catalogue] {
    static CATALOGUES: OnceLock<Vec<Catalogue>> = OnceLock::new();
    CATALOGUES.get_or_init(|| {
        LANGUAGES
            .iter()
            .map(|language| {
                let (catalogue, errors) = parse(language.source);
                if !errors.is_empty() {
                    tracing::warn!(
                        language = language.code,
                        ?errors,
                        "malformed catalogue lines skipped"
                    );
                }
                catalogue
            })
            .collect()
    })
}

/// Template of `key` in `language`: the form for `plural` (other text and
/// count) or the single form, else the English one, else the key itself.
fn template<'a>(
    catalogues: &'a [Catalogue],
    language: usize,
    key: &'a str,
    plural: Option<(&'a str, u64)>,
) -> &'a str {
    let form = |language: usize, rule: fn(u64) -> usize| {
        let index = plural.map_or(0, |(_, n)| rule(n));
        catalogues
            .get(language)?
            .get(key)
            .and_then(|entry| entry.forms.get(index))
            .filter(|form| !form.is_empty())
            .map(String::as_str)
    };
    let rule = LANGUAGES
        .get(language)
        .map_or(plural_one as fn(u64) -> usize, |l| l.plural);
    form(language, rule)
        .or_else(|| form(ENGLISH, plural_one))
        .unwrap_or(match plural {
            Some((other, n)) if n != 1 => other,
            _ => key.split_once('|').map_or(key, |(_, text)| text),
        })
}

/// Translation of `key` (its English text).
pub(crate) fn t(key: &'static str) -> &'static str {
    template(catalogues(), CURRENT.with(Cell::get), key, None)
}

/// Marks `key` as a catalogue key without translating it, for a text
/// stored in a constant and translated later with [`t`].
pub(crate) const fn t_key(key: &'static str) -> &'static str {
    key
}

/// Named argument of [`tf`] and [`tn`].
pub(crate) type Arg<'a> = (&'a str, &'a dyn fmt::Display);

/// Translation of `key` with its `{name}` placeholders replaced by `args`.
pub(crate) fn tf(key: &'static str, args: &[Arg<'_>]) -> String {
    fill(t(key), args)
}

/// Translation of the plural entry `one` / `other` for `count`, with
/// `{count}` and the other placeholders replaced.
pub(crate) fn tn(one: &'static str, other: &'static str, count: usize, args: &[Arg<'_>]) -> String {
    let template = template(
        catalogues(),
        CURRENT.with(Cell::get),
        one,
        Some((other, count as u64)),
    );
    let mut all: Vec<Arg<'_>> = Vec::with_capacity(args.len() + 1);
    all.push(("count", &count));
    all.extend_from_slice(args);
    fill(template, &all)
}

/// Replaces each `{name}` of `template` whose name is in `args`. Other
/// braces are kept. Argument values are not scanned.
pub(crate) fn fill(template: &str, args: &[Arg<'_>]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let value = after.find('}').and_then(|close| {
            args.iter()
                .find(|(name, _)| *name == &after[..close])
                .map(|a| (a, close))
        });
        match value {
            Some(((_, value), close)) => {
                let _ = write!(out, "{value}");
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Translated name of a session state (the domain names are stable
/// identifiers, in English).
pub(crate) fn status_name(status: &SessionStatus) -> &'static str {
    match status {
        SessionStatus::Created => t("created"),
        SessionStatus::Resolving => t("resolving"),
        SessionStatus::Connecting => t("connecting"),
        SessionStatus::Authenticating => t("authenticating"),
        SessionStatus::Connected => t("connected"),
        SessionStatus::Disconnected => t("disconnected"),
        SessionStatus::Reconnecting => t("reconnecting"),
        SessionStatus::Closing => t("closing"),
        SessionStatus::Closed => t("closed"),
        SessionStatus::Failed(_) => t("failed"),
    }
}

/// A session state as shown to the user (the translated
/// [`SessionStatus`] display).
pub(crate) fn status_display(status: &SessionStatus) -> String {
    match status {
        SessionStatus::Failed(failure) => tf("failed ({failure})", &[("failure", &failure_text(failure))]),
        other => status_name(other).to_owned(),
    }
}

/// Translated title of a failure category ([`FailureKind::title`] is the
/// English one).
pub(crate) fn failure_title(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::Dns => t("Host name could not be resolved"),
        FailureKind::ConnectionRefused => t("Connection refused"),
        FailureKind::Timeout => t("Connection timed out"),
        FailureKind::Network => t("Network error"),
        FailureKind::Authentication => t("Authentication failed"),
        FailureKind::HostKeyRejected => t("Host key not trusted"),
        FailureKind::HostKeyChanged => t("Host key changed"),
        FailureKind::Certificate => t("Certificate not trusted"),
        FailureKind::Protocol => t("Protocol error"),
        FailureKind::ResourceLimit => t("Resource limit reached"),
        FailureKind::Credentials => t("Credentials unavailable"),
        FailureKind::GatewayCredentials => t("Gateway login failed"),
        FailureKind::Unsupported => t("Not supported"),
        FailureKind::Internal => t("Internal error"),
    }
}

/// A failure as shown to the user: the translated title, then the details
/// from the lower layers (English).
pub(crate) fn failure_text(failure: &SessionFailure) -> String {
    if failure.message.is_empty() {
        failure_title(failure.kind).to_owned()
    } else {
        tf(
            "{title}: {message}",
            &[
                ("title", &failure_title(failure.kind)),
                ("message", &failure.message),
            ],
        )
    }
}

/// Translated name of a profile color.
pub(crate) fn color_name(color: ProfileColor) -> &'static str {
    match color {
        ProfileColor::Red => t("red"),
        ProfileColor::Orange => t("orange"),
        ProfileColor::Green => t("green"),
        ProfileColor::Blue => t("blue"),
        ProfileColor::Purple => t("purple"),
    }
}

/// Names of the `{name}` placeholders of `text`, sorted.
#[cfg(test)]
pub(crate) fn placeholders(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if let Some(close) = rest.find('}') {
            let name = &rest[..close];
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                names.push(name.to_owned());
                rest = &rest[close + 1..];
            }
        }
    }
    names.sort();
    names
}

#[cfg(test)]
mod tests;
