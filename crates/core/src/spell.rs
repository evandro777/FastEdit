//! Spell check with the system's Hunspell dictionaries: what is checked, how a text is cut into words, and the word
//! lists of the person and of the project. Words in code are split as the VS Code spell checker (cspell) splits them.
//! shortcut: no `cspell.json` and no in-file `cSpell:` comments, when a project brings its own.
//! shortcut: a markup language with a grammar (reStructuredText, TeX, HTML) is read as source, so its prose is skipped,
//! when someone writes in one.
use std::{
    collections::HashSet,
    fs,
    io::{self, BufRead, Write},
    ops::Range,
    path::{Path, PathBuf},
};

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::{
    highlight::{Highlighter, Role},
    lint::{self, Problem},
};

/// The project's word list, at the root of the folder, to be kept with it.
pub const PROJECT_WORDS: &str = ".fastedit-words";
/// Shorter words are not checked (cspell's rule): abbreviations and variable names would drown the typos.
const MIN_CHARS: usize = 4;
/// More marks than this say the dictionary is the wrong one, and each costs a redraw.
const MAX_MARKS: usize = 1000;
/// Lines highlighted between two looks at whether the answer is still wanted.
const CHUNK: usize = 256;

/// The installed dictionaries (name, path without the `.aff`/`.dic`), sorted. The first folder with a name wins.
pub fn dictionaries() -> Vec<(String, PathBuf)> {
    let user = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let mut dirs: Vec<PathBuf> = user.map(|d| d.join("hunspell")).into_iter().collect();
    // The last one is the host's, seen from inside the Flatpak.
    let system = [
        "/usr/share/hunspell",
        "/usr/share/myspell",
        "/run/host/usr/share/hunspell",
    ];
    dirs.extend(system.map(PathBuf::from));
    in_dirs(&dirs)
}

fn in_dirs(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for dir in dirs {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
                continue;
            };
            // `is_file` follows links (most are) and leaves out a pipe, which would block the read.
            let usable = path.extension().is_some_and(|e| e == "dic")
                && path.is_file()
                && encoding(&path.with_extension("aff")).is_some();
            if usable && !found.iter().any(|(n, _)| n == name) {
                found.push((name.to_string(), path.with_extension("")));
            }
        }
    }
    found.sort();
    // Distributions link one dictionary under several names: `de_DE` and `de_DE_frami`, `fr` and `fr_FR`.
    let files: Vec<_> = found.iter().map(|(_, base)| same_files(base)).collect();
    let alias = |i: usize| (0..found.len()).any(|j| files[i] == files[j] && stands_for(&found[j].0, &found[i].0));
    let aliases: Vec<bool> = (0..found.len()).map(alias).collect();
    let mut aliases = aliases.into_iter();
    found.retain(|_| aliases.next() == Some(false));
    found
}

/// The files behind a dictionary's links: equal for two names of one dictionary.
fn same_files(base: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let real = |ext| fs::canonicalize(base.with_extension(ext)).ok();
    (real("aff"), real("dic"))
}

/// Whether the name `kept` says all that `other` does: `de_DE` for `de_DE_frami`, `fr_FR` for `fr`. Names of different
/// countries never stand for each other, as the system's language picks by them.
fn stands_for(kept: &str, other: &str) -> bool {
    let longer = |long: &str, short: &str| long.strip_prefix(short).is_some_and(|rest| rest.starts_with('_'));
    if other.contains('_') {
        kept.contains('_') && longer(other, kept)
    } else {
        longer(kept, other)
    }
}

