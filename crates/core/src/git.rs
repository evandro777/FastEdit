//! What `git status` says about a project folder. No process is run here (the app does that on a thread), so the
//! parsing is unit-tested without a repository.

/// One file in `git status --porcelain=v1`: `staged` is the X column (index against HEAD), `unstaged` the Y column
/// (working tree against index). `?` in both means untracked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// Path below the project folder, with `/`.
    pub rel: String,
    pub staged: char,
    pub unstaged: char,
}

impl Change {
    /// An unmerged path: both sides changed it, or one deleted what the other changed.
    pub fn conflict(&self) -> bool {
        matches!(
            (self.staged, self.unstaged),
            ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')
        )
    }

    pub fn untracked(&self) -> bool {
        self.staged == '?'
    }

    /// In the index, ready to commit. A conflict is never here: it is not ready until it is added again.
    pub fn is_staged(&self) -> bool {
        !self.conflict() && !self.untracked() && self.staged != ' '
    }

    /// Changed in the working tree since the index (also conflicts and untracked files).
    pub fn is_unstaged(&self) -> bool {
        self.conflict() || self.untracked() || self.unstaged != ' '
    }

    /// The one letter shown for the side that `staged_side` asks about; a conflict is `!` on both.
    pub fn badge_of(&self, staged_side: bool) -> &'static str {
        if self.conflict() {
            return "!";
        }
        match if staged_side { self.staged } else { self.unstaged } {
            'M' | 'T' => "M",
            'A' => "A",
            'D' => "D",
            '?' => "U",
            _ => "M",
        }
    }

    /// The letter for the file tree: what is not committed yet, the working tree's side first.
    pub fn badge(&self) -> &'static str {
        self.badge_of(!self.is_unstaged())
    }
}

/// Parses `git status --porcelain=v1 -z --untracked-files=all --no-renames`. `prefix` is `git rev-parse
/// --show-prefix` (the project folder below the repository's root, with a trailing `/`, or empty): porcelain paths
/// start at the root, and only the files under the project are asked for, so the prefix is cut off. `--no-renames`
/// is what keeps every entry a single path, so unstage and diff are right with one.
pub fn parse_status(out: &[u8], prefix: &str) -> Vec<Change> {
    let mut changes: Vec<Change> = out
        .split(|&b| b == 0)
        .filter_map(|entry| {
            let entry = std::str::from_utf8(entry).ok()?;
            // The `--branch` line, not a file.
            if entry.starts_with("## ") {
                return None;
            }
            let mut chars = entry.chars();
            let (staged, unstaged) = (chars.next()?, chars.next()?);
            let path = entry.get(3..)?;
            let rel = path.strip_prefix(prefix)?.to_string();
            (!rel.is_empty()).then_some(Change { rel, staged, unstaged })
        })
        .collect();
    changes.sort_by(|a, b| a.rel.cmp(&b.rel));
    changes
}

/// The branch from the `## ` line that `--branch` puts first: `main`, without what it tracks. A repository with no
/// commit yet says `No commits yet on main`; a detached head has no name, so it is empty.
pub fn parse_branch(out: &[u8]) -> String {
    let first = out.split(|&b| b == 0).next().unwrap_or_default();
    let line = std::str::from_utf8(first).unwrap_or_default();
    let Some(rest) = line.strip_prefix("## ") else {
        return String::new();
    };
    let rest = rest
        .strip_prefix("No commits yet on ")
        .or_else(|| rest.strip_prefix("Initial commit on "))
        .unwrap_or(rest);
    if rest.starts_with("HEAD (no branch)") {
        return String::new();
    }
    rest.split("...").next().unwrap_or(rest).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(entry: &str) -> Change {
        parse_status(entry.as_bytes(), "").remove(0)
    }

    #[test]
    fn staged_and_unstaged_at_once() {
        let c = one("MM src/a.rs\0");
        assert!(c.is_staged() && c.is_unstaged());
        assert_eq!(c.rel, "src/a.rs");
        assert_eq!(c.badge(), "M");
    }

    #[test]
    fn untracked_and_deleted() {
        let c = one("?? notes.md\0");
        assert!(!c.is_staged() && c.is_unstaged() && c.untracked());
        assert_eq!(c.badge(), "U");
        let c = one(" D gone.md\0");
        assert!(!c.is_staged() && c.is_unstaged());
        assert_eq!(c.badge(), "D");
        let c = one("A  new.md\0");
        assert!(c.is_staged() && !c.is_unstaged());
        assert_eq!(c.badge(), "A");
    }

    #[test]
    fn conflicts_are_never_staged() {
        for entry in ["UU a\0", "AA a\0", "DD a\0", "AU a\0", "UA a\0", "DU a\0", "UD a\0"] {
            let c = one(entry);
            assert!(c.conflict() && !c.is_staged() && c.is_unstaged(), "{entry}");
            assert_eq!(c.badge(), "!");
        }
        assert!(!one("AM a\0").conflict());
    }

    #[test]
    fn the_prefix_is_cut_and_other_folders_are_left_out() {
        let out = b" M app/docs/a.md\0 M other/b.md\0?? app/docs/c.md\0";
        let rels: Vec<_> = parse_status(out, "app/docs/").into_iter().map(|c| c.rel).collect();
        assert_eq!(rels, ["a.md".to_string(), "c.md".to_string()]);
    }

    #[test]
    fn names_with_spaces_and_accents() {
        assert_eq!(one(" M notas de março.md\0").rel, "notas de março.md");
    }

    #[test]
    fn nothing_changed() {
        assert!(parse_status(b"", "").is_empty());
    }

    #[test]
    fn the_branch_line_is_not_a_file() {
        let out = b"## main...origin/main [ahead 1]\0 M a.md\0";
        assert_eq!(parse_branch(out), "main");
        assert_eq!(parse_status(out, "").len(), 1);
        assert_eq!(parse_branch(b"## No commits yet on dev\0"), "dev");
        assert_eq!(parse_branch(b"## HEAD (no branch)\0"), "");
        assert_eq!(parse_branch(b"## feature/x\0"), "feature/x");
        assert_eq!(parse_branch(b""), "");
    }
}
