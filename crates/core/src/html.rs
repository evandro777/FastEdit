//! Markdown to a standalone HTML page, for "Export as HTML". Code blocks are colored with the same `Role`s as the
//! Markdown view (`<span class="tN">`, N being the role's number); the page's CSS says what each color is.
use std::ops::Range;

use pulldown_cmark::{CowStr, Event, Parser, Tag, TagEnd};

use crate::highlight::{self, Role};
use crate::markdown::{Anchors, Kind, alert, anchor, blocks, gfm, info, plain, shown_as_source};
use crate::preview::{ALERT_ICONS, custom_alert};

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// The code as escaped HTML, each run of a role other than `Plain` in a `<span>`. `tokens` are the colored byte
/// ranges of each line, as `highlight::code` gives them.
pub fn code_html(code: &str, tokens: &[Vec<(Range<usize>, Role)>]) -> String {
    let mut out = String::new();
    for (n, line) in code.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let mut done = 0;
        for (range, role) in tokens.get(n).into_iter().flatten() {
            if *role == Role::Plain || range.start < done || range.end > line.len() {
                continue;
            }
            out.push_str(&escape(&line[done..range.start]));
            out.push_str(&format!(
                "<span class=\"t{}\">{}</span>",
                *role as u8,
                escape(&line[range.clone()])
            ));
            done = range.end;
        }
        out.push_str(&escape(&line[done..]));
    }
    out
}

/// Whether following a link to `url` could run script. Browsers skip blanks and control characters in the scheme.
fn runs_script(url: &str) -> bool {
    let url: String = url
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    ["javascript:", "vbscript:", "data:"].iter().any(|s| url.starts_with(s))
}

/// A piece of raw HTML.
pub(crate) enum Piece<'a> {
    Text(&'a str),
    Comment,
    Tag {
        /// Lowercase.
        name: String,
        closing: bool,
        /// Lowercase names; values as written, empty for a bare attribute.
        attrs: Vec<(String, String)>,
        raw: &'a str,
    },
}

/// The tag `s` starts with; None when its `<` is only text.
fn tag(s: &str) -> Option<Piece<'_>> {
    let mut rest = s.strip_prefix('<')?;
    let closing = rest.starts_with('/');
    rest = &rest[usize::from(closing)..];
    let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '-')?;
    let (name, mut rest) = rest.split_at(end);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut attrs = Vec::new();
    loop {
        let spaced = rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '/');
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if let Some(after) = rest.strip_prefix('>') {
            return Some(Piece::Tag {
                name: name.to_ascii_lowercase(),
                closing,
                attrs,
                raw: &s[..s.len() - after.len()],
            });
        }
        let end = rest.find(|c: char| c.is_ascii_whitespace() || "=/>\"'<".contains(c))?;
        if !spaced || end == 0 {
            return None;
        }
        let key = rest[..end].to_ascii_lowercase();
        rest = &rest[end..];
        let mut value = "";
        if let Some(after) = rest.trim_start().strip_prefix('=') {
            let after = after.trim_start();
            if let Some(quote) = after.chars().next().filter(|c| matches!(c, '"' | '\'')) {
                (value, rest) = after[1..].split_once(quote)?;
            } else {
                let end = after.find(|c: char| c.is_ascii_whitespace() || c == '>')?;
                (value, rest) = after.split_at(end);
            }
        }
        attrs.push((key, value.to_string()));
    }
}

pub(crate) fn pieces(html: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let (mut from, mut at) = (0, 0);
    while let Some(i) = html[at..].find('<').map(|i| at + i) {
        let s = &html[i..];
        let found = if let Some(body) = s.strip_prefix("<!--") {
            // As a browser reads it, an open comment runs to the end.
            let len = body.find("-->").map_or(s.len(), |n| n + 7);
            Some((Piece::Comment, len))
        } else {
            tag(s).map(|t| {
                let len = match &t {
                    Piece::Tag { raw, .. } => raw.len(),
                    _ => 1,
                };
                (t, len)
            })
        };
        match found {
            Some((piece, len)) => {
                if from < i {
                    out.push(Piece::Text(&html[from..i]));
                }
                out.push(piece);
                at = i + len;
                from = at;
            }
            None => at = i + 1,
        }
    }
    if from < html.len() {
        out.push(Piece::Text(&html[from..]));
    }
    out
}

