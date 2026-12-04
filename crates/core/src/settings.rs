//! User settings in one TOML file under the XDG data dir (`~/.local/share/FastEdit`).
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    doc::Tabs,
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

#[derive(Serialize, Deserialize, Clone)]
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
    /// Markdown problems are marked, and a save fixes what it can.
    pub markdown_lint: bool,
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
    /// A start with no folder or file opens an empty text; off, it shows the page that offers to open one.
    pub start_empty: bool,
    /// The screen with nothing open lists the recent files and folders (`Recent`).
    pub show_recent: bool,
    /// The Markdown view and the exported HTML stop at `markdown_width` instead of using the whole width.
    pub limit_width: bool,
    /// That width, in characters (about: the text is not monospace).
    pub markdown_width: u32,
    /// Markdown also wraps at `markdown_width` while it is edited, centered.
    pub limit_editor_width: bool,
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
            auto_reload: true,
            max_file_mb: DEFAULT_FILE_MB,
            font_family: String::new(),
            ligatures: true,
            show_leading: false,
            show_inner: false,
            show_trailing: false,
            show_newlines: false,
            editorconfig: true,
            start_empty: true,
            show_recent: true,
            limit_width: true,
            markdown_width: 80,
            limit_editor_width: false,
        }
    }
}

fn parse(text: &str) -> Result<Settings, toml::de::Error> {
    toml::from_str(text)
}

/// `None` without `XDG_DATA_HOME` or `HOME`: better no settings than a folder dropped in the current directory.
fn data_dir() -> Option<PathBuf> {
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
            auto_reload,
            max_file_mb,
            font_family,
            ligatures,
            show_leading,
            show_inner,
            show_trailing,
            show_newlines,
            editorconfig,
            start_empty,
            show_recent,
            limit_width,
            markdown_width,
            limit_editor_width,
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
            auto_reload,
            max_file_mb,
            font_family,
            ligatures,
            show_leading,
            show_inner,
            show_trailing,
            show_newlines,
            editorconfig,
            start_empty,
            show_recent,
            limit_width,
            markdown_width,
            limit_editor_width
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

/// How many files, and how many folders, the recent lists keep.
pub const RECENT: usize = 5;

/// The files and folders opened last, newest first, in `recent.toml`. Every change reads the file again, because there
/// is one window per project.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Recent {
    pub files: Vec<PathBuf>,
    pub folders: Vec<PathBuf>,
}

impl Recent {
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
        let _lock = Self::lock(dir);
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

    /// Held while the list is read and written back, so two processes cannot drop each other's entry. Without it (the
    /// folder cannot be made) the change still goes ahead.
    fn lock(dir: &Path) -> Option<std::fs::File> {
        create_private_dir(dir).ok()?;
        let file = std::fs::File::create(dir.join("recent.lock")).ok()?;
        file.lock().ok()?;
        Some(file)
    }

    fn remove_in(dir: &Path, path: &Path, folder: bool) {
        let _lock = Self::lock(dir);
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

    /// `key` names the project (a file name, not a path).
    pub fn load(key: &str) -> Self {
        data_dir().map_or_else(Self::default, |dir| Self::load_from(&dir, key))
    }

    pub fn save(&self, key: &str) {
        let Some(dir) = data_dir() else { return };
        if let Err(e) = self.save_to(&dir, key) {
            eprintln!("cannot save the open files to {}: {e}", dir.display());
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn old_files_still_load() {
        let parsed: Settings = toml::from_str("width = 700").unwrap();
        assert_eq!((parsed.width, parsed.language.as_str()), (700, ""));
        assert!(parsed.restore_tabs, "on by default");
        assert!(parsed.menu_bar, "on by default");
        assert!(parsed.markdown_lint, "on by default");
        assert!(parsed.auto_reload, "on by default");
        assert!(parsed.start_empty, "on by default");
        assert_eq!(parsed.max_file_mb, DEFAULT_FILE_MB);
        let mut zero: Settings = toml::from_str("max_file_mb = 0").unwrap();
        zero.normalize();
        assert_eq!(zero.max_file_mb, FILE_MB.0);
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
            auto_reload: false,
            max_file_mb: 7,
            font_family: "Fira Code".into(),
            ligatures: false,
            show_leading: true,
            show_inner: true,
            show_trailing: true,
            show_newlines: true,
            editorconfig: false,
            start_empty: false,
            show_recent: false,
            limit_width: true,
            markdown_width: 100,
            limit_editor_width: true,
        };
        s.save_to(&dir).unwrap();
        let loaded = Settings::load_from(&dir);
        assert_eq!(loaded.max_file_mb, 7);
        assert_eq!((loaded.font_family.as_str(), loaded.ligatures), ("Fira Code", false));
        assert!(!loaded.auto_reload);
        assert!(!loaded.start_empty);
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
