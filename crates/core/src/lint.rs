//! Markdown lint with markdownlint's rule numbers, and the fixes that are safe to make without asking.
//! shortcut: the rule options are fixed here (no `.markdownlint.yaml`), when someone wants their own.
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
};

use percent_encoding::percent_decode_str;
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::markdown::{cells, headings, links, options};

/// One thing a rule found. `rule` is 40 for MD040. `fix` holds the replacements that mend it, none for a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub range: Range<usize>,
    pub rule: u16,
    pub fix: Vec<(Range<usize>, String)>,
}

/// Fixes that move or swap markers can silently re-nest a list or change what a line is, so they are applied one rule
/// at a time and kept only when the document still parses to the same thing.
const CHECKED: [u16; 9] = [3, 4, 5, 7, 29, 30, 35, 49, 50];

pub const MAX_BYTES: usize = 1024 * 1024;

/// The `rule` of a JSON or XML parser error; markdownlint's numbers stay far below. Its message is `Doc::syntax_error`.
pub const SYNTAX: u16 = u16::MAX;
/// The `rule` of a word no dictionary has (`spell`).
pub const SPELL: u16 = u16::MAX - 1;

// What a line is part of.
const CODE: u8 = 1;
const HTML: u8 = 2;
const FRONT: u8 = 4;
const TABLE: u8 = 8;
const LIST: u8 = 16;
const QUOTE: u8 = 32;
/// The parser reads a forced line break at its end.
const BREAK: u8 = 64;
/// Lines whose text the line rules must not touch.
const VERBATIM: u8 = CODE | HTML | FRONT;

pub(crate) fn parser_options() -> Options {
    options() | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
}

struct Heading {
    line: usize,
    end_line: usize,
    level: u8,
    setext: bool,
}

struct List {
    ordered: bool,
    start: u64,
    first_line: usize,
    last_line: usize,
    /// How many lists it sits in.
    depth: usize,
    /// It and every list around it are bullet lists (what MD007 is about).
    all_bullets: bool,
    quoted: bool,
    items: Vec<Range<usize>>,
}

struct Doc<'a> {
    text: &'a str,
    starts: Vec<usize>,
    flags: Vec<u8>,
    /// Bytes the inline rules must not touch: code, links, HTML, markers.
    shut: Vec<bool>,
    out: Vec<Problem>,
}

impl<'a> Doc<'a> {
    fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|&s| s <= at).saturating_sub(1)
    }

    /// The line without its line break.
    fn line(&self, n: usize) -> &'a str {
        let end = self.starts.get(n + 1).map_or(self.text.len(), |&s| s);
        let line = &self.text[self.starts[n]..end];
        line.strip_suffix('\n').unwrap_or(line)
    }

    fn lines(&self) -> usize {
        self.starts.len()
    }

    /// The first and last lines of a block, without the blank lines a range may end with.
    fn span(&self, range: &Range<usize>) -> (usize, usize) {
        let end = range.start + self.text[range.clone()].trim_end().len();
        (self.line_of(range.start), self.line_of(end.max(range.start + 1) - 1))
    }

    fn mark(&mut self, range: &Range<usize>, flag: u8) {
        let (first, last) = self.span(range);
        for f in &mut self.flags[first..=last] {
            *f |= flag;
        }
    }

    fn shut(&mut self, range: Range<usize>) {
        self.shut[range].fill(true);
    }

    fn warn(&mut self, range: Range<usize>, rule: u16) {
        self.out.push(Problem {
            range,
            rule,
            fix: Vec::new(),
        });
    }

    fn fix(&mut self, range: Range<usize>, rule: u16, with: impl Into<String>) {
        let fix = vec![(range.clone(), with.into())];
        self.out.push(Problem { range, rule, fix });
    }

    /// The line `n` has nothing but quote markers and spaces; a line outside the text counts too.
    fn blank(&self, n: usize) -> bool {
        n >= self.lines() || self.line(n).chars().all(|c| c == '>' || c.is_whitespace())
    }

    /// Asks for a blank line before line `n`. Inside a quote it is a `>` line, so the quote is not cut in two.
    fn blank_before(&mut self, n: usize, like: usize, rule: u16) {
        let prefix: String = self.line(like).chars().take_while(|&c| c == '>' || c == ' ').collect();
        let quote = if prefix.contains('>') { prefix.trim() } else { "" };
        let at = self.starts[n];
        let mark = self.starts[like];
        self.out.push(Problem {
            range: mark..mark + self.line(like).len(),
            rule,
            fix: vec![(at..at, format!("{quote}\n"))],
        });
    }

    fn surround(&mut self, first: usize, mut last: usize, rule: u16) {
        // A quote's closing `>` lines belong to the block but are blank already.
        while last > first && self.blank(last) {
            last -= 1;
        }
        let front = |n: usize| self.flags[n] & FRONT != 0;
        if first > 0 && !self.blank(first - 1) && !front(first - 1) {
            self.blank_before(first, first, rule);
        }
        if last + 1 < self.lines() && !self.blank(last + 1) {
            self.blank_before(last + 1, last, rule);
        }
    }
}

/// Everything wrong with `text`, in order. `indent` is the columns of one list indent (MD007).
pub fn check(text: &str, indent: usize) -> Vec<Problem> {
    // shortcut: a bigger text is neither checked nor formatted, as both run on the window's thread; lint on a thread
    // when someone writes one.
    if text.len() > MAX_BYTES {
        return Vec::new();
    }
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    if starts.len() > 1 && starts.last() == Some(&text.len()) {
        starts.pop();
    }
    let mut d = Doc {
        text,
        flags: vec![0; starts.len()],
        starts,
        shut: vec![false; text.len()],
        out: Vec::new(),
    };
    let found = scan(&mut d);
    heading_rules(&mut d, &found);
    list_rules(&mut d, &found.lists, indent.max(1));
    block_rules(&mut d, &found);
    line_rules(&mut d);
    inline_rules(&mut d);
    let mut out = d.out;
    out.sort_by_key(|p| (p.range.start, p.rule));
    out
}

#[derive(Default)]
struct Found {
    headings: Vec<Heading>,
    lists: Vec<List>,
    /// Fenced (true) or indented code blocks, with their ranges and info strings.
    code: Vec<(Range<usize>, bool, String)>,
    tables: Vec<Range<usize>>,
    rules: Vec<Range<usize>>,
    /// Emphasis (1) and strong (2).
    emphasis: Vec<(Range<usize>, usize)>,
    /// Where the first thing that is not front matter or a comment starts, and whether it is a top heading.
    first: Option<(usize, bool)>,
    front_title: bool,
}

