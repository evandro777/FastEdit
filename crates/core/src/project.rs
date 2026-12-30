//! A folder opened as a project: the list of its files (for the tree and for Ctrl+E) and the ranking that finds a file
//! from a few typed letters. Reading the folder is `scan_files`, which the window runs on a thread; everything after
//! that is plain data.
//! What is left out: the person's patterns (`ScanRules::exclude`), what `.gitignore` files list, and binary files.
//! shortcut: of git's ignore files only the `.gitignore`s inside the folder are read (not one above it,
//! `.git/info/exclude` or the global one), when that gets in the way use `ignore::WalkBuilder`'s sources.
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};

/// More files than this and the scan stops: a project this big is not one to list in a sidebar.
pub const MAX_FILES: usize = 100_000;

/// The patterns a new install leaves out, in `.gitignore` syntax: build output, caches and downloaded packages.
pub const DEFAULT_EXCLUDE: &str = "node_modules/\ntarget/\n__pycache__/\nvenv/\ndist/\nbuild/\n.cache/\n.venv/\n\
.idea/\n.mypy_cache/\n.pytest_cache/\n.tox/\n.next/\n.nuxt/\n.gradle/\n.npm/\n.yarn/\n";
/// The version control's own folders (`.git` is a file in a worktree or submodule): never listed.
const VCS: &[&str] = &[".git", ".hg", ".svn"];
const BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "pdf", "zip", "gz", "xz", "bz2", "7z", "tar", "mp3", "mp4",
    "mkv", "ogg", "wav", "ttf", "otf", "woff", "woff2", "so", "o", "a", "class", "jar", "exe", "dll", "bin", "pyc",
];

/// What a scan leaves out.
#[derive(Clone, PartialEq, Debug)]
pub struct ScanRules {
    /// The person's patterns, in `.gitignore` syntax. They win over every `.gitignore`: `!.env` shows a file one hides.
    /// Like git, a `!` cannot reach inside a folder that is left out as a whole.
    pub exclude: String,
    /// Leave out what `.gitignore` files list, too.
    pub gitignore: bool,
}

impl Default for ScanRules {
    fn default() -> Self {
        Self {
            exclude: DEFAULT_EXCLUDE.into(),
            gitignore: true,
        }
    }
}

/// The files below `root` as `dir/file.md` (always with `/`), and each empty folder as `dir/`, sorted. Does not follow symlinked folders (they can loop).
pub fn scan_files(root: &Path, rules: &ScanRules) -> Vec<String> {
    let mut own = GitignoreBuilder::new(root);
    for line in rules.exclude.lines() {
        // A pattern that cannot be read (one still being typed) leaves nothing out.
        let _ = own.add_line(None, line);
    }
    let own = own.build().unwrap_or_else(|_| Gitignore::empty());
    let mut files = Vec::new();
    // Each folder waits with the `.gitignore`s that apply in it, the outermost first.
    let mut pending = vec![(root.to_path_buf(), String::new(), Rc::new(Vec::<Gitignore>::new()))];
    while let Some((dir, prefix, mut ignores)) = pending.pop() {
        let local = dir.join(".gitignore");
        // Only a regular file: reading a pipe would hang the scan.
        if rules.gitignore && fs::metadata(&local).is_ok_and(|m| m.is_file()) {
            let mut builder = GitignoreBuilder::new(&dir);
            // The error names the lines it could not read; the others still count.
            let _ = builder.add(local);
            if let Ok(found) = builder.build() {
                Rc::make_mut(&mut ignores).push(found);
            }
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut entries = entries.flatten().peekable();
        if entries.peek().is_none() && !prefix.is_empty() {
            files.push(prefix.clone());
        }
        for entry in entries {
            // The tree holds names as text, and one that is not UTF-8 could not be opened by it.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if VCS.contains(&name.as_str()) {
                continue;
            }
            let rel = format!("{prefix}{name}");
            let Ok(kind) = entry.file_type() else { continue };
            let (path, is_dir) = (entry.path(), kind.is_dir());
            // The first that says something decides: the person's patterns, then the nearest `.gitignore`.
            let verdict = std::iter::once(&own)
                .chain(ignores.iter().rev())
                .map(|g| g.matched(&path, is_dir))
                .find(|m| !m.is_none());
            if verdict.is_some_and(|m| m.is_ignore()) {
                continue;
            }
            if is_dir {
                pending.push((path, format!("{rel}/"), ignores.clone()));
            } else if kind.is_file() || (kind.is_symlink() && fs::metadata(entry.path()).is_ok_and(|m| m.is_file())) {
                let ext = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
                if !BINARY_EXTENSIONS.contains(&ext.as_str()) {
                    files.push(rel);
                }
            }
            if files.len() >= MAX_FILES {
                files.sort();
                return files;
            }
        }
    }
    files.sort();
    files
}