const TAGS: &str = "a abbr b blockquote br caption center cite code col colgroup dd del details div dl dt em figcaption \
    figure h1 h2 h3 h4 h5 h6 hr i img ins kbd li mark ol p pre q s samp small span strike strong sub summary sup table \
    tbody td tfoot th thead tr tt u ul var wbr";
const ATTRS: &str = "align alt colspan dir height href id lang name open rowspan src start style title valign width";

/// Raw HTML for a shared page: only known tags and attributes, each written anew; anything else is shown as text.
fn sanitize(html: &str, image: &impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    for piece in pieces(html) {
        match piece {
            Piece::Comment => {}
            // `&` stays, so `&nbsp;` and friends still work.
            Piece::Text(t) => out.push_str(&t.replace('<', "&lt;").replace('>', "&gt;")),
            Piece::Tag { name, raw, .. } if !TAGS.split_whitespace().any(|t| t == name) => out.push_str(&escape(raw)),
            Piece::Tag {
                name, closing: true, ..
            } => out.push_str(&format!("</{name}>")),
            Piece::Tag { name, attrs, .. } => {
                out.push('<');
                out.push_str(&name);
                for (key, value) in attrs {
                    if !ATTRS.split_whitespace().any(|a| a == key) {
                        continue;
                    }
                    // Escaped again below, so the browser reads exactly what is checked here.
                    let mut value = value.replace("&amp;", "&");
                    if key == "href" || key == "src" {
                        if runs_script(&value) {
                            value = "#".into();
                        } else if key == "src" && name == "img" {
                            value = image(&value).unwrap_or(value);
                        }
                    } else if key == "style" {
                        // Page breaks only: no `url()` fetches or overlays.
                        value = value
                            .split(';')
                            .map(str::trim)
                            .filter(|d| {
                                let d = d.to_ascii_lowercase();
                                d.starts_with("break-") || d.starts_with("page-break-")
                            })
                            .collect::<Vec<_>>()
                            .join("; ");
                        if value.is_empty() {
                            continue;
                        }
                    }
                    out.push_str(&format!(" {key}=\"{}\"", escape(&value)));
                }
                out.push('>');
            }
        }
    }
    out
}

/// Tags that format a run of text. A browser reopens an unclosed one in every block after it.
const INLINE: &str = "a abbr b cite code del em i ins kbd mark q s samp small span strike strong sub sup tt u var";

fn is_inline(name: &str) -> bool {
    INLINE.split_whitespace().any(|t| t == name)
}

/// The closing tags an HTML block lacks for its inline ones.
fn unclosed(html: &str) -> String {
    let mut open = Vec::new();
    for piece in pieces(html) {
        if let Piece::Tag { name, closing, .. } = piece
            && is_inline(&name)
        {
            if !closing {
                open.push(name);
            } else if let Some(i) = open.iter().rposition(|o| *o == name) {
                open.remove(i);
            }
        }
    }
    open.iter().rev().map(|name| format!("</{name}>")).collect()
}

/// The view's anchors (GitHub's) for the headings, in order: (those of Markdown headings, those of `<hN>` tags). Taken
/// from the view's blocks, so a link that works there works on the page. An `<hN>` anchor comes with the name its title
/// gives, to find the tag it belongs to.
fn anchors(src: &str) -> (Vec<String>, Vec<(String, String)>) {
    let (html, markdown): (Vec<_>, Vec<_>) = blocks(src)
        .into_iter()
        .filter(|b| matches!(b.kind, Kind::Heading(_)))
        .partition(|b| b.html);
    let mut markdown: Vec<String> = markdown.into_iter().map(|b| b.anchor).collect();
    let html = html.into_iter().map(|b| (slug(&plain(&b.text)), b.anchor)).collect();
    // Ids go on by position. Where the two read a different number of headings (broken HTML around one), name the
    // page's own, so one cannot shift all that follow.
    let mut titles: Vec<String> = Vec::new();
    let mut inside = false;
    for event in Parser::new_ext(src, gfm()) {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                titles.push(String::new());
                inside = true;
            }
            Event::End(TagEnd::Heading(_)) => inside = false,
            Event::Text(t) | Event::Code(t) if inside => titles.iter_mut().last().into_iter().for_each(|h| *h += &t),
            _ => {}
        }
    }
    if titles.len() != markdown.len() {
        let mut used = Anchors::new();
        markdown = titles.iter().map(|t| anchor(t, &mut used)).collect();
    }
    (markdown, html)
}