/// One pass over the parser: notes the blocks, and checks the rules a single event is enough for.
fn scan(d: &mut Doc) -> Found {
    let text = d.text;
    let mut found = Found::default();
    // Indices into `found.lists` of the lists that are open.
    let mut open: Vec<usize> = Vec::new();
    let mut quotes = 0;
    let mut in_anchor = None;
    let mut fragments: Vec<(Range<usize>, String)> = Vec::new();
    let mut anchors: HashSet<String> = HashSet::new();
    // An image open: its range and whether it has said anything.
    let mut image: Option<(Range<usize>, bool)> = None;
    for (event, range) in Parser::new_ext(text, parser_options()).into_offset_iter() {
        let is_start = matches!(event, Event::Start(_) | Event::Rule | Event::Html(_));
        if found.first.is_none() && is_start {
            let comment = text[range.clone()].trim_start().starts_with("<!--");
            if !comment && !matches!(event, Event::Start(Tag::MetadataBlock(_))) {
                let top = matches!(&event, Event::Start(Tag::Heading { level, .. }) if *level as u8 == 1)
                    || text[range.clone()].trim_start().starts_with("<h1");
                found.first = Some((range.start, top));
            }
        }
        if let Some((_, said)) = &mut image
            && matches!(event, Event::Text(_) | Event::Code(_))
        {
            *said = true;
        }
        match event {
            Event::Start(Tag::MetadataBlock(_)) => {
                d.mark(&range, FRONT);
                d.shut(range.clone());
                found.front_title = text[range].lines().any(|l| l.starts_with("title:"));
            }
            Event::Start(Tag::Heading { level, .. }) => {
                let (line, end_line) = d.span(&range);
                found.headings.push(Heading {
                    line,
                    end_line,
                    level: level as u8,
                    setext: !text[range].starts_with('#'),
                });
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                d.mark(&range, CODE);
                d.shut(range.clone());
                let (fenced, info) = match kind {
                    CodeBlockKind::Fenced(info) => (true, info.to_string()),
                    CodeBlockKind::Indented => (false, String::new()),
                };
                found.code.push((range, fenced, info));
            }
            Event::Start(Tag::HtmlBlock) => {
                d.mark(&range, HTML);
                d.shut(range.clone());
                collect_anchors(&text[range], &mut anchors);
            }
            Event::InlineHtml(html) => {
                collect_anchors(&html, &mut anchors);
                // What is between `<a ...>` and `</a>` is a link already.
                if html.starts_with("<a ") {
                    in_anchor = Some(range.start);
                } else if html.starts_with("</a")
                    && let Some(from) = in_anchor.take()
                {
                    d.shut(from..range.end);
                }
                d.shut(range);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                quotes += 1;
                d.mark(&range, QUOTE);
            }
            Event::End(TagEnd::BlockQuote(_)) => quotes -= 1,
            Event::Start(Tag::List(start)) => {
                d.mark(&range, LIST);
                let (first_line, last_line) = d.span(&range);
                let ordered = start.is_some();
                let all_bullets = !ordered && open.last().is_none_or(|&l| found.lists[l].all_bullets);
                found.lists.push(List {
                    ordered,
                    start: start.unwrap_or(0),
                    first_line,
                    last_line,
                    depth: open.len(),
                    all_bullets,
                    quoted: quotes > 0,
                    items: Vec::new(),
                });
                open.push(found.lists.len() - 1);
            }
            Event::End(TagEnd::List(_)) => {
                open.pop();
            }
            Event::Start(Tag::Item) => {
                if let Some(&l) = open.last() {
                    // The parser's range may begin with the item's indent; the rules want the marker.
                    let src = &text[range.clone()];
                    let item = range.start + src.len() - src.trim_start_matches(' ').len()..range.end;
                    // The marker is not inline text.
                    let marker = text[item.clone()].find(char::is_whitespace).unwrap_or(item.len());
                    d.shut(item.start..item.start + marker);
                    found.lists[l].items.push(item);
                }
            }
            Event::Start(Tag::Table(_)) => {
                d.mark(&range, TABLE);
                found.tables.push(range);
            }
            Event::Rule => {
                d.shut(range.clone());
                let end = range.start + text[range.clone()].trim_end().len();
                found.rules.push(range.start..end);
            }
            Event::Start(Tag::Emphasis) => {
                d.shut(range.start..range.start + 1);
                d.shut(range.end - 1..range.end);
                found.emphasis.push((range, 1));
            }
            Event::Start(Tag::Strong) => {
                d.shut(range.start..range.start + 2);
                d.shut(range.end - 2..range.end);
                found.emphasis.push((range, 2));
            }
            Event::HardBreak => {
                let n = d.line_of(range.start);
                d.flags[n] |= BREAK;
            }
            Event::Code(_) => {
                d.shut(range.clone());
                code_span(d, range);
            }
            Event::Start(Tag::Link {
                link_type, dest_url, ..
            }) => {
                d.shut(range.clone());
                if dest_url.is_empty() || &*dest_url == "#" {
                    d.warn(range.clone(), 42);
                } else if let Some(fragment) = dest_url.strip_prefix('#') {
                    fragments.push((range.clone(), fragment.to_string()));
                }
                if link_type != LinkType::Autolink && link_type != LinkType::Email {
                    link_text(d, range);
                }
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                d.shut(range.clone());
                if dest_url.is_empty() {
                    d.warn(range.clone(), 42);
                }
                image = Some((range, false));
            }
            Event::End(TagEnd::Image) => {
                if let Some((range, false)) = image.take() {
                    d.warn(range, 45);
                }
            }
            _ => {}
        }
    }
    if !fragments.is_empty() {
        anchors.extend(headings(text).into_iter().map(|(_, slug)| slug));
        anchors.insert("top".into());
        for (range, fragment) in fragments {
            let decoded = percent_decode_str(&fragment).decode_utf8_lossy();
            if !anchors.contains(&*decoded) {
                d.warn(range, 51);
            }
        }
    }
    found
}

