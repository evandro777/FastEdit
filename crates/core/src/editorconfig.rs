//! `.editorconfig` (editorconfig.org): what the files of a folder say about indent, line endings and saving.
//! The files come with any folder someone opens, so nothing in them may crash or freeze the editor.

use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Preferences: off, every file reads as one with no rules. Global, so no caller of `style_for` can forget to ask.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

const NAME: &str = ".editorconfig";
const MAX_FILE: u64 = 64 * 1024;
const MAX_PATTERN: usize = 1024;
/// How many patterns the `{a,b}` of one section may expand to.
const MAX_ALTERNATIVES: usize = 256;

/// `None` or `false` means the files say nothing, so the editor keeps its own way.
#[derive(Default, Debug, PartialEq, Clone)]
pub struct Style {
    /// None also for `indent_size = tab`, which follows the tab width.
    pub indent_size: Option<usize>,
    pub tab_width: Option<usize>,
    pub tabs: Option<bool>,
    pub crlf: Option<bool>,
    pub trim: bool,
    pub final_newline: bool,
}

/// The rules for the file `path`: every `.editorconfig` from its folder up to the first that says `root = true`.
/// Nearer files and later sections win.
pub fn style_for(path: &Path) -> Style {
    if !ENABLED.load(Ordering::Relaxed) {
        return Style::default();
    }
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut found = Vec::new();
    for dir in path.ancestors().skip(1) {
        let file = dir.join(NAME);
        // Not a pipe or a device: reading one could never end.
        if !fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else { continue };
        let root = pairs(&text)
            .take_while(|(section, ..)| section.is_none())
            .any(|(_, key, value)| key == "root" && value == "true");
        found.push((dir, text));
        if root {
            break;
        }
    }
    let mut style = Style::default();
    for (dir, text) in found.iter().rev() {
        let Ok(relative) = path.strip_prefix(dir) else { continue };
        let relative = relative.to_string_lossy();
        for (section, key, value) in pairs(text) {
            if section.is_some_and(|s| matches(s, &relative)) {
                set(&mut style, &key, &value);
            }
        }
    }
    style
}

/// The `key = value` lines with the section they are in, keys and values in lower case.
fn pairs(text: &str) -> impl Iterator<Item = (Option<&str>, String, String)> {
    let mut section = None;
    text.trim_start_matches('\u{feff}').lines().filter_map(move |line| {
        let line = line.trim();
        if line.starts_with(['#', ';']) {
            return None;
        }
        // Only the outer brackets: a pattern may have its own.
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = Some(name);
            return None;
        }
        let (key, value) = line.split_once('=')?;
        Some((
            section,
            key.trim().to_ascii_lowercase(),
            value.trim().to_ascii_lowercase(),
        ))
    })
}

/// A value that is not understood (`unset` included) clears what was said before.
fn set(style: &mut Style, key: &str, value: &str) {
    let flag = value == "true";
    match key {
        "indent_style" => style.tabs = pick(value, "tab", "space"),
        "end_of_line" => style.crlf = pick(value, "crlf", "lf"),
        "indent_size" => style.indent_size = columns(value),
        "tab_width" => style.tab_width = columns(value),
        "trim_trailing_whitespace" => style.trim = flag,
        // shortcut: `false` leaves the end alone instead of removing the last newline, when a project needs that.
        "insert_final_newline" => style.final_newline = flag,
        _ => {}
    }
}

/// 0 would divide by zero, and a huge one would fill the file with spaces.
fn columns(value: &str) -> Option<usize> {
    value.parse().ok().filter(|n| (1..=16).contains(n))
}

fn pick(value: &str, yes: &str, no: &str) -> Option<bool> {
    (value == yes || value == no).then_some(value == yes)
}

/// Does the section `[pattern]` cover the file at `relative`? A pattern without `/` is about the name, in any folder.
/// shortcut: no `{1..9}` number ranges, when a project needs them.
fn matches(pattern: &str, relative: &str) -> bool {
    if pattern.len() > MAX_PATTERN {
        return false;
    }
    let target = if pattern.contains('/') {
        relative
    } else {
        relative.rsplit('/').next().unwrap_or(relative)
    };
    let target: Vec<char> = target.chars().collect();
    let mut left = MAX_ALTERNATIVES;
    expand(pattern.strip_prefix('/').unwrap_or(pattern), &mut left, &|p| {
        glob(&p.chars().collect::<Vec<_>>(), &target)
    })
}

/// Tries `found` on every pattern the braces of `pattern` stand for.
fn expand(pattern: &str, left: &mut usize, found: &dyn Fn(&str) -> bool) -> bool {
    // Here and not only before `found`: the walk over the choices is itself exponential.
    if *left == 0 {
        return false;
    }
    let mut depth = 0;
    let mut open = 0;
    let mut commas = Vec::new();
    for (i, c) in pattern.char_indices() {
        match c {
            '{' => {
                if depth == 0 {
                    open = i;
                    commas.clear();
                }
                depth += 1;
            }
            ',' if depth == 1 => commas.push(i),
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 && !commas.is_empty() {
                    let mut from = open + 1;
                    return commas.iter().chain([&i]).any(|&to| {
                        let one = format!("{}{}{}", &pattern[..open], &pattern[from..to], &pattern[i + 1..]);
                        from = to + 1;
                        expand(&one, left, found)
                    });
                }
            }
            _ => {}
        }
    }
    *left -= 1;
    found(pattern)
}

