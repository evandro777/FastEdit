//! The text being edited: the caret, the selection, undo and redo, and the editing rules that depend on the text
//! (indent, Markdown list continuation, words). It knows nothing about rows or windows: offsets are bytes of the text
//! and always sit on a char boundary. Moving by visual rows is `editor.rs`, which also has the wrap.
//! shortcut: a "character" is a Unicode code point, so deleting an emoji with a joiner takes several presses; upgrade
//! with `unicode-segmentation` together with the column width (`wrap.rs`).
use std::ops::Range;

/// How far an edit may be merged with the one before it, so one undo takes back a whole word typed or a run of deletes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Typing,
    Backspace,
    Delete,
    Other,
}

struct Edit {
    at: usize,
    removed: String,
    inserted: String,
    /// (anchor, cursor) before and after.
    before: (usize, usize),
    after: (usize, usize),
    kind: Kind,
}

/// What `begin_group` puts aside.
pub struct Group {
    undo: Vec<Edit>,
    text: String,
    before: (usize, usize),
}

/// The counts of the "Document statistics" dialog.
#[derive(Debug, Default, PartialEq)]
pub struct Stats {
    pub lines: usize,
    pub words: usize,
    pub chars: usize,
    pub chars_no_spaces: usize,
    pub paragraphs: usize,
    pub bytes: usize,
}

/// A selection's counts: one ending in a line break (whole lines picked) does not reach the next line.
pub fn selection_stats(text: &str) -> Stats {
    let mut s = stats(text);
    s.lines -= usize::from(text.ends_with('\n'));
    s
}

/// Marks on their own (`#`, `-`, `|`) are not words.
pub fn words(text: &str) -> usize {
    text.split_whitespace()
        .filter(|w| w.contains(char::is_alphanumeric))
        .count()
}

/// shortcut: CJK text without spaces counts as one word and characters are code points (see the top of the file);
/// upgrade with `unicode-segmentation`.
pub fn stats(text: &str) -> Stats {
    let mut s = Stats {
        bytes: text.len(),
        ..Stats::default()
    };
    let mut in_paragraph = false;
    for line in text.split('\n') {
        s.lines += 1;
        let blank = line.trim().is_empty();
        s.paragraphs += usize::from(!blank && !in_paragraph);
        in_paragraph = !blank;
        s.words += words(line);
    }
    for c in text.chars() {
        s.chars += 1;
        s.chars_no_spaces += usize::from(!c.is_whitespace());
    }
    s
}

/// The bytes the two texts share at the start and, after that, at the end.
fn changed_part(old: &str, new: &str) -> (usize, usize) {
    let common = |a: &mut dyn Iterator<Item = (char, char)>| -> usize {
        a.take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum()
    };
    let start = common(&mut old.chars().zip(new.chars()));
    let end = common(&mut old[start..].chars().rev().zip(new[start..].chars().rev()));
    (start, end)
}

/// Undo steps kept; the oldest go first.
const MAX_UNDO: usize = 5000;
/// And the text they may hold: indenting a whole big file keeps it twice per step.
const MAX_UNDO_BYTES: usize = 100 << 20;

/// Drops the oldest steps past either limit. The newest always stays, however big.
fn trim_undo(undo: &mut Vec<Edit>) {
    let mut bytes = 0;
    let fit = undo
        .iter()
        .rev()
        .take(MAX_UNDO)
        .take_while(|e| {
            bytes += e.removed.len() + e.inserted.len();
            bytes <= MAX_UNDO_BYTES
        })
        .count();
    let keep = fit.max(1).min(undo.len());
    undo.drain(..undo.len() - keep);
}

#[derive(Default)]
pub struct Buffer {
    text: String,
    cursor: usize,
    anchor: usize,
    /// The column the caret goes back to when it moves through a shorter row; set by vertical moves only.
    want_col: Option<usize>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    dirty: bool,
    /// Hash of the text as last read or saved, so undo back to it reads as unmodified; None after `mark_modified`.
    saved: Option<u64>,
    /// Goes up with every change of the text, so the wrap is only redone when there was one.
    revision: u64,
    /// Tab inserts a real tab or spaces; None goes by the first indented line, else `default_tabs`.
    pub tabs: Option<bool>,
    /// Preferences: real tabs in a text that does not say.
    pub default_tabs: bool,
    /// What `.editorconfig` says: the columns of one indent with spaces, and of a tab stop.
    pub indent_size: Option<usize>,
    pub tab_width: Option<usize>,
    /// The tab width of Preferences; 0 until it is given, which is `wrap::TAB`.
    pub default_tab: usize,
    /// Every edit is ignored: the text is not what a save could write back.
    pub read_only: bool,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Class {
    Word,
    Space,
    Newline,
    Other,
}

fn class(c: char) -> Class {
    if c == '\n' {
        Class::Newline
    } else if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Other
    }
}

/// `\r\n` and a lone `\r` become `\n`: the buffer only knows one line ending.
pub fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

