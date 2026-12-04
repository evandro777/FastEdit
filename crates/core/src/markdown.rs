//! Splits a Markdown text into the blocks the view shows. Slint's `StyledText` draws the inline parts (bold, links,
//! lists...) but not headings, quotes, rules, code blocks or images, so those are separate blocks here, and every other
//! block keeps its own source for `StyledText` to parse.
use std::ops::Range;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

use crate::highlight::Role;

/// A code block as Markdown that `StyledText` draws exactly as written, each run of a role that has a `color` in a
/// `<font>` tag. `tokens` are the colored byte ranges of each line.
/// shortcut: a tab goes to the next multiple of 4; take the document's tab width if that matters.
pub fn code_markup<'a>(
    code: &str,
    tokens: &[Vec<(Range<usize>, Role)>],
    color: impl Fn(Role) -> Option<&'a str>,
) -> String {
    let mut out = String::new();
    for (n, line) in code.split('\n').enumerate() {
        if n > 0 {
            // A hard line break.
            out.push_str("\\\n");
        }
        if line.is_empty() {
            out.push('\u{a0}');
        }
        let (mut col, mut space) = (0, true);
        let mut run = |out: &mut String, text: &str| {
            for (at, c) in text.char_indices() {
                match c {
                    '\t' => {
                        let n = 4 - col % 4;
                        out.extend(std::iter::repeat_n('\u{a0}', n));
                        col += n;
                        space = true;
                        continue;
                    }
                    // A plain space only between words: Markdown drops or merges the others.
                    ' ' if space || at + 1 == text.len() => out.push('\u{a0}'),
                    c => {
                        if c.is_ascii_punctuation() {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                }
                space = c == ' ';
                col += 1;
            }
        };
        let mut done = 0;
        for (range, role) in tokens.get(n).into_iter().flatten() {
            let Some(color) = color(*role) else { continue };
            run(&mut out, &line[done..range.start]);
            out.push_str(&format!("<font color=\"{color}\">"));
            run(&mut out, &line[range.clone()]);
            out.push_str("</font>");
            done = range.end;
        }
        run(&mut out, &line[done..]);
    }
    out
}

/// The info string of a fence (`rust`, `py title=x`); empty for an indented block.
pub(crate) fn info(kind: CodeBlockKind) -> String {
    match kind {
        CodeBlockKind::Fenced(info) => info.into_string(),
        CodeBlockKind::Indented => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A paragraph: Markdown for `StyledText`.
    Text,
    /// A list, also Markdown for `StyledText`; the view indents it.
    List,
    /// A table: `rows` holds its cells (the first row is the header), `align` one entry per column.
    Table,
    Heading(u8),
    /// A fenced or indented code block: the code, as is.
    Code,
    Rule,
    /// A paragraph that is only an image: `text` is the alt text and `url` the target.
    Image,
    /// What the view cannot draw (an HTML block), shown as its source.
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    pub text: String,
    pub url: String,
    /// A fenced code block's info string.
    pub lang: String,
    /// How many block quotes it sits in.
    pub depth: u8,
    /// A table's cells, each as its inline Markdown source.
    pub rows: Vec<Vec<String>>,
    pub align: Vec<Align>,
}

fn block(kind: Kind, text: impl Into<String>, depth: u8) -> Block {
    Block {
        kind,
        text: text.into(),
        url: String::new(),
        lang: String::new(),
        depth,
        rows: Vec::new(),
        align: Vec::new(),
    }
}

/// The source of a block inside a quote still has the `>` of its continuation lines.
fn unquote(src: &str, depth: u8) -> String {
    src.lines()
        .map(|mut l| {
            for _ in 0..depth {
                let Some(rest) = l.trim_start().strip_prefix('>') else {
                    break;
                };
                l = rest.strip_prefix(' ').unwrap_or(rest);
            }
            l
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH
}

/// Rewrites what only works with the whole document in view, before it is cut into blocks that are drawn one by one:
/// `[text][label]` links get their address in place, and an image inside other text (StyledText has none) becomes its
/// description. An image that is a paragraph of its own stays.
fn prepare(src: &str) -> String {
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut paragraph = 0..0;
    // The open reference link: its address and where its text ends.
    let mut link: Option<(String, usize)> = None;
    // The open image that goes: its source range and its description.
    let mut image: Option<(std::ops::Range<usize>, String)> = None;
    let mut in_heading = false;
    for (event, range) in Parser::new_ext(src, options()).into_offset_iter() {
        if let Some((_, end)) = &mut link
            && !matches!(event, Event::End(TagEnd::Link))
        {
            *end = (*end).max(range.end);
        }
        match event {
            Event::Start(Tag::Paragraph) => paragraph = range,
            Event::Start(Tag::Link {
                link_type: LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut,
                dest_url,
                ..
            }) => link = Some((dest_url.to_string(), 0)),
            Event::End(TagEnd::Link) => {
                if let Some((url, end)) = link.take()
                    && end > 0
                {
                    // The `[]` of `[text][]` is not part of the link's range.
                    let rest = if src[range.end..].starts_with("[]") { 2 } else { 0 };
                    edits.push((end..range.end + rest, format!("](<{url}>)")));
                }
            }
            Event::Start(Tag::Image { .. }) if src[paragraph.clone()].trim() != &src[range.clone()] => {
                image = Some((range, String::new()));
            }
            Event::End(TagEnd::Image) => edits.extend(image.take()),
            Event::Start(Tag::Heading { .. }) => in_heading = true,
            Event::End(TagEnd::Heading(_)) => in_heading = false,
            Event::Code(t) => {
                if let Some((_, alt)) = &mut image {
                    alt.push_str(&t);
                }
                // StyledText draws inline code with no padding; no-break spaces (which CommonMark does not strip)
                // give it some. Not in headings (their text is taken without markup) or when the source is not exactly `code` (an escaped pipe in a table, a longer fence).
                if !in_heading && src[range.clone()] == format!("`{t}`") {
                    edits.push((range, format!("`\u{a0}{t}\u{a0}`")));
                }
            }
            Event::Text(t) => {
                if let Some((_, alt)) = &mut image {
                    alt.push_str(&t);
                }
            }
            _ => {}
        }
    }
    edits.sort_by_key(|(r, _)| r.start);
    let (mut out, mut at) = (String::with_capacity(src.len()), 0);
    for (range, with) in edits {
        if range.start >= at {
            out.push_str(&src[at..range.start]);
            out.push_str(&with);
            at = range.end;
        }
    }
    out.push_str(&src[at..]);
    out
}

/// `StyledText` breaks the line at every newline; Markdown reads a lone one as a space (as the HTML export does). For a
/// paragraph or list about to be drawn: the newline goes with the next line's indent. Hard breaks stay.
pub fn join_soft_breaks(src: &str) -> String {
    let (mut out, mut at) = (String::with_capacity(src.len()), 0);
    for (event, range) in Parser::new_ext(src, options()).into_offset_iter() {
        if matches!(event, Event::SoftBreak) && range.start >= at {
            out.push_str(src[at..range.start].trim_end_matches([' ', '\t']));
            out.push(' ');
            at = src.len() - src[range.end..].trim_start_matches([' ', '\t']).len();
        }
    }
    out.push_str(&src[at..]);
    out
}

/// One row of a list as the view draws it: `StyledText` has no line height, so the view spaces the items itself.
#[derive(Debug, PartialEq, Eq)]
pub struct ListItem {
    /// 0 for the outer list.
    pub level: usize,
    /// The bullet or number; empty for a further paragraph of an item.
    pub marker: String,
    /// The item's own inline Markdown.
    pub text: String,
}

/// Cuts a `Kind::List` block into its items, nested ones included, in reading order.
pub fn list_items(list: &str) -> Vec<ListItem> {
    let mut out: Vec<ListItem> = Vec::new();
    // The next number of each open list; None for bullets.
    let mut lists: Vec<Option<u64>> = Vec::new();
    // The source of the text being collected for the last row.
    let mut span: Option<std::ops::Range<usize>> = None;
    // The next text starts a paragraph of its own.
    let mut broke = false;
    for (event, range) in Parser::new_ext(list, options()).into_offset_iter() {
        let boundary = matches!(
            event,
            Event::Start(Tag::List(_) | Tag::Item | Tag::Paragraph)
                | Event::End(TagEnd::List(_) | TagEnd::Item | TagEnd::Paragraph)
        );
        if boundary
            && let Some(s) = span.take()
            && let Some(level) = out.last().map(|i| i.level)
        {
            if broke {
                out.push(ListItem {
                    level,
                    marker: String::new(),
                    text: String::new(),
                });
            }
            if let Some(item) = out.last_mut() {
                item.text = join_soft_breaks(list[s].trim_end());
            }
            broke = true;
        }
        match event {
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                let level = lists.len().saturating_sub(1);
                let marker = match lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => ["•", "◦", "▪"][level % 3].to_string(),
                };
                out.push(ListItem {
                    level,
                    marker,
                    text: String::new(),
                });
                broke = false;
            }
            _ if boundary => {}
            _ => {
                let s = span.get_or_insert_with(|| range.clone());
                s.end = s.end.max(range.end);
            }
        }
    }
    out
}

/// A blank line between items makes a list "loose", and StyledText then puts each item's text on a line below its
/// bullet: the list is made tight.
fn tighten(list: &str) -> String {
    list.lines()
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A part of a list cut at a code block, as a block of its own: without the indent it had inside the item, which would
/// make it read as code.
fn push_list_piece(out: &mut Vec<Block>, piece: &str, depth: u8) {
    let mut lines = piece.lines().skip_while(|l| l.trim().is_empty()).peekable();
    let Some(first) = lines.peek() else { return };
    let indent = first.len() - first.trim_start_matches(' ').len();
    let marker = first.trim_start();
    let digits = marker.trim_start_matches(|c: char| c.is_ascii_digit());
    let is_list = ["- ", "* ", "+ "].iter().any(|m| marker.starts_with(m))
        || (digits.len() < marker.len() && (digits.starts_with(". ") || digits.starts_with(") ")));
    let text = lines
        .map(|l| &l[l.len().min(indent).min(l.len() - l.trim_start_matches(' ').len())..])
        .collect::<Vec<_>>()
        .join("\n");
    // shortcut: a loose list that follows loose text in the same piece stays loose, when someone writes one.
    out.push(if is_list {
        block(Kind::List, tighten(&text), depth)
    } else {
        block(Kind::Text, text.trim_end(), depth)
    });
}

/// How many times a quote or heading inside a list is cut out and split again. Each time is a call of its own, so a
/// line of thousands of `- > ` would overflow the stack, and each parses the rest again; what is deeper (notes rarely
/// pass two) is shown as its source.
const MAX_NESTED: u8 = 4;

pub fn blocks(src: &str) -> Vec<Block> {
    blocks_at(src, 0)
}

fn blocks_at(src: &str, level: u8) -> Vec<Block> {
    let src = &*prepare(src);
    let options = options();
    let mut events = Parser::new_ext(src, options).into_offset_iter().peekable();
    let mut out = Vec::new();
    let mut depth: u8 = 0;
    while let Some((event, range)) = events.next() {
        let slice = |r: std::ops::Range<usize>| {
            let s = &src[r];
            if depth > 0 { unquote(s, depth) } else { s.to_string() }
        };
        match event {
            Event::Start(Tag::BlockQuote(_)) => depth = depth.saturating_add(1),
            Event::End(TagEnd::BlockQuote(_)) => depth = depth.saturating_sub(1),
            Event::Start(Tag::Paragraph) => {
                let mut image = None;
                let mut other = false;
                let mut alt = String::new();
                // Formatting inside the description does not make the paragraph more than an image.
                let mut inside = false;
                while let Some((e, _)) = events.next_if(|(e, _)| !matches!(e, Event::End(TagEnd::Paragraph))) {
                    match e {
                        Event::Start(Tag::Image { dest_url, .. }) if image.is_none() => {
                            image = Some(dest_url.to_string());
                            inside = true;
                        }
                        Event::End(TagEnd::Image) => inside = false,
                        Event::Text(t) | Event::Code(t) if inside => alt.push_str(&t),
                        _ if inside => {}
                        _ => other = true,
                    }
                }
                events.next();
                match image {
                    Some(url) if !other => out.push(Block {
                        url,
                        ..block(Kind::Image, alt, depth)
                    }),
                    _ => out.push(block(Kind::Text, slice(range).trim_end(), depth)),
                }
            }
            Event::Start(Tag::List(_)) => {
                let mut nesting = 1;
                // StyledText has no code blocks, quotes or headings: the list is cut around each one.
                let mut from = range.start;
                let mut code: Option<(std::ops::Range<usize>, String, String)> = None;
                // The events of a quote or heading already cut out.
                let mut cut = 0..0;
                for (e, r) in events.by_ref() {
                    // Only what lies inside it: the list's own end event carries the whole list's range.
                    if cut.start <= r.start && r.end <= cut.end {
                        continue;
                    }
                    match e {
                        Event::Start(Tag::BlockQuote(_) | Tag::Heading { .. }) => {
                            push_list_piece(&mut out, &slice(from..r.start), depth);
                            let inner: Vec<_> = slice(r.clone()).lines().map(|l| l.trim_start().to_string()).collect();
                            let inner = inner.join("\n");
                            let nested = if level < MAX_NESTED {
                                blocks_at(&inner, level + 1)
                            } else {
                                vec![block(Kind::Raw, inner, 0)]
                            };
                            out.extend(nested.into_iter().map(|mut b| {
                                b.depth = b.depth.saturating_add(depth);
                                b
                            }));
                            from = r.end;
                            cut = r;
                        }
                        Event::Start(Tag::List(_)) => nesting += 1,
                        Event::End(TagEnd::List(_)) => nesting -= 1,
                        Event::Start(Tag::CodeBlock(kind)) => code = Some((r, String::new(), info(kind))),
                        Event::Text(t) => {
                            if let Some((_, text, _)) = &mut code {
                                text.push_str(&t);
                            }
                        }
                        Event::End(TagEnd::CodeBlock) => {
                            if let Some((at, text, lang)) = code.take() {
                                push_list_piece(&mut out, &slice(from..at.start), depth);
                                out.push(Block {
                                    lang,
                                    ..block(Kind::Code, text.trim_end_matches('\n'), depth)
                                });
                                from = at.end;
                            }
                        }
                        _ => {}
                    }
                    if nesting == 0 {
                        break;
                    }
                }
                if from == range.start {
                    out.push(block(Kind::List, tighten(&slice(range)), depth));
                } else {
                    push_list_piece(&mut out, &slice(from..range.end), depth);
                }
            }
            Event::Start(Tag::Heading { level, .. }) => {
                // The inline source only: the `#`s and the underline of a setext heading are left out.
                let (mut from, mut to) = (usize::MAX, 0);
                for (e, r) in events.by_ref() {
                    if matches!(e, Event::End(TagEnd::Heading(_))) {
                        break;
                    }
                    from = from.min(r.start);
                    to = to.max(r.end);
                }
                let text = if from < to { slice(from..to) } else { String::new() };
                out.push(block(Kind::Heading(level as u8), text, depth));
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let mut code = String::new();
                for (e, _) in events.by_ref() {
                    match e {
                        Event::Text(t) => code.push_str(&t),
                        Event::End(TagEnd::CodeBlock) => break,
                        _ => {}
                    }
                }
                out.push(Block {
                    lang: info(kind),
                    ..block(Kind::Code, code.trim_end_matches('\n'), depth)
                });
            }
            Event::Rule => out.push(block(Kind::Rule, "", depth)),
            Event::Start(Tag::Table(alignments)) => {
                let mut rows: Vec<Vec<String>> = Vec::new();
                // Where the inline content of the open cell starts and ends in the source.
                let mut cell: Option<(usize, usize)> = None;
                for (e, r) in events.by_ref() {
                    match e {
                        Event::End(TagEnd::Table) => break,
                        Event::Start(Tag::TableHead | Tag::TableRow) => rows.push(Vec::new()),
                        Event::Start(Tag::TableCell) => cell = Some((usize::MAX, 0)),
                        Event::End(TagEnd::TableCell) => {
                            let (from, to) = cell.take().unwrap_or((0, 0));
                            let text = if from < to {
                                src[from..to].to_string()
                            } else {
                                String::new()
                            };
                            if let Some(row) = rows.last_mut() {
                                row.push(text);
                            }
                        }
                        _ => {
                            if let Some((from, to)) = &mut cell {
                                (*from, *to) = ((*from).min(r.start), (*to).max(r.end));
                            }
                        }
                    }
                }
                let align = alignments
                    .iter()
                    .map(|a| match a {
                        Alignment::Center => Align::Center,
                        Alignment::Right => Align::Right,
                        Alignment::None | Alignment::Left => Align::Left,
                    })
                    .collect();
                out.push(Block {
                    rows,
                    align,
                    ..block(Kind::Table, "", depth)
                });
            }
            Event::Start(Tag::HtmlBlock) => {
                for (e, _) in events.by_ref() {
                    if matches!(e, Event::End(TagEnd::HtmlBlock)) {
                        break;
                    }
                }
                out.push(block(Kind::Raw, slice(range).trim_end(), depth));
            }
            _ => {}
        }
    }
    out
}

/// The cells of a table row, split at the pipes that are not escaped.
pub(crate) fn cells(row: &str) -> Vec<&str> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let (mut out, mut from, mut escaped) = (Vec::new(), 0, false);
    for (i, c) in row.char_indices() {
        if c == '|' && !escaped {
            out.push(row[from..i].trim());
            from = i + 1;
        }
        // As the parser reads it: also the second `\` of `\\|` keeps the pipe in the cell.
        escaped = c == '\\';
    }
    // What follows the closing pipe is nothing, not a cell.
    if from < row.len() {
        out.push(row[from..].trim());
    }
    out
}

/// Rewrites a table (lines that start with `|`, the second one `---`): `align` pads every column to its widest cell,
/// otherwise each cell has one space around it. None when the text is not a table.
/// shortcut: cells are padded on the right even in `--:` and `:-:` columns, when someone asks for the padding to follow.
pub fn format_table(table: &str, align: bool) -> Option<String> {
    if !table.lines().all(|l| l.trim_start().starts_with('|')) {
        return None;
    }
    let mut rows: Vec<Vec<&str>> = table.lines().map(cells).collect();
    if rows.len() < 2 {
        return None;
    }
    let marks: Vec<(bool, bool)> = rows
        .remove(1)
        .into_iter()
        .map(|c| {
            let (left, c) = c.strip_prefix(':').map_or((false, c), |c| (true, c));
            let (right, c) = c.strip_suffix(':').map_or((false, c), |c| (true, c));
            (!c.is_empty() && c.bytes().all(|b| b == b'-')).then_some((left, right))
        })
        .collect::<Option<_>>()?;
    let columns = rows.iter().map(Vec::len).max()?.max(marks.len());
    let widths: Vec<usize> = (0..columns)
        .map(|i| {
            let widest = rows.iter().filter_map(|r| r.get(i)).map(|c| c.chars().count()).max();
            widest.unwrap_or(0).max(1)
        })
        .collect();
    let indent = &table[..table.len() - table.trim_start().len()];
    let mut out: Vec<String> = rows
        .iter()
        .map(|row| {
            let mut line = format!("{indent}|");
            for (i, &width) in widths.iter().enumerate() {
                let cell = row.get(i).copied().unwrap_or("");
                let width = if align { width } else { 0 };
                line.push_str(&format!(" {cell:<width$} |"));
            }
            line
        })
        .collect();
    let mut separator = format!("{indent}|");
    for (i, &width) in widths.iter().enumerate() {
        let (left, right) = marks.get(i).copied().unwrap_or_default();
        let colon = |on: bool| if on { ":" } else { "" };
        let total = if align {
            width + 2
        } else {
            2 + usize::from(left) + usize::from(right)
        };
        let dashes = "-".repeat(total - usize::from(left) - usize::from(right));
        separator.push_str(&format!("{}{dashes}{}|", colon(left), colon(right)));
    }
    out.insert(1, separator);
    Some(out.join("\n"))
}

/// CSV, or TSV when there is a tab, as an aligned table with the first row as the header. Blank lines are dropped.
/// None for fewer than two columns (prose is not a table), a quote left open, or a text that is already a table.
/// shortcut: no `;` as the separator, when someone's spreadsheet exports that.
pub fn csv_to_table(text: &str) -> Option<String> {
    if text.trim_start().starts_with('|') {
        return None;
    }
    let tsv = text.contains('\t');
    let separator = if tsv { '\t' } else { ',' };
    let (mut rows, mut row, mut field, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut chars = text.chars().chain(['\n']).peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.next_if_eq(&'"').is_some() => field.push('"'),
                '"' => quoted = false,
                // A cell is one line.
                '\n' => field.push(' '),
                _ => field.push(c),
            }
        } else if c == '"' && !tsv && field.trim().is_empty() {
            field.clear();
            quoted = true;
        } else if c == separator || c == '\n' {
            row.push(field.trim().replace("\\|", "|").replace('|', "\\|"));
            field.clear();
            if c == '\n' {
                if row.len() > 1 || !row[0].is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
                row.clear();
            }
        } else {
            field.push(c);
        }
    }
    let columns = rows.iter().map(Vec::len).max()?;
    if quoted || columns < 2 {
        return None;
    }
    let line = |cells: &[String]| format!("| {} |", cells.join(" | "));
    let mut out: Vec<String> = rows.iter().map(|r| line(r)).collect();
    out.insert(1, line(&vec!["-".to_string(); columns]));
    format_table(&out.join("\n"), true)
}

/// Whole lines as a code block (`"code"`), a `"numbered"` or `"bullets"` list, or else the alert `how` names.
pub fn wrap_lines(lines: &str, how: &str) -> String {
    if how == "code" {
        // A fence inside the text must not close the block.
        let mut fence = "```".to_string();
        while lines.contains(&fence) {
            fence.push('`');
        }
        return format!("{fence}\n{lines}\n{fence}");
    }
    if how == "numbered" || how == "bullets" {
        let mut number = 0;
        let items = lines.split('\n').map(|line| {
            let text = line.trim_start();
            if text.is_empty() {
                return line.to_string();
            }
            number += 1;
            let indent = &line[..line.len() - text.len()];
            match how {
                "numbered" => format!("{indent}{number}. {text}"),
                _ => format!("{indent}- {text}"),
            }
        });
        return items.collect::<Vec<_>>().join("\n");
    }
    let mut out = format!("> [!{}]", how.to_ascii_uppercase());
    for line in lines.split('\n') {
        out.push_str(if line.is_empty() { "\n>" } else { "\n> " });
        out.push_str(line);
    }
    out
}

/// The text of some inline Markdown without its markup.
pub fn plain(inline: &str) -> String {
    Parser::new_ext(inline, options())
        .filter_map(|e| match e {
            Event::Text(t) | Event::Code(t) => Some(t.into_string()),
            Event::SoftBreak | Event::HardBreak => Some(" ".into()),
            _ => None,
        })
        .collect()
}

/// Each heading as (plain text, GitHub's anchor for it).
pub fn headings(src: &str) -> Vec<(String, String)> {
    let mut used = std::collections::HashSet::new();
    blocks(src)
        .into_iter()
        .filter(|b| matches!(b.kind, Kind::Heading(_)))
        .map(|b| {
            let title = plain(&b.text);
            let base: String = title
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
                .map(|c| if c == ' ' { '-' } else { c })
                .collect();
            let mut slug = base.clone();
            let mut n = 0;
            while !used.insert(slug.clone()) {
                n += 1;
                slug = format!("{base}-{n}");
            }
            (title, slug)
        })
        .collect()
}

/// The link targets written in one line of text,with the bytes each takes: bare `http(s)://` addresses (also inside
/// `<>`) and, with `markdown`, the target of `[text](target)` and `![alt](target)`.
/// shortcut: one line at a time and no reference definitions (`[a]: path`), when someone uses those.
pub fn links(line: &str, markdown: bool) -> Vec<(Range<usize>, &str)> {
    let mut out: Vec<(Range<usize>, &str)> = Vec::new();
    if markdown {
        for (i, _) in line.match_indices("](") {
            let rest = &line[i + 2..];
            let skipped = rest.len() - rest.trim_start().len();
            let rest = &rest[skipped..];
            let mut start = i + 2 + skipped;
            let len = if let Some(inner) = rest.strip_prefix('<') {
                start += 1;
                inner.find('>').unwrap_or(0)
            } else {
                // Up to the closing parenthesis or a title; parentheses inside the target come in pairs.
                let mut open = 0;
                rest.find(|c: char| {
                    match c {
                        '(' => open += 1,
                        ')' if open == 0 => return true,
                        ')' => open -= 1,
                        c => return c.is_whitespace(),
                    }
                    false
                })
                .unwrap_or(0)
            };
            if len > 0 {
                out.push((start..start + len, &line[start..start + len]));
            }
        }
    }
    for (start, _) in line.match_indices("http") {
        let rest = &line[start..];
        let Some(host) = rest.strip_prefix("http://").or_else(|| rest.strip_prefix("https://")) else {
            continue;
        };
        if out.iter().any(|(r, _)| r.contains(&start)) {
            continue;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || "<>\"'`".contains(c))
            .unwrap_or(rest.len());
        let mut url = &rest[..end];
        // The punctuation of the sentence around it, and a bracket that closes one opened before the address.
        loop {
            let extra = |open: char, close: char| url.matches(close).count() > url.matches(open).count();
            match url.chars().next_back() {
                Some('.' | ',' | ';' | ':' | '!' | '?') => {}
                Some(')') if extra('(', ')') => {}
                Some(']') if extra('[', ']') => {}
                _ => break,
            }
            url = &url[..url.len() - 1];
        }
        if url.len() > rest.len() - host.len() {
            out.push((start..start + url.len(), url));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipe_after_two_backslashes_does_not_split_the_cell() {
        assert_eq!(cells(r"| a \\| b | c |"), [r"a \\| b", "c"]);
    }

    #[test]
    fn deeply_nested_quotes_in_lists_do_not_overflow_the_stack() {
        // A test thread has a smaller stack than the window's.
        let found = blocks(&format!("{}x\n", "- > ".repeat(10_000)));
        assert!(found.iter().any(|b| b.kind == Kind::Raw && b.text.ends_with('x')));
    }

    #[test]
    fn headings_get_githubs_anchors() {
        let found = headings("# Hello *You*!\n\n```\n# not\n```\n\n## Ação 2\n\n## Ação 2\n");
        let slugs: Vec<&str> = found.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(slugs, ["hello-you", "ação-2", "ação-2-1"]);
        assert_eq!(found[0].0, "Hello You!");
    }

    #[test]
    fn selected_lines_become_blocks_and_lists() {
        assert_eq!(wrap_lines("a\nb", "code"), "```\na\nb\n```");
        assert_eq!(wrap_lines("```\nx\n```", "code"), "````\n```\nx\n```\n````");
        assert_eq!(wrap_lines("a\n\n  b", "numbered"), "1. a\n\n  2. b");
        assert_eq!(wrap_lines("a\n\n  b", "bullets"), "- a\n\n  - b");
        for kind in ["note", "important", "warning", "tip"] {
            let head = format!("> [!{}]", kind.to_uppercase());
            assert_eq!(wrap_lines("a\n\nb", kind), format!("{head}\n> a\n>\n> b"));
        }
    }

    #[test]
    fn tables_are_aligned_and_compacted() {
        let compact = "| Item | Vantagem |\n|--|--|\n| Casa condomínio | Não pode |";
        let aligned = "| Item            | Vantagem |\n|-----------------|----------|\n| Casa condomínio | Não pode |";
        assert_eq!(format_table(compact, true).as_deref(), Some(aligned));
        assert_eq!(format_table(aligned, false).as_deref(), Some(compact));
        // Colons stay, escaped pipes do not split, short rows are filled, the indent is kept.
        assert_eq!(
            format_table("  |a|b|c\n  |:---|--:|:-:|\n  | x \\| y |", false).as_deref(),
            Some("  | a | b | c |\n  |:--|--:|:--:|\n  | x \\| y |  |  |")
        );
        assert_eq!(format_table("| a |\n| b |", true), None);
        assert_eq!(format_table("| a |", true), None);
        assert_eq!(format_table("text\n|--|", true), None);

        // CSV: quotes hold separators, quotes and line breaks; pipes are escaped; short rows are filled.
        assert_eq!(
            csv_to_table("name, note\n\n\"Doe, J\", \"say \"\"a|b\"\"\nnow\"\nx").as_deref(),
            Some(
                "| name   | note           |\n|--------|----------------|\n\
                 | Doe, J | say \"a\\|b\" now |\n| x      |                |"
            )
        );
        // TSV: commas and quotes are text, an empty first cell stays.
        assert_eq!(
            csv_to_table("\tb\n\"1\",2\t3").as_deref(),
            Some("|       | b |\n|-------|---|\n| \"1\",2 | 3 |")
        );
        assert_eq!(csv_to_table("just prose\nmore"), None);
        assert_eq!(csv_to_table("a,\"open\nb,c"), None);
        assert_eq!(csv_to_table("| a, b |\n|--|"), None);
    }

    #[test]
    fn links_are_found_with_their_place_in_the_line() {
        let targets = |line, md| links(line, md).into_iter().map(|(_, t)| t).collect::<Vec<_>>();
        assert_eq!(
            targets("[a](one.md) ![b](<my pic.png>) [c](d_(e).md \"title\")", true),
            ["one.md", "my pic.png", "d_(e).md"]
        );
        assert_eq!(
            targets("see https://a.org/x_(y). (http://b.org), <https://c.org>", false),
            ["https://a.org/x_(y)", "http://b.org", "https://c.org"]
        );
        // Not twice when the address is a link's target; not a link in code that only looks like one.
        assert_eq!(targets("[a](https://a.org)", true), ["https://a.org"]);
        assert!(targets("list[i](x) http:// [a]()", false).is_empty());
        let line = "é [a](b.md)";
        assert_eq!(&line[links(line, true)[0].0.clone()], "b.md");
    }

    #[test]
    fn a_code_block_keeps_its_language() {
        for src in [
            "```rust\nx\n```",
            "- a\n\n  ```rust\n  x\n  ```",
            "> ```rust\n> x\n> ```",
        ] {
            let code = blocks(src).into_iter().find(|b| b.kind == Kind::Code).unwrap();
            assert_eq!(code.lang, "rust", "{src}");
        }
    }

    #[test]
    fn code_markup_reads_back_as_the_code() {
        let code = "<b> `x` *y* _z_ &amp; \\\n\n\tif a  <  2 { </font> }  \n# no\n- no\n1. no\n   ```\n    deep";
        let tokens = vec![vec![(0..3, Role::Keyword), (4..7, Role::Plain)]];
        let markup = code_markup(code, &tokens, |r| (r == Role::Keyword).then_some("#000000"));
        let mut back = String::new();
        for event in Parser::new(&markup) {
            match event {
                Event::Text(t) => back.push_str(&t),
                Event::HardBreak => back.push('\n'),
                Event::InlineHtml(tag) => assert!(tag.starts_with("<font ") || &*tag == "</font>", "{tag}"),
                Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => {}
                other => panic!("{other:?} in {markup:?}"),
            }
        }
        // An empty line holds one no-break space, and a tab went to the next stop.
        let expected = code.replace("\n\n", "\n \n").replace('\t', "    ");
        assert_eq!(back.replace('\u{a0}', " "), expected);
        assert!(markup.starts_with("<font color=\"#000000\">\\<b\\></font>"), "{markup}");
    }

    fn kinds(src: &str) -> Vec<Kind> {
        blocks(src).iter().map(|b| b.kind).collect()
    }

    #[test]
    fn heading_text_has_no_hashes() {
        let b = blocks("## Hello *you*\n");
        assert_eq!(b, vec![block(Kind::Heading(2), "Hello *you*", 0)]);
        assert_eq!(blocks("Title\n=====\n")[0].text, "Title");
    }

    #[test]
    fn soft_breaks_join_and_hard_breaks_stay() {
        assert_eq!(join_soft_breaks("a\nb"), "a b");
        assert_eq!(join_soft_breaks("a \r\n   b"), "a b");
        assert_eq!(join_soft_breaks("- a\n  b\n- c"), "- a b\n- c");
        for hard in ["a  \nb", "a\\\nb", "- a\n- b", "a\n\nb"] {
            assert_eq!(join_soft_breaks(hard), hard);
        }
    }

    #[test]
    fn a_list_is_cut_into_its_items() {
        let items = |src| {
            list_items(src)
                .into_iter()
                .map(|i| (i.level, i.marker, i.text))
                .collect::<Vec<_>>()
        };
        let row = |level, marker: &str, text: &str| (level, marker.to_string(), text.to_string());
        assert_eq!(
            items("- **a**\n  more\n  - [b](c.md) `d`\n    - e\n- f"),
            [
                row(0, "•", "**a** more"),
                row(1, "◦", "[b](c.md) `d`"),
                row(2, "▪", "e"),
                row(0, "•", "f")
            ]
        );
        assert_eq!(items("3. a\n3. b"), [row(0, "3.", "a"), row(0, "4.", "b")]);
        assert_eq!(
            items("- a\n\n  b\n-"),
            [row(0, "•", "a"), row(0, "", "b"), row(0, "•", "")]
        );
    }

    #[test]
    fn paragraph_and_list_keep_their_source() {
        let b = blocks("Some **bold** text\nand more.\n\n- one\n  - nested\n- two\n");
        assert_eq!(kinds("a\n\n- x\n- y\n"), vec![Kind::Text, Kind::List]);
        assert_eq!(b[0].text, "Some **bold** text\nand more.");
        assert_eq!(b[1].text, "- one\n  - nested\n- two");
        assert_eq!(b.len(), 2);
    }

    #[test]
    fn a_loose_list_is_made_tight() {
        assert_eq!(blocks("- a\n  - b\n\n- c\n\n")[0].text, "- a\n  - b\n- c");
    }

    #[test]
    fn code_rule_table_html() {
        let b = blocks("```rust\nfn main() {}\n```\n\n---\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<div>x</div>\n");
        let code = block(Kind::Code, "fn main() {}", 0);
        assert_eq!(
            b[0],
            Block {
                lang: "rust".into(),
                ..code
            }
        );
        assert_eq!(b[1].kind, Kind::Rule);
        assert_eq!(b[2].kind, Kind::Table);
        assert_eq!(b[2].rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert_eq!(b[3].kind, Kind::Raw);
    }

    #[test]
    fn table_cells_keep_inline_markdown_and_alignment() {
        let b = blocks("> | **a** | n | c |\n> |:--|--:|:-:|\n> | `x\\|y` | 2 |\n");
        assert_eq!(b[0].align, vec![Align::Left, Align::Right, Align::Center]);
        assert_eq!(b[0].rows[0], vec!["**a**", "n", "c"]);
        // A short row is padded by the parser; an escaped pipe stays in its cell.
        assert_eq!(b[0].rows[1], vec!["`x\\|y`", "2", ""]);
        assert_eq!(b[0].depth, 1);
    }

    #[test]
    fn quotes_count_their_depth_and_lose_their_markers() {
        let b = blocks("> one\n> two\n>\n> > deep\n");
        assert_eq!(b[0], block(Kind::Text, "one\ntwo", 1));
        assert_eq!(b[1], block(Kind::Text, "deep", 2));
        assert_eq!(blocks("after\n")[0].depth, 0);
    }

    #[test]
    fn an_image_alone_is_a_block_but_not_in_a_sentence() {
        let b = blocks("![a cat](img/cat.png)\n\ntext ![inline](x.png) here\n");
        assert_eq!(
            b[0],
            Block {
                kind: Kind::Image,
                text: "a cat".into(),
                url: "img/cat.png".into(),
                lang: String::new(),
                depth: 0,
                rows: Vec::new(),
                align: Vec::new(),
            }
        );
        assert_eq!(b[1].kind, Kind::Text);
    }

    fn texts(src: &str) -> Vec<(Kind, String)> {
        blocks(src).into_iter().map(|b| (b.kind, b.text)).collect()
    }

    #[test]
    fn reference_links_get_their_address_and_inline_images_their_description() {
        let src = "A [one][1], a [Two][] and a ![small *icon*](x.png) here.\n\n[1]: https://a.org\n[two]: b.md\n";
        assert_eq!(
            texts(src),
            [(
                Kind::Text,
                "A [one](<https://a.org>), a [Two](<b.md>) and a small icon here.".into()
            )]
        );
        // A linked badge becomes a link on its description; a picture of its own stays a picture.
        assert_eq!(
            texts("[![badge](b.png)](https://c.org)\n")[0].1,
            "[badge](https://c.org)"
        );
        assert_eq!(kinds("![a][p]\n\n[p]: cat.png\n"), [Kind::Image]);
    }

    #[test]
    fn code_inside_a_list_is_its_own_block() {
        let src = "- step:\n\n  ```sh\n  make\n  ```\n\n  then this\n\n- second\n";
        assert_eq!(
            texts(src),
            [
                (Kind::List, "- step:".into()),
                (Kind::Code, "make".into()),
                (Kind::Text, "then this\n\n- second".into()),
            ]
        );
        assert_eq!(texts("- a\n\n  ```\n  x\n  ```\n- b\n")[2], (Kind::List, "- b".into()));
    }

    #[test]
    fn quotes_and_headings_that_styled_text_cannot_draw_are_cut_out() {
        assert_eq!(blocks("> > one\n> > two\n")[0], block(Kind::Text, "one\ntwo", 2));
        assert_eq!(
            texts("- a\n  > q\n  > r\n- b\n"),
            [
                (Kind::List, "- a".into()),
                (Kind::Text, "q\nr".into()),
                (Kind::List, "- b".into())
            ]
        );
        assert_eq!(blocks("- a\n  > q\n")[1].depth, 1);
        // What follows such a list is still there.
        for src in ["- a\n  > q\n\nafter\n", "- # T\n\nafter\n", "- > q\n\nafter\n"] {
            assert_eq!(texts(src).last(), Some(&(Kind::Text, "after".into())), "{src:?}");
        }
        assert_eq!(kinds("- # T\n- b\n"), [Kind::List, Kind::Heading(1), Kind::List]);
        assert_eq!(kinds("![**bold** alt](a.png)\n"), [Kind::Image]);
        assert_eq!(blocks("![**bold** alt](a.png)\n")[0].text, "bold alt");
    }

    #[test]
    fn empty_text_has_no_blocks() {
        assert!(blocks("").is_empty());
    }
}
