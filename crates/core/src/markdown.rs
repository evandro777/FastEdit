//! Splits a Markdown text into the blocks the view shows. Slint's `StyledText` draws the inline parts (bold, links,
//! lists...) but not headings, quotes, rules, code blocks or images, so those are separate blocks here, and every other
//! block keeps its own source for `StyledText` to parse.
use std::collections::HashMap;
use std::ops::Range;

use crate::html::{Piece, pieces};
use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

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
    /// What the view cannot draw (an HTML table, `pre`, script or style), shown as its source.
    Raw,
    /// The title of a `> [!NOTE]` box, drawn like `Text` in the box's color.
    Alert,
    /// An HTML element styled to break the page there when printed.
    PageBreak,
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
    /// The `> [!NOTE]` box it sits in: 1 note, 2 tip, 3 important, 4 warning, 5 caution; 0 for none.
    pub alert: u8,
    /// The next block is in the same quote: its bar runs on without a gap.
    pub joins: bool,
    /// An HTML image's `width` in pixels; 0 for none.
    pub width: u16,
    /// HTML `align`: 0 left, 1 center, 2 right. shortcut: lists, tables and code stay left, until someone centers one.
    pub halign: u8,
    /// Where a linked image goes; empty for none.
    pub link: String,
    /// The `#name` that jumps to this block: a heading's anchor or a footnote's.
    pub anchor: String,
    /// A heading written as an HTML tag: the export names those apart from the Markdown ones.
    pub html: bool,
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
        alert: 0,
        joins: false,
        width: 0,
        halign: 0,
        link: String::new(),
        anchor: String::new(),
        html: false,
    }
}

/// Whether a text is only HTML images, with or without links around them: it is drawn as images, not as inline text.
fn only_images(src: &str) -> bool {
    let pieces = pieces(src.trim());
    pieces.iter().all(|p| match p {
        Piece::Text(t) => t.trim().is_empty(),
        Piece::Comment => true,
        Piece::Tag { name, .. } => name == "a" || name == "img",
    }) && pieces
        .iter()
        .any(|p| matches!(p, Piece::Tag { name, .. } if name == "img"))
}

