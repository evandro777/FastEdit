//! What to offer inside the `](...` of a Markdown link: folders and files, then the headings of a Markdown file.

use percent_encoding::percent_decode_str;

use crate::{editor::is_markdown_name, markdown};

/// Every row of the list is built at each key, and one more letter narrows it anyway.
const MAX_ITEMS: usize = 50;

/// Encodes only what would end or change the target: accents stay readable.
fn encoded(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            ' ' | '(' | ')' | '<' | '>' | '#' | '?' | '%' | ':' => format!("%{:02X}", c as u32),
            c if c.is_ascii_control() => format!("%{:02X}", c as u32),
            c => c.into(),
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub struct Item {
    pub label: String,
    /// Written over the partial from byte `from` to its end.
    pub insert: String,
    pub from: usize,
    /// Nothing more to offer after this one.
    pub closes: bool,
}

/// `partial` is what is written of the target so far. `list` gives (name, is a folder) of a folder and `read` the text
/// of a file, both by a path relative to the document ("" is its own folder).
pub fn suggest(
    partial: &str,
    no_heading: &str,
    list: impl Fn(&str) -> Vec<(String, bool)>,
    read: impl Fn(&str) -> Option<String>,
) -> Vec<Item> {
    let decoded = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
    let (file, fragment) = partial.split_once('#').map_or((partial, None), |(f, h)| (f, Some(h)));
    if is_markdown_name(file)
        && let Some(text) = read(&decoded(file))
    {
        let wanted = decoded(fragment.unwrap_or_default()).to_lowercase();
        let item = |label: String, insert: String| Item {
            label,
            insert,
            from: file.len(),
            closes: true,
        };
        let none = wanted.is_empty().then(|| item(no_heading.into(), String::new()));
        let headings = markdown::headings(&text)
            .into_iter()
            .filter(|(_, slug)| slug.starts_with(&wanted))
            .map(|(title, slug)| item(title, format!("#{slug}")));
        return none.into_iter().chain(headings).take(MAX_ITEMS).collect();
    }
    if fragment.is_some() {
        return Vec::new();
    }
    let from = partial.rfind('/').map_or(0, |i| i + 1);
    let prefix = decoded(&partial[from..]).to_lowercase();
    let mut entries: Vec<(String, bool)> = list(&decoded(&partial[..from]))
        .into_iter()
        .filter(|(name, _)| name.to_lowercase().starts_with(&prefix))
        .filter(|(name, _)| prefix.starts_with('.') || !name.starts_with('.'))
        .collect();
    // Folders first.
    entries.sort_by_cached_key(|(name, dir)| (!dir, name.to_lowercase()));
    // The way up: it takes the last folder off what is written, or adds `../` when there is none to take.
    let up = "../".starts_with(&partial[from..]).then(|| {
        let written = partial[..from].trim_end_matches('/');
        let last = written.rfind('/').map_or(0, |i| i + 1);
        let (insert, from) = if matches!(&written[last..], "" | "." | "..") {
            ("../", from)
        } else {
            ("", last)
        };
        Item {
            label: "../".into(),
            insert: insert.into(),
            from,
            closes: false,
        }
    });
    let entries = entries.into_iter().map(|(name, dir)| {
        let slash = if dir { "/" } else { "" };
        Item {
            label: format!("{name}{slash}"),
            insert: format!("{}{slash}", encoded(&name)),
            from,
            closes: !dir && !is_markdown_name(&name),
        }
    });
    up.into_iter().chain(entries).take(MAX_ITEMS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(partial: &str) -> Vec<Item> {
        suggest(
            partial,
            "No heading",
            |dir| match dir {
                "" => vec![("b file.md".into(), false), (".git".into(), true), ("img".into(), true)],
                "img/" => vec![("a.png".into(), false)],
                _ => Vec::new(),
            },
            |path| (path == "b file.md").then(|| "# One\n\n## Two words\n".into()),
        )
    }

    fn inserts(partial: &str) -> Vec<(String, usize)> {
        run(partial).into_iter().map(|i| (i.insert, i.from)).collect()
    }

    #[test]
    fn folders_come_first_and_names_are_encoded() {
        assert_eq!(
            inserts(""),
            [("../".into(), 0), ("img/".into(), 0), ("b%20file.md".into(), 0)]
        );
        // Up from a folder removes it; up from the document's own folder, or from `../`, adds a step.
        assert_eq!(inserts("img/")[0], ("".into(), 0));
        assert_eq!(inserts("a/img/")[0], ("".into(), 2));
        assert_eq!(inserts("../")[0], ("../".into(), 3));
        assert_eq!(inserts("img/A"), [("a.png".into(), 4)]);
        assert_eq!(inserts(".g"), [(".git/".into(), 0)]);
        assert_eq!(encoded("ação (1).md"), "ação%20%281%29.md");
    }

    #[test]
    fn a_markdown_file_offers_its_headings() {
        assert_eq!(
            inserts("b%20file.md"),
            [("".into(), 11), ("#one".into(), 11), ("#two-words".into(), 11)]
        );
        assert_eq!(inserts("b%20file.md#tw"), [("#two-words".into(), 11)]);
    }
}
