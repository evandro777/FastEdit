use fastedit_core::{
    buffer::{Stats, selection_stats, stats, words},
    complete,
    doc::{DiskVersion, Doc, OpenError, SaveError, Tabs, file_name, read_text},
    editor::{Editor, Key, Mods, RowSpan, Shortcut, Step, Whitespace, split_emoji},
    editorconfig,
    highlight::{self, Role},
    html,
    lint::Problem,
    markdown,
    project::{self, Hit, Project, TreeStep},
    settings::{FONT_SIZES, Recent, Recovery, Session, Settings},
};
use slint::winit_030::{
    EventResult, WinitWindowAccessor,
    winit::{
        event::WindowEvent as WinitWindowEvent,
        keyboard::{Key as WinitKey, NamedKey},
    },
};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel, platform::Key as SlintKey};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

slint::include_modules!();

mod disk;
#[cfg(debug_assertions)]
mod fixtures;
mod instance;
mod prefs;
mod quick;
mod watch;

use disk::{DiskIssue, apply_disk_probe, probe_disk, reload_recovered, update_disk_notice};
use quick::{
    grep_open, grep_run, grep_start, headings_list, headings_open, open_heading, open_hit, problems_list,
    problems_open, quick_open, quick_search, requery, show_hits, types_list, types_open,
};

/// Rows kept above and below the ones in view, so a fast scroll never shows an undrawn row.
const MARGIN_ROWS: usize = 3;
/// Two presses this close in time and place are a double click (and a third one a triple click).
const MULTI_CLICK: Duration = Duration::from_millis(400);
const LINT_DELAY: Duration = Duration::from_millis(300);

/// Something that happened on another thread (a file dialog, a folder scan, a second start). The thread queues it
/// here and wakes the window, which handles it on its own thread: the state lives there and is not `Send`.
enum Event {
    PickedFile(PathBuf),
    PickedFolder(PathBuf),
    DroppedPath(PathBuf),
    SaveAs {
        doc: u64,
        path: PathBuf,
        close_after: bool,
    },
    /// Where "Export as HTML" was told to write, for the document `doc`; `embed` puts its local images in the page.
    Export {
        doc: u64,
        path: PathBuf,
        embed: bool,
    },
    /// The export finished writing `path`, or failed with `error`.
    Exported {
        path: PathBuf,
        error: Option<String>,
    },
    Scanned {
        root: PathBuf,
        files: Vec<String>,
        /// `Project::edits` when the scan started.
        edits: u64,
        /// The scan that opens the project, not a later look for what other programs did.
        first: bool,
    },
    /// The window got the focus: files may have come or gone meanwhile.
    Rescan,
    /// What a later start sent: `show`, or `open <path>`.
    Command(String),
    /// The answer to the search in all files numbered `generation`.
    Found {
        generation: u64,
        hits: Vec<Hit>,
    },
    DiskChanged(Vec<u64>),
    DiskProbe(watch::Request, watch::Outcome),
}

static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

fn post(weak: &slint::Weak<Main>, event: Event) {
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push_back(event);
    let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_thread_event());
}

/// What the answer to the open question continues with.
#[derive(Default, PartialEq)]
enum Pending {
    #[default]
    Nothing,
    /// Closing the tab of this document.
    CloseTab(u64),
    CloseWindow,
    /// Opening only the end of this file, which is too big.
    OpenTail(PathBuf),
    /// Moving this tree row (its path below the project) to the Trash.
    Trash(String),
    /// Exporting this document as HTML: the answer says what to do with its images.
    Export(u64),
}

#[derive(Default)]
struct App {
    tabs: Tabs,
    watcher: Option<watch::Watcher>,
    disk_issues: HashMap<u64, (DiskIssue, bool)>,
    project: Option<Project>,
    /// Columns the text is wrapped at, from the width of the window.
    cols: usize,
    pending: Pending,
    /// The window is going away for good: do not ask about unsaved work again.
    closing: bool,
    /// What quick open lists now, to open the one picked: paths below the project, or full paths without one.
    quick: Vec<String>,
    /// What is typed in quick open or the search in all files, to run it again after a rescan.
    quick_query: String,
    /// A folder scan is running: no second one is started.
    scanning: bool,
    /// What the file type list shows now: the file name each row reads the text as.
    types: Vec<String>,
    /// What the search in all files lists now.
    grep: Vec<Hit>,
    /// The hit each row of that list opens (a file's header row opens its first one).
    grep_rows: Vec<usize>,
    /// The preference: record what is opened in the recent lists (off in fixture runs).
    keep_recent: bool,
    /// The number of the newest such search: an older one stops, and its answer is dropped.
    grep_generation: Arc<AtomicU64>,
    /// The search waiting for a pause in the typing: its query and number.
    grep_pending: (String, u64),
    grep_timer: slint::Timer,
    /// What the find bar (Ctrl+F) is looking for.
    find: String,
    last_press: Option<(Instant, i32, i32, u8)>,
    /// The button is still down on a link that was Ctrl+clicked.
    following: bool,
    /// The preference: remember the files of the project (off in fixture runs).
    restore: bool,
    /// What was last read or written, so only a change is written.
    session: Session,
    /// The files of that session that could not be opened, and whether each was pinned.
    skipped: Vec<(PathBuf, bool)>,
    /// What is typed in the file type list, to fill it again.
    types_query: String,
    /// The link completion on screen, and where in the text its partial starts.
    completion: (usize, Vec<complete::Item>),
    /// The text (document, revision) the completion last looked at: only a change of text opens the list, so moving
    /// the caret into a link, or Esc, leaves it closed.
    completed: (u64, u64),
    /// The macro being recorded, and the last one recorded. Per window, not saved.
    /// shortcut: mouse clicks, the find bar (replace too) and a pick from the link completion are not recorded.
    recording: Option<Vec<Step>>,
    macro_steps: Vec<Step>,
    /// The next `typed` is the answer to a paste.
    pasting: bool,
    /// Runs the lint once the typing has paused.
    lint_timer: slint::Timer,
    /// Copies of the unsaved texts, for after a crash. None in fixture runs.
    recovery: Option<Recovery>,
    /// Where each row of the problems list is in the text.
    problem_at: Vec<usize>,
    /// Where each row of "Go to heading" is: a byte of the text, or a block of the Markdown view.
    heading_at: Vec<usize>,
    /// The tree row the name dialog is about: what is renamed, or the row something new was asked on.
    renaming: String,
    /// What that dialog makes: 0 nothing (a rename), 1 a file, 2 a folder.
    creating: i32,
}

fn record(app: &mut App, step: Step) {
    if let Some(steps) = &mut app.recording {
        steps.push(step);
    }
}

/// Starts or stops recording. A recording with nothing in it keeps the macro there was.
fn toggle_recording(app: &mut App, ui: &Main) {
    match app.recording.take() {
        Some(steps) if !steps.is_empty() => app.macro_steps = steps,
        Some(_) => {}
        None => app.recording = Some(Vec::new()),
    }
    ui.set_recording(app.recording.is_some());
    ui.set_has_macro(!app.macro_steps.is_empty());
}

/// Whether the macro may play now: there is one, none is being recorded and the text is on screen. The menu greys its
/// items, but the keys come here too.
fn can_play(app: &mut App) -> bool {
    app.recording.is_none() && !app.macro_steps.is_empty() && app.tabs.active().is_some_and(|d| !d.view)
}

/// Plays the macro `times` times, or with None to the end of the file.
fn play_macro(app: &mut App, ui: &Main, times: Option<usize>) {
    if !can_play(app) {
        return;
    }
    let page = ui.get_visible_rows().max(0) as usize;
    if let Some(doc) = app.tabs.active() {
        doc.editor.play(&app.macro_steps, times, page);
        edited(app, ui);
    }
}

fn canonical(path: &Path) -> PathBuf {
    // A file that does not exist yet still needs its whole path: another window runs in another folder.
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Names a project folder for the single-instance socket: the same path always gives the same key, in every run.
/// (FNV-1a; `DefaultHasher` is not stable across builds.)
fn project_key(root: &Path) -> String {
    let hash = root
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}")
}

/// The path below `root`, with `/`, or None for a file outside it.
fn rel_path(root: &Path, path: &Path) -> Option<String> {
    canonical(path)
        .strip_prefix(root)
        .ok()
        .map(|r| r.to_string_lossy().replace('\\', "/"))
}

/// The longest file name a tab shows whole (its tab grows up to this).
const TAB_CHARS: usize = 35;

/// A long file name cut in the middle (the end, with the extension, stays), with `...` added to the `TAB_CHARS` kept.
fn shorten(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= TAB_CHARS {
        return name.to_string();
    }
    // More of the end than of the start: the extension says more than the first letters.
    let (head, tail) = (22, TAB_CHARS - 22);
    format!(
        "{}...{}",
        chars[..head].iter().collect::<String>(),
        chars[chars.len() - tail..].iter().collect::<String>()
    )
}

/// Starts a program and reaps it on a thread, so it does not stay a zombie.
fn spawn_reaped(command: &mut std::process::Command) {
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("cannot start {:?}: {e}", command.get_program()),
    }
}

/// What each tab shows: the file name, with its folder in front when another open file has the same name. Empty for an
/// untitled text. A file at the top of the project (`root`) keeps its plain name: the others' folders tell them apart.
fn tab_names(paths: &[Option<&Path>], root: Option<&Path>) -> Vec<String> {
    let names: Vec<String> = paths.iter().map(|p| p.map_or_else(String::new, file_name)).collect();
    paths
        .iter()
        .zip(&names)
        .map(|(path, name)| {
            let twice = names.iter().filter(|n| *n == name).count() > 1;
            match path.and_then(Path::parent).filter(|d| Some(*d) != root).map(file_name) {
                Some(dir) if twice && !dir.is_empty() => shorten(&format!("{dir}/{name}")),
                _ => shorten(name),
            }
        })
        .collect()
}

/// A path as people write it, with `~` for the home folder.
fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The recent files and folders the empty screen offers: the ones still there.
fn refresh_recent(ui: &Main) {
    let recent = recent_lists();
    let home = home();
    let items = |paths: Vec<PathBuf>| {
        let items: Vec<RecentItem> = paths
            .iter()
            .filter(|p| !missing(p))
            .map(|p| RecentItem {
                name: file_name(p).into(),
                dir: p.parent().map(|d| tilde(d, home.as_deref())).unwrap_or_default().into(),
                path: p.to_string_lossy().as_ref().into(),
                kind: project::file_kind(&file_name(p)),
            })
            .collect();
        model(items)
    };
    ui.set_recent_files(items(recent.files));
    ui.set_recent_folders(items(recent.folders));
}

fn recent_lists() -> Recent {
    #[cfg(debug_assertions)]
    if let Some(mode) = fixtures::mode() {
        return fixtures::recent(mode);
    }
    Recent::load()
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// A link target that is not on disk.
fn missing(path: &Path) -> bool {
    // The snapshot's project is not on disk: its file list stands in, or every link in it would look broken.
    #[cfg(debug_assertions)]
    if fixtures::mode().is_some()
        && let Ok(rel) = path.strip_prefix("/demo/garden")
    {
        return fixtures::demo(2)
            .project
            .is_some_and(|files| !files.iter().any(|f| Path::new(f).starts_with(rel)));
    }
    !path.exists()
}

/// Pushes what the editor holds into the window: the row count, the colored rows in view, the selection and the caret.
/// Runs after every edit and every change of width or scroll position. `problems` must fit the text as it is now.
fn show(ui: &Main, editor: &mut Editor, path: Option<&Path>, problems: &[Problem]) {
    ui.set_total_rows(editor.wrapped().total_rows() as i32);
    ui.set_max_cols(if ui.get_wrap() {
        0
    } else {
        editor.wrapped().max_line_chars() as i32
    });
    let first = ui.get_first_row().max(0) as usize;
    let count = ui.get_visible_rows().max(0) as usize;
    let (from, to) = (first.saturating_sub(MARGIN_ROWS), first + count + MARGIN_ROWS);
    let span = |s: RowSpan| Span {
        row: s.row as i32,
        col: s.col as i32,
        text: s.text.into(),
        role: s.role as i32,
        emoji: s.emoji,
    };
    let fences = editor.fence_rows(from, to);
    ui.set_fences(model(
        fences
            .into_iter()
            .map(|rows| SelRect {
                row: rows.start as i32,
                col: 0,
                len: rows.len() as i32,
            })
            .collect(),
    ));
    let spans = editor.spans(from, to, ui.get_ligatures());
    ui.set_spans(model(spans.into_iter().map(span).collect()));
    let show = Whitespace {
        leading: ui.get_show_leading(),
        inner: ui.get_show_inner(),
        trailing: ui.get_show_trailing(),
        newlines: ui.get_show_newlines(),
    };
    // A tab's mark comes as `→` padded to its width: the window draws that one as a line as long.
    let (tabs, marks): (Vec<_>, Vec<_>) = editor
        .marks(from, to, show)
        .into_iter()
        .partition(|m| m.text.starts_with('→'));
    ui.set_marks(model(marks.into_iter().map(span).collect()));
    ui.set_tab_marks(model(
        tabs.into_iter()
            .map(|m| SelRect {
                row: m.row as i32,
                col: m.col as i32,
                len: m.text.chars().count() as i32,
            })
            .collect(),
    ));
    let found = if ui.get_find_open() {
        editor.matches(from, to)
    } else {
        Vec::new()
    };
    // shortcut: one stat per link in view at every redraw, cache them when a profile shows it.
    let links = path.map(|p| (p, editor.local_links(from, to)));
    let wrapped = editor.wrapped();
    let sel_rects = |range| {
        wrapped
            .selection_rects(range, from, to)
            .into_iter()
            .map(|(row, col, len)| SelRect {
                row: row as i32,
                col: col as i32,
                len: len as i32,
            })
    };
    let broken: Vec<SelRect> = links
        .into_iter()
        .flat_map(|(doc, links)| {
            links
                .into_iter()
                .filter(|(_, url)| link_path(Some(doc), url).is_some_and(|p| missing(&p)))
        })
        .flat_map(|(range, _)| sel_rects(range))
        .collect();
    ui.set_broken(model(broken));
    let end = editor.buf.text().len();
    // A messy file has thousands of problems: only the ones in view are measured against the rows.
    let shown_from = wrapped.rows(from, to).next().map_or(end, |r| r.bytes.start);
    let shown_to = wrapped.rows(from, to).last().map_or(end, |r| r.bytes.end);
    // Rule 0, a missing file, has its red line already.
    let in_view = problems
        .iter()
        .filter(|p| p.rule != 0 && p.range.start <= shown_to && p.range.end >= shown_from);
    let marks = in_view.flat_map(|p| {
        // The missing last line break is nowhere to see: its mark goes under the last character.
        if p.range.is_empty() && p.range.start == end {
            let last = editor.buf.text().char_indices().next_back().map_or(0, |(i, _)| i);
            sel_rects(last..end)
        } else {
            sel_rects(p.range.clone())
        }
    });
    ui.set_lints(model(marks.collect()));
    // The text may have moved under the pointer, as for the link below.
    ui.set_lint_tip("".into());
    let brackets = editor.bracket_pair().into_iter().flatten();
    ui.set_brackets(model(brackets.flat_map(|at| sel_rects(at..at + 1)).collect()));
    ui.set_matches(model(found.into_iter().flat_map(sel_rects).collect()));
    // The text may have moved under the pointer; the next move finds the link again.
    ui.set_hovered(model(Vec::new()));
    let rects: Vec<SelRect> = editor.buf.selection().into_iter().flat_map(sel_rects).collect();
    ui.set_selection(model(rects));
    ui.set_has_selection(editor.buf.selection().is_some());
    let carets = editor.extra_carets().into_iter().map(|(row, col)| SelRect {
        row: row as i32,
        col: col as i32,
        len: 0,
    });
    ui.set_carets(model(carets.collect()));
    // Only when the preference is on: the first visual row of each line in view gets its number.
    let (numbers, digits) = if ui.get_line_numbers() {
        let rows = wrapped
            .rows(from, to)
            .filter(|r| r.first)
            .map(|r| GutterRow {
                row: r.row as i32,
                line: r.line as i32 + 1,
            })
            .collect();
        (rows, wrapped.line_count().to_string().len().max(2) as i32)
    } else {
        (Vec::new(), 2)
    };
    ui.set_gutter_rows(model(numbers));
    ui.set_gutter_digits(digits);
    let (row, col) = editor.caret();
    ui.set_caret_row(row as i32);
    ui.set_caret_col(col as i32);
}

/// Writes down the files of the project as soon as they change: a killed session would otherwise lose them.
fn keep_session(app: &mut App) {
    let Some(p) = app.project.as_ref().filter(|_| app.restore) else {
        return;
    };
    let mut now = Session::of(&app.tabs);
    now.keep(&mut app.skipped);
    if now != app.session {
        now.save(&project_key(&p.root));
        app.session = now;
    }
}

/// The tab row, the window title and the status bar.
fn refresh_chrome(app: &mut App, ui: &Main) {
    if let Some(doc) = app.tabs.active() {
        show_indent(doc, ui);
    }
    refresh_bars(app, ui);
}

/// `refresh_chrome` without the indent, for where `refresh_editor` follows and shows it.
fn refresh_bars(app: &mut App, ui: &Main) {
    // Every change to the tabs passes through here.
    keep_session(app);
    ui.set_can_reopen(app.tabs.can_reopen());
    let tr = ui.global::<Tr>();
    let docs = app.tabs.docs();
    if let Some(watcher) = &mut app.watcher {
        watcher.watch(docs);
    }
    app.disk_issues.retain(|id, _| docs.iter().any(|doc| doc.id == *id));
    let paths: Vec<Option<&Path>> = docs.iter().map(|d| d.path.as_deref()).collect();
    let home = home();
    let tabs: Vec<TabInfo> = tab_names(&paths, app.project.as_ref().map(|p| p.root.as_path()))
        .into_iter()
        .zip(docs)
        .map(|(title, d)| TabInfo {
            title: title.into(),
            path: d
                .path
                .as_deref()
                .map(|p| tilde(p, home.as_deref()))
                .unwrap_or_default()
                .into(),
            dirty: d.is_dirty(),
            pinned: d.pinned,
            kind: d
                .path
                .as_deref()
                .and_then(Path::file_name)
                .map_or(0, |n| project::file_kind(&n.to_string_lossy())),
        })
        .collect();
    // Runs on every key: an unchanged strip is not built again.
    if ui.get_tabs().iter().ne(tabs.iter().cloned()) {
        ui.set_tabs(model(tabs));
    }
    ui.set_active_tab(app.tabs.active_index() as i32);
    ui.set_has_doc(!app.tabs.is_empty());
    let markdown = app.tabs.active().is_some_and(|d| d.is_markdown());
    ui.set_can_view(markdown);
    ui.set_viewing(markdown && app.tabs.active().is_some_and(|d| d.view));
    if let Some(doc) = app.tabs.active().filter(|d| d.view) {
        let all = stats(doc.editor.buf.text());
        ui.set_status_words(i32::try_from(all.words).unwrap_or(i32::MAX));
        ui.set_status_words_shown(grouped(all.words, &ui.global::<Tr>().invoke_thousands()).into());
        ui.set_status_minutes(reading_minutes(all.words));
    }
    let mut parts = Vec::new();
    if let Some(doc) = app.tabs.active() {
        let name = if doc.title().is_empty() {
            tr.invoke_untitled().to_string()
        } else {
            doc.title()
        };
        parts.push(format!("{}{name}", if doc.is_dirty() { "● " } else { "" }));
        let (line, column) = doc.editor.line_col();
        ui.set_status_line(line as i32);
        ui.set_status_column(column as i32);
        // shortcut: no count for a selection over 1 MB (this runs on every caret move); count it off-thread if wanted.
        let buf = &doc.editor.buf;
        let selected = buf.selection().filter(|r| r.len() <= 1 << 20);
        ui.set_status_selected_words(selected.map_or(0, |r| words(&buf.text()[r]) as i32));
        ui.set_status_language(doc.editor.language().unwrap_or("").into());
        ui.set_status_encoding(doc.encoding_label().into());
        ui.set_status_line_ending(doc.line_ending_label().into());
        let (crlf, from) = doc.eol_default();
        ui.set_status_default_ending(if crlf { "CRLF" } else { "LF" }.into());
        ui.set_status_ending_from(from as i32);
        ui.set_status_ending_manual(doc.own_eol);
        ui.set_status_editable(!doc.editor.buf.read_only);
        ui.set_status_legacy(doc.legacy_encoding().is_some());
        ui.set_status_can_convert(doc.can_offer_utf8());
    } else if ui.get_show_recent() {
        refresh_recent(ui);
    }
    if let Some(p) = &app.project {
        parts.push(p.name());
    }
    parts.push("FastEdit".into());
    ui.set_window_title(parts.join(" — ").into());
}

/// The project tree, with the open file marked.
fn refresh_tree(app: &mut App, ui: &Main) {
    let active = app
        .tabs
        .docs()
        .get(app.tabs.active_index())
        .and_then(|d| d.path.clone());
    let Some(p) = &app.project else {
        ui.set_has_project(false);
        ui.set_tree(model(Vec::new()));
        return;
    };
    let active_rel = active.and_then(|path| rel_path(&p.root, &path));
    let rows: Vec<TreeItem> = p
        .rows()
        .into_iter()
        .map(|r| TreeItem {
            active: !r.is_dir && active_rel.as_deref() == Some(r.rel.as_str()),
            kind: project::file_kind(&r.name),
            name: r.name.into(),
            rel: r.rel.into(),
            depth: r.depth as i32,
            is_dir: r.is_dir,
            expanded: r.expanded,
        })
        .collect();
    ui.set_project_name(p.name().into());
    ui.set_project_path(tilde(&p.root, home().as_deref()).into());
    ui.set_has_project(true);
    ui.set_tree(model(rows));
}

/// Hands the text the indent Preferences, and shows in the status bar what Tab does with them. Called from both
/// refreshes: Save As changes the rules without an edit, and a Preference changes them without a new title.
fn show_indent(doc: &mut Doc, ui: &Main) {
    doc.editor.set_default_tab(ui.get_tab_size().max(1) as usize);
    doc.editor.buf.default_tabs = ui.get_indent_index() == 1;
    let (tabs, width) = doc.editor.buf.shown_indent();
    ui.set_status_tabs(tabs);
    ui.set_status_indent(width as i32);
    ui.set_status_indent_manual(doc.indent_is_manual());
    let default = doc.indent_default();
    ui.set_status_default_tabs(default.tabs);
    ui.set_status_tabs_from(default.tabs_from as i32);
    ui.set_status_default_width(default.width as i32);
    ui.set_status_width_from(default.width_from as i32);
    // The default is always on offer, or a pick could not be taken back.
    let mut widths = vec![2, 4, 8, default.width as i32];
    widths.sort_unstable();
    widths.dedup();
    if ui.get_status_widths().iter().ne(widths.iter().copied()) {
        ui.set_status_widths(model(widths));
    }
}

/// The rows, selection and caret of the open text (or nothing when none is open).
fn refresh_editor(app: &mut App, ui: &Main) {
    let cols = app.cols.max(1);
    match app.tabs.active() {
        Some(doc) => {
            show_indent(doc, ui);
            doc.editor.set_cols(cols);
            let on = ui.get_markdown_lint() && doc.is_markdown();
            if !on {
                (doc.problems, doc.linted) = (Vec::new(), None);
            }
            let current = on && doc.linted == Some(doc.lint_key());
            if on && !current {
                // Never on the key itself; started again by each one, so it waits for a pause.
                let weak = ui.as_weak();
                app.lint_timer.start(slint::TimerMode::SingleShot, LINT_DELAY, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_lint_due();
                    }
                });
            }
            let found: &[Problem] = if current { &doc.problems } else { &[] };
            show(ui, &mut doc.editor, doc.path.as_deref(), found);
            // The count stays while the new one is on its way; the message of the caret's line does not.
            ui.set_lint_count(doc.problems.len() as i32);
            let line = doc.editor.buf.line_range(doc.editor.buf.cursor());
            let here = found
                .iter()
                .find(|p| line.contains(&p.range.start) || p.range.start == line.start);
            let message = here.map(|p| lint_text(ui, p));
            ui.set_lint_message(message.unwrap_or_default().into());
        }
        None => {
            ui.set_lints(model(Vec::new()));
            ui.set_lint_count(0);
            ui.set_lint_message("".into());
            ui.set_spans(model(Vec::new()));
            ui.set_fences(model(Vec::new()));
            ui.set_brackets(model(Vec::new()));
            ui.set_lint_tip("".into());
            ui.set_broken(model(Vec::new()));
            ui.set_matches(model(Vec::new()));
            ui.set_selection(model(Vec::new()));
            ui.set_carets(model(Vec::new()));
            ui.set_has_selection(false);
            ui.set_total_rows(1);
            ui.set_caret_row(0);
            ui.set_caret_col(0);
        }
    }
}

