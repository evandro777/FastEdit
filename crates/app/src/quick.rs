//! What fills the quick-open overlay: files (Ctrl+E), the search in all files (Ctrl+Shift+F), the lint problems and
//! the file types.

use super::*;

/// How many files quick open lists; it says so when more match.
const QUICK_RESULTS: usize = 50;
/// The search in all files stops here: the list is for picking, not for counting.
const GREP_RESULTS: usize = 500;
const GREP_MIN_CHARS: usize = 2;
const GREP_DELAY: Duration = Duration::from_millis(200);

/// The problems of the open text whose message or code holds `query`, grouped by what is wrong (a rule, or one word or
/// target) with one row for each line under a header. A header opens the group's first line.
pub(super) fn problems_list(app: &mut App, ui: &Main, query: &str) {
    let tr = ui.global::<Tr>();
    let query = query.to_lowercase();
    app.problem_at.clear();
    // (header, code, where each of its lines starts, is spelling), in the order the groups first appear.
    let mut groups: Vec<(SharedString, String, Vec<usize>, bool)> = Vec::new();
    let mut index: HashMap<(u16, String), usize> = HashMap::new();
    let mut shown = 0;
    if let Some(doc) = app.tabs.active() {
        let linted = doc.linted == Some(doc.lint_key());
        let text = doc.editor.buf.text();
        for p in spelling::marks(doc, linted) {
            let message: SharedString = match p.rule {
                lint::SYNTAX => doc.syntax_error.as_str().into(),
                rule => tr.invoke_lint(rule.into()),
            };
            // A missing file is named by its target instead of a rule number, a word by itself.
            let (code, named) = match p.rule {
                lint::SYNTAX => (doc.syntax().map_or("", Syntax::name).to_string(), false),
                0 | lint::SPELL => (text[p.range.clone()].to_string(), true),
                rule => (format!("MD{rule:03}"), false),
            };
            if !format!("{code} {message}").to_lowercase().contains(&query) {
                continue;
            }
            let at = *index.entry((p.rule, code.clone())).or_insert_with(|| {
                // What names the group goes first; the other half is its small print.
                let (title, small) = if named {
                    (code.as_str().into(), message)
                } else {
                    (message, code.as_str().into())
                };
                groups.push((title, small.to_string(), Vec::new(), p.rule == lint::SPELL));
                groups.len() - 1
            });
            let starts = &mut groups[at].2;
            // Two problems on one line are one row.
            if starts
                .last()
                .is_none_or(|&s| doc.editor.buf.line_start(s) != doc.editor.buf.line_start(p.range.start))
            {
                starts.push(p.range.start);
            }
            shown += 1;
            if shown == GREP_RESULTS {
                break;
            }
        }
    }
    let mut items = Vec::new();
    if let Some(doc) = app.tabs.active() {
        let buf = &doc.editor.buf;
        // Misspellings are the least urgent: after every other group (the sort is stable).
        groups.sort_by_key(|g| g.3);
        for (title, small, starts, _) in groups {
            app.problem_at.push(starts[0]);
            items.push(QuickItem {
                count: starts.len() as i32,
                runs: model(vec![NameRun {
                    text: title,
                    hit: false,
                }]),
                dir: small.into(),
                header: true,
                kind: 0,
            });
            for start in starts {
                app.problem_at.push(start);
                let line = buf.text()[buf.line_range(start)].trim();
                items.push(QuickItem {
                    count: 0,
                    runs: model(vec![NameRun {
                        text: line.into(),
                        hit: false,
                    }]),
                    dir: (buf.line_col(start).0).to_string().into(),
                    header: false,
                    kind: 0,
                });
            }
        }
    }
    ui.set_quick_results(model(items));
}

pub(super) fn problems_open(app: &mut App, ui: &Main) {
    // A search in all files still running must not put its rows in this list.
    app.grep_generation.fetch_add(1, Ordering::Relaxed);
    let Some(doc) = app.tabs.active() else { return };
    relint(doc);
    refresh_editor(app, ui);
    problems_list(app, ui, "");
    ui.set_quick_more(false);
    ui.set_quick_searching(false);
    ui.set_quick_mode(QuickMode::Problems);
    ui.set_quick_open(true);
}