/// The `id="x"` and `name="x"` of some HTML.
fn collect_anchors(html: &str, anchors: &mut HashSet<String>) {
    for key in ["id=\"", "name=\""] {
        for (i, _) in html.match_indices(key) {
            if let Some((value, _)) = html[i + key.len()..].split_once('"') {
                anchors.insert(value.to_string());
            }
        }
    }
}

/// MD038: spaces just inside a code span. One on each side is allowed (it is how a span shows a backtick).
fn code_span(d: &mut Doc, range: Range<usize>) {
    let src = &d.text[range.clone()];
    let ticks = src.len() - src.trim_start_matches('`').len();
    if src.contains('\n') || src.len() < 2 * ticks || ticks == 0 {
        return;
    }
    let inner = &src[ticks..src.len() - ticks];
    let trimmed = inner.trim_matches(' ');
    let lead = inner.len() - inner.trim_start_matches(' ').len();
    let trail = inner.len() - inner.trim_end_matches(' ').len();
    if trimmed.is_empty() || (lead == trail && lead <= 1) {
        return;
    }
    // Only said: the space may be what the code is about (`> `).
    d.warn(range, 38);
}

/// MD039: spaces just inside the brackets of a link.
fn link_text(d: &mut Doc, range: Range<usize>) {
    let src = &d.text[range.clone()];
    if !src.starts_with('[') {
        return;
    }
    let mut depth = 0;
    let mut escaped = false;
    let close = src.char_indices().find_map(|(i, c)| {
        if !escaped {
            depth += match c {
                '[' => 1,
                ']' => -1,
                _ => 0,
            };
        }
        escaped = c == '\\' && !escaped;
        (depth == 0).then_some(i)
    });
    let Some(close) = close else { return };
    let inner = &src[1..close];
    let trimmed = inner.trim_matches(' ');
    if trimmed.len() != inner.len() && !trimmed.is_empty() && !inner.contains('\n') {
        let at = range.start + 1;
        d.fix(at..at + inner.len(), 39, trimmed);
    }
}

/// The text of a heading line without its hashes.
fn title(line: &str) -> &str {
    let rest = line.trim_start().trim_start_matches('#').trim();
    let open = rest.trim_end_matches('#');
    // A closing run only counts after a space: `# C#` keeps its `#`.
    if open.is_empty() || open.ends_with([' ', '\t']) {
        open.trim_end()
    } else {
        rest
    }
}

/// MD001, 003, 022, 023, 024, 025, 026, 041. The hash spacing rules are in `line_rules`.
fn heading_rules(d: &mut Doc, found: &Found) {
    let top_first = found.front_title || found.first.is_some_and(|(_, top)| top);
    let mut last_level = 0;
    let mut titles = HashSet::new();
    let mut tops = usize::from(found.front_title);
    for h in &found.headings {
        let (start, line) = (d.starts[h.line], d.line(h.line));
        let whole = start..start + line.len();
        let plain = d.flags[h.line] & (LIST | QUOTE) == 0;
        let name = if h.setext {
            let lines: Vec<&str> = (h.line..h.end_line).map(|n| d.line(n).trim()).collect();
            lines.join(" ")
        } else {
            title(line).to_string()
        };
        if last_level > 0 && h.level > last_level + 1 {
            d.warn(whole.clone(), 1);
        }
        last_level = h.level;
        if h.setext && plain && h.end_line > h.line {
            let end = d.starts[h.end_line] + d.line(h.end_line).len();
            let hashes = "#".repeat(h.level.into());
            d.fix(start..end, 3, format!("{hashes} {}", name.replace(" #", " \\#")));
        } else if !h.setext && closed(line.trim_start()) {
            let hashes = "#".repeat(h.level.into());
            let at = start + line.find('#').unwrap_or(0);
            d.fix(at..whole.end, 3, format!("{hashes} {name}"));
        }
        if plain && line.starts_with([' ', '\t']) {
            let spaces = line.len() - line.trim_start().len();
            d.fix(start..start + spaces, 23, "");
        }
        if !name.is_empty() && !titles.insert(name.clone()) {
            d.warn(whole.clone(), 24);
        }
        if h.level == 1 {
            tops += 1;
            if tops > 1 && top_first {
                d.warn(whole.clone(), 25);
            }
        }
        let punctuation: &[char] = &['.', ',', ';', ':', '!', '。', '，', '；', '：', '！'];
        let bare = name.trim_end_matches(punctuation);
        // `&copy;` ends in a `;` that is part of it.
        let entity = name.ends_with(';') && name.rfind('&').is_some_and(|i| !name[i..].contains(' '));
        if !h.setext
            && bare.len() < name.len()
            && !bare.is_empty()
            && !entity
            && let Some(at) = line.rfind(&name[..])
        {
            // Only said: "Yahoo!" and "e.g." keep theirs.
            d.warn(start + at + bare.len()..start + at + name.len(), 26);
        }
        // In a list, a blank line would make it loose (as for MD031).
        if d.flags[h.line] & LIST == 0 {
            d.surround(h.line, h.end_line, 22);
        }
    }
    if let Some((at, false)) = found.first
        && !found.front_title
    {
        let n = d.line_of(at);
        d.warn(d.starts[n]..d.starts[n] + d.line(n).len(), 41);
    }
}

/// `## title ##`
fn closed(line: &str) -> bool {
    let line = line.trim_end();
    let open = line.trim_end_matches('#');
    open.len() < line.len() && open.ends_with([' ', '\t']) && !open.trim_start_matches('#').trim().is_empty()
}