/// Whether the dictionary is in Latin-1 (else UTF-8), by the `SET` of its `.aff`. None: an encoding not read here.
/// shortcut: UTF-8 and Latin-1/9 only, add a decoder when a language needs KOI8 or Latin-2.
fn encoding(aff: &Path) -> Option<bool> {
    if !aff.is_file() {
        return None;
    }
    // Line by line, up to the `SET`: some files are a megabyte, and the list reads every one.
    let set = io::BufReader::new(fs::File::open(aff).ok()?)
        .split(b'\n')
        .map_while(Result::ok)
        .find_map(|line| {
            // `pt_BR` starts with a byte order mark.
            let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&line);
            line.strip_prefix(b"SET ").map(|s| s.trim_ascii().to_vec())
        });
    match set.as_deref() {
        Some(b"UTF-8") => Some(false),
        // Hunspell's default.
        None | Some(b"ISO8859-1" | b"ISO8859-15") => Some(true),
        Some(_) => None,
    }
}

fn read_dictionary(base: &Path) -> Option<spellbook::Dictionary> {
    let latin = encoding(&base.with_extension("aff"))?;
    let read = |ext: &str| {
        let bytes = fs::read(base.with_extension(ext)).ok()?;
        if latin {
            Some(bytes.into_iter().map(char::from).collect())
        } else {
            String::from_utf8(bytes).ok()
        }
    };
    spellbook::Dictionary::new(&read("aff")?, &read("dic")?).ok()
}

/// The languages to check with: those chosen that are installed, else the system's, else `en_US`.
pub fn languages(chosen: &[String], installed: &[(String, PathBuf)], locale: &str) -> Vec<String> {
    let has = |name: &str| installed.iter().any(|(n, _)| n == name);
    let mut picked: Vec<String> = Vec::new();
    for name in chosen {
        // A name that is no longer listed goes by the one that stands for it, its own country first.
        let own = format!("{name}_{}", name.to_uppercase());
        let found = [name, &own]
            .into_iter()
            .find(|n| has(n))
            .or_else(|| installed.iter().map(|(n, _)| n).find(|n| stands_for(n, name)));
        if let Some(found) = found.filter(|f| !picked.contains(f)) {
            picked.push(found.clone());
        }
    }
    if !picked.is_empty() {
        return picked;
    }
    // `pt_BR.UTF-8` is the dictionary `pt_BR`.
    let locale = locale.split(['.', '@']).next().unwrap_or_default();
    [locale, "en_US"]
        .into_iter()
        .find(|l| has(l))
        .map(String::from)
        .into_iter()
        .collect()
}

/// The loaded dictionaries. A word is right when any of them has it.
#[derive(Default)]
pub struct Speller {
    dicts: Vec<spellbook::Dictionary>,
}

impl Speller {
    /// Reads those of `names` that are in `installed`: some 100 ms and 20 MB for a big one, so not on the window's
    /// thread.
    pub fn load(names: &[String], installed: &[(String, PathBuf)]) -> Self {
        // In the order picked, which is the order suggestions are offered in. Two countries can be one dictionary
        // (`fr_FR`, `fr_CA`), which is read once.
        let mut read = Vec::new();
        let dicts = names
            .iter()
            .filter_map(|name| installed.iter().find(|(n, _)| n == name))
            .filter(|(_, base)| {
                let files = same_files(base);
                let new = !read.contains(&files);
                read.push(files);
                new
            })
            .filter_map(|(_, base)| read_dictionary(base))
            .collect();
        Self { dicts }
    }

    /// A dictionary given as text, for tests and canned data.
    pub fn parse(aff: &str, dic: &str) -> Self {
        let dicts = spellbook::Dictionary::new(aff, dic).into_iter().collect();
        Self { dicts }
    }

    fn known(&self, word: &str) -> bool {
        // No dictionary, nothing to say.
        self.dicts.is_empty() || self.dicts.iter().any(|d| d.check(word))
    }