#[derive(Default)]
struct Node {
    dirs: BTreeMap<String, Node>,
    files: Vec<String>,
}

impl Node {
    fn insert(&mut self, file: &str) {
        match file.split_once('/') {
            Some((dir, rest)) => self.dirs.entry(dir.to_string()).or_default().insert(rest),
            // What is left of a folder's own `dir/`.
            None if file.is_empty() => {}
            None => self.files.push(file.to_string()),
        }
    }
}

/// One line of the sidebar.
#[derive(PartialEq, Eq, Debug)]
pub struct TreeRow {
    pub depth: usize,
    pub name: String,
    /// The path below the root, `docs/a.md`.
    pub rel: String,
    pub is_dir: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy)]
pub enum TreeStep {
    Up,
    Down,
    First,
    Last,
    Left,
    Right,
}

pub struct Project {
    pub root: PathBuf,
    pub files: Vec<String>,
    /// Folders that were empty when read or made, as `dir/`: no file would bring them into the tree.
    folders: Vec<String>,
    tree: Node,
    expanded: HashSet<String>,
    /// Counts changes made from the window: a scan started before one is out of date.
    pub edits: u64,
}

impl Project {
    pub fn new(root: PathBuf, files: Vec<String>) -> Self {
        let (folders, files): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.ends_with('/'));
        let mut project = Self {
            root,
            files,
            folders,
            tree: Node::default(),
            expanded: HashSet::new(),
            edits: 0,
        };
        project.rebuild();
        project
    }

    /// Takes a newer scan of the same folder, keeping the open folders that are still there. False when nothing changed.
    pub fn refresh(&mut self, files: Vec<String>) -> bool {
        let (folders, files): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.ends_with('/'));
        if files == self.files && folders == self.folders {
            return false;
        }
        (self.files, self.folders) = (files, folders);
        self.rebuild();
        let tree = &self.tree;
        self.expanded.retain(|dir| {
            dir.split('/')
                .try_fold(tree, |node, name| node.dirs.get(name))
                .is_some()
        });
        true
    }

    /// A folder made after the scan (`rel` without the final `/`).
    pub fn add_folder(&mut self, rel: &str) {
        self.edits += 1;
        let dir = format!("{rel}/");
        self.tree.insert(&dir);
        self.folders.push(dir);
    }

    /// The folder's name, for the window title and the sidebar header.
    pub fn name(&self) -> String {
        self.root
            .file_name()
            .map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned())
    }

    /// A file saved after the scan: it shows in the tree and in Ctrl+E without reading the folder again.
    pub fn add_file(&mut self, rel: &str) {
        if let Err(at) = self.files.binary_search_by(|f| f.as_str().cmp(rel)) {
            self.edits += 1;
            self.files.insert(at, rel.to_string());
            self.tree.insert(rel);
        }
    }

    /// A file or folder renamed on disk (`old` and `new` are paths below the root), without reading the folder again.
    pub fn rename(&mut self, old: &str, new: &str) {
        self.edits += 1;
        let moved = |path: &str| match path.strip_prefix(old) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{new}{rest}"),
            _ => path.to_string(),
        };
        self.files = self.files.iter().map(|f| moved(f)).collect();
        self.files.sort();
        self.folders = self.folders.iter().map(|d| moved(d)).collect();
        self.expanded = self.expanded.iter().map(|d| moved(d)).collect();
        self.rebuild();
    }

    /// A file or folder that is gone from disk.
    pub fn remove(&mut self, rel: &str) {
        self.edits += 1;
        let gone = |path: &str| {
            path.strip_prefix(rel)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        self.files.retain(|f| !gone(f));
        self.folders.retain(|d| !gone(d));
        self.expanded.retain(|d| !gone(d));
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.tree = Node::default();
        for path in self.files.iter().chain(&self.folders) {
            self.tree.insert(path);
        }
    }

    pub fn toggle(&mut self, dir: &str) {
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_string());
        }
    }

    /// A key of the tree's keyboard walk on row `at` of `rows()`: the row picked next. Right and Left also open and
    /// close folders.
    pub fn walk(&mut self, at: usize, step: TreeStep) -> usize {
        let rows = self.rows();
        let last = rows.len().saturating_sub(1);
        let at = at.min(last);
        let Some(row) = rows.get(at) else { return 0 };
        match step {
            TreeStep::Up => at.saturating_sub(1),
            TreeStep::Down => (at + 1).min(last),
            TreeStep::First => 0,
            TreeStep::Last => last,
            TreeStep::Right if row.is_dir && !row.expanded => {
                self.toggle(&row.rel);
                at
            }
            // Into an open folder; an empty one has nowhere to go.
            TreeStep::Right if rows.get(at + 1).is_some_and(|next| next.depth > row.depth) => at + 1,
            TreeStep::Right => at,
            TreeStep::Left if row.expanded => {
                self.toggle(&row.rel);
                at
            }
            TreeStep::Left => rows[..at].iter().rposition(|r| r.depth < row.depth).unwrap_or(at),
        }
    }

    /// Opens the folders above `file` and reports whether any needed opening.
    pub fn reveal(&mut self, file: &str) -> bool {
        let mut at = 0;
        let mut changed = false;
        while let Some(i) = file[at..].find('/') {
            changed |= self.expanded.insert(file[..at + i].to_string());
            at += i + 1;
        }
        changed
    }

    /// The visible lines: folders first, then files, each sorted without regard to case.
    pub fn rows(&self) -> Vec<TreeRow> {
        fn walk(node: &Node, prefix: &str, depth: usize, open: &HashSet<String>, out: &mut Vec<TreeRow>) {
            let mut dirs: Vec<_> = node.dirs.iter().collect();
            dirs.sort_by_key(|(n, _)| n.to_lowercase());
            for (name, child) in dirs {
                let rel = format!("{prefix}{name}");
                let expanded = open.contains(&rel);
                out.push(TreeRow {
                    depth,
                    name: name.clone(),
                    rel: rel.clone(),
                    is_dir: true,
                    expanded,
                });
                if expanded {
                    walk(child, &format!("{rel}/"), depth + 1, open, out);
                }
            }
            let mut files: Vec<_> = node.files.iter().collect();
            files.sort_by_key(|n| n.to_lowercase());
            for name in files {
                out.push(TreeRow {
                    depth,
                    name: name.clone(),
                    rel: format!("{prefix}{name}"),
                    is_dir: false,
                    expanded: false,
                });
            }
        }
        let mut out = Vec::new();
        walk(&self.tree, "", 0, &self.expanded, &mut out);
        out
    }
}

