//! JSON and XML: check and re-indent. Source tokens are kept; serializing a parsed tree changes values.

use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Json,
    Xml,
}

/// The numbers are the ones FastApiClient's window knows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProblemKind {
    Parse = 2,
    Dtd = 4,
    Comment = 5,
    /// A line break inside a JSON string.
    Newline = 6,
    /// The same, right after a typographic quote that was meant to close it.
    NewlineAfterQuote = 7,
    Tab = 8,
    Control = 9,
    Character = 10,
}

#[derive(Debug)]
pub struct Problem {
    pub kind: ProblemKind,
    /// The byte of the text where it is.
    pub offset: usize,
    /// From 1, the column in chars.
    pub line: usize,
    pub column: usize,
    /// The offending character, named, for the kinds that have one.
    pub character: String,
    /// The parser's message, in English; empty for `Dtd`.
    pub detail: String,
}

impl Problem {
    pub fn at(text: &str, kind: ProblemKind, offset: usize, detail: String) -> Self {
        let offset = text.floor_char_boundary(offset);
        let (line, column) = location(text, offset);
        Self {
            kind,
            offset,
            line,
            column,
            character: String::new(),
            detail,
        }
    }
}

#[derive(Debug)]
pub enum FormatError {
    Invalid(Problem),
    /// Re-indenting would change what the document says.
    Unsafe,
    TooBig,
}

/// Masks comments rather than deleting them, so parser locations still refer to the text. `Err` is the offset of an
/// unfinished `/*`.
pub fn json_without_comments(text: &str) -> Result<String, usize> {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let (mut i, mut quoted) = (0, false);
    while i < bytes.len() {
        if quoted {
            match bytes[i] {
                b'\\' => i += 1,
                b'"' => quoted = false,
                _ => {}
            }
        } else if bytes[i] == b'"' {
            quoted = true;
        } else if bytes[i..].starts_with(b"//") || bytes[i..].starts_with(b"/*") {
            let start = i;
            let block = bytes[i + 1] == b'*';
            i += 2;
            if block {
                while i < bytes.len() && !bytes[i..].starts_with(b"*/") {
                    i += 1;
                }
                if i == bytes.len() {
                    return Err(start);
                }
                i += 2;
            } else {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            for byte in &mut out[start..i] {
                if !matches!(*byte, b'\n' | b'\r') {
                    *byte = b' ';
                }
            }
            continue;
        }
        i += 1;
    }
    Ok(String::from_utf8(out).expect("comments were replaced with ASCII whitespace"))
}

pub fn check(text: &str, lang: Lang) -> Result<(), Problem> {
    match lang {
        Lang::Json => {
            let masked = json_without_comments(text).map_err(|offset| {
                let at = location(text, offset);
                let detail = format!("unfinished comment at line {} column {}", at.0, at.1);
                Problem::at(text, ProblemKind::Comment, offset, detail)
            })?;
            serde_json::from_str::<serde_json::Value>(&masked)
                .map(drop)
                .map_err(|e| json_problem(text, &masked, e))
        }
        Lang::Xml => roxmltree::Document::parse(text)
            .map(drop)
            .map_err(|e| xml_problem(text, e)),
    }
}

fn xml_problem(text: &str, error: roxmltree::Error) -> Problem {
    if matches!(error, roxmltree::Error::DtdDetected) {
        return Problem::at(text, ProblemKind::Dtd, 0, String::new());
    }
    let pos = error.pos();
    let column = pos.col.saturating_sub(1) as usize;
    let offset = offset_of(text, pos.row as usize, column);
    Problem::at(text, ProblemKind::Parse, offset, error.to_string())
}

/// The byte of a line (from 1) and a column in chars (from 0), as parsers report them.
pub fn offset_of(text: &str, line: usize, column: usize) -> usize {
    let start: usize = text
        .split_inclusive('\n')
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let within = text[start..]
        .char_indices()
        .nth(column)
        .map_or(text.len() - start, |(i, _)| i);
    start + within
}

/// The second use of a key in one object: valid JSON, but a value is silently lost. Only for a text `check` accepts.
pub fn json_duplicate_key(text: &str) -> Option<Problem> {
    let masked = json_without_comments(text).ok()?;
    let bytes = masked.as_bytes();
    // The keys of each open object; None is an array.
    let mut open: Vec<Option<HashSet<String>>> = Vec::new();
    // Whether the next string is a key, in an object.
    let mut key = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                open.push(Some(HashSet::new()));
                key = true;
            }
            b'[' => {
                open.push(None);
                key = false;
            }
            b'}' | b']' => {
                open.pop();
                key = false;
            }
            b',' => key = matches!(open.last(), Some(Some(_))),
            b'"' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                if key && let Some(Some(keys)) = open.last_mut() {
                    // Decoded, so that an escaped spelling of the same name counts.
                    let name: String = serde_json::from_str(masked.get(start..=i)?).ok()?;
                    let detail = format!("duplicate key {name:?}");
                    if !keys.insert(name) {
                        return Some(Problem::at(text, ProblemKind::Parse, start, detail));
                    }
                }
                key = false;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn location(text: &str, offset: usize) -> (usize, usize) {
    let prefix = &text[..text.floor_char_boundary(offset)];
    (
        prefix.bytes().filter(|&b| b == b'\n').count() + 1,
        prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
    )
}

fn json_problem(text: &str, masked: &str, error: serde_json::Error) -> Problem {
    let start = masked
        .split_inclusive('\n')
        .take(error.line().saturating_sub(1))
        .map(str::len)
        .sum::<usize>();
    let offset = start + error.column().saturating_sub(1);
    let diagnostic = |kind, offset, character: String| Problem {
        character,
        ..Problem::at(text, kind, offset, error.to_string())
    };
    // Scan the masked source: serde reports a range for controls, and a newline's position can be on the next line.
    let (mut quoted, mut escaped) = (false, false);
    for (offset, ch) in masked.char_indices() {
        if offset > start + error.column() {
            break;
        }
        if quoted && ch <= '\u{1f}' {
            let kind = match ch {
                '\n' | '\r' if text[..offset].ends_with(['“', '”']) => ProblemKind::NewlineAfterQuote,
                '\n' | '\r' => ProblemKind::Newline,
                '\t' => ProblemKind::Tab,
                _ => ProblemKind::Control,
            };
            let code = format!("U+{:04X}", ch as u32);
            let character = match ch {
                '\n' => format!("↵, \\n, {code}"),
                '\r' => format!("↵, \\r, {code}"),
                '\t' => format!("⇥, \\t, {code}"),
                _ => code,
            };
            return diagnostic(kind, offset, character);
        }
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        }
    }
    if let Some(ch) = text
        .get(offset..)
        .and_then(|s| s.chars().next())
        .filter(|c| !error.is_eof() && !c.is_whitespace() && !c.is_control())
    {
        return diagnostic(ProblemKind::Character, offset, format!("{ch} (U+{:04X})", ch as u32));
    }
    Problem::at(text, ProblemKind::Parse, offset, error.to_string())
}

