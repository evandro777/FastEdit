use code_edit_slint::code_edit::format::FormatError;
use code_edit_slint::keys::{Clipboard, KeyOutcome, ctrl_letter, handle_key, special_key};
use fastedit_core::{
    buffer::{Stats, selection_stats, stats, words},
    complete,
    doc::{AutoFormat, DiskVersion, Doc, OpenError, SaveError, Tabs, file_name, read_text},
    editor::{Editor, FrameOpts, Key, MarkdownEditing, Mods, Rect, RowSpan, Step, Whitespace, split_emoji},
    editorconfig,
    highlight::{self, Role},
    html,
    lint::{self, Problem},
    markdown,
    project::{self, Hit, Project, TreeStep},
    settings::{FONT_SIZES, Recent, Recovery, Session, SessionLock, Settings},
    syntax::Syntax,
};
use slint::winit_030::{
    EventResult, WinitWindowAccessor,
    winit::{
        event::{ElementState, WindowEvent as WinitWindowEvent},
        keyboard::{Key as WinitKey, KeyCode, ModifiersState, NamedKey, PhysicalKey},
    },
};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, VecModel, platform::Key as SlintKey};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

slint::include_modules!();

mod compare;
mod desktop;
mod disk;
#[cfg(debug_assertions)]
mod fixtures;
mod git;
mod instance;
mod mdview;
mod prefs;
mod quick;
mod routing;
mod spelling;
mod switcher;
mod system;
mod tree;
mod watch;

use system::{emoji_family, mono_families, monospace_family, portal_setting, show_in_files, spawn_reaped, write_page};

use disk::{DiskIssue, apply_disk_probe, probe_disk, reload_recovered, update_disk_notice};
use mdview::{SYNTAX, image_path, refresh_view};
use quick::{
    command_id, grep_open, grep_run, grep_start, headings_list, headings_open, open_heading, open_hit, problems_list,
    problems_open, quick_open, quick_search, requery, show_hits, types_list, types_open,
};
use routing::{file_args, keep_unforwarded, route_arguments};
use tree::{ask_delete, ask_new, ask_rename, create_row, rename_row, trash_row, trashed, tree_clicked, tree_step};

/// Rows kept above and below the ones in view, so a fast scroll never shows an undrawn row.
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
    ForwardedOpen(String, UnixStream),
    OpenExisting(String, UnixStream),
    /// The answer to the search in all files numbered `generation`.
    Found {
        generation: u64,
        hits: Vec<Hit>,
    },
    DiskChanged(Vec<u64>),
    /// The dictionaries of load number `wanted`.
    Speller {
        wanted: u64,
        speller: Arc<fastedit_core::spell::Speller>,
    },
    /// The words of document `doc` at `revision` that no dictionary has.
    Spelled {
        doc: u64,
        revision: u64,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        found: Vec<Problem>,
    },
    DiskProbe(watch::Request, watch::Outcome),
    /// The status of the project's repository, asked for as number `generation`.
    GitStatus {
        generation: u64,
        result: Result<(Vec<fastedit_core::git::Change>, String), git::GitError>,
    },
    /// A stage, unstage, discard or commit finished.
    GitDone {
        committed: bool,
        result: Result<(), git::GitError>,
    },
    /// The diff of `rel`, staged or not.
    GitDiff {
        rel: String,
        staged: bool,
        /// The old and the new text.
        result: Result<(String, String), git::GitError>,
    },
    /// A file picked to compare the open tab with.
    PickedCompare(PathBuf),
    /// The old editor of a compare had time to take its text.
    CompareLoaded,
    /// The Trash finished with `path` (`rel` below the project root).
    Trashed {
        path: PathBuf,
        rel: String,
        result: Result<(), String>,
    },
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
    /// Throwing away the changes of this file (its path below the project).
    Discard(String),
    /// Exporting this document as HTML: the answer says what to do with its images.
    Export(u64),
}

#[derive(Default)]
struct App {
    tabs: Tabs,
    switcher: switcher::Switcher,
    watcher: Option<watch::Watcher>,
    disk_issues: HashMap<u64, (DiskIssue, bool)>,
    project: Option<Project>,
    git: git::State,
    /// The socket a window without a folder is found by, for a start with no arguments (`desktop.rs`).
    loose: Option<String>,
    existing_listener: Option<String>,
    wayland_activation: std::cell::OnceCell<Option<instance::WaylandActivation>>,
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
    /// What the next scan leaves out, from Preferences.
    scan_rules: project::ScanRules,
    /// The rules changed while a scan was running: it is read once more.
    rescan: bool,
    /// What the command list shows now: the menu item each row runs.
    commands: Vec<BarItem>,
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
    session_lock: Option<SessionLock>,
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
    spelling: spelling::Spelling,
    /// Where each row of the problems list is in the text.
    problem_at: Vec<usize>,
    /// Where each row of "Go to heading" is: a byte of the text, or a block of the Markdown view.
    heading_at: Vec<usize>,
    /// The tree row the name dialog is about: what is renamed, or the row something new was asked on.
    renaming: String,
    /// What that dialog makes: 0 nothing (a rename), 1 a file, 2 a folder.
    creating: i32,
    /// The editor that shows the old text of a compare (one slot), and which compare its text is: tab, pair, generation.
    left: Option<Rc<code_edit_slint::host::Host>>,
    left_for: Option<(u64, String, u64)>,
    /// What the old editor was last told about how to draw: ligatures, the four whitespace marks, the tab width.
    left_look: Option<(bool, [bool; 4], usize)>,
    /// The old editor was just given its text and has not reset its scroll yet: the file's editor leads until then.
    compare_loading: bool,
    /// The scroll of the file's editor and of the old one as the compare last left them.
    compare_synced: (f32, f32),
    /// The file chosen as the left side of a compare, until a second one is picked.
    compare_mark: Option<compare::Mark>,
}