fn is_boundary(c: char) -> bool {
    matches!(c, '/' | '_' | '-' | '.' | ' ')
}

/// Lower case with the accent dropped, so "rapida" finds "Rápida" and "TOP" finds "top".
/// shortcut: Latin letters only (Latin-1 and Latin Extended-A by hand), when other scripts matter use unicode-normalization.
fn fold(c: char) -> char {
    // Almost every letter of a path, and ranking folds all of them at each key.
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'è'..='ë' | 'ē' | 'ę' | 'ě' => 'e',
        'ì'..='ï' | 'ī' | 'į' => 'i',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ù'..='ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'š' | 'ś' => 's',
        'ž' | 'ź' | 'ż' => 'z',
        _ => c,
    }
}

fn fold_query(query: &str) -> Vec<char> {
    query.chars().filter(|c| !c.is_whitespace()).map(fold).collect()
}

/// Buffers `find` reuses from one file to the next, so ranking a big project does not allocate for each.
#[derive(Default)]
struct Scratch {
    chars: Vec<char>,
    folded: Vec<char>,
    /// Which letters of the last `hay` matched.
    flags: Vec<bool>,
}

/// How well `query` (folded) matches `hay`, or None. A run of the query that starts a word wins over letters spread out;
/// otherwise it is a subsequence where letters that run together and letters at the start of a word score more.
fn find(query: &[char], hay: &str, s: &mut Scratch) -> Option<i32> {
    let Scratch { chars, folded, flags } = s;
    chars.clear();
    chars.extend(hay.chars());
    folded.clear();
    folded.extend(chars.iter().map(|&c| fold(c)));
    flags.clear();
    flags.resize(chars.len(), false);
    let n = query.len();
    let at_word = |i: usize| i == 0 || is_boundary(chars[i - 1]);
    if let Some(i) = (0..(folded.len() + 1).saturating_sub(n)).find(|&i| at_word(i) && folded[i..i + n] == *query) {
        flags[i..i + n].fill(true);
        return Some(n as i32 * 26 + 40);
    }
    let (mut qi, mut total, mut run) = (0, 0, false);
    for (i, &c) in folded.iter().enumerate() {
        if qi < n && c == query[qi] {
            total += 1 + if run { 10 } else { 0 } + if at_word(i) { 15 } else { 0 };
            flags[i] = true;
            qi += 1;
            run = true;
        } else {
            run = false;
        }
    }
    (qi == n).then_some(total)
}

