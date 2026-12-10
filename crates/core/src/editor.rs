//! FastEdit's editor: `code_edit`'s with Markdown editing added (links, stars, lists and alerts, tables, lint fixes).
use std::ops::Range;

pub use code_edit::editor::*;

use crate::{highlight::Role, lint, markdown};

const MARKDOWN: Extension = Extension {
    paste: link_over_selection,
    shortcut: |e, letter, shift| {
        if !e.is_markdown() {
            return false;
        }
        match letter {
            'b' => e.toggle_stars(2),
            'i' if shift => e.format_markdown(),
            'i' => e.toggle_stars(1),
            _ => return false,
        }
        true
    },
    action: |e, name| match name {
        "convert" => e.convert_to_table(),
        "compact" | "align" => e.format_table(name == "align"),
        "link" => e.make_link(),
        "code" | "note" | "important" | "warning" | "tip" | "numbered" | "bullets" => e.markdown_lines(name),
        _ => {}
    },
};

/// An `Editor` with the Markdown editing on.
pub fn new_editor(text: &str, cols: usize) -> Editor {
    let mut e = Editor::new(text, cols);
    e.ext = MARKDOWN;
    e
}

/// In Markdown, a web address put over selected text makes that text a link to it.
/// shortcut: an input method that commits a whole address is taken for a paste, when someone's does that.
fn link_over_selection(e: &Editor, s: &str) -> Option<String> {
    let is_url = |t: &str| matches!(&markdown::links(t, false)[..], [(r, _)] if *r == (0..t.len()));
    let url = s.trim();
    e.buf
        .selection()
        .filter(|_| e.is_markdown() && is_url(url))
        .map(|r| &e.buf.text()[r])
        // A new address over an old one replaces it; link text cannot span lines.
        .filter(|sel| !sel.trim().is_empty() && !sel.contains('\n') && !is_url(sel.trim()))
        .map(|sel| format!("[{sel}]({url})"))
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
    /// Turns the selected CSV or TSV lines into a table; nothing happens without a selection or when they are neither.
    fn convert_to_table(&mut self);
    /// Makes the selected lines, or the caret's line, a code block, a list or an alert (see `markdown::wrap_lines`).
    fn markdown_lines(&mut self, how: &str);
    /// Makes the selected text, or the word at the caret, a link and leaves the caret where its address goes; with no
    /// word there, an empty link with the caret where its text goes. Link text cannot span lines.
    fn make_link(&mut self);
    /// Aligns or compacts the table around the caret or the selection; nothing happens outside a table.
    fn format_table(&mut self, align: bool);
    /// Puts `len` stars (1 italic, 2 bold) around the selection or the caret, or takes them off.
    /// shortcut: `_` and `__` are not recognised, and nothing happens across lines, when someone needs either.
    fn toggle_stars(&mut self, len: usize);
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

    fn convert_to_table(&mut self) {
        if self.buf.selection().is_none() {
            return;
        }
        let range = self.buf.selected_lines();
        if let Some(table) = markdown::csv_to_table(&self.buf.text()[range.clone()]) {
            self.buf.replace_lines(range, &table);
            self.sync();
        }
    }

    fn markdown_lines(&mut self, how: &str) {
        if self.buf.read_only {
            return;
        }
        let selected = self.buf.selection().is_some();
        let cursor = self.buf.cursor();
        let range = self.buf.selected_lines();
        let old = &self.buf.text()[range.clone()];
        let marker = match how {
            "numbered" => Some("1. "),
            "bullets" => Some("- "),
            _ => None,
        };
        // A list has no item for a blank line; a blank line at the caret is where one is about to be written.
        let new = match marker {
            Some(marker) if !selected && old.trim().is_empty() => format!("{old}{marker}"),
            _ => markdown::wrap_lines(old, how),
        };
        // Where the caret goes with nothing selected: by its text still, or where an empty block gets its language.
        // Not worked out with a selection: one that ends at the start of a line has the caret past `range`.
        let at = (!selected).then(|| {
            if how == "code" && old.is_empty() {
                range.start + 3
            } else if marker.is_some() {
                cursor + new.len() - old.len()
            } else if how == "code" {
                cursor + new.find('\n').map_or(0, |i| i + 1)
            } else {
                // An alert adds its title line and "> " before the caret.
                range.start + new.len() - (range.end - cursor)
            }
        });
        self.buf.replace_lines(range, &new);
        if let Some(at) = at {
            self.buf.set_cursor(at, false);
        }
        self.sync();
    }

    fn make_link(&mut self) {
        if self.buf.read_only {
            return;
        }
        let selection = self.buf.selection();
        let range = selection.clone().unwrap_or_else(|| {
            let (text, caret) = (self.buf.text(), self.buf.cursor());
            let start = text[..caret].trim_end_matches(char::is_alphanumeric).len();
            start..text.len() - text[caret..].trim_start_matches(char::is_alphanumeric).len()
        });
        let picked = &self.buf.text()[range.clone()];
        let text = picked.trim();
        if selection.is_none() && text.is_empty() {
            let at = self.buf.cursor();
            self.buf.insert("[]()");
            self.buf.set_cursor(at + 1, false);
            self.sync();
            return;
        }
        if text.is_empty() || text.contains('\n') {
            return;
        }
        let start = range.start + picked.len() - picked.trim_start().len();
        let end = start + text.len();
        let link = format!("[{text}]()");
        self.buf.select(start..end);
        self.buf.insert(&link);
        self.buf.set_cursor(start + link.len() - 1, false);
        self.sync();
    }

    fn format_table(&mut self, align: bool) {
        let b = &self.buf;
        let text = b.text();
        let is_row = |at: usize| text[at..b.line_end(at)].trim_start().starts_with('|');
        // Only where the selection starts: one that runs past the table must not take the blank line after it.
        let mut start = b.selected_lines().start;
        let mut end = b.line_end(start);
        if !is_row(start) {
            return;
        }
        while start > 0 && is_row(b.line_start(start - 1)) {
            start = b.line_start(start - 1);
        }
        while end < text.len() && is_row(end + 1) {
            end = b.line_end(end + 1);
        }
        if let Some(table) = markdown::format_table(&text[start..end], align) {
            self.buf.replace_lines(start..end, &table);
            self.sync();
        }
    }

    fn toggle_stars(&mut self, len: usize) {
        let selection = self.buf.selection();
        let caret = self.buf.cursor();
        let text = self.buf.text();
        // With nothing selected the marks go around the word the caret touches.
        let sel = selection.clone().unwrap_or_else(|| {
            let start = text[..caret].trim_end_matches(char::is_alphanumeric).len();
            start..text.len() - text[caret..].trim_start_matches(char::is_alphanumeric).len()
        });
        if selection.is_none() {
            // Right before the closing marks, the key steps over them: type, then press it again to leave.
            let closing = text[caret..].len() - text[caret..].trim_start_matches('*').len();
            let closes = if len == 1 { closing % 2 == 1 } else { closing >= 2 };
            if closes && text[..caret].ends_with(|c: char| c != '*' && !c.is_whitespace()) {
                self.buf.set_cursor(caret + len, false);
                return;
            }
        }
        let picked = &text[sel.clone()];
        // A whole line selected brings its line break, which stays outside the marks.
        if self.buf.read_only || picked.trim().contains('\n') {
            return;
        }
        let start = sel.start + picked.len() - picked.trim_start().len();
        let end = start + picked.trim().len();
        // The run of stars at each side, whether it was selected or not.
        let lo = text[..start].trim_end_matches('*').len();
        let hi = text.len() - text[end..].trim_start_matches('*').len();
        let all = &text[lo..hi];
        let lead = all.len() - all.trim_start_matches('*').len();
        let trail = all.len() - all.trim_end_matches('*').len();
        // Stars on one side of the caret only close or open something else: leave them alone.
        // `selection` first: with one, the caret may be outside the run and the subtractions below zero.
        if selection.is_none() && lead == all.len() && caret - lo != hi - caret {
            return;
        }
        // Nothing but stars is an empty pair: half of it is on each side.
        let stars = if lead == all.len() { lead / 2 } else { lead.min(trail) };
        // One or three stars hold italic; two or three hold bold.
        let on = if len == 1 { stars % 2 == 1 } else { stars >= 2 };
        let new = if on { stars - len } else { stars + len };
        let inner = all[stars..all.len() - stars].to_string();
        let mark = "*".repeat(new);
        self.buf.replace_lines(lo..hi, &format!("{mark}{inner}{mark}"));
        match selection {
            Some(_) => self.buf.select(lo + new..lo + new + inner.len()),
            None => self
                .buf
                .set_cursor(lo + new + caret.saturating_sub(lo + stars).min(inner.len()), false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor wrapped at `cols` columns with the caret at byte `cursor`.
    fn at(text: &str, cols: usize, cursor: usize) -> Editor {
        let mut e = new_editor(text, cols);
        e.buf.set_cursor(cursor, false);
        e
    }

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
    fn a_table_is_formatted_from_any_of_its_rows() {
        let mut e = new_editor("x\n|a|\n|-|\n|long|\n\ny", 80);
        e.buf.set_cursor(11, false);
        e.format_table(true);
        assert_eq!(e.buf.text(), "x\n| a    |\n|------|\n| long |\n\ny");
        let mut e = new_editor("|a|\n|-|\n|b|\n\nnext", 80);
        e.buf.select(0..13);
        e.format_table(false);
        assert_eq!(e.buf.text(), "| a |\n|--|\n| b |\n\nnext");
    }

    #[test]
    fn markdown_helpers_act_on_the_selection_in_one_undo_step() {
        let mut e = new_editor("see docs\nnext", 80);
        e.buf.select(4..9);
        e.make_link();
        assert_eq!(e.buf.text(), "see [docs]()\nnext", "the line break stays outside");
        assert_eq!(e.buf.cursor(), 11);
        e.shortcut('z', false);
        assert_eq!(e.buf.text(), "see docs\nnext");
        e.buf.select(0..13);
        e.make_link();
        assert_eq!(e.buf.text(), "see docs\nnext", "two lines");
        e.markdown_lines("bullets");
        assert_eq!(e.buf.text(), "- see docs\n- next");
        e.shortcut('z', false);
        assert_eq!(e.buf.text(), "see docs\nnext");
    }

    #[test]
    fn markdown_helpers_work_at_the_caret_without_a_selection() {
        // (text, caret, action, text after, caret after)
        let cases = [
            ("see docs", 6, "link", "see [docs]()", 11),
            ("a ", 2, "link", "a []()", 3),
            ("one\ntwo", 5, "bullets", "one\n- two", 7),
            ("", 0, "numbered", "1. ", 3),
            ("x", 1, "code", "```\nx\n```", 5),
            ("", 0, "code", "```\n\n```", 3),
            ("hi", 1, "note", "> [!NOTE]\n> hi", 13),
        ];
        for (before, caret, action, after, then) in cases {
            let mut e = at(before, 80, caret);
            e.action(action);
            assert_eq!((e.buf.text(), e.buf.cursor()), (after, then), "{action} on {before:?}");
            assert!(e.buf.selection().is_none());
            e.shortcut('z', false);
            assert_eq!(e.buf.text(), before, "one undo step");
        }
    }

    #[test]
    fn an_alert_on_a_selection_that_ends_at_a_line_start_does_not_panic() {
        let mut e = new_editor("a\nb", 80);
        e.buf.select(0..2);
        e.markdown_lines("note");
        assert_eq!(e.buf.text(), "> [!NOTE]\n> a\nb");
    }

    #[test]
    fn bold_over_a_selection_of_only_stars_does_not_underflow() {
        let mut e = new_editor("** a", 80);
        e.set_name("a.md");
        e.buf.select(0..3);
        e.shortcut('b', false);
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

    #[test]
    fn a_url_pasted_over_a_selection_makes_a_markdown_link() {
        let pasted = |name: &str, text: &str, sel: Range<usize>, s: &str| {
            let mut e = new_editor(text, 80);
            e.set_name(name);
            e.buf.select(sel);
            e.insert(s);
            e
        };
        let mut e = pasted("a.md", "see docs", 4..8, "https://a.org/x\n");
        assert_eq!(e.buf.text(), "see [docs](https://a.org/x)");
        e.shortcut('z', false);
        assert_eq!(e.buf.text(), "see docs", "one undo");
        for (name, text, sel, s, expected) in [
            ("a.rs", "docs", 0..4, "https://a.org", "https://a.org"),
            ("a.md", "docs", 4..4, "https://a.org", "docshttps://a.org"),
            ("a.md", "docs", 0..4, "see https://a.org", "see https://a.org"),
            ("a.md", "http://old.org", 0..14, "https://a.org", "https://a.org"),
            ("a.md", "a\nb", 0..3, "https://a.org", "https://a.org"),
        ] {
            assert_eq!(pasted(name, text, sel, s).buf.text(), expected, "{name} {text:?} {s:?}");
        }
    }

    #[test]
    fn ctrl_b_and_i_toggle_stars_in_markdown_only() {
        let mut e = new_editor("say word now", 80);
        assert!(matches!(e.shortcut('b', false), Shortcut::Ignored), "not Markdown");
        e.set_name("a.md");
        e.buf.select(4..9); // "word " with its space
        for (key, expected) in [
            ('b', "say **word** now"),
            ('i', "say ***word*** now"),
            ('b', "say *word* now"),
            ('i', "say word now"),
        ] {
            e.shortcut(key, false);
            assert_eq!(e.buf.text(), expected);
            assert_eq!(&e.buf.text()[e.buf.selection().unwrap()], "word");
        }
        // No word at the caret: an empty pair, and the key again takes it off.
        e.buf.set_text("a  b");
        e.buf.set_cursor(2, false);
        e.shortcut('b', false);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("a **** b", 4));
        e.shortcut('b', false);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("a  b", 2));
        e.buf.set_text("one\ntwo");
        e.buf.select(0..4);
        e.shortcut('b', false);
        assert_eq!(e.buf.text(), "**one**\ntwo");
        for (text, caret, key, expected, after) in [
            ("**two words**", 11, 'b', "**two words**", 13), // steps out
            ("*abc*", 4, 'i', "*abc*", 5),
            ("**abc**", 2, 'b', "abc", 0),
            ("**abc**", 7, 'b', "**abc**", 7),
            ("say word", 6, 'b', "say **word**", 8),
            ("**abc**", 5, 'i', "***abc***", 6),
        ] {
            let mut e = at(text, 80, caret);
            e.set_name("a.md");
            e.shortcut(key, false);
            assert_eq!(
                (e.buf.text(), e.buf.cursor()),
                (expected, after),
                "{text} {caret} {key}"
            );
        }
    }
}