fn halign(value: &str) -> u8 {
    match value.to_ascii_lowercase().as_str() {
        "center" => 1,
        "right" => 2,
        _ => 0,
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

/// What the view and the export read on top of that. Not the lint, which rewrites files.
pub(crate) fn gfm() -> Options {
    options() | Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES | Options::ENABLE_GFM
}

/// GitHub's name for a `> [!NOTE]` box. Part of the document, as on GitHub, so not translated.
pub(crate) fn alert(kind: BlockQuoteKind) -> &'static str {
    match kind {
        BlockQuoteKind::Note => "Note",
        BlockQuoteKind::Tip => "Tip",
        BlockQuoteKind::Important => "Important",
        BlockQuoteKind::Warning => "Warning",
        BlockQuoteKind::Caution => "Caution",
    }
}

fn superscript(n: usize) -> String {
    n.to_string()
        .bytes()
        .map(|d| ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'][usize::from(d - b'0')])
        .collect()
}

/// The footnotes referred to, in the order of their first reference: the position is the number.
fn footnotes(src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if src.contains("[^") {
        for event in Parser::new_ext(src, gfm()) {
            if let Event::FootnoteReference(label) = event
                && !out.iter().any(|l| **l == *label)
            {
                out.push(label.to_string());
            }
        }
    }
    out
}

/// What an HTML tag's pair becomes in Markdown: its marks, or a link for `<a href>`.
fn pair(name: &str, attrs: &[(String, String)]) -> Option<(String, String)> {
    if name == "a" {
        let href = &attrs.iter().find(|a| a.0 == "href")?.1;
        return (!href.contains(['<', '>', '\n', '\r'])).then(|| ("[".into(), format!("](<{href}>)")));
    }
    marks(name).map(|(start, end)| (start.into(), end.into()))
}

/// HTML the view does not draw, so neither it nor the export renders it: both show the source.
/// shortcut: HTML tables and `pre`, until someone needs them drawn.
pub(crate) fn shown_as_source(name: &str) -> bool {
    ["script", "style", "table", "pre"].contains(&name)
}

/// The Markdown that opens and closes what an HTML tag does. StyledText refuses every tag but `<u>`.
/// shortcut: `**` next to a space or punctuation may show as typed, when someone writes `<b> x </b>`.
fn marks(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "b" | "strong" => Some(("**", "**")),
        "i" | "em" => Some(("*", "*")),
        "s" | "del" | "strike" => Some(("~~", "~~")),
        "code" | "kbd" => Some(("`\u{a0}", "\u{a0}`")),
        "u" => Some(("<u>", "</u>")),
        _ => None,
    }
}

/// Where a `\` goes so that a line which follows a `<br>` does not start a list, heading, quote or rule.
fn block_start(text: &str) -> Option<usize> {
    let line = text.lines().next().unwrap_or("").trim_end();
    let first = line.chars().next()?;
    let spaced = |rest: &str| rest.is_empty() || rest.starts_with([' ', '\t']);
    let rule = "-*_=".contains(first) && line.chars().all(|c| c == first || c == ' ');
    if "#>".contains(first) || rule || ("-+*".contains(first) && spaced(&line[1..])) {
        return Some(0);
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    (digits > 0 && line[digits..].starts_with(['.', ')']) && spaced(&line[digits + 1..])).then_some(digits)
}

/// `block_start` for every hard break of a text put together here.
fn defuse_breaks(text: &str) -> String {
    let mut parts = text.split("\\\n");
    let mut out = parts.next().unwrap_or("").to_string();
    for part in parts {
        let part = part.trim_start_matches([' ', '\t']);
        out.push_str("\\\n");
        match block_start(part) {
            Some(at) => out.extend([&part[..at], "\\", &part[at..]]),
            None => out.push_str(part),
        }
    }
    out
}

/// An HTML block as the view can draw it: its text, headings, images and rules (page breaks included).
/// `aligns` holds the open elements that can align what is inside them: a `div` may span several Markdown blocks.
fn html_blocks(src: &str, depth: u8, aligns: &mut Vec<(String, u8)>) -> Vec<Block> {
    let pieces = pieces(src);
    // The address of the open `<a>`, for an image inside it.
    let mut href: Option<String> = None;
    if pieces
        .iter()
        .any(|p| matches!(p, Piece::Tag { name, .. } if shown_as_source(name)))
    {
        return vec![block(Kind::Raw, src.trim_end(), depth)];
    }
    let mut out = Vec::new();
    let mut text = String::new();
    let mut kind = Kind::Text;
    // The tags still open, where they began and what their pair becomes: a mark is written only for a pair.
    let mut open: Vec<(String, usize, (String, String))> = Vec::new();
    let flush = |out: &mut Vec<Block>, text: &mut String, kind: Kind, aligns: &[(String, u8)]| {
        let t = text.trim().trim_end_matches('\\').trim_end();
        if !t.is_empty() {
            out.push(Block {
                halign: aligns.last().map_or(0, |a| a.1),
                html: true,
                ..block(kind, defuse_breaks(t), depth)
            });
        }
        text.clear();
    };
    for piece in pieces {
        match piece {
            Piece::Comment => {}
            Piece::Text(t) => {
                for c in t.chars() {
                    if !c.is_ascii_whitespace() {
                        text.push(c);
                    } else if !text.is_empty() && !text.ends_with([' ', '\n']) {
                        text.push(' ');
                    }
                }
            }
            Piece::Tag {
                name, closing, attrs, ..
            } => {
                let attr = |key: &str| attrs.iter().find(|a| a.0 == key).map(|a| a.1.as_str());
                let page_break = attr("style").is_some_and(|s| s.contains("break-before") || s.contains("break-after"));
                let level = name.strip_prefix('h').and_then(|n| n.parse::<u8>().ok());
                if name == "a" {
                    href = attr("href").filter(|_| !closing).map(|h| h.replace("&amp;", "&"));
                }
                let aligning = level.is_some() || ["p", "div", "center"].contains(&name.as_str());
                if aligning {
                    // What came before keeps the alignment it was written under.
                    flush(&mut out, &mut text, kind, aligns);
                    if !closing {
                        let inherited = aligns.last().map_or(0, |a| a.1);
                        let own = if name == "center" {
                            1
                        } else {
                            attr("align").map_or(inherited, halign)
                        };
                        aligns.push((name.clone(), own));
                    } else if let Some(i) = aligns.iter().rposition(|a| a.0 == name) {
                        aligns.truncate(i);
                    }
                }
                if name == "hr" || (page_break && !closing) {
                    flush(&mut out, &mut text, kind, aligns);
                    open.clear();
                    let kind = if name == "hr" { Kind::Rule } else { Kind::PageBreak };
                    out.push(block(kind, "", depth));
                } else if name == "img" {
                    flush(&mut out, &mut text, kind, aligns);
                    open.clear();
                    out.push(Block {
                        halign: aligns.last().map_or(0, |a| a.1),
                        link: href.clone().unwrap_or_default(),
                        url: attr("src").unwrap_or_default().replace("&amp;", "&"),
                        // A percentage does not parse and the image keeps its own size.
                        width: attr("width").and_then(|w| w.parse().ok()).unwrap_or(0),
                        ..block(Kind::Image, attr("alt").unwrap_or_default(), depth)
                    });
                } else if level.is_some() || ["p", "div", "center", "summary", "details", "li"].contains(&name.as_str())
                {
                    flush(&mut out, &mut text, kind, aligns);
                    open.clear();
                    kind = match level {
                        Some(level) if !closing => Kind::Heading(level),
                        _ => Kind::Text,
                    };
                } else if name == "br" {
                    if !text.trim().is_empty() {
                        text.push_str("\\\n");
                    }
                } else if !closing {
                    if let Some(becomes) = pair(&name, &attrs) {
                        open.push((name, text.len(), becomes));
                    }
                } else if let Some(i) = open.iter().rposition(|o| o.0 == name) {
                    let (_, from, (start, end)) = open.swap_remove(i);
                    open.truncate(i);
                    text.insert_str(from, &start);
                    text.push_str(&end);
                }
            }
        }
    }
    flush(&mut out, &mut text, kind, aligns);
    // A paragraph or heading cannot hold the Markdown that follows, closed or not.
    aligns.retain(|a| a.0 == "div" || a.0 == "center");
    out
}

/// Whether an image is all its paragraph has, or all but a link around it.
fn stands_alone(paragraph: &str, image: &str) -> bool {
    paragraph == image
        || paragraph
            .strip_prefix('[')
            .and_then(|p| p.strip_prefix(image))
            .is_some_and(|rest| rest.starts_with("](") && rest.ends_with(')') && rest.matches("](").count() == 1)
}

/// Rewrites what only works with the whole document in view, before it is cut into blocks that are drawn one by one:
/// `[text][label]` links get their address in place, and an image inside other text (StyledText has none) becomes its
/// description. An image that is a paragraph of its own stays. Inline HTML becomes Markdown or goes.
fn prepare(src: &str) -> String {
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let mut paragraph = 0..0;
    // The open reference link: its address and where its text ends.
    let mut link: Option<(String, usize)> = None;
    // The open image that goes: its source range and its description.
    let mut image: Option<(std::ops::Range<usize>, String)> = None;
    let mut in_heading = false;
    let mut in_table = false;
    // The opening tags not yet closed, with the index of their edit, and the `<br>`s with nothing after them yet.
    let mut open: Vec<(String, usize, (String, String))> = Vec::new();
    let mut breaks: Vec<usize> = Vec::new();
    // Where the last tag that went from the start of a line ended: one right after it is at the start too.
    let mut gone_to: Option<usize> = None;
    // StyledText has no footnotes: each reference, and the label of its definition, becomes a raised number.
    let notes = footnotes(src);
    let number = |label: &str| notes.iter().position(|l| l == label).map(|i| superscript(i + 1));
    for (event, range) in Parser::new_ext(src, gfm()).into_offset_iter() {
        if let Some((_, end)) = &mut link
            && !matches!(event, Event::End(TagEnd::Link))
        {
            *end = (*end).max(range.end);
        }
        if matches!(
            event,
            Event::Start(Tag::Paragraph | Tag::Item | Tag::List(_) | Tag::TableCell | Tag::Heading { .. })
                | Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableCell | TagEnd::Heading(_))
        ) {
            open.clear();
            breaks.clear();
        }
        // A `<br>` breaks only when text follows: a `\` at the end of a block would show.
        if matches!(event, Event::Text(_) | Event::Code(_)) {
            for i in breaks.drain(..) {
                let (range, with): &mut (std::ops::Range<usize>, String) = &mut edits[i];
                let rest = src[range.end..].trim_start_matches([' ', '\t']);
                if rest.starts_with(['\r', '\n']) {
                    range.end = src.len() - rest.len();
                    *with = "\\".into();
                } else {
                    *with = "\\\n".into();
                    let from = src.len() - rest.len();
                    range.end = from;
                    if let Some(at) = block_start(rest) {
                        edits.push((from + at..from + at, "\\".into()));
                    }
                }
            }
        }
        match event {
            Event::FootnoteReference(label) => {
                if let Some(n) = number(&label) {
                    edits.push((range, format!("[{n}](#fn-{n})")));
                }
            }
            Event::Start(Tag::FootnoteDefinition(label)) => {
                if let Some(n) = number(&label)
                    && let Some(at) = src[range.clone()].find("[^")
                {
                    let from = range.start + at + 2;
                    edits.push((from..from + label.len(), n));
                }
            }
            Event::Start(Tag::Table(_)) => in_table = true,
            Event::End(TagEnd::Table) => in_table = false,
            Event::InlineHtml(_) if only_images(&src[paragraph.clone()]) => {}
            Event::InlineHtml(html) => match pieces(&html).first() {
                Some(Piece::Tag { name, closing, .. }) if name == "br" => {
                    // In a table or heading a newline would cut the line: a cell does its own.
                    if !in_table && !in_heading && !closing {
                        breaks.push(edits.len());
                        edits.push((range, String::new()));
                    }
                }
                Some(Piece::Tag {
                    name, closing, attrs, ..
                }) => {
                    let mut with = String::new();
                    if name == "img" {
                        // As a Markdown image inside text: its description.
                        with = attrs
                            .iter()
                            .find(|a| a.0 == "alt")
                            .map_or_else(String::new, |a| a.1.clone());
                    } else if !closing {
                        if let Some(becomes) = pair(name, attrs) {
                            open.push((name.clone(), edits.len(), becomes));
                        }
                    } else if let Some(i) = open.iter().rposition(|o| &o.0 == name) {
                        let (_, at, (start, end)) = open.swap_remove(i);
                        open.truncate(i);
                        edits[at].1 = start;
                        with = end;
                    }
                    // Gone from the start of a line, it must not leave a heading or list the source does not have.
                    let line = &src[..range.start];
                    let line = &line[line.rfind('\n').map_or(0, |i| i + 1)..];
                    let after_gone = gone_to
                        .and_then(|end| src.get(end..range.start))
                        .is_some_and(|between| between.trim_matches([' ', '\t']).is_empty());
                    if with.is_empty() && (line.trim_start_matches([' ', '>']).is_empty() || after_gone) {
                        gone_to = Some(range.end);
                        let rest = src[range.end..].trim_start_matches([' ', '\t']);
                        if let Some(at) = block_start(rest) {
                            let at = src.len() - rest.len() + at;
                            edits.push((at..at, "\\".into()));
                        }
                    }
                    edits.push((range, with));
                }
                Some(Piece::Comment) => edits.push((range, String::new())),
                _ => {}
            },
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
            Event::Start(Tag::Image { .. }) if !stands_alone(src[paragraph.clone()].trim(), &src[range.clone()]) => {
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
    for (event, range) in Parser::new_ext(src, gfm()).into_offset_iter() {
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
    for (event, range) in Parser::new_ext(list, gfm()).into_offset_iter() {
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
            Event::TaskListMarker(done) => {
                if let Some(item) = out.last_mut() {
                    let check = if done { "☑" } else { "☐" };
                    // A numbered item keeps its number.
                    item.marker = match item.marker.ends_with('.') {
                        true => format!("{} {check}", item.marker),
                        false => check.into(),
                    };
                }
            }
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
    let mut out = blocks_at(src, 0);
    let mut used = Anchors::new();
    for b in out.iter_mut().filter(|b| matches!(b.kind, Kind::Heading(_))) {
        b.anchor = anchor(&plain(&b.text), &mut used);
    }
    out
}

fn blocks_at(src: &str, level: u8) -> Vec<Block> {
    let src = &*prepare(src);
    let mut events = Parser::new_ext(src, gfm()).into_offset_iter().peekable();
    let mut out = Vec::new();
    let mut depth: u8 = 0;
    // The number of the footnote definition whose first paragraph is still to come.
    let mut note: Option<String> = None;
    // Where each open quote's blocks begin.
    let mut quotes: Vec<usize> = Vec::new();
    // The open HTML elements that align what is inside them.
    let mut aligns: Vec<(String, u8)> = Vec::new();
    while let Some((event, range)) = events.next() {
        let slice = |r: std::ops::Range<usize>| {
            let s = &src[r];
            if depth > 0 { unquote(s, depth) } else { s.to_string() }
        };
        // An HTML block aligns its own; what Markdown adds takes the element around it.
        let first = out.len();
        let html = matches!(event, Event::Start(Tag::HtmlBlock));
        match event {
            Event::Start(Tag::BlockQuote(kind)) => {
                depth = depth.saturating_add(1);
                quotes.push(out.len());
                if let Some(kind) = kind {
                    out.push(block(Kind::Alert, format!("**{}**", alert(kind)), depth));
                }
            }
            Event::Start(Tag::FootnoteDefinition(label)) => note = Some(label.into_string()),
            Event::End(TagEnd::BlockQuote(kind)) => {
                depth = depth.saturating_sub(1);
                if let Some(from) = quotes.pop() {
                    let inside = &mut out[from..];
                    let last = inside.len().saturating_sub(1);
                    inside[..last].iter_mut().for_each(|b| b.joins = true);
                    if let Some(kind) = kind {
                        // An inner box closed first and keeps its own color.
                        for b in inside.iter_mut().filter(|b| b.alert == 0) {
                            b.alert = kind as u8 + 1;
                        }
                    }
                }
            }
            Event::Start(Tag::Paragraph) => {
                let mut image = None;
                let mut other = false;
                let mut alt = String::new();
                // Formatting inside the description does not make the paragraph more than an image.
                let mut inside = false;
                // Where the link around the image goes.
                let mut link = String::new();
                while let Some((e, _)) = events.next_if(|(e, _)| !matches!(e, Event::End(TagEnd::Paragraph))) {
                    match e {
                        Event::Start(Tag::Link { dest_url, .. }) if image.is_none() => link = dest_url.to_string(),
                        Event::End(TagEnd::Link) if !inside => {}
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
                        link,
                        ..block(Kind::Image, alt, depth)
                    }),
                    _ if only_images(&slice(range.clone())) => {
                        out.extend(html_blocks(&slice(range), depth, &mut aligns.clone()));
                    }
                    _ => {
                        let text = slice(range);
                        let (text, anchor) = match note.take() {
                            Some(n) => (format!("{n} {}", text.trim_end()), format!("fn-{n}")),
                            None => (text.trim_end().to_string(), String::new()),
                        };
                        out.push(Block {
                            anchor,
                            ..block(Kind::Text, text, depth)
                        });
                    }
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
                // The `<br>`s of the open cell.
                let mut brs: Vec<std::ops::Range<usize>> = Vec::new();
                for (e, r) in events.by_ref() {
                    if let Event::InlineHtml(html) = &e
                        && matches!(pieces(html).first(), Some(Piece::Tag { name, .. }) if name == "br")
                    {
                        brs.push(r.clone());
                    }
                    match e {
                        Event::End(TagEnd::Table) => break,
                        Event::Start(Tag::TableHead | Tag::TableRow) => rows.push(Vec::new()),
                        Event::Start(Tag::TableCell) => cell = Some((usize::MAX, 0)),
                        Event::End(TagEnd::TableCell) => {
                            let (from, to) = cell.take().unwrap_or((0, 0));
                            let mut text = String::new();
                            if from < to {
                                let mut at = from;
                                for br in brs.drain(..) {
                                    text.push_str(&src[at..br.start]);
                                    text.push_str("\\\n");
                                    at = br.end;
                                }
                                text.push_str(&src[at..to]);
                                // A break with nothing after it would show its `\`.
                                while let Some(t) = text.trim_end().strip_suffix('\\') {
                                    text.truncate(t.len());
                                }
                                text = defuse_breaks(&text);
                            }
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
                out.extend(html_blocks(&slice(range), depth, &mut aligns));
            }
            _ => {}
        }
        if !html && let Some(&(_, halign)) = aligns.last() {
            for b in &mut out[first..] {
                if matches!(b.kind, Kind::Text | Kind::Heading(_) | Kind::Image) {
                    b.halign = halign;
                }
            }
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

/// The Markdown for a heading that has a link or code, all of it bold; None when plain text draws it as well.
pub fn rich_heading(inline: &str) -> Option<String> {
    let marked = Parser::new_ext(inline, gfm()).any(|e| matches!(e, Event::Code(_) | Event::Start(Tag::Link { .. })));
    marked.then(|| format!("**{}**", join_soft_breaks(inline.trim())))
}

/// Each heading as (plain text, GitHub's anchor for it).
pub fn headings(src: &str) -> Vec<(String, String)> {
    let mut used = Anchors::new();
    blocks(src)
        .into_iter()
        .filter(|b| matches!(b.kind, Kind::Heading(_)))
        .map(|b| {
            let title = plain(&b.text);
            let slug = anchor(&title, &mut used);
            (title, slug)
        })
        .collect()
}

/// Each heading of the source as (level 1 to 6, plain text, byte offset), for "Go to heading".
pub fn outline(src: &str) -> Vec<(u8, String, usize)> {
    let mut out = Vec::new();
    let mut open: Option<(u8, String, usize)> = None;
    for (event, range) in Parser::new_ext(src, gfm()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => open = Some((level as u8, String::new(), range.start)),
            Event::End(TagEnd::Heading(_)) => out.extend(open.take()),
            Event::Text(t) | Event::Code(t) => {
                if let Some(h) = &mut open {
                    h.1.push_str(&t);
                }
            }
            _ => {}
        }
    }
    out
}

/// The lines (from 0) of each fenced code block, fences included, for the editor's background. A plain line scan, as it
/// runs on every edit.
/// shortcut: no fences inside quotes, and an indented block holding ``` counts, until someone meets either.
pub fn fenced_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut open: Option<(char, usize, usize)> = None;
    let mut count = 0;
    for (i, line) in lines.enumerate() {
        count = i + 1;
        let line = line.trim_start();
        let Some(mark @ ('`' | '~')) = line.chars().next() else {
            continue;
        };
        let line = line.trim_end();
        let len = line.chars().take_while(|&c| c == mark).count();
        let rest = &line[len..];
        match open {
            None if len >= 3 && !(mark == '`' && rest.contains('`')) => open = Some((mark, len, i)),
            Some((m, n, from)) if m == mark && len >= n && rest.is_empty() => {
                out.push(from..i + 1);
                open = None;
            }
            _ => {}
        }
    }
    // A fence left open runs to the end.
    out.extend(open.map(|(_, _, from)| from..count));
    out
}

/// GitHub's anchor for a heading's plain text, numbered when an earlier one took it.
pub(crate) fn anchor(title: &str, used: &mut Anchors) -> String {
    let base: String = title
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect();
    let Some(&last) = used.get(&base) else {
        used.insert(base.clone(), 0);
        return base;
    };
    // From the number given last: counting from 1 each time is quadratic in a changelog of equal titles.
    let mut n = last;
    loop {
        n += 1;
        let slug = format!("{base}-{n}");
        if !used.contains_key(&slug) {
            used.insert(slug.clone(), 0);
            used.insert(base, n);
            return slug;
        }
    }
}

/// The anchors taken, each with the last number it was given as a base.
pub(crate) type Anchors = HashMap<String, usize>;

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
    fn headings_and_fences_are_found() {
        let src = "# A `b`\n\n````\n```\n# no\n````\n\n## C\n~~~\nopen";
        let found: Vec<_> = outline(src);
        assert_eq!(found[0], (1, "A b".to_string(), 0));
        assert_eq!(found[1].1, "C");
        assert_eq!(found.len(), 2);
        assert_eq!(fenced_lines(src.split('\n')), [2..6, 8..10]);
        assert!(fenced_lines(["``` a ` b"].into_iter()).is_empty());
    }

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
    fn a_number_already_taken_is_skipped() {
        let mut used = Anchors::new();
        let got: Vec<_> = ["a", "a", "a-1", "a"].map(|t| anchor(t, &mut used)).into();
        assert_eq!(got, ["a", "a-1", "a-1-1", "a-2"]);
    }

    #[test]
    fn tags_that_go_leave_no_heading_or_list_behind() {
        for src in [
            "<a name=\"x\"></a># Title",
            "<span></span> # x",
            "<a id=\"t\"></a>- item",
        ] {
            let got = blocks(src);
            assert!(got.len() == 1 && got[0].kind == Kind::Text, "{src}: {:?}", got[0].text);
        }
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
        assert_eq!(
            b,
            vec![Block {
                anchor: "hello-you".into(),
                ..block(Kind::Heading(2), "Hello *you*", 0)
            }]
        );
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
        let b = blocks("```rust\nfn main() {}\n```\n\n---\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<pre>x</pre>\n");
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
    fn inline_html_becomes_markdown() {
        let text = |src| blocks(src)[0].text.clone();
        assert_eq!(
            text("a<br>b <strong>c</strong> <kbd>K</kbd> <u>u</u> <span>s</span><!-- no -->"),
            "a\\\nb **c** `\u{a0}K\u{a0}` <u>u</u> s"
        );
        assert_eq!(text("line<br>  \nnext"), "line\\\nnext");
        assert_eq!(text("a <b>lone<br>"), "a lone");
        for (src, out) in [
            ("a<br>- b", "a\\\n\\- b"),
            ("a<br> # b", "a\\\n\\# b"),
            ("a<br>---", "a\\\n\\---"),
            ("a<br>2. b", "a\\\n2\\. b"),
            ("a<br>**b**", "a\\\n**b**"),
        ] {
            assert_eq!((kinds(src), text(src)), (vec![Kind::Text], out.to_string()), "{src}");
        }
        assert_eq!(blocks("| - a<br>- b |\n|---|\n")[0].rows[0], vec!["- a\\\n\\- b"]);
        let table = blocks("| a<br>b | c<br> |\n|---|---|\n| 1 | 2 |\n");
        assert_eq!(table[0].rows, vec![vec!["a\\\nb", "c"], vec!["1", "2"]]);
    }

    #[test]
    fn github_extras_are_drawn() {
        let items = list_items("- [ ] a\n- [x] b\n\n1. [x] c");
        let rows: Vec<_> = items.iter().map(|i| (&*i.marker, &*i.text)).collect();
        assert_eq!(rows[..2], [("☐", "a"), ("☑", "b")]);
        assert_eq!(list_items("1. [x] c")[0].marker, "1. ☑");
        assert_eq!(
            blocks("> [!NOTE]\n> read me\n"),
            [
                Block {
                    alert: 1,
                    joins: true,
                    ..block(Kind::Alert, "**Note**", 1)
                },
                Block {
                    alert: 1,
                    ..block(Kind::Text, "read me", 1)
                }
            ]
        );
        let alerts: Vec<_> = blocks("> [!CAUTION]\n> a\n\n> plain\n")
            .iter()
            .map(|b| b.alert)
            .collect();
        assert_eq!(alerts, [5, 5, 0]);
        let b = blocks("[^b]: second\n\nx[^a] y[^b]\n\n[^a]: first\n");
        let texts: Vec<_> = b.iter().map(|b| &*b.text).collect();
        assert_eq!(texts, ["² second", "x[¹](#fn-¹) y[²](#fn-²)", "¹ first"]);
        let anchors: Vec<_> = b.iter().map(|b| &*b.anchor).collect();
        assert_eq!(anchors, ["fn-²", "", "fn-¹"]);
    }

    #[test]
    fn an_html_link_is_a_markdown_link() {
        let src = "<a href=\"b.md\">go <b>now</b></a> <a name=\"x\">here</a>";
        assert_eq!(blocks(src)[0].text, "[go **now**](<b.md>) here");
        assert_eq!(
            blocks("<p><a href='https://x.org'>x</a></p>")[0].text,
            "[x](<https://x.org>)"
        );
    }

    #[test]
    fn anchors_alignment_and_linked_images() {
        let b = blocks("# A [b](c.md)\n\n## A b\n");
        assert_eq!([&*b[0].anchor, &*b[1].anchor], ["a-b", "a-b-1"]);
        assert_eq!(blocks("# <a href=\"x.md\">T</a>\n")[0].text, "[T](<x.md>)");

        let src = "<div align=\"center\">\n\n# T\n\ntext\n\n<p align=\"right\">r</p>\n\nstill\n\n</div>\n\nafter\n";
        let aligned: Vec<_> = blocks(src).iter().map(|b| b.halign).collect();
        assert_eq!(aligned, [1, 1, 2, 1, 0]);

        for src in [
            "[![alt](i.png)](go.md)\n",
            "<a href=\"go.md\"><img src=\"i.png\" alt=\"alt\"></a>\n",
            "<p><a href=\"go.md\"><img src=\"i.png\" alt=\"alt\"></a></p>\n",
        ] {
            let b = blocks(src);
            assert_eq!(
                (b.len(), b[0].kind, &*b[0].url, &*b[0].link, &*b[0].text),
                (1, Kind::Image, "i.png", "go.md", "alt"),
                "{src}"
            );
        }
        // Beside text they stay links.
        assert_eq!(blocks("see [![alt](i.png)](go.md)\n")[0].text, "see [alt](go.md)");
    }

    #[test]
    fn html_blocks_are_drawn() {
        assert_eq!(
            kinds("<div style=\"page-break-before: always; break-before: page;\"></div>\n"),
            [Kind::PageBreak]
        );
        assert_eq!(kinds("<hr>\n"), [Kind::Rule]);
        assert_eq!(blocks("<img src=\"a.png\" width=\"200\">\n")[0].width, 200);
        assert!(blocks("<!-- note -->\n\n<div align=\"center\">\n\n</div>\n").is_empty());
        let b = blocks("<p align=\"center\"><img src=\"a.png\" alt=\"x\"></p>\n");
        assert_eq!((b[0].kind, &*b[0].url, &*b[0].text), (Kind::Image, "a.png", "x"));
        let b = blocks("<h2>Title</h2>\n<details>\n<summary>More <b>here</b></summary>\n");
        assert_eq!(
            b,
            [
                Block {
                    anchor: "title".into(),
                    html: true,
                    ..block(Kind::Heading(2), "Title", 0)
                },
                Block {
                    html: true,
                    ..block(Kind::Text, "More **here**", 0)
                }
            ]
        );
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
        // The quote goes on under the first block, so its bar does.
        assert_eq!(
            b[0],
            Block {
                joins: true,
                ..block(Kind::Text, "one\ntwo", 1)
            }
        );
        assert_eq!(b[1], block(Kind::Text, "deep", 2));
        assert_eq!(blocks("after\n")[0].depth, 0);
        let apart: Vec<_> = blocks("> a\n\n\n<!-- -->\n\n> b\n").iter().map(|b| b.joins).collect();
        assert_eq!(apart, [false, false]);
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
                alert: 0,
                joins: false,
                width: 0,
                halign: 0,
                link: String::new(),
                anchor: String::new(),
                html: false,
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
        // Badges in a row become links on their descriptions; a picture of its own stays a picture.
        assert_eq!(
            texts("[![a](a.png)](https://a.org) [![b](b.png)](https://b.org)\n")[0].1,
            "[a](https://a.org) [b](https://b.org)"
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