/// MD004, 005, 007, 029, 030, 032.
fn list_rules(d: &mut Doc, lists: &[List], indent: usize) {
    let mut bullet = None;
    for list in lists {
        let digits = |at: usize| d.text[at..].bytes().take_while(u8::is_ascii_digit).count();
        // MD029: all `1.`, or counting up from 0 or 1.
        let number = |at: usize| d.text[at..at + digits(at)].parse::<u64>().ok();
        let numbers: Vec<Option<u64>> = if list.ordered {
            list.items.iter().map(|i| number(i.start)).collect()
        } else {
            Vec::new()
        };
        let ones = numbers.len() > 1 && numbers[0] == Some(1) && numbers[1] == Some(1);
        let first_indent = list.items.first().map(|i| i.start - d.starts[d.line_of(i.start)]);
        let first_marker_end = list.items.first().map(|i| {
            let col = i.start - d.starts[d.line_of(i.start)];
            col + digits(i.start)
        });
        for (n, item) in list.items.iter().enumerate() {
            let line = d.line_of(item.start);
            let from = d.starts[line];
            let col = item.start - from;
            let width = if list.ordered { digits(item.start) + 1 } else { 1 };
            let marker = item.start..item.start + width;
            let Some(after) = d.text.get(marker.end..) else {
                continue;
            };
            if !list.ordered {
                let c = d.text.as_bytes()[item.start] as char;
                if matches!(c, '-' | '*' | '+') {
                    let want = *bullet.get_or_insert(c);
                    if c != want {
                        d.fix(marker.clone(), 4, want.to_string());
                    }
                }
            } else {
                let start = if list.start == 0 { 0 } else { 1 };
                let want = if ones { 1 } else { start + n as u64 };
                if numbers[n].is_some_and(|got| got != want) {
                    // A list that starts at 5 may be the rest of one cut by a code block: only said, not renumbered.
                    if list.start > 1 {
                        d.warn(marker.clone(), 29);
                    } else {
                        d.fix(item.start..item.start + width - 1, 29, want.to_string());
                    }
                }
            }
            let spaces = after.len() - after.trim_start_matches(' ').len();
            // Five or more is code inside the item, and a marker alone on its line has nothing to move.
            if (2..=4).contains(&spaces) && !after[spaces..].starts_with('\n') && spaces < after.len() {
                d.fix(marker.end..marker.end + spaces, 30, " ");
            }
            let lead = &d.text[from..item.start];
            if list.quoted || !lead.bytes().all(|b| b == b' ') {
                continue;
            }
            let (rule, want) = if list.all_bullets {
                (7, Some(list.depth * indent))
            } else {
                // Numbers may be lined up on the right instead.
                let right = list.ordered && Some(col + digits(item.start)) == first_marker_end;
                (5, first_indent.filter(|_| !right))
            };
            if let Some(want) = want
                && want != col
            {
                if continued(d, item, line, lists) {
                    d.warn(from..marker.end, rule);
                } else {
                    d.out.push(Problem {
                        range: from..marker.end,
                        rule,
                        fix: vec![(from..item.start, " ".repeat(want))],
                    });
                }
            }
        }
        if list.depth == 0 {
            d.surround(list.first_line, list.last_line, 32);
        }
    }
}

/// The item has lines of its own after the first one, besides the lists inside it.
fn continued(d: &Doc, item: &Range<usize>, first: usize, lists: &[List]) -> bool {
    let (_, last) = d.span(item);
    (first + 1..=last).any(|n| {
        !d.blank(n)
            && !lists
                .iter()
                .any(|l| l.first_line > first && l.first_line <= n && n <= l.last_line)
    })
}

/// MD014, 031, 035, 040, 046, 048, 049, 050, 055, 056, 058.
fn block_rules(d: &mut Doc, found: &Found) {
    let style = found.code.first().map(|c| c.1);
    let mut fence = None;
    for (range, fenced, info) in &found.code {
        let (first, last) = d.span(range);
        let opening = d.starts[first]..d.starts[first] + d.line(first).len();
        if style != Some(*fenced) {
            d.warn(opening.clone(), 46);
        }
        let closed = *fenced && last > first && {
            let end = d.line(last).trim_start_matches(['>', ' ']);
            end.starts_with("```") || end.starts_with("~~~")
        };
        // The lines between the fences.
        let body = if *fenced {
            first + 1..if closed { last } else { last + 1 }
        } else {
            first..last + 1
        };
        dollars(d, body.clone());
        if !*fenced {
            continue;
        }
        if info.trim().is_empty() {
            d.warn(opening.clone(), 40);
        }
        if d.flags[first] & LIST == 0 {
            // Only a closed block has an end to put a line after.
            if first > 0 && !d.blank(first - 1) && d.flags[first - 1] & FRONT == 0 {
                d.blank_before(first, first, 31);
            }
            if closed && last + 1 < d.lines() && !d.blank(last + 1) {
                d.blank_before(last + 1, last, 31);
            }
        }
        let at = range.start;
        let Some(mark) = d.text[at..].chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let want = *fence.get_or_insert(mark);
        let run = |from: usize, c: char| d.text[from..].len() - d.text[from..].trim_start_matches(c).len();
        let inside: String = body.map(|n| d.line(n)).collect();
        let wanted = String::from(want).repeat(3);
        if mark != want && !inside.contains(&wanted) && !(want == '`' && info.contains('`')) {
            let len = run(at, mark);
            let mut fix = vec![(at..at + len, String::from(want).repeat(len))];
            if closed && let Some(i) = d.line(last).find(mark) {
                let end = d.starts[last] + i;
                let len = run(end, mark);
                fix.push((end..end + len, String::from(want).repeat(len)));
            }
            d.out.push(Problem {
                range: opening,
                rule: 48,
                fix,
            });
        }
    }

    let mut hr: Option<&str> = None;
    for range in &found.rules {
        let src = &d.text[range.clone()];
        let want = *hr.get_or_insert(src);
        if src != want {
            d.fix(range.clone(), 35, want);
        }
    }

    // Emphasis (index 1) and strong (index 2) each follow the first of their kind.
    let mut marks = [None; 3];
    for (range, len) in &found.emphasis {
        let mark = d.text.as_bytes()[range.start] as char;
        let want = *marks[*len].get_or_insert(mark);
        if mark == want {
            continue;
        }
        let rule = if *len == 1 { 49 } else { 50 };
        let intraword = d.text[..range.start].ends_with(char::is_alphanumeric)
            || d.text[range.end..].starts_with(char::is_alphanumeric);
        // `_` does nothing inside a word.
        if want == '_' && intraword {
            d.warn(range.clone(), rule);
            continue;
        }
        let with = String::from(want).repeat(*len);
        d.out.push(Problem {
            range: range.clone(),
            rule,
            fix: vec![
                (range.start..range.start + len, with.clone()),
                (range.end - len..range.end, with),
            ],
        });
    }

    let mut pipes = None;
    for range in &found.tables {
        let (first, last) = d.span(range);
        let mut columns = 0;
        for n in first..=last {
            let row = d.line(n).trim_start_matches(['>', ' ']).trim_end();
            let whole = d.starts[n]..d.starts[n] + d.line(n).len();
            let has = (row.starts_with('|'), row.ends_with('|') && !row.ends_with("\\|"));
            if *pipes.get_or_insert(has) != has {
                d.warn(whole.clone(), 55);
            }
            let count = cells(row).len();
            if n == first {
                columns = count;
            } else if n > first + 1 && count != columns {
                d.warn(whole, 56);
            }
        }
        if d.flags[first] & LIST == 0 {
            d.surround(first, last, 58);
        }
    }
}