fn lint_text(ui: &Main, p: &Problem) -> String {
    let message = ui.global::<Tr>().invoke_lint(p.rule.into());
    match p.rule {
        0 => message.to_string(),
        rule => format!("MD{rule:03} {message}"),
    }
}

/// Shows what the lint says about the mark at a visual row and column, or hides it.
fn hover_lint(ui: &Main, doc: &Doc, row: usize, col: usize) {
    let wrapped = doc.editor.wrapped();
    let current = doc.linted == Some(doc.lint_key()) && row < wrapped.total_rows();
    // A messy file has thousands of problems and the pointer moves often: only this row's are measured.
    let bytes = wrapped.rows(row, row + 1).next().map_or(0..0, |r| r.bytes);
    let near = |p: &&Problem| current && p.range.start <= bytes.end && p.range.end >= bytes.start;
    let found = doc.problems.iter().filter(near).find_map(|p| {
        // An empty problem (a blank line) is marked one column wide, as it is drawn.
        let rects = if p.range.is_empty() {
            let (r, c) = wrapped.locate(p.range.start);
            vec![(r, c, 1)]
        } else {
            wrapped.selection_rects(p.range.clone(), row, row + 1)
        };
        rects
            .into_iter()
            .find(|&(r, c, len)| r == row && (c..c + len.max(1)).contains(&col))
            .map(|(_, c, _)| (p, c))
    });
    if let Some((p, c)) = found {
        ui.set_lint_tip_row(row as i32);
        ui.set_lint_tip_col(c as i32);
        ui.set_lint_tip(lint_text(ui, p).into());
    } else {
        ui.set_lint_tip("".into());
    }
}

const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// A WebP as width, height and RGBA bytes (the first frame of an animated one).
fn decode_webp(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    // A few bytes can claim 16383x16383, over a gigabyte once decoded and copied.
    if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
        return None;
    }
    let mut buf = vec![0; decoder.output_buffer_size()?];
    decoder.read_image(&mut buf).ok()?;
    if decoder.has_alpha() {
        return Some((w, h, buf));
    }
    let rgba = buf
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    Some((w, h, rgba))
}

fn load_image(path: &Path) -> Option<slint::Image> {
    // A pipe or a device could block the window forever.
    if !path.is_file() {
        return None;
    }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("webp")) {
        let (w, h, rgba) = decode_webp(&std::fs::read(path).ok()?)?;
        let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        return Some(slint::Image::from_rgba8(pixels));
    }
    slint::Image::load_from_path(path).ok()
}

/// A link target as a file name: Markdown writes a space as `%20`.
fn decoded(url: &str) -> std::borrow::Cow<'_, str> {
    percent_encoding::percent_decode_str(url).decode_utf8_lossy()
}

/// Where a local image of a file in `dir` is; None for a remote one.
fn image_path(dir: Option<&Path>, url: &str) -> Option<PathBuf> {
    dir.filter(|_| !url.contains("://")).map(|d| d.join(&*decoded(url)))
}

/// One block of the Markdown view. `dir` is the folder of the file, where its relative images are.
/// The `Syntax` colors of ui/editor.slint as (light, dark), by `Role`: `StyledText` takes its colors in the text, so
/// Rust needs them too (a test keeps the two in step). "" is the block's own color.
const SYNTAX: [(&str, &str); 12] = [
    ("", ""),
    ("#57606a", "#a1a9b3"),
    ("#0550ae", "#79c0ff"),
    ("#0a3069", "#a5d6ff"),
    ("#0a3069", "#a5d6ff"),
    ("#116329", "#7ee787"),
    ("#0550ae", "#79c0ff"),
    ("#0550ae", "#569cd6"),
    ("#8250df", "#d2a8ff"),
    ("#953800", "#ffa657"),
    ("", ""),
    ("", ""),
];

/// A code block colored by its language, for the light and the dark theme, so a change of theme needs no rebuild.
fn code_text(lang: &str, code: &str) -> (slint::StyledText, slint::StyledText) {
    let tokens = highlight::code(lang, code).unwrap_or_default();
    let styled = |pick: fn((&'static str, &'static str)) -> &'static str| {
        let color = |role: Role| Some(pick(SYNTAX[role as usize])).filter(|c| !c.is_empty());
        slint::StyledText::from_markdown(&markdown::code_markup(code, &tokens, color))
            .unwrap_or_else(|_| slint::StyledText::from_plain_text(code))
    };
    (styled(|c| c.0), styled(|c| c.1))
}

fn view_block(b: markdown::Block, dir: Option<&Path>) -> ViewBlock {
    use markdown::Kind;
    let styled =
        |s: &str| slint::StyledText::from_markdown(s).unwrap_or_else(|_| slint::StyledText::from_plain_text(s));
    let (kind, level) = match b.kind {
        Kind::Text => (0, 0),
        Kind::Heading(level) => (1, level),
        Kind::Code => (2, 0),
        Kind::Rule => (3, 0),
        Kind::Image => (4, 0),
        Kind::Raw => (5, 0),
        Kind::List => (6, 0),
        Kind::Table => (7, 0),
        // A paragraph; level 1 gives it the box's color.
        Kind::Alert => (0, 1),
        Kind::PageBreak => (8, 0),
    };
    let (text, dark) = match b.kind {
        Kind::Text | Kind::Alert => (styled(&markdown::join_soft_breaks(&b.text)), styled("")),
        Kind::Code => code_text(&b.lang, &b.text),
        _ => (styled(""), styled("")),
    };
    // StyledText has no headings and no font weight, only bold: a heading with a link or code is drawn bold by it.
    let rich = matches!(b.kind, Kind::Heading(_))
        .then(|| markdown::rich_heading(&b.text))
        .flatten()
        .and_then(|source| slint::StyledText::from_markdown(&source).ok());
    // Any other heading is a plain `Text` in a bigger size, with a leading emoji split off to be drawn in the emoji
    // font. Its inline markup is dropped, and so is the one font per block of StyledText.
    let heading_text = if matches!(b.kind, Kind::Heading(_)) {
        markdown::plain(&b.text)
    } else {
        String::new()
    };
    // Split, a centered heading would leave its emoji behind at the left.
    let (lead, heading) = if b.halign == 0 {
        split_emoji(&heading_text)
    } else {
        ("", heading_text.as_str())
    };
    let is_rich = rich.is_some();
    let text = rich.unwrap_or(text);
    // No network: a remote image, or one that does not load, shows its alt text.
    let image = (b.kind == Kind::Image)
        .then(|| image_path(dir, &b.url))
        .flatten()
        .and_then(|p| load_image(&p))
        .unwrap_or_default();
    // Each column's share of the table follows its longest cell, within limits so none is crushed.
    let columns = b.align.len();
    let longest: Vec<f32> = (0..columns)
        .map(|c| {
            let chars = b.rows.iter().filter_map(|r| r.get(c)).map(|s| s.chars().count()).max();
            chars.unwrap_or(0).clamp(12, 30) as f32
        })
        .collect();
    let sum: f32 = longest.iter().sum();
    let mut rows: Vec<TableRow> = b
        .rows
        .iter()
        .enumerate()
        .map(|(r, row)| TableRow {
            cells: model(
                (0..columns)
                    .map(|c| {
                        let src = row.get(c).map_or("", String::as_str);
                        let bold = r == 0 && !src.is_empty();
                        TableCell {
                            text: if bold {
                                styled(&format!("**{src}**"))
                            } else {
                                styled(src)
                            },
                            align: b.align[c] as i32,
                            width: longest[c] / sum,
                        }
                    })
                    .collect(),
            ),
            ..Default::default()
        })
        .collect();
    if b.kind == Kind::List {
        rows = markdown::list_items(&b.text)
            .into_iter()
            .map(|item| TableRow {
                cells: model(vec![TableCell {
                    text: styled(&item.text),
                    ..Default::default()
                }]),
                marker: item.marker.into(),
                level: item.level as i32,
            })
            .collect();
    }
    ViewBlock {
        kind,
        // An image's level is its asked-for width.
        level: if b.kind == Kind::Image {
            i32::from(b.width)
        } else {
            i32::from(level)
        },
        joins: b.joins,
        text,
        dark,
        rows: model(rows),
        lead: lead.into(),
        alert: i32::from(b.alert),
        rich: is_rich,
        halign: i32::from(b.halign),
        link: b.link.into(),
        // A code block's is what its Copy button takes.
        plain: if matches!(b.kind, Kind::Text | Kind::Alert | Kind::List) {
            "".into()
        } else if matches!(b.kind, Kind::Heading(_)) {
            heading.into()
        } else {
            b.text.into()
        },
        image,
        depth: i32::from(b.depth),
    }
}

/// The blocks of the open text for the Markdown view; nothing when it is not showing, so it costs no memory then.
fn refresh_view(app: &mut App, ui: &Main) {
    let blocks = match app.tabs.active() {
        Some(doc) if doc.view && doc.is_markdown() => {
            let dir = doc.path.as_deref().and_then(Path::parent);
            markdown::blocks(doc.editor.buf.text())
                .into_iter()
                .map(|b| view_block(b, dir))
                .collect()
        }
        _ => Vec::new(),
    };
    ui.set_view_blocks(model(blocks));
}

fn toggle_view(app: &mut App, ui: &Main) {
    remember_scroll(app, ui);
    let Some(doc) = app.tabs.active().filter(|d| d.is_markdown()) else {
        return;
    };
    let was_viewing = doc.view;
    // Roughly the same place on the other side: the share scrolled, not an exact line.
    let fraction = if was_viewing {
        ui.get_preview_scroll_fraction()
    } else {
        ui.get_scroll_fraction()
    };
    doc.view = !doc.view;
    ui.set_find_open(false);
    refresh_chrome(app, ui);
    refresh_view(app, ui);
    // The components re-apply it while their height settles (the new blocks have none until the next layout).
    if was_viewing {
        ui.invoke_scroll_to_fraction(fraction);
    } else {
        ui.invoke_preview_scroll_to_fraction(fraction);
    }
    // Goes to the view or back to the text, whichever is showing.
    ui.invoke_focus_editor();
}

/// Scrolls the view to the heading or footnote named `name`, once it is laid out.
fn reveal_anchor(app: &mut App, ui: &Main, name: &str) {
    let Some(doc) = app.tabs.active().filter(|d| d.view && d.is_markdown()) else {
        return;
    };
    let name = decoded(name).to_lowercase();
    let blocks = markdown::blocks(doc.editor.buf.text());
    let Some(index) = blocks
        .iter()
        .position(|b| !name.is_empty() && b.anchor.to_lowercase() == name)
    else {
        return;
    };
    let weak = ui.as_weak();
    // After `restore_scroll`'s own timer, when the view has just been built.
    slint::Timer::single_shot(Duration::from_millis(60), move || {
        if let Some(ui) = weak.upgrade() {
            ui.invoke_preview_reveal(index as i32);
        }
    });
}

/// The file a link in the text at `base` names; None for a place in that same text.
fn link_path(base: Option<&Path>, url: &str) -> Option<PathBuf> {
    let target = url.split(['#', '?']).next().filter(|t| !t.is_empty())?;
    let target = &*decoded(target);
    Some(
        base.and_then(Path::parent)
            .map_or_else(|| PathBuf::from(target), |d| d.join(target)),
    )
}

/// A link in the view or a Ctrl+clicked one: a web address goes to the desktop's browser, a path opens as a tab (in the
/// view when this one is being viewed and the target is Markdown). A folder opens as a project.
fn open_link(app: &mut App, ui: &Main, weak: &slint::Weak<Main>, url: &str) {
    if ["http://", "https://", "mailto:"].iter().any(|p| url.starts_with(p)) {
        spawn_reaped(std::process::Command::new("xdg-open").arg(url));
        return;
    }
    let viewing = app.tabs.active().is_some_and(|d| d.view);
    let base = app.tabs.active().and_then(|d| d.path.clone());
    let fragment = url.split_once('#').map_or("", |(_, f)| f);
    let Some(path) = link_path(base.as_deref(), url) else {
        return reveal_anchor(app, ui, fragment);
    };
    if path.is_dir() {
        return open_folder(app, ui, weak, &path);
    }
    if !path.is_file() {
        let name: SharedString = file_name(&path).into();
        notice(ui, ui.global::<Tr>().invoke_not_found(name));
        return;
    }
    open_path(app, ui, &path);
    if viewing && let Some(doc) = app.tabs.active().filter(|d| d.is_markdown()) {
        doc.view = true;
        refresh_chrome(app, ui);
        refresh_view(app, ui);
        ui.invoke_focus_editor();
        reveal_anchor(app, ui, fragment);
    }
}

