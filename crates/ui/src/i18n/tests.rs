use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

#[test]
fn locales_resolve_by_language_subtag() {
    let code = |tag: &str| resolve_locale(tag).map(|i| LANGUAGES[i].code);
    assert_eq!(code("fr-FR"), Some("fr"));
    assert_eq!(code("fr_CA.UTF-8"), Some("fr"));
    assert_eq!(code("de-CH"), Some("de"));
    assert_eq!(code("es-419"), Some("es"));
    assert_eq!(code("EN-us"), Some("en"));
    assert_eq!(code("de@euro"), Some("de"));
    assert_eq!(code(" fr "), Some("fr"));
    for unsupported in ["pt-BR", "", "  ", "C", "POSIX", "f", "fra", "-fr"] {
        assert_eq!(code(unsupported), None, "{unsupported:?}");
    }
}

#[test]
fn the_language_is_per_thread_and_falls_back_to_the_system() {
    set_language(Some("de"));
    assert_eq!(current_code(), "de");
    // Another thread is not affected.
    assert_eq!(std::thread::spawn(current_code).join().expect("thread"), "en");
    set_language(Some("fr-CA"));
    assert_eq!(current_code(), "fr");
    // Unsupported or absent: the operating system's language, else English.
    set_language(Some("pt"));
    assert!(LANGUAGES.iter().any(|l| l.code == current_code()));
    set_language(None);
    assert!(LANGUAGES.iter().any(|l| l.code == current_code()));
    set_language_index(ENGLISH);
    assert_eq!(current_code(), "en");
}

#[test]
fn catalogues_parse_entries_plurals_and_escapes() {
    let (catalogue, errors) = parse(
        r#"# comment
msgid ""
msgstr ""
"Language: xx\n"

#: src/x.rs
msgid "Open"
msgstr "Ouvrir"

msgid "Say \"hi\"\\"
" there"
msgstr "Dis \"salut\"\\\n"

msgid "{count} file"
msgid_plural "{count} files"
msgstr[0] "{count} fichier"
msgstr[1] "{count} fichiers"

msgid "Untranslated"
msgstr ""
"#,
    );
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(catalogue.len(), 4, "the header is left out");
    assert_eq!(catalogue["Untranslated"].forms, [""]);
    assert_eq!(catalogue["Open"].forms, ["Ouvrir"]);
    assert_eq!(catalogue["Say \"hi\"\\ there"].forms, ["Dis \"salut\"\\\n"]);
    let plural = &catalogue["{count} file"];
    assert_eq!(plural.plural.as_deref(), Some("{count} files"));
    assert_eq!(plural.forms, ["{count} fichier", "{count} fichiers"]);
}

#[test]
fn malformed_catalogue_lines_are_reported_and_skipped() {
    let (catalogue, errors) = parse(
        "msgid \"A\"\nmsgstr \"a\"\nmsgid \"B\"\nmsgstr \"unterminated\n\"stray\"\n\
         msgid \"C\"\nmsgstr[1] \"c\"\nmsgid \"A\"\nmsgstr \"again\"\nbogus \"x\"\nmsgid \"D\"\nmsgstr \"bad \\q\"\n",
    );
    // B and C have no valid translation (3, 6), unterminated string (4),
    // continuation without a field (5), plural form without msgid_plural
    // (7), duplicate key (8), unknown keyword (10), bad escape (12) leaving
    // D without a translation (11).
    assert_eq!(errors, [3, 4, 5, 6, 7, 8, 10, 11, 12]);
    assert_eq!(catalogue["A"].forms, ["a"], "the first entry is kept");
    assert!(!catalogue.contains_key("B") && !catalogue.contains_key("C") && !catalogue.contains_key("D"));
    // An empty translation falls back to English.
    let all = [
        parse("msgid \"A\"\nmsgstr \"a!\"\n").0,
        catalogue,
        parse("msgid \"A\"\nmsgstr \"\"\n").0,
    ];
    assert_eq!(template(&all, 2, "A", None), "a!");
}