    /// Up to `count` replacements, the best of each dictionary first.
    pub fn suggest(&self, word: &str, count: usize) -> Vec<String> {
        let word = word.replace('’', "'");
        let lists: Vec<Vec<String>> = self
            .dicts
            .iter()
            .map(|d| {
                let mut out = Vec::new();
                d.suggest(&word, &mut out);
                out
            })
            .collect();
        let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
        let mut found: Vec<String> = Vec::new();
        for i in 0..longest {
            for s in lists.iter().filter_map(|l| l.get(i)) {
                if !found.contains(s) {
                    found.push(s.clone());
                }
            }
        }
        // Another language's dictionary splits a typo into pieces (`se ntnce`): those go last.
        found.sort_by_key(|s| s.contains(' '));
        found.truncate(count);
        found
    }
}

/// The name of the built-in tech list among the dictionaries (`Settings::spell_tech`): not a Hunspell one.
pub const TECH: &str = "tech";
const TECH_WORDS: &str = include_str!("tech-words.txt");

/// The words the person and the project accept, in any case.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Words(HashSet<String>);

impl Words {
    /// One word a line; a list that is not there is empty.
    pub fn load<'a>(lists: impl IntoIterator<Item = &'a Path>) -> Self {
        let mut words = HashSet::new();
        for path in lists {
            Self::add(&mut words, &crate::doc::read_text(path).unwrap_or_default());
        }
        Self(words)
    }

    /// Adds the built-in tech list (product and tool names).
    pub fn with_tech(mut self) -> Self {
        Self::add(&mut self.0, TECH_WORDS);
        self
    }

    fn add(words: &mut HashSet<String>, text: &str) {
        let lines = text.lines().map(str::trim).filter(|w| !w.starts_with('#'));
        words.extend(lines.map(Self::key).filter(|w| !w.is_empty()));
    }

    fn has(&self, word: &str) -> bool {
        self.0.contains(&Self::key(word))
    }

    /// Any case and either apostrophe is the same word.
    fn key(word: &str) -> String {
        word.to_lowercase().replace('’', "'")
    }
}

/// `pt_BR` as `Português, Brasil (pt_BR)`: the language and country in its own words, so they are not translated. A
/// language not listed here is its code alone; a country not listed is left to the code.
pub fn label(code: &str) -> String {
    let mut parts = code.split(['_', '-']);
    let language = parts.next().unwrap_or(code);
    let region = parts.next().unwrap_or_default();
    let name = match language {
        "af" => "Afrikaans",
        "bg" => "Български",
        "ca" => "Català",
        "cs" => "Čeština",
        "cy" => "Cymraeg",
        "da" => "Dansk",
        "de" => "Deutsch",
        "el" => "Ελληνικά",
        "en" => "English",
        "eo" => "Esperanto",
        "es" => "Español",
        "et" => "Eesti",
        "eu" => "Euskara",
        "fr" => "Français",
        "ga" => "Gaeilge",
        "gl" => "Galego",
        "hr" => "Hrvatski",
        "hu" => "Magyar",
        "id" => "Bahasa Indonesia",
        "is" => "Íslenska",
        "it" => "Italiano",
        "lt" => "Lietuvių",
        "lv" => "Latviešu",
        "nb" => "Norsk bokmål",
        "nl" => "Nederlands",
        "nn" => "Norsk nynorsk",
        "pl" => "Polski",
        "pt" => "Português",
        "ro" => "Română",
        "ru" => "Русский",
        "sk" => "Slovenčina",
        "sl" => "Slovenščina",
        "sq" => "Shqip",
        "sr" => "Српски",
        "sv" => "Svenska",
        "tr" => "Türkçe",
        "uk" => "Українська",
        "vi" => "Tiếng Việt",
        _ => return code.to_string(),
    };
    match country(language, region) {
        Some(country) => format!("{name}, {country} ({code})"),
        None => format!("{name} ({code})"),
    }
}