fn refresh(app: &mut App, ui: &Main) {
    refresh_bars(app, ui);
    refresh_tree(app, ui);
    refresh_editor(app, ui);
    refresh_view(app, ui);
}

/// After the person changed the text or moved the caret: show it, and scroll to the caret.
fn edited(app: &mut App, ui: &Main) {
    refresh_bars(app, ui);
    refresh_editor(app, ui);
    refresh_completion(app, ui);
    ui.invoke_reveal();
    if ui.get_auto_reload()
        && let Some(doc) = app.tabs.active().filter(|doc| !doc.is_dirty())
        && matches!(app.disk_issues.get(&doc.id), Some((DiskIssue::Changed(_), _)))
    {
        let id = doc.id;
        app.disk_issues.remove(&id);
        probe_disk(app, ui, id, false);
    }
    update_disk_notice(app, ui);
}

fn text_state(app: &mut App) -> (u64, u64) {
    app.tabs.active().map_or((0, 0), |d| (d.id, d.editor.buf.revision()))
}

/// Names in `dir`, with whether each is a folder.
fn list_dir(dir: &Path) -> Vec<(String, bool)> {
    // The snapshot's project is not on disk: its file list stands in.
    #[cfg(debug_assertions)]
    if fixtures::mode().is_some()
        && let Ok(rel) = dir.strip_prefix("/demo/garden")
    {
        let mut found: Vec<(String, bool)> = fixtures::demo(2)
            .project
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let rest = Path::new(&f).strip_prefix(rel).ok()?;
                let mut parts = rest.components();
                let name = parts.next()?.as_os_str().to_string_lossy().into_owned();
                Some((name, parts.next().is_some()))
            })
            .collect();
        found.sort();
        found.dedup();
        return found;
    }
    // shortcut: the whole folder is read at each key, cache it if a huge one makes typing a link slow.
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        // As in the project scan: a name that is not UTF-8 would be written wrong.
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path().is_dir())))
        .collect()
}

/// Opens, refills or closes the list of link targets, after the text or the caret changed.
fn refresh_completion(app: &mut App, ui: &Main) {
    let state = text_state(app);
    let changed = state != app.completed;
    app.completed = state;
    let no_heading = ui.global::<Tr>().invoke_no_heading();
    let found = app.tabs.active().filter(|_| changed).and_then(|d| {
        let range = d.editor.link_partial()?;
        let dir = d.path.as_deref()?.parent()?;
        // shortcut: headings come from disk, not from another tab's unsaved text, when someone misses that.
        let items = complete::suggest(
            &d.editor.buf.text()[range.clone()],
            &no_heading,
            |rel| list_dir(&dir.join(rel)),
            |rel| read_text(&dir.join(rel)),
        );
        Some((range.start, items))
    });
    show_completion(app, ui, found.unwrap_or_default());
}

fn show_completion(app: &mut App, ui: &Main, completion: (usize, Vec<complete::Item>)) {
    let labels: Vec<SharedString> = completion.1.iter().map(|i| i.label.as_str().into()).collect();
    // `../` is listed first, but Enter should not go up unless asked.
    let first = usize::from(labels.len() > 1 && labels[0] == "../");
    // 0 a heading, 1 a folder, 2 and up a file (2 + its icon). A `#` in a file's name is encoded, so only a heading's
    // insert starts with one.
    let kinds = completion.1.iter().map(|i| {
        if i.label == "../" || i.insert.ends_with('/') {
            1
        } else if i.insert.is_empty() || i.insert.starts_with('#') {
            0
        } else {
            2 + project::file_kind(&i.label)
        }
    });
    ui.set_completion_kinds(model(kinds.collect::<Vec<i32>>()));
    app.completion = completion;
    ui.set_completion_index(first as i32);
    ui.set_completions(model(labels));
}

fn pick_completion(app: &mut App, ui: &Main, index: usize) {
    let (start, items) = std::mem::take(&mut app.completion);
    let Some(item) = items.into_iter().nth(index) else {
        return;
    };
    let Some(doc) = app.tabs.active() else { return };
    let from = start + item.from;
    let end = doc.editor.buf.cursor();
    if from < end || !item.insert.is_empty() {
        doc.editor.replace_range(from..end, &item.insert);
    }
    if item.closes {
        // As if already looked at, so `edited` does not open it again.
        app.completed = text_state(app);
        show_completion(app, ui, Default::default());
    }
    edited(app, ui);
}

/// Keeps where the open tab is scrolled to, before another one takes the screen.
fn remember_scroll(app: &mut App, ui: &Main) {
    let y = ui.get_scroll();
    if let Some(doc) = app.tabs.active() {
        doc.scroll = y;
        if doc.view {
            doc.preview_scroll = ui.get_preview_scroll();
        }
    }
}

fn restore_scroll(app: &mut App, ui: &Main) {
    if let Some(doc) = app.tabs.active() {
        ui.invoke_scroll_to(doc.scroll);
        if doc.view {
            ui.invoke_preview_scroll_to(doc.preview_scroll);
            // Again once laid out: just-built blocks have no height yet, so the first call clamps to the top.
            let (weak, y) = (ui.as_weak(), doc.preview_scroll);
            slint::Timer::single_shot(Duration::from_millis(30), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_preview_scroll_to(y);
                }
            });
        }
    }
}

/// Shows the tab that was just chosen, scrolled where it was left.
fn arrive(app: &mut App, ui: &Main) {
    refresh(app, ui);
    app.completed = text_state(app);
    show_completion(app, ui, Default::default());
    // The find bar belongs to the text it was opened on.
    ui.set_find_open(false);
    // An offer belongs to the tab it was made on.
    if ui.get_notice_doc() != 0 {
        notice(ui, "".into());
    }
    // Said each time the tab is shown: at start-up a later file would otherwise clear it unseen.
    if let Some(doc) = app.tabs.active() {
        let tr = ui.global::<Tr>();
        // A recovered tab has these warnings and no file name.
        let name = match doc.title() {
            title if title.is_empty() => tr.invoke_untitled(),
            title => title.into(),
        };
        if let Some(cut) = doc.partial {
            // The size it was cut to, whatever the preference says by now.
            warn(ui, tr.invoke_opened_end(name, (cut >> 20) as i32));
        } else if doc.editor.buf.read_only {
            warn(ui, tr.invoke_opened_read_only(name));
        } else if doc.lone_cr {
            warn(ui, tr.invoke_lone_cr(name));
        } else if doc.part_utf8 {
            warn(ui, tr.invoke_part_utf8(name));
        } else if doc.suggest_utf8()
            && let Some(encoding) = doc.legacy_encoding()
        {
            offer_utf8(ui, doc.id, tr.invoke_opened_legacy(name, encoding.into()));
        } else if doc.mixed_eol {
            warn(ui, tr.invoke_mixed_eol(name));
        }
    }
    // The keyboard follows what is on screen (the text or the Markdown view), or it would stay with the hidden one.
    // Not from under a dialog: a file can arrive from another start while one is open.
    if !ui.get_overlay_open() {
        ui.invoke_focus_editor();
    }
    restore_scroll(app, ui);
    update_disk_notice(app, ui);
}

fn activate(app: &mut App, ui: &Main, index: usize) {
    remember_scroll(app, ui);
    app.tabs.activate(index);
    arrive(app, ui);
}

/// A failure.
fn notice(ui: &Main, text: SharedString) {
    toned(ui, 0, text);
}

/// Something to know before going on; nothing failed.
fn warn(ui: &Main, text: SharedString) {
    toned(ui, 1, text);
}

fn warn_too_many(ui: &Main) {
    let tr = ui.global::<Tr>();
    let max = grouped(project::MAX_FILES, &tr.invoke_thousands());
    warn(ui, tr.invoke_too_many_files(max.into()));
}

/// `n` with `separator` between each three digits.
fn grouped(n: usize, separator: &str) -> String {
    if n < 1000 {
        return n.to_string();
    }
    format!("{}{separator}{:03}", grouped(n / 1000, separator), n % 1000)
}

/// A notice in the tone of `notice-tone`.
fn toned(ui: &Main, tone: i32, text: SharedString) {
    ui.set_notice_doc(0);
    ui.set_notice_tone(tone);
    ui.set_notice(text);
}

/// A notice with a button that converts the document `id` to UTF-8.
fn offer_utf8(ui: &Main, id: u64, text: SharedString) {
    notice(ui, text);
    ui.set_notice_doc(i32::try_from(id).unwrap_or(0));
}

fn convert_utf8(app: &mut App, ui: &Main, id: u64) {
    if let Some(doc) = app.tabs.index_of(id).and_then(|i| app.tabs.doc_mut(i)) {
        doc.convert_to_utf8();
    }
    notice(ui, "".into());
    refresh_chrome(app, ui);
}

/// A pick from the status bar's encoding or line ending menu.
fn set_format(app: &mut App, ui: &Main, format: &str) {
    let Some(doc) = app.tabs.active() else { return };
    match format {
        "lf" | "crlf" => doc.set_crlf(format == "crlf"),
        "bom" | "nobom" => doc.set_bom(format == "bom"),
        "utf8" if doc.can_offer_utf8() => {
            let id = doc.id;
            return convert_utf8(app, ui, id);
        }
        "spaces" | "tabs" => {
            doc.set_indent_by_hand(Some(format == "tabs"), None);
            refresh_editor(app, ui);
        }
        // A new tab width moves the text, so it is drawn again.
        _ => match format.parse() {
            Ok(width) => {
                doc.set_indent_by_hand(None, Some(width));
                refresh_editor(app, ui);
            }
            Err(_) => return,
        },
    }
    refresh_chrome(app, ui);
}

fn report_open_error(app: &mut App, ui: &Main, path: &Path, error: OpenError) {
    let tr = ui.global::<Tr>();
    let name: SharedString = file_name(path).into();
    let mb = (app.tabs.limit() >> 20) as i32;
    notice(
        ui,
        match error {
            OpenError::NotText => tr.invoke_not_text(name),
            // A question already on screen keeps its answer.
            OpenError::TooBig if ui.get_confirm_kind() == 0 => return offer_tail(app, ui, path, name, mb),
            OpenError::TooBig => tr.invoke_too_big(name, mb),
            OpenError::Io(why) => tr.invoke_open_failed(name, why.into()),
        },
    );
}

/// Before a question is asked: Preferences, About, Rename and Repeat are drawn above it and would hide it, and quick
/// open has the keyboard. A new overlay belongs here too.
fn close_overlays(ui: &Main) {
    ui.set_settings_open(false);
    ui.set_about_open(false);
    ui.set_rename_open(false);
    ui.set_repeat_open(false);
    ui.set_goto_open(false);
    ui.set_stats_open(false);
    ui.set_quick_open(false);
}

/// Asks about the images before an HTML export of the open text.
fn ask_export(app: &mut App, ui: &Main) {
    let Some(id) = app.tabs.active().map(|d| d.id) else {
        return;
    };
    close_overlays(ui);
    let tr = ui.global::<Tr>();
    app.pending = Pending::Export(id);
    ui.set_confirm_title(tr.invoke_export_title());
    ui.set_confirm_body(tr.invoke_export_question());
    ui.set_confirm_discard("".into());
    ui.set_confirm_save(tr.invoke_keep_links());
    ui.set_confirm_kind(5);
}

/// The save dialog for the page of the document `id`; `embed` puts its local images inside.
fn export_to(app: &mut App, weak: &slint::Weak<Main>, id: u64, embed: bool) {
    let fallback = start_dir(app);
    let Some(doc) = app.tabs.index_of(id).and_then(|i| app.tabs.docs().get(i)) else {
        return;
    };
    let dir = doc.path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
    let stem = doc.path.as_deref().and_then(Path::file_stem);
    let stem = stem.map(|s| s.to_string_lossy().into_owned());
    let stem = stem.unwrap_or_else(|| doc.save_name().trim_end_matches(".md").to_string());
    pick_export_path(weak.clone(), dir.or(fallback), id, stem, embed);
}

/// Asks whether to open the end of a file that is too big.
fn offer_tail(app: &mut App, ui: &Main, path: &Path, name: SharedString, mb: i32) {
    close_overlays(ui);
    let tr = ui.global::<Tr>();
    app.pending = Pending::OpenTail(path.to_path_buf());
    ui.set_confirm_title(tr.invoke_too_big_title(name, mb));
    ui.set_confirm_body(tr.invoke_open_end_question(mb));
    ui.set_confirm_discard("".into());
    ui.set_confirm_save(tr.invoke_open_end(mb));
    ui.set_confirm_kind(3);
}

fn open_path(app: &mut App, ui: &Main, path: &Path) {
    show_opened(app, ui, path, Tabs::open);
}

/// For a path named on the command line: a file that does not exist yet opens empty.
fn open_named(app: &mut App, ui: &Main, path: &Path) {
    show_opened(app, ui, path, Tabs::open_or_new);
}

fn show_opened(app: &mut App, ui: &Main, path: &Path, open: fn(&mut Tabs, &Path, usize) -> Result<bool, OpenError>) {
    remember_scroll(app, ui);
    let cols = app.cols.max(1);
    match open(&mut app.tabs, path, cols) {
        Ok(_) => {
            ui.set_notice("".into());
            if app.keep_recent {
                Recent::add(&canonical(path), false);
            }
            if let Some(p) = &mut app.project
                && let Some(rel) = rel_path(&p.root, path)
            {
                p.reveal(&rel);
            }
            arrive(app, ui);
        }
        Err(e) => report_open_error(app, ui, path, e),
    }
}

fn close_tab_now(app: &mut App, ui: &Main, index: usize) {
    remember_scroll(app, ui);
    app.tabs.dismiss(index);
    arrive(app, ui);
}

/// Where a file dialog starts: the project, else the folder of the open file, else the home folder.
fn start_dir(app: &mut App) -> Option<PathBuf> {
    app.project
        .as_ref()
        .map(|p| p.root.clone())
        .or_else(|| {
            let i = app.tabs.active_index();
            app.tabs.docs().get(i)?.path.as_deref()?.parent().map(Path::to_path_buf)
        })
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
}

fn dialog_dir(dir: Option<PathBuf>) -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new();
    match dir {
        Some(dir) => dialog.set_directory(dir),
        None => dialog,
    }
}

// The file dialogs block until they are answered, so each runs on its own thread and the answer comes back as an Event.
fn pick_file(weak: slint::Weak<Main>, dir: Option<PathBuf>) {
    std::thread::spawn(move || {
        if let Some(path) = dialog_dir(dir).pick_file() {
            post(&weak, Event::PickedFile(path));
        }
    });
}

fn pick_folder(weak: slint::Weak<Main>, dir: Option<PathBuf>) {
    std::thread::spawn(move || {
        if let Some(path) = dialog_dir(dir).pick_folder() {
            post(&weak, Event::PickedFolder(path));
        }
    });
}

fn pick_save_path(weak: slint::Weak<Main>, dir: Option<PathBuf>, doc: u64, name: String, close_after: bool) {
    std::thread::spawn(move || {
        let dialog = dialog_dir(dir).set_file_name(if name.is_empty() { "untitled.md" } else { &name });
        if let Some(path) = dialog.save_file() {
            post(&weak, Event::SaveAs { doc, path, close_after });
        }
    });
}

fn pick_export_path(weak: slint::Weak<Main>, dir: Option<PathBuf>, doc: u64, stem: String, embed: bool) {
    std::thread::spawn(move || {
        let dialog = dialog_dir(dir)
            .set_file_name(format!("{}.html", if stem.is_empty() { "untitled" } else { &stem }))
            .add_filter("HTML", &["html", "htm"]);
        if let Some(path) = dialog.save_file() {
            post(&weak, Event::Export { doc, path, embed });
        }
    });
}

/// The stylesheet of an exported page: the code colors of `SYNTAX` for light and dark, so the page follows the
/// reader's system as the window does.
/// `width`: the preference in characters, when the width is limited; the same measure as the Markdown view's.
fn export_css(width: Option<i32>) -> String {
    let colors = |pick: fn((&'static str, &'static str)) -> &'static str| {
        SYNTAX
            .iter()
            .enumerate()
            .filter(|(_, c)| !pick(**c).is_empty())
            .map(|(role, c)| format!(".t{role}{{color:{}}}\n", pick(*c)))
            .collect::<String>()
    };
    format!(
        "{}{}{}@media (prefers-color-scheme: dark){{\n{}{}}}\n",
        include_str!("export.css"),
        width.map_or_else(String::new, |chars| format!(
            "body{{max-width:{}em;margin:0 auto}}\n",
            f64::from(chars) / 2.0
        )),
        colors(|c| c.0),
        include_str!("export-dark.css"),
        colors(|c| c.1),
    )
}

