//! Syntax highlighting with syntect, boiled down to a handful of roles the window maps to colors (so a change of theme
//! needs no new parse). Only the lines in view are parsed: the parser state is saved every `STRIDE` lines, so showing
//! line 90 000 starts from the nearest save and an edit throws away only the saves after it.
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    sync::OnceLock,
};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// What a stretch of text is, for coloring. The numbers are the `role` the window's `Syntax` global switches on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Role {
    #[default]
    Plain = 0,
    /// Markup characters (`#`, `*`, backticks, brackets) and comments: present, but not the point.
    Muted = 1,
    Heading = 2,
    Link = 3,
    /// Code and strings.
    Code = 4,
    Quote = 5,
    /// Numbers and other constants.
    Number = 6,
    Keyword = 7,
    Function = 8,
    /// Names of types and the like, and list markers.
    Entity = 9,
    /// Markdown `**bold**`: drawn in a bold weight.
    Strong = 10,
    /// Markdown `*italic*`: drawn slanted.
    Emphasis = 11,
}

static SET: OnceLock<SyntaxSet> = OnceLock::new();

/// Loads the bundled grammars on a thread (a few tens of milliseconds that start-up should not wait for) and calls
/// `done` when they are ready. Until then text is shown plain.
pub fn load_in_background(done: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        SET.get_or_init(SyntaxSet::load_defaults_newlines);
        done();
    });
}

pub fn syntax_set() -> Option<&'static SyntaxSet> {
    SET.get()
}

/// Loads the grammars on the calling thread, for tests of code that needs them.
#[cfg(test)]
pub fn syntax_set_for_tests() {
    SET.get_or_init(SyntaxSet::load_defaults_newlines);
}

/// The types a text can be set to: the language's name, and a file name that `Editor::set_name` reads as it. Empty
/// while the grammars are loading.
pub fn file_types() -> Vec<(String, String)> {
    let Some(set) = syntax_set() else { return Vec::new() };
    let mut types: Vec<_> = set
        .syntaxes()
        .iter()
        .filter(|s| !s.hidden)
        .filter_map(|s| {
            // A name is read by what follows its last dot, so `js.erb` would not come back as itself.
            let ext = s
                .file_extensions
                .iter()
                .find(|e| !e.contains('.') && set.find_syntax_by_extension(e).is_some_and(|f| f.name == s.name))?;
            // A Makefile is known (and indented with tabs) by its whole name.
            let file = if s.name == "Makefile" {
                s.name.clone()
            } else {
                format!("untitled.{ext}")
            };
            Some((s.name.clone(), file))
        })
        .collect();
    types.sort_by_key(|(name, _)| name.to_lowercase());
    types
}

/// Parser states are kept for every this-many lines. Small, because each key typed parses again from the nearest one.
const STRIDE: usize = 16;
/// A view this many lines past the last saved state does not parse all the way from there (that is whole seconds in a
/// file of 100 000 lines): it starts afresh `WARMUP` lines above itself. shortcut: a block that began further up (a
/// fenced code block, a block comment) is then not seen until the next one starts; parse on a thread to be exact.
const MAX_GAP: usize = 2000;
const WARMUP: usize = 100;
/// shortcut: a line longer than this (minified code, mostly) stays plain, because parsing it again on every key is
/// slow; the parser carries on as if the line were not there. Parse on a thread if such lines need colors.
const LONG_LINE: usize = 10_000;

#[derive(Clone)]
struct Snapshot {
    parse: ParseState,
    stack: ScopeStack,
    /// Inside a Markdown fence of a known language: the state of that language's own grammar.
    fence: Option<(ParseState, ScopeStack)>,
}

impl Snapshot {
    fn top(syntax: &SyntaxReference) -> Self {
        Self {
            parse: ParseState::new(syntax),
            stack: ScopeStack::new(),
            fence: None,
        }
    }
}

pub type Tokens = Vec<(Range<usize>, Role)>;

/// The grammar of the language a fence's info string names (`rust`, `py`, `{.sh}`, `rust,ignore`).
/// shortcut: only syntect's bundled grammars, so TOML or TypeScript stay one color; add grammars when asked for.
fn syntax_for(set: &'static SyntaxSet, info: &str) -> Option<&'static SyntaxReference> {
    let word = info
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}' | '.'))
        .find(|w| !w.is_empty())?;
    set.find_syntax_by_token(if word == "shell" { "sh" } else { word })
}