/// `text` re-indented with `indent` per level, keeping a final line break. Neither it nor the result may pass `limit`
/// bytes.
pub fn format(text: &str, lang: Lang, indent: &str, limit: usize) -> Result<String, FormatError> {
    if text.len() > limit {
        return Err(FormatError::TooBig);
    }
    let mut out = match lang {
        Lang::Json => json(text, indent, limit)?,
        Lang::Xml => xml(text, indent, limit)?,
    };
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    if out.len() > limit {
        return Err(FormatError::TooBig);
    }
    Ok(out)
}

fn newline(out: &mut String, depth: usize, indent: &str, limit: usize) -> Result<(), FormatError> {
    if out.len() + 1 + depth * indent.len() > limit {
        return Err(FormatError::TooBig);
    }
    while out.ends_with([' ', '\t']) {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for _ in 0..depth {
        out.push_str(indent);
    }
    Ok(())
}

fn json(text: &str, indent: &str, limit: usize) -> Result<String, FormatError> {
    // The tokens below are only cut right in valid JSON.
    check(text, Lang::Json).map_err(FormatError::Invalid)?;
    let bytes = text.as_bytes();
    let (mut i, mut depth) = (0, 0usize);
    let mut tokens = vec![];
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while !bytes[i..].starts_with(b"*/") {
                    i += 1;
                }
                i += 2;
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => i += 1,
            _ => {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !b"{}[],:/".contains(&bytes[i]) {
                    i += 1;
                }
            }
        }
        tokens.push(&text[start..i]);
    }
    let mut out = String::with_capacity(text.len());
    for (i, token) in tokens.iter().enumerate() {
        if out.len() > limit {
            return Err(FormatError::TooBig);
        }
        let prev = i.checked_sub(1).map(|i| tokens[i]).unwrap_or("");
        match *token {
            "{" | "[" => {
                out.push_str(token);
                depth += 1;
                if !matches!(tokens.get(i + 1), Some(&"}") | Some(&"]")) {
                    newline(&mut out, depth, indent, limit)?;
                }
            }
            "}" | "]" => {
                depth -= 1;
                if !matches!(prev, "{" | "[") {
                    newline(&mut out, depth, indent, limit)?;
                }
                out.push_str(token);
            }
            "," => {
                out.push(',');
                newline(&mut out, depth, indent, limit)?;
            }
            ":" => out.push_str(": "),
            _ if token.starts_with("//") => {
                out.push_str(token);
                if i + 1 < tokens.len() {
                    out.push('\n');
                    for _ in 0..depth {
                        out.push_str(indent);
                    }
                }
            }
            _ if token.starts_with("/*") => {
                out.push_str(token);
                if i + 1 < tokens.len() {
                    out.push(' ');
                }
            }
            _ => out.push_str(token),
        }
    }
    Ok(out)
}