/// An image file as a `data:` URL; None for what is not a regular file, is too big to be worth embedding, or has an
/// extension a browser would not show.
fn embedded_image(path: &Path) -> Option<String> {
    use base64::Engine;
    const MAX: u64 = 20 << 20;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    };
    // A pipe or a device could block the window forever.
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= MAX)?;
    let bytes = std::fs::read(path).ok().filter(|b| b.len() as u64 == meta.len())?;
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// Writes an exported page through a temporary file, so a failed write leaves the old page whole. Not
/// `files::write_atomic`, which is for the app's private files and makes the folder 0700.
/// shortcut: a replaced page keeps its permissions, not its owner, ACL or hard links; a symlink is followed.
fn write_page(path: &Path, page: &str) -> std::io::Result<()> {
    use std::io::Write;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = target.with_file_name(format!(
        ".fastedit-export-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Renaming over a protected page would ignore its protection. Asked of the system, as `Doc::write` does.
    use std::os::unix::fs::OpenOptionsExt;
    if let Err(e) = std::fs::OpenOptions::new()
        .write(true)
        // A pipe would wait for a reader for ever.
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(&target)
        && e.kind() == std::io::ErrorKind::PermissionDenied
    {
        return Err(e);
    }
    let mut file = match std::fs::File::create_new(&tmp) {
        Ok(file) => file,
        // A folder that takes no new files may still let this one be written. Any other failure (a full disk) must
        // not: writing in place empties the old page first.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return std::fs::write(&target, page),
        Err(e) => return Err(e),
    };
    let old = std::fs::metadata(&target).ok();
    old.map_or(Ok(()), |m| file.set_permissions(m.permissions()))
        .and_then(|()| file.write_all(page.as_bytes()))
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, &target))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

enum Saved {
    Yes,
    /// An untitled text: a name is needed first.
    NeedsName,
    No,
}

/// A saved file below the project shows in the tree and in Ctrl+E at once.
fn list_in_project(app: &mut App, ui: &Main, path: &Path) {
    if let Some(p) = &mut app.project
        && let Some(rel) = rel_path(&p.root, path)
    {
        p.add_file(&rel);
        p.reveal(&rel);
        refresh_tree(app, ui);
    }
}

/// Tells every tab what Preferences say now; call it before anything that saves.
fn set_lint(app: &mut App, ui: &Main) {
    let on = ui.get_markdown_lint();
    for i in 0..app.tabs.docs().len() {
        if let Some(doc) = app.tabs.doc_mut(i) {
            doc.lint = on;
        }
    }
}

/// Saves the document `id`. Says why in the notice when it cannot.
fn save_doc(app: &mut App, ui: &Main, id: u64) -> Saved {
    set_lint(app, ui);
    let Some(index) = app.tabs.index_of(id) else {
        return Saved::No;
    };
    let Some(doc) = app.tabs.doc_mut(index) else {
        return Saved::No;
    };
    let name: SharedString = doc.title().into();
    let before = doc.editor.buf.revision();
    let result = doc.save();
    let (path, offer) = (doc.path.clone(), doc.can_offer_utf8().then_some(id));
    // `.editorconfig` may have the save change the text, even one that then fails.
    if doc.editor.buf.revision() != before {
        refresh(app, ui);
    }
    match result {
        Ok(()) => {
            // A first save may have created the file (`fastedit new.md`).
            if let Some(path) = path {
                list_in_project(app, ui, &path);
            }
            ui.set_notice("".into());
            app.disk_issues.remove(&id);
            update_disk_notice(app, ui);
            Saved::Yes
        }
        Err(SaveError::NoPath) => Saved::NeedsName,
        Err(e) => {
            report_save_error(ui, offer, name, e);
            Saved::No
        }
    }
}

/// `offer`: the document, when converting it to UTF-8 may be offered.
fn report_save_error(ui: &Main, offer: Option<u64>, name: SharedString, error: SaveError) {
    let tr = ui.global::<Tr>();
    let text = match error {
        SaveError::Changed => tr.invoke_changed_on_disk(name),
        SaveError::ReadOnly => tr.invoke_read_only(name),
        SaveError::Io(why) => tr.invoke_save_failed(name, why.into()),
        SaveError::Kept(why, copy) => tr.invoke_save_failed_copy(name, why.into(), copy.display().to_string().into()),
        SaveError::NoPath => tr.invoke_save_first(name),
        // Converting is the way out, so it is offered even when the first offer was dismissed.
        SaveError::Unencodable(c) => {
            let text = tr.invoke_unencodable(name, c.to_string().into());
            if let Some(id) = offer {
                return offer_utf8(ui, id, text);
            }
            text
        }
    };
    notice(ui, text);
}

/// Ctrl+S (or Ctrl+Shift+S with `as_new`).
fn save_active(app: &mut App, ui: &Main, weak: &slint::Weak<Main>, as_new: bool) {
    let Some(doc) = app.tabs.active() else { return };
    let (id, name) = (doc.id, doc.save_name());
    if as_new || doc.path.is_none() {
        let dir = start_dir(app);
        return pick_save_path(weak.clone(), dir, id, name, false);
    }
    if let Saved::NeedsName = save_doc(app, ui, id) {
        let dir = start_dir(app);
        pick_save_path(weak.clone(), dir, id, name, false);
    }
    refresh_chrome(app, ui);
}

/// Asks before a tab with unsaved changes closes.
fn request_close(app: &mut App, ui: &Main, index: usize) {
    let tr = ui.global::<Tr>();
    let Some(doc) = app.tabs.docs().get(index) else { return };
    // Pinned tabs are kept from closing by mistake; closing the window does not come through here.
    if doc.pinned {
        return;
    }
    if !doc.is_dirty() {
        return close_tab_now(app, ui, index);
    }
    app.pending = Pending::CloseTab(doc.id);
    let name = if doc.title().is_empty() {
        tr.invoke_untitled()
    } else {
        doc.title().into()
    };
    ui.set_confirm_title(tr.invoke_unsaved(name));
    ui.set_confirm_body(tr.invoke_lost_if_closed());
    ui.set_confirm_discard(tr.invoke_dont_save());
    ui.set_confirm_save(tr.invoke_save());
    ui.set_confirm_kind(1);
}

/// What an answer to the question on screen asks for.
#[derive(Debug, PartialEq)]
enum Answer {
    Nothing,
    OpenTail(PathBuf),
    Trash(String),
    Export { doc: u64, embed: bool },
    Close(u64),
    SaveAndClose(u64),
    Quit,
    SaveAllAndQuit,
}

/// `choice`: 0 cancels, 1 is the question's other button ("Don't save"), 2 its main one. Apart from the window so a
/// test can hold it: a mix-up here loses unsaved work.
fn decide(pending: Pending, choice: i32) -> Answer {
    match (pending, choice) {
        (_, 0) => Answer::Nothing,
        (Pending::Export(doc), 1 | 2) => Answer::Export {
            doc,
            embed: choice == 1,
        },
        // Only the question's own button: one these two do not have must never delete or open anything.
        (Pending::OpenTail(path), 2) => Answer::OpenTail(path),
        (Pending::Trash(rel), 2) => Answer::Trash(rel),
        (Pending::CloseTab(id), 1) => Answer::Close(id),
        (Pending::CloseTab(id), 2) => Answer::SaveAndClose(id),
        (Pending::CloseWindow, 1) => Answer::Quit,
        (Pending::CloseWindow, 2) => Answer::SaveAllAndQuit,
        // Every kind is named, so a new question does not compile until its buttons are decided.
        (
            Pending::Nothing
            | Pending::OpenTail(_)
            | Pending::Trash(_)
            | Pending::Export(_)
            | Pending::CloseTab(_)
            | Pending::CloseWindow,
            _,
        ) => Answer::Nothing,
    }
}

fn answer(app: &mut App, ui: &Main, weak: &slint::Weak<Main>, choice: i32) {
    ui.set_confirm_kind(0);
    let pending = std::mem::take(&mut app.pending);
    match decide(pending, choice) {
        Answer::Nothing => {}
        Answer::OpenTail(path) => show_opened(app, ui, &path, Tabs::open_tail),
        Answer::Trash(rel) => trash_row(app, ui, &rel),
        Answer::Export { doc, embed } => export_to(app, weak, doc, embed),
        Answer::Close(id) => {
            if let Some(i) = app.tabs.index_of(id) {
                close_tab_now(app, ui, i);
            }
        }
        Answer::SaveAndClose(id) => match save_doc(app, ui, id) {
            Saved::Yes => {
                if let Some(i) = app.tabs.index_of(id) {
                    close_tab_now(app, ui, i);
                }
            }
            Saved::NeedsName => {
                let (dir, name) = (
                    start_dir(app),
                    app.tabs
                        .index_of(id)
                        .and_then(|i| app.tabs.docs().get(i))
                        .map(Doc::save_name),
                );
                pick_save_path(weak.clone(), dir, id, name.unwrap_or_default(), true);
            }
            Saved::No => refresh_chrome(app, ui),
        },
        Answer::Quit => {
            app.closing = true;
            let _ = ui.hide();
        }
        Answer::SaveAllAndQuit => {
            if save_all(app, ui) {
                app.closing = true;
                let _ = ui.hide();
            } else {
                refresh_chrome(app, ui);
            }
        }
    }
}

/// Saves every document with unsaved changes. False (with the reason in the notice) when one could not be, so the
/// window stays open: an untitled text brings its tab forward, because it needs a name.
fn save_all(app: &mut App, ui: &Main) -> bool {
    // Only the tab on screen has to be drawn again, and only when the save tidied it.
    let before = app.tabs.active().map(|d| d.editor.buf.revision());
    set_lint(app, ui);
    let (written, failed) = app.tabs.save_all();
    if app.tabs.active().map(|d| d.editor.buf.revision()) != before {
        refresh(app, ui);
    }
    for path in written {
        if let Some(doc) = app.tabs.docs().iter().find(|doc| doc.path.as_ref() == Some(&path)) {
            app.disk_issues.remove(&doc.id);
        }
        list_in_project(app, ui, &path);
    }
    update_disk_notice(app, ui);
    let Some((index, error)) = failed else {
        ui.set_notice("".into());
        return true;
    };
    let mut name: SharedString = app.tabs.docs()[index].title().into();
    if error == SaveError::NoPath {
        activate(app, ui, index);
        name = ui.global::<Tr>().invoke_untitled();
    }
    let doc = &app.tabs.docs()[index];
    report_save_error(ui, doc.can_offer_utf8().then_some(doc.id), name, error);
    false
}

/// The window is being closed: asks first when there is unsaved work.
fn request_window_close(app: &mut App, ui: &Main) -> CloseRequestResponse {
    let dirty = app.tabs.dirty();
    if dirty.is_empty() || app.closing {
        return CloseRequestResponse::HideWindow;
    }
    close_overlays(ui);
    let tr = ui.global::<Tr>();
    app.pending = Pending::CloseWindow;
    let title = match dirty.as_slice() {
        [one] => {
            let doc = &app.tabs.docs()[*one];
            tr.invoke_unsaved(if doc.title().is_empty() {
                tr.invoke_untitled()
            } else {
                doc.title().into()
            })
        }
        many => tr.invoke_unsaved_many(many.len() as i32),
    };
    ui.set_confirm_title(title);
    ui.set_confirm_body(tr.invoke_lost_if_closed());
    ui.set_confirm_discard(if dirty.len() == 1 {
        tr.invoke_dont_save()
    } else {
        tr.invoke_discard_all()
    });
    ui.set_confirm_save(if dirty.len() == 1 {
        tr.invoke_save()
    } else {
        tr.invoke_save_all()
    });
    ui.set_confirm_kind(2);
    CloseRequestResponse::KeepWindowShown
}

/// An untitled text has no folder for its links to be missing from.
fn relint(doc: &mut Doc) {
    let path = doc.path.clone();
    doc.relint(|url| {
        path.as_deref()
            .and_then(|p| link_path(Some(p), url))
            .is_some_and(|p| missing(&p))
    });
}

/// What a selection puts in the find box: nothing when it spans lines. A whole line's own break does not count.
fn find_seed(selected: &str) -> Option<&str> {
    let line = selected.strip_suffix('\n').unwrap_or(selected);
    (!line.is_empty() && !line.contains('\n')).then_some(line)
}

/// Ctrl+F, or Ctrl+H with `replacing`. A selection on one line is searched for; else the box has the last search.
fn open_find(app: &mut App, ui: &Main, replacing: bool) {
    // The Markdown view cannot be searched: go to the text.
    if app.tabs.active().is_some_and(|d| d.view) {
        toggle_view(app, ui);
    }
    let Some(doc) = app.tabs.active() else {
        return;
    };
    let buf = &doc.editor.buf;
    let seed = buf
        .selection()
        .and_then(|r| find_seed(&buf.text()[r]))
        .map(str::to_owned);
    let was_open = ui.get_find_open();
    ui.set_find_replacing(replacing);
    // An open bar with nothing new to look for only gets the keyboard back.
    let search = !was_open || seed.is_some();
    if let Some(seed) = seed {
        app.find = seed;
    }
    ui.set_find_query(app.find.as_str().into());
    if was_open {
        ui.set_find_focus(ui.get_find_focus() + 1);
    } else {
        ui.set_find_open(true);
    }
    if search {
        find_step(app, ui, true, true);
    }
}

/// Replaces the selected match with `with`, or every match.
fn find_replace(app: &mut App, ui: &Main, with: &str, every: bool) {
    let query = std::mem::take(&mut app.find);
    if let Some(d) = app.tabs.active() {
        d.editor.match_case = ui.get_find_case();
        d.editor.whole_word = ui.get_find_word();
        let (index, total) = if every {
            d.editor.replace_every(&query, with);
            // Not always none: `with` may hold the text, or differ only in case.
            d.editor.find(&query, true, true)
        } else {
            d.editor.replace(&query, with)
        };
        ui.set_find_missing(total == 0 && !query.is_empty());
        ui.set_find_index(index as i32);
        ui.set_find_total(total as i32);
    }
    app.find = query;
    // The keyboard is in the bar: a replace that leaves the caret in a link must not open the completion list.
    app.completed = text_state(app);
    edited(app, ui);
}

/// Selects the next match of the find bar's text and scrolls to it. `stay` keeps a match already selected (typing).
fn find_step(app: &mut App, ui: &Main, forward: bool, stay: bool) {
    let query = std::mem::take(&mut app.find);
    // shortcut: the count is not updated by typing in the text with the bar open, only by the next step.
    let (index, total) = app.tabs.active().map_or((0, 0), |d| {
        d.editor.match_case = ui.get_find_case();
        d.editor.whole_word = ui.get_find_word();
        d.editor.find(&query, forward, stay)
    });
    let found = total > 0;
    ui.set_find_missing(!found && !query.is_empty());
    ui.set_find_index(index as i32);
    ui.set_find_total(total as i32);
    app.find = query;
    if found {
        edited(app, ui);
    } else {
        refresh_editor(app, ui);
    }
}

fn tree_clicked(app: &mut App, ui: &Main, rel: &str, is_dir: bool) {
    let Some(p) = &mut app.project else { return };
    if is_dir {
        p.toggle(rel);
        return refresh_tree(app, ui);
    }
    let path = p.root.join(rel);
    open_path(app, ui, &path);
}

/// A `file://` URI with everything that is not plain escaped, so a name cannot end the quoted text `gdbus` is given.
fn file_uri(path: &Path) -> String {
    const KEEP: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let bytes = path.as_os_str().as_encoded_bytes();
    format!("file://{}", percent_encoding::percent_encode(bytes, KEEP))
}

/// A folder opens in the file manager; a file is shown selected in its folder (the FileManager1 D-Bus interface).
/// Without that service (or its permission in a sandbox) the folder opens. A file itself is never handed to
/// `xdg-open`: it would open it, or run what handles it.
fn show_in_files(path: PathBuf) {
    std::thread::spawn(move || {
        if !path.is_dir() {
            let shown = std::process::Command::new("gdbus")
                .args(["call", "--session", "--dest", "org.freedesktop.FileManager1"])
                .args(["--object-path", "/org/freedesktop/FileManager1"])
                .args(["--method", "org.freedesktop.FileManager1.ShowItems"])
                .arg(format!("['{}']", file_uri(&path)))
                .arg("")
                .output()
                .is_ok_and(|o| o.status.success());
            if shown {
                return;
            }
        }
        let folder = if path.is_dir() {
            Some(path.as_path())
        } else {
            path.parent()
        };
        if let Some(folder) = folder {
            spawn_reaped(std::process::Command::new("xdg-open").arg(folder));
        }
    });
}

/// The tree's walking keys; anything else is not the tree's.
fn tree_step(key: &str) -> Option<TreeStep> {
    let c = key.chars().next()?;
    [
        (SlintKey::UpArrow, TreeStep::Up),
        (SlintKey::DownArrow, TreeStep::Down),
        (SlintKey::Home, TreeStep::First),
        (SlintKey::End, TreeStep::Last),
        (SlintKey::LeftArrow, TreeStep::Left),
        (SlintKey::RightArrow, TreeStep::Right),
    ]
    .into_iter()
    .find_map(|(k, step)| (char::from(k) == c).then_some(step))
}

fn ask_goto(app: &mut App, ui: &Main) {
    if let Some(doc) = app.tabs.active() {
        ui.set_goto_current(doc.editor.line_col().0.to_string().into());
        ui.set_goto_last(doc.editor.line_count() as i32);
        ui.set_goto_open(true);
    }
}

fn doc_stats(s: Stats, separator: &str) -> DocStats {
    let count = |n: usize| SharedString::from(grouped(n, separator));
    DocStats {
        lines: count(s.lines),
        words: count(s.words),
        chars: count(s.chars),
        chars_no_spaces: count(s.chars_no_spaces),
        paragraphs: count(s.paragraphs),
        bytes: count(s.bytes),
        minutes: reading_minutes(s.words),
    }
}

/// About 200 words a minute, rounded: 0 reads as "Under 1 min".
fn reading_minutes(words: usize) -> i32 {
    i32::try_from((words + 100) / 200).unwrap_or(i32::MAX)
}

fn ask_stats(app: &mut App, ui: &Main) {
    if let Some(doc) = app.tabs.active() {
        let buf = &doc.editor.buf;
        let selection = buf.selection();
        let separator = ui.global::<Tr>().invoke_thousands();
        ui.set_stats(doc_stats(stats(buf.text()), &separator));
        ui.set_stats_selected(selection.is_some());
        ui.set_selection_stats(
            selection
                .map(|r| doc_stats(selection_stats(&buf.text()[r]), &separator))
                .unwrap_or_default(),
        );
        ui.set_stats_open(true);
    }
}

/// What was typed in the "Go to line" box; anything but a number does nothing.
fn goto_line(app: &mut App, ui: &Main, typed: &str) {
    let Ok(line) = typed.trim().parse::<usize>() else {
        return;
    };
    // The caret is not seen in the Markdown view.
    if app.tabs.active().is_some_and(|d| d.view) {
        toggle_view(app, ui);
    }
    if let Some(doc) = app.tabs.active() {
        let action = format!("goto:{line}");
        doc.editor.action(&action);
        record(app, Step::Action(action));
        edited(app, ui);
    }
}

fn ask_rename(app: &mut App, ui: &Main, rel: &str) {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    // A name that is all extension (`.gitignore`) starts selected whole.
    let stem = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    app.renaming = rel.to_string();
    app.creating = 0;
    ui.set_naming_new(0);
    ui.set_rename_name(name.into());
    ui.set_rename_stem(i32::try_from(stem).unwrap_or(0));
    ui.set_rename_open(true);
}

/// Asks the name of a new file (or folder) for the tree row `rel`; `""` is the project folder itself.
fn ask_new(app: &mut App, ui: &Main, rel: &str, folder: bool) {
    app.renaming = rel.to_string();
    app.creating = if folder { 2 } else { 1 };
    ui.set_naming_new(app.creating);
    if let Some(p) = &app.project {
        let mut dir = new_path(&p.root, rel, "");
        // At the top, the project folder's own name.
        if dir.is_empty() {
            dir = format!("{}/", p.root.file_name().unwrap_or_default().to_string_lossy());
        }
        ui.set_naming_in(dir.into());
    }
    ui.set_rename_name("".into());
    ui.set_rename_stem(0);
    ui.set_rename_open(true);
}

/// A name for one entry of a folder: nothing that would reach out of it.
fn check_name(name: &str) -> std::io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

/// Where something new asked on the row `rel` goes: in that folder, or beside that file. Returns it below the root.
fn new_path(root: &Path, rel: &str, name: &str) -> String {
    let dir = if root.join(rel).is_dir() {
        rel
    } else {
        rel.rsplit_once('/').map_or("", |(dir, _)| dir)
    };
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Makes an empty file or folder, never over something else.
fn create_on_disk(root: &Path, new: &str, folder: bool) -> std::io::Result<()> {
    if folder {
        std::fs::create_dir(root.join(new))
    } else {
        std::fs::File::create_new(root.join(new)).map(drop)
    }
}

fn create_row(app: &mut App, ui: &Main, name: &str) {
    let row = std::mem::take(&mut app.renaming);
    let folder = std::mem::take(&mut app.creating) == 2;
    let Some(p) = &app.project else { return };
    let root = p.root.clone();
    let new = new_path(&root, &row, name);
    let path = root.join(&new);
    // A tab for a file not written yet holds that name too.
    let result = check_name(name).and_then(|()| {
        if tabs_under(&app.tabs, &path).is_empty() {
            create_on_disk(&root, &new, folder)
        } else {
            Err(std::io::ErrorKind::AlreadyExists.into())
        }
    });
    if let Err(e) = result {
        let tr = ui.global::<Tr>();
        return notice(
            ui,
            match e.kind() {
                std::io::ErrorKind::AlreadyExists => tr.invoke_create_taken(name.into()),
                std::io::ErrorKind::InvalidInput => tr.invoke_create_bad_name(name.into()),
                _ => tr.invoke_create_failed(name.into(), e.to_string().into()),
            },
        );
    }
    if let Some(p) = &mut app.project {
        p.reveal(&new);
        if folder {
            p.add_folder(&new);
        } else {
            p.add_file(&new);
        }
    }
    if !folder {
        open_path(app, ui, &path);
    }
    refresh_tree(app, ui);
}

/// Renames `old` to `name` in the same folder, never over something else. Returns the new path below the root.
fn rename_on_disk(root: &Path, old: &str, name: &str) -> std::io::Result<String> {
    check_name(name)?;
    let new = match old.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{name}"),
        None => name.to_string(),
    };
    rename_new(&root.join(old), &root.join(&new))?;
    Ok(new)
}

/// A rename that fails when `to` exists, where `rename` would replace it without a word. One system call, so a file
/// another program (a sync) creates meanwhile is safe too.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::{
        fs::{CWD, RenameFlags, renameat_with},
        io::Errno,
    };
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        // shortcut: a file system without the flag (some FUSE and network ones) is checked first, then renamed.
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        other => other.map_err(Into::into),
    }
}

