//! User settings in one TOML file under the XDG data dir (`~/.local/share/FastEdit`).
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    doc::{Doc, Format, Recovered, Tabs},
    files::{create_private_dir, read_or_backup, write_atomic},
};

/// Folder name under the XDG data dir.
pub const APP_DIR: &str = "FastEdit";
pub const MIN_SIZE: (u32, u32) = (480, 420);
/// Upper bound for a hand-edited size; a huge value would fail at window creation.
pub const MAX_SIZE: u32 = 8192;
/// The text sizes Preferences offers; a hand-edited value outside them is brought back in.
pub const FONT_SIZES: (u32, u32) = (9, 32);
/// The tab widths Preferences offers.
pub const TAB_WIDTHS: (u32, u32) = (1, 16);
/// The narrowest and widest file tree; the divider keeps to the same lower bound.
pub const SIDEBAR_WIDTHS: (u32, u32) = (160, 600);
/// The limits for opening a file whole, in MB, that Preferences offers: the text is in memory more than once.
pub const FILE_MB: (u32, u32) = (1, 1024);
/// Each key costs time in proportion to the file: about 11 ms at 10 MB, 150 ms at 100 MB.
pub const DEFAULT_FILE_MB: u32 = 10;
/// The Markdown widths, in characters, that Preferences offers.
pub const MARKDOWN_WIDTHS: (u32, u32) = (20, 400);

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)] // older files keep loading when a field is added
pub struct Settings {
    /// "" follows the system locale; otherwise a gettext code such as "pt_BR".
    pub language: String,
    /// "" follows the system light/dark mode; otherwise "light" or "dark".
    pub theme: String,
    /// The window size in px, kept between `MIN_SIZE` and `MAX_SIZE`.
    pub width: u32,
    pub height: u32,
    /// Top-left of the normal (not maximized) window; `None` lets the window manager choose.
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
    /// Long lines continue on the next row instead of running off the edge.
    pub wrap: bool,
    /// Line numbers in a strip on the left of the text. Off by default: notes read better without them.
    pub line_numbers: bool,
    /// The size of the text in the editor, in px.
    pub font_size: u32,
    /// Columns of a tab stop and of one indent, for files whose `.editorconfig` says nothing.
    pub tab_width: u32,
    /// Tab inserts a real tab instead of spaces, for files that do not say which they use.
    pub indent_tabs: bool,
    /// The project's file tree is shown (Ctrl+Shift+B toggles it).
    pub sidebar: bool,
    /// The width of the file tree in px; dragging its divider changes it.
    pub sidebar_width: u32,
    /// A project window reopens the files it had open (`Session`).
    pub restore_tabs: bool,
    /// The File, Edit... menu bar is shown (Ctrl+Shift+M toggles it; the shortcuts work either way).
    pub menu_bar: bool,
    /// Markdown problems are marked while typing.
    pub markdown_lint: bool,
    /// A save fixes what the lint can. None only in a file from before it had its own switch: `normalize` then takes
    /// `markdown_lint`, which did both, so nobody who turned that off gets files rewritten.
    pub markdown_format: Option<bool>,
    /// Words no dictionary has are marked while typing (`spell`).
    pub spell_check: bool,
    /// The dictionaries to check with, as `pt_BR`. Empty is the system's language.
    pub spell_languages: Vec<String>,
    /// The built-in list of product and tool names is accepted too (`spell::TECH`).
    pub spell_tech: bool,
    /// A save re-indents JSON and XML.
    pub format_json: bool,
    pub format_xml: bool,
    /// Syntax errors in these are marked while typing.
    pub check_json: bool,
    pub check_xml: bool,
    pub check_toml: bool,
    pub check_yaml: bool,
    /// A tab without unsaved edits reloads when another program changes its file; off, the notice offers it.
    pub auto_reload: bool,
    /// A bigger file (in MB) is not opened whole; the window offers its last part, read-only.
    pub max_file_mb: u32,
    /// The editor's font; "" is the desktop's monospace font.
    pub font_family: String,
    /// Fonts that join symbols (`->`, `!=`) show them joined.
    pub ligatures: bool,
    /// Marks drawn for whitespace: before a line's text, inside it, after it, and its line break.
    pub show_leading: bool,
    pub show_inner: bool,
    pub show_trailing: bool,
    pub show_newlines: bool,
    /// `.editorconfig` files set the indent, line endings and what a save trims.
    pub editorconfig: bool,
    /// The screen with nothing open lists the recent files and folders (`Recent`).
    pub show_recent: bool,
    /// The Markdown view and the exported HTML stop at `markdown_width` instead of using the whole width.
    pub limit_width: bool,
    /// That width, in characters (about: the text is not monospace).
    pub markdown_width: u32,
    /// Markdown also wraps at `markdown_width` while it is edited, centered.
    pub limit_editor_width: bool,
    /// What the project leaves out, one `.gitignore` pattern per line (`project::ScanRules`).
    pub exclude: String,
    /// Leave out of the project what `.gitignore` lists.
    pub use_gitignore: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: String::new(),
            theme: String::new(),
            width: 1000,
            height: 700,
            x: None,
            y: None,
            maximized: false,
            wrap: true,
            line_numbers: false,
            font_size: 14,
            tab_width: 4,
            indent_tabs: false,
            sidebar: true,
            sidebar_width: 240,
            restore_tabs: true,
            menu_bar: true,
            markdown_lint: true,
            markdown_format: None,
            spell_check: false,
            spell_languages: Vec::new(),
            spell_tech: true,
            format_json: false,
            format_xml: false,
            check_json: true,
            check_xml: true,
            check_toml: true,
            check_yaml: true,
            auto_reload: true,
            max_file_mb: DEFAULT_FILE_MB,
            font_family: String::new(),
            ligatures: true,
            show_leading: false,
            show_inner: false,
            show_trailing: false,
            show_newlines: false,
            editorconfig: true,
            show_recent: true,
            limit_width: true,
            markdown_width: 80,
            limit_editor_width: false,
            exclude: crate::project::DEFAULT_EXCLUDE.into(),
            use_gitignore: true,
        }
    }
}

fn parse(text: &str) -> Result<Settings, toml::de::Error> {
    toml::from_str(text)
}

/// `None` without `XDG_DATA_HOME` or `HOME`: better no settings than a folder dropped in the current directory.
pub(crate) fn data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join(APP_DIR))
}

impl Settings {
    pub fn load() -> Self {
        data_dir().map_or_else(Self::default, |dir| Self::load_from(&dir))
    }