/// The countries of the Hunspell dictionaries distributions ship, named in the language.
fn country(language: &str, region: &str) -> Option<&'static str> {
    Some(match (language, region) {
        ("ca", "ES") => "Espanya",
        ("de", "AT") => "Österreich",
        ("de", "CH") => "Schweiz",
        ("de", "DE") => "Deutschland",
        ("en", "AU") => "Australia",
        ("en", "CA") => "Canada",
        ("en", "GB") => "United Kingdom",
        ("en", "IN") => "India",
        ("en", "NZ") => "New Zealand",
        ("en", "US") => "United States",
        ("en", "ZA") => "South Africa",
        ("es", "AR") => "Argentina",
        ("es", "BO") => "Bolivia",
        ("es", "CL") => "Chile",
        ("es", "CO") => "Colombia",
        ("es", "CR") => "Costa Rica",
        ("es", "CU") => "Cuba",
        ("es", "DO") => "República Dominicana",
        ("es", "EC") => "Ecuador",
        ("es", "ES") => "España",
        ("es", "GT") => "Guatemala",
        ("es", "HN") => "Honduras",
        ("es", "MX") => "México",
        ("es", "NI") => "Nicaragua",
        ("es", "PA") => "Panamá",
        ("es", "PE") => "Perú",
        ("es", "PR") => "Puerto Rico",
        ("es", "PY") => "Paraguay",
        ("es", "SV") => "El Salvador",
        ("es", "US") => "Estados Unidos",
        ("es", "UY") => "Uruguay",
        ("es", "VE") => "Venezuela",
        ("fr", "BE") => "Belgique",
        ("fr", "CA") => "Canada",
        ("fr", "CH") => "Suisse",
        ("fr", "FR") => "France",
        ("fr", "LU") => "Luxembourg",
        ("fr", "MC") => "Monaco",
        ("it", "CH") => "Svizzera",
        ("it", "IT") => "Italia",
        ("nl", "BE") => "België",
        ("nl", "NL") => "Nederland",
        ("pt", "BR") => "Brasil",
        ("pt", "PT") => "Portugal",
        ("ru", "RU") => "Россия",
        ("sv", "FI") => "Finland",
        ("sv", "SE") => "Sverige",
        _ => return None,
    })
}

/// The person's own list, beside the settings.
pub fn personal_words() -> Option<PathBuf> {
    crate::settings::data_dir().map(|d| d.join("words.txt"))
}

/// Appends `word` to the list at `path`, once.
pub fn add_word(path: &Path, word: &str) -> io::Result<()> {
    // A project is someone else's folder: a link there must not make this write into another file.
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() => return Err(io::Error::other("not a regular file")),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if Words::load([path]).has(word) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::OpenOptions::new().read(true).append(true).create(true).open(path)?;
    let mut line = String::new();
    if file.metadata()?.len() > 0 && !fs::read(path)?.ends_with(b"\n") {
        line.push('\n');
    }
    line.push_str(word);
    line.push('\n');
    file.write_all(line.as_bytes())
}

/// The marks of `text`, read as the file `name`. None when `cancelled` said the answer is no longer wanted.
/// `markdown` leaves its code out; a file with a grammar is checked in comments and strings only (the grammars must
/// be loaded, or it counts as plain text); anything else is checked whole.
pub fn misspelled(
    speller: &Speller,
    words: &Words,
    text: &str,
    name: &str,
    markdown: bool,
    cancelled: impl Fn() -> bool,
) -> Option<Vec<Problem>> {
    let mut found = Vec::new();
    if text.len() > lint::MAX_BYTES {
        return Some(found);
    }
    for region in regions(text, name, markdown, &cancelled)? {
        if cancelled() {
            return None;
        }
        for range in split_words(text, region) {
            let word = text[range.clone()].replace('’', "'");
            if !words.has(&word) && !speller.known(&word) {
                found.push(Problem {
                    range,
                    rule: lint::SPELL,
                    fix: Vec::new(),
                });
                if found.len() == MAX_MARKS {
                    return Some(found);
                }
            }
        }
    }
    Some(found)
}