/// Re-indenting must not change what the document says: refuse CDATA, `xml:space="preserve"`, text mixed with
/// elements, and whitespace written as references (they would vanish when indenting an element-only parent).
pub fn reindent_is_safe(doc: &roxmltree::Document, text: &str) -> bool {
    !text.contains("<![CDATA[")
        && !doc.descendants().any(|node| {
            (node.is_text() && node.text().unwrap_or("").trim().is_empty() && text[node.range()].contains('&'))
                || node.is_element()
                    && (node.attribute(("http://www.w3.org/XML/1998/namespace", "space")) == Some("preserve")
                        || (node.children().any(|n| !n.is_text())
                            && node
                                .children()
                                .any(|n| n.is_text() && !n.text().unwrap_or("").trim().is_empty())))
        })
}

fn xml(text: &str, indent: &str, limit: usize) -> Result<String, FormatError> {
    let doc = roxmltree::Document::parse(text).map_err(|e| match xml_problem(text, e) {
        p if p.kind == ProblemKind::Dtd => FormatError::Unsafe,
        p => FormatError::Invalid(p),
    })?;
    if !reindent_is_safe(&doc, text) {
        return Err(FormatError::Unsafe);
    }
    let render = |node: roxmltree::Node<'_, '_>, out: &mut String| -> Result<(), FormatError> {
        // Use a work list so deeply nested input cannot exhaust the UI thread's stack.
        let mut pending = vec![(node, 0, false)];
        let mut first = true;
        while let Some((node, depth, closing)) = pending.pop() {
            if out.len() > limit {
                return Err(FormatError::TooBig);
            }
            let source = &text[node.range()];
            if !first {
                newline(out, depth, indent, limit)?;
            }
            first = false;
            if closing {
                out.push_str(&source[source.rfind("</").expect("element with children has an end tag")..]);
                continue;
            }
            if !node.is_element() || !node.children().any(|n| !n.is_text()) {
                out.push_str(source);
                continue;
            }
            // Find the opening tag's end without mistaking a quoted '>' for it.
            let mut quote = None;
            let end = source
                .char_indices()
                .find_map(|(i, ch)| {
                    if quote == Some(ch) {
                        quote = None;
                    } else if quote.is_none() {
                        if matches!(ch, '\'' | '"') {
                            quote = Some(ch);
                        } else if ch == '>' {
                            return Some(i + 1);
                        }
                    }
                    None
                })
                .expect("parsed element has an opening tag");
            out.push_str(&source[..end]);
            pending.push((node, depth, true));
            pending.extend(
                node.children()
                    .rev()
                    .filter(|n| !n.is_text())
                    .map(|n| (n, depth + 1, false)),
            );
        }
        Ok(())
    };
    let mut out = String::with_capacity(text.len());
    let mut end = 0;
    for node in doc.root().children().filter(|n| !n.is_text()) {
        let prefix = text[end..node.range().start].trim();
        if !prefix.is_empty() {
            out.push_str(prefix);
            newline(&mut out, 0, indent, limit)?;
        } else if !out.is_empty() {
            newline(&mut out, 0, indent, limit)?;
        }
        render(node, &mut out)?;
        end = node.range().end;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: usize = 1 << 20;

    fn pretty(text: &str, lang: Lang, indent: &str) -> String {
        format(text, lang, indent, LIMIT).unwrap()
    }

    #[test]
    fn json_keeps_order_numbers_strings_and_comments() {
        let source = "{\"z\":1e+02,\"a\":[-0,1.2300,\"a\\n\\u0061\"],/*猫*/\"z\":2}//end";
        let out = pretty(source, Lang::Json, "    ");
        assert_eq!(
            out,
            "{\n    \"z\": 1e+02,\n    \"a\": [\n        -0,\n        1.2300,\n        \"a\\n\\u0061\"\n    ],\n    /*猫*/ \"z\": 2\n}//end"
        );
        assert!(check(&out, Lang::Json).is_ok());
        assert_eq!(pretty(&out, Lang::Json, "    "), out);
        assert_eq!(
            pretty(source, Lang::Json, "  "),
            "{\n  \"z\": 1e+02,\n  \"a\": [\n    -0,\n    1.2300,\n    \"a\\n\\u0061\"\n  ],\n  /*猫*/ \"z\": 2\n}//end"
        );
        for source in ["{}", "[]", "42", "// note\n{}", "{/* a\nb */}", "[1,// tail\n2]"] {
            let out = pretty(source, Lang::Json, "    ");
            assert!(check(&out, Lang::Json).is_ok(), "{out}");
        }
        assert_eq!(
            pretty("[1,// keep these spaces  \n2]// tail  ", Lang::Json, "    "),
            "[\n    1,\n    // keep these spaces  \n    2\n]// tail  "
        );
        assert_eq!(pretty("{\"x\":\"{{v}}\"}", Lang::Json, " "), "{\n \"x\": \"{{v}}\"\n}");
    }

    #[test]
    fn xml_preserves_leaf_text_tags_entities_and_declaration() {
        let source = "<?xml version='1.0'?><root a='>'><x> A &amp; B </x><!--hi--><n/><n> </n></root>";
        let out = pretty(source, Lang::Xml, "    ");
        assert_eq!(
            out,
            "<?xml version='1.0'?>\n<root a='>'>\n    <x> A &amp; B </x>\n    <!--hi-->\n    <n/>\n    <n> </n>\n</root>"
        );
        assert_eq!(pretty(&out, Lang::Xml, "    "), out);
        assert_eq!(pretty("<a><b/></a>", Lang::Xml, "  "), "<a>\n  <b/>\n</a>");
        assert_eq!(
            pretty("<a><b><c/></b><d/></a>", Lang::Xml, "    "),
            "<a>\n    <b>\n        <c/>\n    </b>\n    <d/>\n</a>"
        );
    }

    #[test]
    fn tabs_indent_and_a_final_line_break_stays() {
        assert_eq!(pretty("[[1]]\n", Lang::Json, "\t"), "[\n\t[\n\t\t1\n\t]\n]\n");
        assert_eq!(pretty("<a><b/></a>\n", Lang::Xml, "\t"), "<a>\n\t<b/>\n</a>\n");
        assert_eq!(pretty("1//c\n", Lang::Json, " "), "1//c\n");
    }

    #[test]
    fn unsafe_or_invalid_documents_are_refused() {
        for source in ["{\"x\":}", "{/* unfinished", "", "{} {}"] {
            let result = format(source, Lang::Json, " ", LIMIT);
            assert!(
                matches!(&result, Err(FormatError::Invalid(p)) if !p.detail.is_empty()),
                "{source}"
            );
        }
        assert!(matches!(
            format("<a>", Lang::Xml, " ", LIMIT),
            Err(FormatError::Invalid(_))
        ));
        for source in [
            "<!DOCTYPE a><a/>",
            "<p>hi <b>x</b>!</p>",
            "<a xml:space='preserve'><b/></a>",
            "<a><![CDATA[ ]]><b/></a>",
            "<a>&#32;<b/></a>",
        ] {
            assert!(
                matches!(format(source, Lang::Xml, " ", LIMIT), Err(FormatError::Unsafe)),
                "{source}"
            );
        }
        let at = check("{\n  \"a\" 1}", Lang::Json).unwrap_err();
        assert_eq!((at.line, at.column), (2, 7));
        let at = check("<a>\n</b>", Lang::Xml).unwrap_err();
        assert_eq!((at.line, at.column), (2, 1));
        // The offset is a byte, the column counts chars.
        let text = "<a>\n<é></b></é></a>";
        let at = check(text, Lang::Xml).unwrap_err();
        assert_eq!((at.column, &text[at.offset..at.offset + 4]), (4, "</b>"));
    }

    #[test]
    fn a_key_used_twice_in_one_object_is_found() {
        for text in [
            r#"{"a":1,"a":2}"#,
            r#"{"ab":1,"ab":2}"#,
            r#"[{"x":{},"x":1}]"#,
            "{\"a\":[1,2], /* c */ \"a\":3}",
        ] {
            assert!(check(text, Lang::Json).is_ok(), "{text}");
            assert!(json_duplicate_key(text).is_some(), "{text}");
        }
        for text in [
            r#"{"a":{"a":1}}"#,
            r#"[{"a":1},{"a":1}]"#,
            r#"{"a":"{\"a\":1,","b":["a","a"]}"#,
            r#""a""#,
        ] {
            assert!(json_duplicate_key(text).is_none(), "{text}");
        }
        let p = json_duplicate_key("{\n \"é\": 1,\n \"é\": 2\n}").unwrap();
        assert_eq!((p.line, p.column, p.detail.as_str()), (3, 2, "duplicate key \"é\""));
    }

    #[test]
    fn json_problems_name_the_character_and_its_place_in_the_source() {
        let problem = |text: &str| check(text, Lang::Json).unwrap_err();
        let p = problem("{\n    \"name\": \"Ana”\n}");
        assert_eq!((p.kind, p.line, p.column), (ProblemKind::NewlineAfterQuote, 2, 18));
        assert_eq!(p.character, "↵, \\n, U+000A");
        for (ch, kind) in [
            ('\n', ProblemKind::Newline),
            ('\r', ProblemKind::Newline),
            ('\t', ProblemKind::Tab),
            ('\u{1}', ProblemKind::Control),
        ] {
            let p = problem(&format!("\"é猫{ch}x\""));
            assert_eq!((p.kind, p.line, p.column), (kind, 1, 4));
        }
        let p = problem("{\"é猫\": @}");
        assert_eq!((p.kind, p.line, p.column), (ProblemKind::Character, 1, 8));
        assert_eq!(p.character, "@ (U+0040)");
        assert_eq!(problem("{/*é*/\"x\": @}").column, 12);
        let p = problem("{\n  /* unfinished");
        assert_eq!((p.kind, p.line, p.column), (ProblemKind::Comment, 2, 3));
        assert_eq!(json_without_comments("/*é*/\r\n{}").unwrap(), "      \r\n{}");
        assert_eq!(check("<!DOCTYPE a><a/>", Lang::Xml).unwrap_err().kind, ProblemKind::Dtd);
    }

    #[test]
    fn json_nests_127_deep_at_most() {
        let nested = |n: usize| "[".repeat(n) + &"]".repeat(n);
        assert!(check(&nested(127), Lang::Json).is_ok());
        assert!(check(&nested(128), Lang::Json).is_err());
    }

    /// `release` aborts on a panic, so neither depth nor growth may overflow anything.
    #[test]
    fn deep_nesting_and_the_limit_are_errors_not_crashes() {
        let limit = 4 << 20;
        let n = limit / 8;
        let json = "[".repeat(n) + &"]".repeat(n);
        assert!(matches!(
            format(&json, Lang::Json, "  ", limit),
            Err(FormatError::Invalid(_))
        ));
        let xml = "<r>".repeat(n) + &"</r>".repeat(n);
        assert!(matches!(format(&xml, Lang::Xml, "  ", limit), Err(FormatError::TooBig)));
        for (lang, body) in [(Lang::Json, "[0]"), (Lang::Xml, "<r><a/></r>")] {
            for size in [LIMIT - 1, LIMIT, LIMIT + 1] {
                let text = format!("{body}{}", " ".repeat(size - body.len()));
                assert_eq!(format(&text, lang, " ", LIMIT).is_ok(), size <= LIMIT);
            }
        }
        let grows = format!("[{}0]", "0,".repeat(12_000));
        assert!(matches!(
            format(&grows, Lang::Json, "    ", 30_000),
            Err(FormatError::TooBig)
        ));
    }
}