    fn load_from(dir: &Path) -> Self {
        // The file is hand-edited; a bad one is moved aside so the next save() must not overwrite what the user wrote.
        let mut s = read_or_backup(&dir.join("settings.toml"), |t| parse(t).map_err(|e| e.to_string())).0;
        s.normalize();
        s
    }

    fn normalize(&mut self) {
        self.markdown_format.get_or_insert(self.markdown_lint);
        if !matches!(self.theme.as_str(), "light" | "dark") {
            self.theme.clear();
        }
        self.width = self.width.clamp(MIN_SIZE.0, MAX_SIZE);
        self.height = self.height.clamp(MIN_SIZE.1, MAX_SIZE);
        self.font_size = self.font_size.clamp(FONT_SIZES.0, FONT_SIZES.1);
        self.tab_width = self.tab_width.clamp(TAB_WIDTHS.0, TAB_WIDTHS.1);
        self.sidebar_width = self.sidebar_width.clamp(SIDEBAR_WIDTHS.0, SIDEBAR_WIDTHS.1);
        self.max_file_mb = self.max_file_mb.clamp(FILE_MB.0, FILE_MB.1);
        self.markdown_width = self.markdown_width.clamp(MARKDOWN_WIDTHS.0, MARKDOWN_WIDTHS.1);
    }

    /// Sets `field` to `value` and returns true only when it differs, so callers save on a real change and the
    /// start-up notification of the UI never rewrites the file.
    pub fn change(field: &mut String, value: &str) -> bool {
        let differs = field != value;
        if differs {
            *field = value.into();
        }
        differs
    }

    /// Saves what this window changed since `base` over what is on disk now, so one window never undoes another's
    /// choice; `base` then catches up. Failures are reported on stderr; the app keeps working with what it has.
    pub fn save_changes(&self, base: &mut Self) {
        let Some(dir) = data_dir() else { return };
        if let Err(e) = self.save_changes_in(&dir, base) {
            eprintln!("cannot save settings to {}: {e}", dir.display());
        }
    }

    fn save_changes_in(&self, dir: &Path, base: &mut Self) -> std::io::Result<()> {
        // Windows share the file: without this, two saving at once drop one's change.
        let _lock = lock(dir, "settings.lock");
        let mut disk = Self::load_from(dir);
        // Every field is named, so a new one cannot be forgotten here.
        let Self {
            language,
            theme,
            width,
            height,
            x,
            y,
            maximized,
            wrap,
            line_numbers,
            font_size,
            tab_width,
            indent_tabs,
            sidebar,
            sidebar_width,
            restore_tabs,
            menu_bar,
            markdown_lint,
            markdown_format,
            spell_check,
            spell_languages,
            spell_tech,
            format_json,
            format_xml,
            check_json,
            check_xml,
            check_toml,
            check_yaml,
            auto_reload,
            max_file_mb,
            font_family,
            ligatures,
            show_leading,
            show_inner,
            show_trailing,
            show_newlines,
            editorconfig,
            show_recent,
            limit_width,
            markdown_width,
            limit_editor_width,
            exclude,
            use_gitignore,
        } = self;
        macro_rules! keep {
            ($($f:ident),*) => {$(
                if *$f != base.$f {
                    disk.$f = $f.clone();
                }
            )*};
        }
        keep!(
            language,
            theme,
            width,
            height,
            x,
            y,
            maximized,
            wrap,
            line_numbers,
            font_size,
            tab_width,
            indent_tabs,
            sidebar,
            sidebar_width,
            restore_tabs,
            menu_bar,
            markdown_lint,
            markdown_format,
            spell_check,
            spell_languages,
            spell_tech,
            format_json,
            format_xml,
            check_json,
            check_xml,
            check_toml,
            check_yaml,
            auto_reload,
            max_file_mb,
            font_family,
            ligatures,
            show_leading,
            show_inner,
            show_trailing,
            show_newlines,
            editorconfig,
            show_recent,
            limit_width,
            markdown_width,
            limit_editor_width,
            exclude,
            use_gitignore
        );
        disk.save_to(dir)?;
        *base = self.clone();
        Ok(())
    }

    fn save_to(&self, dir: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_atomic(&dir.join("settings.toml"), text)
    }
}

/// Held while a shared file is read and written back, so two processes cannot drop each other's change. Without it
/// (the folder cannot be made) the change still goes ahead.
fn lock(dir: &Path, name: &str) -> Option<std::fs::File> {
    create_private_dir(dir).ok()?;
    let file = std::fs::File::create(dir.join(name)).ok()?;
    file.lock().ok()?;
    Some(file)
}

/// How many files, folders and commands the recent lists keep.
pub const RECENT: usize = 5;

/// The files and folders opened last and the commands last picked in the command palette, newest first, in
/// `recent.toml`. Every change reads the file again, because there is one window per project.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Recent {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub commands: Vec<String>,
}

impl Recent {
    /// Puts the command `id` at the top of its list.
    pub fn add_command(id: &str) {
        if let Some(dir) = data_dir() {
            Self::add_command_in(&dir, id);
        }
    }

    fn add_command_in(dir: &Path, id: &str) {
        let _lock = lock(dir, "recent.lock");
        let mut recent = Self::load_from(dir);
        if recent.commands.first().is_some_and(|first| first == id) {
            return;
        }
        recent.commands.retain(|c| c != id);
        recent.commands.insert(0, id.to_string());
        recent.commands.truncate(RECENT);
        recent.save_to(dir);
    }

    pub fn load() -> Self {
        data_dir().map_or_else(Self::default, |dir| Self::load_from(&dir))
    }

    fn load_from(dir: &Path) -> Self {
        read_or_backup(&dir.join("recent.toml"), |t| {
            toml::from_str(t).map_err(|e| e.to_string())
        })
        .0
    }

    /// Puts `path` at the top of its list.
    pub fn add(path: &Path, folder: bool) {
        if let Some(dir) = data_dir() {
            Self::add_in(&dir, path, folder);
        }
    }

    fn add_in(dir: &Path, path: &Path, folder: bool) {
        // TOML holds only UTF-8.
        if path.to_str().is_none() {
            return;
        }
        let _lock = lock(dir, "recent.lock");
        let mut recent = Self::load_from(dir);
        let list = if folder { &mut recent.folders } else { &mut recent.files };
        if list.first().is_some_and(|first| first == path) {
            return;
        }
        list.retain(|p| p != path);
        list.insert(0, path.to_path_buf());
        list.truncate(RECENT);
        recent.save_to(dir);
    }

