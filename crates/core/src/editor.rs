//! One open text: the buffer plus its soft wrap, and everything the person does to it with keys and mouse. The window
//! only forwards events (`Key`, `Mods`, a row and column for a click) and draws what this reports, so the behaviour is
//! testable without one. Moving up and down goes by visual rows, which is why the wrap lives next to the buffer.
use std::ops::Range;

use crate::{
    buffer::Buffer,
    highlight::{Highlighter, Role},
    markdown,
    wrap::{Row, Wrapped, advance, width},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Backspace,
    Delete,
    Enter,
    Tab,
}

#[derive(Clone, Copy, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// What a Ctrl+letter asks of the window, which owns the clipboard.
#[derive(PartialEq, Eq, Debug)]
pub enum Shortcut {
    /// Not one of the editor's: let the window try it.
    Ignored,
    Handled,
    /// Put this on the clipboard (the text was already removed for Cut).
    Copy(String),
    Paste,
}

/// One recorded action of a macro.
#[derive(Clone)]
pub enum Step {
    Key(Key, Mods),
    /// Ctrl+letter, with Shift.
    Shortcut(char, bool),
    Text(String),
    /// Pasted text. Played back, what the macro itself cut or copied wins over it.
    Paste(String),
    /// A menu action, see `Editor::action`.
    Action(String),
}

/// A run of text on one visual row that is drawn in one color: `col` counts chars from the left edge of the text.
#[derive(PartialEq, Eq, Debug)]
pub struct RowSpan {
    pub row: usize,
    pub col: usize,
    pub text: String,
    pub role: Role,
    /// The run is emoji only (see `is_emoji`).
    pub emoji: bool,
}

/// Which whitespace gets a mark (see `Editor::marks`).
#[derive(Clone, Copy, Default)]
pub struct Whitespace {
    pub leading: bool,
    pub inner: bool,
    pub trailing: bool,
    pub newlines: bool,
}

/// shortcut: the astral planes from U+1F000 (pictographs, symbols, emoji), the common BMP ones that show as emoji by
/// default (✅ ❌ ✨ ⭐ ❓ ⚡...), and a variation selector or joiner that follows one; other BMP symbols (⚠ ✔) stay in
/// the text font. Upgrade with the full Emoji_Presentation table if one is missed.
/// The emoji a text starts with and the rest, without the spaces between them: the Markdown view draws a heading's
/// emoji with the emoji font and the rest with the text font.
pub fn split_emoji(s: &str) -> (&str, &str) {
    let mut emoji = false;
    let end = s
        .char_indices()
        .find(|&(_, c)| {
            emoji = is_emoji(c, emoji);
            !emoji && !c.is_whitespace()
        })
        .map_or(s.len(), |(i, _)| i);
    let (lead, rest) = s.split_at(end);
    (lead.trim_end(), rest)
}

fn is_emoji(c: char, after_emoji: bool) -> bool {
    c >= '\u{1F000}'
        || matches!(c, '\u{231A}'..='\u{231B}' | '\u{23E9}'..='\u{23EC}' | '\u{23F0}' | '\u{23F3}' | '\u{26A1}'
            | '\u{2705}' | '\u{2728}' | '\u{274C}' | '\u{274E}' | '\u{2753}'..='\u{2755}' | '\u{2757}'
            | '\u{2795}'..='\u{2797}' | '\u{2B50}' | '\u{2B55}')
        || (after_emoji && matches!(c, '\u{FE0F}' | '\u{200D}'))
}