fn record(app: &mut App, step: Step) {
    if let Some(steps) = &mut app.recording {
        steps.push(step);
    }
}

/// Edit → Format document. A macro records it only when it worked.
fn format_document(app: &mut App, ui: &Main) {
    let Some(doc) = app.tabs.active() else { return };
    let tr = ui.global::<Tr>();
    match doc.editor.format_document() {
        Ok(()) => {
            record(app, Step::Action("format".into()));
            edited(app, ui);
        }
        Err(FormatError::Invalid(p)) => notice(ui, tr.invoke_format_invalid(p.detail.into())),
        Err(FormatError::Unsafe) => notice(ui, tr.invoke_format_unsafe()),
        Err(FormatError::TooBig) => notice(ui, tr.invoke_format_too_big()),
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
    key_hash(root.as_os_str().as_encoded_bytes().iter().copied())
}

fn key_hash(bytes: impl IntoIterator<Item = u8>) -> String {
    let hash = bytes.into_iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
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

fn keep_command(id: &str) {
    #[cfg(debug_assertions)]
    if fixtures::mode().is_some() {
        return;
    }
    Recent::add_command(id);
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

/// The preferences that change how text is drawn; the compare's old editor takes the same ones.
fn look(ui: &Main) -> (bool, Whitespace) {
    let whitespace = Whitespace {
        leading: ui.get_show_leading(),
        inner: ui.get_show_inner(),
        trailing: ui.get_show_trailing(),
        newlines: ui.get_show_newlines(),
    };
    (ui.get_ligatures(), whitespace)
}

/// Pushes what the editor holds into the window: the row count, the colored rows in view, the selection and the caret.
/// Runs after every edit and every change of width or scroll position. `problems` must fit the text as it is now.
fn show(ui: &Main, editor: &mut Editor, path: Option<&Path>, problems: [&[Problem]; 2]) {
    let (ligatures, whitespace) = look(ui);
    let opts = FrameOpts {
        ligatures,
        whitespace,
        // One row a line while comparing: the old text is level with the editor by lines.
        wrap: ui.get_wrap() && !ui.get_comparing(),
        line_numbers: ui.get_line_numbers(),
        finding: ui.get_find_open(),
    };
    let first = ui.get_first_row().max(0) as usize;
    let f = editor.frame(first, ui.get_visible_rows().max(0) as usize, &opts);
    let (from, to) = (f.from, f.to);
    let span = |s: RowSpan| Span {
        row: s.row as i32,
        col: s.col as i32,
        text: s.text.into(),
        role: s.role as i32,
        emoji: s.emoji,
    };
    let rect = |r: Rect| SelRect {
        row: r.row as i32,
        col: r.col as i32,
        len: r.len as i32,
    };
    let rects = |list: Vec<Rect>| model(list.into_iter().map(rect).collect());
    ui.set_total_rows(f.total_rows as i32);
    ui.set_max_cols(f.max_cols as i32);
    ui.set_spans(model(f.spans.into_iter().map(span).collect()));
    ui.set_marks(model(f.marks.into_iter().map(span).collect()));
    ui.set_tab_marks(rects(f.tabs));
    ui.set_brackets(rects(f.brackets));
    ui.set_matches(rects(f.matches));
    ui.set_selection(rects(f.selection));
    ui.set_has_selection(editor.buf.selection().is_some());
    ui.set_carets(rects(f.carets));
    ui.set_gutter_rows(model(
        f.gutter
            .into_iter()
            .map(|(row, line)| GutterRow {
                row: row as i32,
                line: line as i32,
            })
            .collect(),
    ));
    ui.set_gutter_digits(f.gutter_digits as i32);
    ui.set_caret_row(f.caret_row as i32);
    ui.set_caret_col(f.caret_col as i32);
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
    // shortcut: one stat per link in view at every redraw, cache them when a profile shows it.
    let links = path.map(|p| (p, editor.local_links(from, to)));
    let wrapped = editor.wrapped();
    let sel_rects = |range| editor.rects(range, from, to).map(rect);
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
        .into_iter()
        .flatten()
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
    // The text may have moved under the pointer; the next move finds the link again.
    ui.set_hovered(model(Vec::new()));
}

/// Writes down the files of the project as soon as they change: a killed session would otherwise lose them.
fn keep_session(app: &mut App) {
    let Some(owner) = app.session_lock.as_ref().filter(|_| app.restore) else {
        return;
    };
    let mut now = Session::of(&app.tabs);
    now.keep(&mut app.skipped);
    if now != app.session {
        owner.save(&now);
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
    let root = app.project.as_ref().map(|p| p.root.as_path());
    let tabs: Vec<TabInfo> = tab_names(&paths, root)
        .into_iter()
        .zip(docs)
        .map(|(title, d)| TabInfo {
            // A git diff has no path to name it by.
            title: d.diff.as_deref().map_or(title.clone(), shorten).into(),
            path: d
                .path
                .as_deref()
                .map(|p| tilde(p, home.as_deref()))
                .unwrap_or_default()
                .into(),
            relative: d
                .path
                .as_deref()
                .and_then(|p| p.strip_prefix(root?).ok())
                .map(|p| p.display().to_string())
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
    ui.set_can_compare(app.tabs.active().is_some_and(|d| d.compare.is_some()));
    // Preview covers the editor, so the old text waits for it to go.
    ui.set_comparing(
        app.tabs
            .active()
            .is_some_and(|d| d.compare.is_some() && d.compare_shown && !d.view),
    );
    ui.set_spell_file(app.tabs.active().is_some_and(|d| !d.spell_off));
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
        ui.set_formattable(doc.editor.formattable());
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

fn mark_active_file(app: &App, ui: &Main) {
    let relative = app
        .tabs
        .docs()
        .get(app.tabs.active_index())
        .and_then(|d| d.path.as_deref())
        .and_then(|path| rel_path(&app.project.as_ref()?.root, path));
    ui.set_active_file(relative.unwrap_or_default().into());
}

/// Rebuilds the visible rows after the project or its Git badges change.
fn refresh_tree(app: &mut App, ui: &Main) {
    mark_active_file(app, ui);
    let Some(p) = &app.project else {
        ui.set_has_project(false);
        ui.set_tree(model(Vec::new()));
        return;
    };
    let rows: Vec<TreeItem> = p
        .rows()
        .into_iter()
        .map(|r| TreeItem {
            kind: project::file_kind(&r.name),
            badge: if r.is_dir { "" } else { git::badge(app, &r.rel) }.into(),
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
            let on = checked(ui, doc);
            if !on {
                (doc.problems, doc.linted) = (Vec::new(), None);
            }
            let current = on && doc.linted == Some(doc.lint_key());
            let stale_compare = doc.compare.is_some() && !doc.compare_current();
            if (on && !current) || spelling::pending(&app.spelling, doc) || stale_compare {
                // Never on the key itself; started again by each one, so it waits for a pause.
                let weak = ui.as_weak();
                app.lint_timer.start(slint::TimerMode::SingleShot, LINT_DELAY, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_lint_due();
                    }
                });
            }
            // The count stays while the new one is on its way; the message of the caret's line does not.
            ui.set_lint_count((doc.problems.len() + doc.spelling.len()) as i32);
            // The fields by name: `show` borrows the editor beside them mutably.
            let linted: &[Problem] = if current { &doc.problems } else { &[] };
            let spelled = doc.spelled == Some(doc.editor.buf.revision());
            let spelling: &[Problem] = if spelled { &doc.spelling } else { &[] };
            show(ui, &mut doc.editor, doc.path.as_deref(), [linted, spelling]);
            let line = doc.editor.buf.line_range(doc.editor.buf.cursor());
            let here = linted
                .iter()
                .chain(spelling)
                .find(|p| line.contains(&p.range.start) || p.range.start == line.start);
            let message = here.map(|p| lint_text(ui, &doc.syntax_error, p));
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
    compare::frame(app, ui);
}

/// Whether Preferences have the open text checked while it is typed.
fn checked(ui: &Main, doc: &Doc) -> bool {
    match doc.syntax() {
        Some(Syntax::Json) => ui.get_check_json(),
        Some(Syntax::Xml) => ui.get_check_xml(),
        Some(Syntax::Toml) => ui.get_check_toml(),
        Some(Syntax::Yaml) => ui.get_check_yaml(),
        None => ui.get_markdown_lint() && doc.is_markdown(),
    }
}

fn lint_text(ui: &Main, syntax_error: &str, p: &Problem) -> String {
    let message = ui.global::<Tr>().invoke_lint(p.rule.into());
    match p.rule {
        lint::SYNTAX => syntax_error.to_string(),
        0 | lint::SPELL => message.to_string(),
        rule => format!("MD{rule:03} {message}"),
    }
}

/// Shows what the lint says about the mark at a visual row and column, or hides it.
fn hover_lint(ui: &Main, doc: &Doc, row: usize, col: usize) {
    let wrapped = doc.editor.wrapped();
    let inside = row < wrapped.total_rows();
    let linted = doc.linted == Some(doc.lint_key());
    // A messy file has thousands of problems and the pointer moves often: only this row's are measured.
    let bytes = wrapped.rows(row, row + 1).next().map_or(0..0, |r| r.bytes);
    let near = |p: &&Problem| inside && p.range.start <= bytes.end && p.range.end >= bytes.start;
    let lint: &[Problem] = if linted { &doc.problems } else { &[] };
    let found = lint.iter().chain(doc.spelling_now()).filter(near).find_map(|p| {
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
        ui.set_lint_tip(lint_text(ui, &doc.syntax_error, p).into());
    } else {
        ui.set_lint_tip("".into());
    }
}

/// A link target as a file name: Markdown writes a space as `%20`.
fn decoded(url: &str) -> std::borrow::Cow<'_, str> {
    percent_encoding::percent_decode_str(url).decode_utf8_lossy()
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
    refresh_tree(app, ui);
    refresh_document(app, ui);
}

fn refresh_document(app: &mut App, ui: &Main) {
    app.switcher.update(&app.tabs, ui);
    refresh_bars(app, ui);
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
            let (weak, y, blocks) = (ui.as_weak(), doc.preview_scroll, ui.get_view_blocks());
            slint::Timer::single_shot(Duration::from_millis(30), move || {
                if let Some(ui) = weak.upgrade()
                    && ui.get_view_blocks() == blocks
                {
                    ui.invoke_preview_scroll_to(y);
                }
            });
        }
    }
}

/// Shows the tab that was just chosen, scrolled where it was left.
fn arrive(app: &mut App, ui: &Main) {
    mark_active_file(app, ui);
    refresh_document(app, ui);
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
        } else if doc.editor.buf.read_only && doc.diff.is_none() {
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
                && p.reveal(&rel)
            {
                refresh_tree(app, ui);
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

fn pick_compare(weak: slint::Weak<Main>, dir: Option<PathBuf>) {
    std::thread::spawn(move || {
        if let Some(path) = dialog_dir(dir).pick_file() {
            post(&weak, Event::PickedCompare(path));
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
        // A save is what changes `git status`.
        git::refresh(app, &ui.as_weak());
    }
}

/// Tells every tab what Preferences say now; call it before anything that saves.
fn set_auto_format(app: &mut App, ui: &Main) {
    let on = AutoFormat {
        markdown: ui.get_markdown_format(),
        json: ui.get_format_json(),
        xml: ui.get_format_xml(),
    };
    for i in 0..app.tabs.docs().len() {
        if let Some(doc) = app.tabs.doc_mut(i) {
            doc.auto_format = on;
        }
    }
}

/// Saves the document `id`. Says why in the notice when it cannot.
fn save_doc(app: &mut App, ui: &Main, id: u64) -> Saved {
    set_auto_format(app, ui);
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
    Discard(String),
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
        (Pending::Discard(rel), 2) => Answer::Discard(rel),
        (Pending::CloseTab(id), 1) => Answer::Close(id),
        (Pending::CloseTab(id), 2) => Answer::SaveAndClose(id),
        (Pending::CloseWindow, 1) => Answer::Quit,
        (Pending::CloseWindow, 2) => Answer::SaveAllAndQuit,
        // Every kind is named, so a new question does not compile until its buttons are decided.
        (
            Pending::Nothing
            | Pending::OpenTail(_)
            | Pending::Trash(_)
            | Pending::Discard(_)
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
        Answer::Trash(rel) => trash_row(app, weak, &rel),
        Answer::Discard(rel) => git::run(app, weak, git::Action::Discard(rel)),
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
    set_auto_format(app, ui);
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

/// Opens `dir` as this window's project, or launches it separately if this window already has a project.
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

/// Becomes the window for `root`, or returns true if it told an existing window to show itself.
fn claim_project(weak: &slint::Weak<Main>, root: &Path) -> bool {
    if desktop::wayland_session() {
        return false;
    }
    let weak = weak.clone();
    instance::claim_keyed(&project_key(root), "show", move |command| {
        post(&weak, Event::Command(command))
    })
}

/// Lets a start with no arguments find this window. Asks again once if the window is not there yet.
fn listen_while_loose(weak: slint::Weak<Main>, app: Rc<RefCell<App>>, tries: u8) {
    slint::Timer::single_shot(Duration::from_millis(200), move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some(key) = desktop::window_key(ui.window()) else {
            if tries > 1 {
                listen_while_loose(weak, app, tries - 1);
            }
            return;
        };
        listen_for_existing(&weak, &app, &key);
        if app.borrow().project.is_some() {
            return;
        }
        let weak = weak.clone();
        if !instance::claim_keyed(&key, "new", move |command| post(&weak, Event::Command(command))) {
            app.borrow_mut().loose = Some(key);
        }
    });
}

fn listen_for_existing(weak: &slint::Weak<Main>, app: &RefCell<App>, key: &str) {
    let key = format!("e{key}");
    let weak = weak.clone();
    if !instance::claim_keyed_with_reply(&key, "probe", move |command, reply| {
        if let Some(path) = command.strip_prefix("existing open ") {
            post(&weak, Event::OpenExisting(path.to_owned(), reply));
        } else if command.starts_with("activate ") || command == "activate" {
            post(&weak, Event::Command(command));
        }
    }) {
        app.borrow_mut().existing_listener = Some(key);
    }
}

fn stop_being_loose(app: &mut App) {
    if let Some(key) = app.loose.take() {
        instance::release_keyed(&key);
    }
}

fn new_file(app: &mut App, ui: &Main) {
    remember_scroll(app, ui);
    let doc = Doc::untitled(app.cols);
    app.tabs.add(doc);
    arrive(app, ui);
}

/// Lists the folder's files on a thread; the project appears when it is done.
fn start_scan(weak: &slint::Weak<Main>, root: PathBuf, app: &mut App, ui: &Main) {
    // The folder shows at once (its name and an empty tree) so the window answers while a big one is read.
    remember_scroll(app, ui);
    stop_being_loose(app);
    app.project = Some(Project::new(root.clone(), Vec::new()));
    if app.keep_recent {
        Recent::add(&root, true);
    }
    app.session_lock = SessionLock::acquire(project_key(&root));
    if let Some(owner) = app.session_lock.as_ref().filter(|_| app.restore) {
        // Read before the first refresh, which would write what is open now over it.
        app.session = owner.load();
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
    let rules = app.scan_rules.clone();
    std::thread::spawn(move || {
        let files = project::scan_files(&root, &rules);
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
        Event::Speller { wanted, speller } => spelling::loaded(app, ui, wanted, speller),
        Event::Spelled {
            doc,
            revision,
            cancel,
            found,
        } => spelling::checked_text(app, ui, doc, revision, &cancel, found),
        Event::PickedFile(path) => open_path(app, ui, &path),
        Event::PickedCompare(path) => compare::with_file(app, ui, path),
        Event::CompareLoaded => compare::loaded(app, ui),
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
        Event::Trashed { path, rel, result } => trashed(app, ui, &path, &rel, result),
        Event::GitStatus { generation, result } => git::status_arrived(app, ui, generation, result),
        Event::GitDone { committed, result } => git::done(app, ui, weak, committed, result),
        Event::GitDiff { rel, staged, result } => git::diff_arrived(app, ui, &rel, staged, result),
        Event::Exported { path, error } => {
            let (tr, name) = (ui.global::<Tr>(), file_name(&path).into());
            match error {
                None => toned(ui, 2, tr.invoke_exported(name)),
                Some(why) => notice(ui, tr.invoke_export_failed(name, why.into())),
            }
        }
        Event::SaveAs { doc, path, close_after } => {
            set_auto_format(app, ui);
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
        Event::Rescan => {
            spelling::reload_words(app);
            refresh_editor(app, ui);
            scan_again(app, weak);
            git::refresh(app, weak);
        }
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
                git::refresh(app, weak);
                spelling::reload_words(app);
                refresh_editor(app, ui);
            }
            if std::mem::take(&mut app.rescan) {
                scan_again(app, weak);
            }
        }
        Event::Found { generation, hits } => {
            if app.grep_generation.load(Ordering::Relaxed) == generation {
                ui.set_quick_searching(false);
                show_hits(app, ui, hits);
            }
        }
        Event::Command(command) => {
            if let Some(token) = command
                .strip_prefix("activate ")
                .or_else(|| (command == "activate").then_some(""))
            {
                instance::raise_forwarded(ui.window(), token, &app.wayland_activation);
                return;
            }
            if let Some(path) = command.strip_prefix("open ") {
                open_named(app, ui, Path::new(path));
            } else if command == "new" && app.project.is_none() {
                new_file(app, ui);
            }
            instance::raise(ui.window());
        }
        Event::ForwardedOpen(command, mut reply) => {
            let path = command.strip_prefix("open ");
            let accepted = app.project.is_none() && (path.is_some() || command == "new");
            // Accept before reading the file. Later commands wait for this handler on the UI thread.
            if reply.write_all(&[u8::from(accepted)]).is_err() || !accepted {
                return;
            }
            if let Some(path) = path {
                open_named(app, ui, Path::new(path));
            } else {
                new_file(app, ui);
            }
        }
        Event::OpenExisting(path, mut reply) => {
            let path = Path::new(&path);
            let tab = app.tabs.position_of(path, None);
            // A caller that has already timed out may have sent the file to another window.
            if reply.write_all(&[u8::from(tab.is_some())]).is_ok()
                && let Some(tab) = tab
            {
                activate(app, ui, tab);
            }
        }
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
    let wayland = desktop::wayland_session();
    let xwayland = desktop::use_xwayland();
    let wayland_prefix = wayland.then(desktop::wayland_socket_prefix).flatten();
    let native_wayland_prefix = wayland_prefix.as_deref().filter(|_| !fixture_run && !xwayland);
    // Give a competing launch time to publish its listener without waiting forever on a stalled startup.
    let startup_lock = native_wayland_prefix.and_then(instance::startup_lock);
    let (folder, mut files) = if fixture_run {
        (None, Vec::new())
    } else {
        match route_arguments(&args, wayland, xwayland, wayland_prefix.as_deref()) {
            Some(routed) => routed,
            None => return,
        }
    };
    // Forced so the 100 MB GL renderer is never pulled in by accident.
    let mut backend = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into());
    if xwayland {
        use slint::winit_030::winit::{event_loop::EventLoop, platform::x11::EventLoopBuilderExtX11};
        let mut event_loop = EventLoop::with_user_event();
        event_loop.with_x11();
        backend = backend.with_winit_event_loop_builder(event_loop);
    }
    backend.select().expect("cannot start the Slint software renderer");

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut settings = Settings::load();
    // The "many" fixture shows line numbers. Set on the stored value too, so no save is triggered for it.
    #[cfg(debug_assertions)]
    if fixture == Some(2) {
        settings.line_numbers = true;
    }
    let ui = Main::new().unwrap();
    let weak = ui.as_weak();
    // shortcut: a chosen font that was uninstalled falls back to Slint's default, not the system monospace; upgrade
    // by checking it against `mono_families()` here if that ever bites.
    // Two fontconfig runs of ~35 ms each: side by side, not one after the other, before the window shows.
    let (family, emoji) = std::thread::scope(|s| {
        let emoji = s.spawn(emoji_family);
        let family = if settings.font_family.is_empty() {
            monospace_family()
        } else {
            settings.font_family.clone()
        };
        (family, emoji.join().unwrap_or_default())
    });
    ui.set_font_family(family.into());
    ui.set_emoji_family(emoji.into());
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
    ui.set_spell_check(settings.spell_check);
    ui.set_check_json(settings.check_json);
    ui.set_check_xml(settings.check_xml);
    ui.set_check_toml(settings.check_toml);
    ui.set_check_yaml(settings.check_yaml);
    ui.set_markdown_format(settings.markdown_format.unwrap_or(settings.markdown_lint));
    ui.set_format_json(settings.format_json);
    ui.set_format_xml(settings.format_xml);
    ui.set_auto_reload(settings.auto_reload);
    ui.set_use_editorconfig(settings.editorconfig);
    // Before any file is opened.
    editorconfig::set_enabled(settings.editorconfig);
    ui.set_show_recent(settings.show_recent);
    ui.set_limit_width(settings.limit_width);
    ui.set_markdown_width(settings.markdown_width as i32);
    ui.set_limit_editor_width(settings.limit_editor_width);
    ui.set_max_file_mb(settings.max_file_mb as i32);
    ui.set_exclude(settings.exclude.as_str().into());
    ui.set_use_gitignore(settings.use_gitignore);
    select_language(&language(&settings));
    ui.set_language_index(LANGUAGES.iter().position(|l| *l == settings.language).unwrap_or(0) as i32);

    let app = Rc::new(RefCell::new(App {
        cols: 80,
        // The editor of a compare's old text: one slot, wired to its `HostedEditor`.
        left: Some(code_edit_slint::host!(&ui, 1)),
        spelling: spelling::Spelling::new(
            settings.spell_check,
            settings.spell_languages.clone(),
            settings.spell_tech,
        ),
        restore: settings.restore_tabs && !fixture_run,
        keep_recent: settings.show_recent && !fixture_run,
        scan_rules: project::ScanRules {
            exclude: settings.exclude.clone(),
            gitignore: settings.use_gitignore,
        },
        watcher: (!fixture_run)
            .then(|| watch::Watcher::start(weak.clone()))
            .and_then(Result::ok),
        ..App::default()
    }));
    wire_native_events(&ui, &app);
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
            if ui.get_quick_open() && ui.get_quick_mode() == QuickMode::Types {
                let query = a.types_query.clone();
                types_list(&mut a, &ui, &query);
            }
        }
    });
    let grammar_weak = weak.clone();
    fastedit_core::highlight::load_in_background(move || {
        let _ = grammar_weak.upgrade_in_event_loop(|ui| ui.invoke_grammars_ready());
    });

    spelling::reload(&mut app.borrow_mut(), &ui);

    // Claim the project socket where routing supports project reuse.
    {
        let mut a = app.borrow_mut();
        if let Some(dir) = &folder {
            if claim_project(&weak, dir) {
                let key = project_key(dir);
                keep_unforwarded(&mut files, |command| instance::send_keyed(&key, command));
                if files.is_empty() {
                    return;
                }
            } else {
                start_scan(&weak, dir.clone(), &mut a, &ui);
            }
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
        if !fixture_run && folder.is_none() && files.is_empty() && a.tabs.is_empty() {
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
    git::wire(&ui, &app);
    wire_search_and_dialogs(&ui, &app);
    run(&ui, &app, settings, fixture_run, native_wayland_prefix, startup_lock);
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
            // What to do once the state is no longer borrowed: both of these come back into Rust through `typed`.
            let clipboard = {
                let mut a = app.borrow_mut();
                let recording = a.recording.is_some();
                let Some(doc) = a.tabs.active() else { return false };
                let ed = &mut doc.editor;
                ed.set_by_lines(recording);
                let page_rows = ui.get_visible_rows().max(0) as usize;
                // Anything else is text: let it through to the hidden input, which hands it back as `typed`.
                let KeyOutcome::Used { step, clipboard } = handle_key(ed, &text, Mods { ctrl, shift, alt }, page_rows)
                else {
                    return false;
                };
                if let Some(step) = step {
                    record(&mut a, step);
                }
                edited(&mut a, &ui);
                clipboard
            };
            match clipboard {
                Some(Clipboard::Copy(s)) => ui.invoke_copy_text(s.into()),
                Some(Clipboard::Paste) => {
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
                "compare" => {
                    let dir = start_dir(&mut a);
                    pick_compare(weak.clone(), dir);
                }
                "format" => format_document(&mut a, &ui),
                name if spelling::action(&mut a, &ui, name) => {}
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
    ui.on_spell_menu({
        let (weak, app) = (weak.clone(), app.clone());
        move |row, col| {
            if let Ok(mut a) = app.try_borrow_mut() {
                spelling::open_menu(&mut a, &weak.unwrap(), row, col);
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
                a.spelling.pointer = (r, c);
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

fn wire_native_events(ui: &Main, app: &Rc<RefCell<App>>) {
    let (weak, app) = (ui.as_weak(), app.clone());
    let mut control = [false; 2];
    let mut modifiers = ModifiersState::empty();
    ui.window().on_winit_window_event(move |_, event| {
        let Some(ui) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        let switching = ui.get_switcher_tabs().row_count() > 0;
        match event {
            WinitWindowEvent::DroppedFile(path) => post(&weak, Event::DroppedPath(path.clone())),
            WinitWindowEvent::Focused(true) => post(&weak, Event::Rescan),
            WinitWindowEvent::Focused(false) => {
                control = [false; 2];
                modifiers = ModifiersState::empty();
                if switching {
                    app.borrow_mut().switcher.cancel(&ui);
                }
            }
            WinitWindowEvent::ModifiersChanged(value) => modifiers = value.state(),
            WinitWindowEvent::KeyboardInput {
                event, is_synthetic, ..
            } => {
                // Slint hides the synthetic flag, so drop the Alt events that follow a window-manager grab here.
                if *is_synthetic && event.logical_key == WinitKey::Named(NamedKey::Alt) {
                    ui.set_alt_armed(false);
                    return EventResult::PreventDefault;
                }
                let side = match event.physical_key {
                    PhysicalKey::Code(KeyCode::ControlLeft) => Some(0),
                    PhysicalKey::Code(KeyCode::ControlRight) => Some(1),
                    _ => None,
                };
                if let Some(side) = side {
                    if event.state == ElementState::Pressed {
                        control[side] = true;
                    } else if !is_synthetic {
                        control[side] = false;
                        if switching && control == [false; 2] {
                            switcher::finish(&mut app.borrow_mut(), &ui);
                        }
                    } else if switching {
                        return EventResult::PreventDefault;
                    }
                } else {
                    // Slint can drop keyboard focus when an editor's caret is clipped by scrolling.
                    if !is_synthetic && event.state == ElementState::Pressed {
                        if event.logical_key == WinitKey::Named(NamedKey::Tab)
                            && modifiers.control_key()
                            && !modifiers.alt_key()
                            && !modifiers.super_key()
                            && !ui.get_overlay_open()
                            && !ui.get_menu_active()
                        {
                            ui.invoke_app_key(
                                char::from(SlintKey::Tab).to_string().into(),
                                true,
                                modifiers.shift_key(),
                                false,
                            );
                            return EventResult::PreventDefault;
                        }
                        if switching && event.logical_key == WinitKey::Named(NamedKey::Escape) {
                            ui.invoke_app_key(char::from(SlintKey::Escape).to_string().into(), false, false, false);
                        }
                    }
                    if switching {
                        return EventResult::PreventDefault;
                    }
                }
            }
            WinitWindowEvent::MouseInput { .. }
            | WinitWindowEvent::MouseWheel { .. }
            | WinitWindowEvent::CursorMoved { .. }
            | WinitWindowEvent::Touch(_)
                if switching =>
            {
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        EventResult::Propagate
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
            if let Some(doc) = a.tabs.active()
                && checked(&ui, doc)
                // Spell check shares the timer: a lint that is still good is not run again.
                && doc.linted != Some(doc.lint_key())
            {
                relint(doc);
            }
            spelling::start(&mut a, &ui);
            let remade = a.tabs.active().is_some_and(|d| d.refresh_compare());
            refresh_editor(&mut a, &ui);
            if remade {
                compare::refreshed(&mut a, &ui);
            }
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
    ui.on_step_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |forward| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            remember_scroll(&mut a, &ui);
            a.tabs.step(forward);
            arrive(&mut a, &ui);
        }
    });
    ui.on_app_key({
        let (weak, app) = (weak.clone(), app.clone());
        move |text, ctrl, shift, alt| {
            let ui = weak.unwrap();
            let tab = match special_key(&text) {
                Some((Key::Tab, implied)) if ctrl && !alt => Some(!(shift || implied)),
                _ => None,
            };
            if let Some(forward) = tab {
                let mut a = app.borrow_mut();
                let App { switcher, tabs, .. } = &mut *a;
                switcher.cycle(tabs, &ui, forward);
                return true;
            }
            if ui.get_switcher_tabs().row_count() > 0 {
                if text.starts_with(char::from(SlintKey::Escape)) {
                    app.borrow_mut().switcher.cancel(&ui);
                }
                return true;
            }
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
            if let Some(size) = zoomed(&text, ui.get_text_size()) {
                // Dropped first: setting the size comes back through the settings and layout callbacks.
                drop(a);
                ui.set_text_size(size);
                return true;
            }
            match ctrl_letter(&text) {
                Some('e') if shift => problems_open(&mut a, &ui),
                Some('e') => quick_open(&mut a, &ui, ""),
                // JSON and XML only: in Markdown it goes on to the editor, which formats that.
                Some('i') if shift && a.tabs.active().is_some_and(|d| !d.view && d.editor.formattable()) => {
                    format_document(&mut a, &ui)
                }
                Some('p') if shift => quick_open(&mut a, &ui, ">"),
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
                Some('n') => new_file(&mut a, &ui),
                // Without Shift it goes on to the editor, where it is bold.
                Some('b') if shift => ui.set_sidebar_visible(!ui.get_sidebar_visible()),
                Some('m') if shift => {
                    // Dropped first, like the zoom: the setting comes back through a callback.
                    drop(a);
                    ui.set_menu_bar(!ui.get_menu_bar());
                }
                Some('m') => toggle_view(&mut a, &ui),
                Some('d') if shift => compare::toggle(&mut a, &ui),
                // Here, before the editor, so neither is ever part of a macro.
                Some('r') if shift => toggle_recording(&mut a, &ui),
                Some('l') if shift => ui.set_repeat_open(can_play(&mut a)),
                Some('g') if !shift => ask_goto(&mut a, &ui),
                Some('g') => git::open_panel(&mut a, &ui, &weak),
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
    ui.on_compare_mark({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if let Some(path) = a.project.as_ref().map(|p| p.root.join(rel.as_str())) {
                compare::mark(&mut a, &ui, compare::Mark::Path(path));
            }
        }
    });
    ui.on_compare_with({
        let (weak, app) = (weak.clone(), app.clone());
        move |rel| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if let Some(path) = a.project.as_ref().map(|p| p.root.join(rel.as_str())) {
                compare::against(&mut a, &ui, compare::Mark::Path(path));
            }
        }
    });
    ui.on_compare_mark_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if let Some(id) = a.tabs.docs().get(i as usize).map(|d| d.id) {
                compare::mark(&mut a, &ui, compare::Mark::Doc(id));
            }
        }
    });
    ui.on_compare_with_tab({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| {
            let (ui, mut a) = (weak.unwrap(), app.borrow_mut());
            if let Some(id) = a.tabs.docs().get(i as usize).map(|d| d.id) {
                compare::against(&mut a, &ui, compare::Mark::Doc(id));
            }
        }
    });
    ui.on_compare_scrolled({
        let (weak, app) = (weak.clone(), app.clone());
        // A scroll can come while an event is being handled: the next one picks it up.
        move || {
            if let Ok(mut a) = app.try_borrow_mut() {
                compare::scrolled(&mut a, &weak.unwrap());
            }
        }
    });
    ui.on_compare_take({
        let (weak, app) = (weak.clone(), app.clone());
        move |i| compare::take_change(&mut app.borrow_mut(), &weak.unwrap(), i as usize)
    });
    ui.on_compare_close({
        let (weak, app) = (weak.clone(), app.clone());
        move || compare::toggle(&mut app.borrow_mut(), &weak.unwrap())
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
    ui.on_show_tab_in_files({
        let app = app.clone();
        move |i| {
            let path = app
                .borrow()
                .tabs
                .docs()
                .get(i.max(0) as usize)
                .and_then(|d| d.path.clone());
            if let Some(path) = path {
                show_in_files(path);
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
            let ui = weak.unwrap();
            let active = ui.get_active_file();
            ui.get_tree()
                .iter()
                .position(|r| !r.is_dir && r.rel == active)
                .unwrap_or(0) as i32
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
            match ui.get_quick_mode() {
                QuickMode::Headings => headings_list(&mut a, &ui, &q),
                QuickMode::Types => types_list(&mut a, &ui, &q),
                QuickMode::Problems => problems_list(&mut a, &ui, &q),
                QuickMode::Lines => grep_start(&mut a, &ui, &q),
                // A ">" typed or deleted goes from one to the other.
                QuickMode::Files | QuickMode::Commands => quick_search(&mut a, &ui, &q),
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
            let Ok(i) = usize::try_from(i) else { return };
            match ui.get_quick_mode() {
                QuickMode::Headings => open_heading(&mut a, &ui, i),
                QuickMode::Types => {
                    if let Some(like) = a.types.get(i).cloned()
                        && let Some(doc) = a.tabs.active()
                    {
                        doc.set_type(&like);
                        refresh(&mut a, &ui);
                    }
                }
                QuickMode::Problems => {
                    if let Some(at) = a.problem_at.get(i).copied()
                        && let Some(doc) = a.tabs.active()
                    {
                        doc.view = false;
                        doc.editor.buf.set_cursor(at, false);
                        refresh(&mut a, &ui);
                        ui.invoke_reveal();
                    }
                }
                QuickMode::Lines => open_hit(&mut a, &ui, i),
                QuickMode::Commands => {
                    if let Some(command) = a.commands.get(i).cloned() {
                        keep_command(&command_id(&command));
                        let weak = ui.as_weak();
                        // Later: a command takes `app` again, and one that opens a box must do so after this one is
                        // gone and the editor has taken the keyboard back.
                        slint::Timer::single_shot(Duration::ZERO, move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.invoke_run_item(command);
                            }
                        });
                    }
                }
                QuickMode::Files => {
                    // A group header holds an empty path.
                    let Some(picked) = a.quick.get(i).filter(|p| !p.is_empty()).cloned() else {
                        return;
                    };
                    let path = match &a.project {
                        Some(p) if !Path::new(&picked).is_absolute() => p.root.join(&picked),
                        _ => PathBuf::from(&picked),
                    };
                    open_path(&mut a, &ui, &path);
                }
            }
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
fn run(
    ui: &Main,
    app: &Rc<RefCell<App>>,
    settings: Settings,
    fixture_run: bool,
    native_wayland_prefix: Option<&str>,
    startup_lock: Option<std::fs::File>,
) {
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
    if let Some(key) = native_wayland_prefix.and_then(desktop::wayland_window_key) {
        listen_for_existing(&ui.as_weak(), app, &key);
        let weak = ui.as_weak();
        if app.borrow().project.is_none()
            && !instance::claim_keyed_with_reply(&key, "new", move |command, reply| {
                if let Some(command) = command.strip_prefix("request ") {
                    post(&weak, Event::ForwardedOpen(command.to_owned(), reply));
                } else {
                    post(&weak, Event::Command(command));
                }
            })
        {
            app.borrow_mut().loose = Some(key);
        }
    } else if !fixture_run {
        listen_while_loose(ui.as_weak(), app.clone(), 2);
    }
    drop(startup_lock);
    slint::run_event_loop().unwrap();
    app.borrow_mut().wayland_activation.take();
    stop_being_loose(&mut app.borrow_mut());
    if let Some(key) = app.borrow_mut().existing_listener.take() {
        instance::release_keyed(&key);
    }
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
    let (tabs, cols) = (&mut app.tabs, app.cols);
    app.recovery.as_mut().map(|r| r.recover(tabs, cols)).unwrap_or_default()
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
    fn only_a_one_line_selection_fills_the_find_box() {
        assert_eq!(find_seed("two words"), Some("two words"));
        assert_eq!(find_seed("a whole line\n"), Some("a whole line"));
        assert_eq!(find_seed("a\nb"), None);
        assert_eq!(find_seed("\n"), None);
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