    /// Takes `path` off its list. Nothing is written when it is not there.
    pub fn remove(path: &Path, folder: bool) {
        if let Some(dir) = data_dir() {
            Self::remove_in(&dir, path, folder);
        }
    }

    fn remove_in(dir: &Path, path: &Path, folder: bool) {
        let _lock = lock(dir, "recent.lock");
        let mut recent = Self::load_from(dir);
        let list = if folder { &mut recent.folders } else { &mut recent.files };
        let before = list.len();
        list.retain(|p| p != path);
        if list.len() != before {
            recent.save_to(dir);
        }
    }

    fn save_to(&self, dir: &Path) {
        let written = toml::to_string_pretty(self)
            .map_err(std::io::Error::other)
            .and_then(|text| write_atomic(&dir.join("recent.toml"), text));
        if let Err(e) = written {
            eprintln!("cannot save the recent files to {}: {e}", dir.display());
        }
    }

    /// The preference was turned off: nothing is kept.
    pub fn forget() {
        if let Some(dir) = data_dir() {
            let _ = std::fs::remove_file(dir.join("recent.toml"));
        }
    }
}

/// A tab's unsaved text, as kept in case the window never gets to ask about it.
#[derive(Serialize, Deserialize)]
struct Unsaved {
    path: Option<PathBuf>,
    text: String,
    #[serde(default)]
    format: Format,
}

/// This window's copies of its unsaved texts, in `recovery/`: `<name>.<document>.toml`, and `<name>.lock`, which stays
/// locked while the window lives. Copies whose lock is free were left by a window that crashed or was killed.
/// A changed text is written whole, but on a thread of its own: only the clone of the text is paid on the window's.
pub struct Recovery {
    dir: PathBuf,
    name: String,
    lock: Option<std::fs::File>,
    /// What the copy of each document holds (or is being given): its revision, file and format (a status bar pick
    /// changes only the last).
    written: HashMap<u64, (u64, Option<PathBuf>, Format)>,
    worker: Option<Worker>,
}

enum Job {
    Write { id: u64, path: PathBuf, copy: Unsaved },
    Remove(PathBuf),
}

/// Does the jobs in the order they were sent. `failed` holds the documents whose write did not work.
struct Worker {
    jobs: std::sync::mpsc::Sender<Job>,
    failed: std::sync::mpsc::Receiver<u64>,
    thread: std::thread::JoinHandle<()>,
    /// Writes queued and not done. While there are any, `sync` sends no more: on a slow disk each tick would add a
    /// whole copy of the text to the queue.
    writing: Arc<AtomicUsize>,
}

impl Worker {
    fn start() -> Self {
        let (jobs, queue) = std::sync::mpsc::channel::<Job>();
        let (report, failed) = std::sync::mpsc::channel();
        let writing = Arc::new(AtomicUsize::new(0));
        let counted = writing.clone();
        let thread = std::thread::spawn(move || {
            for job in queue {
                match job {
                    Job::Write { id, path, copy } => {
                        let done = toml::to_string(&copy)
                            .map_err(std::io::Error::other)
                            .and_then(|toml| write_atomic(&path, toml));
                        if let Err(e) = done {
                            eprintln!("cannot keep a recovery copy at {}: {e}", path.display());
                            let _ = report.send(id);
                        }
                        counted.fetch_sub(1, Ordering::Release);
                    }
                    Job::Remove(path) => {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
        });
        Self {
            jobs,
            failed,
            thread,
            writing,
        }
    }
}

impl Recovery {
    pub fn new() -> Option<Self> {
        data_dir().map(|dir| Self::in_dir(&dir))
    }

    fn in_dir(dir: &Path) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        Self {
            dir: dir.join("recovery"),
            name: format!("{}-{now}", std::process::id()),
            lock: None,
            written: HashMap::new(),
            worker: None,
        }
    }

    fn copy_path(&self, id: u64) -> PathBuf {
        self.dir.join(format!("{}.{id}.toml", self.name))
    }

    /// Waits until every queued write is on disk. A copy that failed is forgotten, so the next `sync` tries it again.
    fn flush(&mut self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.jobs);
            let _ = worker.thread.join();
            for id in worker.failed.try_iter() {
                self.written.remove(&id);
            }
        }
    }

    fn queue(&mut self, job: Job) {
        let worker = self.worker.get_or_insert_with(Worker::start);
        if matches!(job, Job::Write { .. }) {
            worker.writing.fetch_add(1, Ordering::Release);
        }
        let _ = worker.jobs.send(job);
    }