#[test]
fn templates_fall_back_to_english_then_to_the_key() {
    let english = parse("msgid \"Open\"\nmsgstr \"Open\"\nmsgid \"Only English\"\nmsgstr \"Only English!\"\n\
         msgid \"{count} file\"\nmsgid_plural \"{count} files\"\nmsgstr[0] \"{count} file\"\nmsgstr[1] \"{count} files\"\n")
    .0;
    let french = parse("msgid \"Open\"\nmsgstr \"Ouvrir\"\n\
         msgid \"{count} file\"\nmsgid_plural \"{count} files\"\nmsgstr[0] \"{count} fichier\"\nmsgstr[1] \"{count} fichiers\"\n")
    .0;
    let all = [english, french];
    let fr = 1;
    assert_eq!(LANGUAGES[fr].code, "fr");
    assert_eq!(template(&all, fr, "Open", None), "Ouvrir");
    assert_eq!(template(&all, ENGLISH, "Open", None), "Open");
    assert_eq!(template(&all, fr, "Only English", None), "Only English!");
    assert_eq!(template(&all, fr, "Unknown", None), "Unknown");
    assert_eq!(
        template(&all, fr, "row|Unknown", None),
        "Unknown",
        "context dropped"
    );
    // French uses "one" for 0 and 1, English for 1 only.
    let plural = |language, n| template(&all, language, "{count} file", Some(("{count} files", n)));
    assert_eq!(plural(fr, 0), "{count} fichier");
    assert_eq!(plural(fr, 1), "{count} fichier");
    assert_eq!(plural(fr, 2), "{count} fichiers");
    assert_eq!(plural(ENGLISH, 0), "{count} files");
    assert_eq!(plural(ENGLISH, 1), "{count} file");
    // Missing everywhere: the code's own forms.
    assert_eq!(
        template(&all, fr, "{count} dir", Some(("{count} dirs", 1))),
        "{count} dir"
    );
    assert_eq!(
        template(&all, fr, "{count} dir", Some(("{count} dirs", 0))),
        "{count} dirs"
    );
    // An unknown language index never panics.
    assert_eq!(template(&all, 99, "Open", None), "Open");
}

#[test]
fn placeholders_are_filled_by_name_and_values_are_not_scanned() {
    let name = "{count} {x}";
    assert_eq!(
        fill(
            "Delete “{name}” ({count})? {unknown} {",
            &[("name", &name), ("count", &3)]
        ),
        "Delete “{count} {x}” (3)? {unknown} {"
    );
    assert_eq!(fill("{a}{a}{b}", &[("a", &1), ("b", &"z")]), "11z");
    assert_eq!(fill("no placeholder", &[]), "no placeholder");
    // English lookups through the real catalogue.
    set_language_index(ENGLISH);
    assert_eq!(tn("{count} item", "{count} items", 1, &[]), "1 item");
    assert_eq!(tn("{count} item", "{count} items", 0, &[]), "0 items");
    assert_eq!(
        tf("Cannot connect: {err}", &[("err", &"{err}")]),
        "Cannot connect: {err}"
    );
    assert_eq!(
        t("A text that is not in the catalogue"),
        "A text that is not in the catalogue"
    );
    assert_eq!(placeholders("{b} {a} {a} {not a name} {}"), ["a", "a", "b"]);
}

/// A key used in the code: its singular text, its plural text and where.
struct UsedKey {
    plural: Option<String>,
    file: PathBuf,
}

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
}

/// Parses the Rust string literal at the start of `text`. Returns its
/// value and the text after it.
fn rust_literal(text: &str) -> Option<(String, &str)> {
    let mut chars = text.strip_prefix('"')?.char_indices();
    let mut value = String::new();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((value, &text[at + 2..])),
            '\\' => match chars.next()?.1 {
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'r' => value.push('\r'),
                '0' => value.push('\0'),
                '\\' => value.push('\\'),
                '"' => value.push('"'),
                '\'' => value.push('\''),
                'u' => {
                    let rest = &text[at + 3..];
                    let close = rest.find('}')?;
                    value.push(char::from_u32(u32::from_str_radix(&rest[1..close], 16).ok()?)?);
                    for _ in 0..=close {
                        chars.next();
                    }
                }
                '\n' => {
                    // Line continuation: the next line's indentation is skipped.
                    // `at` counts from after the opening quote.
                    let skip = text[at + 3..].chars().take_while(|c| c.is_whitespace()).count();
                    for _ in 0..skip {
                        chars.next();
                    }
                }
                _ => return None,
            },
            c => value.push(c),
        }
    }
    None
}

/// Every `t("…")`, `tf("…"`, `tn("…", "…"` and `t_key("…")` of the crate's
/// sources (outside comments), by key.
fn keys_in_code() -> BTreeMap<String, UsedKey> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut keys = BTreeMap::new();
    for file in files {
        if file.ends_with("i18n/tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("read");
        for (line_start, line) in text.lines().scan(0, |pos, line| {
            let start = *pos;
            *pos += line.len() + 1;
            Some((start, line))
        }) {
            let code = line.split("//").next().unwrap_or_default();
            for function in ["t(", "tf(", "tn(", "t_key("] {
                for (at, _) in code.match_indices(function) {
                    let before = code[..at].chars().next_back();
                    if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == ':') {
                        continue;
                    }
                    let rest = text[line_start + at + function.len()..].trim_start();
                    if !rest.starts_with('"') {
                        continue;
                    }
                    let (key, rest) =
                        rust_literal(rest).unwrap_or_else(|| panic!("unreadable key in {}", file.display()));
                    let plural = (function == "tn(").then(|| {
                        let rest = rest
                            .trim_start()
                            .strip_prefix(',')
                            .expect("tn plural")
                            .trim_start();
                        rust_literal(rest).expect("tn plural literal").0
                    });
                    if let Some(previous) = keys.get(&key).map(|k: &UsedKey| k.plural.clone()) {
                        assert_eq!(previous, plural, "{key:?} is used with different plural texts");
                    }
                    keys.insert(
                        key,
                        UsedKey {
                            plural,
                            file: file.clone(),
                        },
                    );
                }
            }
        }
    }
    keys
}