/// Names a command in `recent.toml`: what it runs, so it holds in every language.
pub(super) fn command_id(item: &BarItem) -> String {
    format!("{}:{}:{}", item.kind, item.key, item.shift)
}

/// The commands of the menu bar that can run now and match `query`, as "Menu: Item" with its keys. With no query the
/// `recent` ones come first, newest first.
fn command_rows(menus: &[(String, Vec<BarItem>)], query: &str, recent: &[String]) -> Vec<(String, BarItem)> {
    let all: Vec<(String, BarItem)> = menus
        .iter()
        .flat_map(|(menu, items)| {
            items
                .iter()
                // Not the palette itself.
                .filter(|i| i.enabled && !(i.kind == 0 && i.shift && i.key == "p"))
                .map(move |i| (format!("{menu}: {}", i.title.trim_end_matches('…')), i.clone()))
        })
        .collect();
    let labels: Vec<String> = all.iter().map(|(label, _)| label.clone()).collect();
    let mut ranked = project::rank(query, &labels, labels.len());
    // What holds the words as typed comes first: the ranking made for paths puts "Replace in file" above
    // "Find in file" for "find in".
    let typed = query.to_lowercase();
    ranked.sort_by_key(|&i| !labels[i].to_lowercase().contains(&typed));
    if query.is_empty() {
        ranked.sort_by_key(|&i| {
            let id = command_id(&all[i].1);
            recent.iter().position(|r| *r == id).unwrap_or(recent.len())
        });
    }
    ranked.into_iter().map(|i| all[i].clone()).collect()
}

/// The group (`QuickItem.kind` of its header row) that starts before a command, when the first `recent` ones are
/// recently used; 0 for none.
fn group_mark(index: usize, recent: usize) -> i32 {
    match index {
        _ if recent == 0 => 0,
        0 => 1,
        i if i == recent => 2,
        _ => 0,
    }
}

fn commands_list(app: &mut App, ui: &Main, query: &str) {
    let menus: Vec<(String, Vec<BarItem>)> = ui
        .get_menus()
        .iter()
        .map(|m| (m.title.to_string(), m.items.iter().collect()))
        .collect();
    let recent = recent_lists().commands;
    let rows = command_rows(&menus, query, &recent);
    // Those that can run are at the top; a search has no groups.
    let used = if query.is_empty() {
        rows.iter().filter(|(_, c)| recent.contains(&command_id(c))).count()
    } else {
        0
    };
    let mut items = Vec::new();
    app.commands.clear();
    for (i, (label, command)) in rows.into_iter().enumerate() {
        let group = group_mark(i, used);
        if group > 0 {
            items.push(QuickItem {
                header: true,
                kind: group,
                ..Default::default()
            });
            // A header cannot be picked; this keeps the commands at their row's index.
            app.commands.push(BarItem::default());
        }
        let runs = project::match_runs(query, &label)
            .into_iter()
            .map(|(text, hit)| NameRun { text: text.into(), hit })
            .collect();
        items.push(QuickItem {
            runs: model(runs),
            dir: command.shortcut.clone(),
            header: false,
            kind: 0,
            count: 0,
        });
        app.commands.push(command);
    }
    ui.set_quick_more(false);
    ui.set_quick_results(model(items));
}

/// The headings of the open Markdown text whose title holds `query`, indented by level.
pub(super) fn headings_list(app: &mut App, ui: &Main, query: &str) {
    let query = query.to_lowercase();
    app.heading_at.clear();
    let Some(doc) = app.tabs.active() else { return };
    let text = doc.editor.buf.text();
    // The view jumps to a block, the text to a byte.
    let headings: Vec<(u8, String, usize)> = if doc.view {
        markdown::blocks(text)
            .into_iter()
            .enumerate()
            .filter_map(|(i, b)| match b.kind {
                markdown::Kind::Heading(level) => Some((level, markdown::plain(&b.text), i)),
                _ => None,
            })
            .collect()
    } else {
        markdown::outline(text)
    };
    let mut items = Vec::new();
    for (level, title, at) in headings {
        if !title.to_lowercase().contains(&query) {
            continue;
        }
        app.heading_at.push(at);
        // Three runs: the indent, a leading emoji (drawn in the emoji font, as the view does) and the rest.
        let (emoji, rest) = split_emoji(&title);
        let gap = if emoji.is_empty() { "" } else { " " };
        let runs = [
            "    ".repeat(usize::from(level.saturating_sub(1))),
            emoji.to_string(),
            format!("{gap}{rest}"),
        ]
        .map(|text| NameRun {
            text: text.into(),
            hit: false,
        });
        items.push(QuickItem {
            count: 0,
            runs: model(runs.into()),
            dir: Default::default(),
            header: false,
            kind: 0,
        });
    }
    ui.set_quick_results(model(items));
}