/// The tabs whose file is `path` or below it.
/// shortcut: compared as written, so a tab opened through a symlinked folder does not follow; canonicalize before the
/// rename if that happens.
fn tabs_under(tabs: &Tabs, path: &Path) -> Vec<(u64, PathBuf)> {
    tabs.docs()
        .iter()
        .filter_map(|d| Some((d.id, d.path.clone().filter(|p| p.starts_with(path))?)))
        .collect()
}

fn rename_row(app: &mut App, ui: &Main, name: &str) {
    let old = std::mem::take(&mut app.renaming);
    let Some(p) = &app.project else { return };
    let (root, shown) = (p.root.clone(), old.rsplit('/').next().unwrap_or(&old).to_string());
    if name == shown {
        return;
    }
    let tr = ui.global::<Tr>();
    let from = root.join(&old);
    let to = from.with_file_name(name);
    // A tab for a file not written yet holds that name too.
    let result = if tabs_under(&app.tabs, &to).is_empty() {
        rename_on_disk(&root, &old, name)
    } else {
        Err(std::io::ErrorKind::AlreadyExists.into())
    };
    let new = match result {
        Ok(new) => new,
        Err(e) => {
            return notice(
                ui,
                match e.kind() {
                    std::io::ErrorKind::AlreadyExists => tr.invoke_name_taken(name.into()),
                    std::io::ErrorKind::InvalidInput => tr.invoke_bad_name(name.into()),
                    _ => tr.invoke_rename_failed(shown.into(), e.to_string().into()),
                },
            );
        }
    };
    // Open tabs follow, or the next save would bring the old name back.
    for (id, path) in tabs_under(&app.tabs, &from) {
        let moved = match path.strip_prefix(&from) {
            Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
            _ => to.clone(),
        };
        if let Some(doc) = app.tabs.index_of(id).and_then(|i| app.tabs.doc_mut(i)) {
            doc.moved(&moved);
            app.disk_issues.remove(&id);
        }
    }
    if let Some(p) = &mut app.project {
        p.rename(&old, &new);
    }
    refresh(app, ui);
    update_disk_notice(app, ui);
}

fn ask_delete(app: &mut App, ui: &Main, rel: &str) {
    let Some(p) = &app.project else { return };
    let folder = p.root.join(rel).is_dir();
    let tr = ui.global::<Tr>();
    app.pending = Pending::Trash(rel.to_string());
    ui.set_confirm_title(tr.invoke_trash_question(rel.rsplit('/').next().unwrap_or(rel).into()));
    ui.set_confirm_body(if folder {
        tr.invoke_trash_folder_body()
    } else {
        tr.invoke_trash_file_body()
    });
    ui.set_confirm_discard("".into());
    ui.set_confirm_save(tr.invoke_trash());
    ui.set_confirm_kind(4);
}

/// `gio` asks the Trash portal inside a Flatpak. When it fails nothing is deleted: there is no permanent fallback.
/// shortcut: runs on the window's thread (normally a quick rename); move to a thread if a slow mount freezes it.
fn trash_row(app: &mut App, ui: &Main, rel: &str) {
    let Some(p) = &app.project else { return };
    let path = p.root.join(rel);
    let output = std::process::Command::new("gio")
        .args(["trash", "--"])
        .arg(&path)
        .output();
    let why = match output {
        Ok(o) if o.status.success() => None,
        Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Some(format!("gio: {e}")),
    };
    if let Some(why) = why {
        let name = file_name(&path).into();
        return notice(ui, ui.global::<Tr>().invoke_trash_failed(name, why.into()));
    }
    remember_scroll(app, ui);
    app.tabs.close_clean_under(&path);
    if let Some(p) = &mut app.project {
        p.remove(rel);
    }
    arrive(app, ui);
}

/// Opens `dir` as this window's project. One window per folder: when another window already has it, that one comes
/// to the front and nothing changes here; a window that already has a project starts a new window instead.
fn open_folder(app: &mut App, ui: &Main, weak: &slint::Weak<Main>, dir: &Path) {
    let root = canonical(dir);
    if app.project.is_some() {
        if let Ok(exe) = std::env::current_exe() {
            spawn_reaped(std::process::Command::new(exe).arg(&root));
        }
        return;
    }
    if claim_project(weak, &root) {
        return;
    }
    start_scan(weak, root, app, ui);
}

/// Becomes the window for `root`. True when another window already owns it (it has been told to show itself).
fn claim_project(weak: &slint::Weak<Main>, root: &Path) -> bool {
    let weak = weak.clone();
    instance::claim_keyed(&project_key(root), "show", move |command| {
        post(&weak, Event::Command(command))
    })
}

/// Lists the folder's files on a thread; the project appears when it is done.
fn start_scan(weak: &slint::Weak<Main>, root: PathBuf, app: &mut App, ui: &Main) {
    // The folder shows at once (its name and an empty tree) so the window answers while a big one is read.
    remember_scroll(app, ui);
    app.project = Some(Project::new(root.clone(), Vec::new()));
    if app.keep_recent {
        Recent::add(&root, true);
    }
    if app.restore {
        // Read before the first refresh, which would write what is open now over it.
        app.session = Session::load(&project_key(&root));
        app.skipped = app.session.restore(&mut app.tabs, app.cols.max(1));
    }
    // A folder always opens with its tree, even if it was hidden last time.
    ui.set_sidebar_visible(true);
    arrive(app, ui);
    scan(weak, root, 0, true, app);
}

fn scan(weak: &slint::Weak<Main>, root: PathBuf, edits: u64, first: bool, app: &mut App) {
    app.scanning = true;
    let weak = weak.clone();
    std::thread::spawn(move || {
        let files = project::scan_files(&root);
        post(
            &weak,
            Event::Scanned {
                root,
                files,
                edits,
                first,
            },
        );
    });
}

/// Reads the project folder again, to pick up what other programs did.
fn scan_again(app: &mut App, weak: &slint::Weak<Main>) {
    // A folder that is gone (or the made-up one of the fixtures) keeps its list.
    if !app.scanning
        && let Some(p) = &app.project
        && p.root.is_dir()
    {
        scan(weak, p.root.clone(), p.edits, false, app);
    }
}

fn handle_event(app: &mut App, ui: &Main, weak: &slint::Weak<Main>, event: Event) {
    match event {
        Event::DiskChanged(ids) => {
            for id in ids {
                probe_disk(app, ui, id, false);
            }
        }
        Event::DiskProbe(request, outcome) => apply_disk_probe(app, ui, request, outcome),
        Event::PickedFile(path) => open_path(app, ui, &path),
        Event::PickedFolder(dir) => open_folder(app, ui, weak, &dir),
        Event::DroppedPath(path) if !ui.get_overlay_open() => {
            if path.is_dir() {
                open_folder(app, ui, weak, &path);
            } else {
                open_path(app, ui, &path);
            }
        }
        Event::DroppedPath(_) => {}
        Event::Export { doc, path, embed } => {
            let Some(d) = app.tabs.index_of(doc).and_then(|i| app.tabs.docs().get(i)) else {
                return;
            };
            let dir = d.path.as_deref().and_then(Path::parent).map(Path::to_path_buf);
            let title = d
                .path
                .as_deref()
                .map_or_else(|| d.editor.name().to_string(), |p| file_name(p).to_string());
            let css = export_css(ui.get_limit_width().then(|| ui.get_markdown_width()));
            let text = d.editor.buf.text().to_string();
            // On a thread: reading and encoding big images would freeze the window.
            // shortcut: closing the window meanwhile drops the export (the old page stays whole, but a hidden
            // `.fastedit-export-*` file may be left beside it); join the thread on exit if that happens.
            let weak = weak.clone();
            std::thread::spawn(move || {
                let image = |url: &str| {
                    image_path(dir.as_deref(), url)
                        .filter(|_| embed)
                        .and_then(|p| embedded_image(&p))
                };
                let page = html::to_html(&text, &title, &css, image);
                let error = write_page(&path, &page).err().map(|e| e.to_string());
                post(&weak, Event::Exported { path, error });
            });
        }
        Event::Exported { path, error } => {
            let (tr, name) = (ui.global::<Tr>(), file_name(&path).into());
            match error {
                None => toned(ui, 2, tr.invoke_exported(name)),
                Some(why) => notice(ui, tr.invoke_export_failed(name, why.into())),
            }
        }
        Event::SaveAs { doc, path, close_after } => {
            set_lint(app, ui);
            let Some(index) = app.tabs.index_of(doc) else { return };
            let result = app.tabs.doc_mut(index).map(|d| d.save_as(&path));
            match result {
                Some(Ok(())) => {
                    app.disk_issues.remove(&doc);
                    list_in_project(app, ui, &path);
                    if app.keep_recent {
                        Recent::add(&canonical(&path), false);
                    }
                    remember_scroll(app, ui);
                    let older = app.tabs.close_older(&path, doc);
                    let (closed, also_open) = (older == Some(true), older == Some(false));
                    ui.set_notice("".into());
                    match app.tabs.index_of(doc) {
                        Some(index) if close_after => close_tab_now(app, ui, index),
                        _ if closed => arrive(app, ui),
                        _ => refresh(app, ui),
                    }
                    update_disk_notice(app, ui);
                    // A new name can turn the Markdown view off: the keyboard must not stay with it.
                    if !ui.get_overlay_open() {
                        ui.invoke_focus_editor();
                    }
                    if also_open {
                        warn(ui, ui.global::<Tr>().invoke_also_open(file_name(&path).into()));
                    }
                }
                Some(Err(e)) => {
                    let offer = app.tabs.docs()[index].can_offer_utf8().then_some(doc);
                    report_save_error(ui, offer, file_name(&path).into(), e);
                    // The save may have tidied the text before it failed.
                    refresh(app, ui);
                }
                None => {}
            }
        }
        Event::Rescan => scan_again(app, weak),
        Event::Scanned {
            root,
            files,
            edits,
            first,
        } => {
            app.scanning = false;
            if !first {
                let Some(p) = app.project.as_mut().filter(|p| p.root == root) else {
                    return;
                };
                // Something was made, renamed or trashed here while the folder was read: read it once more.
                if p.edits != edits {
                    scan_again(app, weak);
                } else if p.refresh(files) {
                    refresh_tree(app, ui);
                    requery(app, ui);
                }
            }
            // The folder that was scanned may no longer be the project (it cannot change, but be sure).
            else if app.project.as_ref().is_some_and(|p| p.root == root) {
                // Only on the first scan: a rescan runs on every focus and would repeat it for ever.
                if files.len() >= project::MAX_FILES {
                    warn_too_many(ui);
                }
                let mut p = Project::new(root, files);
                // Keep the folders the person opened while it was being read, and show the open file.
                for doc in app.tabs.docs() {
                    if let Some(rel) = doc.path.as_deref().and_then(|path| rel_path(&p.root, path)) {
                        p.reveal(&rel);
                    }
                }
                app.project = Some(p);
                refresh_tree(app, ui);
            }
        }
        Event::Found { generation, hits } => {
            if app.grep_generation.load(Ordering::Relaxed) == generation {
                ui.set_quick_searching(false);
                show_hits(app, ui, hits);
            }
        }
        Event::Command(command) => {
            if let Some(path) = command.strip_prefix("open ") {
                open_named(app, ui, Path::new(path));
            }
            instance::raise(ui.window());
        }
    }
}

/// The editor key a Slint key event stands for, and whether Shift is implied (Shift+Tab arrives as Backtab).
fn special_key(text: &str) -> Option<(Key, bool)> {
    let mut chars = text.chars();
    let c = chars.next().filter(|_| chars.as_str().is_empty())?;
    let is = |k: SlintKey| c == char::from(k);
    let key = if is(SlintKey::LeftArrow) {
        Key::Left
    } else if is(SlintKey::RightArrow) {
        Key::Right
    } else if is(SlintKey::UpArrow) {
        Key::Up
    } else if is(SlintKey::DownArrow) {
        Key::Down
    } else if is(SlintKey::Home) {
        Key::Home
    } else if is(SlintKey::End) {
        Key::End
    } else if is(SlintKey::PageUp) {
        Key::PageUp
    } else if is(SlintKey::PageDown) {
        Key::PageDown
    } else if is(SlintKey::Backspace) {
        Key::Backspace
    } else if is(SlintKey::Delete) {
        Key::Delete
    } else if is(SlintKey::Return) {
        Key::Enter
    } else if is(SlintKey::Tab) {
        Key::Tab
    } else if is(SlintKey::Backtab) {
        return Some((Key::Tab, true));
    } else {
        return None;
    };
    Some((key, false))
}

/// The letter of a Ctrl+letter, lower case. Some platforms report it as a control code (Ctrl+A is U+0001).
fn ctrl_letter(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let c = chars.next().filter(|_| chars.as_str().is_empty())?;
    // A modifier pressed alone arrives in the same range: right Control would read as V and paste.
    use SlintKey::{Alt, AltGr, CapsLock, Control, ControlR, Meta, MetaR, Shift, ShiftR};
    if [Shift, ShiftR, Control, ControlR, Alt, AltGr, CapsLock, Meta, MetaR]
        .map(char::from)
        .contains(&c)
    {
        return None;
    }
    match c {
        '\u{1}'..='\u{1a}' => Some((b'a' + c as u8 - 1) as char),
        c if c.is_alphabetic() => c.to_lowercase().next(),
        _ => None,
    }
}

/// The text size after Ctrl with `key`: + (or =, the same key unshifted), - and 0 for the default. Same limits as the
/// Preferences box.
fn zoomed(key: &str, size: i32) -> Option<i32> {
    let size = match key {
        "+" | "=" => size + 1,
        "-" | "\u{1f}" => size - 1,
        "0" => Settings::default().font_size as i32,
        _ => return None,
    };
    Some(size.clamp(FONT_SIZES.0 as i32, FONT_SIZES.1 as i32))
}

/// The desktop's monospace font. Slint takes one family name, not the generic `monospace`, so ask fontconfig.
fn monospace_family() -> String {
    std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", "monospace"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .filter(|f| !f.trim().is_empty())
        .unwrap_or_else(|| "DejaVu Sans Mono".into())
}

/// The desktop's color emoji font, asked the way Pango does (the emoji language tag), so a user's own choice in
/// fontconfig is honored. Empty when fontconfig cannot say: emoji then use the text font and Slint's fallback.
fn emoji_family() -> String {
    std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", ":lang=und-zsye"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|f| f.trim().to_string())
        .unwrap_or_default()
}