    /// A write is still going: the next tick sends the newest text instead of queueing another copy.
    fn writing(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.writing.load(Ordering::Acquire) > 0)
    }

    /// Writes the unsaved texts that changed since the last call and drops the copies of the others.
    pub fn sync(&mut self, docs: &[Doc]) {
        if let Some(worker) = &self.worker {
            for id in worker.failed.try_iter() {
                self.written.remove(&id);
            }
        }
        // Asked once: the writes this call queues must not hold back the other documents of the same call.
        let busy = self.writing();
        let mut keep = HashSet::new();
        for doc in docs {
            let text = doc.editor.buf.text();
            let origin = doc.path.as_ref().or(doc.recovered_from.as_ref());
            if !doc.is_dirty() || (origin.is_none() && text.is_empty()) {
                continue;
            }
            keep.insert(doc.id);
            let now = (doc.editor.buf.revision(), origin.cloned(), doc.format());
            if self.written.get(&doc.id) == Some(&now) {
                continue;
            }
            if busy {
                continue;
            }
            // The lock is taken here, before the write is queued: a copy must never exist without it.
            if let Err(e) = self.hold_lock() {
                eprintln!("cannot keep a recovery copy in {}: {e}", self.dir.display());
                continue;
            }
            let copy = Unsaved {
                // TOML holds only UTF-8.
                path: now.1.clone().filter(|p| p.to_str().is_some()),
                text: text.to_string(),
                format: now.2.clone(),
            };
            self.queue(Job::Write {
                id: doc.id,
                path: self.copy_path(doc.id),
                copy,
            });
            self.written.insert(doc.id, now);
        }
        let gone: Vec<u64> = self.written.keys().copied().filter(|id| !keep.contains(id)).collect();
        for id in gone {
            self.queue(Job::Remove(self.copy_path(id)));
            self.written.remove(&id);
        }
        if self.written.is_empty() {
            // Nothing may still be written once the lock is let go: a start would take it for a crash's copy.
            self.flush();
            self.unlock();
        }
    }

    fn hold_lock(&mut self) -> std::io::Result<()> {
        if self.lock.is_none() {
            create_private_dir(&self.dir)?;
            let file = std::fs::File::create(self.dir.join(format!("{}.lock", self.name)))?;
            file.lock()?;
            self.lock = Some(file);
        }
        Ok(())
    }

    fn unlock(&mut self) {
        if self.lock.take().is_some() {
            let _ = std::fs::remove_file(self.dir.join(format!("{}.lock", self.name)));
        }
    }

    /// Opens what windows that are gone left unsaved: into the file's own tab when it can take it, else as a new
    /// untitled tab, so nothing is lost. Nothing is written over a file. Returns the paths of the untitled ones.
    pub fn recover(&mut self, tabs: &mut Tabs, cols: usize) -> Vec<Option<PathBuf>> {
        let mut untitled = Vec::new();
        for (doc, path) in self.claim(cols) {
            let own = path.as_deref().and_then(|p| {
                tabs.open(p, cols).ok()?;
                tabs.position_of(p, None)
            });
            let outcome = own
                .and_then(|i| tabs.doc_mut(i))
                .map(|tab| (tab.take_recovered(doc.editor.buf.text(), &doc.format()), tab.id));
            match outcome {
                // The copy becomes the tab's, to be written over in place: removing it before the tab's own is on
                // disk would lose the text when that write fails.
                Some((Recovered::Taken, id)) => {
                    if std::fs::rename(self.copy_path(doc.id), self.copy_path(id)).is_ok() {
                        self.written.remove(&doc.id);
                        // No revision is `u64::MAX`: the next `sync` writes it.
                        self.written.insert(id, (u64::MAX, None, Format::default()));
                    }
                }
                // The next `sync` removes the copy.
                Some((Recovered::Same, _)) => {}
                _ => {
                    tabs.add(doc);
                    untitled.push(path);
                }
            }
        }
        untitled
    }

    /// The texts left by windows that are gone, each as a new tab with the path it had. The copy becomes this window's
    /// by a rename, so there is no moment without one. One that cannot be read stays where it is.
    fn claim(&mut self, cols: usize) -> Vec<(Doc, Option<PathBuf>)> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return found;
        };
        let mut copies: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        copies.retain(|p| p.extension().is_some_and(|e| e == "toml"));
        copies.sort();
        // Held until the end, so another window starting now leaves these alone.
        let mut dead: HashMap<PathBuf, std::fs::File> = HashMap::new();
        for from in copies {
            let Some(owner) = from.file_name().and_then(|n| n.to_str()?.split('.').next()) else {
                continue;
            };
            let lock = self.dir.join(format!("{owner}.lock"));
            if owner == self.name {
                continue;
            }
            if let Entry::Vacant(free) = dead.entry(lock) {
                // Never made here: a window that just dropped its last copy must not find its lock taken.
                let Ok(file) = std::fs::File::open(free.key()) else {
                    continue;
                };
                if file.try_lock().is_err() {
                    continue;
                }
                free.insert(file);
            }
            let Some(copy) = std::fs::read_to_string(&from)
                .ok()
                .and_then(|t| toml::from_str::<Unsaved>(&t).ok())
            else {
                continue;
            };
            let doc = Doc::recovered(&copy.text, &copy.format, copy.path.clone(), cols);
            if self.hold_lock().is_err() || std::fs::rename(&from, self.copy_path(doc.id)).is_err() {
                continue;
            }
            let held = (doc.editor.buf.revision(), copy.path.clone(), doc.format());
            self.written.insert(doc.id, held);
            found.push((doc, copy.path));
        }
        let left: Vec<String> = std::fs::read_dir(&self.dir)
            .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
            .unwrap_or_default();
        for lock in dead.keys() {
            let owner = lock.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            // A copy that stayed (unreadable) keeps its lock, or no later start would look at it.
            if !left.iter().any(|n| n.starts_with(owner) && n.ends_with(".toml")) {
                let _ = std::fs::remove_file(lock);
            }
        }
        found
    }

    /// The window closed normally: whatever was unsaved, the person said to drop it.
    pub fn finish(mut self) {
        // After the queued writes, or one would put its copy back.
        self.flush();
        for &id in self.written.keys() {
            let _ = std::fs::remove_file(self.copy_path(id));
        }
        self.unlock();
    }
}

impl Drop for Recovery {
    /// A window that ends without `finish` (a test, a failed start) still leaves every queued copy whole.
    fn drop(&mut self) {
        self.flush();
    }
}

/// The files a project window had open, one TOML file per project below `sessions/`.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Session {
    pub files: Vec<PathBuf>,
    /// How many of them are pinned: pinned tabs come first.
    pub pinned: usize,
    /// Which one was on screen.
    pub active: usize,
}

impl Session {
    /// What `tabs` has open. Untitled texts have no file to reopen.
    pub fn of(tabs: &Tabs) -> Self {
        let mut s = Self::default();
        for (i, doc) in tabs.docs().iter().enumerate() {
            // TOML holds only UTF-8; one odd name must not stop the others from being saved.
            let Some(path) = doc.path.as_ref().filter(|p| p.to_str().is_some()) else {
                continue;
            };
            if i == tabs.active_index() {
                s.active = s.files.len();
            }
            s.pinned += usize::from(doc.pinned);
            s.files.push(path.clone());
        }
        s
    }

    /// Opens the files again. One that is gone or unreadable is skipped (that is not an error to report) and returned,
    /// with whether it was pinned, for `keep`. The tab on screen changes only when nothing was open before.
    pub fn restore(&self, tabs: &mut Tabs, cols: usize) -> Vec<(PathBuf, bool)> {
        let shown = tabs.docs().get(tabs.active_index()).map(|d| d.id);
        let mut skipped = Vec::new();
        for (i, path) in self.files.iter().enumerate() {
            if !path.is_file() || tabs.open(path, cols).is_err() {
                skipped.push((path.clone(), i < self.pinned));
            } else if i < self.pinned {
                tabs.set_pinned(tabs.active_index(), true);
            }
        }
        let back = match shown {
            Some(id) => tabs.index_of(id),
            None => self.files.get(self.active).and_then(|p| tabs.position_of(p, None)),
        };
        if let Some(i) = back {
            tabs.activate(i);
        }
        skipped
    }

    /// Lists what `restore` skipped beside the open files, so it comes back when the file does (another git branch, a
    /// drive plugged in again). An entry that has a tab again is that tab's from then on.
    /// shortcut: a file deleted for good stays listed, one check per start; expire entries if the lists grow long.
    pub fn keep(&mut self, skipped: &mut Vec<(PathBuf, bool)>) {
        skipped.retain(|(path, _)| !self.files.contains(path));
        for (path, pinned) in skipped.iter() {
            if *pinned {
                // Pinned ones come first.
                self.files.insert(self.pinned, path.clone());
                self.active += usize::from(self.active >= self.pinned);
                self.pinned += 1;
            } else {
                self.files.push(path.clone());
            }
        }
    }