/// `name` cut into runs, each marked when `query` matched its letters (the same walk `rank` does, so the letters lit
/// are the ones that counted). A name the query does not fit (the match was in the folders) is one plain run.
pub fn match_runs(query: &str, name: &str) -> Vec<(String, bool)> {
    let query = fold_query(query);
    let mut s = Scratch::default();
    let matched = !query.is_empty() && find(&query, name, &mut s).is_some();
    // A failed search leaves the letters it did find marked.
    let flags = if matched {
        s.flags
    } else {
        vec![false; name.chars().count()]
    };
    let mut runs: Vec<(String, bool)> = Vec::new();
    for (c, hit) in name.chars().zip(flags) {
        match runs.last_mut() {
            Some((text, same)) if *same == hit => text.push(c),
            _ => runs.push((c.to_string(), hit)),
        }
    }
    runs
}

/// Indexes into `files` of the best matches for `query`, best first, at most `limit`. A match inside the file name beats
/// one spread over the folders; a shorter path breaks ties. An empty query matches everything in the given order.
pub fn rank(query: &str, files: &[String], limit: usize) -> Vec<usize> {
    let query = fold_query(query);
    if query.is_empty() {
        return (0..files.len().min(limit)).collect();
    }
    let mut scratch = Scratch::default();
    let mut scored: Vec<(i32, usize)> = files
        .iter()
        .enumerate()
        .filter_map(|(i, path)| {
            // Most paths do not hold the letters at all: this says so without filling the buffers.
            let mut letters = path.chars().map(fold);
            if !query.iter().all(|q| letters.any(|c| c == *q)) {
                return None;
            }
            let name = path.rsplit_once('/').map_or(path.as_str(), |(_, n)| n);
            let s = find(&query, name, &mut scratch)
                .map(|s| s + 1000)
                .or_else(|| find(&query, path, &mut scratch))?;
            Some((s * 4 - path.len() as i32, i))
        })
        .collect();
    let best_first = |a: &(i32, usize), b: &(i32, usize)| b.0.cmp(&a.0).then(files[a.1].cmp(&files[b.1]));
    // Only the best `limit` are put in order.
    if limit > 0 && scored.len() > limit {
        scored.select_nth_unstable_by(limit - 1, best_first);
        scored.truncate(limit);
    }
    scored.sort_by(best_first);
    scored.into_iter().take(limit).map(|(_, i)| i).collect()
}

/// A match of the search in all files, with the part of its line to show around it.
pub struct Hit {
    pub file: String,
    /// Counted from 1.
    pub line: usize,
    /// Where the match starts in the line, in bytes.
    pub col: usize,
    /// The length of the match in bytes (`matched` may be cut shorter).
    pub len: usize,
    pub before: String,
    pub matched: String,
    pub after: String,
}

/// Characters of the line shown before a match, and in all: a result is one row.
const BEFORE: usize = 20;
// Enough to fill the 900 px search card; the row cuts what does not fit.
const SNIPPET: usize = 140;

/// The byte range in `line` of the first match of `needle` (folded), ignoring case and accents like `rank`.
fn find_folded(line: &str, needle: &str) -> Option<(usize, usize)> {
    // Most lines of most files, and nothing in them changes length.
    if line.is_ascii() {
        let col = line.to_ascii_lowercase().find(needle)?;
        return Some((col, col + needle.len()));
    }
    let folded: String = line.chars().map(fold).collect();
    let at = folded.find(needle)?;
    // `fold` gives one letter for one, so letters are counted in `folded` and found again in `line`.
    let mut offsets = line.char_indices().map(|(i, _)| i).chain([line.len()]);
    let col = offsets.nth(folded[..at].chars().count())?;
    let end = offsets.nth(needle.chars().count() - 1)?;
    Some((col, end))
}