pub fn is_markdown_name(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// The comment of a grammar (by its name): what starts it and, for a block comment, what ends it.
fn comment_marks(language: &str) -> Option<(&'static str, &'static str)> {
    Some(match language {
        "ActionScript" | "C" | "C#" | "C++" | "D" | "Go" | "Graphviz (DOT)" | "Groovy" | "Java" | "JavaScript"
        | "Objective-C" | "Objective-C++" | "Pascal" | "PHP" | "Rust" | "Scala" => ("//", ""),
        "Batch File" => ("::", ""),
        "Bourne Again Shell (bash)"
        | "Java Properties"
        | "Makefile"
        | "Perl"
        | "Python"
        | "R"
        | "Ruby"
        | "Ruby on Rails"
        | "Tcl"
        | "YAML" => ("#", ""),
        "AppleScript" | "Haskell" | "Lua" | "SQL" | "SQL (Rails)" => ("--", ""),
        "Erlang" | "LaTeX" | "MATLAB" | "TeX" => ("%", ""),
        "Clojure" | "Lisp" => (";", ""),
        "HTML" | "Markdown" | "XML" => ("<!--", "-->"),
        "CSS" => ("/*", "*/"),
        "OCaml" => ("(*", "*)"),
        _ => return None,
    })
}

/// `block` (whole lines) with its comment put on or, when it has one, taken off.
/// shortcut: a block comment inside the block is not escaped, when someone comments out HTML that has comments.
fn comment_toggled(block: &str, open: &str, close: &str) -> String {
    if !close.is_empty() {
        // What is inside, when `s` is one comment from end to end.
        let inside = |s: &str| {
            let inner = s.strip_prefix(open)?.strip_suffix(close)?;
            let inner = inner.strip_prefix(' ').unwrap_or(inner);
            let inner = inner.strip_suffix(' ').unwrap_or(inner);
            (!inner.contains(close)).then(|| inner.to_string())
        };
        // The space around the text stays outside the marks, or a blank line would be lost.
        let around = |s: &str, with: &dyn Fn(&str) -> String| {
            let (body, lead) = (s.trim(), s.len() - s.trim_start().len());
            format!("{}{}{}", &s[..lead], with(body), &s[lead + body.len()..])
        };
        let mut filled = block.split('\n').filter(|l| !l.trim().is_empty()).peekable();
        let each_line = filled.peek().is_some() && filled.all(|l| inside(l.trim()).is_some());
        return if inside(block.trim()).is_some() {
            around(block, &|body| inside(body).unwrap_or_default())
        } else if each_line {
            let lines = block.split('\n');
            let off = lines.map(|l| around(l, &|body| inside(body).unwrap_or_default()));
            off.collect::<Vec<_>>().join("\n")
        } else {
            around(block, &|body| format!("{open} {body} {close}"))
        };
    }
    let filled = || block.split('\n').filter(|l| !l.trim().is_empty());
    let commented = filled().next().is_some() && filled().all(|l| l.trim_start().starts_with(open));
    let indent = filled()
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min();
    block
        .split('\n')
        .map(|line| {
            // Blank lines stay as they are, unless there is nothing else.
            if line.trim().is_empty() && indent.is_some() {
                line.to_string()
            } else if commented {
                let at = line.len() - line.trim_start().len();
                let rest = &line[at + open.len()..];
                format!("{}{}", &line[..at], rest.strip_prefix(' ').unwrap_or(rest))
            } else {
                let (head, tail) = line.split_at(indent.unwrap_or(line.len()));
                format!("{head}{open} {tail}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How far `bracket_pair` looks for a partner.
const BRACKET_REACH: usize = 20_000;

pub struct Editor {
    pub buf: Buffer,
    /// The other carets (bare, no selection), good only while the text is at revision `extra_rev`: any edit that did
    /// not go through all of them drops them.
    extra: Vec<usize>,
    extra_rev: u64,
    wrapped: Wrapped,
    cols: usize,
    /// The file name the grammar comes from, kept so the highlighter can be made when the grammars finish loading.
    name: String,
    highlighter: Option<Highlighter>,
    /// The buffer revision, width, tab width and Markdown-ness the wrap was made for.
    synced: (u64, usize, usize, bool),
    /// What `find` last looked for (lowercase unless `match_case`), to mark the other matches in view.
    needle: String,
    /// Whether `find` and the replaces tell "A" from "a".
    pub match_case: bool,
    /// Find and replace skip a match with a letter, digit or `_` right before or after it.
    pub whole_word: bool,
    /// A macro is playing: nothing is wrapped until it ends, as wrapping after every edit made a long play take time
    /// with the square of the file.
    playing: bool,
    /// Home, End, Up and Down go by lines, see `set_by_lines`.
    by_lines: bool,
    /// The fenced code blocks (lines) of a Markdown text, with the revision they were read at.
    fences: Option<(u64, Vec<Range<usize>>)>,
}

impl Editor {
    /// The bytes of the bracket beside the caret (after it, else before it) and of its partner. Runs on every caret
    /// move, so a partner is looked for in `BRACKET_REACH` bytes at most.
    /// shortcut: brackets in strings and comments count too; skip them by their highlight role if that misleads.
    pub fn bracket_pair(&self) -> Option<[usize; 2]> {
        if self.buf.selection().is_some() {
            return None;
        }
        const PAIRS: [(u8, u8); 3] = [(b'(', b')'), (b'[', b']'), (b'{', b'}')];
        let text = self.buf.text().as_bytes();
        let caret = self.buf.cursor();
        let (at, open, close) = [Some(caret), caret.checked_sub(1)]
            .into_iter()
            .flatten()
            .find_map(|at| {
                let byte = *text.get(at)?;
                let &(open, close) = PAIRS.iter().find(|p| byte == p.0 || byte == p.1)?;
                Some((at, open, close))
            })?;
        let mut depth = 0usize;
        // Brackets are ASCII, and no byte of a longer character equals one.
        let mut partner = |i: usize| {
            if text[i] == text[at] {
                depth += 1;
            } else if text[i] == open || text[i] == close {
                depth -= 1;
            }
            depth == 0
        };
        let other = if text[at] == open {
            (at..text.len().min(at + BRACKET_REACH)).find(|&i| partner(i))
        } else {
            (at.saturating_sub(BRACKET_REACH)..=at).rev().find(|&i| partner(i))
        }?;
        Some([at, other])
    }

    /// The visual rows in `from..to` that belong to a fenced code block, one range per block.
    pub fn fence_rows(&mut self, from: usize, to: usize) -> Vec<Range<usize>> {
        // shortcut: no background over 1 MB, as the lint: the scan runs on every edit and costed 1.5 ms of a key at
        // 100 000 lines. Scan only what changed if someone wants it in big notes.
        if !self.is_markdown() || self.buf.text().len() > 1 << 20 {
            return Vec::new();
        }
        let revision = self.buf.revision();
        if self.fences.as_ref().is_none_or(|f| f.0 != revision) {
            // The wrap already knows where the lines are: finding the breaks again costed 2.6 ms at 100 000 lines.
            let (wrapped, text) = (&self.wrapped, self.wrapped.text());
            let lines = (0..wrapped.line_count()).map(|l| &text[wrapped.line_range(l)]);
            self.fences = Some((revision, markdown::fenced_lines(lines)));
        }
        let lines = self.wrapped.line_count();
        let row = |line: usize| {
            if line < lines {
                self.wrapped.locate(self.wrapped.line_range(line).start).0
            } else {
                self.wrapped.total_rows()
            }
        };
        self.fences
            .iter()
            .flat_map(|f| &f.1)
            .map(|block| row(block.start).max(from)..row(block.end).min(to))
            .filter(|rows| !rows.is_empty())
            .collect()
    }

    pub fn new(text: &str, cols: usize) -> Self {
        let mut e = Self {
            buf: Buffer::new(text),
            extra: Vec::new(),
            extra_rev: 0,
            wrapped: Wrapped::default(),
            playing: false,
            by_lines: false,
            cols: cols.max(1),
            name: String::new(),
            highlighter: None,
            // No width is 0, so the first sync always runs.
            synced: (0, 0, 0, false),
            needle: String::new(),
            match_case: false,
            whole_word: false,
            fences: None,
        };
        e.sync();
        e
    }

    /// Colors the text as the file `name` says (its extension). Call it again when the grammars have loaded.
    pub fn set_name(&mut self, name: &str) {
        self.name = name.to_string();
        self.reset_indent();
        self.highlighter = Highlighter::new(name);
    }

    /// Tab goes back to the file kind's own way, forgetting `.editorconfig` and what was picked by hand.
    pub fn reset_indent(&mut self) {
        self.buf.tabs = self.kind_needs_tabs().then_some(true);
        self.set_indent(None, None);
    }

    pub fn kind_needs_tabs(&self) -> bool {
        let name = self.name.as_str();
        matches!(name, "Makefile" | "makefile" | "GNUmakefile") || name.ends_with(".mk") || name.ends_with(".go")
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The indent size and tab width of `.editorconfig`.
    pub fn set_indent(&mut self, indent_size: Option<usize>, tab_width: Option<usize>) {
        (self.buf.indent_size, self.buf.tab_width) = (indent_size, tab_width);
        self.sync();
    }

    /// The tab width of Preferences.
    pub fn set_default_tab(&mut self, tab: usize) {
        self.buf.default_tab = tab;
        self.sync();
    }

    /// `Buffer::tidy`, and the rows follow the new text.
    pub fn tidy(&mut self, trim: bool, final_newline: bool) {
        self.buf.tidy(trim, final_newline);
        self.sync();
    }

    /// The columns of one indent with spaces, as Tab does it.
    pub fn indent(&self) -> usize {
        self.buf.indent_size.unwrap_or(self.buf.tab())
    }

    /// Every lint fix as one undo step (see `lint::fix`).
    pub fn format_markdown(&mut self) {
        if self.buf.read_only {
            return;
        }
        let (new, caret) = crate::lint::fix_at(self.buf.text(), self.indent(), self.buf.cursor());
        if new != self.buf.text() {
            self.buf.replace_all(new);
            self.buf.set_cursor(caret, false);
        }
        self.sync();
    }

    /// The grammars have finished loading: make the highlighter for the name given before.
    pub fn grammars_loaded(&mut self) {
        self.highlighter = Highlighter::new(&self.name);
    }

    /// The colored runs of the rows `from..to`, in order. Without a grammar every row is one plain run.
    /// With `ligatures` off, two symbols in a row (`->`, `!=`) go into separate runs: the window draws each run on its
    /// own, so the font cannot join them.
    pub fn spans(&mut self, from: usize, to: usize, ligatures: bool) -> Vec<RowSpan> {
        let Self {
            buf,
            wrapped,
            highlighter,
            ..
        } = self;
        let rows: Vec<Row> = wrapped.rows(from, to).collect();
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Vec::new();
        };
        let tokens = highlighter
            .as_mut()
            .map(|h| h.lines(buf.text(), first.line..last.line + 1, |l| wrapped.line_range(l)))
            .unwrap_or_default();
        let text = wrapped.text();
        let mut out = Vec::new();
        for row in &rows {
            let line_start = wrapped.line_range(row.line).start;
            let mut col = 0;
            let mut emit = |bytes: Range<usize>, role: Role| {
                if bytes.is_empty() {
                    return;
                }
                // Tabs become spaces here: the window draws each run on its own, with no tab stops.
                let mut from = col;
                let mut shown = String::with_capacity(bytes.len());
                let mut prev = ' ';
                let mut emoji = false;
                for c in text[bytes].chars() {
                    // An emoji is its own run, so the window can draw it in the color emoji font: the fallback that
                    // fontconfig picks for it is often a black-and-white symbol font with the wrong picture.
                    let c_emoji = is_emoji(c, emoji);
                    if !shown.is_empty()
                        && (c_emoji != emoji || (!ligatures && prev.is_ascii_punctuation() && c.is_ascii_punctuation()))
                    {
                        out.push(RowSpan {
                            row: row.row,
                            col: row.indent + from,
                            text: std::mem::take(&mut shown),
                            role,
                            emoji,
                        });
                        from = col;
                    }
                    emoji = c_emoji;
                    prev = c;
                    let w = width(c, col, wrapped.tab());
                    if c == '\t' {
                        shown.extend(std::iter::repeat_n(' ', w));
                    } else {
                        shown.push(c);
                    }
                    col += w;
                }
                out.push(RowSpan {
                    row: row.row,
                    col: row.indent + from,
                    text: shown,
                    role,
                    emoji,
                });
            };
            match tokens.get(row.line - first.line) {
                None => emit(row.bytes.clone(), Role::Plain),
                Some(line_tokens) => {
                    let mut at = row.bytes.start;
                    for (range, role) in line_tokens {
                        let (s, e) = (line_start + range.start, line_start + range.end);
                        let (s, e) = (s.max(row.bytes.start), e.min(row.bytes.end));
                        if s >= e {
                            continue;
                        }
                        emit(at..s, Role::Plain);
                        emit(s..e, *role);
                        at = e;
                    }
                    emit(at..row.bytes.end, Role::Plain);
                }
            }
        }
        out
    }

    /// The whitespace marks of the rows `from..to`, drawn over the same columns as `spans`: `·` for a space, `→` for
    /// a tab, `¶` for a line break. A kind is judged on the whole line, not the wrapped row.
    pub fn marks(&self, from: usize, to: usize, show: Whitespace) -> Vec<RowSpan> {
        let mut out = Vec::new();
        if !(show.leading || show.inner || show.trailing || show.newlines) {
            return out;
        }
        let text = self.wrapped.text();
        let blank = [' ', '\t'];
        let mark = |row, col, text| RowSpan {
            row,
            col,
            text,
            role: Role::Plain,
            emoji: false,
        };
        // The line last looked at, with where its leading blanks end and its trailing ones start.
        let mut ends = (usize::MAX, 0, 0);
        for row in self.wrapped.rows(from, to) {
            let line = self.wrapped.line_range(row.line);
            if ends.0 != row.line {
                let s = &text[line.clone()];
                ends = (
                    row.line,
                    line.end - s.trim_start_matches(blank).len(),
                    line.start + s.trim_end_matches(blank).len(),
                );
            }
            let mut col = 0;
            let mut run = String::new();
            let mut from_col = 0;
            for (i, c) in text[row.bytes.clone()].char_indices() {
                let at = row.bytes.start + i;
                let (leading, trailing) = (at < ends.1, at >= ends.2);
                let shown = blank.contains(&c)
                    && ((leading && show.leading)
                        || (trailing && show.trailing)
                        || (!leading && !trailing && show.inner));
                // A tab is a run of its own, `→` padded to its width: the window draws an arrow that long.
                if (!shown || c == '\t') && !run.is_empty() {
                    out.push(mark(row.row, row.indent + from_col, std::mem::take(&mut run)));
                }
                if shown {
                    if run.is_empty() {
                        from_col = col;
                    }
                    if c == '\t' {
                        let w = width(c, col, self.wrapped.tab());
                        out.push(mark(row.row, row.indent + col, format!("{:<w$}", '→')));
                    } else {
                        run.push('·');
                    }
                }
                col += width(c, col, self.wrapped.tab());
            }
            if !run.is_empty() {
                out.push(mark(row.row, row.indent + from_col, run));
            }
            // A soft wrap is not a line break, and the last line has none.
            if show.newlines && row.last && line.end < text.len() {
                out.push(mark(row.row, row.indent + col, "¶".into()));
            }
        }
        out
    }

    pub fn wrapped(&self) -> &Wrapped {
        &self.wrapped
    }

    /// The link written at a row and column, with the bytes of its target in the whole text: for Ctrl+click and hover.
    pub fn link_at(&self, row: usize, col: usize) -> Option<(Range<usize>, String)> {
        let at = self.wrapped.offset_at(row, col);
        let line = self.wrapped.line_range(self.buf.line_col(at).0 - 1);
        markdown::links(&self.buf.text()[line.clone()], self.is_markdown())
            .into_iter()
            .find(|(r, _)| r.contains(&(at - line.start)))
            .map(|(r, target)| (line.start + r.start..line.start + r.end, target.to_string()))
    }

    /// The links of a Markdown text on rows `from..to` that name a file, with their bytes in the whole text. Links
    /// written inside code are examples, not links.
    pub fn local_links(&mut self, from: usize, to: usize) -> Vec<(Range<usize>, String)> {
        if !self.is_markdown() {
            return Vec::new();
        }
        let Self {
            buf,
            wrapped,
            highlighter,
            ..
        } = self;
        let rows: Vec<Row> = wrapped.rows(from, to).collect();
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Vec::new();
        };
        let lines = first.line..last.line + 1;
        let tokens = highlighter
            .as_mut()
            .map(|h| h.lines(buf.text(), lines.clone(), |l| wrapped.line_range(l)))
            .unwrap_or_default();
        let mut out = Vec::new();
        for line in lines {
            let at = wrapped.line_range(line);
            for (r, target) in markdown::links(&buf.text()[at.clone()], true) {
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

    /// The bytes of a link target being written: from the `](` before the caret to the caret, in Markdown.
    pub fn link_partial(&self) -> Option<Range<usize>> {
        if !self.is_markdown() || self.buf.read_only || self.buf.selection().is_some() {
            return None;
        }
        let cursor = self.buf.cursor();
        let line = self.wrapped.line_range(self.buf.line_col(cursor).0 - 1);
        let before = &self.buf.text()[line.start..cursor];
        let at = before.rfind("](")? + 2;
        let partial = &before[at..];
        let ends = partial.contains(|c: char| c == ')' || c.is_whitespace()) || partial.contains("://");
        (!ends).then_some(line.start + at..cursor)
    }

    /// Writes `s` over `range` as one undo step.
    pub fn replace_range(&mut self, range: Range<usize>, s: &str) {
        self.buf.select(range);
        // `insert` ignores an empty string.
        if s.is_empty() {
            if self.buf.selection().is_some() {
                self.buf.delete(false);
            }
        } else {
            self.buf.insert(s);
        }
        self.sync();
    }

    /// Wraps at a new width. Nothing happens when it did not change.
    pub fn set_cols(&mut self, cols: usize) {
        if cols.max(1) != self.cols {
            self.cols = cols.max(1);
            self.sync();
        }
    }

    pub fn load(&mut self, text: &str) {
        self.buf.set_text(text);
        self.sync();
    }

    /// `load` as an edit: one undo step, over only the part that differs. A read-only or very big change is loaded.
    pub fn replace_all_text(&mut self, text: &str) {
        if !self.buf.replace_changed(text) {
            self.buf.set_text(text);
        }
        self.sync();
    }

    fn sync(&mut self) {
        // Moving the caret changes nothing here, and wrapping a big file again is slow.
        let state = (self.buf.revision(), self.cols, self.buf.tab(), self.is_markdown());
        if self.playing || state == self.synced {
            return;
        }
        self.synced = state;
        self.wrapped.set_tab(self.buf.tab());
        self.wrapped.set_hanging(state.3);
        self.wrapped.update(self.buf.text(), self.cols);
        if let Some(h) = &mut self.highlighter {
            h.invalidate_from(self.wrapped.changed_from());
        }
    }

    /// Goes by the name, not the grammar, which loads on a thread.
    pub fn is_markdown(&self) -> bool {
        is_markdown_name(&self.name)
    }

    /// The grammar's name ("Markdown", "Rust"), or None for plain text or while the grammars load.
    pub fn language(&self) -> Option<&str> {
        self.highlighter.as_ref().map(Highlighter::language)
    }

    /// Line and column of the caret as the status bar shows them (from 1, the column in chars).
    pub fn line_col(&self) -> (usize, usize) {
        self.buf.line_col(self.buf.cursor())
    }

    /// Puts the one caret at the start of line `line` (from 1), or of the last line when there are fewer.
    pub fn goto_line(&mut self, line: usize) {
        self.single_caret();
        let text = self.buf.text();
        let at = text
            .match_indices('\n')
            .map(|(i, _)| i + 1)
            .take(line.saturating_sub(1))
            .last()
            .unwrap_or(0);
        self.buf.set_cursor(at, false);
    }

    pub fn line_count(&self) -> usize {
        self.buf.text().matches('\n').count() + 1
    }

    /// Visual row and column of the caret.
    pub fn caret(&self) -> (usize, usize) {
        self.wrapped.locate(self.buf.cursor())
    }

    pub fn scroll_anchor(&self, row: usize) -> (usize, usize, String) {
        let offset = self.wrapped.offset_at(row, 0);
        let start = self.buf.line_start(offset);
        let line = self.buf.line_col(start).0 - 1;
        let first = self.wrapped.locate(start).0;
        (
            line,
            row.saturating_sub(first),
            self.buf.text()[start..self.buf.line_end(start)].to_owned(),
        )
    }

    pub fn anchored_row(&self, (line, within, text): (usize, usize, String)) -> usize {
        let count = self.wrapped.line_count();
        let start = line.saturating_sub(200).min(count);
        let end = line.saturating_add(201).min(count);
        let best = (start..end)
            .filter(|&i| self.buf.text()[self.wrapped.line_range(i)] == text)
            .min_by_key(|&i| i.abs_diff(line))
            .unwrap_or(line.min(count - 1));
        let first = self.wrapped.locate(self.wrapped.line_range(best).start).0;
        let next = if best + 1 < count {
            self.wrapped.locate(self.wrapped.line_range(best + 1).start).0
        } else {
            self.wrapped.total_rows()
        };
        (first + within).min(next - 1)
    }

    pub fn restore_caret(&mut self, line: usize, col: usize) {
        let range = self.wrapped.line_range((line - 1).min(self.wrapped.line_count() - 1));
        let offset = self.buf.text()[range.clone()]
            .char_indices()
            .nth(col - 1)
            .map_or(range.end, |(offset, _)| range.start + offset);
        self.buf.set_cursor(offset, false);
    }

    /// Typed or pasted text. A quote or bracket goes around selected text. In Markdown, a web address put over selected
    /// text makes that text a link to it.
    /// shortcut: an input method that commits a whole address is taken for a paste, when someone's does that.
    pub fn insert(&mut self, s: &str) {
        self.at_each(|e| e.insert_here(s));
    }

    fn insert_here(&mut self, s: &str) {
        if self.buf.surround(s) {
            return self.sync();
        }
        let is_url = |t: &str| matches!(&markdown::links(t, false)[..], [(r, _)] if *r == (0..t.len()));
        let url = s.trim();
        let link = self
            .buf
            .selection()
            .filter(|_| self.is_markdown() && is_url(url))
            .map(|r| &self.buf.text()[r])
            // A new address over an old one replaces it; link text cannot span lines.
            .filter(|sel| !sel.trim().is_empty() && !sel.contains('\n') && !is_url(sel.trim()))
            .map(|sel| format!("[{sel}]({url})"));
        self.buf.insert(link.as_deref().unwrap_or(s));
        self.sync();
    }

    pub fn sort_lines(&mut self) {
        self.buf.sort_lines();
        self.sync();
    }

    /// Turns the selected CSV or TSV lines into a table; nothing happens without a selection or when they are neither.
    pub fn convert_to_table(&mut self) {
        if self.buf.selection().is_none() {
            return;
        }
        let range = self.buf.selected_lines();
        if let Some(table) = markdown::csv_to_table(&self.buf.text()[range.clone()]) {
            self.buf.replace_lines(range, &table);
            self.sync();
        }
    }

    /// Makes the selected lines, or the caret's line, a code block, a list or an alert (see `markdown::wrap_lines`).
    pub fn markdown_lines(&mut self, how: &str) {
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

    /// Makes the selected text, or the word at the caret, a link and leaves the caret where its address goes; with no
    /// word there, an empty link with the caret where its text goes. Link text cannot span lines.
    pub fn make_link(&mut self) {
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

    /// Aligns or compacts the table around the caret or the selection; nothing happens outside a table.
    pub fn format_table(&mut self, align: bool) {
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

    fn extras(&self) -> &[usize] {
        if self.extra_rev == self.buf.revision() {
            &self.extra
        } else {
            &[]
        }
    }

    /// Visual row and column of each caret besides the main one.
    pub fn extra_carets(&self) -> Vec<(usize, usize)> {
        self.extras().iter().map(|&at| self.wrapped.locate(at)).collect()
    }

    /// Leaves only the main caret; false when it already was alone.
    pub fn single_caret(&mut self) -> bool {
        let had = !self.extras().is_empty();
        self.extra.clear();
        had
    }

    /// `at` becomes the main caret (so the view follows it) and the old one stays as another.
    fn add_caret(&mut self, at: usize, want: Option<usize>) {
        let mut extra = self.extras().to_vec();
        extra.push(self.buf.cursor());
        extra.retain(|&c| c != at);
        extra.sort_unstable();
        extra.dedup();
        match want {
            Some(col) => self.buf.set_cursor_keep_col(at, false, col),
            None => self.buf.set_cursor(at, false),
        }
        (self.extra, self.extra_rev) = (extra, self.buf.revision());
    }

    /// Alt+Shift+Up or Down: one more caret on the line past the outermost one, at the main caret's column.
    fn add_caret_by_line(&mut self, down: bool) {
        let cursor = self.buf.cursor();
        let all = self.extras().iter().copied().chain([cursor]);
        let from = if down { all.max() } else { all.min() }.unwrap_or(cursor);
        let b = &self.buf;
        if (down && b.line_end(from) == b.text().len()) || (!down && b.line_start(from) == 0) {
            return;
        }
        let want = b
            .want_col()
            .unwrap_or_else(|| advance(0, &b.text()[b.line_start(cursor)..cursor], b.tab()));
        self.buf.set_cursor_keep_col(from, false, want);
        self.vertical_lines(if down { 1 } else { -1 }, false);
        let at = self.buf.cursor();
        self.buf.set_cursor(cursor, false);
        self.add_caret(at, Some(want));
    }

    /// Alt+click: a caret there, or the one that was there goes.
    pub fn press_alt(&mut self, row: usize, col: usize) {
        let at = self.wrapped.offset_at(row, col);
        let mut extra = self.extras().to_vec();
        if let Some(i) = extra.iter().position(|&c| c == at) {
            extra.remove(i);
        } else if at == self.buf.cursor()
            && let Some(next) = extra.pop()
        {
            self.buf.set_cursor(next, false);
        } else {
            return self.add_caret(at, None);
        }
        (self.extra, self.extra_rev) = (extra, self.buf.revision());
    }

    /// Runs `f` at every caret, last one first so the earlier offsets stay good, as one undo step.
    /// shortcut: the step keeps all the text between the first and last caret that changed; keep one edit per caret if
    /// far apart carets make undo use too much memory.
    /// shortcut: the other carets have no selection and no remembered column, add them when someone asks.
    fn at_each(&mut self, f: impl Fn(&mut Self)) {
        let extra = self.extras().to_vec();
        self.extra.clear();
        if extra.is_empty() {
            return f(self);
        }
        let main = self.buf.cursor();
        let mut carets: Vec<(usize, bool)> = extra.into_iter().map(|at| (at, false)).collect();
        carets.push((main, true));
        carets.sort_unstable_by_key(|c| std::cmp::Reverse(c.0));
        let group = self.buf.begin_group();
        let mut done: Vec<(usize, bool)> = Vec::with_capacity(carets.len());
        for (at, is_main) in carets {
            let len = self.buf.text().len();
            self.buf.set_cursor(at, false);
            f(self);
            let now = self.buf.cursor();
            let delta = self.buf.text().len() as isize - len as isize;
            if delta != 0 {
                for c in &mut done {
                    c.0 = c.0.saturating_add_signed(delta).max(now);
                }
            }
            done.push((now, is_main));
        }
        let main = done.iter().find(|c| c.1).map_or(0, |c| c.0);
        self.buf.set_cursor(main, false);
        self.buf.end_group(group);
        let mut extra: Vec<usize> = done.into_iter().map(|c| c.0).filter(|&at| at != main).collect();
        extra.sort_unstable();
        extra.dedup();
        (self.extra, self.extra_rev) = (extra, self.buf.revision());
        self.sync();
    }

    /// A key that is not text. True when the editor used it, so the window does not.
    /// `page_rows` is how many rows a screen holds.
    pub fn key(&mut self, key: Key, m: Mods, page_rows: usize) -> bool {
        if m.alt {
            if m.ctrl || !matches!(key, Key::Up | Key::Down) {
                return false;
            }
            if m.shift {
                self.add_caret_by_line(key == Key::Down);
            } else {
                self.single_caret();
                self.buf.move_lines(key == Key::Up);
                self.sync();
            }
            return true;
        }
        let each = match key {
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End => !m.shift,
            Key::Backspace | Key::Delete | Key::Enter => true,
            Key::Tab => !m.ctrl,
            Key::PageUp | Key::PageDown => false,
        };
        if !self.extras().is_empty() {
            if each {
                self.at_each(|e| {
                    e.key(key, m, page_rows);
                });
                return true;
            }
            if key != Key::Tab {
                self.single_caret();
            }
        }
        let markdown = self.is_markdown();
        let b = &mut self.buf;
        match key {
            Key::Left | Key::Right => {
                let left = key == Key::Left;
                let sel = b.selection();
                let target = match (sel, m.shift, m.ctrl) {
                    // A selection collapses to the side the arrow points at.
                    (Some(r), false, false) => {
                        if left {
                            r.start
                        } else {
                            r.end
                        }
                    }
                    _ if left && m.ctrl => b.word_start(b.cursor()),
                    _ if m.ctrl => b.word_end(b.cursor()),
                    _ if left => b.prev_char(b.cursor()),
                    _ => b.next_char(b.cursor()),
                };
                b.set_cursor(target, m.shift);
            }
            Key::Up => self.vertical(-1, m.shift),
            Key::Down => self.vertical(1, m.shift),
            Key::PageUp => self.vertical(-(page_rows.max(2) as isize - 1), m.shift),
            Key::PageDown => self.vertical(page_rows.max(2) as isize - 1, m.shift),
            Key::Home | Key::End => {
                let home = key == Key::Home;
                let target = if m.ctrl {
                    if home { 0 } else { b.text().len() }
                } else if self.by_lines {
                    if home {
                        b.line_start(b.cursor())
                    } else {
                        b.line_end(b.cursor())
                    }
                } else {
                    let (row, _) = self.wrapped.locate(b.cursor());
                    self.wrapped.offset_at(row, if home { 0 } else { usize::MAX })
                };
                self.buf.set_cursor(target, m.shift);
            }
            Key::Backspace => {
                if !(markdown && !m.ctrl && b.backspace_item()) {
                    b.backspace(m.ctrl)
                }
            }
            Key::Delete => b.delete(m.ctrl),
            Key::Enter => b.newline(markdown),
            Key::Tab => {
                if m.ctrl {
                    return false;
                }
                b.indent(m.shift, markdown);
            }
        }
        self.sync();
        true
    }

    /// `vertical` by lines, without the wrap.
    fn vertical_lines(&mut self, delta: isize, extend: bool) {
        let b = &self.buf;
        let (text, tab) = (b.text(), b.tab());
        let mut start = b.line_start(b.cursor());
        let want = b
            .want_col()
            .unwrap_or_else(|| advance(0, &text[start..b.cursor()], tab));
        for _ in 0..delta.unsigned_abs() {
            let next = if delta < 0 {
                start.checked_sub(1).map(|end| b.line_start(end))
            } else {
                Some(b.line_end(start) + 1).filter(|at| *at <= text.len())
            };
            let Some(next) = next else {
                let edge = if delta < 0 { 0 } else { text.len() };
                return self.buf.set_cursor(edge, extend);
            };
            start = next;
        }
        let end = b.line_end(start);
        let mut col = 0;
        let at = text[start..end]
            .char_indices()
            .find(|&(_, c)| {
                col += width(c, col, tab);
                col > want
            })
            .map_or(end, |(i, _)| start + i);
        self.buf.set_cursor_keep_col(at, extend, want);
    }

    /// Moving by lines instead of wrapped rows, while a macro is recorded or played, so both do the same.
    pub fn set_by_lines(&mut self, on: bool) {
        if on != self.by_lines {
            self.by_lines = on;
            // The column kept for Up and Down was counted the other way.
            self.buf.set_cursor(self.buf.cursor(), true);
        }
    }

    fn vertical(&mut self, delta: isize, extend: bool) {
        if self.by_lines {
            return self.vertical_lines(delta, extend);
        }
        let (row, col) = self.wrapped.locate(self.buf.cursor());
        let want = self.buf.want_col().unwrap_or(col);
        let target = row as isize + delta;
        if target < 0 {
            self.buf.set_cursor(0, extend);
        } else if target as usize >= self.wrapped.total_rows() {
            self.buf.set_cursor(self.buf.text().len(), extend);
        } else {
            let at = self.wrapped.offset_at(target as usize, want);
            self.buf.set_cursor_keep_col(at, extend, want);
        }
    }

    /// Ctrl+`letter` (lower case). Cut and Copy with nothing selected take the whole line, like most code editors.
    pub fn shortcut(&mut self, letter: char, shift: bool) -> Shortcut {
        let whole_line = |b: &Buffer| b.line_range(b.cursor());
        // A paste goes to every caret; its text arrives through `insert`.
        if letter != 'v' {
            self.single_caret();
        }
        let out = match letter {
            '/' => {
                self.toggle_comment();
                Shortcut::Handled
            }
            'a' => {
                self.buf.select_all();
                Shortcut::Handled
            }
            'c' => {
                let range = self.buf.selection().unwrap_or_else(|| whole_line(&self.buf));
                Shortcut::Copy(self.buf.text()[range].to_string())
            }
            'x' => {
                if self.buf.selection().is_none() {
                    let range = whole_line(&self.buf);
                    self.buf.select(range);
                }
                self.buf.cut().map_or(Shortcut::Handled, Shortcut::Copy)
            }
            'v' => return Shortcut::Paste,
            'z' if shift => self.history(Buffer::redo),
            'z' => self.history(Buffer::undo),
            'y' => self.history(Buffer::redo),
            'b' if self.is_markdown() => self.toggle_stars(2),
            'i' if shift && self.is_markdown() => {
                self.format_markdown();
                Shortcut::Handled
            }
            'i' if self.is_markdown() => self.toggle_stars(1),
            _ => return Shortcut::Ignored,
        };
        self.sync();
        out
    }

    /// Comments out the selected lines, or takes the comment off; nothing in a language without one.
    pub fn toggle_comment(&mut self) {
        let Some((open, close)) = self.language().and_then(comment_marks) else {
            return;
        };
        let range = self.buf.selected_lines();
        let (selected, cursor) = (self.buf.selection().is_some(), self.buf.cursor());
        let old = &self.buf.text()[range.clone()];
        let new = comment_toggled(old, open, close);
        let delta = new.len() as isize - old.len() as isize;
        self.buf.replace_lines(range.clone(), &new);
        if !selected {
            // The closing mark goes after the caret, so it does not push it.
            let by = if close.is_empty() {
                delta
            } else {
                delta.signum() * (open.len() as isize + 1)
            };
            let at = cursor.saturating_add_signed(by);
            self.buf
                .set_cursor(at.clamp(range.start, range.start + new.len()), false);
        }
        self.sync();
    }

    /// Puts `len` stars (1 italic, 2 bold) around the selection or the caret, or takes them off.
    /// shortcut: `_` and `__` are not recognised, and nothing happens across lines, when someone needs either.
    fn toggle_stars(&mut self, len: usize) -> Shortcut {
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
                return Shortcut::Handled;
            }
        }
        let picked = &text[sel.clone()];
        // A whole line selected brings its line break, which stays outside the marks.
        if self.buf.read_only || picked.trim().contains('\n') {
            return Shortcut::Handled;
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
            return Shortcut::Handled;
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
        Shortcut::Handled
    }

    fn history(&mut self, step: fn(&mut Buffer) -> bool) -> Shortcut {
        step(&mut self.buf);
        Shortcut::Handled
    }

    /// Selects the next (or previous) match of `needle`, wrapping around; `stay` keeps a match that is already selected
    /// (typing refines it). Returns which match is now selected (from 1) and how many there are; (0, 0) when none.
    /// shortcut: without `match_case`, a letter whose lowercase has another length in bytes (İ, ẞ) only matches as
    /// written (offsets must stay), when someone searches for one.
    pub fn find(&mut self, needle: &str, forward: bool, stay: bool) -> (usize, usize) {
        self.single_caret();
        let needle = self.fold(needle, needle);
        self.needle.clone_from(&needle);
        if needle.is_empty() {
            return (0, 0);
        }
        let text = self.fold(self.buf.text(), &needle);
        let sel = self.buf.selection().unwrap_or(self.buf.cursor()..self.buf.cursor());
        let at = if forward {
            let from = if stay { sel.start } else { sel.end };
            self.next_match(&text, &needle, from)
                .or_else(|| self.next_match(&text, &needle, 0))
        } else {
            self.last_match(&text, &needle, sel.start)
                .or_else(|| self.last_match(&text, &needle, text.len()))
        };
        let Some(at) = at else { return (0, 0) };
        self.buf.select(at..at + needle.len());
        let (mut index, mut total) = (0, 0);
        for (start, _) in text
            .match_indices(&needle)
            .filter(|(i, m)| self.bounded(&text, *i, m.len()))
        {
            total += 1;
            if start <= at {
                index = total;
            }
        }
        // A wrap can land inside a match that overlaps the one before it, which `match_indices` skips.
        (index.max(total.min(1)), total)
    }

    /// `s` as the search for `needle` compares it. Byte offsets stay the same: a letter whose lowercase has another size
    /// stays.
    fn fold(&self, s: &str, needle: &str) -> String {
        if self.match_case {
            return s.to_owned();
        }
        // Much faster, and an ASCII needle only matches ASCII bytes, so it finds the same.
        if needle.is_ascii() || s.is_ascii() {
            return s.to_ascii_lowercase();
        }
        s.chars()
            .map(|c| {
                if c.is_ascii() {
                    return c.to_ascii_lowercase();
                }
                let mut lower = c.to_lowercase();
                match (lower.next(), lower.next()) {
                    (Some(l), None) if l.len_utf8() == c.len_utf8() => l,
                    _ => c,
                }
            })
            .collect()
    }

    /// Whether the match at `at` counts: always, unless `whole_word` and it is part of a longer word.
    fn bounded(&self, text: &str, at: usize, len: usize) -> bool {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        !self.whole_word || !(text[..at].ends_with(word) || text[at + len..].starts_with(word))
    }

    /// The first match at or after `from`.
    fn next_match(&self, text: &str, needle: &str, mut from: usize) -> Option<usize> {
        loop {
            let at = from + text[from..].find(needle)?;
            if self.bounded(text, at, needle.len()) {
                return Some(at);
            }
            from = at + text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }

    /// The last match that ends at or before `to`.
    fn last_match(&self, text: &str, needle: &str, mut to: usize) -> Option<usize> {
        loop {
            let at = text[..to].rfind(needle)?;
            if self.bounded(text, at, needle.len()) {
                return Some(at);
            }
            // Drops the rejected match's last character, so the next search ends before it.
            let end = at + needle.len();
            to = end - text[..end].chars().next_back().map_or(1, char::len_utf8);
        }
    }

    /// Writes `with` over the selected match of `needle`, if one is selected, then steps to the next like `find`.
    pub fn replace(&mut self, needle: &str, with: &str) -> (usize, usize) {
        let selected = self.buf.selection();
        if let Some(range) = selected.filter(|r| {
            let text = self.buf.text();
            self.fold(&text[r.clone()], needle) == self.fold(needle, needle) && self.bounded(text, r.start, r.len())
        }) {
            self.replace_range(range, with);
        }
        self.find(needle, true, false)
    }

    /// Replaces every match of `needle` as one undo step.
    pub fn replace_every(&mut self, needle: &str, with: &str) {
        // An empty needle matches between every two letters.
        if needle.is_empty() {
            return;
        }
        let text = self.buf.text();
        let mut new = String::with_capacity(text.len());
        let mut end = 0;
        for (at, found) in self.fold(text, needle).match_indices(&self.fold(needle, needle)) {
            if !self.bounded(text, at, found.len()) {
                continue;
            }
            new.push_str(&text[end..at]);
            new.push_str(with);
            end = at + found.len();
        }
        new.push_str(&text[end..]);
        self.buf.replace_all(new);
        self.sync();
    }

    /// The bytes of the matches of the last `find` on rows `from..to`, without the selected one. Only that part of the
    /// text is searched, so a redraw costs the same in a long file.
    pub fn matches(&self, from: usize, to: usize) -> Vec<Range<usize>> {
        let mut rows = self.wrapped.rows(from, to);
        let Some(first) = rows.next() else { return Vec::new() };
        if self.needle.is_empty() {
            return Vec::new();
        }
        let (last_line, below) = rows
            .last()
            .map_or((first.line, first.bytes.end), |r| (r.line, r.bytes.end));
        // Whole lines, so overlapping matches ("--" in "----") fall where `find` steps; the box takes no line breaks.
        let start = self.wrapped.line_range(first.line).start;
        let end = self.wrapped.line_range(last_line).end;
        let selected = self.buf.selection();
        self.fold(&self.buf.text()[start..end], &self.needle)
            .match_indices(&self.needle)
            .map(|(i, m)| start + i..start + i + m.len())
            .filter(|r| self.bounded(self.buf.text(), r.start, r.len()))
            .filter(|r| r.end > first.bytes.start && r.start < below && selected.as_ref() != Some(r))
            .collect()
    }

    /// A mouse press on `row`/`col`. `clicks` is 1, 2 (a word) or 3 (the line).
    pub fn press(&mut self, row: usize, col: usize, shift: bool, clicks: u8) {
        self.single_caret();
        let at = self.wrapped.offset_at(row, col);
        match clicks {
            2 => self.buf.select(self.buf.word_at(at)),
            3 if !self.buf.text().is_empty() => self.buf.select(self.buf.line_range(at)),
            _ => self.buf.set_cursor(at, shift),
        }
    }

    /// The mouse moved with the button down: the selection follows.
    pub fn drag(&mut self, row: usize, col: usize) {
        self.single_caret();
        self.buf.set_cursor(self.wrapped.offset_at(row, col), true);
    }

    /// An action of the menus by name.
    pub fn action(&mut self, name: &str) {
        match name {
            "sort" => self.sort_lines(),
            "upper" | "lower" | "title" | "sentence" | "toggle" => {
                self.single_caret();
                self.buf.change_case(name);
                self.sync();
            }
            "convert" => self.convert_to_table(),
            "compact" | "align" => self.format_table(name == "align"),
            "link" => self.make_link(),
            // Esc, so that a macro records it.
            "single-caret" => {
                self.single_caret();
            }
            "code" | "note" | "important" | "warning" | "tip" | "numbered" | "bullets" => self.markdown_lines(name),
            // Go to line, `goto:<number>`: an action, so that a macro records it.
            _ => {
                if let Some(line) = name.strip_prefix("goto:").and_then(|n| n.parse().ok()) {
                    self.goto_line(line);
                }
            }
        }
    }

    /// Plays a macro `times` times, or with None until the end of the text, as one undo step. Home, End, Up and Down
    /// go by lines, not by wrapped rows, so every line is treated alike.
    /// shortcut: the system clipboard is neither read nor written, when someone needs what a macro copied.
    /// shortcut: the window waits with no cancel, and each edit moves the rest of the text, so the time grows with the
    /// square of the file; when someone plays over files of 100 000 lines.
    pub fn play(&mut self, steps: &[Step], times: Option<usize>, page_rows: usize) {
        self.single_caret();
        self.playing = true;
        self.set_by_lines(true);
        let group = self.buf.begin_group();
        let mut clipboard = None;
        match times {
            Some(n) => (0..n).for_each(|_| self.play_once(steps, page_rows, &mut clipboard)),
            None => loop {
                let text = self.buf.text();
                // The empty line after the last line break is not one to work on.
                if self.buf.cursor() == text.len() && (text.is_empty() || text.ends_with('\n')) {
                    break;
                }
                // Goes on only while the text below the caret's line gets shorter: it moved down or removed lines.
                // So it always ends.
                let left = |e: &Self| e.buf.text().len() - e.buf.line_end(e.buf.cursor());
                let before = left(self);
                self.play_once(steps, page_rows, &mut clipboard);
                if left(self) >= before {
                    break;
                }
            },
        }
        self.buf.end_group(group);
        self.playing = false;
        self.set_by_lines(false);
        self.sync();
    }

    fn play_once(&mut self, steps: &[Step], page_rows: usize, clipboard: &mut Option<String>) {
        for step in steps {
            match step {
                Step::Key(key, mods) => {
                    self.key(*key, *mods, page_rows);
                }
                Step::Shortcut(letter, shift) => {
                    if let Shortcut::Copy(s) = self.shortcut(*letter, *shift) {
                        *clipboard = Some(s);
                    }
                }
                Step::Text(s) => self.insert(s),
                Step::Paste(s) => self.insert(clipboard.as_deref().unwrap_or(s)),
                Step::Action(name) => self.action(name),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix() -> Vec<Step> {
        let none = Mods::default();
        vec![
            Step::Key(Key::Home, none),
            Step::Text("- ".into()),
            Step::Key(Key::Down, none),
        ]
    }

    #[test]
    fn goto_line_stops_at_the_ends() {
        let mut e = Editor::new("a\nbb\nccc", 80);
        assert_eq!(e.line_count(), 3);
        for (line, want) in [(0, 1), (1, 1), (2, 2), (3, 3), (99, 3)] {
            e.goto_line(line);
            assert_eq!(e.line_col(), (want, 1), "line {line}");
        }
        e.play(&[Step::Action("goto:2".into())], Some(1), 10);
        assert_eq!(e.line_col(), (2, 1), "a macro replays it");
    }

    #[test]
    fn a_macro_plays_to_the_end_by_lines_and_undoes_at_once() {
        for (text, want) in [
            ("one two three four\nb\nc", "- one two three four\n- b\n- c"),
            ("a\nb\nc\n", "- a\n- b\n- c\n"),
        ] {
            let mut e = Editor::new(text, 5);
            e.buf.set_cursor(0, false);
            e.play(&prefix(), None, 10);
            assert_eq!(e.buf.text(), want);
            e.shortcut('z', false);
            assert_eq!(e.buf.text(), text);
            e.shortcut('y', false);
            assert_eq!(e.buf.text(), want);
        }
    }

    #[test]
    fn to_the_end_stops_when_the_macro_goes_nowhere_and_follows_deleted_lines() {
        let mut e = Editor::new("a\nb", 80);
        e.buf.set_cursor(0, false);
        e.play(&[Step::Text("x".into())], None, 10);
        assert_eq!(e.buf.text(), "xa\nb");
        let none = Mods::default();
        let shift = Mods { shift: true, ..none };
        let delete_line = [
            Step::Key(Key::Home, none),
            Step::Key(Key::End, shift),
            Step::Key(Key::Delete, none),
            Step::Key(Key::Delete, none),
        ];
        let mut e = Editor::new("a\nb\nc", 80);
        e.buf.set_cursor(0, false);
        e.play(&delete_line, None, 10);
        assert_eq!(e.buf.text(), "");
    }

    #[test]
    fn up_and_down_in_a_macro_keep_the_column_across_short_and_tabbed_lines() {
        let key = |k| Step::Key(k, Mods::default());
        let mut e = Editor::new("abcdef\nx\n\tabcdef", 3);
        e.buf.set_cursor(5, false);
        e.play(&[key(Key::Down), key(Key::Down), Step::Text("|".into())], Some(1), 10);
        assert_eq!(e.buf.text(), "abcdef\nx\n\ta|bcdef");
        e.play(&[key(Key::PageUp), Step::Text("^".into())], Some(1), 10);
        assert_eq!(e.buf.text(), "^abcdef\nx\n\ta|bcdef");
    }

    #[test]
    fn while_recording_the_caret_moves_by_lines_as_playing_does() {
        let mut e = Editor::new("one two three\nfour", 5);
        e.buf.set_cursor(0, false);
        e.set_by_lines(true);
        e.key(Key::Down, Mods::default(), 10);
        assert_eq!(e.buf.cursor(), "one two three\n".len());
        e.set_by_lines(false);
        e.buf.set_cursor(0, false);
        e.key(Key::Down, Mods::default(), 10);
        assert_eq!(e.buf.cursor(), "one ".len(), "by rows again");
    }

    #[test]
    fn a_macro_pastes_what_it_just_cut() {
        let none = Mods::default();
        let shift = Mods { shift: true, ..none };
        // Moves the first letter of a line to its end.
        let steps = [
            Step::Key(Key::Home, none),
            Step::Key(Key::Right, shift),
            Step::Shortcut('x', false),
            Step::Key(Key::End, none),
            Step::Paste("?".into()),
            Step::Key(Key::Down, none),
        ];
        let mut e = Editor::new("ab\ncd", 80);
        e.buf.set_cursor(0, false);
        e.play(&steps, Some(2), 10);
        assert_eq!(e.buf.text(), "ba\ndc");
    }

    #[test]
    fn a_link_target_being_written_is_found() {
        let partial = |text: &str| {
            let mut e = Editor::new(text, 80);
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
        let mut e = Editor::new("x\n|a|\n|-|\n|long|\n\ny", 80);
        e.buf.set_cursor(11, false);
        e.format_table(true);
        assert_eq!(e.buf.text(), "x\n| a    |\n|------|\n| long |\n\ny");
        let mut e = Editor::new("|a|\n|-|\n|b|\n\nnext", 80);
        e.buf.select(0..13);
        e.format_table(false);
        assert_eq!(e.buf.text(), "| a |\n|--|\n| b |\n\nnext");
    }

    #[test]
    fn markdown_helpers_act_on_the_selection_in_one_undo_step() {
        let mut e = Editor::new("see docs\nnext", 80);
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
            let mut e = Editor::new(before, 80);
            e.buf.set_cursor(caret, false);
            if action == "link" {
                e.make_link();
            } else {
                e.markdown_lines(action);
            }
            assert_eq!((e.buf.text(), e.buf.cursor()), (after, then), "{action} on {before:?}");
            assert!(e.buf.selection().is_none());
            e.shortcut('z', false);
            assert_eq!(e.buf.text(), before, "one undo step");
        }
    }

    #[test]
    fn the_bracket_beside_the_caret_finds_its_partner() {
        let pair = |text: &str, caret| {
            let mut e = Editor::new(text, 80);
            e.buf.set_cursor(caret, false);
            e.bracket_pair()
        };
        assert_eq!(pair("a(é[()])", 1), Some([1, 8]), "nested, over a two-byte letter");
        assert_eq!(pair("(x)", 3), Some([2, 0]), "before the caret");
        assert_eq!(pair("((x)", 0), None, "unmatched");
        assert_eq!(pair("ab", 1), None);
    }

    #[test]
    fn an_alert_on_a_selection_that_ends_at_a_line_start_does_not_panic() {
        let mut e = Editor::new("a\nb", 80);
        e.buf.select(0..2);
        e.markdown_lines("note");
        assert_eq!(e.buf.text(), "> [!NOTE]\n> a\nb");
    }

    #[test]
    fn replace_one_or_every_match() {
        let mut e = Editor::new("a A é a", 80);
        e.find("a", true, true);
        assert_eq!(e.replace("a", "aa"), (3, 4), "steps past what it wrote");
        assert_eq!(e.buf.text(), "aa A é a");
        e.replace_every("a", "xa");
        assert_eq!(e.buf.text(), "xaxa xa é xa");
        e.shortcut('z', false);
        assert_eq!(e.buf.text(), "aa A é a", "one undo step");
        e.replace_every("A", "");
        assert_eq!(e.buf.text(), "  é ");
        e.replace_every("", "x");
        assert_eq!(e.buf.text(), "  é ");
        e.buf.set_cursor(0, false);
        assert_eq!(e.replace("é", "e"), (1, 1), "nothing selected: only steps");
        assert_eq!(e.buf.text(), "  é ");
    }

    #[test]
    fn each_replace_is_its_own_undo_step() {
        let mut e = Editor::new("aa", 80);
        e.find("a", true, true);
        e.replace("a", "b");
        e.replace("a", "b");
        assert_eq!(e.buf.text(), "bb");
        e.shortcut('z', false);
        assert_eq!(e.buf.text(), "ba");
    }

    #[test]
    fn match_case_finds_and_replaces_only_that_case() {
        let mut e = Editor::new("a A a", 80);
        e.match_case = true;
        assert_eq!(e.find("A", true, true), (1, 1));
        assert_eq!(e.matches(0, 1), Vec::<Range<usize>>::new());
        e.replace_every("a", "b");
        assert_eq!(e.buf.text(), "b A b");
        e.buf.select(2..3);
        e.replace("a", "x");
        assert_eq!(e.buf.text(), "b A b", "the selection has another case");
    }

    #[test]
    fn whole_word_skips_parts_of_longer_words() {
        let mut e = Editor::new("cat concat cat_x écat cat", 80);
        e.whole_word = true;
        assert_eq!(e.find("cat", true, true), (1, 2));
        assert_eq!(e.find("cat", true, false), (2, 2));
        assert_eq!(e.buf.selection(), Some(23..26));
        assert_eq!(e.find("cat", false, false), (1, 2));
        assert_eq!(e.matches(0, 1), vec![23..26]);
        e.replace_every("cat", "dog");
        assert_eq!(e.buf.text(), "dog concat cat_x écat dog");
    }

    #[test]
    fn find_ignores_the_case_of_accented_letters_too() {
        let mut e = Editor::new("İ AÇÃO ação", 80);
        assert_eq!(e.find("Ação", true, true), (1, 2));
        assert_eq!(e.buf.selection(), Some(3..9));
        e.replace_every("AÇÃO", "x");
        assert_eq!(e.buf.text(), "İ x x");
    }

    #[test]
    fn bold_over_a_selection_of_only_stars_does_not_underflow() {
        let mut e = Editor::new("** a", 80);
        e.set_name("a.md");
        e.buf.select(0..3);
        e.shortcut('b', false);
    }

    #[test]
    fn find_steps_wraps_and_ignores_ascii_case() {
        let mut e = Editor::new("one Two two", 80);
        assert_eq!(e.find("TWO", true, true), (1, 2));
        assert_eq!(e.buf.selection(), Some(4..7));
        assert_eq!(e.find("two", true, false), (2, 2));
        assert_eq!(e.buf.selection(), Some(8..11));
        assert_eq!(e.find("two", true, false), (1, 2), "wraps");
        assert_eq!(e.buf.selection(), Some(4..7));
        assert_eq!(e.find("two", false, false), (2, 2), "wraps backwards");
        assert_eq!(e.buf.selection(), Some(8..11));
        assert_eq!(e.matches(0, 9), vec![4..7], "the other match, not the selected one");
        let mut wrapped = Editor::new("aaaaaa", 3);
        wrapped.find("aa", true, true);
        assert_eq!(
            wrapped.matches(1, 2),
            vec![2..4, 4..6],
            "the same grid as the whole text"
        );
        assert_eq!(e.find("zzz", true, true), (0, 0));
        assert_eq!(e.find("", true, true), (0, 0));
        let mut e = Editor::new("a b A b a", 80);
        assert_eq!(e.find("a", true, true), (1, 3));
        assert_eq!(e.find("a", false, false), (3, 3));
        assert_eq!(e.find("a", false, false), (2, 3));
    }

    #[test]
    fn tab_is_a_real_tab_where_the_file_needs_one() {
        for (name, text, expected) in [
            ("Makefile", "all:\n", "all:\n\t"),
            ("a.go", "", "\t"),
            ("a.c", "\tx\n", "\tx\n\t"),
            ("a.rs", "    x\n", "    x\n    "),
        ] {
            let mut e = editor(text, 80, text.len());
            e.set_name(name);
            e.key(Key::Tab, NONE, 10);
            assert_eq!(e.buf.text(), expected, "{name}");
        }
        let mut e = editor("a\nb", 80, 0);
        e.set_name("x.mk");
        e.buf.select_all();
        e.key(Key::Tab, NONE, 10);
        assert_eq!(e.buf.text(), "\ta\n\tb");
    }

    #[test]
    fn links_are_found_under_the_click_and_listed_for_markdown_only() {
        let mut e = Editor::new("one\nsee [a](b.md) #x [c](#d) https://e.org", 80);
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
    fn loading_a_new_text_wraps_it_again() {
        let mut e = editor("a", 80, 0);
        e.load("a\nb");
        assert_eq!(e.wrapped().total_rows(), 2);
    }

    #[test]
    fn reload_finds_the_wrapped_line_and_clamps_after_truncation() {
        let mut e = editor("top\nabcdefghijklmno\nend", 8, 0);
        let anchor = e.scroll_anchor(2);
        e.load("new\ntop\nabcdefghijklmno\nend");
        assert_eq!(e.anchored_row(anchor.clone()), 3);
        e.load("remaining");
        assert_eq!(e.anchored_row(anchor), 1);
        e.load("short");
        assert_eq!(e.anchored_row(e.scroll_anchor(0)), 0);
    }

    #[test]
    fn enter_continues_a_list_only_in_markdown() {
        for (name, expected) in [
            ("a.md", "- x\n- "),
            ("a.MARKDOWN", "- x\n- "),
            ("a.rs", "- x\n"),
            ("md", "- x\n"),
        ] {
            let mut e = editor("- x", 80, 3);
            e.set_name(name);
            e.key(Key::Enter, NONE, 10);
            assert_eq!(e.buf.text(), expected, "{name}");
        }
    }

    #[test]
    fn a_url_pasted_over_a_selection_makes_a_markdown_link() {
        let pasted = |name: &str, text: &str, sel: Range<usize>, s: &str| {
            let mut e = editor(text, 80, 0);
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
        let mut e = editor("say word now", 80, 0);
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
            let mut e = editor(text, 80, caret);
            e.set_name("a.md");
            e.shortcut(key, false);
            assert_eq!(
                (e.buf.text(), e.buf.cursor()),
                (expected, after),
                "{text} {caret} {key}"
            );
        }
    }

    const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };
    const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };

    /// An editor wrapped at `cols` columns with the caret at byte `cursor`.
    fn editor(text: &str, cols: usize, cursor: usize) -> Editor {
        let mut e = Editor::new(text, cols);
        e.buf.set_cursor(cursor, false);
        e
    }

    #[test]
    fn up_and_down_move_by_visual_rows_and_remember_the_column() {
        // Rows at 5 columns: "aaaa " "bbbb" | "c" | "dddd" "d"
        let mut e = editor("aaaa bbbb\nc\ndddd d", 5, 3);
        e.key(Key::Down, NONE, 10);
        assert_eq!(e.caret(), (1, 3), "second row of the same line");
        e.key(Key::Down, NONE, 10);
        assert_eq!(e.caret(), (2, 1), "short line: the end of it");
        e.key(Key::Down, NONE, 10);
        assert_eq!(e.caret(), (3, 3), "the column comes back");
        e.key(Key::Up, NONE, 10);
        e.key(Key::Up, NONE, 10);
        e.key(Key::Up, NONE, 10);
        assert_eq!(e.caret(), (0, 3));
        e.key(Key::Up, NONE, 10);
        assert_eq!(e.buf.cursor(), 0, "up on the first row goes to the start");
        e.buf.set_cursor(e.buf.text().len(), false);
        e.key(Key::Down, NONE, 10);
        assert_eq!(e.buf.cursor(), e.buf.text().len());
    }

    #[test]
    fn shift_with_an_arrow_selects_and_a_plain_arrow_collapses() {
        let mut e = editor("hello world", 80, 0);
        e.key(Key::Right, SHIFT, 10);
        e.key(Key::Right, SHIFT, 10);
        assert_eq!(e.buf.selection(), Some(0..2));
        e.key(Key::Right, NONE, 10);
        assert_eq!(
            (e.buf.selection(), e.buf.cursor()),
            (None, 2),
            "collapsed to the right end"
        );
        e.key(Key::Right, CTRL, 10);
        assert_eq!(e.buf.cursor(), 5);
        e.key(Key::Left, CTRL, 10);
        assert_eq!(e.buf.cursor(), 0);
    }

    #[test]
    fn home_and_end_stay_on_the_visual_row_and_ctrl_goes_to_the_ends() {
        let mut e = editor("aaaa bbbb cc", 5, 7);
        // Rows: "aaaa " "bbbb " "cc"
        e.key(Key::Home, NONE, 10);
        assert_eq!(e.buf.cursor(), 5);
        e.key(Key::End, NONE, 10);
        assert_eq!(e.buf.cursor(), 9, "before the space that hangs at the end of the row");
        e.key(Key::End, CTRL, 10);
        assert_eq!(e.buf.cursor(), 12);
        e.key(Key::Home, CTRL, 10);
        assert_eq!(e.buf.cursor(), 0);
    }

    #[test]
    fn page_down_moves_a_screen_less_one_row() {
        let text = (0..50).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        let mut e = editor(&text, 80, 0);
        e.key(Key::PageDown, NONE, 10);
        assert_eq!(e.caret().0, 9);
        e.key(Key::PageUp, NONE, 10);
        assert_eq!(e.caret().0, 0);
    }

    #[test]
    fn editing_keys_re_wrap_the_text() {
        let mut e = editor("aaaa", 5, 4);
        e.insert(" bbbb");
        assert_eq!(e.wrapped().total_rows(), 2);
        e.key(Key::Backspace, CTRL, 10);
        assert_eq!(e.wrapped().total_rows(), 1);
        e.key(Key::Enter, NONE, 10);
        assert_eq!(e.wrapped().total_rows(), 2);
        assert_eq!(e.caret(), (1, 0));
    }

    #[test]
    fn a_narrower_window_wraps_again_and_the_caret_follows_the_text() {
        let mut e = editor("aaaa bbbb", 20, 7);
        assert_eq!(e.caret(), (0, 7));
        e.set_cols(5);
        assert_eq!(e.caret(), (1, 2));
    }

    #[test]
    fn alt_keys_are_left_to_the_window() {
        let mut e = editor("x", 80, 0);
        assert!(!e.key(Key::Left, Mods { alt: true, ..NONE }, 10));
        assert!(!e.key(Key::Up, Mods { ctrl: true, ..ALT }, 10));
        assert!(!e.key(Key::Tab, CTRL, 10));
    }

    #[test]
    fn clipboard_shortcuts_copy_cut_and_paste() {
        let mut e = editor("one\ntwo\n", 80, 5);
        assert_eq!(
            e.shortcut('c', false),
            Shortcut::Copy("two\n".into()),
            "no selection: the line"
        );
        e.buf.select(0..3);
        assert_eq!(e.shortcut('x', false), Shortcut::Copy("one".into()));
        assert_eq!(e.buf.text(), "\ntwo\n");
        assert_eq!(
            e.shortcut('x', false),
            Shortcut::Copy("\n".into()),
            "cut with no selection: the line"
        );
        assert_eq!(e.buf.text(), "two\n");
        assert_eq!(e.shortcut('v', false), Shortcut::Paste);
        assert_eq!(e.shortcut('q', false), Shortcut::Ignored);
    }

    #[test]
    fn undo_and_redo_shortcuts_re_wrap() {
        let mut e = editor("ab", 80, 2);
        e.insert("\n");
        assert_eq!(e.wrapped().total_rows(), 2);
        assert_eq!(e.shortcut('z', false), Shortcut::Handled);
        assert_eq!(e.wrapped().total_rows(), 1);
        e.shortcut('z', true);
        assert_eq!(e.wrapped().total_rows(), 2);
        e.shortcut('z', false);
        e.shortcut('y', false);
        assert_eq!(e.buf.text(), "ab\n");
    }

    fn runs(spans: &[RowSpan]) -> Vec<(usize, usize, &str, Role)> {
        spans.iter().map(|s| (s.row, s.col, s.text.as_str(), s.role)).collect()
    }

    #[test]
    fn whitespace_marks_follow_the_kind_asked_for() {
        let marks = |text: &str, cols, show| -> Vec<(usize, usize, String)> {
            let e = editor(text, cols, 0);
            e.marks(0, 99, show)
                .into_iter()
                .map(|m| (m.row, m.col, m.text))
                .collect()
        };
        let none = Whitespace::default();
        let leading = Whitespace { leading: true, ..none };
        let inner = Whitespace { inner: true, ..none };
        let trailing = Whitespace { trailing: true, ..none };
        let newlines = Whitespace { newlines: true, ..none };
        let m = |row, col, text: &str| (row, col, text.to_string());
        let text = "\t a b  \n\n  ";
        assert!(marks(text, 80, none).is_empty());
        assert_eq!(marks(text, 80, leading), [m(0, 0, "→   "), m(0, 4, "·"), m(2, 0, "··")]);
        assert_eq!(marks(text, 80, inner), [m(0, 6, "·")]);
        // A line of blanks only is leading and trailing at once.
        assert_eq!(marks(text, 80, trailing), [m(0, 8, "··"), m(2, 0, "··")]);
        // No `¶` after the last line, with or without a final line break.
        assert_eq!(marks("a\n\nb", 80, newlines), [m(0, 1, "¶"), m(1, 0, "¶")]);
        assert_eq!(marks("a\n", 80, newlines), [m(0, 1, "¶")]);
        // A wrapped line: the space at a wrap is inside the text, and only its last row has the `¶`.
        let all = Whitespace {
            inner: true,
            trailing: true,
            newlines: true,
            ..none
        };
        assert_eq!(
            marks("aaaa bbbb \nc", 5, all),
            [m(0, 4, "·"), m(1, 4, "·"), m(1, 5, "¶")]
        );
    }

    #[test]
    fn without_a_grammar_each_row_is_one_plain_run() {
        let mut e = editor("aaaa bbbb\n\ncc", 5, 0);
        // Rows: "aaaa " "bbbb" | "" | "cc"; the empty row has nothing to draw.
        let spans = e.spans(0, 9, true);
        assert_eq!(
            runs(&spans),
            [
                (0, 0, "aaaa ", Role::Plain),
                (1, 0, "bbbb", Role::Plain),
                (3, 0, "cc", Role::Plain)
            ]
        );
    }

    #[test]
    fn a_leading_emoji_is_split_from_the_text() {
        assert_eq!(
            split_emoji("🏷\u{FE0F} Título da tarefa"),
            ("🏷\u{FE0F}", "Título da tarefa")
        );
        assert_eq!(split_emoji("📥📤  Out"), ("📥📤", "Out"));
        assert_eq!(split_emoji("Plain 🏷"), ("", "Plain 🏷"));
        assert_eq!(split_emoji("🎯"), ("🎯", ""));
        assert_eq!(split_emoji(""), ("", ""));
    }

    #[test]
    fn emoji_are_runs_of_their_own() {
        // 🏷 + variation selector, then a joined pair, then ✅ (emoji by default) and ⚠ (a text symbol).
        let mut e = editor("a 🏷\u{FE0F} b 👨\u{200D}👩 ✅⚠", 40, 0);
        let spans = e.spans(0, 1, true);
        let got: Vec<(&str, bool)> = spans.iter().map(|s| (s.text.as_str(), s.emoji)).collect();
        assert_eq!(
            got,
            [
                ("a ", false),
                ("🏷\u{FE0F}", true),
                (" b ", false),
                ("👨\u{200D}👩", true),
                (" ", false),
                ("✅", true),
                ("⚠", false)
            ]
        );
    }

    #[test]
    fn symbols_are_cut_apart_only_without_ligatures() {
        let mut e = editor("a->b != c", 20, 0);
        assert_eq!(runs(&e.spans(0, 1, true)), [(0, 0, "a->b != c", Role::Plain)]);
        assert_eq!(
            runs(&e.spans(0, 1, false)),
            [
                (0, 0, "a-", Role::Plain),
                (0, 2, ">b !", Role::Plain),
                (0, 6, "= c", Role::Plain)
            ]
        );
    }

    #[test]
    fn colored_runs_follow_the_wrap_and_know_their_column() {
        crate::highlight::syntax_set_for_tests();
        let mut e = editor("# Hi there friend", 8, 0);
        e.set_name("a.md");
        let spans = e.spans(0, 9, true);
        // Rows "# Hi " | "there " | "friend": words move whole to the next row, the heading color follows the text
        // across the breaks, and the `#` is dimmed.
        assert_eq!(
            runs(&spans),
            [
                (0, 0, "#", Role::Muted),
                (0, 1, " Hi ", Role::Heading),
                (1, 0, "there ", Role::Heading),
                (2, 0, "friend", Role::Heading)
            ]
        );
        // An edit on the first line re-colors it.
        e.buf.set_cursor(0, false);
        e.insert("x");
        assert_eq!(runs(&e.spans(0, 1, true))[0], (0, 0, "x# Hi ", Role::Plain));
    }

    const ALT: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: true,
    };
    const ALT_SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: true,
    };

    #[test]
    fn alt_arrows_move_lines_and_keep_the_selection_and_the_last_line_break() {
        let mut e = editor("a\nbb\nccc\n", 80, 3);
        e.key(Key::Up, ALT, 10);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("bb\na\nccc\n", 1));
        e.key(Key::Up, ALT, 10);
        assert_eq!(e.buf.text(), "bb\na\nccc\n", "already first");
        e.shortcut('z', false);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("a\nbb\nccc\n", 3));
        // A backward selection over two lines stays backward.
        e.buf.set_cursor(4, false);
        e.buf.set_cursor(0, true);
        e.key(Key::Down, ALT, 10);
        assert_eq!(e.buf.text(), "ccc\na\nbb\n");
        assert_eq!((e.buf.selection(), e.buf.cursor()), (Some(4..8), 4));
        e.key(Key::Down, ALT, 10);
        assert_eq!(e.buf.text(), "ccc\na\nbb\n", "the line break at the end stays there");
        let mut e = editor("a\nb", 80, 0);
        e.key(Key::Down, ALT, 10);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("b\na", 2));
    }

    #[test]
    fn many_carets_type_and_delete_together_in_one_undo_step() {
        let mut e = editor("abcd\nx\nabcd", 80, 3);
        e.key(Key::Down, ALT_SHIFT, 10);
        e.key(Key::Down, ALT_SHIFT, 10);
        assert_eq!(e.extra_carets(), [(0, 3), (1, 1)]);
        assert_eq!(e.caret(), (2, 3), "the column comes back after the short line");
        e.insert("!");
        assert_eq!(e.buf.text(), "abc!d\nx!\nabc!d");
        e.shortcut('z', false);
        assert_eq!(e.buf.text(), "abcd\nx\nabcd");
        assert!(e.extra_carets().is_empty());

        let mut e = editor("ab\ncd", 80, 2);
        e.key(Key::Down, ALT_SHIFT, 10);
        e.key(Key::Backspace, NONE, 10);
        e.insert("(");
        assert_eq!(e.buf.text(), "a()\nc()");
        e.key(Key::Home, NONE, 10);
        e.insert("-");
        e.key(Key::Delete, NONE, 10);
        assert_eq!(e.buf.text(), "-()\n-()");
        e.key(Key::End, NONE, 10);
        e.key(Key::Enter, NONE, 10);
        assert_eq!(e.buf.text(), "-()\n\n-()\n");
        assert_eq!(e.extra_carets(), [(1, 0)]);

        // Carets that meet become one.
        let mut e = editor("abc", 80, 2);
        e.press_alt(0, 3);
        e.key(Key::Backspace, NONE, 10);
        assert_eq!((e.buf.text(), e.extra_carets().len()), ("a", 0));
    }

    #[test]
    fn other_carets_go_with_a_click_an_escape_or_another_edit() {
        let mut e = editor("ab\ncd", 80, 0);
        e.press_alt(1, 1);
        assert_eq!(e.extra_carets(), [(0, 0)]);
        e.press_alt(1, 1);
        assert_eq!((e.buf.cursor(), e.extra_carets().len()), (0, 0), "clicked again");
        e.press_alt(1, 1);
        assert!(e.single_caret());
        assert!(!e.single_caret());
        e.press_alt(0, 1);
        e.press(0, 0, false, 1);
        assert!(e.extra_carets().is_empty());
        e.press_alt(1, 1);
        e.replace_range(0..1, "z");
        assert!(e.extra_carets().is_empty(), "stale after an edit at one place");
    }

    #[test]
    fn ctrl_slash_toggles_the_comment_of_the_language() {
        crate::highlight::syntax_set_for_tests();
        let toggled = |name: &str, text: &str| {
            let mut e = editor(text, 80, 0);
            e.set_name(name);
            e.buf.select_all();
            e.shortcut('/', false);
            let once = e.buf.text().to_string();
            e.shortcut('/', false);
            assert_eq!(e.buf.text(), text, "{name}: the second takes it off");
            once
        };
        assert_eq!(toggled("a.rs", "    a\n\n        b"), "    // a\n\n    //     b");
        assert_eq!(toggled("a.py", "a\nb"), "# a\n# b");
        assert_eq!(toggled("a.md", "  a\nb"), "  <!-- a\nb -->");
        assert_eq!(toggled("a.css", "p {}"), "/* p {} */");
        assert_eq!(toggled("a.md", "a\n\n"), "<!-- a -->\n\n", "the blank line stays");
        let mut e = editor("<!-- a -->\n\n  <!-- b -->", 80, 0);
        e.set_name("a.md");
        e.buf.select_all();
        e.shortcut('/', false);
        assert_eq!(e.buf.text(), "a\n\n  b", "each line its own comment");
        let mut e = editor("// a\nb", 80, 0);
        e.set_name("a.rs");
        e.buf.select_all();
        e.shortcut('/', false);
        assert_eq!(e.buf.text(), "// // a\n// b", "not all commented: comment all");
        let mut e = editor("  ab", 80, 3);
        e.set_name("a.rs");
        e.shortcut('/', false);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("  // ab", 6));
        let mut e = editor("ab", 80, 1);
        e.set_name("a.md");
        e.shortcut('/', false);
        assert_eq!((e.buf.text(), e.buf.cursor()), ("<!-- ab -->", 6));
        let mut e = editor("ab", 80, 0);
        e.set_name("a.txt");
        e.shortcut('/', false);
        assert_eq!(e.buf.text(), "ab");
        let known: Vec<String> = crate::highlight::file_types().into_iter().map(|t| t.0).collect();
        for name in [
            "Rust",
            "C#",
            "Bourne Again Shell (bash)",
            "Java Properties",
            "Graphviz (DOT)",
            "OCaml",
        ] {
            assert!(known.iter().any(|k| k == name), "{name} in {known:?}");
            assert!(comment_marks(name).is_some());
        }
    }

    #[test]
    fn select_all_selects_everything() {
        let mut e = editor("abc\ndef", 80, 0);
        e.shortcut('a', false);
        assert_eq!(e.buf.selection(), Some(0..7));
    }

    #[test]
    fn clicks_place_the_caret_select_a_word_and_a_line() {
        let mut e = editor("hello world\nsecond", 80, 0);
        e.press(0, 8, false, 1);
        assert_eq!(e.buf.cursor(), 8);
        e.press(0, 8, true, 1);
        assert_eq!(e.buf.selection(), None, "shift-click on the caret selects nothing");
        e.press(0, 0, false, 1);
        e.press(0, 8, true, 1);
        assert_eq!(e.buf.selection(), Some(0..8));
        e.press(0, 8, false, 2);
        assert_eq!(e.buf.selection(), Some(6..11));
        e.press(0, 8, false, 3);
        assert_eq!(e.buf.selection(), Some(0..12));
        e.press(1, 2, false, 1);
        e.drag(0, 3);
        assert_eq!(e.buf.selection(), Some(3..14));
    }

    #[test]
    fn triple_click_in_an_empty_text_does_not_select_anything() {
        let mut e = editor("", 80, 0);
        e.press(0, 0, false, 3);
        assert_eq!(e.buf.selection(), None);
    }
}