pub(super) fn headings_open(app: &mut App, ui: &Main) {
    if !app.tabs.active().is_some_and(|d| d.is_markdown()) {
        return;
    }
    // A search in all files still running must not put its rows in this list.
    app.grep_generation.fetch_add(1, Ordering::Relaxed);
    headings_list(app, ui, "");
    ui.set_quick_more(false);
    ui.set_quick_searching(false);
    ui.set_quick_mode(QuickMode::Headings);
    ui.set_quick_open(true);
}

/// Goes to the heading of the row `index`, on the side (text or view) the list was made for.
pub(super) fn open_heading(app: &mut App, ui: &Main, index: usize) {
    let Some(&at) = app.heading_at.get(index) else {
        return;
    };
    let Some(doc) = app.tabs.active() else { return };
    if doc.view {
        ui.invoke_preview_reveal(at as i32);
    } else if let Some(before) = doc.editor.buf.text().get(..at) {
        // As "Go to line", so a macro records it.
        let line = before.matches('\n').count() + 1;
        goto_line(app, ui, &line.to_string());
    }
}

/// Fills the file type list with the types matching `query`.
pub(super) fn types_list(app: &mut App, ui: &Main, query: &str) {
    let (names, files): (Vec<String>, Vec<String>) = highlight::file_types().into_iter().unzip();
    let picked = project::rank(query, &names, names.len());
    let current = app.tabs.active().and_then(|d| d.editor.language().map(str::to_string));
    let tr = ui.global::<Tr>();
    let items: Vec<QuickItem> = picked
        .iter()
        .map(|&i| {
            let runs = project::match_runs(query, &names[i])
                .into_iter()
                .map(|(text, hit)| NameRun { text: text.into(), hit })
                .collect();
            QuickItem {
                runs: model(runs),
                dir: if current.as_ref() == Some(&names[i]) {
                    tr.invoke_current_type()
                } else {
                    Default::default()
                },
                header: false,
                kind: 0,
                count: 0,
            }
        })
        .collect();
    // The whole list opens on the type in use; a search picks its best match.
    let start = picked.iter().position(|&i| current.as_ref() == Some(&names[i]));
    ui.set_quick_start(start.filter(|_| query.is_empty()).unwrap_or(0) as i32);
    app.types = picked.iter().map(|&i| files[i].clone()).collect();
    app.types_query = query.to_string();
    ui.set_quick_results(model(items));
}

pub(super) fn types_open(app: &mut App, ui: &Main) {
    // A search in all files still running must not put its rows in this list.
    app.grep_generation.fetch_add(1, Ordering::Relaxed);
    if app.tabs.active().is_none() {
        return;
    }
    types_list(app, ui, "");
    ui.set_quick_more(false);
    ui.set_quick_searching(false);
    ui.set_quick_mode(QuickMode::Types);
    ui.set_quick_open(true);
}

/// Fills the quick-open list for `query`: the best matches among the project's files, or among the open files without a
/// project. With no query it lists the open files first, then the rest. A query that starts with ">" lists commands.
/// A row of the file list: a group's name (`QuickItem.kind`: 1 open files, 2 the rest) or a file's path.
#[derive(Debug, PartialEq, Eq)]
enum FileRow {
    Header(i32),
    File(String),
}