/// The anchor a title alone would get.
fn slug(title: &str) -> String {
    anchor(title, &mut Anchors::new())
}

/// Writes on each `<hN>` the id of the next of `ids` that has its title. Matched by title and not by count, so a heading
/// the two read differently loses its own id and shifts no other.
fn name_headings(html: &str, ids: &mut &[(String, String)]) -> String {
    let heading = |name: &str| matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
    // Not at an image or a rule: the view's heading goes on after one (a logo above the title).
    let ends = |name: &str| heading(name) || ["p", "div", "center", "summary", "details", "li"].contains(&name);
    let pieces = pieces(html);
    let mut out = String::new();
    for (i, piece) in pieces.iter().enumerate() {
        match piece {
            Piece::Text(t) => out.push_str(t),
            Piece::Comment => {}
            Piece::Tag {
                name,
                closing,
                attrs,
                raw,
            } => {
                let id = (!closing && heading(name)).then(|| {
                    let mut title = String::new();
                    for piece in pieces[i + 1..]
                        .iter()
                        .take_while(|p| !matches!(p, Piece::Tag { name, .. } if ends(name)))
                    {
                        match piece {
                            Piece::Text(t) => title.push_str(t),
                            Piece::Tag { name, .. } if name == "br" => title.push(' '),
                            // After the title, the view starts another block there.
                            Piece::Tag { name, .. } if (name == "img" || name == "hr") && !title.trim().is_empty() => {
                                break;
                            }
                            _ => {}
                        }
                    }
                    let title = title.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
                    // `plain`, as the view's name has it: `&amp;` is `&` there.
                    let want = slug(&plain(&title));
                    let at = ids.iter().position(|id| !title.is_empty() && id.0 == want)?;
                    let found = ids[at].1.clone();
                    *ids = &ids[at + 1..];
                    Some(found)
                });
                match id.flatten().filter(|id| !id.is_empty()) {
                    Some(id) if !attrs.iter().any(|a| a.0 == "id") => {
                        out.push_str(&format!("<{name} id=\"{id}\"{}", &raw[name.len() + 1..]));
                    }
                    _ => out.push_str(raw),
                }
            }
        }
    }
    out
}