/// Problems of `catalogues` (English first) for the keys `used` by the code.
fn catalogue_problems(used: &BTreeMap<String, UsedKey>, catalogues: &[(&str, Catalogue)]) -> Vec<String> {
    let mut problems = Vec::new();
    let english = &catalogues[ENGLISH].1;

    // Every key of the code is in English, with its plural text.
    for (key, use_) in used {
        match english.get(key) {
            None => problems.push(format!("missing in en.po: {key:?} ({})", use_.file.display())),
            Some(entry) if entry.plural != use_.plural => {
                problems.push(format!("plural text differs in en.po: {key:?}"));
            }
            Some(_) => {}
        }
        if let Some(plural) = &use_.plural
            && placeholders(plural) != placeholders(key)
        {
            problems.push(format!("singular and plural placeholders differ: {key:?}"));
        }
    }
    // And English has no key the code no longer uses.
    for key in english.keys() {
        if !used.contains_key(key) {
            problems.push(format!("unused key in en.po: {key:?}"));
        }
    }

    // Every language has the English keys, no other, with the same
    // placeholders in every form.
    for (code, catalogue) in catalogues {
        for (key, entry) in english {
            let Some(translated) = catalogue.get(key) else {
                problems.push(format!("missing in {code}.po: {key:?}"));
                continue;
            };
            if translated.plural != entry.plural {
                problems.push(format!("{code}.po: plural text differs for {key:?}"));
            }
            // shortcut: every supported language has two plural forms
            // (one, other); store the count per language when one needs more.
            let forms = if entry.plural.is_some() { 2 } else { 1 };
            if translated.forms.len() != forms {
                problems.push(format!("{code}.po: {} forms for {key:?}", translated.forms.len()));
            }
            for form in &translated.forms {
                if placeholders(form) != placeholders(key) {
                    problems.push(format!("{code}.po: placeholders of {form:?} differ from {key:?}"));
                }
            }
        }
        for key in catalogue.keys() {
            if !english.contains_key(key) {
                problems.push(format!("{code}.po: unknown key {key:?}"));
            }
        }
    }
    problems.sort();
    problems
}

#[test]
fn every_language_has_exactly_the_english_keys_and_placeholders() {
    let used = keys_in_code();
    assert!(used.len() > 300, "the scan found only {} keys", used.len());
    let mut catalogues = Vec::new();
    for language in LANGUAGES {
        let (catalogue, errors) = parse(language.source);
        assert!(
            errors.is_empty(),
            "{}.po: malformed lines {errors:?}",
            language.code
        );
        catalogues.push((language.code, catalogue));
    }
    let problems = catalogue_problems(&used, &catalogues);
    assert!(
        problems.is_empty(),
        "{} catalogue problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn the_completeness_check_finds_every_kind_of_gap() {
    let used: BTreeMap<String, UsedKey> = [
        ("Open {name}", None),
        ("{count} file", Some("{count} files")),
        ("Only in code", None),
    ]
    .into_iter()
    .map(|(key, plural)| {
        (
            key.to_owned(),
            UsedKey {
                plural: plural.map(str::to_owned),
                file: PathBuf::from("x.rs"),
            },
        )
    })
    .collect();
    let en = parse(
        "msgid \"Open {name}\"\nmsgstr \"Open {name}\"\n\
         msgid \"{count} file\"\nmsgid_plural \"{count} files\"\nmsgstr[0] \"{count} file\"\nmsgstr[1] \"{count} files\"\n\
         msgid \"Unused\"\nmsgstr \"Unused\"\n",
    )
    .0;
    let fr = parse(
        "msgid \"Open {name}\"\nmsgstr \"Ouvrir {nom}\"\n\
         msgid \"{count} file\"\nmsgid_plural \"{count} files\"\nmsgstr[0] \"un fichier\"\nmsgstr[1] \"{count} fichiers\"\n\
         msgid \"Extra\"\nmsgstr \"En trop\"\n",
    )
    .0;
    let problems = catalogue_problems(&used, &[("en", en), ("fr", fr)]);
    assert_eq!(
        problems,
        [
            "fr.po: placeholders of \"Ouvrir {nom}\" differ from \"Open {name}\"",
            "fr.po: placeholders of \"un fichier\" differ from \"{count} file\"",
            "fr.po: unknown key \"Extra\"",
            "missing in en.po: \"Only in code\" (x.rs)",
            "missing in fr.po: \"Unused\"",
            "unused key in en.po: \"Unused\"",
        ]
    );
}