/// `*`, `**`, `?`, `[abc]`, `[!a-z]` and `\x`. It follows every possible place in `text` at once, so a pattern full of
/// stars costs no more than its length times the text's (backtracking would take forever on some).
fn glob(pattern: &[char], text: &[char]) -> bool {
    // `at[i]`: the pattern read so far can cover exactly the first `i` chars.
    let mut at = vec![false; text.len() + 1];
    at[0] = true;
    let mut p = 0;
    while p < pattern.len() {
        let c = pattern[p];
        p += 1;
        if c == '*' {
            let deep = pattern.get(p) == Some(&'*');
            p += usize::from(deep);
            // `**/` is also no folder at all: `a/**/b` covers `a/b`.
            let folders = deep && pattern.get(p) == Some(&'/');
            p += usize::from(folders);
            let mut open = false;
            let mut next = vec![false; text.len() + 1];
            for i in 0..=text.len() {
                if folders {
                    next[i] = at[i] || (open && i > 0 && text[i - 1] == '/');
                    open |= at[i];
                } else {
                    open = at[i] || (open && (deep || text[i - 1] != '/'));
                    next[i] = open;
                }
            }
            at = next;
            continue;
        }
        let class = (c == '[')
            .then(|| pattern[p..].iter().position(|&c| c == ']'))
            .flatten()
            .map(|len| {
                let inside = &pattern[p..p + len];
                p += len + 1;
                inside
            });
        let literal = match c {
            '\\' if p < pattern.len() => {
                p += 1;
                pattern[p - 1]
            }
            other => other,
        };
        for i in (0..text.len()).rev() {
            let t = text[i];
            let fits = match class {
                Some(inside) => t != '/' && in_class(inside, t),
                None if c == '?' => t != '/',
                None => t == literal,
            };
            at[i + 1] = at[i] && fits;
        }
        at[0] = false;
    }
    at[text.len()]
}

fn in_class(mut inside: &[char], c: char) -> bool {
    let not = inside.first() == Some(&'!');
    if not {
        inside = &inside[1..];
    }
    let mut hit = false;
    while let Some(&first) = inside.first() {
        if inside.len() > 2 && inside[1] == '-' {
            hit |= (first..=inside[2]).contains(&c);
            inside = &inside[3..];
        } else {
            hit |= first == c;
            inside = &inside[1..];
        }
    }
    hit != not
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_patterns() {
        for (pattern, path) in [
            ("*", "a/b.rs"),
            ("*.md", "docs/deep/n.md"),
            ("*.{yml,yaml}", ".github/ci.yaml"),
            ("{a,{b,c}}.txt", "c.txt"),
            ("[Mm]akefile", "x/makefile"),
            ("[!a-c].rs", "d.rs"),
            ("docs/**", "docs/a/b.md"),
            ("docs/**/n.md", "docs/n.md"),
            ("docs/**/n.md", "docs/a/b/n.md"),
            ("/top.md", "top.md"),
            ("?.c", "a.c"),
        ] {
            assert!(matches(pattern, path), "{pattern} {path}");
        }
        for (pattern, path) in [
            ("*.md", "n.mdx"),
            ("docs/*", "docs/a/b.md"),
            ("/top.md", "sub/top.md"),
            ("docs/**/n.md", "docs/an.md"),
            ("[!a-c].rs", "b.rs"),
            ("{single}", "single"),
        ] {
            assert!(!matches(pattern, path), "{pattern} {path}");
        }
        // Patterns made to be slow must end.
        assert!(!matches(&"*a".repeat(200), &"a".repeat(100)));
        assert!(!matches(&"{a,b}".repeat(60), "x"));
    }

    #[test]
    fn nearer_files_and_later_sections_win_and_root_stops_the_walk() {
        let top = std::env::temp_dir().join(format!("fastedit-editorconfig-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let sub = top.join("p/sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(top.join(NAME), "root=true\n[*]\ntrim_trailing_whitespace = true\n").unwrap();
        fs::write(
            top.join("p").join(NAME),
            "ROOT = True\n# note\n[*]\nIndent_Style = Tab\nindent_size = 8\ntab_width = 3\nend_of_line = crlf\ninsert_final_newline = true\n[*.md]\ninsert_final_newline = unset\n",
        )
        .unwrap();
        fs::write(sub.join(NAME), "[*]\nindent_size = 2\n[*.md]\nindent_size = 0\n").unwrap();
        let expected = Style {
            indent_size: Some(2),
            tab_width: Some(3),
            tabs: Some(true),
            crlf: Some(true),
            trim: false,
            final_newline: true,
        };
        assert_eq!(style_for(&sub.join("a.rs")), expected);
        let md = style_for(&sub.join("a.md"));
        assert_eq!((md.indent_size, md.final_newline), (None, false));
        fs::remove_dir_all(&top).unwrap();
    }
}
