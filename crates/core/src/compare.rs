//! A line diff of two texts, for the side-by-side compare. No window and no `git`, so any two texts (an unsaved tab, a
//! file outside the project) can be compared.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Same,
    /// A line on each side that replaces the other.
    Changed,
    /// Only on the left (the old text).
    Removed,
    /// Only on the right (the new text).
    Added,
}

/// One pair of lines: the line of each side (an index into `lines`), none where that side has a gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub kind: Kind,
}

/// One change: the lines of each side it covers. An empty range is where the other side's lines would go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub left: Range<usize>,
    pub right: Range<usize>,
}

/// Where each line of a text is, without its line end. A CRLF file and the LF blob of the same file then match, and a
/// missing last line break is not a difference.
pub fn spans(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let body = line.strip_suffix('\n').unwrap_or(line);
        out.push(start..start + body.strip_suffix('\r').unwrap_or(body).len());
        start = end;
    }
    out
}

pub fn lines(text: &str) -> Vec<&str> {
    spans(text).into_iter().map(|r| &text[r]).collect()
}

/// Most edits Myers looks for; the table of the steps taken grows with the square of it.
const MAX_EDITS: usize = 2000;

enum Op {
    Same(usize, usize),
    Del(usize),
    Add(usize),
}

/// Myers' O(ND) diff of two slices, as the steps from the start. None when they differ by more than `MAX_EDITS`.
fn myers(a: &[&str], b: &[&str]) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let cap = ((n + m) as usize).min(MAX_EDITS) as isize;
    let off = cap + 1;
    let mut v = vec![0isize; (2 * cap + 3) as usize];
    // `trace[d]` is the furthest x of each diagonal before round d, for the diagonals -d-1..=d+1.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'rounds: for d in 0..=cap {
        trace.push(v[(off - d - 1) as usize..=(off + d + 1) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let at = |k: isize| (off + k) as usize;
            let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                v[at(k + 1)]
            } else {
                v[at(k - 1)] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                (x, y) = (x + 1, y + 1);
            }
            v[at(k)] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'rounds;
            }
            k += 2;
        }
    }
    let d = found?;
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for round in (1..=d).rev() {
        let snap = &trace[round as usize];
        let get = |k: isize| snap[(k + round + 1) as usize];
        let k = x - y;
        let prev_k = if k == -round || (k != round && get(k - 1) < get(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let (px, py) = (get(prev_k), get(prev_k) - prev_k);
        while x > px && y > py {
            ops.push(Op::Same((x - 1) as usize, (y - 1) as usize));
            (x, y) = (x - 1, y - 1);
        }
        ops.push(if x == px {
            Op::Add(py as usize)
        } else {
            Op::Del(px as usize)
        });
        (x, y) = (px, py);
    }
    while x > 0 && y > 0 {
        ops.push(Op::Same((x - 1) as usize, (y - 1) as usize));
        (x, y) = (x - 1, y - 1);
    }
    ops.reverse();
    Some(ops)
}

pub fn rows(old: &str, new: &str) -> Vec<Row> {
    let (a, b) = (lines(old), lines(new));
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ma, mb) = (&a[start..a.len() - end], &b[start..b.len() - end]);

    let mut ops: Vec<Op> = (0..start).map(|i| Op::Same(i, i)).collect();
    match myers(ma, mb) {
        Some(middle) => ops.extend(middle.into_iter().map(|op| match op {
            Op::Same(i, j) => Op::Same(start + i, start + j),
            Op::Del(i) => Op::Del(start + i),
            Op::Add(j) => Op::Add(start + j),
        })),
        None => {
            // shortcut: past `MAX_EDITS` differences the middle shows as all removed then all added; use a
            // linear-space Myers if people compare files that different.
            ops.extend((0..ma.len()).map(|i| Op::Del(start + i)));
            ops.extend((0..mb.len()).map(|j| Op::Add(start + j)));
        }
    }
    ops.extend((0..end).map(|k| Op::Same(a.len() - end + k, b.len() - end + k)));

    // A run of removals and additions between two equal lines is shown side by side, row by row.
    let mut out = Vec::with_capacity(ops.len());
    let (mut dels, mut adds): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    let flush = |out: &mut Vec<Row>, dels: &mut Vec<usize>, adds: &mut Vec<usize>| {
        for k in 0..dels.len().max(adds.len()) {
            let (left, right) = (dels.get(k).copied(), adds.get(k).copied());
            let kind = match (left, right) {
                (Some(_), Some(_)) => Kind::Changed,
                (Some(_), None) => Kind::Removed,
                _ => Kind::Added,
            };
            out.push(Row { left, right, kind });
        }
        dels.clear();
        adds.clear();
    };
    for op in ops {
        match op {
            Op::Del(i) => dels.push(i),
            Op::Add(j) => adds.push(j),
            Op::Same(i, j) => {
                flush(&mut out, &mut dels, &mut adds);
                out.push(Row {
                    left: Some(i),
                    right: Some(j),
                    kind: Kind::Same,
                });
            }
        }
    }
    flush(&mut out, &mut dels, &mut adds);
    out
}