/// MD014: commands written with `$ ` and none of their output. Only said: a save does not edit code.
fn dollars(d: &mut Doc, body: Range<usize>) {
    let lines: Vec<usize> = body
        .filter(|&n| n < d.lines() && !d.line(n).trim().is_empty())
        .collect();
    if lines.is_empty() || !lines.iter().all(|&n| d.line(n).trim_start().starts_with("$ ")) {
        return;
    }
    for n in lines {
        let line = d.line(n);
        let at = d.starts[n] + line.len() - line.trim_start().len();
        d.warn(at..at + 2, 14);
    }
}

/// MD009, 018, 019, 020, 021, 027, 047.
fn line_rules(d: &mut Doc) {
    for n in 0..d.lines() {
        let line = d.line(n);
        let from = d.starts[n];
        let flags = d.flags[n];
        if flags & VERBATIM != 0 {
            continue;
        }
        let end = from + line.len();
        let kept = line.trim_end_matches([' ', '\t']);
        let tail = &line[kept.len()..];
        // Blanks the parser reads as a line break (tabs among them too) stay, written as two spaces.
        let breaks = flags & BREAK != 0;
        // Inside a code span that goes on to the next line the spaces are code.
        let in_code = end < d.text.len() && d.shut[end];
        // Without its blanks an odd `\` would end the line and become a break: only said.
        let bare_slash = !breaks && (kept.len() - kept.trim_end_matches('\\').len()) % 2 == 1;
        if !tail.is_empty() && bare_slash {
            d.warn(from + kept.len()..end, 9);
        } else if !tail.is_empty() && !(breaks && tail == "  ") && !in_code {
            d.fix(from + kept.len()..end, 9, if breaks { "  " } else { "" });
        }
        if flags & TABLE == 0 && line.starts_with('#') {
            hashes(d, from, kept);
        }
        if flags & QUOTE != 0 && flags & LIST == 0 {
            let marks = line.len() - line.trim_start_matches(['>', ' ']).len();
            let prefix = &line[..marks];
            let spaces = prefix.len() - prefix.trim_end_matches(' ').len();
            let rest = &line[marks..];
            let item = rest.starts_with(['-', '*', '+']) || rest.starts_with(|c: char| c.is_ascii_digit());
            if spaces > 1 && prefix.contains('>') && !rest.is_empty() && !item {
                d.fix(from + marks - spaces + 1..from + marks, 27, "");
            }
        }
    }
    if !d.text.is_empty() && !d.text.ends_with('\n') {
        d.fix(d.text.len()..d.text.len(), 47, "\n");
    }
}

/// The spaces around the hashes of a line that starts with one.
fn hashes(d: &mut Doc, from: usize, line: &str) {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    if level > 6 || rest.is_empty() || rest.starts_with('\u{fe0f}') {
        return;
    }
    let open = rest.trim_end_matches('#');
    let closing = rest.len() - open.len();
    let words = open.trim();
    if !rest.starts_with([' ', '\t']) {
        // Only said: this is not a heading yet, and `#todo` or `#!/bin/sh` must not become one. `#Title#` is MD020.
        let closed = closing > 0 && !words.is_empty() && !open.ends_with('\\');
        d.warn(from..from + line.len(), if closed { 20 } else { 18 });
        return;
    }
    let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    // `## Title##`; a single `#` may be the title's own, as in `# C#`.
    if closing > 1 && !open.ends_with([' ', '\t', '\\']) {
        let at = from + level + open.len();
        d.fix(at..at, 20, " ");
        return;
    }
    let gap = open.len() - open.trim_end_matches([' ', '\t']).len();
    if closing > 0 && gap > 0 && !words.is_empty() {
        if spaces > 1 || gap > 1 {
            let marks = &line[..level];
            d.fix(
                from..from + line.len(),
                21,
                format!("{marks} {words} {}", &rest[open.len()..]),
            );
        }
    } else if (spaces > 1 || rest.starts_with('\t')) && spaces < rest.len() {
        d.fix(from + level..from + level + spaces, 19, " ");
    }
}

/// MD011, 034, 037.
fn inline_rules(d: &mut Doc) {
    for n in 0..d.lines() {
        if d.flags[n] & VERBATIM == 0 {
            let (from, line) = (d.starts[n], d.line(n));
            reversed_links(d, from, line);
            bare_urls(d, from, line);
            spaced_emphasis(d, from, line);
        }
    }
}

/// `(text)[url]`
fn reversed_links(d: &mut Doc, from: usize, line: &str) {
    for (i, _) in line.match_indices(")[") {
        let Some(open) = line[..i].rfind(['(', ')']).filter(|&o| line[o..].starts_with('(')) else {
            continue;
        };
        let Some(len) = line[i + 2..].find(']') else { continue };
        let (text, url) = (&line[open + 1..i], &line[i + 2..i + 2 + len]);
        let end = i + 3 + len;
        // Only what looks like an address: `f(x)[0]` is code written without its backticks.
        let address = url.contains("://") || url.contains(['/', '.', '#']);
        if text.is_empty()
            || !address
            || url.starts_with('^')
            || line[..open].ends_with(['\\', ']'])
            || line[end..].starts_with('(')
            || d.shut[from + open]
            || d.shut[from + i]
        {
            continue;
        }
        // Without a scheme it may be code, `(sizeof)[arr.len]`: only said.
        if url.contains("://") {
            d.fix(from + open..from + end, 11, format!("[{text}]({url})"));
        } else {
            d.warn(from + open..from + end, 11);
        }
        d.shut(from + open..from + end);
    }
}

