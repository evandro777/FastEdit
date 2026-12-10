//! Soft wrap of a monospace text into visual rows, the same way Slint's TextInput breaks it (UAX #14 break
//! opportunities, trailing spaces hang past the edge, a word longer than a row breaks anywhere). The editor draws its
//! colored text itself, so these rows must match the ones Slint lays out under it.
//! shortcut: a tab goes to the next multiple of the tab width and every other char takes its `unicode-width` columns
//! (emoji, CJK: 2; combining marks: 0), so a fallback font that disagrees with that table can still drift.
use std::ops::Range;

use unicode_linebreak::linebreaks;
use unicode_width::UnicodeWidthChar;

/// The tab width when neither Preferences nor `.editorconfig` says another.
pub const TAB: usize = 4;

/// The columns `c` takes when it starts at column `col` of its visual row, with tab stops every `tab` (at least 1).
pub fn width(c: char, col: usize, tab: usize) -> usize {
    if c == '\t' {
        tab - col % tab
    } else {
        c.width().unwrap_or(1)
    }
}

/// The column after `s`, which starts at column `col`.
pub fn advance(col: usize, s: &str, tab: usize) -> usize {
    s.chars().fold(col, |col, c| col + width(c, col, tab))
}

/// The columns the continuation rows of a Markdown line are indented by, so they start under its text: past its
/// leading blanks, quote marks, list marker and task box. 0 when that would take more than half the row.
/// shortcut: judged per line, so list- or quote-like lines inside a code fence hang too; when someone minds it.
fn hang(line: &str, cols: usize, tab: usize) -> usize {
    let blank = [' ', '\t'];
    let mut rest = line.trim_start_matches(blank);
    while let Some(r) = rest.strip_prefix('>') {
        rest = r.trim_start_matches(blank);
    }
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let marker = if digits > 0 {
        rest[digits..]
            .strip_prefix(". ")
            .or_else(|| rest[digits..].strip_prefix(") "))
    } else {
        ["- ", "* ", "+ "].iter().find_map(|m| rest.strip_prefix(m))
    };
    if let Some(r) = marker {
        rest = ["[ ] ", "[x] ", "[X] "]
            .iter()
            .find_map(|b| r.strip_prefix(b))
            .unwrap_or(r);
    }
    let hang = advance(0, &line[..line.len() - rest.len()], tab);
    if hang > cols / 2 { 0 } else { hang }
}

/// Byte ranges (relative to `line`) of the visual rows of one line without `\n`. An empty line is one empty row.
/// Rows after the first have `hang` columns less room.
pub fn visual_rows(line: &str, cols: usize, hang: usize, tab: usize) -> Vec<Range<usize>> {
    let full = cols.max(1);
    let mut cols = full;
    let next = full.saturating_sub(hang).max(1);
    let mut rows = Vec::new();
    let (mut start, mut col, mut seg_start) = (0, 0, 0);
    for (end, _) in linebreaks(line) {
        let seg = &line[seg_start..end];
        let body = seg.trim_end_matches([' ', '\n']);
        // The word does not fit what is left of this row: it moves to the next one whole (if it fits there at all).
        if col > 0 && advance(col, body, tab) > cols {
            rows.push(start..seg_start);
            start = seg_start;
            col = 0;
            cols = next;
        }
        for (i, c) in seg.char_indices() {
            let at = seg_start + i;
            // Trailing spaces hang: they never start a new row.
            if i < body.len() && col > 0 && col + width(c, col, tab) > cols {
                rows.push(start..at);
                start = at;
                col = 0;
                cols = next;
            }
            col += width(c, col, tab);
        }
        seg_start = end;
    }
    rows.push(start..line.len());
    rows
}

/// The rows of a whole text, kept between edits so typing only re-wraps the lines that changed.
#[derive(Default)]
pub struct Wrapped {
    text: String,
    cols: usize,
    /// The tab width asked for; 0 until then, which is `TAB`.
    tab: usize,
    /// Continuation rows are indented (`hang`): Markdown only.
    hanging: bool,
    /// Per line: its byte offset in `text`, its rows relative to that offset, its width in columns unwrapped and the
    /// indent of its continuation rows.
    lines: Vec<(usize, Vec<Range<usize>>, usize, usize)>,
    /// `first_row[i]` is the visual row where line `i` starts; the last entry is the total.
    first_row: Vec<usize>,
    /// The first line whose text differs from before the last `update` (the line count when nothing changed).
    changed_from: usize,
}