fn regions(text: &str, name: &str, markdown: bool, cancelled: &impl Fn() -> bool) -> Option<Vec<Range<usize>>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    // The parser cuts a text at `_`, `[` and the like: pieces that touch are one, or words would break there.
    let mut push = |r: Range<usize>| match out.last_mut() {
        Some(last) if last.end == r.start => last.end = r.end,
        _ => out.push(r),
    };
    if markdown {
        let mut skip = 0;
        for (event, range) in Parser::new_ext(text, lint::parser_options()).into_offset_iter() {
            match event {
                Event::Start(Tag::CodeBlock(_) | Tag::MetadataBlock(_)) => skip += 1,
                Event::End(TagEnd::CodeBlock | TagEnd::MetadataBlock(_)) => skip -= 1,
                Event::Text(_) if skip == 0 => push(range),
                _ => {}
            }
        }
    } else if let Some(mut h) = Highlighter::new(name).filter(|h| h.language() != "Plain Text") {
        let mut lines = Vec::new();
        let mut at = 0;
        for line in text.split('\n') {
            lines.push(at..at + line.len());
            at += line.len() + 1;
        }
        for first in (0..lines.len()).step_by(CHUNK) {
            if cancelled() {
                return None;
            }
            let chunk = first..lines.len().min(first + CHUNK);
            let tokens = h.lines(text, chunk.clone(), |i| lines[i].clone());
            for (line, tokens) in chunk.zip(tokens) {
                let start = lines[line].start;
                // Comments are `Muted` and strings `Code`; the punctuation also `Muted` has no words in it.
                for (r, role) in tokens {
                    if matches!(role, Role::Muted | Role::Code) {
                        push(start + r.start..start + r.end);
                    }
                }
            }
        }
    } else {
        push(0..text.len());
    }
    Some(out)
}

/// Addresses, paths and numbers: nothing a dictionary knows.
fn not_prose(token: &str) -> bool {
    let token = token.trim_start_matches(['"', '\'', '`', '(', '[', '<', '{']);
    let hex = token.strip_prefix('#').is_some_and(|h| {
        h.len() >= 3
            && h.chars()
                .take_while(char::is_ascii_alphanumeric)
                .all(|c| c.is_ascii_hexdigit())
    });
    token.contains("://")
        || token.contains('@')
        || token.starts_with("www.")
        || token.starts_with("0x")
        || hex
        // `and/or` is prose, `src/main.rs` and `/usr` are not; `//word` is a comment.
        || (token.contains('/') && token.contains('.') && !token.starts_with("//"))
        || ["/", "~/", "./", "../"]
            .iter()
            .any(|p| token.strip_prefix(p).is_some_and(|rest| rest.starts_with(char::is_alphanumeric)))
}

