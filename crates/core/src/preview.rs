//! Markdown syntax extensions used only by the editor preview.

use crate::markdown;
use pulldown_cmark::{Event, Parser, Tag};

pub const ALERT_ICONS: [&str; 5] = ["ⓘ", "💡︎", "🗨︎", "⚠︎", "⊘"];

pub(crate) fn custom_alert(line: &str) -> Option<(&str, &str)> {
    let (marker, tail) = line.split_once(']')?;
    let title = tail.trim_start_matches([' ', '\t']);
    (!title.trim_end().is_empty()
        && title.len() < tail.len()
        && ["[!note", "[!tip", "[!important", "[!warning", "[!caution"]
            .iter()
            .any(|tag| marker.eq_ignore_ascii_case(tag)))
    .then_some((marker, title.trim_end()))
}

pub fn blocks(source: &str) -> Vec<markdown::Block> {
    if !source.contains("[!") && !source.as_bytes().windows(4).any(|s| s.eq_ignore_ascii_case(b"<ins")) {
        return markdown::blocks(source);
    }

    let mut events = Parser::new_ext(source, markdown::gfm()).into_offset_iter().peekable();
    let mut normalized = String::new();
    let mut titles = Vec::new();
    let mut token = "FASTEDITCALLOUT".to_string();
    while source.contains(&token) {
        token.push('X');
    }
    let mut copied = 0;
    while let Some((event, range)) = events.next() {
        if let Event::InlineHtml(tag) = &event
            && range.start >= copied
            && let Some(replacement) = if tag.eq_ignore_ascii_case("<ins>") {
                Some("<u>")
            } else if tag.eq_ignore_ascii_case("</ins>") {
                Some("</u>")
            } else {
                None
            }
        {
            normalized.push_str(&source[copied..range.start]);
            normalized.push_str(replacement);
            copied = range.end;
            continue;
        }
        if !matches!(event, Event::Start(Tag::BlockQuote(None))) {
            continue;
        }
        let Some((Event::Start(Tag::Paragraph), paragraph)) = events.peek() else {
            continue;
        };
        let line = source[paragraph.start..].lines().next().unwrap_or_default();
        let Some((marker, title)) = custom_alert(line) else {
            continue;
        };

        let end = paragraph.start + marker.len() + 1;
        let prefix = source[..paragraph.start].rsplit('\n').next().unwrap_or_default();
        normalized.push_str(&source[copied..end]);
        normalized.push('\n');
        // On the continuation, list markers become indentation and quote markers stay in place.
        normalized.extend(prefix.chars().map(|c| if matches!(c, '>' | '\t') { c } else { ' ' }));
        // Keep a recoverable title position through the shared parser's handling of nested quotes.
        normalized.push_str(&format!("{token}{}Z", titles.len()));
        titles.push(title.to_string());
        copied = paragraph.start + line.len();
    }

    if copied == 0 {
        return markdown::blocks(source);
    }
    normalized.push_str(&source[copied..]);
    let mut out: Vec<markdown::Block> = Vec::new();
    for mut block in markdown::blocks(&normalized) {
        if let Some((index, body)) = block.text.strip_prefix(&token).and_then(|s| s.split_once('Z'))
            && let Ok(index) = index.parse::<usize>()
            && let Some(title) = titles.get(index)
            && let Some(heading) = out.last_mut().filter(|b| b.kind == markdown::Kind::Alert)
        {
            heading.text.clone_from(title);
            if body.trim().is_empty() {
                heading.joins = block.joins;
                continue;
            }
            block.text = body.trim_start_matches(['\r', '\n']).to_string();
        }
        out.push(block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_text_is_underlined_in_the_preview() {
        let actual = blocks("This is an <ins>underlined</ins> text. `<ins>example</ins>`");
        let expected = markdown::blocks("This is an <u>underlined</u> text. `<ins>example</ins>`");
        assert_eq!(actual, expected);
    }

    #[test]
    fn inline_alert_text_overrides_the_displayed_title() {
        for label in ["Note", "Tip", "Important", "Warning", "Caution"] {
            let marker = label.to_ascii_lowercase();
            let actual = blocks(&format!("> [!{marker}] Custom title\n> Body text.\n"));
            let mut expected = markdown::blocks(&format!("> [!{label}]\n> Body text.\n"));
            expected[0].text = "Custom title".into();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn literal_alert_markers_keep_their_meaning() {
        for source in [
            "> [!warning]\n> Standard warning.\n",
            "> [!unknown] Quoted text.\n",
            "> \\[!warning] Escaped text.\n",
            "> Earlier paragraph.\n>\n> [!warning] Later paragraph.\n",
            "```md\n> [!warning] Example.\n```\n",
        ] {
            assert_eq!(blocks(source), markdown::blocks(source));
        }
    }
}