fn bare_urls(d: &mut Doc, from: usize, line: &str) {
    // `[label]: url` defines a link.
    if line.trim_start().starts_with('[') && line.contains("]:") {
        return;
    }
    let mut at = 0;
    while let Some(i) = line[at..].find("http").map(|i| i + at) {
        at = i + 4;
        let rest = &line[i..];
        let Some(scheme) = ["http://", "https://"].iter().find(|s| rest.starts_with(**s)) else {
            continue;
        };
        if d.shut[from + i] || line[..i].ends_with(['<', '[']) || line[..i].ends_with(char::is_alphanumeric) {
            continue;
        }
        let len = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '`' | '"' | '|' | ']'))
            .unwrap_or(rest.len());
        let mut url = &rest[..len];
        loop {
            // A trailing `\` is a line break or an escape of what follows, not part of the address.
            let cut = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*', '_', '~', '\\']);
            // A `)` with no `(` inside the address closes the sentence's.
            let cut = if cut.ends_with(')') && cut.matches(')').count() > cut.matches('(').count() {
                &cut[..cut.len() - 1]
            } else {
                cut
            };
            if cut.len() == url.len() {
                break;
            }
            url = cut;
        }
        if url.len() > scheme.len() {
            d.fix(from + i..from + i + url.len(), 34, format!("<{url}>"));
            at = i + url.len();
        }
    }
}

/// `** text **`: markers that did nothing because of the spaces inside them.
fn spaced_emphasis(d: &mut Doc, from: usize, line: &str) {
    let bytes = line.as_bytes();
    let mut runs: Vec<(usize, usize, u8)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if !matches!(c, b'*' | b'_') {
            i += 1;
            continue;
        }
        let len = bytes[i..].iter().take_while(|&&b| b == c).count();
        let escaped = line[..i].ends_with('\\');
        if len <= 2 && !escaped && !d.shut[from + i] {
            runs.push((i, len, c));
        }
        i += len;
    }
    let mut next = 0;
    while next < runs.len() {
        let (open, len, c) = runs[next];
        next += 1;
        let Some(found) = runs[next..].iter().position(|r| r.1 == len && r.2 == c) else {
            continue;
        };
        let close = runs[next + found].0;
        let inner = &line[open + len..close];
        let (lead, trail) = (inner.starts_with(' '), inner.ends_with(' '));
        let words = inner.trim();
        // The markers must otherwise sit where emphasis would: `*.rs and *.md` is not it.
        let before = line[..open].chars().next_back();
        let mut after = line[close + len..].chars();
        let opens = before.is_none_or(|c| c.is_whitespace() || c == '(');
        let closes = match after.next() {
            None => true,
            Some(c) if c.is_whitespace() => true,
            Some(c) => c.is_ascii_punctuation() && after.next().is_none_or(char::is_whitespace),
        };
        // `2 * 3 * 4` is arithmetic.
        if (lead || trail) && !(lead && trail && len == 1) && !words.is_empty() && opens && closes {
            // Only said: `2 ** 3 ** 2` is a power, not bold text.
            d.warn(from + open..from + close + len, 37);
            next += found + 1;
        }
    }
}

/// What the document says, without how it is written.
fn shape(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut words = String::new();
    for event in Parser::new_ext(text, parser_options()) {
        if let Event::Text(t) = event {
            words.push_str(&t);
            continue;
        }
        if !words.is_empty() {
            out.push(std::mem::take(&mut words));
        }
        out.push(format!("{event:?}"));
    }
    out.push(words);
    out
}

/// The link targets that name a file, with their bytes: what the editor underlines in red when the file is missing.
/// Links written inside code are examples, not links.
pub fn local_links(text: &str) -> Vec<(Range<usize>, &str)> {
    if text.len() > MAX_BYTES {
        return Vec::new();
    }
    let code: Vec<Range<usize>> = Parser::new_ext(text, parser_options())
        .into_offset_iter()
        .filter(|(e, _)| matches!(e, Event::Code(_) | Event::Start(Tag::CodeBlock(_))))
        .map(|(_, range)| range)
        .collect();
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        for (r, target) in links(line, true) {
            let range = at + r.start..at + r.end;
            // In order and not nested, so the first that ends after the link starts is the only one to look at.
            let next = code.partition_point(|c| c.end <= range.start);
            let inside = code.get(next).is_some_and(|c| c.start < range.end);
            // `x:` is a scheme (https, mailto...), `#x` a place in this same text.
            if !inside && !target.contains(':') && !target.starts_with('#') {
                out.push((range, target));
            }
        }
        at += line.len();
    }
    out
}