    fn file(dir: &Path, key: &str) -> PathBuf {
        dir.join("sessions").join(format!("{key}.toml"))
    }

    fn load_from(dir: &Path, key: &str) -> Self {
        read_or_backup(&Self::file(dir, key), |t| toml::from_str(t).map_err(|e| e.to_string())).0
    }

    fn save_to(&self, dir: &Path, key: &str) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_atomic(&Self::file(dir, key), text)
    }
}

/// Held by the project window that owns the shared session file.
pub struct SessionLock {
    dir: PathBuf,
    key: String,
    _lock: std::fs::File,
}

impl SessionLock {
    /// `key` names the project (a file name, not a path).
    pub fn acquire(key: String) -> Option<Self> {
        Self::acquire_in(data_dir()?, key)
    }

    fn acquire_in(dir: PathBuf, key: String) -> Option<Self> {
        let path = Session::file(&dir, &key).with_extension("lock");
        create_private_dir(path.parent()?).ok()?;
        // Keep the lock file in place so contenders always lock the same inode.
        let lock = std::fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .ok()?;
        lock.try_lock().ok()?;
        Some(Self { dir, key, _lock: lock })
    }

    pub fn load(&self) -> Session {
        Session::load_from(&self.dir, &self.key)
    }

    pub fn save(&self, session: &Session) {
        if let Err(e) = session.save_to(&self.dir, &self.key) {
            eprintln!("cannot save the open files to {}: {e}", self.dir.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::doc::SaveError;

    #[test]
    fn unsaved_text_comes_back_once_and_only_from_a_window_that_is_gone() {
        let dir = std::env::temp_dir().join(format!("fastedit-recovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut typed = Doc::untitled(80);
        typed.editor.insert("not saved");
        let mut named = Doc::new_file(&dir.join("a.rs"), 80);
        named.editor.insert("fn a() {}");
        let docs = [typed, named, Doc::untitled(80)];

        let mut gone = Recovery::in_dir(&dir);
        gone.sync(&docs);
        let mut next = Recovery::in_dir(&dir);
        next.name.push('x');
        assert!(next.claim(80).is_empty(), "its window still runs");

        drop(gone);
        let mut got: Vec<_> = next
            .claim(80)
            .into_iter()
            .map(|(d, path)| (d.editor.buf.text().to_string(), path, d.is_dirty(), d.path))
            .collect();
        got.sort();
        let want = [
            ("fn a() {}".to_string(), Some(dir.join("a.rs")), true, None),
            ("not saved".to_string(), None, true, None),
        ];
        assert_eq!(got, want);
        assert!(next.claim(80).is_empty(), "once");
        assert_eq!(
            fs::read_dir(dir.join("recovery")).unwrap().count(),
            3,
            "its copies and its lock"
        );
        next.finish();
        assert_eq!(fs::read_dir(dir.join("recovery")).unwrap().count(), 0);

        let mut saved = Recovery::in_dir(&dir);
        saved.sync(&docs);
        saved.sync(&[]);
        assert_eq!(
            fs::read_dir(dir.join("recovery")).unwrap().count(),
            0,
            "nothing unsaved, nothing kept"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A window that had `file` open, typed `text` at its start and crashed.
    fn crash(dir: &Path, window: &str, file: &Path, text: &str) {
        let mut doc = Doc::open_within(file, 80, 1000).unwrap();
        doc.editor.insert(text);
        let mut gone = Recovery::in_dir(dir);
        gone.name = window.into();
        gone.sync(std::slice::from_ref(&doc));
    }

    #[test]
    fn recovery_never_merges_two_texts_or_hides_a_newer_file() {
        let dir = std::env::temp_dir().join(format!("fastedit-recover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        let start = || (Recovery::in_dir(&dir), Tabs::default());
        let texts = |t: &Tabs| -> Vec<String> { t.docs().iter().map(|d| d.editor.buf.text().into()).collect() };

        // Two windows, one file: both texts are on screen.
        fs::write(&file, "disk").unwrap();
        crash(&dir, "w1", &file, "one ");
        crash(&dir, "w2", &file, "two ");
        let (mut recovery, mut tabs) = start();
        assert_eq!(recovery.recover(&mut tabs, 80), [Some(file.clone())]);
        assert_eq!(texts(&tabs), ["one disk", "two disk"]);
        tabs.activate(0);
        tabs.active().unwrap().save().unwrap();
        recovery.finish();

        // Saved just before the crash: no second tab, and the copy goes.
        fs::write(&file, "disk").unwrap();
        crash(&dir, "w3", &file, "typed ");
        fs::write(&file, "typed disk").unwrap();
        let (mut recovery, mut tabs) = start();
        assert!(recovery.recover(&mut tabs, 80).is_empty());
        assert_eq!((tabs.len(), tabs.dirty().len()), (1, 0));
        recovery.sync(tabs.docs());
        assert_eq!(fs::read_dir(dir.join("recovery")).unwrap().count(), 0);

        // Changed after the crash: the first save says so, also after a second crash.
        fs::write(&file, "disk").unwrap();
        crash(&dir, "w4", &file, "old ");
        fs::write(&file, "newer").unwrap();
        let (mut recovery, mut tabs) = start();
        recovery.name = "w5".into();
        assert!(recovery.recover(&mut tabs, 80).is_empty());
        recovery.sync(tabs.docs());
        drop(recovery);
        let (mut recovery, mut tabs) = start();
        recovery.name = "w6".into();
        assert!(recovery.recover(&mut tabs, 80).is_empty());
        assert_eq!(tabs.active().unwrap().save(), Err(SaveError::Changed));
        assert_eq!(fs::read_to_string(&file).unwrap(), "newer");
        recovery.finish();

        // The tab's own copy cannot be written: the recovered one is still there.
        fs::write(&file, "disk").unwrap();
        crash(&dir, "w7", &file, "keep ");
        let (mut recovery, mut tabs) = start();
        recovery.recover(&mut tabs, 80);
        let copy = recovery.copy_path(tabs.docs()[0].id);
        let mut tmp = copy.clone().into_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        recovery.sync(tabs.docs());
        recovery.flush();
        assert!(fs::read_to_string(&copy).unwrap().contains("keep disk"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The one switch of old files, `markdown_lint`, did both; turning only the check off later must not drop the
    /// formatting with it.
    #[test]
    fn markdown_auto_format_starts_as_the_old_switch_was() {
        let dir = std::env::temp_dir().join(format!("fastedit-markdown-format-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let write = |text: &str| fs::write(dir.join("settings.toml"), text).unwrap();
        write("markdown_lint = false");
        assert_eq!(Settings::load_from(&dir).markdown_format, Some(false));
        write("markdown_lint = true");
        let mut base = Settings::load_from(&dir);
        assert_eq!(base.markdown_format, Some(true));
        let mut now = base.clone();
        now.markdown_lint = false;
        now.save_changes_in(&dir, &mut base).unwrap();
        let loaded = Settings::load_from(&dir);
        assert_eq!((loaded.markdown_lint, loaded.markdown_format), (false, Some(true)));
        assert!(!loaded.format_json && !loaded.format_xml, "off by default");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_keeps_any_fingerprint_of_the_file() {
        // Half of all hashes are above what TOML holds as a positive integer.
        let format: Format = toml::from_str("base = -1").unwrap();
        assert!(toml::to_string(&format).unwrap().contains("base = -1"));
        // A copy from an older version has none.
        assert!(toml::from_str::<Format>("crlf = true").is_ok());
    }

    #[test]
    fn no_new_copy_is_queued_while_the_last_write_is_still_going() {
        let dir = std::env::temp_dir().join(format!("fastedit-recovery-busy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut doc = Doc::untitled(80);
        doc.editor.insert("one");
        let mut recovery = Recovery::in_dir(&dir);
        let worker = Worker::start();
        let writing = worker.writing.clone();
        recovery.worker = Some(worker);
        // A slow disk: one write that has not finished.
        writing.fetch_add(1, Ordering::Release);
        recovery.sync(std::slice::from_ref(&doc));
        assert!(
            recovery.written.is_empty(),
            "nothing queued, so the text is sent on a later tick"
        );
        writing.fetch_sub(1, Ordering::Release);
        recovery.sync(std::slice::from_ref(&doc));
        recovery.flush();
        assert!(fs::read_to_string(recovery.copy_path(doc.id)).unwrap().contains("one"));
        recovery.finish();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_that_could_not_be_written_is_tried_again_at_the_next_sync() {
        let dir = std::env::temp_dir().join(format!("fastedit-recovery-retry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut doc = Doc::untitled(80);
        doc.editor.insert("keep me");
        let mut recovery = Recovery::in_dir(&dir);
        // A folder where the copy belongs: the rename over it fails.
        let copy = recovery.copy_path(doc.id);
        fs::create_dir_all(&copy).unwrap();
        recovery.sync(std::slice::from_ref(&doc));
        recovery.flush();
        assert!(copy.is_dir(), "the write failed");
        assert!(recovery.written.is_empty(), "a failed copy is not taken for a kept one");
        fs::remove_dir(&copy).unwrap();
        recovery.sync(std::slice::from_ref(&doc));
        recovery.flush();
        assert!(fs::read_to_string(&copy).unwrap().contains("keep me"));
        recovery.finish();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recovered_file_is_saved_back_in_its_own_format_even_after_two_crashes() {
        let dir = std::env::temp_dir().join(format!("fastedit-recovery-format-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let utf16: &[u8] = b"\xff\xfea\0\r\0\n\0";
        for (name, bytes) in [
            ("a.bat", &b"caf\xe9\r\n"[..]),
            ("b.md", b"\xef\xbb\xbfa\n"),
            ("c.txt", utf16),
        ] {
            let file = dir.join(name);
            fs::write(&file, bytes).unwrap();
            let mut doc = Doc::open_within(&file, 80, 1000).unwrap();
            doc.editor.buf.mark_modified();
            let mut first = Recovery::in_dir(&dir);
            first.sync(&[doc]);
            drop(first);
            // Crashed again after an edit: the copy is written anew by the recovered tab.
            let mut second = Recovery::in_dir(&dir);
            second.name.push('2');
            let (mut doc, _) = second.claim(80).pop().unwrap();
            doc.editor.insert("x");
            doc.editor.buf.backspace(false);
            second.sync(std::slice::from_ref(&doc));
            drop(second);
            let mut third = Recovery::in_dir(&dir);
            third.name.push('3');
            let (mut doc, from) = third.claim(80).pop().unwrap();
            assert_eq!(from.as_deref(), Some(file.as_path()));
            assert_eq!(doc.save_name(), name);
            doc.save_as(&file).unwrap();
            assert_eq!(fs::read(&file).unwrap(), bytes, "{name}");
            third.finish();
        }
        let old: Unsaved = toml::from_str("path = \"/x/old.rs\"\ntext = \"a\"").unwrap();
        assert_eq!(
            Doc::recovered(&old.text, &old.format, old.path, 80).save_name(),
            "old.rs"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recovered_tab_keeps_the_rules_of_its_file() {
        let dir = std::env::temp_dir().join(format!("fastedit-recovery-rules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".editorconfig"), "root = true\n[*]\nindent_style = tab\n").unwrap();
        // Partly UTF-8, and a kind Windows reads the old way.
        for (name, bytes) in [("a.txt", &b"caf\xc3\xa9 caf\xe9\n"[..]), ("b.bat", b"caf\xe9\n")] {
            let file = dir.join(name);
            fs::write(&file, bytes).unwrap();
            let mut doc = Doc::open_within(&file, 80, 1000).unwrap();
            assert!(!doc.can_offer_utf8());
            doc.editor.buf.mark_modified();
            let mut gone = Recovery::in_dir(&dir);
            gone.sync(&[doc]);
            drop(gone);
            let mut next = Recovery::in_dir(&dir);
            next.name.push('x');
            let (mut doc, _) = next.claim(80).pop().unwrap();
            assert!(!doc.can_offer_utf8(), "{name}");
            assert!(doc.editor.buf.uses_tabs(), "{name}");
            doc.set_type("a.rs");
            assert!(doc.editor.buf.uses_tabs(), "{name} after a change of type");
            doc.save_as(&file).unwrap();
            assert_eq!(fs::read(&file).unwrap(), bytes, "{name}");
            next.finish();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_files_still_load() {
        let parsed: Settings = toml::from_str("width = 700").unwrap();
        assert_eq!((parsed.width, parsed.language.as_str()), (700, ""));
        assert!(parsed.restore_tabs, "on by default");
        assert!(parsed.menu_bar, "on by default");
        assert!(parsed.markdown_lint, "on by default");
        assert!(
            !parsed.spell_check && parsed.spell_languages.is_empty(),
            "off by default"
        );
        assert!(parsed.spell_tech, "on by default");
        assert!(parsed.check_json && parsed.check_xml, "on by default");
        assert!(parsed.check_toml && parsed.check_yaml, "on by default");
        assert!(parsed.auto_reload, "on by default");
        // A preference that was removed does not stop an old file from loading.
        assert!(toml::from_str::<Settings>("start_empty = false").is_ok());
        assert_eq!(parsed.max_file_mb, DEFAULT_FILE_MB);
        let mut zero: Settings = toml::from_str("max_file_mb = 0").unwrap();
        zero.normalize();
        assert_eq!(zero.max_file_mb, FILE_MB.0);
    }

    #[test]
    fn only_the_project_session_owner_can_save_until_it_exits() {
        let dir = temp_dir("session-lock");
        let open = || SessionLock::acquire_in(dir.clone(), "project".into());
        let owner = open().unwrap();
        let first = Session {
            files: vec!["first.md".into()],
            ..Session::default()
        };
        owner.save(&first);
        let second = Session {
            files: vec!["second.md".into()],
            ..Session::default()
        };
        let contender = open();
        assert!(contender.is_none());
        assert_eq!(owner.load(), first);
        drop(owner);
        let later = open().unwrap();
        assert_eq!(later.load(), first);
        later.save(&second);
        assert_eq!(later.load(), second);
        drop(later);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_reopens_what_is_still_there_with_its_pins_and_open_tab() {
        let dir = temp_dir("session");
        fs::create_dir_all(&dir).unwrap();
        let [a, b, c] = ["a.md", "b.md", "c.md"].map(|n| dir.join(n));
        for f in [&a, &b, &c] {
            fs::write(f, "x").unwrap();
        }
        let mut tabs = Tabs::default();
        for f in [&a, &b, &c] {
            tabs.open(f, 80).unwrap();
        }
        tabs.set_pinned(1, true);
        tabs.activate(2);
        tabs.add(crate::doc::Doc::untitled(80));
        tabs.activate(2);
        let saved = Session::of(&tabs);
        assert_eq!(saved.files, [b.clone(), a.clone(), c.clone()]);
        assert_eq!((saved.pinned, saved.active), (1, 2));
        saved.save_to(&dir, "k").unwrap();
        assert_eq!(Session::load_from(&dir, "k"), saved);
        assert_eq!(Session::load_from(&dir, "other"), Session::default());

        fs::remove_file(&a).unwrap();
        let mut again = Tabs::default();
        let mut skipped = saved.restore(&mut again, 80);
        assert_eq!(skipped, [(a.clone(), false)]);
        let mut kept = Session::of(&again);
        kept.keep(&mut skipped);
        assert_eq!(kept.files, [b.clone(), c.clone(), a.clone()]);
        // A pinned one goes back among the pins, and the open tab is still the one marked.
        let mut kept = Session::of(&again);
        kept.keep(&mut vec![(dir.join("gone.md"), true)]);
        assert_eq!((kept.pinned, &kept.files[kept.active]), (2, &c));
        assert_eq!(kept.files[1], dir.join("gone.md"));
        // Open again: the tab speaks for it, and closing that tab forgets it.
        fs::write(&a, "x").unwrap();
        let mut tabs = Tabs::default();
        tabs.open(&a, 80).unwrap();
        Session::of(&tabs).keep(&mut skipped);
        assert!(skipped.is_empty());
        fs::remove_file(&a).unwrap();
        let mut busy = Tabs::default();
        busy.add(crate::doc::Doc::untitled(80));
        let id = busy.docs()[0].id;
        saved.restore(&mut busy, 80);
        assert_eq!(busy.docs()[busy.active_index()].id, id, "the tab on screen stays");
        assert_eq!(
            Session::of(&again),
            Session {
                files: vec![b, c],
                pinned: 1,
                active: 1
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_keeps_the_newest_first_without_repeats() {
        let dir = temp_dir("recent");
        for name in ["1", "2", "3", "4", "5", "6", "3"] {
            Recent::add_in(&dir, Path::new(name), false);
        }
        Recent::add_in(&dir, Path::new("project"), true);
        let recent = Recent::load_from(&dir);
        assert_eq!(recent.files, ["3", "6", "5", "4", "2"].map(PathBuf::from));
        assert_eq!(recent.folders, [PathBuf::from("project")]);
        assert!(
            toml::from_str::<Settings>("width = 700").unwrap().show_recent,
            "on by default"
        );
        Recent::remove_in(&dir, Path::new("6"), false);
        Recent::remove_in(&dir, Path::new("project"), false);
        let recent = Recent::load_from(&dir);
        assert_eq!(recent.files, ["3", "5", "4", "2"].map(PathBuf::from));
        assert_eq!(recent.folders, [PathBuf::from("project")], "only the list asked for");
        for id in ["a", "b", "c", "d", "e", "f", "c"] {
            Recent::add_command_in(&dir, id);
        }
        let recent = Recent::load_from(&dir);
        assert_eq!(recent.commands, ["c", "f", "e", "d", "b"]);
        assert_eq!(recent.files.len(), 4, "the other lists stay");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_file_is_an_error_not_defaults() {
        assert!(parse("width = \"wide\"").is_err());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fastedit-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn recent_entries_added_at_once_are_all_kept() {
        let dir = temp_dir("recent-race");
        for _ in 0..20 {
            let _ = fs::remove_dir_all(&dir);
            std::thread::scope(|s| {
                for i in 0..RECENT {
                    let dir = &dir;
                    s.spawn(move || Recent::add_in(dir, Path::new(&format!("/f{i}")), false));
                }
            });
            assert_eq!(Recent::load_from(&dir).files.len(), RECENT);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = temp_dir("roundtrip");
        let s = Settings {
            language: "pt_BR".into(),
            theme: "dark".into(),
            width: 700,
            height: 500,
            x: None,
            y: None,
            maximized: false,
            wrap: false,
            line_numbers: true,
            font_size: 18,
            tab_width: 8,
            indent_tabs: true,
            sidebar: false,
            sidebar_width: 300,
            restore_tabs: false,
            menu_bar: false,
            markdown_lint: false,
            markdown_format: Some(true),
            spell_check: true,
            spell_languages: vec!["pt_BR".into()],
            spell_tech: false,
            format_json: true,
            format_xml: true,
            check_json: false,
            check_xml: false,
            check_toml: false,
            check_yaml: false,
            auto_reload: false,
            max_file_mb: 7,
            font_family: "Fira Code".into(),
            ligatures: false,
            show_leading: true,
            show_inner: true,
            show_trailing: true,
            show_newlines: true,
            editorconfig: false,
            show_recent: false,
            limit_width: true,
            markdown_width: 100,
            limit_editor_width: true,
            exclude: "!.env\n".into(),
            use_gitignore: false,
        };
        s.save_to(&dir).unwrap();
        let loaded = Settings::load_from(&dir);
        assert_eq!((loaded.exclude.as_str(), loaded.use_gitignore), ("!.env\n", false));
        let old = toml::from_str::<Settings>("width = 700").unwrap();
        assert_eq!(old.exclude, crate::project::DEFAULT_EXCLUDE);
        assert!(old.use_gitignore, "on by default");
        assert_eq!(loaded.max_file_mb, 7);
        assert_eq!((loaded.font_family.as_str(), loaded.ligatures), ("Fira Code", false));
        assert!(!loaded.auto_reload);
        assert!(loaded.limit_width && loaded.limit_editor_width);
        assert!(
            !toml::from_str::<Settings>("").unwrap().limit_editor_width,
            "off by default"
        );
        assert_eq!(loaded.markdown_width, 100);
        let mut odd: Settings = toml::from_str("markdown_width = 0").unwrap();
        odd.normalize();
        assert_eq!(odd.markdown_width, MARKDOWN_WIDTHS.0);
        assert_eq!(toml::from_str::<Settings>("width = 700").unwrap().markdown_width, 80);
        assert!(
            toml::from_str::<Settings>("width = 700").unwrap().limit_width,
            "on by default"
        );
        assert_eq!(
            (
                loaded.language.as_str(),
                loaded.theme.as_str(),
                loaded.width,
                loaded.height,
                loaded.wrap,
                loaded.line_numbers,
                loaded.font_size,
                loaded.sidebar,
                loaded.sidebar_width
            ),
            ("pt_BR", "dark", 700, 500, false, true, 18, false, 300)
        );
        assert_eq!((loaded.tab_width, loaded.menu_bar), (8, false));
        assert!(loaded.indent_tabs);
        assert!(!toml::from_str::<Settings>("width = 700").unwrap().indent_tabs);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_window_does_not_undo_what_another_saved() {
        let dir = temp_dir("windows");
        let (mut a, mut b) = (Settings::default(), Settings::default());
        let (mut base_a, mut base_b) = (a.clone(), b.clone());
        a.theme = "dark".into();
        a.save_changes_in(&dir, &mut base_a).unwrap();
        b.width = 800;
        b.save_changes_in(&dir, &mut base_b).unwrap();
        let on_disk = Settings::load_from(&dir);
        assert_eq!((on_disk.theme.as_str(), on_disk.width), ("dark", 800));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_files_draw_no_whitespace() {
        let old: Settings = toml::from_str("wrap = false").unwrap();
        assert!(!(old.show_leading || old.show_inner || old.show_trailing || old.show_newlines));
        assert!(old.editorconfig, "and keep following .editorconfig");
    }

    #[test]
    fn old_files_use_the_system_font_with_ligatures() {
        let old: Settings = toml::from_str("wrap = false").unwrap();
        assert_eq!((old.font_family.as_str(), old.ligatures), ("", true));
    }

    #[test]
    fn old_files_have_no_line_numbers() {
        let old: Settings = toml::from_str("wrap = false").unwrap();
        assert!(!old.line_numbers);
        let on: Settings = toml::from_str("line_numbers = true").unwrap();
        assert!(on.line_numbers);
    }

    #[test]
    fn old_files_get_wrap_on_the_default_size_and_the_sidebar() {
        let mut old: Settings = toml::from_str("theme = \"dark\"").unwrap();
        old.normalize();
        assert_eq!((old.wrap, old.font_size, old.sidebar), (true, 14, true));
    }

    #[test]
    fn the_sidebar_width_defaults_and_is_kept_in_range() {
        let mut old: Settings = toml::from_str("width = 700").unwrap();
        old.normalize();
        assert_eq!(old.sidebar_width, 240);
        for (given, kept) in [(0, SIDEBAR_WIDTHS.0), (99_999, SIDEBAR_WIDTHS.1), (300, 300)] {
            let mut s: Settings = toml::from_str(&format!("sidebar_width = {given}")).unwrap();
            s.normalize();
            assert_eq!(s.sidebar_width, kept);
        }
    }

    #[test]
    fn the_tab_width_defaults_and_is_kept_in_range() {
        for (text, kept) in [
            ("width = 700", 4),
            ("tab_width = 0", 1),
            ("tab_width = 99", 16),
            ("tab_width = 2", 2),
        ] {
            let mut s: Settings = toml::from_str(text).unwrap();
            s.normalize();
            assert_eq!(s.tab_width, kept, "{text}");
        }
    }

    #[test]
    fn a_hand_edited_font_size_is_brought_into_range() {
        for (given, kept) in [(0, FONT_SIZES.0), (200, FONT_SIZES.1), (16, 16)] {
            let mut s: Settings = toml::from_str(&format!("font_size = {given}")).unwrap();
            s.normalize();
            assert_eq!(s.font_size, kept);
        }
    }

    #[test]
    fn invalid_file_is_kept_as_bad_and_defaults_are_used() {
        let dir = temp_dir("bad");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.toml"), "width = \"wide\"").unwrap();
        assert_eq!(Settings::load_from(&dir).width, Settings::default().width);
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("settings.toml.bad."))
        );
        assert!(!dir.join("settings.toml").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_defaults_to_system_and_unknown_values_are_reset() {
        let mut old: Settings = toml::from_str("width = 700").unwrap();
        old.normalize();
        assert_eq!(old.theme, "");
        let mut odd: Settings = toml::from_str("theme = \"blue\"").unwrap();
        odd.normalize();
        assert_eq!(odd.theme, "");
        let mut dark: Settings = toml::from_str("theme = \"dark\"").unwrap();
        dark.normalize();
        assert_eq!(dark.theme, "dark");
    }

    #[test]
    fn change_reports_only_a_real_difference() {
        let mut theme = String::from("dark");
        assert!(!Settings::change(&mut theme, "dark"), "same value: nothing to save");
        assert!(Settings::change(&mut theme, ""));
        assert_eq!(theme, "");
    }

    #[test]
    fn window_size_is_clamped_both_ways() {
        let mut s: Settings = toml::from_str("width = 4000000000\nheight = 1").unwrap();
        s.normalize();
        assert_eq!((s.width, s.height), (MAX_SIZE, MIN_SIZE.1));
    }
}