/// The first `open_count` of `picked` are the open files. Two headed groups, but only when both exist.
fn file_rows(picked: Vec<String>, open_count: usize) -> Vec<FileRow> {
    let grouped = open_count > 0 && open_count < picked.len();
    let mut rows = Vec::new();
    for (i, path) in picked.into_iter().enumerate() {
        if grouped && (i == 0 || i == open_count) {
            rows.push(FileRow::Header(if i == 0 { 1 } else { 2 }));
        }
        rows.push(FileRow::File(path));
    }
    rows
}

pub(super) fn quick_search(app: &mut App, ui: &Main, query: &str) {
    app.quick_query = query.to_string();
    let command = query.strip_prefix('>');
    ui.set_quick_mode(if command.is_some() {
        QuickMode::Commands
    } else {
        QuickMode::Files
    });
    if let Some(command) = command {
        return commands_list(app, ui, command.trim());
    }
    let open: Vec<String> = app
        .tabs
        .docs()
        .iter()
        .filter_map(|d| d.path.as_deref())
        .map(|p| match &app.project {
            Some(proj) => rel_path(&proj.root, p).unwrap_or_else(|| p.to_string_lossy().into_owned()),
            None => p.to_string_lossy().into_owned(),
        })
        .collect();
    let files: &[String] = app.project.as_ref().map_or(open.as_slice(), |p| p.files.as_slice());
    let browsing = query.trim().is_empty();
    let mut picked: Vec<String> = if browsing {
        let mut v = open.clone();
        // One past the limit, to know whether anything was left out.
        v.extend(
            files
                .iter()
                .filter(|f| !open.contains(f))
                .take(QUICK_RESULTS + 1)
                .cloned(),
        );
        v
    } else {
        project::rank(query, files, QUICK_RESULTS + 1)
            .into_iter()
            .map(|i| files[i].clone())
            .collect()
    };
    picked.dedup();
    ui.set_quick_more(picked.len() > QUICK_RESULTS);
    picked.truncate(QUICK_RESULTS);
    // Without a search the open files come first, then the rest of the project.
    let open_count = if browsing { open.len().min(picked.len()) } else { 0 };
    let mut items: Vec<QuickItem> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    for row in file_rows(picked, open_count) {
        match row {
            FileRow::Header(kind) => {
                items.push(QuickItem {
                    header: true,
                    kind,
                    ..Default::default()
                });
                // A header holds an empty path, so a row's index still finds its file.
                paths.push(String::new());
            }
            FileRow::File(path) => {
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
                let runs = project::match_runs(query, name)
                    .into_iter()
                    .map(|(text, hit)| NameRun { text: text.into(), hit })
                    .collect();
                items.push(QuickItem {
                    runs: model(runs),
                    dir: dir.into(),
                    header: false,
                    kind: project::file_kind(name),
                    count: 0,
                });
                paths.push(path);
            }
        }
    }
    app.quick = paths;
    ui.set_quick_results(model(items));
}

/// Fills the open list of files or found lines again: the project's files changed under it.
pub(super) fn requery(app: &mut App, ui: &Main) {
    // Commands do not come from the scan, and filling them again would move the pick back to the first row.
    if !ui.get_quick_open() {
        return;
    }
    let query = app.quick_query.clone();
    match ui.get_quick_mode() {
        QuickMode::Lines => grep_start(app, ui, &query),
        QuickMode::Files => quick_search(app, ui, &query),
        _ => {}
    }
}

/// Opens the list of files (`query` empty) or of commands (`query` ">").
pub(super) fn quick_open(app: &mut App, ui: &Main, query: &str) {
    scan_again(app, &ui.as_weak());
    // A search in all files still running must not put its rows in this list.
    app.grep_generation.fetch_add(1, Ordering::Relaxed);
    quick_search(app, ui, query);
    ui.set_quick_searching(false);
    ui.set_quick_open(true);
}

pub(super) fn grep_open(app: &mut App, ui: &Main) {
    scan_again(app, &ui.as_weak());
    grep_start(app, ui, "");
    ui.set_quick_more(false);
    ui.set_quick_mode(QuickMode::Lines);
    ui.set_quick_open(true);
}