/// The words to check in `region`, split at `_`, `-`, digits and punctuation, and at the humps of `camelCase`.
fn split_words(text: &str, region: Range<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let base = region.start;
    let mut at = 0;
    for token in text[region].split_inclusive(char::is_whitespace) {
        let start = base + at;
        at += token.len();
        if not_prose(token) {
            continue;
        }
        let chars: Vec<(usize, char)> = token.char_indices().collect();
        // Accents typed as separate marks belong to their letter.
        let letter = |i: usize| {
            chars
                .get(i)
                .is_some_and(|&(_, c)| c.is_alphabetic() || ('\u{300}'..='\u{36f}').contains(&c))
        };
        let mut i = 0;
        while i < chars.len() {
            if !letter(i) {
                // The letter of an escape (`\n`) is not part of the next word.
                let escape = chars[i].1 == '\\' && chars.get(i + 1).is_some_and(|&(_, c)| "ntrbfvaeux".contains(c));
                i += 1 + usize::from(escape);
                continue;
            }
            let mut end = i + 1;
            while letter(end) || (chars.get(end).is_some_and(|&(_, c)| c == '\'' || c == '’') && letter(end + 1)) {
                end += 1;
            }
            let mut piece = i;
            for k in i + 1..=end {
                let upper = |k: usize| chars[k].1.is_uppercase();
                let lower = |k: usize| chars[k].1.is_lowercase();
                // `camelCase` cuts before `C`, `HTMLInput` before `I`.
                let hump = k < end && upper(k) && (lower(k - 1) || (upper(k - 1) && k + 1 < end && lower(k + 1)));
                if hump || k == end {
                    let word = &chars[piece..k];
                    // Scripts written without spaces need their own dictionaries and word rules.
                    if word.len() >= MIN_CHARS && word.iter().all(|&(_, c)| c < '\u{2e80}') {
                        let last = word[word.len() - 1];
                        out.push(start + word[0].0..start + last.0 + last.1.len_utf8());
                    }
                    piece = k;
                }
            }
            i = end;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFF: &str = "SET UTF-8\n";
    const DIC: &str = "6\nhello\nworld\ncoração\nthis\nname\nBrasil\n";

    fn split(text: &str) -> Vec<&str> {
        split_words(text, 0..text.len()).into_iter().map(|r| &text[r]).collect()
    }

    fn marked<'a>(text: &'a str, name: &str, markdown: bool) -> Vec<&'a str> {
        let speller = Speller::parse(AFF, DIC);
        let found = misspelled(&speller, &Words::default(), text, name, markdown, || false);
        found.unwrap().into_iter().map(|p| &text[p.range]).collect()
    }

    #[test]
    fn a_dictionary_is_named_in_its_language() {
        assert_eq!(label("pt_BR"), "Português, Brasil (pt_BR)");
        assert_eq!(label("de_DE_frami"), "Deutsch, Deutschland (de_DE_frami)");
        assert_eq!(label("fr"), "Français (fr)");
        assert_eq!(label("en_XY"), "English (en_XY)");
        assert_eq!(label("xx_XX"), "xx_XX");
    }

    #[test]
    fn identifiers_are_split_into_words() {
        assert_eq!(
            split("camelCase snake_case kebab-case"),
            ["camel", "Case", "snake", "case", "kebab", "case"]
        );
        assert_eq!(split("HTMLInput camel2snake"), ["HTML", "Input", "camel", "snake"]);
        assert_eq!(
            split("don't don’t 'quoted' ação."),
            ["don't", "don’t", "quoted", "ação"]
        );
        assert_eq!(split(r"first\nsecond"), ["first", "second"]);
        assert_eq!(split("the cat sat 0xfeef #deadbeef #1234abcd"), [] as [&str; 0]);
        assert_eq!(
            split("see http://example.com me@mail.com src/main.rs /usr/share www.site.org"),
            [] as [&str; 0]
        );
        assert_eq!(split("//comment either/other"), ["comment", "either", "other"]);
    }

    #[test]
    fn the_tech_list_knows_products() {
        let words = Words::default().with_tech();
        for w in ["MySQL", "nginx", "rabbitmq", "Elasticsearch"] {
            assert!(words.has(w), "{w}");
        }
        assert!(
            !words.has("wrold") && !words.has("# Built-in tech terms"),
            "comments are not words"
        );
    }

    #[test]
    fn a_word_is_wrong_when_no_list_has_it() {
        assert_eq!(
            marked("Hello wrold, HELLO coração Brasil brasil", "a.txt", false),
            ["wrold", "brasil"]
        );
        let words = Words(["wrold".into()].into());
        let speller = Speller::parse(AFF, DIC);
        let found = misspelled(&speller, &words, "Wrold helo", "a.txt", false, || false).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            misspelled(&Speller::default(), &words, "helo", "a.txt", false, || false).unwrap(),
            []
        );
        assert_eq!(misspelled(&speller, &words, "helo", "a.txt", false, || true), None);
    }

    #[test]
    fn markdown_code_is_not_checked() {
        let text =
            "---\ntitel: wrong\n---\n\n# Helllo `inlinne` [wrold](pathh.md)\n\n```\nfenced eror\n```\n\n    indentd\n";
        assert_eq!(marked(text, "a.md", true), ["Helllo", "wrold"]);
    }

    #[test]
    fn source_files_are_checked_in_comments_and_strings() {
        let (done, loaded) = std::sync::mpsc::channel();
        crate::highlight::load_in_background(move || done.send(()).unwrap());
        loaded.recv().unwrap();
        let text = "fn mispelled() {\n    let anothr = \"strin helo\"; // commnt hello\n}\n";
        assert_eq!(marked(text, "a.rs", false), ["strin", "helo", "commnt"]);
    }

    #[test]
    fn dictionaries_are_found_once_and_the_language_has_a_fallback() {
        let dir = std::env::temp_dir().join(format!("fastedit-spell-{}", std::process::id()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        for (folder, name, aff) in [
            (&a, "en_US", "SET UTF-8\n"),
            (&a, "de_DE", "SET ISO8859-1\n"),
            (&a, "xx_XX", "SET KOI8-R\n"),
            (&b, "en_US", "SET UTF-8\n"),
            (&b, "pt_BR", "\u{feff}SET UTF-8\n"),
        ] {
            fs::write(folder.join(format!("{name}.aff")), aff).unwrap();
            fs::write(folder.join(format!("{name}.dic")), b"1\nsch\xf6n\n").unwrap();
        }
        let found = in_dirs(&[a.clone(), b.clone()]);
        let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["de_DE", "en_US", "pt_BR"]);
        assert_eq!(found[1].1, a.join("en_US"));
        assert_eq!(encoding(&b.join("pt_BR.aff")), Some(false));
        assert!(Speller::load(&["de_DE".into()], &found).known("schön"));

        assert_eq!(languages(&[], &found, "de_DE.UTF-8"), ["de_DE"]);
        assert_eq!(languages(&["gone".into()], &found, "fr_FR.UTF-8"), ["en_US"]);
        assert_eq!(languages(&["de_DE".into()], &found, "en_US"), ["de_DE"]);

        // Linked names are one row, and a name picked before it was hidden still counts.
        let links = dir.join("links");
        fs::create_dir_all(&links).unwrap();
        for name in ["fr", "de_DE_frami"] {
            fs::write(links.join(format!("{name}.aff")), "SET UTF-8\n").unwrap();
            fs::write(links.join(format!("{name}.dic")), "1\nbonjour\n").unwrap();
        }
        for (link, to) in [("fr_FR", "fr"), ("fr_CA", "fr"), ("de_DE", "de_DE_frami")] {
            for ext in ["aff", "dic"] {
                let file = |name| links.join(format!("{name}.{ext}"));
                std::os::unix::fs::symlink(file(to), file(link)).unwrap();
            }
        }
        let found = in_dirs(std::slice::from_ref(&links));
        let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["de_DE", "fr_CA", "fr_FR"]);
        let old = ["fr".into(), "fr_FR".into(), "de_DE_frami".into()];
        assert_eq!(languages(&old, &found, "C"), ["fr_FR", "de_DE"]);
        assert_eq!(Speller::load(&["fr_FR".into(), "fr_CA".into()], &found).dicts.len(), 1);

        let list = dir.join("words/words.txt");
        add_word(&list, "Wrold").unwrap();
        add_word(&list, "wrold").unwrap();
        add_word(&list, "other").unwrap();
        assert_eq!(fs::read_to_string(&list).unwrap(), "Wrold\nother\n");
        add_word(&list, "isn’tt").unwrap();
        add_word(&list, "isn'tt").unwrap();
        assert!(Words::load([list.as_path()]).has("ISN’TT"));
        assert_eq!(fs::read_to_string(&list).unwrap(), "Wrold\nother\nisn’tt\n");
        std::os::unix::fs::symlink(&list, dir.join("link")).unwrap();
        assert!(add_word(&dir.join("link"), "third").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