/// One visual row: the line it belongs to, whether it is that line's first or last row, and its bytes in the whole text.
pub struct Row {
    pub row: usize,
    pub line: usize,
    pub first: bool,
    pub last: bool,
    pub bytes: Range<usize>,
    /// The columns left empty before the row's text. Tab stops are counted from after them.
    pub indent: usize,
}

impl Wrapped {
    /// The longest line in columns: how wide the text is when it does not wrap.
    pub fn max_line_chars(&self) -> usize {
        self.lines.iter().map(|l| l.2).max().unwrap_or(0)
    }

    /// How many lines the text has (an empty text has one).
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn total_rows(&self) -> usize {
        self.first_row.last().copied().unwrap_or(0)
    }

    pub fn changed_from(&self) -> usize {
        self.changed_from
    }

    pub fn tab(&self) -> usize {
        if self.tab == 0 { TAB } else { self.tab }
    }

    /// Takes effect at the next `update`, which then wraps every line again.
    pub fn set_tab(&mut self, tab: usize) {
        if tab != self.tab() {
            self.tab = tab;
            self.cols = 0;
        }
    }

    /// Takes effect at the next `update`, like `set_tab`.
    pub fn set_hanging(&mut self, on: bool) {
        if on != self.hanging {
            self.hanging = on;
            self.cols = 0;
        }
    }