/// Asks for a search once the typing pauses. The previous rows stay until the answer comes.
pub(super) fn grep_start(app: &mut App, ui: &Main, query: &str) {
    app.quick_query = query.to_string();
    let generation = app.grep_generation.fetch_add(1, Ordering::Relaxed) + 1;
    // One character matches nearly every line.
    let long_enough = query.chars().count() >= GREP_MIN_CHARS;
    ui.set_quick_searching(long_enough);
    if !long_enough {
        return show_hits(app, ui, Vec::new());
    }
    app.grep_pending = (query.to_string(), generation);
    let weak = ui.as_weak();
    app.grep_timer.start(slint::TimerMode::SingleShot, GREP_DELAY, move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_grep_due();
        }
    });
}

/// Searches the project's files (the open files without a project) on a thread. An open file is searched as its tab
/// has it, unsaved changes and all. The texts are copied here, after the pause: a big one must not be copied per key.
pub(super) fn grep_run(app: &mut App, weak: &slint::Weak<Main>) {
    let (query, generation) = std::mem::take(&mut app.grep_pending);
    let latest = app.grep_generation.clone();
    // Closed, or the overlay went on to another list, while waiting.
    if latest.load(Ordering::Relaxed) != generation {
        return;
    }
    let root = app.project.as_ref().map(|p| p.root.clone());
    let open = app.tabs.docs().iter().filter_map(|d| {
        let path = d.path.as_deref()?;
        let name = match &root {
            Some(root) => rel_path(root, path)?,
            None => path.to_string_lossy().into_owned(),
        };
        Some((name, d.editor.buf.text()))
    });
    let files: Vec<(String, Option<String>)> = match &app.project {
        Some(p) => {
            let open: HashMap<String, &str> = open.collect();
            p.files
                .iter()
                .map(|f| (f.clone(), open.get(f).map(|t| t.to_string())))
                .collect()
        }
        None => open.map(|(name, text)| (name, Some(text.to_string()))).collect(),
    };
    let weak = weak.clone();
    std::thread::spawn(move || {
        // Without a project every file comes with its text, and nothing is read.
        let read = |file: &str| read_text(&root.as_ref()?.join(file));
        let cancelled = || latest.load(Ordering::Relaxed) != generation;
        let hits = project::grep(&files, read, &query, cancelled, GREP_RESULTS);
        post(&weak, Event::Found { generation, hits });
    });
}

pub(super) fn show_hits(app: &mut App, ui: &Main, hits: Vec<Hit>) {
    let run = |text: &str, hit| NameRun { text: text.into(), hit };
    let rows = grep_rows(&hits);
    let items: Vec<QuickItem> = rows
        .iter()
        .map(|&(i, header)| {
            let h = &hits[i];
            if header {
                let (dir, name) = h.file.rsplit_once('/').unwrap_or(("", &h.file));
                QuickItem {
                    runs: model(vec![run(name, false)]),
                    dir: dir.into(),
                    header,
                    kind: project::file_kind(name),
                    count: hits[i..].iter().take_while(|other| other.file == h.file).count() as i32,
                }
            } else {
                QuickItem {
                    runs: model(vec![run(&h.before, false), run(&h.matched, true), run(&h.after, false)]),
                    dir: h.line.to_string().into(),
                    header,
                    kind: 0,
                    count: 0,
                }
            }
        })
        .collect();
    app.grep_rows = rows.into_iter().map(|(i, _)| i).collect();
    app.grep = hits;
    ui.set_quick_results(model(items));
}

/// The rows of the list as (hit, is a header): one header before the first hit of each file. `grep` gives a file's
/// hits together.
fn grep_rows(hits: &[Hit]) -> Vec<(usize, bool)> {
    let mut rows = Vec::new();
    for (i, hit) in hits.iter().enumerate() {
        if i == 0 || hits[i - 1].file != hit.file {
            rows.push((i, true));
        }
        rows.push((i, false));
    }
    rows
}