/// The roles of each line of a code block whose info string is `info`, for the Markdown view. None for a language with
/// no grammar, and while the grammars are loading.
pub fn code(info: &str, text: &str) -> Option<Vec<Tokens>> {
    let set = syntax_set()?;
    let mut ranges = Vec::new();
    let mut at = 0;
    for line in text.split('\n') {
        ranges.push(at..at + line.len());
        at += line.len() + 1;
    }
    let mut h = Highlighter::with(set, syntax_for(set, info)?);
    Some(h.lines(text, 0..ranges.len(), |i| ranges[i].clone()))
}

/// The tokens of the lines last asked for, so asking again after a keystroke parses only from the line that changed.
struct Cached {
    first: usize,
    lines: Vec<Tokens>,
}

pub struct Highlighter {
    set: &'static SyntaxSet,
    syntax: &'static SyntaxReference,
    /// `snapshots[&k]` is the state at the start of line `k * STRIDE`. Sparse: only where a view has been.
    snapshots: BTreeMap<usize, Snapshot>,
    cached: Option<Cached>,
    /// The role of a scope, found once. None: the scope says nothing, so an outer one decides.
    roles: HashMap<Scope, Option<Role>>,
}

impl Highlighter {
    /// For the file `name` (its extension picks the grammar). None while the grammars are loading, and for a file
    /// with no grammar of its own (plain text).
    pub fn new(name: &str) -> Option<Self> {
        let set = syntax_set()?;
        let ext = name.rsplit_once('.').map_or(name, |(_, e)| e);
        Some(Self::with(set, set.find_syntax_by_extension(ext)?))
    }

    fn with(set: &'static SyntaxSet, syntax: &'static SyntaxReference) -> Self {
        // The state at the top of the file is always known, and exact.
        Self {
            set,
            syntax,
            snapshots: BTreeMap::from([(0, Snapshot::top(syntax))]),
            cached: None,
            roles: HashMap::new(),
        }
    }

    pub fn language(&self) -> &str {
        &self.syntax.name
    }

    /// The text from `line` on has changed: forget what was worked out from it. The state at the start of `line` itself
    /// does not depend on it, and neither do the tokens of the lines above.
    pub fn invalidate_from(&mut self, line: usize) {
        self.snapshots.retain(|k, _| k * STRIDE <= line);
        match &mut self.cached {
            Some(c) if line > c.first => c.lines.truncate(line - c.first),
            _ => self.cached = None,
        }
    }

    /// Roles for lines `lines`, as byte ranges relative to the start of each line. `range_of(i)` gives the bytes of
    /// line `i` in `text` (without its line ending). Adjacent ranges of one role are merged.
    pub fn lines(&mut self, text: &str, lines: Range<usize>, range_of: impl Fn(usize) -> Range<usize>) -> Vec<Tokens> {
        let mut out = Vec::with_capacity(lines.len());
        let mut from = lines.start;
        // What an earlier call already worked out for the top of this view is reused as it is.
        if let Some(c) = &self.cached
            && c.first <= lines.start
        {
            let have_to = (c.first + c.lines.len()).min(lines.end);
            if have_to > lines.start {
                out.extend_from_slice(&c.lines[lines.start - c.first..have_to - c.first]);
                from = have_to;
            }
        }
        if from < lines.end {
            out.extend(self.parse(text, from..lines.end, range_of));
        }
        self.cached = Some(Cached {
            first: lines.start,
            lines: out.clone(),
        });
        out
    }