/// Each run of rows that are not `Same`, as the lines of both sides it covers.
pub fn hunks(rows: &[Row]) -> Vec<Hunk> {
    let (mut out, mut open) = (Vec::new(), None::<(usize, usize)>);
    let (mut l, mut r) = (0, 0);
    for row in rows {
        match (row.kind, open) {
            (Kind::Same, Some((l0, r0))) => {
                out.push(Hunk {
                    left: l0..l,
                    right: r0..r,
                });
                open = None;
            }
            (Kind::Same, None) => {}
            (_, None) => open = Some((l, r)),
            _ => {}
        }
        l += usize::from(row.left.is_some());
        r += usize::from(row.right.is_some());
    }
    if let Some((l0, r0)) = open {
        out.push(Hunk {
            left: l0..l,
            right: r0..r,
        });
    }
    out
}

/// The rows of two texts with what the view needs from them.
pub struct Diff {
    pub rows: Vec<Row>,
    pub hunks: Vec<Hunk>,
    /// The row each right line is on, and each left line.
    right_at: Vec<usize>,
    left_at: Vec<usize>,
    /// Where the two texts meet: (right line, left line) at the start, the ends of each change and the end. Between
    /// two of them the lines go one for one where the text is the same, and are spread where it changed.
    meets: Vec<(f64, f64)>,
}

impl Diff {
    pub fn new(old: &str, new: &str) -> Self {
        let rows = rows(old, new);
        let right_at = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.right.map(|_| i))
            .collect::<Vec<_>>();
        let left_at = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.left.map(|_| i))
            .collect::<Vec<_>>();
        let hunks = hunks(&rows);
        let mut meets = vec![(0.0, 0.0)];
        for h in &hunks {
            meets.push((h.right.start as f64, h.left.start as f64));
            meets.push((h.right.end as f64, h.left.end as f64));
        }
        meets.push((right_at.len() as f64, left_at.len() as f64));
        Diff {
            hunks,
            rows,
            right_at,
            left_at,
            meets,
        }
    }

    /// Is the left line one that differs (removed, or changed into another)?
    pub fn left_differs(&self, line: usize) -> bool {
        self.left_at
            .get(line)
            .is_some_and(|&row| self.rows[row].kind != Kind::Same)
    }

    pub fn right_differs(&self, line: usize) -> bool {
        self.right_at
            .get(line)
            .is_some_and(|&row| self.rows[row].kind != Kind::Same)
    }

    /// The position in the old text that is level with position `at` of the new one (both in lines, with a fraction
    /// for the part of a line), so scrolling one can move the other with it. Across a change that has no lines on one
    /// side the other jumps by the size of the change.
    pub fn right_to_left(&self, at: f64) -> f64 {
        self.map(at, |m| m.0, |m| m.1)
    }

    pub fn left_to_right(&self, at: f64) -> f64 {
        self.map(at, |m| m.1, |m| m.0)
    }

    fn map(&self, at: f64, from: impl Fn(&(f64, f64)) -> f64, to: impl Fn(&(f64, f64)) -> f64) -> f64 {
        let first = &self.meets[0];
        let last = &self.meets[self.meets.len() - 1];
        // Past either end the lines go one for one.
        if at <= from(first) {
            return to(first) + (at - from(first));
        }
        if at >= from(last) {
            return to(last) + (at - from(last));
        }
        // The last meeting point at or before `at`: a change with nothing on this side is skipped to its far end.
        let i = self.meets.partition_point(|m| from(m) <= at) - 1;
        let (a, b) = (&self.meets[i], &self.meets[i + 1]);
        to(a) + (at - from(a)) * (to(b) - to(a)) / (from(b) - from(a))
    }
}