/// The installed monospace families, sorted, for the font picker.
fn mono_families() -> Vec<String> {
    let out = std::process::Command::new("fc-list")
        .args([":spacing=mono", "family"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    // A line is "Family,Alias": the first name is the family.
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|l| l.split(',').next())
        .map(|n| n.replace("\\-", "-").trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// The files and folders on the command line: options are skipped, and after `--` everything is a name.
fn file_args(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<PathBuf> {
    let mut only_names = false;
    args.filter(|a| {
        if only_names {
            return true;
        }
        only_names = a == "--";
        !a.as_encoded_bytes().starts_with(b"-")
    })
    .map(PathBuf::from)
    .collect()
}

/// What asks another window to open `file`. None for a name that would not arrive whole: a command is one line of
/// UTF-8.
fn open_command(file: &Path) -> Option<String> {
    let name = file.to_str().filter(|n| !n.contains(['\n', '\r']))?;
    Some(format!("open {name}"))
}

/// Whether this window opens `file` itself. `offer` hands it to the window of a folder and says whether one took it.
/// A file of the folder this window is about to open belongs here, so it is offered to nobody.
fn keep_here(file: &Path, dir: Option<&Path>, offer: impl FnMut(&Path) -> bool) -> bool {
    dir.is_some_and(|d| file.starts_with(d)) || !file.ancestors().skip(1).any(offer)
}

/// A file goes with the nearest of the `folders` (canonical) that holds it. Returns the files of this start (the first
/// folder's and those of none) and then, for each other folder, its own.
fn split_by_folder(folders: &[PathBuf], files: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<Vec<PathBuf>>) {
    let mut own = Vec::new();
    let mut others = vec![Vec::new(); folders.len().saturating_sub(1)];
    for file in files {
        let real = canonical(&file);
        let nearest = (0..folders.len())
            .filter(|&i| real.starts_with(&folders[i]))
            .max_by_key(|&i| folders[i].components().count());
        match nearest {
            Some(i) if i > 0 => others[i - 1].push(file),
            _ => own.push(file),
        }
    }
    (own, others)
}

/// What to do about the files and folders named on the command line. Returns the ones this window must open itself
/// (None to quit: another window has taken them all). A folder gets one window, so a start for a folder that is
/// already open only brings that window forward; a file inside an open folder opens there as a tab.
fn route_arguments(args: &[PathBuf]) -> Option<(Option<PathBuf>, Vec<PathBuf>)> {
    let (dirs, files): (Vec<_>, Vec<_>) = args
        .iter()
        .map(|a| std::path::absolute(a).unwrap_or_else(|_| a.clone()))
        .partition(|a| a.is_dir());
    let mut folders: Vec<PathBuf> = Vec::new();
    for dir in dirs.iter().map(|d| canonical(d)) {
        if !folders.contains(&dir) {
            folders.push(dir);
        }
    }
    // One window per folder: each of the others is a start of its own, with its own files.
    let (files, others) = split_by_folder(&folders, files);
    for (folder, theirs) in folders.iter().skip(1).zip(others) {
        if let Ok(exe) = std::env::current_exe() {
            spawn_reaped(std::process::Command::new(exe).arg(folder).args(theirs));
        }
    }
    let dir = folders.first().cloned();
    if let Some(dir) = &dir {
        let key = project_key(dir);
        if instance::send_keyed(&key, "show") {
            let kept: Vec<PathBuf> = files
                .into_iter()
                .filter(|f| !open_command(f).is_some_and(|c| instance::send_keyed(&key, &c)))
                .collect();
            return (!kept.is_empty()).then_some((None, kept));
        }
    }
    let mut local = Vec::new();
    for file in files {
        let command = open_command(&file);
        let offer = |owner: &Path| {
            command
                .as_ref()
                .is_some_and(|c| instance::send_keyed(&project_key(owner), c))
        };
        // Route by the target's project but keep the link path for opening and watching.
        if keep_here(&canonical(&file), dir.as_deref(), offer) {
            local.push(file);
        }
    }
    if dir.is_none() && local.is_empty() && !args.is_empty() {
        return None;
    }
    Some((dir, local))
}

/// One `org.gnome.desktop.interface` value from the desktop's settings portal, as gdbus prints it (`(<<'Yaru'>>,)`).
/// Same code as FastApiClient.
fn portal_setting(key: &str) -> Option<String> {
    let out = std::process::Command::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.portal.Desktop"])
        .args(["--object-path", "/org/freedesktop/portal/desktop"])
        .args([
            "--method",
            "org.freedesktop.portal.Settings.Read",
            "org.gnome.desktop.interface",
            key,
        ])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let v = match text.split('\'').nth(1) {
        Some(s) => s.to_string(),
        None => text.chars().filter(char::is_ascii_digit).collect(),
    };
    (out.status.success() && !v.is_empty() && v.len() < 64 && !v.contains('/')).then_some(v)
}

/// In the Flatpak the host's `icons/default` is a symlink into /etc, which the sandbox cannot follow, so the cursor
/// loader finds no theme and shows a plain arrow for the resize and text pointers. Name the user's theme explicitly
/// (the host icon directories are shared and on `XCURSOR_PATH`, see the manifest).
fn flatpak_cursor_theme() {
    if std::env::var_os("FLATPAK_ID").is_none() || std::env::var_os("XCURSOR_THEME").is_some() {
        return;
    }
    // SAFETY: runs first in main, before any thread exists.
    unsafe {
        if let Some(theme) = portal_setting("cursor-theme") {
            std::env::set_var("XCURSOR_THEME", theme);
        }
        if std::env::var_os("XCURSOR_SIZE").is_none()
            && let Some(size) = portal_setting("cursor-size")
        {
            std::env::set_var("XCURSOR_SIZE", size);
        }
    }
}

fn main() {
    // `args_os`: `args` panics on a file name that is not UTF-8.
    if std::env::args_os()
        .skip(1)
        .take_while(|a| a != "--")
        .any(|a| a == "-V" || a == "--version")
    {
        return println!("fastedit {}", env!("CARGO_PKG_VERSION"));
    }
    flatpak_cursor_theme();
    // Fixtures (scripts/ui-snapshot.sh) never touch a real running instance. Debug builds only, like the fixtures.
    #[cfg(debug_assertions)]
    let fixture = fixtures::mode();
    #[cfg(not(debug_assertions))]
    let fixture: Option<usize> = None;
    let fixture_run = fixture.is_some();
    let args = file_args(std::env::args_os().skip(1));
    let (folder, files) = if fixture_run {
        (None, Vec::new())
    } else {
        match route_arguments(&args) {
            Some(routed) => routed,
            None => return,
        }
    };
    // Forced so the 100 MB GL renderer is never pulled in by accident.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .expect("cannot start the Slint software renderer");

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut settings = Settings::load();
    // The "many" fixture shows line numbers. Set on the stored value too, so no save is triggered for it.
    #[cfg(debug_assertions)]
    if fixture == Some(2) {
        settings.line_numbers = true;
    }
    let ui = Main::new().unwrap();
    let weak = ui.as_weak();
    ui.window().on_winit_window_event({
        let weak = weak.clone();
        move |_, event| {
            if let WinitWindowEvent::DroppedFile(path) = event {
                post(&weak, Event::DroppedPath(path.clone()));
            }
            if let WinitWindowEvent::Focused(true) = event {
                post(&weak, Event::Rescan);
            }
            // A window-manager grab (Alt+F10) moves the focus away and back, and winit answers with a made-up Alt
            // release and press: the press would arm the menu again. Slint hides the flag, so drop them here.
            if let WinitWindowEvent::KeyboardInput {
                event,
                is_synthetic: true,
                ..
            } = event
                && event.logical_key == WinitKey::Named(NamedKey::Alt)
            {
                if let Some(ui) = weak.upgrade() {
                    ui.set_alt_armed(false);
                }
                return EventResult::PreventDefault;
            }
            EventResult::Propagate
        }
    });
    // shortcut: a chosen font that was uninstalled falls back to Slint's default, not the system monospace; upgrade
    // by checking it against `mono_families()` here if that ever bites.
    ui.set_font_family(
        if settings.font_family.is_empty() {
            monospace_family()
        } else {
            settings.font_family.clone()
        }
        .into(),
    );
    ui.set_emoji_family(emoji_family().into());
    ui.set_ligatures(settings.ligatures);
    ui.set_show_leading(settings.show_leading);
    ui.set_show_inner(settings.show_inner);
    ui.set_show_trailing(settings.show_trailing);
    ui.set_show_newlines(settings.show_newlines);
    ui.on_settings_opened({
        // The list is built once, on the first open, so the font stored at start-up is the one to select.
        let (weak, chosen) = (weak.clone(), settings.font_family.clone());
        move || {
            let ui = weak.unwrap();
            if ui.get_font_names().row_count() > 0 {
                return;
            }
            #[cfg(debug_assertions)]
            let mut families = if fixture_run {
                fixtures::font_families()
            } else {
                mono_families()
            };
            #[cfg(not(debug_assertions))]
            let mut families = mono_families();
            // A font that is chosen but no longer listed stays selectable, or opening Preferences would drop it.
            if !chosen.is_empty() && !families.contains(&chosen) {
                families.insert(0, chosen.clone());
            }
            let index = families.iter().position(|f| *f == chosen).map_or(0, |i| i + 1);
            let names: Vec<slint::SharedString> = std::iter::once(ui.global::<Tr>().invoke_system_font())
                .chain(families.into_iter().map(Into::into))
                .collect();
            ui.set_font_names(model(names));
            ui.set_font_index(index as i32);
        }
    });
    ui.set_wrap(settings.wrap);
    ui.set_line_numbers(settings.line_numbers);
    ui.set_text_size(settings.font_size as i32);
    ui.set_tab_size(settings.tab_width as i32);
    ui.set_indent_index(settings.indent_tabs.into());
    ui.set_sidebar_visible(settings.sidebar);
    ui.set_sidebar_width(settings.sidebar_width as i32);
    ui.set_restore_tabs(settings.restore_tabs);
    ui.set_menu_bar(settings.menu_bar);
    ui.set_markdown_lint(settings.markdown_lint);
    ui.set_auto_reload(settings.auto_reload);
    ui.set_use_editorconfig(settings.editorconfig);
    // Before any file is opened.
    editorconfig::set_enabled(settings.editorconfig);
    ui.set_start_empty(settings.start_empty);
    ui.set_show_recent(settings.show_recent);
    ui.set_limit_width(settings.limit_width);
    ui.set_markdown_width(settings.markdown_width as i32);
    ui.set_limit_editor_width(settings.limit_editor_width);
    ui.set_max_file_mb(settings.max_file_mb as i32);
    select_language(&language(&settings));
    ui.set_language_index(LANGUAGES.iter().position(|l| *l == settings.language).unwrap_or(0) as i32);

    let app = Rc::new(RefCell::new(App {
        cols: 80,
        restore: settings.restore_tabs && !fixture_run,
        keep_recent: settings.show_recent && !fixture_run,
        watcher: (!fixture_run)
            .then(|| watch::Watcher::start(weak.clone()))
            .and_then(Result::ok),
        ..App::default()
    }));
    // Before anything is opened, the restored tabs included.
    app.borrow_mut().tabs.max_bytes = u64::from(settings.max_file_mb) << 20;
    // The grammars load on a thread; text is plain until they are there.
    ui.on_grammars_ready({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let mut a = app.borrow_mut();
            for index in 0..a.tabs.len() {
                if let Some(doc) = a.tabs.doc_mut(index) {
                    doc.editor.grammars_loaded();
                }
            }
            let ui = weak.unwrap();
            refresh_chrome(&mut a, &ui);
            refresh_editor(&mut a, &ui);
            // A view opened before the grammars were ready has plain code blocks.
            refresh_view(&mut a, &ui);
            // And a list of file types is empty.
            if ui.get_quick_open() && ui.get_quick_types() {
                let query = a.types_query.clone();
                types_list(&mut a, &ui, &query);
            }
        }
    });
    let grammar_weak = weak.clone();
    fastedit_core::highlight::load_in_background(move || {
        let _ = grammar_weak.upgrade_in_event_loop(|ui| ui.invoke_grammars_ready());
    });

    // Open what was asked for. A folder is claimed first, so a second start for it finds this window.
    {
        let mut a = app.borrow_mut();
        if let Some(dir) = &folder {
            if claim_project(&weak, dir) {
                // Another start got there first: the files go to its window.
                for command in files.iter().filter_map(|f| open_command(f)) {
                    instance::send_keyed(&project_key(dir), &command);
                }
                return;
            }
            start_scan(&weak, dir.clone(), &mut a, &ui);
        }
        for file in &files {
            open_named(&mut a, &ui, file);
        }
        #[cfg(debug_assertions)]
        if let Some(mode) = fixture {
            let demo = fixtures::demo(mode);
            let cols = a.cols;
            for t in demo.tabs {
                let mut doc = Doc::demo(t.name, &t.text, cols);
                if t.dirty {
                    let end = doc.editor.buf.text().len();
                    doc.editor.buf.set_cursor(end, false);
                    doc.editor.insert("\n");
                    doc.editor.buf.set_cursor(0, false);
                }
                a.tabs.add(doc);
            }
            a.tabs.activate(demo.active);
            if let Some(i) = demo.pinned {
                a.tabs.set_pinned(i, true);
            }
            if let Some(files) = demo.project {
                let mut p = Project::new(PathBuf::from("/demo/garden"), files);
                p.reveal("docs/soil.md");
                a.project = Some(p);
            }
        }
        // After the last early return: a process that leaves must not take over another's unsaved text.
        let asked = a.tabs.active().map(|d| d.id);
        let recovered = if fixture_run { Vec::new() } else { recover(&mut a) };
        // What was asked for or restored stays on screen; the recovered tabs wait beside it.
        if let Some(i) = asked.and_then(|id| a.tabs.index_of(id)) {
            a.tabs.activate(i);
        }
        // Nothing asked for and nothing restored: the person starts typing at once.
        if settings.start_empty && !fixture_run && folder.is_none() && files.is_empty() && a.tabs.is_empty() {
            let doc = Doc::untitled(a.cols);
            a.tabs.add(doc);
        }
        refresh(&mut a, &ui);
        if !recovered.is_empty() {
            let from: Vec<String> = recovered.iter().flatten().map(|p| p.display().to_string()).collect();
            warn(&ui, ui.global::<Tr>().invoke_recovered(from.join(", ").into()));
        }
    }
    // Its own timer, not the lint's: every kind of text, and while the typing goes on.
    let recovery_timer = slint::Timer::default();
    recovery_timer.start(slint::TimerMode::Repeated, RECOVERY_EVERY, {
        let app = app.clone();
        move || {
            if let Ok(mut a) = app.try_borrow_mut() {
                let a = &mut *a;
                if let Some(recovery) = &mut a.recovery {
                    recovery.sync(a.tabs.docs());
                }
            }
        }
    });

    // The width, the scroll position or the font changed. Only a new width needs the text wrapped again.
    let relayout = {
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            // A change that arrives while an event is being handled is picked up by the next one.
            let Ok(mut a) = app.try_borrow_mut() else { return };
            let ui = weak.unwrap();
            a.cols = ui.get_cols().max(1) as usize;
            refresh_editor(&mut a, &ui);
        }
    };
    ui.on_layout_changed(relayout.clone());
    // The first layout happens after this function sets things up, and a value that never changes has no change event.
    slint::Timer::single_shot(Duration::from_millis(20), relayout);

    wire_events(&ui, &app);
    wire_editing(&ui, &app);
    wire_window(&ui, &app);
    wire_tabs(&ui, &app);
    wire_tree(&ui, &app);
    wire_search_and_dialogs(&ui, &app);
    run(&ui, &app, settings, fixture_run);
}

/// What other threads send, and the notice about a file changed on disk.
fn wire_events(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_thread_event({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let ui = weak.unwrap();
            loop {
                let next = EVENTS.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                let Some(event) = next else { break };
                handle_event(&mut app.borrow_mut(), &ui, &weak, event);
            }
        }
    });
    ui.on_reload_disk({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let mut app = app.borrow_mut();
            let Some(doc) = app.tabs.docs().get(app.tabs.active_index()) else {
                return;
            };
            let (id, recovered) = (
                doc.id,
                doc.recovered && !matches!(app.disk_issues.get(&doc.id), Some((_, false))),
            );
            if recovered {
                reload_recovered(&mut app, &weak.unwrap(), id);
            } else {
                probe_disk(&app, &weak.unwrap(), id, true);
            }
        }
    });
    ui.on_dismiss_disk({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let mut app = app.borrow_mut();
            if let Some(id) = app.tabs.active().map(|doc| doc.id)
                && let Some((_, dismissed)) = app.disk_issues.get_mut(&id)
            {
                *dismissed = true;
            } else {
                let active = app.tabs.active_index();
                if let Some(doc) = app.tabs.doc_mut(active) {
                    doc.recovered = false;
                }
            }
            update_disk_notice(&mut app, &weak.unwrap());
        }
    });
}