    /// Parses from the nearest saved state (or afresh, for a view far from any) and returns the tokens of `lines`.
    fn parse(&mut self, text: &str, lines: Range<usize>, range_of: impl Fn(usize) -> Range<usize>) -> Vec<Tokens> {
        let nearest = self
            .snapshots
            .range(..=lines.start / STRIDE)
            .next_back()
            .map(|(k, _)| *k);
        let k = match nearest {
            Some(k) if lines.start - k * STRIDE <= MAX_GAP => k,
            _ => {
                let k = lines.start.saturating_sub(WARMUP) / STRIDE;
                self.snapshots.insert(k, Snapshot::top(self.syntax));
                k
            }
        };
        let mut state = self.snapshots[&k].clone();
        let mut out = Vec::with_capacity(lines.len());
        for line in k * STRIDE..lines.end {
            if line % STRIDE == 0 {
                self.snapshots.entry(line / STRIDE).or_insert_with(|| state.clone());
            }
            let range = range_of(line);
            if range.len() > LONG_LINE {
                if line >= lines.start {
                    out.push(Vec::new());
                }
                continue;
            }
            // The grammars are written for lines that end in a line break.
            let mut s = String::with_capacity(range.len() + 1);
            s.push_str(&text[range.clone()]);
            s.push('\n');
            let was_fenced = in_fence(&state.stack);
            let mut tokens = self.tokens(&mut state.parse, &mut state.stack, &s);
            // The Markdown grammar says where a fence starts and ends, but leaves its body to us. Following the grammar
            // (not matching the markers here) means the two can never disagree about what is code.
            match (was_fenced, in_fence(&state.stack)) {
                (false, true) => {
                    let info = s.trim_start().trim_start_matches(['`', '~']);
                    state.fence = syntax_for(self.set, info).map(|x| (ParseState::new(x), ScopeStack::new()));
                }
                (true, true) => {
                    if let Some((parse, stack)) = &mut state.fence {
                        // What the language leaves uncolored stays `Code`, so the block still stands out from the prose.
                        tokens.clear();
                        for (range, role) in self.tokens(parse, stack, &s) {
                            let role = if role == Role::Plain { Role::Code } else { role };
                            push_merged(&mut tokens, range, role);
                        }
                    }
                }
                _ => state.fence = None,
            }
            if self.syntax.name == "Markdown" && !was_fenced && !in_fence(&state.stack) {
                strike(&s[..s.len() - 1], &mut tokens);
            }
            if line >= lines.start {
                out.push(tokens);
            }
        }
        out
    }

    /// Parses one line (ending in a line break) and returns the roles of the text before the break.
    fn tokens(&mut self, parse: &mut ParseState, stack: &mut ScopeStack, s: &str) -> Tokens {
        let len = s.len() - 1;
        // A line the regex engine gives up on (too much backtracking) is left plain, and the state carries on.
        let ops = parse.parse_line(s, self.set).unwrap_or_default();
        let mut tokens = Vec::new();
        let mut at = 0;
        let mut role = self.role_of(stack);
        for (pos, op) in ops {
            let pos = pos.min(len);
            if pos > at {
                push_merged(&mut tokens, at..pos, role);
                at = pos;
            }
            let _ = stack.apply(&op);
            role = self.role_of(stack);
        }
        if len > at {
            push_merged(&mut tokens, at..len, role);
        }
        tokens
    }

    /// The role of the innermost scope on the stack that has one.
    fn role_of(&mut self, stack: &ScopeStack) -> Role {
        for scope in stack.as_slice().iter().rev() {
            let role = *self
                .roles
                .entry(*scope)
                .or_insert_with(|| classify(&scope.build_string()));
            if let Some(role) = role {
                return role;
            }
        }
        Role::Plain
    }
}

/// Only the Markdown grammar has this scope, so other languages never look for a fence.
fn in_fence(stack: &ScopeStack) -> bool {
    static FENCE: OnceLock<Option<Scope>> = OnceLock::new();
    FENCE
        .get_or_init(|| Scope::new("markup.raw.code-fence").ok())
        .is_some_and(|fence| stack.as_slice().iter().any(|s| fence.is_prefix_of(*s)))
}

/// The bundled Markdown grammar knows no `~~strikethrough~~`, so mark `~~text~~` (markers and text) as `Muted`, the
/// faded look strikethrough stands for. Only stretches the grammar left plain are touched, so code spans keep their color.
/// shortcut: no real line-through (Slint's `Text` has none) and no pairing across lines, when Slint adds one.
fn strike(line: &str, tokens: &mut Tokens) {
    let plain = |at: usize, tokens: &Tokens| tokens.iter().any(|(r, role)| *role == Role::Plain && r.contains(&at));
    let mut from = 0;
    while let Some(open) = line[from..].find("~~").map(|i| i + from) {
        let Some(close) = line[open + 2..].find("~~").map(|i| i + open + 2) else {
            break;
        };
        if close > open + 2 && plain(open, tokens) && plain(close, tokens) {
            let mut out = Vec::with_capacity(tokens.len() + 2);
            for (r, role) in tokens.drain(..) {
                let (a, b) = (r.start.max(open), r.end.min(close + 2));
                if role != Role::Plain || a >= b {
                    out.push((r, role));
                    continue;
                }
                for (range, role) in [(r.start..a, role), (a..b, Role::Muted), (b..r.end, role)] {
                    if !range.is_empty() {
                        push_merged(&mut out, range, role);
                    }
                }
            }
            *tokens = out;
        }
        from = close + 2;
    }
}