/// What taking `hunk` from `old` into `new` does: the byte range of `new` to replace and the left lines to put there.
pub fn take(old: &str, new: &str, hunk: &Hunk) -> (Range<usize>, String) {
    let left = lines(old);
    let mut starts = vec![0];
    starts.extend(new.match_indices('\n').map(|(i, _)| i + 1));
    // The line after the last one starts at the end of the text.
    let at = |line: usize| {
        starts
            .get(line)
            .copied()
            .filter(|&s| s <= new.len())
            .unwrap_or(new.len())
    };
    let (start, end) = (at(hunk.right.start), at(hunk.right.end));
    let mut text = left[hunk.left.clone()].join("\n");
    if text.is_empty() {
        return (start..end, text);
    }
    // After a last line with no line break, new lines go after a break and keep the file ending without one.
    if start == new.len() && start > 0 && !new.ends_with('\n') {
        text.insert(0, '\n');
    } else if !(end == new.len() && !new.ends_with('\n')) {
        text.push('\n');
    }
    (start..end, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(old: &str, new: &str) -> Vec<Kind> {
        rows(old, new).iter().map(|r| r.kind).collect()
    }

    fn taken(old: &str, new: &str, n: usize) -> String {
        let diff = Diff::new(old, new);
        let (range, text) = take(old, new, &diff.hunks[n]);
        let mut out = new.to_string();
        out.replace_range(range, &text);
        out
    }

    #[test]
    fn equal_texts_are_all_same_and_crlf_does_not_matter() {
        assert_eq!(kinds("a\nb\n", "a\nb\n"), [Kind::Same; 2]);
        assert_eq!(kinds("a\r\nb\r\n", "a\nb\n"), [Kind::Same; 2]);
        // A missing last line break is not a difference either.
        assert_eq!(kinds("a\nb", "a\nb\n"), [Kind::Same; 2]);
    }

    #[test]
    fn insert_delete_and_change_in_the_middle() {
        use Kind::*;
        assert_eq!(kinds("a\nb\nc\n", "a\nb\nx\nc\n"), [Same, Same, Added, Same]);
        assert_eq!(kinds("a\nb\nc\n", "a\nc\n"), [Same, Removed, Same]);
        let r = rows("a\nb\nc\n", "a\nB\nc\n");
        assert_eq!(r.iter().map(|r| r.kind).collect::<Vec<_>>(), [Same, Changed, Same]);
        assert_eq!((r[1].left, r[1].right), (Some(1), Some(1)));
        // Two lines replaced by one: the second has nothing to meet.
        assert_eq!(kinds("a\nb\nc\nd\n", "a\nX\nd\n"), [Same, Changed, Removed, Same]);
    }

    #[test]
    fn an_empty_side() {
        assert_eq!(kinds("", "a\nb\n"), [Kind::Added; 2]);
        assert_eq!(kinds("a\n", ""), [Kind::Removed]);
        assert!(rows("", "").is_empty());
    }

    #[test]
    fn a_big_file_changed_at_both_ends_is_two_small_hunks() {
        let old = (0..5000).map(|n| format!("line {n}\n")).collect::<String>();
        let new = format!("first\n{}last\n", old.replacen("line 0\n", "", 1));
        let diff = Diff::new(&old, &new);
        assert_eq!(diff.hunks.len(), 2);
        assert_eq!(
            diff.hunks[0],
            Hunk {
                left: 0..1,
                right: 0..1
            }
        );
        // Totally different texts past the limit still give rows, as removed then added.
        let other = (0..5000).map(|n| format!("other {n}\n")).collect::<String>();
        let r = rows(&old, &other);
        assert_eq!(r.len(), 5000);
    }

    #[test]
    fn hunks_of_a_diff() {
        let diff = Diff::new("a\nb\nc\nd\n", "a\nx\ny\nc\nd\nz\n");
        assert_eq!(
            diff.hunks,
            [
                Hunk {
                    left: 1..2,
                    right: 1..3
                },
                Hunk {
                    left: 4..4,
                    right: 5..6
                }
            ]
        );
    }

    #[test]
    fn scrolling_one_side_moves_the_other_level_with_it() {
        // Right has two lines where left has one (lines 1..3 against 1..2), then the same, then one added at the end.
        let diff = Diff::new("a\nb\nc\nd\n", "a\nx\ny\nc\nd\nz\n");
        // Same text: one for one, with the offset the change before it made.
        assert_eq!(diff.right_to_left(0.5), 0.5);
        assert_eq!(diff.right_to_left(3.0), 2.0);
        assert_eq!(diff.right_to_left(4.5), 3.5);
        // Inside the change the lines are spread: 1..3 on the right is 1..2 on the left.
        assert_eq!(diff.right_to_left(2.0), 1.5);
        assert_eq!(diff.left_to_right(1.5), 2.0);
        // The ends meet, and past them it goes on one for one.
        assert_eq!(diff.right_to_left(6.0), 4.0);
        assert_eq!(diff.right_to_left(8.0), 6.0);
        assert_eq!(diff.right_to_left(-1.0), -1.0);
        // A change that is only added lines holds the other side still while it goes by; one that is only
        // removed lines makes the other jump by its size.
        let added = Diff::new("a\nb\n", "a\nx\ny\nb\n");
        assert_eq!(
            (
                added.right_to_left(1.0),
                added.right_to_left(2.0),
                added.right_to_left(3.0)
            ),
            (1.0, 1.0, 1.0)
        );
        assert_eq!(added.right_to_left(3.5), 1.5);
        let removed = Diff::new("a\nx\ny\nb\n", "a\nb\n");
        assert_eq!((removed.right_to_left(0.9), removed.right_to_left(1.0)), (0.9, 3.0));
        assert_eq!(removed.left_to_right(2.0), 1.0);
        // Never backwards.
        let steps: Vec<f64> = (0..70).map(|i| diff.right_to_left(i as f64 / 10.0)).collect();
        assert!(steps.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn take_puts_the_left_lines_into_the_right_text() {
        // Middle, start, end, a pure addition (nothing on the left) and a pure removal.
        assert_eq!(taken("a\nb\nc\n", "a\nB\nc\n", 0), "a\nb\nc\n");
        assert_eq!(taken("a\nb\n", "X\na\nb\n", 0), "a\nb\n");
        assert_eq!(taken("a\nb\n", "a\nb\nX\n", 0), "a\nb\n");
        assert_eq!(taken("a\nb\nc\n", "a\nc\n", 0), "a\nb\nc\n");
        assert_eq!(taken("a\nc\n", "a\nb\nc\n", 0), "a\nc\n");
        // No line break after the last line, on either side.
        assert_eq!(taken("a\nb", "a\nc", 0), "a\nb");
        // The right text keeps ending without one.
        assert_eq!(taken("a\nb\n", "a\nc", 0), "a\nb");
        assert_eq!(taken("a\nb", "a", 0), "a\nb");
        assert_eq!(taken("a", "a\nb", 0), "a\n");
    }
}
