//! FastEdit's editor: `code_edit`'s with FastEdit's Markdown lint and link handling.
use std::ops::Range;

pub use code_edit::editor::*;
use code_edit_markdown::MARKDOWN;

use crate::{highlight::Role, lint, markdown};

const EXTENSION: Extension = Extension {
    shortcut: |e, letter, shift| {
        if e.is_markdown() && letter == 'i' && shift {
            e.format_markdown();
            true
        } else {
            (MARKDOWN.shortcut)(e, letter, shift)
        }
    },
    ..MARKDOWN
};

/// An `Editor` with the Markdown editing on.
pub fn new_editor(text: &str, cols: usize) -> Editor {
    let mut e = Editor::new(text, cols);
    e.ext = EXTENSION;
    e
}

pub trait MarkdownEditing {
    /// The visual rows in `from..to` that belong to a fenced code block, one range per block.
    fn fence_rows(&mut self, from: usize, to: usize) -> Vec<Range<usize>>;
    /// The link written at a row and column, with the bytes of its target in the whole text: for Ctrl+click and hover.
    fn link_at(&self, row: usize, col: usize) -> Option<(Range<usize>, String)>;
    /// The links of a Markdown text on rows `from..to` that name a file, with their bytes in the whole text. Links
    /// written inside code are examples, not links.
    fn local_links(&mut self, from: usize, to: usize) -> Vec<(Range<usize>, String)>;
    /// The bytes of a link target being written: from the `](` before the caret to the caret, in Markdown.
    fn link_partial(&self) -> Option<Range<usize>>;
    /// Every lint fix as one undo step (see `lint::fix`).
    fn format_markdown(&mut self);
}

impl MarkdownEditing for Editor {
    fn fence_rows(&mut self, from: usize, to: usize) -> Vec<Range<usize>> {
        // shortcut: no background over 1 MB, as the lint: the scan runs on every edit and costed 1.5 ms of a key at
        // 100 000 lines. Scan only what changed if someone wants it in big notes.
        if !self.is_markdown() || self.buf.text().len() > 1 << 20 {
            return Vec::new();
        }
        let revision = self.buf.revision();
        if self.blocks.as_ref().is_none_or(|f| f.0 != revision) {
            // The wrap already knows where the lines are: finding the breaks again costed 2.6 ms at 100 000 lines.
            let (wrapped, text) = (self.wrapped(), self.wrapped().text());
            let lines = (0..wrapped.line_count()).map(|l| &text[wrapped.line_range(l)]);
            self.blocks = Some((revision, markdown::fenced_lines(lines)));
        }
        let wrapped = self.wrapped();
        let lines = wrapped.line_count();
        let row = |line: usize| {
            if line < lines {
                wrapped.locate(wrapped.line_range(line).start).0
            } else {
                wrapped.total_rows()
            }
        };
        self.blocks
            .iter()
            .flat_map(|f| &f.1)
            .map(|block| row(block.start).max(from)..row(block.end).min(to))
            .filter(|rows| !rows.is_empty())
            .collect()
    }

    fn link_at(&self, row: usize, col: usize) -> Option<(Range<usize>, String)> {
        let at = self.wrapped().offset_at(row, col);
        let line = self.wrapped().line_range(self.buf.line_col(at).0 - 1);
        markdown::links(&self.buf.text()[line.clone()], self.is_markdown())
            .into_iter()
            .find(|(r, _)| r.contains(&(at - line.start)))
            .map(|(r, target)| (line.start + r.start..line.start + r.end, target.to_string()))
    }

    fn local_links(&mut self, from: usize, to: usize) -> Vec<(Range<usize>, String)> {
        if !self.is_markdown() {
            return Vec::new();
        }
        let rows: Vec<_> = self.wrapped().rows(from, to).collect();
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Vec::new();
        };
        let lines = first.line..last.line + 1;
        let tokens = self.tokens(lines.clone());
        let mut out = Vec::new();
        for line in lines {
            let at = self.wrapped().line_range(line);
            for (r, target) in markdown::links(&self.buf.text()[at.clone()], true) {
                let code = tokens.get(line - first.line).is_some_and(|t| {
                    t.iter()
                        .any(|(c, role)| *role == Role::Code && c.start < r.end && r.start < c.end)
                });
                // `x:` is a scheme (https, mailto...), `#x` a place in this same text.
                if !code && !target.contains(':') && !target.starts_with('#') {
                    out.push((at.start + r.start..at.start + r.end, target.to_string()));
                }
            }
        }
        out
    }

    fn link_partial(&self) -> Option<Range<usize>> {
        if !self.is_markdown() || self.buf.read_only || self.buf.selection().is_some() {
            return None;
        }
        let cursor = self.buf.cursor();
        let line = self.wrapped().line_range(self.buf.line_col(cursor).0 - 1);
        let before = &self.buf.text()[line.start..cursor];
        let at = before.rfind("](")? + 2;
        let partial = &before[at..];
        let ends = partial.contains(|c: char| c == ')' || c.is_whitespace()) || partial.contains("://");
        (!ends).then_some(line.start + at..cursor)
    }

    fn format_markdown(&mut self) {
        if self.buf.read_only {
            return;
        }
        let (new, caret) = lint::fix_at(self.buf.text(), self.indent(), self.buf.cursor());
        if new != self.buf.text() {
            self.buf.replace_all(new);
            self.buf.set_cursor(caret, false);
        }
        self.sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_target_being_written_is_found() {
        let partial = |text: &str| {
            let mut e = new_editor(text, 80);
            e.set_name("a.md");
            e.buf.set_cursor(text.len(), false);
            e.link_partial().map(|r| text[r].to_string())
        };
        assert_eq!(partial("x\n![a](do"), Some("do".into()));
        assert_eq!(partial("[a](x/y"), Some("x/y".into()));
        assert_eq!(partial("[a]("), Some("".into()));
        for not in ["[a](b) ", "[a](https://x", "[a](b c", "plain"] {
            assert_eq!(partial(not), None, "{not}");
        }
    }

    #[test]
    fn links_are_found_under_the_click_and_listed_for_markdown_only() {
        let mut e = new_editor("one\nsee [a](b.md) #x [c](#d) https://e.org", 80);
        assert_eq!(e.link_at(1, 9), None, "not Markdown: only bare addresses");
        assert!(e.local_links(0, 9).is_empty());
        e.set_name("n.md");
        assert_eq!(e.link_at(1, 9), Some((12..16, "b.md".to_string())));
        assert_eq!(e.link_at(1, 29).map(|l| l.1).as_deref(), Some("https://e.org"));
        assert_eq!(e.link_at(0, 1), None);
        assert_eq!(e.link_at(1, 99), None);
        assert_eq!(e.local_links(0, 9), [(12..16, "b.md".to_string())]);
    }
}