impl Buffer {
    pub fn new(text: &str) -> Self {
        let text = normalize(text);
        Self {
            saved: Some(hash(&text)),
            text,
            ..Self::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
        self.saved = Some(hash(&self.text));
    }

    /// For a change to what a save writes that is not a change to the text (the encoding).
    pub fn mark_modified(&mut self) {
        self.dirty = true;
        self.saved = None;
    }

    pub fn want_col(&self) -> Option<usize> {
        self.want_col
    }

    /// The selected bytes, if any.
    pub fn selection(&self) -> Option<Range<usize>> {
        (self.cursor != self.anchor).then(|| self.cursor.min(self.anchor)..self.cursor.max(self.anchor))
    }

    fn clamp(&self, offset: usize) -> usize {
        let mut o = offset.min(self.text.len());
        while !self.text.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    /// Moves the caret; `extend` keeps the anchor, so the text between them is selected.
    pub fn set_cursor(&mut self, offset: usize, extend: bool) {
        self.cursor = self.clamp(offset);
        if !extend {
            self.anchor = self.cursor;
        }
        self.want_col = None;
    }

    /// A vertical move: the caret goes to `offset` but remembers `col` for the next one.
    pub fn set_cursor_keep_col(&mut self, offset: usize, extend: bool, col: usize) {
        self.set_cursor(offset, extend);
        self.want_col = Some(col);
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.anchor = self.clamp(range.start);
        self.cursor = self.clamp(range.end);
        self.want_col = None;
    }

    pub fn select_all(&mut self) {
        self.select(0..self.text.len());
    }

    pub fn prev_char(&self, offset: usize) -> usize {
        self.text[..offset].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    pub fn next_char(&self, offset: usize) -> usize {
        offset + self.text[offset..].chars().next().map_or(0, char::len_utf8)
    }

    /// Start of the word before `offset`: spaces are skipped, then one run of letters or one run of punctuation.
    pub fn word_start(&self, offset: usize) -> usize {
        let mut it = self.text[..offset].char_indices().rev().peekable();
        if it.peek().is_some_and(|(_, c)| *c == '\n') {
            return self.prev_char(offset);
        }
        while it.peek().is_some_and(|(_, c)| class(*c) == Class::Space) {
            it.next();
        }
        let Some(&(_, first)) = it.peek() else { return 0 };
        let kind = class(first);
        let mut start = offset;
        for (i, c) in it {
            if class(c) != kind {
                return start;
            }
            start = i;
        }
        0
    }

    /// End of the word after `offset`, the mirror of `word_start`.
    pub fn word_end(&self, offset: usize) -> usize {
        let rest = &self.text[offset..];
        if rest.starts_with('\n') {
            return offset + 1;
        }
        let mut it = rest.char_indices().peekable();
        while it.peek().is_some_and(|(_, c)| class(*c) == Class::Space) {
            it.next();
        }
        let Some(&(_, first)) = it.peek() else {
            return self.text.len();
        };
        let kind = class(first);
        for (i, c) in it {
            if class(c) != kind {
                return offset + i;
            }
        }
        self.text.len()
    }

    /// The word (or the run of spaces, or the punctuation) under `offset`, for a double click.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let at = self.clamp(offset);
        let kind = self.text[at..]
            .chars()
            .next()
            .or_else(|| self.text[..at].chars().next_back())
            .map_or(Class::Newline, class);
        let mut start = at;
        for (i, c) in self.text[..at].char_indices().rev() {
            if class(c) != kind {
                break;
            }
            start = i;
        }
        let mut end = at;
        for (i, c) in self.text[at..].char_indices() {
            if class(c) != kind {
                break;
            }
            end = at + i + c.len_utf8();
        }
        start..end
    }

    /// Line and column of `offset`, both counted from 1 (the column in chars), for the status bar.
    pub fn line_col(&self, offset: usize) -> (usize, usize) {
        let before = &self.text[..offset];
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        (
            before.bytes().filter(|b| *b == b'\n').count() + 1,
            before[line_start..].chars().count() + 1,
        )
    }

    pub fn line_start(&self, offset: usize) -> usize {
        self.text[..offset].rfind('\n').map_or(0, |i| i + 1)
    }

    pub fn line_end(&self, offset: usize) -> usize {
        self.text[offset..].find('\n').map_or(self.text.len(), |i| offset + i)
    }

    /// The whole line with its line ending, for a triple click.
    pub fn line_range(&self, offset: usize) -> Range<usize> {
        let at = self.clamp(offset);
        self.line_start(at)..(self.line_end(at) + 1).min(self.text.len())
    }

    /// Replaces the text of the file, for opening one. Clears the history.
    pub fn set_text(&mut self, text: &str) {
        *self = Self {
            revision: self.revision + 1,
            tabs: self.tabs,
            default_tabs: self.default_tabs,
            indent_size: self.indent_size,
            tab_width: self.tab_width,
            default_tab: self.default_tab,
            read_only: self.read_only,
            ..Self::new(text)
        };
    }

    /// Columns between tab stops: `tab_width`, else the indent size (as EditorConfig has it), else Preferences.
    pub fn tab(&self) -> usize {
        self.tab_width.or(self.indent_size).unwrap_or(self.preferred_tab())
    }

    /// The tab width of Preferences.
    pub fn preferred_tab(&self) -> usize {
        if self.default_tab == 0 {
            crate::wrap::TAB
        } else {
            self.default_tab
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Makes the text `new` (already normalized) as one undo step. False, with nothing done, when that cannot be.
    /// shortcut: a change over `MAX_REPLACE` bytes (old and new together) is refused, or a big file rewritten again
    /// and again would pile up copies; keep undo by size, not by steps, if people miss it.
    pub fn replace_changed(&mut self, new: &str) -> bool {
        const MAX_REPLACE: usize = 1 << 20;
        if self.read_only {
            return false;
        }
        let (start, end) = changed_part(&self.text, new);
        let (old, with) = (start..self.text.len() - end, &new[start..new.len() - end]);
        if old.len() + with.len() > MAX_REPLACE {
            return false;
        }
        if self.text != new {
            self.apply(old, with, Kind::Other);
        }
        true
    }

    fn apply(&mut self, range: Range<usize>, with: &str, kind: Kind) {
        let removed = self.text[range.clone()].to_string();
        let before = (self.anchor, self.cursor);
        self.text.replace_range(range.clone(), with);
        let end = range.start + with.len();
        (self.anchor, self.cursor) = (end, end);
        self.want_col = None;
        self.dirty = true;
        self.revision += 1;
        self.redo.clear();
        let edit = Edit {
            at: range.start,
            removed,
            inserted: with.to_string(),
            before,
            after: (end, end),
            kind,
        };
        match self.undo.last_mut() {
            // Typing continues the run it ends; a backspace or a delete grows the run it touches. A word after a space
            // starts a new run, so one undo takes back one word.
            Some(last)
                if kind == Kind::Typing
                    && last.kind == kind
                    && last.at + last.inserted.len() == edit.at
                    && !(last.inserted.ends_with(char::is_whitespace)
                        && !edit.inserted.starts_with(char::is_whitespace)) =>
            {
                last.inserted.push_str(&edit.inserted);
                last.after = edit.after;
            }
            Some(last) if kind == Kind::Backspace && last.kind == kind && edit.at + edit.removed.len() == last.at => {
                last.removed.insert_str(0, &edit.removed);
                last.at = edit.at;
                last.after = edit.after;
            }
            Some(last) if kind == Kind::Delete && last.kind == kind && edit.at == last.at => {
                last.removed.push_str(&edit.removed);
                last.after = edit.after;
            }
            _ => {
                self.undo.push(edit);
                trim_undo(&mut self.undo);
            }
        }
    }

    /// Types `s` over the selection. One character is typing (it merges with the run before it); anything else is a
    /// step of its own.
    pub fn insert(&mut self, s: &str) {
        if self.read_only {
            return;
        }
        let s = normalize(s);
        if s.is_empty() {
            return;
        }
        let single = s.chars().count() == 1 && s != "\n" && self.selection().is_none();
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        self.apply(range, &s, if single { Kind::Typing } else { Kind::Other });
    }

    /// Quotes and brackets. Over a selection they go around it; a third backtick makes it a fenced code block with the
    /// caret where the language goes. Without one, see `pair`. False when `typed` is to be inserted as usual.
    pub fn surround(&mut self, typed: &str) -> bool {
        let (open, close) = match typed {
            "(" | ")" => ("(", ")"),
            "[" | "]" => ("[", "]"),
            "{" | "}" => ("{", "}"),
            "\"" | "'" | "`" => (typed, typed),
            _ => return false,
        };
        let Some(Range { start, end }) = self.selection() else {
            return self.pair(typed, open, close);
        };
        if self.read_only {
            return true;
        }
        // Nothing worth wrapping: the character replaces the blanks like any other.
        if self.text[start..end].trim().is_empty() {
            return false;
        }
        let inner = self.text[start..end].to_string();
        if typed == "`" && self.text[..start].ends_with("``") && self.text[end..].starts_with("``") {
            // shortcut: a fence around part of a line does not start a line, so Markdown does not read it; add the line
            // breaks when someone needs that.
            let nl = if inner.ends_with('\n') { "" } else { "\n" };
            self.apply(start - 2..end + 2, &format!("```\n{inner}{nl}```"), Kind::Other);
            self.set_cursor(start + 1, false);
        } else {
            self.apply(start..end, &format!("{open}{inner}{close}"), Kind::Other);
            self.select(start + 1..end + 1);
        }
        true
    }

    /// Nothing selected: an opening character brings its closing one with the caret between them, a closing one that is
    /// already there is stepped over, and a third backtick on its own line opens a fenced block.
    fn pair(&mut self, typed: &str, open: &str, close: &str) -> bool {
        if self.read_only {
            return false;
        }
        let at = self.cursor;
        let (before, after) = self.text.split_at(at);
        if typed == close && after.starts_with(close) {
            self.set_cursor(at + close.len(), false);
            return true;
        }
        let line = &before[self.line_start(at)..];
        if typed == "`" && line.trim_start() == "``" && after[..after.find('\n').unwrap_or(after.len())].is_empty() {
            let indent = &line[..line.len() - 2];
            let fence = format!("`\n{indent}```");
            self.apply(at..at, &fence, Kind::Other);
            self.set_cursor(at + 1, false);
            return true;
        }
        // Not before a word, and a quote not after one ("don't", the end of a quotation).
        let next_free = after
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || ")]}>.,;:!?".contains(c));
        let quote_after_word = open == close
            && before
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || typed.starts_with(c));
        if typed != open || !next_free || quote_after_word {
            return false;
        }
        self.apply(at..at, &format!("{open}{close}"), Kind::Other);
        self.set_cursor(at + open.len(), false);
        true
    }

    pub fn backspace(&mut self, by_word: bool) {
        if self.read_only {
            return;
        }
        if let Some(range) = self.selection() {
            return self.apply(range, "", Kind::Other);
        }
        if self.cursor > 0 {
            // An empty pair goes as one.
            let (before, after) = self.text.split_at(self.cursor);
            if !by_word
                && ["()", "[]", "{}", "\"\"", "''", "``"]
                    .iter()
                    .any(|p| before.ends_with(&p[..1]) && after.starts_with(&p[1..]))
            {
                return self.apply(self.cursor - 1..self.cursor + 1, "", Kind::Other);
            }
            let start = if by_word {
                self.word_start(self.cursor)
            } else {
                self.prev_char(self.cursor)
            };
            self.apply(start..self.cursor, "", Kind::Backspace);
        }
    }

    pub fn delete(&mut self, by_word: bool) {
        if self.read_only {
            return;
        }
        if let Some(range) = self.selection() {
            return self.apply(range, "", Kind::Other);
        }
        if self.cursor < self.text.len() {
            let end = if by_word {
                self.word_end(self.cursor)
            } else {
                self.next_char(self.cursor)
            };
            self.apply(self.cursor..end, "", Kind::Delete);
        }
    }

    /// Enter: keeps the indent, and in `markdown` continues a list or quote (a bullet, a number, a checkbox, `>`).
    /// Enter on an empty item ends the list instead.
    pub fn newline(&mut self, markdown: bool) {
        if self.read_only {
            return;
        }
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let start = self.line_start(range.start);
        let before = &self.text[start..range.start];
        let indent: String = before.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let mut lead = indent.clone();
        if markdown
            && let Some((marker_len, next)) = list_marker(&self.text[start..self.line_end(start)])
            && before.len() >= marker_len
        {
            // Cursor after the marker: an item with nothing in it means the list is over.
            let rest = &self.text[range.end..self.line_end(range.end)];
            if before.len() == marker_len && rest.trim().is_empty() {
                return self.apply(start..self.line_end(range.end), "", Kind::Other);
            }
            lead = next;
            // A list numbered all "1." stays so: repeat the number and leave the items below alone.
            if let Some(same) = self.repeated_number(start) {
                lead = same;
                return self.apply(range, &format!("\n{lead}"), Kind::Other);
            }
        }
        // A new numbered item pushes the numbers of the items below it.
        if markdown && let Some(tail) = self.renumbered_below(&lead, range.end) {
            let (end, text) = tail;
            let rest = &self.text[range.end..self.line_end(range.end)];
            let cursor = range.start + 1 + lead.len();
            self.apply(range.start..end, &format!("\n{lead}{rest}{text}"), Kind::Other);
            self.set_cursor(cursor, false);
            return;
        }
        self.apply(range, &format!("\n{lead}"), Kind::Other);
    }

    /// Enter after something that opens: one indent more than its line. With `closing`, what closes it follows the
    /// caret and goes to a line of its own, at the opening line's indent.
    pub fn newline_inside(&mut self, closing: bool) {
        if self.read_only {
            return;
        }
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let before = &self.text[self.line_start(range.start)..range.start];
        let indent: String = before.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let unit = self.indent_unit();
        let mut new = format!("\n{indent}{unit}");
        let caret = range.start + new.len();
        let mut end = range.end;
        if closing {
            new.push_str(&format!("\n{indent}"));
            let rest = &self.text[end..];
            end += rest.len() - rest.trim_start_matches([' ', '\t']).len();
        }
        self.apply(range.start..end, &new, Kind::Other);
        self.set_cursor(caret, false);
    }

    /// The marker of the numbered item at `start`, when the line above or below has the very same one.
    /// shortcut: only those two lines are looked at, so items with nested lines between them still count up.
    fn repeated_number(&self, start: usize) -> Option<String> {
        let line = |at: usize| &self.text[self.line_start(at)..self.line_end(at)];
        // Any other number twice is a mistake that renumbering repairs.
        let item = ordered(line(start)).filter(|item| item.1 == 1)?;
        let above = start.checked_sub(1).map(line);
        let end = self.line_end(start);
        let below = (end < self.text.len()).then(|| line(end + 1));
        let twin = [above, below].into_iter().flatten().any(|l| ordered(l) == Some(item));
        twin.then(|| format!("{}{}{} ", item.0, item.1, item.2))
    }

    /// When `lead` is a numbered marker: the end of the run of same-level numbered items after the line of `from`, and
    /// the text from the end of that line to there, with the numbers continuing after `lead`'s.
    fn renumbered_below(&self, lead: &str, from: usize) -> Option<(usize, String)> {
        let (indent, num, delim) = ordered(lead)?;
        let mut next = num + 1;
        let first = self.line_end(from);
        let (mut end, mut out) = (first, String::new());
        let mut pos = first;
        while pos < self.text.len() {
            let line_start = pos + 1;
            let line_end = self.line_end(line_start);
            let line = &self.text[line_start..line_end];
            match ordered(line) {
                Some((i, _, d)) if i == indent && d == delim => {
                    let digits = indent.len() + line[indent.len()..].bytes().take_while(u8::is_ascii_digit).count();
                    out.push_str(&format!("\n{indent}{next}{}", &line[digits..]));
                    next += 1;
                }
                // A nested line belongs to the item above it; anything else ends the list.
                _ if line.starts_with(indent) && line[indent.len()..].starts_with([' ', '\t']) => {
                    out.push_str(&format!("\n{line}"))
                }
                _ => break,
            }
            end = line_end;
            pos = line_end;
        }
        // Trailing nested lines with no item after them stay as they were.
        (next > num + 1).then_some((end, out))
    }

    /// Backspace in an item with nothing in it, the caret after its marker: the whole line goes. False when it is
    /// not that, so the caller does the usual backspace.
    pub fn backspace_item(&mut self) -> bool {
        if self.read_only || self.selection().is_some() {
            return false;
        }
        let start = self.line_start(self.cursor);
        let end = self.line_end(start);
        match list_marker(&self.text[start..end]) {
            Some((len, _)) if self.cursor == start + len && start + len == end => {
                // Take the line break before it too, so no empty line is left; the first line has none.
                let from = start.saturating_sub(1);
                self.apply(from..end, "", Kind::Other);
                true
            }
            _ => false,
        }
    }

    /// Whether Tab inserts a real tab: `tabs`, else as the first indented line does, else `default_tabs`.
    /// shortcut: only the first 2000 lines are looked at, since the status bar asks on every caret move.
    pub fn uses_tabs(&self) -> bool {
        self.tabs
            .unwrap_or_else(|| self.text_uses_tabs().unwrap_or(self.default_tabs))
    }

    /// What the first indented line starts with; None when no line is indented.
    pub fn text_uses_tabs(&self) -> Option<bool> {
        let indented = self.text.lines().take(2000).find(|l| l.starts_with([' ', '\t']));
        indented.map(|l| l.starts_with('\t'))
    }

    /// What Tab does, as one pair: a real tab or spaces, and how many columns that is.
    pub fn shown_indent(&self) -> (bool, usize) {
        let tabs = self.uses_tabs();
        (tabs, if tabs { self.tab() } else { self.indent_width() })
    }

    /// One level of indent, as Tab puts it on a line.
    pub fn indent_unit(&self) -> String {
        if self.uses_tabs() {
            "\t".into()
        } else {
            " ".repeat(self.indent_width())
        }
    }

    /// The columns of one indent with spaces.
    pub fn indent_width(&self) -> usize {
        self.indent_size.unwrap_or(self.tab())
    }

    /// Tab: spaces up to the next multiple of the indent size (the tab width unless set), or every selected line indented by it.
    /// A real tab instead when `tabs` says so or, when it says nothing, the first indented line starts with one
    /// (`default_tabs` when no line is indented).
    /// `back` (Shift+Tab) takes up to one indent of leading spaces (or one tab) off each line.
    pub fn indent(&mut self, back: bool, markdown: bool) {
        if self.read_only {
            return;
        }
        let tabs = self.uses_tabs();
        let size = self.indent_width();
        let sel = self.selection();
        // On a list item Tab nests the item, wherever the caret is on it.
        let line = &self.text[self.line_start(self.cursor)..self.line_end(self.cursor)];
        let item = markdown && list_marker(line).is_some() && !line.trim_start().starts_with('>');
        if sel.is_none() && !back && !item {
            if tabs {
                return self.insert("\t");
            }
            let before = &self.text[self.line_start(self.cursor)..self.cursor];
            let col = crate::wrap::advance(0, before, self.tab());
            return self.insert(&" ".repeat(size - col % size));
        }
        let Range { start, end } = self.selected_lines();
        let block: String = self.text[start..end]
            .split('\n')
            .map(|line| {
                if !back {
                    return if line.is_empty() {
                        String::new()
                    } else {
                        let unit = self.indent_unit();
                        format!("{unit}{line}")
                    };
                }
                if let Some(rest) = line.strip_prefix('\t') {
                    return rest.to_string();
                }
                let spaces = line.chars().take(size).take_while(|c| *c == ' ').count();
                line[spaces..].to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        if block == self.text[start..end] {
            return;
        }
        let new_end = start + block.len();
        let had_selection = sel.is_some();
        let cursor_in_line = self.cursor;
        self.apply(start..end, &block, Kind::Other);
        if had_selection {
            self.select(start..new_end);
        } else {
            // One line: the caret keeps its place in the text, so it moves with the indent that was added or removed.
            let delta = block.len() as isize - (end - start) as isize;
            self.set_cursor((cursor_in_line as isize + delta).max(start as isize) as usize, false);
        }
    }

    /// The whole lines the selection (or the caret) touches, without the last line break.
    pub fn selected_lines(&self) -> Range<usize> {
        let at = self.selection().unwrap_or(self.cursor..self.cursor);
        // A selection that ends at the start of a line does not include that line.
        let end = if at.end > at.start && self.text[..at.end].ends_with('\n') {
            at.end - 1
        } else {
            at.end
        };
        self.line_start(at.start)..self.line_end(end)
    }

    /// Puts `with` over whole lines as one undo step and selects it. Nothing happens when it is the same text.
    pub fn replace_lines(&mut self, range: Range<usize>, with: &str) {
        if self.read_only {
            return;
        }
        if self.text[range.clone()] == *with {
            return;
        }
        let new = range.start..range.start + with.len();
        self.apply(range, with, Kind::Other);
        self.select(new);
    }

    /// Swaps the selected lines with the one above or below, selection included.
    pub fn move_lines(&mut self, up: bool) {
        if self.read_only {
            return;
        }
        let Range { start, end } = self.selected_lines();
        let len = self.text.len();
        // The empty line after the last line break is not one to swap with, or the file would lose that break.
        if (up && (start == 0 || start == len)) || (!up && end + 1 >= len) {
            return;
        }
        let (anchor, cursor) = (self.anchor, self.cursor);
        let block = self.text[start..end].to_string();
        let (range, new, by) = if up {
            let above = self.line_start(start - 1);
            let other = &self.text[above..start - 1];
            (above..end, format!("{block}\n{other}"), -((start - above) as isize))
        } else {
            let below = self.line_end(end + 1);
            let other = &self.text[end + 1..below];
            (start..below, format!("{other}\n{block}"), (below - end) as isize)
        };
        self.apply(range, &new, Kind::Other);
        let moved = |at: usize| at.saturating_add_signed(by).min(self.text.len());
        (self.anchor, self.cursor) = (moved(anchor), moved(cursor));
        if let Some(edit) = self.undo.last_mut() {
            edit.after = (self.anchor, self.cursor);
        }
    }

    /// What a save may be asked to fix: spaces and tabs at the ends of lines, and a missing last line break. One undo
    /// step over the part that changed; the caret stays on its line.
    pub fn tidy(&mut self, trim: bool, final_newline: bool) {
        if self.read_only {
            return;
        }
        let mut new = if trim {
            let lines: Vec<&str> = self.text.split('\n').map(|l| l.trim_end_matches([' ', '\t'])).collect();
            lines.join("\n")
        } else {
            self.text.clone()
        };
        if final_newline && !new.is_empty() && !new.ends_with('\n') {
            new.push('\n');
        }
        self.replace_all(new);
    }

    /// Puts `new` in place of the whole text as one undo step; the caret stays on its line and column.
    pub fn replace_all(&mut self, new: String) {
        if self.read_only || new == self.text {
            return;
        }
        let (start, end) = changed_part(&self.text, &new);
        let (line, col) = self.line_col(self.cursor);
        self.apply(start..self.text.len() - end, &new[start..new.len() - end], Kind::Other);
        let at = self.text.split_inclusive('\n').take(line - 1).map(str::len).sum();
        let within = &self.text[at..self.line_end(at)];
        let offset = within.char_indices().nth(col - 1).map_or(within.len(), |(i, _)| i);
        self.set_cursor(at + offset, false);
    }

    /// Everything edited until `end_group` is one undo step, however much it was, and does not push older steps out.
    pub fn begin_group(&mut self) -> Group {
        Group {
            undo: std::mem::take(&mut self.undo),
            text: self.text.clone(),
            before: (self.anchor, self.cursor),
        }
    }

    pub fn end_group(&mut self, group: Group) {
        self.undo = group.undo;
        if self.text == group.text {
            return;
        }
        let (start, end) = changed_part(&group.text, &self.text);
        self.undo.push(Edit {
            at: start,
            removed: group.text[start..group.text.len() - end].to_string(),
            inserted: self.text[start..self.text.len() - end].to_string(),
            before: group.before,
            after: (self.anchor, self.cursor),
            kind: Kind::Other,
        });
        trim_undo(&mut self.undo);
    }

    /// Sorts the selected lines, ignoring case.
    pub fn sort_lines(&mut self) {
        let range = self.selected_lines();
        let mut lines: Vec<&str> = self.text[range.clone()].split('\n').collect();
        lines.sort_by_cached_key(|l| l.to_lowercase());
        let sorted = lines.join("\n");
        self.replace_lines(range, &sorted);
    }

    /// Changes the case of the selection, or of the word at the caret: `upper`, `lower`, `title`, `sentence`, `toggle`.
    pub fn change_case(&mut self, how: &str) {
        if self.read_only {
            return;
        }
        let range = self.selection().unwrap_or_else(|| self.word_at(self.cursor));
        let new = case_of(&self.text[range.clone()], how);
        if new == self.text[range.clone()] {
            return;
        }
        let start = range.start;
        let end = start + new.len();
        self.apply(range, &new, Kind::Other);
        self.select(start..end);
    }

    /// Takes the selection out for Cut; None when nothing is selected.
    pub fn cut(&mut self) -> Option<String> {
        let range = self.selection()?;
        let text = self.text[range.clone()].to_string();
        if !self.read_only {
            self.apply(range, "", Kind::Other);
        }
        Some(text)
    }

    pub fn undo(&mut self) -> bool {
        let Some(e) = self.undo.pop() else { return false };
        self.text.replace_range(e.at..e.at + e.inserted.len(), &e.removed);
        (self.anchor, self.cursor) = e.before;
        self.want_col = None;
        self.dirty = self.saved != Some(hash(&self.text));
        self.revision += 1;
        self.redo.push(e);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(e) = self.redo.pop() else { return false };
        self.text.replace_range(e.at..e.at + e.removed.len(), &e.inserted);
        (self.anchor, self.cursor) = e.after;
        self.want_col = None;
        self.dirty = self.saved != Some(hash(&self.text));
        self.revision += 1;
        self.undo.push(e);
        true
    }
}

fn hash(text: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// An ordered item's indent, number and delimiter.
fn ordered(line: &str) -> Option<(&str, u64, &str)> {
    let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent_len..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=9).contains(&digits) || !matches!(rest[digits..].chars().next(), Some('.' | ')')) {
        return None;
    }
    Some((
        &line[..indent_len],
        rest[..digits].parse().ok()?,
        &rest[digits..digits + 1],
    ))
}

/// The list or quote marker at the start of `line`: its length in bytes (indent included) and the marker the next line
/// starts with.
fn list_marker(line: &str) -> Option<(usize, String)> {
    let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
    let (indent, rest) = line.split_at(indent_len);
    let task = |bullet: &str| {
        ["[ ] ", "[x] ", "[X] "]
            .iter()
            .find(|t| rest[bullet.len()..].starts_with(**t))
            .map(|t| (bullet.len() + t.len(), format!("{indent}{bullet}[ ] ")))
    };
    for bullet in ["- ", "* ", "+ "] {
        if rest.starts_with(bullet) {
            let (len, next) = task(bullet).unwrap_or((bullet.len(), format!("{indent}{bullet}")));
            return Some((indent_len + len, next));
        }
    }
    if rest.starts_with("> ") {
        return Some((indent_len + 2, format!("{indent}> ")));
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits)
        && matches!(rest[digits..].chars().next(), Some('.' | ')'))
        && rest[digits + 1..].starts_with(' ')
    {
        let n: u64 = rest[..digits].parse().ok()?;
        let delim = &rest[digits..digits + 1];
        return Some((indent_len + digits + 2, format!("{indent}{}{delim} ", n + 1)));
    }
    None
}

/// `text` in the case `how` asks for (see `Buffer::change_case`); an unknown `how` leaves it as it is.
pub fn case_of(text: &str, how: &str) -> String {
    match how {
        "upper" => return text.to_uppercase(),
        "lower" => return text.to_lowercase(),
        _ => {}
    }
    let mut out = String::with_capacity(text.len());
    // Title: the last character was not part of a word. Sentence: a sentence is about to start.
    let (mut prev, mut pending) = (' ', true);
    for c in text.chars() {
        let word_start = !prev.is_alphanumeric() && prev != '\'' && prev != '’';
        match how {
            "title" if word_start => out.extend(c.to_uppercase()),
            "sentence" if pending && c.is_alphanumeric() => {
                out.extend(c.to_uppercase());
                pending = false;
            }
            "toggle" if c.is_lowercase() => out.extend(c.to_uppercase()),
            "toggle" => out.extend(c.to_lowercase()),
            _ => out.push(c),
        }
        if matches!(c, '\n' | '.' | '!' | '?') {
            pending = true;
        }
        prev = c;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_keeps_what_fits_and_always_the_newest() {
        let step = |bytes: usize| Edit {
            at: 0,
            removed: String::new(),
            inserted: "x".repeat(bytes),
            before: (0, 0),
            after: (0, 0),
            kind: Kind::Other,
        };
        let sizes = |undo: &[Edit]| undo.iter().map(|e| e.inserted.len()).collect::<Vec<_>>();
        let half = MAX_UNDO_BYTES / 2;
        let mut undo = vec![step(1), step(half), step(half)];
        trim_undo(&mut undo);
        assert_eq!(sizes(&undo), [half, half]);
        undo.push(step(MAX_UNDO_BYTES + 1));
        trim_undo(&mut undo);
        assert_eq!(sizes(&undo), [MAX_UNDO_BYTES + 1]);
        let mut many: Vec<Edit> = (0..=MAX_UNDO).map(|_| step(1)).collect();
        trim_undo(&mut many);
        assert_eq!(many.len(), MAX_UNDO);
    }

    fn counted(text: &str) -> [usize; 6] {
        let s = stats(text);
        [s.lines, s.words, s.chars, s.chars_no_spaces, s.paragraphs, s.bytes]
    }

    #[test]
    fn statistics() {
        assert_eq!(counted(""), [1, 0, 0, 0, 0, 0]);
        assert_eq!(counted("# Título\n\n- um | dois\nfim\n"), [5, 4, 26, 18, 2, 27]);
        assert_eq!(selection_stats("a\nb\nc\n").lines, 3);
        assert_eq!(selection_stats("a\nb").lines, 2);
    }

    fn at(text: &str, cursor: usize) -> Buffer {
        let mut b = Buffer::new(text);
        b.set_cursor(cursor, false);
        b
    }

    #[test]
    fn case_changes() {
        let s = "hello wORLD. don't go!\n- item ßa";
        assert_eq!(case_of(s, "upper"), "HELLO WORLD. DON'T GO!\n- ITEM SSA");
        assert_eq!(case_of(s, "lower"), "hello world. don't go!\n- item ßa");
        assert_eq!(case_of(s, "title"), "Hello WORLD. Don't Go!\n- Item SSa");
        assert_eq!(case_of(s, "sentence"), "Hello wORLD. Don't go!\n- Item ßa");
        assert_eq!(case_of("aÉ", "toggle"), "Aé");
        // The word at the caret, one undo step, and a read-only text is left alone.
        let mut b = at("one two", 5);
        b.change_case("upper");
        assert_eq!(b.text(), "one TWO");
        assert!(b.undo());
        assert_eq!(b.text(), "one two");
        let mut r = at("one", 1);
        r.read_only = true;
        r.change_case("upper");
        assert_eq!(r.text(), "one");
    }

    #[test]
    fn sorting_takes_whole_lines_ignores_case_and_undoes_in_one_step() {
        let text = "b\nA\na\nz\n";
        let mut b = at(text, 0);
        // Ends at the start of "z", which stays where it is.
        b.select(0..6);
        b.sort_lines();
        assert_eq!(b.text(), "A\na\nb\nz\n");
        assert_eq!(b.selection(), Some(0..5));
        assert!(b.undo());
        assert_eq!(b.text(), text);
        let mut sorted = at("a\nb", 0);
        sorted.select_all();
        sorted.sort_lines();
        assert!(!sorted.is_dirty());
    }

    #[test]
    fn typing_inserts_at_the_caret_and_replaces_a_selection() {
        let mut b = at("hello world", 5);
        b.insert("!");
        assert_eq!((b.text(), b.cursor()), ("hello! world", 6));
        b.select(0..5);
        b.insert("bye");
        assert_eq!((b.text(), b.cursor()), ("bye! world", 3));
    }

    #[test]
    fn line_endings_are_normalized_on_load_and_paste() {
        assert_eq!(Buffer::new("a\r\nb\rc").text(), "a\nb\nc");
        let mut b = Buffer::new("");
        b.insert("x\r\ny");
        assert_eq!(b.text(), "x\ny");
    }

    #[test]
    fn backspace_and_delete_work_on_chars_not_bytes() {
        let mut b = at("aéb", 3);
        b.backspace(false);
        assert_eq!(b.text(), "ab");
        let mut b = at("aéb", 1);
        b.delete(false);
        assert_eq!(b.text(), "ab");
        let mut b = at("x", 0);
        b.backspace(false);
        b.set_cursor(1, false);
        b.delete(false);
        assert_eq!(b.text(), "x");
    }

    #[test]
    fn words_stop_at_the_classes() {
        let b = Buffer::new("foo_bar  baz.qux");
        assert_eq!(b.word_end(0), 7);
        assert_eq!(b.word_end(7), 12);
        assert_eq!(b.word_end(12), 13);
        assert_eq!(b.word_start(16), 13);
        assert_eq!(b.word_start(13), 12);
        assert_eq!(b.word_start(9), 0);
        assert_eq!(b.word_at(1), 0..7);
        assert_eq!(b.word_at(8), 7..9);
        assert_eq!(b.word_at(12), 12..13);
    }

    #[test]
    fn ctrl_backspace_deletes_the_word_before() {
        let mut b = at("one two  ", 9);
        b.backspace(true);
        assert_eq!(b.text(), "one ");
    }

    #[test]
    fn undo_takes_back_a_whole_typed_word_and_redo_puts_it_back() {
        let mut b = Buffer::new("");
        for c in "hello".chars() {
            b.insert(&c.to_string());
        }
        b.insert("\n");
        b.insert("x");
        assert!(b.undo());
        assert_eq!(b.text(), "hello\n");
        assert!(b.undo());
        assert_eq!(b.text(), "hello");
        assert!(b.undo());
        assert_eq!((b.text(), b.cursor()), ("", 0));
        assert!(!b.undo());
        assert!(b.redo() && b.redo());
        assert_eq!((b.text(), b.cursor()), ("hello\n", 6));
    }

    #[test]
    fn undo_takes_back_one_word_of_a_typed_sentence() {
        let mut b = Buffer::new("");
        for c in "one two".chars() {
            b.insert(&c.to_string());
        }
        assert!(b.undo());
        assert_eq!(b.text(), "one ");
        assert!(b.undo());
        assert_eq!(b.text(), "");
    }

    #[test]
    fn a_new_edit_clears_redo_and_runs_of_backspace_are_one_step() {
        let mut b = at("abcdef", 6);
        b.backspace(false);
        b.backspace(false);
        b.backspace(false);
        assert_eq!(b.text(), "abc");
        assert!(b.undo());
        assert_eq!((b.text(), b.cursor()), ("abcdef", 6));
        b.insert("z");
        assert!(!b.redo());
    }

    #[test]
    fn undo_restores_the_selection_that_was_replaced() {
        let mut b = Buffer::new("hello world");
        b.select(0..5);
        b.insert("bye");
        b.undo();
        assert_eq!((b.text(), b.selection()), ("hello world", Some(0..5)));
    }

    #[test]
    fn tab_on_a_list_item_nests_it_in_markdown_only() {
        for (text, markdown, want) in [
            ("- a\n- |", true, "- a\n    - |"),
            ("- a\n- b|c", true, "- a\n    - b|c"),
            ("1. a\n2. |", true, "1. a\n    2. |"),
            ("- [ ] |", true, "    - [ ] |"),
            ("> q|", true, "> q |"),
            ("- |", false, "-   |"),
        ] {
            let mut b = at(&text.replace('|', ""), text.find('|').unwrap());
            b.indent(false, markdown);
            let got = format!("{}|{}", &b.text()[..b.cursor()], &b.text()[b.cursor()..]);
            assert_eq!(got, want, "{text:?}");
        }
    }

    #[test]
    fn enter_keeps_the_indent() {
        let mut b = at("    code", 8);
        b.newline(true);
        assert_eq!(b.text(), "    code\n    ");
        assert_eq!(b.cursor(), 13);
    }

    #[test]
    fn enter_continues_lists_numbers_tasks_and_quotes() {
        for (line, next) in [
            ("- item", "\n- "),
            ("  * item", "\n  * "),
            ("3. item", "\n4. "),
            ("9) item", "\n10) "),
            ("- [x] done", "\n- [ ] "),
            ("> quote", "\n> "),
        ] {
            let mut b = at(line, line.len());
            b.newline(true);
            assert_eq!(b.text(), format!("{line}{next}"), "{line}");
        }
    }

    #[test]
    fn enter_in_a_numbered_list_fixes_the_numbers_below() {
        let mut b = at("1. a\n2. b\n3. c\n\n1. z", 4);
        b.newline(true);
        assert_eq!(b.text(), "1. a\n2. \n3. b\n4. c\n\n1. z");
        assert_eq!(b.cursor(), 8);
        let mut b = at("1. a\n   - x\n2. b", 4);
        b.newline(true);
        assert_eq!(b.text(), "1. a\n2. \n   - x\n3. b");
        assert!(b.undo());
        assert_eq!(b.text(), "1. a\n   - x\n2. b");
    }

    #[test]
    fn backspace_on_an_empty_item_removes_the_line() {
        let mut b = at("- a\n- ", 6);
        assert!(b.backspace_item());
        assert_eq!(b.text(), "- a");
        let mut b = at("1. a\n2. \n3. c", 8);
        assert!(b.backspace_item());
        assert_eq!(b.text(), "1. a\n3. c");
        let mut b = at("- a", 3);
        assert!(!b.backspace_item());
    }

    #[test]
    fn enter_in_a_list_numbered_all_one_repeats_it() {
        for (text, caret, want) in [
            ("1. a\n1. b\n1. c", 4, "1. a\n1. \n1. b\n1. c"),
            ("1. a\n1. b", 9, "1. a\n1. b\n1. "),
            ("1. a\n2. b\n2. c", 9, "1. a\n2. b\n3. \n4. c"),
        ] {
            let mut b = at(text, caret);
            b.newline(true);
            assert_eq!(b.text(), want);
        }
    }

    #[test]
    fn enter_on_an_empty_item_ends_the_list() {
        let mut b = at("- a\n- ", 6);
        b.newline(true);
        assert_eq!(b.text(), "- a\n");
        let mut b = at("1. ", 3);
        b.newline(true);
        assert_eq!(b.text(), "");
    }

    #[test]
    fn enter_inside_the_marker_or_in_plain_text_only_keeps_the_indent() {
        let mut b = at("- item", 1);
        b.newline(true);
        assert_eq!(b.text(), "-\n item");
        let mut b = at("1.5 apples", 10);
        b.newline(true);
        assert_eq!(b.text(), "1.5 apples\n");
    }

    #[test]
    fn enter_in_the_middle_of_an_item_splits_it() {
        // Offset 4 is right after "ab": the space before "cd" moves to the new item.
        let mut b = at("- ab cd", 4);
        b.newline(true);
        assert_eq!(b.text(), "- ab\n-  cd");
    }

    #[test]
    fn tab_pads_to_the_next_stop_and_shift_tab_takes_it_back() {
        let mut b = at("ab", 2);
        b.indent(false, false);
        assert_eq!(b.text(), "ab  ");
        let mut b = at("    x", 5);
        b.indent(true, false);
        assert_eq!((b.text(), b.cursor()), ("x", 1));
        let mut b = at("\tx", 2);
        b.indent(true, false);
        assert_eq!(b.text(), "x");
    }

    #[test]
    fn the_indent_preference_counts_only_when_the_text_does_not_say() {
        for (text, after) in [("", "\t"), ("    a\n", "    a\n    ")] {
            let mut b = at(text, text.len());
            b.default_tabs = true;
            b.indent(false, false);
            assert_eq!(b.text(), after);
        }
    }

    #[test]
    fn tab_on_a_selection_indents_every_line_and_keeps_it_selected() {
        let mut b = Buffer::new("a\n\nb\nc");
        b.select(0..4);
        b.indent(false, false);
        assert_eq!(b.text(), "    a\n\n    b\nc");
        assert_eq!(b.selection(), Some(0..12));
        b.indent(true, false);
        assert_eq!(b.text(), "a\n\nb\nc");
        assert!(b.undo());
        assert_eq!(b.text(), "    a\n\n    b\nc");
    }

    #[test]
    fn a_selection_ending_at_a_line_start_does_not_indent_that_line() {
        let mut b = Buffer::new("a\nb\nc");
        b.select(0..4);
        b.indent(false, false);
        assert_eq!(b.text(), "    a\n    b\nc");
    }

    #[test]
    fn cut_returns_the_selection_and_removes_it() {
        let mut b = Buffer::new("hello world");
        b.select(5..11);
        assert_eq!(b.cut().as_deref(), Some(" world"));
        assert_eq!(b.text(), "hello");
        assert_eq!(b.cut(), None);
    }

    #[test]
    fn dirty_follows_edits_until_saved() {
        let mut b = Buffer::new("x");
        assert!(!b.is_dirty());
        b.insert("y");
        assert!(b.is_dirty());
        b.mark_saved();
        assert!(!b.is_dirty());
        b.undo();
        assert!(b.is_dirty());
        b.redo();
        assert!(!b.is_dirty());
    }

    #[test]
    fn line_and_column_count_from_one_in_chars() {
        let b = Buffer::new("ab\ncé\n\nx");
        assert_eq!(b.line_col(0), (1, 1));
        assert_eq!(b.line_col(2), (1, 3));
        assert_eq!(b.line_col(6), (2, 3), "after the two-byte é");
        assert_eq!(b.line_col(7), (3, 1));
        assert_eq!(b.line_col(b.text().len()), (4, 2));
    }

    #[test]
    fn quotes_and_brackets_go_around_the_selection() {
        for (typed, want) in [
            ("\"", "\"abc\""),
            ("'", "'abc'"),
            ("`", "`abc`"),
            ("(", "(abc)"),
            (")", "(abc)"),
            ("{", "{abc}"),
            ("}", "{abc}"),
            ("[", "[abc]"),
            ("]", "[abc]"),
        ] {
            let mut b = Buffer::new("abc");
            b.select_all();
            assert!(b.surround(typed));
            assert_eq!((b.text(), b.selection()), (want, Some(1..4)));
            b.undo();
            assert_eq!((b.text(), b.selection()), ("abc", Some(0..3)));
        }
        let mut b = Buffer::new("€abc");
        assert!(!b.surround("("), "nothing selected");
        b.select(3..6);
        assert!(!b.surround("x"));
        assert!(b.surround("`"), "a multi-byte character before the selection");
        assert_eq!(b.text(), "€`abc`");
        b.read_only = true;
        assert!(b.surround("("));
        assert_eq!(b.text(), "€`abc`");
    }

    #[test]
    fn a_blank_selection_is_not_wrapped() {
        for blank in [" ", "  \t", "\n"] {
            let mut b = Buffer::new(blank);
            b.select_all();
            assert!(!b.surround("["));
            b.insert("[");
            assert_eq!((b.text(), b.cursor()), ("[", 1));
        }
    }

    #[test]
    fn three_backticks_make_a_fence() {
        for selected in ["abc", "abc\n"] {
            let mut b = Buffer::new(selected);
            b.select_all();
            for _ in 0..3 {
                b.surround("`");
            }
            assert_eq!((b.text(), b.cursor(), b.selection()), ("```\nabc\n```", 3, None));
        }
    }

    #[test]
    fn brackets_and_quotes_come_in_pairs() {
        // What the editor does with typed characters; `|` is the caret.
        let typed = |keys: &str| {
            let mut b = Buffer::new("");
            for c in keys.chars() {
                let s = c.to_string();
                match c {
                    '<' => b.backspace(false),
                    _ if b.surround(&s) => {}
                    _ => b.insert(&s),
                }
            }
            format!("{}|{}", &b.text()[..b.cursor()], &b.text()[b.cursor()..])
        };
        for (keys, want) in [
            ("(", "(|)"),
            ("{[\"", "{[\"|\"]}"),
            ("f()", "f()|"),
            ("\"a\"", "\"a\"|"),
            ("don't", "don't|"),
            ("(<", "|"),
            (")", ")|"),
            ("`", "`|`"),
            ("``", "``|"),
            ("```", "```|\n```"),
            ("  ```", "  ```|\n  ```"),
            ("a ```", "a ```|"),
        ] {
            assert_eq!(typed(keys), want, "{keys}");
        }
    }

    #[test]
    fn line_helpers() {
        let b = Buffer::new("ab\ncd\n");
        assert_eq!((b.line_start(4), b.line_end(4)), (3, 5));
        assert_eq!(b.line_range(4), 3..6);
        assert_eq!(b.line_range(6), 6..6);
    }
}