    /// The bytes of line `line` without its line ending.
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let start = self.lines[line].0;
        start..self.lines.get(line + 1).map_or(self.text.len(), |next| next.0 - 1)
    }

    /// Re-wraps after an edit or a change of width. Lines equal to the old ones at the start and at the end are kept.
    pub fn update(&mut self, text: &str, cols: usize) {
        let cols = cols.max(1);
        let tab = self.tab();
        let old = std::mem::take(&mut self.text);
        let old_lines = std::mem::take(&mut self.lines);
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_at = |t: &'_ str, s: &[usize], i: usize| -> std::ops::Range<usize> {
            s[i]..s.get(i + 1).map_or(t.len(), |n| n - 1)
        };
        let old_starts: Vec<usize> = old_lines.iter().map(|l| l.0).collect();
        let max = old_lines.len().min(starts.len());
        let (mut head, mut tail) = (0, 0);
        while head < max && old[line_at(&old, &old_starts, head)] == text[line_at(text, &starts, head)] {
            head += 1;
        }
        while tail < max - head
            && old[line_at(&old, &old_starts, old_lines.len() - 1 - tail)]
                == text[line_at(text, &starts, starts.len() - 1 - tail)]
        {
            tail += 1;
        }
        // What the colors depend on: the text only, so a change of width leaves it alone.
        self.changed_from = head;
        // A new width (of the window or of a tab) wraps every line again.
        if cols != self.cols {
            (head, tail) = (0, 0);
        }
        let mut lines = Vec::with_capacity(starts.len());
        let mut old_iter = old_lines.into_iter();
        lines.extend(old_iter.by_ref().take(head));
        let skipped = old_starts.len() - head - tail;
        old_iter.by_ref().take(skipped).for_each(drop);
        for i in head..starts.len() - tail {
            let line = &text[line_at(text, &starts, i)];
            let hang = if self.hanging { hang(line, cols, tab) } else { 0 };
            lines.push((0, visual_rows(line, cols, hang, tab), advance(0, line, tab), hang));
        }
        lines.extend(old_iter);
        let mut first_row = Vec::with_capacity(lines.len() + 1);
        let mut total = 0;
        for (i, line) in lines.iter_mut().enumerate() {
            line.0 = starts[i];
            first_row.push(total);
            total += line.1.len();
        }
        first_row.push(total);
        self.text = text.to_string();
        self.cols = cols;
        self.lines = lines;
        self.first_row = first_row;
    }

    /// The rows `from..to` (clamped to the text).
    pub fn rows(&self, from: usize, to: usize) -> impl Iterator<Item = Row> + '_ {
        let to = to.min(self.total_rows());
        let from = from.min(to);
        let first_line = self.first_row.partition_point(|&r| r <= from).saturating_sub(1);
        self.lines
            .iter()
            .enumerate()
            .skip(first_line)
            .flat_map(move |(line, (start, rows, _, hang))| {
                let base = self.first_row[line];
                rows.iter().enumerate().map(move |(i, r)| Row {
                    row: base + i,
                    line,
                    first: i == 0,
                    last: i + 1 == rows.len(),
                    bytes: start + r.start..start + r.end,
                    indent: if i == 0 { 0 } else { *hang },
                })
            })
            .skip_while(move |r| r.row < from)
            .take_while(move |r| r.row < to)
    }

    /// Visual row and column (on screen, so a tab counts its width) of a byte offset, for the caret.
    pub fn locate(&self, offset: usize) -> (usize, usize) {
        if self.lines.is_empty() {
            return (0, 0);
        }
        let line = self.lines.partition_point(|l| l.0 <= offset).saturating_sub(1);
        let (start, rows, _, hang) = &self.lines[line];
        let rel = offset - start;
        let i = rows.partition_point(|r| r.end <= rel).min(rows.len() - 1);
        let to = start + rel.max(rows[i].start);
        let indent = if i == 0 { 0 } else { *hang };
        let col = indent + advance(0, &self.text[start + rows[i].start..to], self.tab());
        (self.first_row[line] + i, col)
    }

    /// The byte offset of screen column `col` of visual row `row`; both are clamped to the text, and a column inside a
    /// tab goes to its nearer edge. The end of a row that another row follows is not offered: that place is column 0 of
    /// the next row.
    pub fn offset_at(&self, row: usize, col: usize) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let row = row.min(self.total_rows() - 1);
        let line = self.first_row.partition_point(|&r| r <= row).saturating_sub(1);
        let (start, rows, _, hang) = &self.lines[line];
        let i = row - self.first_row[line];
        let col = col.saturating_sub(if i == 0 { 0 } else { *hang });
        let at = start + rows[i].start;
        let slice = &self.text[at..start + rows[i].end];
        let last_row = i + 1 == rows.len();
        let mut x = 0;
        for (b, c) in slice.char_indices() {
            let w = width(c, x, self.tab());
            if col < x + w {
                let after = b + c.len_utf8();
                let past = col - x > w / 2 && (last_row || after < slice.len());
                return at + if past { after } else { b };
            }
            x += w;
        }
        if last_row {
            at + slice.len()
        } else {
            at + slice.char_indices().next_back().map_or(0, |(b, _)| b)
        }
    }

    /// The parts of the selection `sel` that fall on rows `from..to`, as (row, first column, columns). A line break inside
    /// the selection is one column wide, so a selected empty line still shows.
    pub fn selection_rects(&self, sel: Range<usize>, from: usize, to: usize) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        // A caret is not a selection.
        if sel.start >= sel.end {
            return out;
        }
        for r in self.rows(from, to) {
            let Range { start: rs, end: re } = r.bytes;
            let newline = r.last && re < self.text.len() && sel.start <= re && sel.end > re;
            if !(newline || sel.end > rs && sel.start < re) {
                continue;
            }
            let (s, e) = (sel.start.clamp(rs, re), sel.end.clamp(rs, re));
            let col = advance(0, &self.text[rs..s], self.tab());
            let end = advance(col, &self.text[s..e], self.tab());
            out.push((r.row, r.indent + col, end - col + usize::from(newline)));
        }
        out
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_chars_take_two_columns() {
        assert_eq!(advance(0, "## 👣 a", TAB), 7);
        assert_eq!(advance(0, "e\u{301}", TAB), 1);
    }

    fn rows(line: &str, cols: usize) -> Vec<&str> {
        visual_rows(line, cols, 0, TAB).into_iter().map(|r| &line[r]).collect()
    }

    #[test]
    fn markdown_continuation_rows_hang_under_the_text() {
        assert_eq!(hang("- [ ] task", 40, TAB), 6);
        assert_eq!(
            (
                hang("  12. x", 40, TAB),
                hang("> > q", 40, TAB),
                hang("plain -x", 40, TAB)
            ),
            (6, 4, 0)
        );
        assert_eq!(hang("- narrow", 3, TAB), 0);
        let mut w = Wrapped::default();
        w.set_hanging(true);
        w.update("- aaa bbb ccc", 8);
        let got: Vec<_> = w.rows(0, 9).map(|r| (r.indent, &w.text()[r.bytes])).collect();
        assert_eq!(got, [(0, "- aaa "), (2, "bbb "), (2, "ccc")]);
        for offset in 0..=w.text().len() {
            let (row, col) = w.locate(offset);
            assert_eq!(w.offset_at(row, col), offset, "offset {offset}");
        }
        assert_eq!(w.offset_at(1, 0), 6, "a click in the indent is the row's start");
        assert_eq!(w.selection_rects(6..9, 0, 9), [(1, 2, 3)]);
    }

    #[test]
    fn short_line_is_one_row_and_empty_line_is_one_empty_row() {
        assert_eq!(rows("hello", 10), ["hello"]);
        assert_eq!(rows("", 10), [""]);
    }

    #[test]
    fn words_move_whole_to_the_next_row() {
        assert_eq!(rows("aaa bbb ccc", 6), ["aaa ", "bbb ", "ccc"]);
        // "aaa bbb" is exactly 7 columns and the space after it hangs.
        assert_eq!(rows("aaa bbb ccc", 7), ["aaa bbb ", "ccc"]);
    }

    #[test]
    fn a_word_that_just_fits_stays_and_trailing_spaces_hang() {
        assert_eq!(rows("abcd   efgh", 4), ["abcd   ", "efgh"]);
        assert_eq!(rows("abcd", 4), ["abcd"]);
    }

    #[test]
    fn a_word_longer_than_a_row_breaks_anywhere_after_moving_to_its_own_row() {
        assert_eq!(rows("hi abcdefghij", 4), ["hi ", "abcd", "efgh", "ij"]);
        assert_eq!(rows("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn hyphens_and_slashes_are_break_opportunities() {
        assert_eq!(rows("a-b-c-d", 4), ["a-b-", "c-d"]);
    }

    #[test]
    fn rows_cover_the_whole_line_without_gaps() {
        let line = "The quick brown fox   jumps over the lazy dog, again and again — ééé";
        for cols in 1..30 {
            let r = visual_rows(line, cols, 0, TAB);
            assert_eq!(r.first().unwrap().start, 0);
            assert_eq!(r.last().unwrap().end, line.len());
            assert!(r.windows(2).all(|w| w[0].end == w[1].start), "cols {cols}");
        }
    }

    fn wrapped(text: &str, cols: usize) -> Wrapped {
        let mut w = Wrapped::default();
        w.update(text, cols);
        w
    }

    #[test]
    fn rows_are_numbered_across_lines() {
        let w = wrapped("aaa bbb\n\nccc", 4);
        assert_eq!(w.total_rows(), 4);
        let got: Vec<_> = w.rows(0, 99).map(|r| (r.line, r.first, &w.text()[r.bytes])).collect();
        assert_eq!(
            got,
            [(0, true, "aaa "), (0, false, "bbb"), (1, true, ""), (2, true, "ccc")]
        );
        let window: Vec<_> = w.rows(1, 3).map(|r| r.line).collect();
        assert_eq!(window, [0, 1]);
    }

    #[test]
    fn an_edit_gives_the_same_rows_as_wrapping_from_scratch() {
        let before = "one two three\nfour five six seven\neight\nnine ten";
        let edits = [
            "one two three\nfour FIVE six seven\neight\nnine ten",
            "one two three\nfour five six seven\nextra line here\neight\nnine ten",
            "one two three\nnine ten",
            "",
            "one two three\nfour five six seven\neight\nnine ten\n",
        ];
        for after in edits {
            let mut w = wrapped(before, 6);
            w.update(after, 6);
            let fresh = wrapped(after, 6);
            let a: Vec<_> = w.rows(0, 999).map(|r| (r.line, r.bytes)).collect();
            let b: Vec<_> = fresh.rows(0, 999).map(|r| (r.line, r.bytes)).collect();
            assert_eq!(a, b, "{after:?}");
            assert_eq!(w.total_rows(), fresh.total_rows());
            let longest = after.split('\n').map(|l| advance(0, l, TAB)).max().unwrap();
            assert_eq!(w.max_line_chars(), longest, "{after:?}");
        }
    }

    #[test]
    fn offset_at_is_the_inverse_of_locate_and_clamps() {
        let w = wrapped("aaa bbb\nccc\n\nddddd", 4);
        // Rows: "aaa " "bbb" | "ccc" | "" | "dddd" "d".
        for offset in [0, 2, 4, 6, 7, 8, 11, 12, 13, 16, 17, 18] {
            let (row, col) = w.locate(offset);
            assert_eq!(w.offset_at(row, col), offset, "offset {offset}");
        }
        // Past the end of a row: the end of the row, which for a wrapped row is its last char.
        assert_eq!(w.offset_at(0, 99), 3);
        assert_eq!(w.offset_at(1, 99), 7);
        assert_eq!(w.offset_at(99, 99), 18);
        assert_eq!(wrapped("", 4).offset_at(5, 5), 0);
    }

    #[test]
    fn selection_rects_cover_rows_and_line_breaks() {
        let w = wrapped("aaa bbb\n\nccc", 4);
        // Rows: "aaa " "bbb" | "" | "ccc". Select from the middle of "aaa" to the middle of "ccc".
        assert_eq!(
            w.selection_rects(1..10, 0, 9),
            [(0, 1, 3), (1, 0, 4), (2, 0, 1), (3, 0, 1)]
        );
        assert_eq!(w.selection_rects(5..6, 0, 9), [(1, 1, 1)]);
        assert!(w.selection_rects(3..3, 0, 9).is_empty());
        // Only the rows asked for.
        assert_eq!(w.selection_rects(0..12, 2, 3), [(2, 0, 1)]);
    }

    #[test]
    fn a_tab_goes_to_the_next_stop_everywhere() {
        let w = wrapped("\tab\tc", 80);
        assert_eq!(w.locate(1), (0, 4));
        assert_eq!(w.locate(4), (0, 8), "two letters and a tab reach the second stop");
        assert_eq!(w.max_line_chars(), 9);
        for offset in 0..=w.text().len() {
            let (row, col) = w.locate(offset);
            assert_eq!(w.offset_at(row, col), offset, "offset {offset}");
        }
        // A click inside a tab goes to the nearer edge.
        assert_eq!((w.offset_at(0, 1), w.offset_at(0, 3)), (0, 1));
        assert_eq!(w.selection_rects(0..2, 0, 1), [(0, 0, 5)]);
        // It takes room when wrapping, and no row is lost.
        assert_eq!(rows("ab\tcd", 4), ["ab\t", "cd"]);
        for cols in 1..10 {
            let r = visual_rows("\ta\t\tbb ccc\td", cols, 0, TAB);
            assert_eq!((r[0].start, r.last().unwrap().end), (0, 12), "cols {cols}");
            assert!(r.windows(2).all(|w| w[0].end == w[1].start), "cols {cols}");
        }
    }

    #[test]
    fn another_tab_width_wraps_and_locates_again() {
        let mut w = wrapped("\tab", 6);
        assert_eq!((w.total_rows(), w.locate(1)), (1, (0, 4)));
        w.set_tab(8);
        w.update("\tab", 6);
        assert_eq!((w.total_rows(), w.max_line_chars()), (2, 10));
        w.set_tab(2);
        w.update("\tab", 6);
        assert_eq!((w.total_rows(), w.locate(1), w.offset_at(0, 2)), (1, (0, 2), 1));
    }

    #[test]
    fn locate_gives_visual_row_and_column() {
        let w = wrapped("aaa bbb\nccc", 4);
        assert_eq!(w.locate(0), (0, 0));
        assert_eq!(w.locate(5), (1, 1));
        assert_eq!(w.locate(8), (2, 0));
        assert_eq!(w.locate(11), (2, 3));
    }
}
