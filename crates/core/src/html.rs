//! Markdown to a standalone HTML page, for "Export as HTML". Code blocks are colored with the same `Role`s as the
//! Markdown view (`<span class="tN">`, N being the role's number); the page's CSS says what each color is.
use std::ops::Range;

use pulldown_cmark::{CowStr, Event, Parser, Tag, TagEnd};

use crate::highlight::{self, Role};
use crate::markdown::{info, options};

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

/// A whole page for `src`. `image` may give another address for an image's target (a `data:` URL, to embed it); None
/// keeps the target. Raw HTML in the text is shown as text, as the Markdown view does: a shared page runs no script.
pub fn to_html(src: &str, title: &str, css: &str, image: impl Fn(&str) -> Option<String>) -> String {
    let mut events = Vec::new();
    // The info string and the text of the code block being read.
    let mut code: Option<(String, String)> = None;
    for event in Parser::new_ext(src, options()) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => code = Some((info(kind), String::new())),
            Event::End(TagEnd::CodeBlock) => {
                if let Some((lang, text)) = code.take() {
                    let body = match highlight::code(&lang, &text) {
                        Some(tokens) => code_html(&text, &tokens),
                        None => escape(&text),
                    };
                    events.push(Event::Html(format!("<pre><code>{body}</code></pre>\n").into()));
                }
            }
            Event::Text(t) => match code.as_mut() {
                Some((_, text)) => text.push_str(&t),
                None => events.push(Event::Text(t)),
            },
            Event::Html(t) | Event::InlineHtml(t) => events.push(Event::Text(t)),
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
        assert!(page.contains("<h1>Hi &lt;i&gt;</h1>"), "{page}");
        assert!(page.contains("<table>"), "{page}");
        assert!(page.contains("<pre><code>if a &lt; b {}\n</code></pre>"), "{page}");
        assert!(!page.contains("<script>"), "{page}");
        assert!(page.contains("&lt;script&gt;"), "{page}");
        assert!(page.contains("<style>\np{}\n</style>"), "{page}");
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
    fn an_image_may_get_another_address() {
        let src = "![a](one.png) ![b](two.png)";
        let page = to_html(src, "t", "", |url| {
            (url == "one.png").then(|| "data:image/png;base64,AA".to_string())
        });
        assert!(page.contains("src=\"data:image/png;base64,AA\""), "{page}");
        assert!(page.contains("src=\"two.png\""), "{page}");
    }
}