/// The first place `query` appears in each line, ignoring case and accents, at most
/// `limit`. A file comes with its text when it is open, else `read` gets it. Stops between files once `cancelled`.
/// shortcut: every search reads the files again; keep an index if big projects make it slow.
pub fn grep(
    files: &[(String, Option<String>)],
    read: impl Fn(&str) -> Option<String>,
    query: &str,
    cancelled: impl Fn() -> bool,
    limit: usize,
) -> Vec<Hit> {
    let mut hits = Vec::new();
    if query.is_empty() {
        return hits;
    }
    // Spaces count here, unlike in `fold_query`.
    let needle: String = query.chars().map(fold).collect();
    for (file, open) in files {
        if cancelled() || hits.len() >= limit {
            break;
        }
        // The same line breaks as the editor's, so the line numbers agree.
        let Some(text) = open
            .clone()
            .or_else(|| read(file).map(|t| crate::buffer::normalize(&t)))
        else {
            continue;
        };
        for (n, line) in text.split('\n').enumerate() {
            // One row per line: it jumps to the line, and more files fit under the limit.
            if let Some((col, end)) = find_folded(line, &needle) {
                let mut start = line[..col].char_indices().rev().nth(BEFORE - 1).map_or(0, |(i, _)| i);
                // A cut inside a word starts at the next one.
                let cut = start > 0;
                if cut
                    && !line[..start].ends_with([' ', '\t'])
                    && let Some(space) = line[start..col].find([' ', '\t'])
                {
                    start += space + 1;
                }
                let mut before = line[start..col].trim_start().to_string();
                if cut {
                    before.insert(0, '…');
                }
                let matched: String = line[col..end].chars().take(SNIPPET).collect();
                let room = SNIPPET.saturating_sub(before.chars().count() + matched.chars().count());
                let mut after: String = line[end..].chars().take(room).collect();
                if line[end..].chars().nth(room).is_some() {
                    after.push('…');
                }
                hits.push(Hit {
                    file: file.clone(),
                    line: n + 1,
                    col,
                    len: end - col,
                    before: before.replace('\t', " "),
                    matched: matched.replace('\t', " "),
                    after: after.replace('\t', " "),
                });
            }
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

/// Which icon a file gets, as an index into the lists of `ui/fileicon.slint` (0 is the plain one). Whole names win
/// over extensions, as in VS Code.
pub fn file_kind(name: &str) -> i32 {
    let name = name.to_ascii_lowercase();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    match name.as_str() {
        "readme" | "readme.md" | "readme.txt" => return 2,
        "license" | "license.md" | "license.txt" | "copying" => return 3,
        "dockerfile" | ".dockerignore" => return 25,
        "makefile" => return 26,
        ".gitignore" | ".gitattributes" | ".gitmodules" => return 27,
        _ => {}
    }
    if stem.starts_with("docker-compose") && matches!(ext, "yml" | "yaml") {
        return 25;
    }
    // `.env.example` and the like.
    if name.starts_with(".env.") {
        return 10;
    }
    match ext {
        "md" | "markdown" => 1,
        "rs" => 4,
        "py" => 5,
        "js" | "mjs" | "cjs" | "jsx" => 6,
        "ts" | "tsx" => 7,
        "json" => 8,
        "yml" | "yaml" => 9,
        "toml" | "ini" | "cfg" | "conf" | "env" | "editorconfig" | "properties" => 10,
        "xml" => 11,
        "html" | "htm" => 12,
        "css" => 13,
        "scss" | "sass" => 14,
        "c" | "h" => 15,
        "cpp" | "hpp" | "cc" => 16,
        "go" => 17,
        "java" => 18,
        "php" => 19,
        "sh" | "bash" | "zsh" | "fish" => 20,
        "sql" => 21,
        "lock" => 22,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" => 23,
        "svg" => 24,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_kind_follows_the_whole_name_then_the_extension_in_any_case() {
        let by_ext = ["a.bin", "NOTES.MD", "x.tar.rs", "a.json", "logo.PNG", "notes", "md"].map(file_kind);
        assert_eq!(by_ext, [0, 1, 4, 8, 23, 0, 0]);
        let by_name = [
            "README.md",
            "LICENSE",
            "Dockerfile",
            "docker-compose.override.yml",
            "Makefile",
        ]
        .map(file_kind);
        assert_eq!(by_name, [2, 3, 25, 25, 26]);
        assert_eq!(
            [".env", ".env.example", ".gitignore", ".editorconfig"].map(file_kind),
            [10, 10, 27, 10]
        );
    }

    #[test]
    fn the_tree_walk_opens_closes_and_goes_to_the_parent() {
        use TreeStep::*;
        let files = ["a/b/c.md", "z.md"].map(String::from).to_vec();
        let mut p = Project::new(PathBuf::from("/p"), files);
        assert_eq!(p.walk(0, Left), 0, "a closed top folder stays");
        assert_eq!(p.walk(0, Right), 0);
        assert_eq!(p.walk(0, Right), 1, "a second Right goes in");
        p.walk(1, Right);
        assert_eq!(p.walk(2, Left), 1, "a file goes to its folder");
        assert_eq!(p.walk(1, Left), 1, "an open folder closes first");
        assert_eq!(p.walk(1, Left), 0);
        assert_eq!((p.walk(0, Up), p.walk(0, Last), p.walk(99, Down)), (0, 2, 2));
    }

    #[test]
    fn a_refresh_shows_new_files_and_keeps_the_folders_that_are_left_open() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut p = Project::new("/x".into(), names(&["a/1.md", "b/2.md"]));
        p.toggle("a");
        p.toggle("b");
        assert!(!p.refresh(names(&["a/1.md", "b/2.md"])));
        assert!(p.refresh(names(&["a/1.md", "a/new.md", "empty/"])));
        assert_eq!(p.files, ["a/1.md", "a/new.md"]);
        let rows: Vec<_> = p.rows().into_iter().map(|r| (r.rel, r.expanded)).collect();
        let want = [("a", true), ("a/1.md", false), ("a/new.md", false), ("empty", false)];
        assert_eq!(rows, want.map(|(rel, open)| (rel.to_string(), open)));
        // A folder that comes back later is closed.
        assert!(p.refresh(names(&["a/1.md", "b/2.md"])));
        assert!(p.rows().iter().any(|r| r.rel == "b" && !r.expanded));
    }

    #[test]
    fn rename_and_remove_take_a_folder_with_them_but_not_its_namesakes() {
        let files = ["a.md", "docs/b.md", "docs-old/c.md"].map(String::from).to_vec();
        let mut p = Project::new(PathBuf::from("/p"), files);
        p.toggle("docs");
        p.rename("docs", "notes");
        assert_eq!(p.files, ["a.md", "docs-old/c.md", "notes/b.md"]);
        assert!(p.rows().iter().any(|r| r.rel == "notes/b.md"), "stays expanded");
        p.remove("notes");
        assert_eq!(p.files, ["a.md", "docs-old/c.md"]);
        p.remove("a.md");
        assert_eq!(p.files, ["docs-old/c.md"]);
    }

    #[test]
    fn grep_ignores_case_and_accents_and_keeps_the_bytes_of_the_line() {
        let files = [("a.md".to_string(), Some("é A AÇÃO rápida".to_string()))];
        for (query, found) in [("acao", "AÇÃO"), ("Ação R", "AÇÃO r"), ("RAPIDA", "rápida"), ("é", "é")] {
            let hit = &grep(&files, |_| None, query, || false, 10)[0];
            let line = files[0].1.as_deref().unwrap();
            assert_eq!(
                (&line[hit.col..hit.col + hit.len], hit.matched.as_str()),
                (found, found)
            );
        }
    }

    #[test]
    fn grep_finds_lines_in_open_texts_and_files() {
        let files = [
            ("open.md".to_string(), Some("nothing\n  A Cat, a cat".to_string())),
            ("disk.md".to_string(), None),
            ("binary".to_string(), None),
        ];
        let read = |f: &str| match f {
            // The open text wins over this.
            "open.md" => Some("cat on disk".to_string()),
            "disk.md" => Some("x\r\ny\rçç cat".to_string()),
            _ => None,
        };
        let hits = grep(&files, read, "CAT", || false, 10);
        let found: Vec<_> = hits.iter().map(|h| (h.file.as_str(), h.line, h.col)).collect();
        // Two hits in one line are one row.
        assert_eq!(found, [("open.md", 2, 4), ("disk.md", 3, 5)]);
        assert_eq!(
            (
                hits[0].before.as_str(),
                hits[0].matched.as_str(),
                hits[0].after.as_str()
            ),
            ("A ", "Cat", ", a cat")
        );
        assert_eq!(grep(&files, read, "cat", || false, 1).len(), 1);
        assert!(grep(&files, read, "cat", || true, 10).is_empty());
        assert!(grep(&files, read, "", || false, 10).is_empty());
        // A long line of wide characters is cut between characters.
        let long = [(
            "l".to_string(),
            Some(format!("{}cat{}", "é".repeat(100), "ü".repeat(200))),
        )];
        let hit = &grep(&long, read, "cat", || false, 10)[0];
        // "…" and 20 characters before, the match, and the rest of the 140 with its own "…".
        assert_eq!((hit.before.chars().count(), hit.after.chars().count()), (21, 117));
        assert!(hit.after.ends_with('…'));
        let words = [(
            "w".to_string(),
            Some("watering the plants on the balcony cat".to_string()),
        )];
        assert_eq!(grep(&words, read, "cat", || false, 1)[0].before, "…on the balcony ");
    }

    fn names(files: &[&str]) -> Vec<String> {
        files.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn match_runs_mark_the_letters_that_matched() {
        let run = |t: &str, hit| (t.to_string(), hit);
        assert_eq!(
            match_runs("rdm", "README.md"),
            vec![run("R", true), run("EA", false), run("DM", true), run("E.md", false)]
        );
        assert_eq!(match_runs("", "todo.txt"), vec![run("todo.txt", false)]);
        // Not a subsequence of the name (the match was in the folder): nothing is lit.
        assert_eq!(match_runs("docs", "soil.md"), vec![run("soil.md", false)]);
        assert!(match_runs("x", "").is_empty());
    }

    fn shape(p: &Project) -> Vec<(usize, String, bool)> {
        p.rows().into_iter().map(|r| (r.depth, r.name, r.is_dir)).collect()
    }

    fn row(depth: usize, name: &str, is_dir: bool) -> (usize, String, bool) {
        (depth, name.to_string(), is_dir)
    }

    #[test]
    fn the_tree_lists_folders_first_and_opens_one_level_at_a_time() {
        let mut p = Project::new(
            "/x/notes".into(),
            names(&["b.md", "A.md", "docs/z.md", "docs/img/p.md", "src/main.rs"]),
        );
        assert_eq!(
            shape(&p),
            [
                row(0, "docs", true),
                row(0, "src", true),
                row(0, "A.md", false),
                row(0, "b.md", false)
            ]
        );
        p.toggle("docs");
        assert_eq!(
            shape(&p),
            [
                row(0, "docs", true),
                row(1, "img", true),
                row(1, "z.md", false),
                row(0, "src", true),
                row(0, "A.md", false),
                row(0, "b.md", false)
            ]
        );
        p.toggle("docs");
        assert_eq!(shape(&p).len(), 4);
        assert_eq!(p.name(), "notes");
    }

    #[test]
    fn a_saved_file_joins_the_list_and_the_tree_once() {
        let mut p = Project::new("/x".into(), names(&["a.md", "d/b.md"]));
        p.add_file("d/new.md");
        p.add_file("d/new.md");
        assert_eq!(p.files, ["a.md", "d/b.md", "d/new.md"]);
        p.reveal("d/new.md");
        let got: Vec<_> = p.rows().into_iter().map(|r| r.rel).collect();
        assert_eq!(got, ["d", "d/b.md", "d/new.md", "a.md"]);
    }

    #[test]
    fn reveal_opens_every_folder_above_a_file() {
        let mut p = Project::new("/x".into(), names(&["a/b/c/d.md", "a/e.md"]));
        p.reveal("a/b/c/d.md");
        let got: Vec<_> = p.rows().into_iter().map(|r| r.rel).collect();
        assert_eq!(got, ["a", "a/b", "a/b/c", "a/b/c/d.md", "a/e.md"]);
    }

    #[test]
    fn a_match_in_the_file_name_beats_one_in_the_folders() {
        let files = names(&[
            "notes/readme.md",
            "readme-notes/a.md",
            "docs/plan.md",
            "docs/notes/plan-b.md",
        ]);
        let top = |q: &str| {
            rank(q, &files, 10)
                .into_iter()
                .map(|i| files[i].as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(top("readme")[0], "notes/readme.md");
        assert_eq!(top("plan"), ["docs/plan.md", "docs/notes/plan-b.md"]);
        // Letters spread over the path still match, name matches first.
        assert_eq!(top("dnp"), ["docs/notes/plan-b.md"]);
        assert!(top("zzz").is_empty());
    }

    #[test]
    fn the_start_of_words_and_runs_of_letters_score_higher() {
        let files = names(&["a/xxmdxx.txt", "a/my-doc.txt", "a/mydoc.txt"]);
        let got = rank("md", &files, 10);
        // "md" starts two words in my-doc, starts one in mydoc, and only runs together in the middle of xxmdxx.
        let order: Vec<_> = got.iter().map(|&i| files[i].as_str()).collect();
        assert_eq!(order, ["a/my-doc.txt", "a/mydoc.txt", "a/xxmdxx.txt"]);
    }

    #[test]
    fn empty_query_lists_the_first_files_and_the_limit_applies() {
        let files = names(&["a", "b", "c"]);
        assert_eq!(rank("", &files, 2), [0, 1]);
        assert_eq!(rank("  ", &files, 10), [0, 1, 2]);
        assert_eq!(rank("a", &files, 0), Vec::<usize>::new());
    }

    #[test]
    fn a_whole_word_beats_scattered_letters_and_accents_are_ignored() {
        let files = names(&[
            "a/Torta de palmito.md",
            "b/Receitas Top, índice.md",
            "c/Torta rápida.md",
        ]);
        let first = |q: &str| files[rank(q, &files, 5)[0]].clone();
        assert_eq!(first("top"), "b/Receitas Top, índice.md");
        assert_eq!(first("rapida"), "c/Torta rápida.md");
        assert_eq!(first("indice"), "b/Receitas Top, índice.md");
        let lit: Vec<_> = match_runs("rápida", "Torta rápida.md")
            .into_iter()
            .filter(|r| r.1)
            .collect();
        assert_eq!(lit, [("rápida".to_string(), true)]);
    }

    #[test]
    fn matching_ignores_case() {
        let files = names(&["Docs/README.md"]);
        assert_eq!(rank("readme", &files, 5), [0]);
        assert_eq!(rank("DOCS", &files, 5), [0]);
    }

    fn temp_tree() -> PathBuf {
        // One per call: tests run side by side and must not rebuild each other's tree.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("fastedit-project-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (dir, file) in [
            ("", "top.md"),
            ("docs", "a.md"),
            ("docs/deep", "b.txt"),
            (".git", "config"),
            ("node_modules/pkg", "index.js"),
            ("target", "out.rs"),
            ("img", "logo.png"),
            ("img", "notes.md"),
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join(file), "x").unwrap();
        }
        fs::write(root.join(".hidden.md"), "x").unwrap();
        root
    }

    #[test]
    fn scan_skips_hidden_and_build_folders_and_binary_files_but_lists_dotfiles() {
        let root = temp_tree();
        assert_eq!(
            scan_files(&root, &ScanRules::default()),
            [".hidden.md", "docs/a.md", "docs/deep/b.txt", "img/notes.md", "top.md"]
        );
    }

    #[test]
    fn hidden_folders_are_listed_but_not_the_caches_or_version_control() {
        let root = std::env::temp_dir().join(format!("fastedit-hidden-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in [".saml-configurations", ".cache", ".svn", "x"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [".saml-configurations/README.md", ".cache/x.txt", ".svn/x", "x/saml.key"] {
            fs::write(root.join(file), "x").unwrap();
        }
        let files = scan_files(&root, &ScanRules::default());
        assert_eq!(files, [".saml-configurations/README.md", "x/saml.key"]);
        // The folder finds its files, after the files whose own name matches.
        assert_eq!(rank("saml", &files, 5), [1, 0]);
        assert_eq!(rank(".saml-configurations", &files, 5), [0]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn gitignore_hides_files_and_the_own_patterns_win_over_it() {
        let root = std::env::temp_dir().join(format!("fastedit-ignore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).unwrap();
        for (file, text) in [
            (".gitignore", ".env\n[\n*.log\n"),
            ("sub/.gitignore", "local.txt\n!keep.log\n"),
            (".env", "x"),
            ("local.txt", "x"),
            ("keep.log", "x"),
            ("sub/.env", "x"),
            ("sub/local.txt", "x"),
            ("sub/keep.log", "x"),
        ] {
            fs::write(root.join(file), text).unwrap();
        }
        let scan = |exclude: &str, gitignore| {
            let exclude = exclude.into();
            scan_files(&root, &ScanRules { exclude, gitignore })
        };
        let kept = [".gitignore", "local.txt", "sub/.gitignore", "sub/keep.log"];
        assert_eq!(scan("", true), kept);
        assert_eq!(
            scan("[\n!.env\nlocal.txt", true),
            [".env", ".gitignore", "sub/.env", "sub/.gitignore", "sub/keep.log"]
        );
        assert_eq!(scan("", false).len(), 8);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_empty_folder_is_in_the_tree_but_is_not_a_file() {
        let root = std::env::temp_dir().join(format!("fastedit-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("new")).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/a.md"), "x").unwrap();
        let mut p = Project::new(root.clone(), scan_files(&root, &ScanRules::default()));
        fs::remove_dir_all(&root).unwrap();
        assert!(!p.files.iter().any(|f| f.ends_with('/')));
        p.add_folder("docs/made");
        p.toggle("docs");
        let dirs = |p: &Project| {
            p.rows()
                .into_iter()
                .filter(|r| r.is_dir)
                .map(|r| r.rel)
                .collect::<Vec<_>>()
        };
        assert!(dirs(&p).contains(&"new".into()) && dirs(&p).contains(&"docs/made".into()));
        p.rename("new", "renamed");
        p.remove("docs/made");
        assert!(dirs(&p).contains(&"renamed".into()) && !dirs(&p).contains(&"docs/made".into()));
    }

    #[cfg(unix)]
    #[test]
    fn scan_leaves_out_names_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let root = std::env::temp_dir().join(format!("fastedit-scan-latin1-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), "x").unwrap();
        fs::write(root.join("ok.txt"), "x").unwrap();
        assert_eq!(scan_files(&root, &ScanRules::default()), ["ok.txt"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_a_symlinked_folder_but_lists_a_symlinked_file() {
        let root = temp_tree();
        std::os::unix::fs::symlink(&root, root.join("docs/loop")).unwrap();
        std::os::unix::fs::symlink(root.join("top.md"), root.join("link.md")).unwrap();
        let files = scan_files(&root, &ScanRules::default());
        assert!(files.contains(&"link.md".to_string()));
        assert!(!files.iter().any(|f| f.contains("loop")), "{files:?}");
    }
}