/// Keys, text and the mouse in the editor.
fn wire_editing(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_key({
        let (weak, app) = (weak.clone(), app.clone());
        move |text, ctrl, shift, alt| {
            let ui = weak.unwrap();
            let mut mods = Mods { ctrl, shift, alt };
            // What to do once the state is no longer borrowed: both of these come back into Rust through `typed`.
            let mut clipboard = None;
            {
                let mut a = app.borrow_mut();
                let recording = a.recording.is_some();
                let Some(doc) = a.tabs.active() else { return false };
                let ed = &mut doc.editor;
                ed.set_by_lines(recording);
                let step;
                if text.starts_with(char::from(SlintKey::Escape)) && !ctrl && !alt {
                    if !ed.single_caret() {
                        return false;
                    }
                    step = Some(Step::Action("single-caret".into()));
                } else if let Some((key, implied_shift)) = special_key(&text) {
                    mods.shift |= implied_shift;
                    if !ed.key(key, mods, ui.get_visible_rows().max(0) as usize) {
                        return false;
                    }
                    step = Some(Step::Key(key, mods));
                } else if ctrl && !alt {
                    let letter = if text == "/" { Some('/') } else { ctrl_letter(&text) };
                    let Some(letter) = letter else { return false };
                    step = match ed.shortcut(letter, shift) {
                        Shortcut::Ignored => return false,
                        Shortcut::Copy(s) => {
                            clipboard = Some(Some(s));
                            Some(Step::Shortcut(letter, shift))
                        }
                        // Recorded when its text arrives.
                        Shortcut::Paste => {
                            clipboard = Some(None);
                            None
                        }
                        Shortcut::Handled => Some(Step::Shortcut(letter, shift)),
                    };
                } else {
                    // Text: let it through to the hidden input, which hands it back as `typed`.
                    return false;
                }
                if let Some(step) = step {
                    record(&mut a, step);
                }
                edited(&mut a, &ui);
            }
            match clipboard {
                Some(Some(s)) => ui.invoke_copy_text(s.into()),
                Some(None) => {
                    app.borrow_mut().pasting = true;
                    ui.invoke_paste();
                    // An empty clipboard types nothing.
                    app.borrow_mut().pasting = false;
                }
                None => {}
            }
            true
        }
    });
    ui.on_typed({
        let (weak, app) = (weak.clone(), app.clone());
        move |text| {
            let mut a = app.borrow_mut();
            let pasted = std::mem::take(&mut a.pasting);
            if let Some(doc) = a.tabs.active() {
                doc.editor.insert(&text);
                let step = if pasted { Step::Paste } else { Step::Text };
                record(&mut a, step(text.to_string()));
                edited(&mut a, &weak.unwrap());
            }
        }
    });
    ui.on_complete_pick({
        let (weak, app) = (weak.clone(), app.clone());
        move |index| pick_completion(&mut app.borrow_mut(), &weak.unwrap(), index.max(0) as usize)
    });
    ui.on_complete_dismiss({
        let (weak, app) = (weak.clone(), app.clone());
        move || show_completion(&mut app.borrow_mut(), &weak.unwrap(), Default::default())
    });
    ui.on_editor_action({
        let (weak, app) = (weak.clone(), app.clone());
        move |name| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            match name.as_str() {
                "file-type" => types_open(&mut a, &ui),
                "stats" => ask_stats(&mut a, &ui),
                "export-html" => ask_export(&mut a, &ui),
                name => {
                    if let Some(doc) = a.tabs.active() {
                        doc.editor.action(name);
                        record(&mut a, Step::Action(name.to_string()));
                        edited(&mut a, &ui);
                    }
                }
            }
        }
    });
    ui.on_repeat_macro({
        let (weak, app) = (weak.clone(), app.clone());
        // 0 is "to the end of the file"; the box itself starts at 1.
        move |times| {
            let times = (times > 0).then_some(times as usize);
            play_macro(&mut app.borrow_mut(), &weak.unwrap(), times)
        }
    });
    ui.on_mouse({
        let (weak, app) = (weak.clone(), app.clone());
        move |kind, row, col, shift, ctrl| {
            let mut a = app.borrow_mut();
            let (r, c) = (row.max(0) as usize, col.max(0) as usize);
            // The pointer moved with no button down: underline the link under it.
            if kind == 3 {
                let Some(doc) = a.tabs.active() else { return };
                hover_lint(&weak.unwrap(), doc, r, c);
                let wrapped = doc.editor.wrapped();
                let rects: Vec<SelRect> = doc
                    .editor
                    .link_at(r, c)
                    .filter(|_| r < wrapped.total_rows())
                    .into_iter()
                    .flat_map(|(range, _)| {
                        // Only the link's own rows: the pointer moves often and a file has many.
                        let (from, to) = (wrapped.locate(range.start).0, wrapped.locate(range.end).0 + 1);
                        wrapped.selection_rects(range, from, to)
                    })
                    .map(|(row, col, len)| SelRect {
                        row: row as i32,
                        col: col as i32,
                        len: len as i32,
                    })
                    .collect();
                return weak.unwrap().set_hovered(model(rects));
            }
            // Alt+click: one more caret. The rest of that press must not drag a selection, which would drop them all.
            if kind == 4 {
                (a.following, a.last_press) = (true, None);
                if let Some(doc) = a.tabs.active() {
                    doc.editor.press_alt(r, c);
                    edited(&mut a, &weak.unwrap());
                }
                return;
            }
            if kind == 0 {
                // A Ctrl+click on a link follows it; the rest of that click must not select text, here or there.
                let link = a.tabs.active().filter(|_| ctrl).and_then(|d| d.editor.link_at(r, c));
                a.following = link.is_some();
                if let Some((_, url)) = link {
                    return open_link(&mut a, &weak.unwrap(), &weak, &url);
                }
            }
            if a.following {
                return;
            }
            let clicks = match a.last_press {
                Some((at, lr, lc, n)) if kind == 0 && at.elapsed() < MULTI_CLICK && (lr, lc) == (row, col) && n < 3 => {
                    n + 1
                }
                _ => 1,
            };
            let Some(doc) = a.tabs.active() else { return };
            match kind {
                0 => doc.editor.press(r, c, shift, clicks),
                1 => doc.editor.drag(r, c),
                _ => return,
            }
            if kind == 0 {
                a.last_press = Some((Instant::now(), row, col, clicks));
            }
            edited(&mut a, &weak.unwrap());
        }
    });
}

/// Timers, the window's shortcuts and what opens things.
fn wire_window(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_lint_due({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let Ok(mut a) = app.try_borrow_mut() else { return };
            let ui = weak.unwrap();
            if ui.get_markdown_lint()
                && let Some(doc) = a.tabs.active()
                && doc.is_markdown()
            {
                relint(doc);
            }
            refresh_editor(&mut a, &ui);
        }
    });
    ui.on_grep_due({
        let (weak, app) = (weak.clone(), app.clone());
        move || grep_run(&mut app.borrow_mut(), &weak)
    });
    ui.on_open_problems({
        let (weak, app) = (weak.clone(), app.clone());
        move || problems_open(&mut app.borrow_mut(), &weak.unwrap())
    });
    ui.on_pointer_moved({
        let weak = weak.clone();
        move |x, y| {
            // Later: this is called from inside a key event, and a window event must not be dispatched within one.
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let position = slint::LogicalPosition::new(x, y);
                ui.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
            });
        }
    });
    // The shortcuts of the whole window.
    ui.on_app_key({
        let (weak, app) = (weak.clone(), app.clone());
        move |text, ctrl, shift, alt| {
            let ui = weak.unwrap();
            // Alt+1: the file tree, as in the JetBrains editors.
            if alt && !ctrl && !shift && text == "1" && ui.get_has_project() {
                ui.set_sidebar_visible(true);
                ui.set_tree_focus(true);
                return true;
            }
            if !ctrl || alt {
                return false;
            }
            if text == "," {
                ui.set_settings_open(true);
                return true;
            }
            // Before the borrow: the close request takes it again.
            if ctrl_letter(&text) == Some('q') {
                // Later: this is a key event, and a window event must not be dispatched within one.
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
                });
                return true;
            }
            let mut a = app.borrow_mut();
            if let Some((Key::Tab, implied)) = special_key(&text) {
                let forward = !(shift || implied);
                remember_scroll(&mut a, &ui);
                a.tabs.step(forward);
                arrive(&mut a, &ui);
                return true;
            }
            if let Some(size) = zoomed(&text, ui.get_text_size()) {
                // Dropped first: setting the size comes back through the settings and layout callbacks.
                drop(a);
                ui.set_text_size(size);
                return true;
            }
            match ctrl_letter(&text) {
                Some('e') if shift => problems_open(&mut a, &ui),
                Some('e') => quick_open(&mut a, &ui),
                Some('h') if shift && text != "\u{8}" => headings_open(&mut a, &ui),
                Some('f') if shift => grep_open(&mut a, &ui),
                Some('f') => open_find(&mut a, &ui, false),
                // Backspace is the control code of H: Ctrl+Backspace must not open this.
                // shortcut: a backend sending Ctrl+H as U+0008 cannot open it by key (the menu can), if one shows up.
                Some('h') if text != "\u{8}" => open_find(&mut a, &ui, true),
                Some('o') if shift => {
                    let dir = start_dir(&mut a);
                    pick_folder(weak.clone(), dir);
                }
                Some('o') => {
                    let dir = start_dir(&mut a);
                    pick_file(weak.clone(), dir);
                }
                Some('s') => save_active(&mut a, &ui, &weak, shift),
                Some('w') => {
                    let i = a.tabs.active_index();
                    request_close(&mut a, &ui, i);
                }
                Some('n') => {
                    remember_scroll(&mut a, &ui);
                    let doc = Doc::untitled(a.cols);
                    a.tabs.add(doc);
                    arrive(&mut a, &ui);
                }
                // Without Shift it goes on to the editor, where it is bold.
                Some('b') if shift => ui.set_sidebar_visible(!ui.get_sidebar_visible()),
                Some('m') if shift => {
                    // Dropped first, like the zoom: the setting comes back through a callback.
                    drop(a);
                    ui.set_menu_bar(!ui.get_menu_bar());
                }
                Some('m') => toggle_view(&mut a, &ui),
                // Here, before the editor, so neither is ever part of a macro.
                Some('r') if shift => toggle_recording(&mut a, &ui),
                Some('p') if shift => ui.set_repeat_open(can_play(&mut a)),
                Some('g') if !shift => ask_goto(&mut a, &ui),
                Some('t') if shift => {
                    if let Some(path) = a.tabs.reopen_next() {
                        open_path(&mut a, &ui, &path);
                    }
                }
                _ => return false,
            }
            true
        }
    });
    ui.on_toggle_view({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            toggle_view(&mut a, &ui);
        }
    });
    ui.on_link_clicked({
        let (weak, app) = (weak.clone(), app.clone());
        move |url| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            open_link(&mut a, &ui, &weak, &url);
        }
    });
    ui.on_open_file({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let dir = start_dir(&mut app.borrow_mut());
            pick_file(weak.clone(), dir);
        }
    });
    ui.on_open_folder({
        let (weak, app) = (weak.clone(), app.clone());
        move || {
            let dir = start_dir(&mut app.borrow_mut());
            pick_folder(weak.clone(), dir);
        }
    });
    ui.on_open_recent({
        let (weak, app) = (weak.clone(), app.clone());
        move |path, folder| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if folder {
                open_folder(&mut a, &ui, &weak, Path::new(path.as_str()));
            } else {
                open_path(&mut a, &ui, Path::new(path.as_str()));
            }
        }
    });
}

/// The tab strip, the status bar and the notice bar.
fn wire_tabs(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_switch_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| activate(&mut app.borrow_mut(), &weak.unwrap(), i.max(0) as usize)
    });
    ui.on_close_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| request_close(&mut app.borrow_mut(), &weak.unwrap(), i.max(0) as usize)
    });
    ui.on_pin_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            let i = i.max(0) as usize;
            let Some(pinned) = a.tabs.docs().get(i).map(|d| d.pinned) else {
                return;
            };
            a.tabs.set_pinned(i, !pinned);
            refresh_chrome(&mut a, &ui);
        }
    });
    ui.on_move_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |from, to| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            a.tabs.move_tab(from.max(0) as usize, to.max(0) as usize);
            refresh_chrome(&mut a, &ui);
        }
    });
    ui.on_close_beside({
        let (weak, app) = (weak.clone(), app.clone());
        move |i, right_only| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            remember_scroll(&mut a, &ui);
            a.tabs.close_beside(i.max(0) as usize, right_only);
            arrive(&mut a, &ui);
        }
    });
    ui.on_copy_tab_path({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| {
            let path = app
                .borrow()
                .tabs
                .docs()
                .get(i.max(0) as usize)
                .and_then(|d| d.path.clone());
            if let Some(path) = path {
                weak.unwrap().invoke_copy_text(path.to_string_lossy().as_ref().into());
            }
        }
    });
    ui.on_set_format({
        let (weak, app) = (weak.clone(), app.clone());
        move |format| set_format(&mut app.borrow_mut(), &weak.unwrap(), &format)
    });
    ui.on_remove_recent({
        let weak = weak.clone();
        move |path, folder| {
            Recent::remove(Path::new(path.as_str()), folder);
            refresh_recent(&weak.unwrap());
        }
    });
    ui.on_convert_utf8({
        let (weak, app) = (weak.clone(), app.clone());
        move |id| convert_utf8(&mut app.borrow_mut(), &weak.unwrap(), id.max(0) as u64)
    });
    ui.on_notice_dismissed({
        let app = app.clone();
        move |id| {
            let mut a = app.borrow_mut();
            if let Some(doc) = a.tabs.index_of(id.max(0) as u64).and_then(|i| a.tabs.doc_mut(i)) {
                doc.noted = true;
            }
        }
    });
}

/// The file tree and Go to line.
fn wire_tree(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_tree_clicked({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel, is_dir| tree_clicked(&mut app.borrow_mut(), &weak.unwrap(), &rel, is_dir)
    });
    ui.on_show_in_files({
        let app = app.clone();
        move |rel| {
            let Some(path) = app.borrow().project.as_ref().map(|p| p.root.join(rel.as_str())) else {
                return;
            };
            show_in_files(path);
        }
    });
    ui.on_copy_path({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel| {
            let path = app.borrow().project.as_ref().map(|p| p.root.join(rel.as_str()));
            if let Some(path) = path {
                weak.unwrap().invoke_copy_text(path.to_string_lossy().as_ref().into());
            }
        }
    });
    ui.on_ask_goto({
        let (weak, app) = (weak.clone(), app.clone());
        move || ask_goto(&mut app.borrow_mut(), &weak.unwrap())
    });
    ui.on_goto_line({
        let (weak, app) = (weak.clone(), app.clone());
        move |line| goto_line(&mut app.borrow_mut(), &weak.unwrap(), &line)
    });
    ui.on_tree_walk({
        let (weak, app) = (weak.clone(), app.clone());
        move |at, key| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            let (Some(step), Some(p)) = (tree_step(&key), &mut a.project) else {
                return -1;
            };
            let next = p.walk(at.max(0) as usize, step) as i32;
            // Only these open or close a folder: a big tree is not rebuilt on every Up and Down.
            if matches!(step, TreeStep::Left | TreeStep::Right) {
                refresh_tree(&mut a, &ui);
            }
            next
        }
    });
    ui.on_tree_active({
        let weak = weak.clone();
        move || {
            let rows = weak.unwrap().get_tree();
            rows.iter().position(|r| r.active).unwrap_or(0) as i32
        }
    });
    ui.on_ask_rename({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel| ask_rename(&mut app.borrow_mut(), &weak.unwrap(), &rel)
    });
    ui.on_ask_delete({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel| ask_delete(&mut app.borrow_mut(), &weak.unwrap(), &rel)
    });
    ui.on_rename_accepted({
        let (weak, app) = (weak.clone(), app.clone());
        move |name| {
            let (mut a, ui) = (app.borrow_mut(), weak.unwrap());
            if a.creating == 0 {
                rename_row(&mut a, &ui, &name);
            } else {
                create_row(&mut a, &ui, &name);
            }
        }
    });
    ui.on_ask_new({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel, folder| ask_new(&mut app.borrow_mut(), &weak.unwrap(), &rel, folder)
    });
}

/// Find and replace, quick open, the questions and closing the window.
fn wire_search_and_dialogs(ui: &Main, app: &Rc<RefCell<App>>) {
    let weak = ui.as_weak();
    ui.on_find_changed({
        let (weak, app) = (weak.clone(), app.clone());
        move |q| {
            let mut a = app.borrow_mut();
            a.find = q.into();
            find_step(&mut a, &weak.unwrap(), true, true);
        }
    });
    ui.on_find_step({
        let (weak, app) = (weak.clone(), app.clone());
        move |forward| find_step(&mut app.borrow_mut(), &weak.unwrap(), forward, false)
    });
    ui.on_find_case_changed({
        let (weak, app) = (weak.clone(), app.clone());
        move || find_step(&mut app.borrow_mut(), &weak.unwrap(), true, true)
    });
    ui.on_find_replace({
        let (weak, app) = (weak.clone(), app.clone());
        move |with| find_replace(&mut app.borrow_mut(), &weak.unwrap(), &with, false)
    });
    ui.on_find_replace_all({
        let (weak, app) = (weak.clone(), app.clone());
        move |with| find_replace(&mut app.borrow_mut(), &weak.unwrap(), &with, true)
    });
    ui.on_quick_query_changed({
        let (weak, app) = (weak.clone(), app.clone());
        move |q| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if ui.get_quick_headings() {
                headings_list(&mut a, &ui, &q);
            } else if ui.get_quick_types() {
                types_list(&mut a, &ui, &q);
            } else if ui.get_quick_problems() {
                problems_list(&mut a, &ui, &q);
            } else if ui.get_quick_lines() {
                grep_start(&mut a, &ui, &q);
            } else {
                quick_search(&mut a, &ui, &q);
            }
        }
    });
    ui.on_quick_closed({
        let app = app.clone();
        move || {
            app.borrow().grep_generation.fetch_add(1, Ordering::Relaxed);
        }
    });
    ui.on_quick_accepted({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if ui.get_quick_headings() {
                if let Ok(i) = usize::try_from(i) {
                    open_heading(&mut a, &ui, i);
                }
                return;
            }
            if ui.get_quick_types() {
                let like = usize::try_from(i).ok().and_then(|i| a.types.get(i).cloned());
                if let Some(like) = like
                    && let Some(doc) = a.tabs.active()
                {
                    doc.set_type(&like);
                    refresh(&mut a, &ui);
                }
                return;
            }
            if ui.get_quick_problems() {
                let at = usize::try_from(i).ok().and_then(|i| a.problem_at.get(i).copied());
                if let Some(at) = at
                    && let Some(doc) = a.tabs.active()
                {
                    doc.view = false;
                    doc.editor.buf.set_cursor(at, false);
                    refresh(&mut a, &ui);
                    ui.invoke_reveal();
                }
                return;
            }
            if ui.get_quick_lines() {
                if let Ok(i) = usize::try_from(i) {
                    open_hit(&mut a, &ui, i);
                }
                return;
            }
            let Some(picked) = usize::try_from(i).ok().and_then(|i| a.quick.get(i).cloned()) else {
                return;
            };
            let path = match &a.project {
                Some(p) if !Path::new(&picked).is_absolute() => p.root.join(&picked),
                _ => PathBuf::from(&picked),
            };
            open_path(&mut a, &ui, &path);
        }
    });
    ui.on_confirm_answer({
        let (weak, app) = (weak.clone(), app.clone());
        move |choice| answer(&mut app.borrow_mut(), &weak.unwrap(), &weak, choice)
    });
    ui.window().on_close_requested({
        let (weak, app) = (weak.clone(), app.clone());
        move || request_window_close(&mut app.borrow_mut(), &weak.unwrap())
    });
}

/// Preferences and the last handlers, then the window until it closes, and what is saved then.
fn run(ui: &Main, app: &Rc<RefCell<App>>, settings: Settings, fixture_run: bool) {
    let (settings, saved) = prefs::wire(ui, app, settings, fixture_run);
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.on_open_website(|| spawn_reaped(std::process::Command::new("xdg-open").arg(env!("CARGO_PKG_REPOSITORY"))));
    // Typing benchmark: FASTEDIT_BENCH=<keys> types that many characters in the middle of the open text and reports the
    // time each key takes to be handled (Slint's key handling plus ours), then one full render.
    #[cfg(debug_assertions)]
    if let Some(keys) = std::env::var("FASTEDIT_BENCH")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        let (weak, app) = (ui.as_weak(), app.clone());
        slint::Timer::single_shot(Duration::from_secs(4), move || {
            use slint::platform::WindowEvent;
            let ui = weak.unwrap();
            {
                let mut a = app.borrow_mut();
                if let Some(doc) = a.tabs.active() {
                    let middle = doc.editor.buf.text().len() / 2;
                    doc.editor.buf.set_cursor(middle, false);
                }
                edited(&mut a, &ui);
            }
            let mut times = Vec::new();
            for _ in 0..keys {
                let t = Instant::now();
                ui.window().dispatch_event(WindowEvent::KeyPressed { text: "x".into() });
                ui.window()
                    .dispatch_event(WindowEvent::KeyReleased { text: "x".into() });
                times.push(t.elapsed());
            }
            let t = Instant::now();
            let _ = ui.window().take_snapshot();
            times.sort();
            eprintln!(
                "bench: {keys} keys, median {:?}, worst {:?}; one full render {:?}",
                times[times.len() / 2],
                times[times.len() - 1],
                t.elapsed()
            );
            let _ = slint::quit_event_loop();
        });
    }
    #[cfg(debug_assertions)]
    fixtures::open_page(ui, app);
    {
        let s = settings.borrow();
        instance::place(ui.window(), (s.width, s.height), s.x.zip(s.y), s.maximized);
    }
    ui.show().unwrap();
    instance::activate_when_mapped(ui);
    slint::run_event_loop().unwrap();
    // The window was closed, so unsaved texts were asked about. A crash or a kill never gets here.
    let recovery = app.borrow_mut().recovery.take();
    if let Some(recovery) = recovery {
        recovery.finish();
    }
    // Normal exit only. A fixture run closed by hand must not overwrite the real file either.
    if fixture_run {
        return;
    }
    let mut settings = settings.borrow_mut();
    // A maximized window's size is the screen's: keep the last normal geometry instead.
    settings.maximized = ui.window().is_maximized();
    if let Some((w, h, x, y)) = instance::normal_geometry(ui.window()) {
        (settings.width, settings.height, settings.x, settings.y) = (w, h, Some(x), Some(y));
    }
    settings.theme = theme_name(ui.get_color_scheme_index()).into();
    settings.save_changes(&mut saved.borrow_mut());
}