/// `text` with the edits of `problems` that do not touch each other, and where `caret` ends up in it.
fn apply<'a>(text: &str, caret: usize, problems: impl Iterator<Item = &'a Problem>) -> (String, usize) {
    // By start. The ones taken never overlap, so only the last that starts before an edit's end can touch it.
    let mut edits: BTreeMap<usize, (usize, &str)> = BTreeMap::new();
    for p in problems {
        let clash = p.fix.iter().any(|(r, _)| {
            edits.contains_key(&r.start)
                || edits
                    .range(..r.end)
                    .next_back()
                    .is_some_and(|(_, &(end, _))| r.start < end)
        });
        if !clash {
            edits.extend(p.fix.iter().map(|(r, with)| (r.start, (r.end, with.as_str()))));
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut moved = caret;
    for (start, (end, with)) in edits {
        out.push_str(&text[at..start]);
        // A line put in where the caret is goes before it only when the caret starts a line: it stays with its text.
        let here = start == caret && end == caret;
        if start < caret && caret < end {
            let mut into = with.len().min(caret - start);
            while !with.is_char_boundary(into) {
                into -= 1;
            }
            moved = out.len() + into;
        } else if end <= caret && (!here || caret == 0 || text[..caret].ends_with('\n')) {
            moved = moved + with.len() - (end - start);
        }
        out.push_str(with);
        at = end;
    }
    out.push_str(&text[at..]);
    (out, moved)
}

/// `text` with every safe fix made. Fixes can open the way for others, so it goes round until nothing changes.
pub fn fix(text: &str, indent: usize) -> String {
    fix_at(text, indent, 0).0
}

/// `fix`, with where the byte `caret` of `text` is afterwards.
pub fn fix_at(text: &str, indent: usize, mut caret: usize) -> (String, usize) {
    let mut text = text.to_string();
    for _ in 0..16 {
        let problems = check(&text, indent);
        let (free, moved) = apply(&text, caret, problems.iter().filter(|p| !CHECKED.contains(&p.rule)));
        if free != text {
            (text, caret) = (free, moved);
            continue;
        }
        let kept = CHECKED.iter().find_map(|&rule| {
            if !problems.iter().any(|p| p.rule == rule && !p.fix.is_empty()) {
                return None;
            }
            let new = apply(&text, caret, problems.iter().filter(|p| p.rule == rule));
            (new.0 != text && shape(&new.0) == shape(&text)).then_some(new)
        });
        match kept {
            Some(new) => (text, caret) = new,
            None => break,
        }
    }
    (text, caret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blanks_after_a_lone_backslash_stay_or_it_would_become_a_break() {
        assert_eq!(fix("a\\ \nb\n", 4), "a\\ \nb\n");
        assert_eq!(fix("a\\\\ \nb\n", 4), "a\\\\\nb\n");
    }

    #[test]
    fn no_blank_lines_are_added_inside_a_list() {
        for text in [
            "1. Install\n   | a | b |\n   |---|---|\n   | 1 | 2 |\n2. Run\n",
            "- Item\n  ## Sub\n- Next\n",
        ] {
            assert_eq!(fix(text, 4), text);
        }
    }

    #[test]
    fn wrapping_a_bare_address_leaves_the_backslash_break_after_it() {
        assert_eq!(fix("see http://x.y\\\nb\n", 4), "see <http://x.y>\\\nb\n");
    }

    #[test]
    fn a_line_break_with_a_tab_among_its_blanks_is_kept() {
        for text in ["a\t  \nb\n", "a \t\nb\n", "a\t\t\nb\n", "a  \t\nb\n"] {
            assert_eq!(fix(text, 4), "a  \nb\n", "{text:?}");
        }
    }

    fn rules(text: &str) -> Vec<u16> {
        check(text, 4).iter().map(|p| p.rule).collect()
    }

    #[test]
    fn each_fixable_rule_is_found_and_mended() {
        for (rule, bad, good) in [
            (3, "# T\n\nSub\n---\n\n## Closed ##\n", "# T\n\n## Sub\n\n## Closed\n"),
            (
                4,
                "# T\n\n- a\n- b\n\ntext\n\n* c\n",
                "# T\n\n- a\n- b\n\ntext\n\n- c\n",
            ),
            (5, "# T\n\n1. a\n 2. b\n", "# T\n\n1. a\n2. b\n"),
            (7, "# T\n\n- a\n  - b\n", "# T\n\n- a\n    - b\n"),
            (9, "# T\n\nbreak  \nthen   \nend \n", "# T\n\nbreak  \nthen  \nend\n"),
            (
                11,
                "# T\n\nsee (here)[https://a.org].\n",
                "# T\n\nsee [here](https://a.org).\n",
            ),
            (19, "# T\n\n##  Two\n", "# T\n\n## Two\n"),
            (20, "# T\n\n## Two##\n", "# T\n\n## Two\n"),
            (21, "# T\n\n##  Two  ##\n", "# T\n\n## Two\n"),
            (22, "# T\ntext\n## Two\nmore\n", "# T\n\ntext\n\n## Two\n\nmore\n"),
            (23, "# T\n\n  ## Two\n", "# T\n\n## Two\n"),
            (27, "# T\n\n>   quoted\n", "# T\n\n> quoted\n"),
            (29, "# T\n\n1. a\n3. b\n", "# T\n\n1. a\n2. b\n"),
            (30, "# T\n\n-   a\n-   b\n", "# T\n\n- a\n- b\n"),
            (
                31,
                "# T\ntext\n```c\nx\n```\nmore\n",
                "# T\n\ntext\n\n```c\nx\n```\n\nmore\n",
            ),
            (32, "# T\n\ntext\n- a\n## Two\n", "# T\n\ntext\n\n- a\n\n## Two\n"),
            (
                34,
                "# T\n\nsee https://a.org/x_y (or http://b.org).\n",
                "# T\n\nsee <https://a.org/x_y> (or <http://b.org>).\n",
            ),
            (35, "# T\n\n---\n\n***\n", "# T\n\n---\n\n---\n"),
            (39, "# T\n\n[ link ](a.md)\n", "# T\n\n[link](a.md)\n"),
            (47, "# T", "# T\n"),
            (
                48,
                "# T\n\n```c\nx\n```\n\n~~~c\ny\n~~~\n",
                "# T\n\n```c\nx\n```\n\n```c\ny\n```\n",
            ),
            (49, "# T\n\n*a* and _b_\n", "# T\n\n*a* and *b*\n"),
            (50, "# T\n\n**a** and __b__\n", "# T\n\n**a** and **b**\n"),
            (
                58,
                "# T\n\ntext\n\n|a|\n|-|\n|1|\n## Two\n",
                "# T\n\ntext\n\n|a|\n|-|\n|1|\n\n## Two\n",
            ),
        ] {
            assert!(
                rules(bad).contains(&rule),
                "MD{rule:03} not found in {bad:?}: {:?}",
                rules(bad)
            );
            let mended = fix(bad, 4);
            assert_eq!(mended, good, "MD{rule:03}");
            assert_eq!(fix(&mended, 4), mended, "MD{rule:03} is not stable");
        }
    }

    #[test]
    fn links_to_files_are_listed_but_not_the_ones_in_code() {
        let text = "`[a](no.md)` [b](b.md) <https://c.org> [d](#e)\n\n```\n[f](f.md)\n```\n\n![g](img/g.png)\n";
        let targets: Vec<&str> = local_links(text).iter().map(|(r, _)| &text[r.clone()]).collect();
        assert_eq!(targets, ["b.md", "img/g.png"]);
    }

    #[test]
    fn the_caret_stays_with_its_text() {
        // `|` marks the caret, before and after.
        for (before, after) in [
            ("# T\ntext\n## Two\nmore|", "# T\n\ntext\n\n## Two\n\nmore|\n"),
            ("# T\ntext\n## Two\n|more\n", "# T\n\ntext\n\n## Two\n\n|more\n"),
            ("# T\n\nSub\n---\nmo|re\n", "# T\n\n## Sub\n\nmo|re\n"),
            ("# T\n\n- a\n  - bc|d\n", "# T\n\n- a\n    - bc|d\n"),
            ("# T  \n\nend   |", "# T\n\nend|\n"),
        ] {
            let caret = before.find('|').unwrap();
            let (text, caret) = fix_at(&before.replace('|', ""), 4, caret);
            assert_eq!(format!("{}|{}", &text[..caret], &text[caret..]), after, "{before:?}");
        }
    }

    #[test]
    fn warnings_have_no_fix() {
        for (rule, bad) in [
            (1, "# T\n\n### Three\n"),
            (11, "# T\n\nuse (sizeof)[arr.len] here\n"),
            (14, "# T\n\n```sh\n$ ls\n$ pwd\n```\n"),
            (26, "# T\n\n## Yahoo!\n"),
            (26, "# T\n\n## e.g.\n"),
            (38, "# T\n\nType `> ` to quote.\n"),
            (18, "# T\n\n#todo buy soil\n"),
            (18, "# T\n\nFixed in\n#42 today.\n"),
            (18, "# T\n\n#!/bin/sh\n"),
            (20, "# T\n\n#c# is nice, so is f#\n"),
            (37, "# T\n\nx = 2 ** 3 ** 2\n"),
            (24, "# T\n\n## A\n\n## A\n"),
            (25, "# T\n\n# U\n"),
            (40, "# T\n\n```\nx\n```\n"),
            (41, "text\n"),
            (42, "# T\n\n[x]()\n"),
            (45, "# T\n\n![](a.png)\n"),
            (46, "# T\n\n```c\nx\n```\n\ntext\n\n    y\n"),
            (51, "# T\n\n[x](#nowhere)\n"),
            (55, "# T\n\n|a|\n|-|\n1|\n"),
            (56, "# T\n\n|a|b|\n|-|-|\n|1|\n"),
        ] {
            let found = check(bad, 4);
            assert!(
                found.iter().any(|p| p.rule == rule && p.fix.is_empty()),
                "MD{rule:03} not found in {bad:?}: {found:?}"
            );
            assert_eq!(fix(bad, 4), bad, "MD{rule:03}");
        }
        // MD004 has a fix, but not one that would join two lists.
        assert_eq!(fix("# T\n\n* a\n\n- b\n", 4), "# T\n\n* a\n\n- b\n");
        // Nor MD003 one that would turn a heading's line break into a backslash.
        let broken = "# T\n\ntext\\\nH\n===\n";
        assert_eq!(fix(broken, 4), broken);
    }

    #[test]
    fn what_is_verbatim_stays() {
        let bad = "#X  \n(a)[b.org] http://c.org ** d ** ` e  ` $ f";
        let text = format!(
            "---\ntitle: t\n{}\n---\n\n```text\n{bad}\n```\n\n    {}\n\n<div>\n{bad}\n</div>\n\n\
             Inline `http://a.org (a)[b.org] ** c **` and <https://d.org> and [e](https://f.org).\n\n\
             <a href=\"x\">http://g.org</a>\n\n[ref]: http://h.org\n",
            "#x  ",
            bad.replace('\n', "\n    "),
        );
        // MD046 is about the two kinds of code block side by side, which is what this test wants.
        let found: Vec<Problem> = check(&text, 4).into_iter().filter(|p| p.rule != 46).collect();
        assert_eq!(found, Vec::new());
        assert_eq!(fix(&text, 4), text);
    }

    #[test]
    fn prose_that_only_looks_wrong_stays() {
        for text in [
            "# C#\n",
            "# T\n\n2 * 3 * 4, files *.rs and *.md, snake_case and f(x)[0].\n",
            "# T\n\n1. a\n\n```c\nx\n```\n\n2. b\n",
        ] {
            assert_eq!(fix(text, 4), text);
        }
    }

    #[test]
    fn a_layout_fix_that_would_change_the_document_is_not_made() {
        // With 8 columns the nested item would turn into a line of its parent.
        let text = "# T\n\n- a\n  - b\n";
        assert_eq!(fix(text, 8), text);
        // Nested lists move together.
        assert_eq!(
            fix("# T\n\n- a\n  - b\n    - c\n", 4),
            "# T\n\n- a\n    - b\n        - c\n"
        );
    }

    /// A save runs `fix` over whatever was typed: it must not panic, lose a word, or keep changing.
    #[test]
    fn any_jumble_of_markdown_survives() {
        let parts = [
            "#",
            "##",
            " ",
            "  ",
            "    ",
            "\t",
            "\n",
            "\n",
            "\n",
            "- ",
            "* ",
            "+ ",
            "1. ",
            "3) ",
            "> ",
            "```",
            "~~~",
            "|",
            "-",
            "---",
            "***",
            "=",
            "*",
            "**",
            "_",
            "__",
            "`",
            "[",
            "]",
            "(",
            ")",
            "<",
            ">",
            "!",
            "$ ",
            "\\",
            "word",
            "ção",
            "日本。",
            "http://a.b/c",
            ".",
            ":",
            "<div>",
            "</a>",
            "<a href=\"x\">",
            "x.org",
        ];
        let letters = |s: &str| s.chars().filter(|c| c.is_alphabetic()).collect::<String>();
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        for _ in 0..40_000 {
            let text: String = (0..next() % 40).map(|_| parts[next() % parts.len()]).collect();
            let mut caret = next() % (text.len() + 1);
            while !text.is_char_boundary(caret) {
                caret -= 1;
            }
            let (once, moved) = fix_at(&text, 4, caret);
            assert!(once.is_char_boundary(moved.min(once.len())), "{text:?} at {caret}");
            assert_eq!(letters(&once), letters(&text), "{text:?} became {once:?}");
            assert_eq!(fix(&once, 4), once, "{text:?}");
        }
    }

    /// The project's own notes are the check against false alarms: nothing in them may be rewritten.
    #[test]
    fn the_projects_notes_are_left_alone() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for name in [
            "README.md",
            "AGENTS.md",
            "BUILD.md",
            "CONTRIBUTING.md",
            "RELEASING.md",
            "docs/FLATHUB.md",
            "docs/FLATPAK-SIGNING.md",
            "docs/ICON-STYLE.md",
            "docs/UI-STYLE.md",
        ] {
            let text = std::fs::read_to_string(root.join(name)).unwrap();
            let found: Vec<String> = check(&text, 4)
                .iter()
                // README's `<#Install with automatic updates>` really is not the heading's anchor.
                .filter(|p| !text[p.range.clone()].contains("(<#Install with automatic updates>)"))
                .map(|p| format!("MD{:03} {:?}", p.rule, &text[p.range.clone()]))
                .collect();
            assert!(found.is_empty(), "{name}: {found:#?}");
            assert_eq!(fix(&text, 4), text, "{name}");
        }
    }
}