fn push_merged(tokens: &mut Vec<(Range<usize>, Role)>, range: Range<usize>, role: Role) {
    match tokens.last_mut() {
        Some((last, r)) if *r == role && last.end == range.start => last.end = range.end,
        _ => tokens.push((range, role)),
    }
}

/// What a scope name means for the colors, or None when it means nothing by itself (`source.rust`, `meta.block`).
fn classify(scope: &str) -> Option<Role> {
    let starts = |prefix: &str| scope.starts_with(prefix);
    Some(if starts("punctuation.definition.list_item") {
        Role::Entity
    // Comments, and the markup characters of Markdown. A quote mark in code is `punctuation.definition.string...rust`,
    // so it falls through to the string around it.
    } else if starts("comment")
        || starts("meta.separator")
        || (starts("punctuation.definition") && scope.ends_with(".markdown"))
    {
        Role::Muted
    } else if starts("markup.heading") {
        Role::Heading
    } else if starts("markup.underline.link") || starts("string.other.link") || starts("meta.link") {
        Role::Link
    } else if starts("markup.bold") {
        Role::Strong
    } else if starts("markup.italic") {
        Role::Emphasis
    } else if starts("markup.raw") {
        Role::Code
    } else if starts("markup.quote") {
        Role::Quote
    } else if starts("string") {
        Role::Code
    } else if starts("constant") {
        Role::Number
    } else if starts("keyword") || starts("storage") || starts("entity.name.tag") {
        Role::Keyword
    } else if starts("entity.name.function") {
        Role::Function
    // A Markdown heading's text is `entity.name.section` inside `markup.heading`, which must keep deciding.
    } else if starts("entity.name") && !(starts("entity.name.section") && scope.ends_with(".markdown")) {
        Role::Entity
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn highlighter(name: &str) -> Highlighter {
        SET.get_or_init(SyntaxSet::load_defaults_newlines);
        Highlighter::new(name).unwrap_or_else(|| panic!("no grammar for {name}"))
    }

    /// (text, role) pairs of each line, for reading a test.
    fn marked(h: &mut Highlighter, text: &str) -> Vec<Vec<(String, Role)>> {
        let starts: Vec<Range<usize>> = {
            let mut at = 0;
            text.split('\n')
                .map(|l| {
                    let r = at..at + l.len();
                    at += l.len() + 1;
                    r
                })
                .collect()
        };
        let all = h.lines(text, 0..starts.len(), |i| starts[i].clone());
        all.into_iter()
            .zip(&starts)
            .map(|(tokens, r)| {
                tokens
                    .into_iter()
                    .map(|(t, role)| (text[r.start + t.start..r.start + t.end].to_string(), role))
                    .collect()
            })
            .collect()
    }

    fn role_of(tokens: &[(String, Role)], text: &str) -> Role {
        tokens
            .iter()
            .find(|(t, _)| t.contains(text))
            .unwrap_or_else(|| panic!("{text:?} not in {tokens:?}"))
            .1
    }

    #[test]
    fn markdown_headings_dim_the_marker_and_color_the_words() {
        let mut h = highlighter("a.md");
        let lines = marked(&mut h, "# Title here\n\nplain words");
        assert_eq!(role_of(&lines[0], "#"), Role::Muted);
        assert_eq!(role_of(&lines[0], "Title"), Role::Heading);
        assert!(lines[1].is_empty(), "an empty line has nothing to color");
        assert_eq!(role_of(&lines[2], "plain"), Role::Plain);
    }

    #[test]
    fn markdown_strikethrough_is_faded() {
        let mut h = highlighter("a.md");
        let lines = marked(&mut h, "a ~~gone~~ b `~~x~~`");
        assert_eq!(role_of(&lines[0], "~~gone~~"), Role::Muted);
        assert_eq!(role_of(&lines[0], " b "), Role::Plain);
    }

    #[test]
    fn markdown_bold_and_italic_get_their_own_roles() {
        let mut h = highlighter("a.md");
        let lines = marked(&mut h, "a **bold** and *slanted* b");
        assert_eq!(role_of(&lines[0], "bold"), Role::Strong);
        assert_eq!(role_of(&lines[0], "slanted"), Role::Emphasis);
        assert_eq!(role_of(&lines[0], "**"), Role::Muted);
    }

    #[test]
    fn markdown_links_code_lists_and_quotes() {
        let mut h = highlighter("a.md");
        // The blank line matters: a `>` right under a list item belongs to the item.
        let lines = marked(&mut h, "- item with `code` and [a link](https://x.org)\n\n> quoted");
        assert_eq!(role_of(&lines[0], "-"), Role::Entity);
        assert_eq!(role_of(&lines[0], "code"), Role::Code);
        assert_eq!(role_of(&lines[0], "https://x.org"), Role::Link);
        assert_eq!(role_of(&lines[2], "quoted"), Role::Quote);
    }

    #[test]
    fn a_fenced_block_carries_its_state_across_lines() {
        let mut h = highlighter("a.md");
        let lines = marked(&mut h, "```rust\nfn main() { let x = 1; }\n```\nafter");
        assert_eq!(role_of(&lines[1], "fn"), Role::Keyword);
        assert_eq!(role_of(&lines[1], "1"), Role::Number);
        assert_eq!(role_of(&lines[1], "main"), Role::Function);
        assert_eq!(role_of(&lines[3], "after"), Role::Plain, "the fence is closed");
    }

    #[test]
    fn type_names_are_entities_and_heading_text_stays_a_heading() {
        let rust = marked(&mut highlighter("a.rs"), "struct Foo;");
        assert_eq!(role_of(&rust[0], "Foo"), Role::Entity);
        let md = marked(&mut highlighter("a.md"), "# Title");
        assert_eq!(role_of(&md[0], "Title"), Role::Heading);
    }

    #[test]
    fn a_fence_takes_the_language_from_its_opening_line() {
        let mut h = highlighter("a.md");
        let lines = marked(&mut h, "text\n~~~python title=x\n# note\n```\n~~~\nafter");
        assert_eq!(role_of(&lines[2], "note"), Role::Muted);
        assert_eq!(role_of(&lines[5], "after"), Role::Plain);

        for opening in ["```nosuch", "```"] {
            let mut h = highlighter("a.md");
            let lines = marked(&mut h, &format!("{opening}\nfn x = 1\n```\nafter"));
            assert_eq!(role_of(&lines[1], "fn x = 1"), Role::Code, "{opening}");
        }
    }

    #[test]
    fn a_code_block_on_its_own_is_colored_by_its_info_string() {
        syntax_set_for_tests();
        let lines = code("rust,ignore", "fn x() {}\n\n// note").unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0][0].1, Role::Keyword);
        assert_eq!(lines[2][0].1, Role::Muted);
        assert!(code("nosuch", "x").is_none());
        assert!(code("", "x").is_none());
    }

    #[test]
    fn every_listed_type_is_read_back_as_itself() {
        syntax_set_for_tests();
        let types = file_types();
        for (name, file) in &types {
            let h = Highlighter::new(file).unwrap();
            assert_eq!(h.language(), name, "{file}");
        }
        for name in ["Markdown", "Plain Text", "Makefile", "Rust"] {
            assert!(types.iter().any(|(n, _)| n == name), "{name}");
        }
    }

    #[test]
    fn a_view_that_starts_inside_a_long_fence_knows_its_language() {
        let text = format!("```rust\n{}```", "let x = 1;\n".repeat(STRIDE * 3));
        let ranges = lines_of(&text);
        let mut h = highlighter("a.md");
        let all = h.lines(&text, 0..ranges.len(), |i| ranges[i].clone());
        h.cached = None;
        let from = STRIDE * 2 + 3;
        let view = h.lines(&text, from..from + 4, |i| ranges[i].clone());
        assert_eq!(view, all[from..from + 4]);
        assert!(view[0].iter().any(|(_, role)| *role == Role::Keyword));
    }

    #[test]
    fn rust_comments_strings_and_numbers() {
        let mut h = highlighter("main.rs");
        let lines = marked(&mut h, "let s = \"hi\"; // note\nlet n = 42;");
        assert_eq!(role_of(&lines[0], "let"), Role::Keyword);
        assert_eq!(role_of(&lines[0], "hi"), Role::Code);
        assert_eq!(role_of(&lines[0], "note"), Role::Muted);
        assert_eq!(role_of(&lines[1], "42"), Role::Number);
    }

    #[test]
    fn a_very_long_line_stays_plain_and_the_next_one_is_colored() {
        let mut h = highlighter("main.rs");
        let long = format!("let s = \"{}\";\nlet n = 1;", "x".repeat(LONG_LINE));
        let lines = marked(&mut h, &long);
        assert!(lines[0].is_empty());
        assert_eq!(role_of(&lines[1], "let"), Role::Keyword);
    }

    #[test]
    fn unknown_extensions_have_no_highlighter() {
        SET.get_or_init(SyntaxSet::load_defaults_newlines);
        assert!(Highlighter::new("notes.zzz").is_none());
    }

    #[test]
    fn a_view_far_down_matches_parsing_from_the_top_and_an_edit_invalidates_it() {
        let text: String = (0..300)
            .map(|i| {
                if i == 10 {
                    "```".to_string()
                } else {
                    format!("line {i}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let starts: Vec<Range<usize>> = {
            let mut at = 0;
            text.split('\n')
                .map(|l| {
                    let r = at..at + l.len();
                    at += l.len() + 1;
                    r
                })
                .collect()
        };
        let mut from_top = highlighter("a.md");
        let all = from_top.lines(&text, 0..300, |i| starts[i].clone());
        let mut jumped = highlighter("a.md");
        let tail = jumped.lines(&text, 250..260, |i| starts[i].clone());
        assert_eq!(tail, all[250..260], "line 250 is inside the fence opened on line 10");
        assert!(tail[0].iter().all(|(_, r)| *r == Role::Code));
        // Closing the fence at line 10 changes everything after it.
        jumped.invalidate_from(10);
        let text2 = text.replacen("```", "text", 1);
        let after = jumped.lines(&text2, 250..251, |i| starts[i].clone());
        assert_eq!(
            role_of(
                &after[0]
                    .iter()
                    .map(|(r, role)| (
                        text2[starts[250].start + r.start..starts[250].start + r.end].to_string(),
                        *role
                    ))
                    .collect::<Vec<_>>(),
                "line"
            ),
            Role::Plain
        );
    }

    fn lines_of(text: &str) -> Vec<Range<usize>> {
        let mut at = 0;
        text.split('\n')
            .map(|l| {
                let r = at..at + l.len();
                at += l.len() + 1;
                r
            })
            .collect()
    }

    #[test]
    fn a_far_view_starts_afresh_instead_of_parsing_everything_above() {
        let text: String = (0..(MAX_GAP + 500))
            .map(|i| format!("## Heading {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let starts = lines_of(&text);
        let mut h = highlighter("a.md");
        let far = MAX_GAP + 400;
        let tokens = h.lines(&text, far..far + 3, |i| starts[i].clone());
        assert_eq!(tokens.len(), 3);
        assert!(tokens[0].iter().any(|(_, r)| *r == Role::Heading));
        // It parsed from about WARMUP lines above, not from the top: no state was saved between the two.
        let between = h
            .snapshots
            .keys()
            .filter(|&&k| k > 0 && k * STRIDE < far - WARMUP - STRIDE)
            .count();
        assert_eq!(between, 0);
    }

    #[test]
    fn showing_the_same_lines_again_after_an_edit_reuses_the_ones_above_it() {
        let text: String = (0..60).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let starts = lines_of(&text);
        let mut h = highlighter("a.md");
        let first = h.lines(&text, 0..40, |i| starts[i].clone());
        h.invalidate_from(30);
        // Lines 0..30 must come from the cache: a range function that panics for them proves nothing parsed them.
        let again = h.lines(&text, 0..40, |i| {
            assert!(i >= 16, "line {i} was parsed again");
            starts[i].clone()
        });
        assert_eq!(first, again);
        // An edit above the view throws everything away.
        h.invalidate_from(0);
        assert!(h.cached.is_none());
    }
}