/// How often the unsaved texts are copied: what a crash can lose.
const RECOVERY_EVERY: Duration = Duration::from_secs(3);

/// Opens what a window that crashed or was killed left unsaved. Returns the path each text had.
fn recover(app: &mut App) -> Vec<Option<PathBuf>> {
    app.recovery = Recovery::new();
    let cols = app.cols;
    let found = app.recovery.as_mut().map(|r| r.claim(cols)).unwrap_or_default();
    let mut untitled = Vec::new();
    for (doc, path) in found {
        // Into the file's own tab when it can be read and edited; else a new untitled tab, so nothing is lost.
        let taken = path.as_deref().is_some_and(|p| {
            app.tabs.open(p, cols).is_ok()
                && app
                    .tabs
                    .position_of(p, None)
                    .and_then(|i| app.tabs.doc_mut(i))
                    .is_some_and(|tab| tab.take_recovered(doc.editor.buf.text(), &doc.format()))
        });
        if !taken {
            app.tabs.add(doc);
            untitled.push(path);
        }
    }
    untitled
}

/// `settings.language` for each entry of the Language selector: system, English, Português.
const LANGUAGES: [&str; 3] = ["", "en", "pt_BR"];

/// An unknown locale (`de_DE`) leaves the previous language selected, so fall back to the English source strings
/// explicitly: otherwise going from Português back to System on such a desktop would stay Portuguese.
fn select_language(code: &str) {
    if slint::select_bundled_translation(code).is_err() {
        let _ = slint::select_bundled_translation("");
    }
}

/// `settings.theme` for each entry of the Appearance list: system, light, dark.
const THEMES: [&str; 3] = ["", "light", "dark"];

/// The Appearance list index of a `settings.theme` value; anything unknown follows the system.
fn theme_index(theme: &str) -> i32 {
    THEMES.iter().position(|t| *t == theme).unwrap_or(0) as i32
}

/// The `settings.theme` value for an Appearance list index.
fn theme_name(index: i32) -> &'static str {
    THEMES.get(index as usize).copied().unwrap_or("")
}

/// `settings.language`, or the system locale (`LC_ALL`/`LC_MESSAGES`/`LANGUAGE`/`LANG`, minus `.UTF-8`).
fn language(settings: &Settings) -> String {
    if !settings.language.is_empty() {
        return settings.language.clone();
    }
    ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty())
        .map(|v| locale_code(&v).to_string())
        .unwrap_or_default()
}

/// `pt_BR.UTF-8` / `pt_BR:en` / `pt_BR@euro` -> `pt_BR`.
fn locale_code(v: &str) -> &str {
    v.split(['.', ':', '@']).next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_in_a_paragraph_does_not_show_it_as_source() {
        let src = "a<br>b <b>c</b> <kbd>K</kbd> <span>s</span><!-- x --> <u>u</u>\n\n| a<br>b |\n|---|\n";
        let blocks = markdown::blocks(src);
        let listy = markdown::blocks("a<br>- b\n\n| - a<br>- b |\n|---|\n");
        for text in [
            &blocks[0].text,
            &blocks[1].rows[0][0],
            &listy[0].text,
            &listy[1].rows[0][0],
        ] {
            assert!(slint::StyledText::from_markdown(text).is_ok(), "{text:?}");
        }
    }

    #[test]
    fn a_heading_with_a_link_or_code_is_one_styled_text_can_draw() {
        for src in [
            "# A [b](c.md) `d`",
            "## **x** [y](z)",
            "# <a href=\"u.md\">T</a> <b>b</b>",
        ] {
            let text = markdown::rich_heading(&markdown::blocks(src)[0].text).unwrap();
            assert!(slint::StyledText::from_markdown(&text).is_ok(), "{text:?}");
        }
        assert_eq!(markdown::rich_heading("plain *one*"), None);
    }

    #[test]
    fn only_names_that_arrive_whole_are_sent_to_another_window() {
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(open_command(Path::new("/a/é .md")).as_deref(), Some("open /a/é .md"));
        for bad in [&b"/a/\xe9"[..], b"/a\nb", b"/a\r"] {
            assert_eq!(open_command(Path::new(std::ffi::OsStr::from_bytes(bad))), None);
        }
    }

    #[test]
    fn names_that_start_with_a_dash_open_after_two_dashes() {
        let args = ["--x", "a", "--", "-b", "--"].map(Into::into);
        assert_eq!(file_args(args.into_iter()), ["a", "-b", "--"].map(PathBuf::from));
    }

    #[test]
    fn an_export_leaves_the_folder_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("fastedit-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_page(&dir.join("a.html"), "x").unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o755);
        // Replacing keeps the page's own permissions and leaves no temporary file.
        let page = dir.join("a.html");
        std::fs::set_permissions(&page, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_page(&page, "y").unwrap();
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "y");
        assert_eq!(std::fs::metadata(&page).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // A read-only page stays. Root may write anything, so there is nothing to check then.
        std::fs::set_permissions(&page, std::fs::Permissions::from_mode(0o440)).unwrap();
        if std::fs::OpenOptions::new().write(true).open(&page).is_err() {
            assert!(write_page(&page, "z").is_err());
            assert_eq!(std::fs::read_to_string(&page).unwrap(), "y");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_the_save_button_saves_and_only_the_discard_button_discards() {
        let all = |p: fn() -> Pending| [0, 1, 2, 3].map(|c| decide(p(), c));
        use Answer::*;
        assert_eq!(
            all(|| Pending::CloseTab(7)),
            [Nothing, Close(7), SaveAndClose(7), Nothing]
        );
        assert_eq!(all(|| Pending::CloseWindow), [Nothing, Quit, SaveAllAndQuit, Nothing]);
        assert_eq!(
            all(|| Pending::Trash("a".into())),
            [Nothing, Nothing, Trash("a".into()), Nothing]
        );
        assert_eq!(
            all(|| Pending::OpenTail("a".into())),
            [Nothing, Nothing, OpenTail("a".into()), Nothing]
        );
        let export = |embed| Export { doc: 7, embed };
        assert_eq!(
            all(|| Pending::Export(7)),
            [Nothing, export(true), export(false), Nothing]
        );
        assert_eq!(all(|| Pending::Nothing), [Nothing, Nothing, Nothing, Nothing]);
    }

    #[test]
    fn the_view_code_colors_are_the_editors() {
        let slint = include_str!("../ui/editor.slint");
        for (role, (light, dark)) in SYNTAX.iter().enumerate().filter(|(_, c)| !c.0.is_empty()) {
            let line = format!("if role == {role} {{ return Family.dark ? {dark} : {light}; }}");
            assert!(slint.contains(&line), "{line}");
        }
    }

    #[test]
    fn code_markup_is_markdown_slint_accepts() {
        let code = "<b> `x` *y* & \\\n\n\t# - 1. </font>  \"s\"";
        let tokens = vec![vec![(0..3, Role::Keyword)], Vec::new(), vec![(1..2, Role::Muted)]];
        let markup = markdown::code_markup(code, &tokens, |_| Some("#6f3fc0"));
        assert!(slint::StyledText::from_markdown(&markup).is_ok(), "{markup}");
    }

    #[test]
    fn a_webp_decodes_to_rgba_and_garbage_does_not() {
        // 3x2, opaque red, lossless (made with ImageMagick).
        let webp = [
            0x52, 0x49, 0x46, 0x46, 0x1c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4c, 0x0f, 0x00,
            0x00, 0x00, 0x2f, 0x02, 0x40, 0x00, 0x00, 0x07, 0x10, 0xfd, 0x8f, 0xfe, 0x07, 0x22, 0xa2, 0xff, 0x01, 0x00,
        ];
        let (w, h, rgba) = decode_webp(&webp).unwrap();
        assert_eq!((w, h, rgba.len()), (3, 2, 3 * 2 * 4));
        assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
        assert!(decode_webp(b"not an image").is_none());
        // The same file claiming 16383x16383: read as a header, refused before the pixels are asked for.
        let mut huge = webp;
        huge[21..25].copy_from_slice(&[0xfe, 0xbf, 0xff, 0x0f]);
        let header = image_webp::WebPDecoder::new(std::io::Cursor::new(&huge[..])).unwrap();
        assert_eq!(header.dimensions(), (16383, 16383));
        assert!(decode_webp(&huge).is_none());
    }

    #[test]
    fn each_file_goes_with_the_nearest_folder_named() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let folders = paths(&["/no/a", "/no/b", "/no/a/sub"]);
        let files = paths(&["/no/b/x", "/no/a/y", "/no/a/sub/z", "/no/other"]);
        let (own, others) = split_by_folder(&folders, files);
        assert_eq!(own, paths(&["/no/a/y", "/no/other"]));
        assert_eq!(others, [paths(&["/no/b/x"]), paths(&["/no/a/sub/z"])]);
        assert_eq!(split_by_folder(&[], paths(&["/no/f"])), (paths(&["/no/f"]), Vec::new()));
    }

    #[test]
    fn a_file_of_the_folder_being_opened_is_offered_to_no_other_window() {
        let file = Path::new("/n/sub/x.md");
        assert!(keep_here(file, Some(Path::new("/n/sub")), |_| panic!("offered")));
        assert!(!keep_here(file, None, |d| d == Path::new("/n")), "taken by its window");
        assert!(keep_here(file, Some(Path::new("/other")), |_| false), "nobody took it");
    }

    #[test]
    fn local_image_paths_are_percent_decoded_and_remote_ones_skipped() {
        let dir = Some(Path::new("/n"));
        assert_eq!(image_path(dir, "my%20pic.png"), Some("/n/my pic.png".into()));
        assert_eq!(image_path(dir, "https://x.org/a.png"), None);
        assert_eq!(image_path(None, "a.png"), None);
    }

    #[test]
    fn a_rename_never_overwrites_or_leaves_the_folder() {
        let d = std::env::temp_dir().join(format!("fastedit-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::write(d.join("docs/a.md"), "a").unwrap();
        std::fs::write(d.join("docs/b.md"), "b").unwrap();
        for bad in ["", ".", "..", "../c.md"] {
            assert!(rename_on_disk(&d, "docs/a.md", bad).is_err(), "{bad}");
        }
        assert!(rename_on_disk(&d, "docs/a.md", "b.md").is_err());
        assert_eq!(std::fs::read_to_string(d.join("docs/b.md")).unwrap(), "b");
        assert_eq!(rename_on_disk(&d, "docs/a.md", "c.md").unwrap(), "docs/c.md");
        assert!(d.join("docs/c.md").is_file());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn something_new_never_overwrites_or_leaves_the_folder() {
        let d = std::env::temp_dir().join(format!("fastedit-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::write(d.join("docs/a.md"), "a").unwrap();
        assert_eq!(new_path(&d, "docs", "b.md"), "docs/b.md");
        assert_eq!(new_path(&d, "docs/a.md", "b.md"), "docs/b.md");
        assert_eq!(new_path(&d, "", "b.md"), "b.md");
        for bad in ["", ".", "..", "../c.md"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(create_on_disk(&d, "docs/a.md", false).is_err());
        assert!(create_on_disk(&d, "docs", true).is_err());
        assert_eq!(std::fs::read_to_string(d.join("docs/a.md")).unwrap(), "a");
        create_on_disk(&d, "docs/b.md", false).unwrap();
        create_on_disk(&d, "docs/sub", true).unwrap();
        assert!(d.join("docs/b.md").is_file() && d.join("docs/sub").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_uri_cannot_break_out_of_the_quotes() {
        assert_eq!(file_uri(Path::new("/a b/it's].md")), "file:///a%20b/it%27s%5D.md");
    }

    #[test]
    fn themes_and_their_indexes_agree() {
        for (i, t) in THEMES.iter().enumerate() {
            assert_eq!(theme_index(t), i as i32);
            assert_eq!(theme_name(i as i32), *t);
        }
        assert_eq!(theme_index("bogus"), 0);
    }

    #[test]
    fn locale_code_drops_encoding_fallbacks_and_modifier() {
        assert_eq!(locale_code("pt_BR:en"), "pt_BR");
        assert_eq!(locale_code("pt_BR.UTF-8"), "pt_BR");
        assert_eq!(locale_code("pt_BR@euro"), "pt_BR");
        assert_eq!(locale_code("C"), "C");
    }

    #[test]
    fn slint_keys_map_to_editor_keys_and_shift_tab_implies_shift() {
        assert_eq!(
            special_key(&String::from(char::from(SlintKey::LeftArrow))),
            Some((Key::Left, false))
        );
        assert_eq!(
            special_key(&String::from(char::from(SlintKey::Backtab))),
            Some((Key::Tab, true))
        );
        assert_eq!(
            special_key(&String::from(char::from(SlintKey::Return))),
            Some((Key::Enter, false))
        );
        // Text is not a key: it goes to the hidden input.
        assert_eq!(special_key("a"), None);
        assert_eq!(special_key("ab"), None);
        assert_eq!(special_key(""), None);
    }

    #[test]
    fn only_a_one_line_selection_fills_the_find_box() {
        assert_eq!(find_seed("two words"), Some("two words"));
        assert_eq!(find_seed("a whole line\n"), Some("a whole line"));
        assert_eq!(find_seed("a\nb"), None);
        assert_eq!(find_seed("\n"), None);
    }

    #[test]
    fn ctrl_letters_arrive_as_a_letter_or_as_a_control_code() {
        assert_eq!(ctrl_letter("v"), Some('v'));
        assert_eq!(ctrl_letter("V"), Some('v'));
        assert_eq!(ctrl_letter("\u{1}"), Some('a'));
        assert_eq!(ctrl_letter("\u{1a}"), Some('z'));
        assert_eq!(ctrl_letter("1"), None);
        assert_eq!(ctrl_letter("ab"), None);
        // A modifier on its own is not a letter.
        for key in [SlintKey::Shift, SlintKey::Control, SlintKey::ControlR, SlintKey::Meta] {
            assert_eq!(ctrl_letter(&String::from(char::from(key))), None);
        }
    }

    #[test]
    fn a_project_key_is_stable_and_a_plain_name() {
        let key = project_key(Path::new("/home/a/notes"));
        assert_eq!(key, project_key(Path::new("/home/a/notes")));
        assert_ne!(key, project_key(Path::new("/home/a/notes2")));
        assert_eq!(key.len(), 16);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        // Fixed value: a different key after an update would open a second window for a folder that is already open.
        assert_eq!(project_key(Path::new("")), "cbf29ce484222325");
    }

    #[test]
    fn tabs_with_the_same_name_show_their_folder() {
        let paths = [
            Some(Path::new("/p/a/mod.rs")),
            Some(Path::new("/p/b/mod.rs")),
            Some(Path::new("/p/note.md")),
            None,
        ];
        assert_eq!(tab_names(&paths, None), ["a/mod.rs", "b/mod.rs", "note.md", ""]);
        assert_eq!(
            tab_names(&paths, Some(Path::new("/p/a"))),
            ["mod.rs", "b/mod.rs", "note.md", ""]
        );
    }

    #[test]
    fn zoom_keys_change_the_size_within_the_limits() {
        assert_eq!(zoomed("=", 14), Some(15));
        assert_eq!(zoomed("+", 32), Some(32));
        assert_eq!(zoomed("-", 9), Some(9));
        assert_eq!(zoomed("0", 22), Some(14));
        assert_eq!(zoomed("s", 14), None);
    }

    #[test]
    fn long_names_are_cut_in_the_middle_and_short_ones_are_left_alone() {
        assert_eq!(shorten("notes.md"), "notes.md");
        let whole = "x".repeat(TAB_CHARS);
        assert_eq!(shorten(&whole), whole);
        let s = shorten("a-very-long-file-name-that-keeps-going.markdown");
        assert_eq!(s, "a-very-long-file-name-...oing.markdown");
        assert_eq!(s.chars().count(), TAB_CHARS + 3);
        // Counted in characters, not bytes: accents never split.
        assert_eq!(shorten(&"ação-".repeat(10)).chars().count(), TAB_CHARS + 3);
    }

    #[test]
    fn digits_are_grouped_by_three() {
        for (n, shown) in [
            (999, "999"),
            (1000, "1.000"),
            (100_000, "100.000"),
            (1_234_007, "1.234.007"),
        ] {
            assert_eq!(grouped(n, "."), shown);
        }
    }

    #[test]
    fn the_home_folder_is_written_as_a_tilde() {
        let home = Some(Path::new("/home/ana"));
        assert_eq!(tilde(Path::new("/home/ana/notes/a.md"), home), "~/notes/a.md");
        assert_eq!(tilde(Path::new("/home/ana"), home), "~");
        assert_eq!(tilde(Path::new("/home/anabel/a.md"), home), "/home/anabel/a.md");
        assert_eq!(tilde(Path::new("/etc/hosts"), None), "/etc/hosts");
    }

    #[test]
    fn the_exported_page_is_narrow_only_when_asked() {
        assert!(!export_css(None).contains("margin:0 auto"));
        assert!(export_css(Some(80)).contains("body{max-width:40em;margin:0 auto}"));
        assert!(export_css(Some(95)).contains("body{max-width:47.5em;margin:0 auto}"));
    }

    #[test]
    fn rel_path_is_below_the_root_with_slashes_or_none() {
        let root = canonical(Path::new("/tmp"));
        assert_eq!(rel_path(&root, &root.join("a/b.md")), Some("a/b.md".into()));
        assert_eq!(rel_path(&root, Path::new("/etc/hosts")), None);
    }
}
