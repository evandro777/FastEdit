//! What fills the quick-open overlay: files (Ctrl+E), the search in all files (Ctrl+Shift+F), the lint problems and
//! the file types.

use super::*;

/// How many files quick open lists; it says so when more match.
const QUICK_RESULTS: usize = 50;
/// The search in all files stops here: the list is for picking, not for counting.
const GREP_RESULTS: usize = 500;
const GREP_MIN_CHARS: usize = 2;
const GREP_DELAY: Duration = Duration::from_millis(200);

/// The problems of the open text whose message or code holds `query`.
pub(super) fn problems_list(app: &mut App, ui: &Main, query: &str) {
    let tr = ui.global::<Tr>();
    let query = query.to_lowercase();
    app.problem_at.clear();
    let mut items = Vec::new();
    if let Some(doc) = app.tabs.active() {
        for p in &doc.problems {
            let message = tr.invoke_lint(p.rule.into());
            // A missing file is named by its target instead of a rule number.
            let code = match p.rule {
                0 => doc.editor.buf.text()[p.range.clone()].to_string(),
                rule => format!("MD{rule:03}"),
            };
            if !format!("{code} {message}").to_lowercase().contains(&query) {
                continue;
            }
            let line = doc.editor.buf.line_col(p.range.start).0;
            app.problem_at.push(p.range.start);
            let run = NameRun {
                text: message,
                hit: false,
            };
            items.push(QuickItem {
                count: 0,
                runs: model(vec![run]),
                dir: tr.invoke_lint_where(line as i32, code.into()),
                header: false,
                kind: 0,
            });
            if items.len() == GREP_RESULTS {
                break;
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
    ui.set_quick_lines(false);
    ui.set_quick_problems(true);
    ui.set_quick_types(false);
    ui.set_quick_headings(false);
    ui.set_quick_open(true);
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
        let run = NameRun {
            text: format!("{}{title}", "    ".repeat(usize::from(level.saturating_sub(1)))).into(),
            hit: false,
        };
        items.push(QuickItem {
            count: 0,
            runs: model(vec![run]),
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
    ui.set_quick_lines(false);
    ui.set_quick_problems(false);
    ui.set_quick_types(false);
    ui.set_quick_headings(true);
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
    ui.set_quick_lines(false);
    ui.set_quick_problems(false);
    ui.set_quick_types(true);
    ui.set_quick_headings(false);
    ui.set_quick_open(true);
}

/// Fills the quick-open list for `query`: the best matches among the project's files, or among the open files without a
/// project. With no query it lists the open files first, then the rest.
pub(super) fn quick_search(app: &mut App, ui: &Main, query: &str) {
    app.quick_query = query.to_string();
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
    let mut picked: Vec<String> = if query.trim().is_empty() {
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
    let items: Vec<QuickItem> = picked
        .iter()
        .map(|path| {
            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
            let runs = project::match_runs(query, name)
                .into_iter()
                .map(|(text, hit)| NameRun { text: text.into(), hit })
                .collect();
            QuickItem {
                runs: model(runs),
                dir: dir.into(),
                header: false,
                kind: project::file_kind(name),
                count: 0,
            }
        })
        .collect();
    app.quick = picked;
    ui.set_quick_results(model(items));
}

/// Fills the open list of files or found lines again: the project's files changed under it.
pub(super) fn requery(app: &mut App, ui: &Main) {
    if !ui.get_quick_open() || ui.get_quick_types() || ui.get_quick_problems() || ui.get_quick_headings() {
        return;
    }
    let query = app.quick_query.clone();
    if ui.get_quick_lines() {
        grep_start(app, ui, &query);
    } else {
        quick_search(app, ui, &query);
    }
}

pub(super) fn quick_open(app: &mut App, ui: &Main) {
    scan_again(app, &ui.as_weak());
    // A search in all files still running must not put its rows in this list.
    app.grep_generation.fetch_add(1, Ordering::Relaxed);
    quick_search(app, ui, "");
    ui.set_quick_searching(false);
    ui.set_quick_lines(false);
    ui.set_quick_problems(false);
    ui.set_quick_types(false);
    ui.set_quick_headings(false);
    ui.set_quick_open(true);
}

pub(super) fn grep_open(app: &mut App, ui: &Main) {
    scan_again(app, &ui.as_weak());
    grep_start(app, ui, "");
    ui.set_quick_more(false);
    ui.set_quick_problems(false);
    ui.set_quick_types(false);
    ui.set_quick_headings(false);
    ui.set_quick_lines(true);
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