/// Opens the file of the row `index` with the match selected (for a header, the file's first match).
pub(super) fn open_hit(app: &mut App, ui: &Main, index: usize) {
    let Some(hit) = app.grep_rows.get(index).and_then(|&i| app.grep.get(i)) else {
        return;
    };
    let (line, col, length, matched) = (hit.line, hit.col, hit.len, hit.matched.clone());
    let path = match &app.project {
        Some(p) => p.root.join(&hit.file),
        None => PathBuf::from(&hit.file),
    };
    open_path(app, ui, &path);
    let Some(doc) = app
        .tabs
        .active()
        .filter(|d| d.path.as_deref().map(canonical) == Some(canonical(&path)))
    else {
        return;
    };
    let text = doc.editor.buf.text();
    let start: usize = text.split('\n').take(line - 1).map(|l| l.len() + 1).sum();
    let range = start + col..start + col + length;
    // The file may have changed since it was searched: select only what is still there. Tabs show as spaces in
    // `matched`.
    if !text.get(range.clone()).is_some_and(|found| {
        found
            .replace('\t', " ")
            .to_ascii_lowercase()
            .starts_with(&matched.to_ascii_lowercase())
    }) {
        return;
    }
    // A selection is not seen in the Markdown view.
    if doc.view {
        toggle_view(app, ui);
    }
    if let Some(doc) = app.tabs.active() {
        doc.editor.buf.select(range);
        edited(app, ui);
        // Again once a tab that just opened has its final height, or the line can stay under the bottom edge.
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(40), move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_reveal();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_files_and_the_rest_get_a_header_each_only_when_both_exist() {
        let list = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let file = |n: &str| FileRow::File(n.into());
        assert_eq!(
            file_rows(list(&["a", "b", "c", "d"]), 2),
            [
                FileRow::Header(1),
                file("a"),
                file("b"),
                FileRow::Header(2),
                file("c"),
                file("d")
            ]
        );
        // Nothing open, or only open files: no headers, so a plain list keeps its rows.
        assert_eq!(file_rows(list(&["a", "b"]), 0), [file("a"), file("b")]);
        assert_eq!(file_rows(list(&["a", "b"]), 2), [file("a"), file("b")]);
        assert!(file_rows(Vec::new(), 0).is_empty());
    }

    #[test]
    fn the_palette_lists_the_menu_items_that_can_run() {
        let item = |title: &str, key: &str, enabled| BarItem {
            title: title.into(),
            key: key.into(),
            shift: key == "p",
            enabled,
            ..Default::default()
        };
        let menus = [
            (
                "Edit".to_string(),
                vec![item("Uppercase", "upper", true), item("Undo", "z", false)],
            ),
            (
                "View".to_string(),
                vec![item("Command palette…", "p", true), item("Go to line…", "g", true)],
            ),
        ];
        let labels = |query| -> Vec<String> { command_rows(&menus, query, &[]).into_iter().map(|(l, _)| l).collect() };
        assert_eq!(labels(""), ["Edit: Uppercase", "View: Go to line"]);
        // Newest first; "Undo" cannot run, so being recent does not show it.
        let recent = ["0:z:false", "0:g:false"].map(String::from);
        let first = |query| command_rows(&menus, query, &recent)[0].0.clone();
        assert_eq!(first(""), "View: Go to line");
        assert_eq!(command_rows(&menus, "", &recent).len(), 2);
        assert_eq!(first("upper"), "Edit: Uppercase");
        assert_eq!([0, 1, 2, 3].map(|i| group_mark(i, 2)), [1, 0, 2, 0]);
        assert_eq!([0, 1].map(|i| group_mark(i, 0)), [0, 0]);
        assert_eq!(labels("upper"), ["Edit: Uppercase"]);
        assert!(labels("undo").is_empty());
        let find = [(
            "Find".to_string(),
            vec![item("Replace in file", "h", true), item("Find in file", "f", true)],
        )];
        assert_eq!(command_rows(&find, "find in", &[])[0].0, "Find: Find in file");
    }

    #[test]
    fn found_lines_are_grouped_under_one_header_per_file() {
        let files = [
            ("a.md".to_string(), Some("x\nx".to_string())),
            ("b.md".to_string(), Some("x".to_string())),
        ];
        let hits = project::grep(&files, |_| None, "x", || false, 10);
        assert_eq!(
            grep_rows(&hits),
            [(0, true), (0, false), (1, false), (2, true), (2, false)]
        );
    }
}