/// A whole page for `src`. `image` may give another address for an image's target (a `data:` URL, to embed it); None
/// keeps the target. Raw HTML goes through
/// `sanitize`: a shared page runs no script of the document's, only `copy.js` when it has a code block.
pub fn to_html(src: &str, title: &str, css: &str, image: impl Fn(&str) -> Option<String>) -> String {
    let mut normalized = String::new();
    let mut titles = Vec::new();
    let mut copied = 0;
    if src.contains("[!") {
        let mut source = Parser::new_ext(src, gfm()).into_offset_iter().peekable();
        while let Some((event, quote)) = source.next() {
            if !matches!(event, Event::Start(Tag::BlockQuote(None))) {
                continue;
            }
            let Some((Event::Start(Tag::Paragraph), paragraph)) = source.peek() else {
                continue;
            };
            let line = src[paragraph.start..].lines().next().unwrap_or_default();
            if let Some((marker, title)) = custom_alert(line) {
                titles.push((normalized.len() + quote.start - copied, title));
                normalized.push_str(&src[copied..paragraph.start + marker.len() + 1]);
                copied = paragraph.start + line.len();
            }
        }
    }
    let src = if copied == 0 {
        src
    } else {
        normalized.push_str(&src[copied..]);
        &normalized
    };
    let mut titles = titles.into_iter().peekable();
    let mut events = Vec::new();
    // The info string and the text of the code block being read.
    let mut code: Option<(String, String)> = None;
    let mut has_code = false;
    // The HTML block being read: it comes a line at a time, and a tag may span lines.
    let mut block: Option<String> = None;
    // Inline tags still open: name, index of the event, and the tag as typed. It stays text until its pair arrives.
    let mut open: Vec<(String, usize, CowStr)> = Vec::new();
    // The headings' ids, found first: an id sits on the opening tag, before the text it is made of.
    let (ids, raw_ids) = anchors(src);
    let (mut ids, mut raw_ids) = (ids.into_iter(), raw_ids.as_slice());
    for (event, range) in Parser::new_ext(src, gfm()).into_offset_iter() {
        if matches!(
            event,
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell | TagEnd::Item)
        ) {
            open.clear();
        }
        match event {
            Event::InlineHtml(t) if block.is_none() => {
                let html = sanitize(&t, &image);
                match pieces(&t).first() {
                    Some(Piece::Tag { name, closing, .. }) if is_inline(name) => {
                        if !closing {
                            open.push((name.clone(), events.len(), html.into()));
                            events.push(Event::Text(t));
                        } else if let Some(i) = open.iter().rposition(|o| o.0 == *name) {
                            events[open[i].1] = Event::InlineHtml(open[i].2.clone());
                            open.truncate(i);
                            events.push(Event::InlineHtml(html.into()));
                        } else {
                            events.push(Event::Text(t));
                        }
                    }
                    // The view drops these inside text.
                    Some(Piece::Tag { name, .. }) if name == "table" || name == "pre" => {}
                    _ => events.push(Event::InlineHtml(html.into())),
                }
            }
            Event::Start(Tag::Heading {
                level, classes, attrs, ..
            }) => events.push(Event::Start(Tag::Heading {
                level,
                id: ids.next().map(CowStr::from),
                classes,
                attrs,
            })),
            Event::Start(Tag::BlockQuote(Some(kind))) => {
                events.push(Event::Start(Tag::BlockQuote(Some(kind))));
                let icon = ALERT_ICONS[kind as usize];
                let label = match titles.next_if(|(start, _)| *start == range.start) {
                    Some((_, title)) => escape(title),
                    None => format!("<strong>{}</strong>", alert(kind)),
                };
                events.push(Event::Html(
                    format!("<p class=\"alert-title\"><span aria-hidden=\"true\">{icon}</span> {label}</p>\n").into(),
                ));
            }
            Event::Start(Tag::HtmlBlock) => block = Some(String::new()),
            Event::End(TagEnd::HtmlBlock) => {
                let html = block.take().unwrap_or_default();
                let source = pieces(&html)
                    .iter()
                    .any(|p| matches!(p, Piece::Tag { name, .. } if shown_as_source(name)));
                let html = if source {
                    // What the view only shows as source is not rendered here either.
                    format!("<pre><code>{}</code></pre>\n", escape(html.trim_end()))
                } else {
                    name_headings(&sanitize(&html, &image), &mut raw_ids) + &unclosed(&html)
                };
                events.push(Event::Html(html.into()));
            }
            Event::Start(Tag::CodeBlock(kind)) => code = Some((info(kind), String::new())),
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, text)) = code.take() {
                    let body = match highlight::code(&lang, &text) {
                        Some(tokens) => code_html(&text, &tokens),
                        None => escape(&text),
                    };
                    // The class is what `copy.js` looks for; `sanitize` lets no document write one.
                    events.push(Event::Html(
                        format!("<div class=\"code\"><pre><code>{body}</code></pre></div>\n").into(),
                    ));
                    has_code = true;
                }
            }
            Event::Text(t) => match code.as_mut() {
                Some((_, text)) => text.push_str(&t),
                None => events.push(Event::Text(t)),
            },
            // Inline HTML outside a block is taken above.
            Event::Html(t) | Event::InlineHtml(t) => {
                if let Some(html) = block.as_mut() {
                    html.push_str(&t);
                }
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = if runs_script(&dest_url) { "#".into() } else { dest_url };
                events.push(Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }));
            }
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = image(&dest_url).map_or(dest_url, CowStr::from);
                events.push(Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                }));
            }
            other => events.push(other),
        }
    }
    let mut body = String::new();
    pulldown_cmark::html::push_html(&mut body, events.into_iter());
    if has_code {
        body += concat!("<script>\n", include_str!("copy.js"), "</script>\n");
    }
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n<style>\n{css}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
        escape(title)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_html_reads_back_as_the_code() {
        let code = "<b> &amp; \"x\"\n\n\tfn a()  ";
        let tokens = vec![
            vec![(0..3, Role::Keyword), (4..9, Role::Plain)],
            vec![],
            vec![(1..3, Role::Function)],
        ];
        let html = code_html(code, &tokens);
        assert!(
            html.starts_with("<span class=\"t7\">&lt;b&gt;</span> &amp;amp;"),
            "{html}"
        );
        assert!(html.contains("\t<span class=\"t8\">fn</span> a()  "), "{html}");
        let mut back = String::new();
        let mut in_tag = false;
        for c in html.chars() {
            match c {
                '<' => in_tag = true,
                '>' if in_tag => in_tag = false,
                c if !in_tag => back.push(c),
                _ => {}
            }
        }
        let back = back
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&");
        assert_eq!(back, code);
    }

    #[test]
    fn a_page_has_the_blocks_the_text_has() {
        let src = "# Hi <i>\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```nolang\nif a < b {}\n```\n\n<script>x()</script>\n\n![alt](pic one.png)\n";
        let page = to_html(src, "A <b> & \"c\"", "p{}\n", |_| None);
        assert!(
            page.contains("<title>A &lt;b&gt; &amp; &quot;c&quot;</title>"),
            "{page}"
        );
        assert!(page.contains("<h1 id=\"hi\">Hi &lt;i&gt;</h1>"), "{page}");
        assert!(page.contains("<table>"), "{page}");
        assert!(
            page.contains("<div class=\"code\"><pre><code>if a &lt; b {}\n</code></pre></div>"),
            "{page}"
        );
        // Only ours.
        assert_eq!(page.matches("<script>").count(), 1, "{page}");
        assert!(!page.contains("<script>x"), "{page}");
        assert!(page.contains("&lt;script&gt;"), "{page}");
        assert!(page.contains("<style>\np{}\n</style>"), "{page}");
    }

    #[test]
    fn only_a_code_block_gets_the_copy_script() {
        // HTML shown as source, and a class a document asks for, get no button.
        let page = to_html("<table></table>\n\n<div class=\"code\">x</div>", "t", "", |_| None);
        assert!(!page.contains("<script>"), "{page}");
        assert!(!page.contains("class=\"code\""), "{page}");
        assert!(to_html("    x", "t", "", |_| None).contains("<script>"));
    }

    #[test]
    fn a_link_that_would_run_script_goes_nowhere() {
        let src = "[a](javascript:x) [b](<  JavaScript:x>) [c](java&#9;script:x) <vbscript:x> [d](data:text/html,x)\n\n\
                   [r]\n\n[r]: javascript:x\n\n[ok](https://example.com/javascript:)";
        let page = to_html(src, "t", "", |_| None);
        assert_eq!(page.matches("href=\"#\"").count(), 6, "{page}");
        assert!(page.contains("href=\"https://example.com/javascript:\""), "{page}");
    }

    #[test]
    fn headings_can_be_linked_to() {
        let page = to_html("# A *b*\n\n## A b\n\n[go](#a-b-1)", "t", "", |_| None);
        assert!(page.contains("<h1 id=\"a-b\">"), "{page}");
        assert!(page.contains("<h2 id=\"a-b-1\">"), "{page}");
    }

    #[test]
    fn anchors_are_the_views() {
        for (src, want) in [
            ("Two\nlines\n===", &["<h1 id=\"two-lines\">"][..]),
            (
                "<h1>x</h1>\n\n<h2></h2>\n\n# x",
                &["<h1 id=\"x\">", "<h2></h2>", "<h1 id=\"x-1\">"][..],
            ),
            ("# n[^1]\n\n[^1]: f", &["<h1 id=\"n¹\">"][..]),
            ("<i># a\n\n# b", &["<h1 id=\"b\">"][..]),
            ("- <i># \n\n# b", &["<h1 id=\"b\">"][..]),
            (
                "<h1 align=\"center\">\n  <img src=\"l.png\">\n  <br>\n  Fast Edit\n</h1>",
                &["id=\"fast-edit\""][..],
            ),
            ("<h1><img src=\"x.png\"> Name</h1>", &["<h1 id=\"name\">"][..]),
            ("<h2> <b></b> </h2>\n<h3>x</h3>", &["<h3 id=\"x\">"][..]),
            (
                "<h2><a href=u>Up</a> &amp; <b>go</b><img src=x>more</h2>",
                &["<h2 id=\"up--go\">"][..],
            ),
        ] {
            let page = to_html(src, "t", "", |_| None);
            for piece in want {
                assert!(page.contains(piece), "{piece}: {page}");
            }
        }
    }

    #[test]
    fn the_page_has_what_the_view_draws() {
        let src =
            "<table><tr><td>x</td></tr></table>\n\na <pre>b</pre>\n\n- [x] done\n\n> [!TIP]\n> t\n\nn[^1]\n\n[^1]: f";
        let page = to_html(src, "t", "", |_| None);
        assert!(page.contains("<pre><code>&lt;table&gt;"), "{page}");
        assert!(page.contains("<p>a b</p>"), "{page}");
        assert!(page.contains("type=\"checkbox\""), "{page}");
        assert!(page.contains("markdown-alert-tip"), "{page}");
        assert!(page.contains("<strong>Tip</strong>"), "{page}");
        assert!(page.contains("footnote-definition"), "{page}");
    }

    #[test]
    fn alert_titles_have_icons_and_keep_custom_text_out_of_the_body() {
        for (index, kind) in ["note", "tip", "important", "warning", "caution"].iter().enumerate() {
            let src = format!("> [!{kind}] Custom <script>\n> Body **text**.\n");
            let page = to_html(&src, "t", "", |_| None);
            assert!(page.contains(&format!("class=\"markdown-alert-{kind}\"")), "{page}");
            assert!(
                page.contains(&format!(
                    "<p class=\"alert-title\"><span aria-hidden=\"true\">{}</span> Custom &lt;script&gt;</p>",
                    ALERT_ICONS[index]
                )),
                "{page}"
            );
            assert!(page.contains("<p>Body <strong>text</strong>.</p>"), "{page}");
        }
    }

    #[test]
    fn an_unclosed_tag_does_not_spread() {
        let page = to_html("a <b>lone\n\n<b>pair</b>\n\n<div><i>x</div>\n\nnext", "t", "", |_| None);
        assert_eq!(page.matches("<b>").count(), 1, "{page}");
        assert!(page.contains("&lt;b&gt;lone"), "{page}");
        assert!(page.contains("<div><i>x</div>\n</i>"), "{page}");
    }

    #[test]
    fn raw_html_is_kept_but_harmless() {
        let src = "<div style=\"page-break-before: always; break-before: page; background:url(x)\"></div>\n\n\
                   <a href=\"javascript:x\" onclick=\"y\">a</a> <a href='java&#115;cript:x'>b</a> <!-- gone -->\n\n\
                   <details open>&nbsp;\n<img\n  src=one.png onerror=z alt=\"q\">\n</details>\n\n<div style=\"x>\n\n\
                   <img src=\"data:text/html,x\"> <a href=\"?a=1&amp;b=2\">c</a><br/>";
        let page = to_html(src, "t", "", |url| {
            (url == "one.png").then(|| "data:image/png;base64,AA".into())
        });
        for kept in [
            "<div style=\"page-break-before: always; break-before: page\"></div>",
            "<a href=\"#\">a</a>",
            "href=\"java&amp;#115;cript:x\"",
            "&nbsp;",
            "<details open=\"\">",
            "<img src=\"data:image/png;base64,AA\" alt=\"q\">",
            "&lt;div style=\"x",
            "<img src=\"#\">",
            "href=\"?a=1&amp;b=2\"",
            "<br>",
        ] {
            assert!(page.contains(kept), "{kept}: {page}");
        }
        for gone in ["onclick", "onerror", "gone", "url(", "javascript:"] {
            assert!(!page.contains(gone), "{gone}: {page}");
        }
    }

    #[test]
    fn an_image_may_get_another_address() {
        let src = "![a](one.png) ![b](two.png)";
        let page = to_html(src, "t", "", |url| {
            (url == "one.png").then(|| "data:image/png;base64,AA".to_string())
        });
        assert!(page.contains("src=\"data:image/png;base64,AA\""), "{page}");
        assert!(page.contains("src=\"two.png\""), "{page}");
    }
}
