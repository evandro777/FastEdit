# AGENTS.md: FastEdit

Notes for AI agents and contributors. Read this before changing anything.

## What this is

A **light and fast** Linux text editor in Rust + Slint, for Markdown notes first and source code too: syntax highlighting, a folder opened as a project (file tree, Ctrl+E quick open), tabs, one window per project folder. Priorities: fast start, low memory, simplicity. Started from the FastHello template (see its `docs/UI-STYLE.md` for the shared look of the Fast apps).

Not built yet (named so nobody assumes they exist): `#anchor` jumps in the Markdown view, `.gitignore` support in the project scan, watching the project tree, creating files or folders in the tree, split panes, an IME composition preview (committed text works), reading `.markdownlint.yaml`, a lint message on hover.

## Layout

```txt
Cargo.toml                workspace, release/fast profiles
crates/core/              UI-independent logic. No Slint here, so it is unit-tested without a window
  buffer.rs                 the text: caret, selection, undo/redo, word and line rules, Enter in lists, indent
  wrap.rs                   soft wrap into visual rows (UAX #14, like Slint), incremental per line; row/column <-> byte offset
  editor.rs                 buffer + wrap + highlighter; keys, mouse, shortcuts, the colored runs of each row
  highlight.rs              syntect -> a few `Role`s, only the lines in view, cached; grammars load on a thread
  doc.rs                    reading and saving a file safely; the list of tabs
  complete.rs               what to offer inside a Markdown link target: folders, files, a file's headings
  editorconfig.rs           `.editorconfig`: indent rules on open and Save As, trim/newline/line ending read again at each save
  lint.rs                   markdownlint's rules and their fixes; runs on every save, so a fuzz test keeps it from panicking or losing a letter
  project.rs                scan a folder, tree rows, fuzzy ranking for Ctrl+E, grep for Ctrl+Shift+F
  settings.rs, files.rs     settings TOML; private atomic writes (files.rs is the same in every Fast app)
crates/app/               Slint UI + main.rs; build.rs compiles ui/ and bundles translations/
  src/main.rs               the application state (`App`) and every handler; events from other threads come back through `EVENTS`
  src/disk.rs, quick.rs     what the window does about files changed on disk; what fills the quick-open overlay
  src/instance.rs           single instance over a Unix socket, with an optional key (one per project folder). Same file in FastHello (the master)
  src/fixtures.rs           canned data for the snapshot script (debug builds only)
  ui/editor.slint           the text surface (see below); ui/main.slint the window; sidebar.slint, quickopen.slint, dialog.slint, menubar.slint
  ui/mdview.slint           the Markdown view (Ctrl+M); crates/core/src/markdown.rs splits the text into its blocks
  ui/family.slint, about.slint, controls.slint   the Fast family kit, copied verbatim from FastHello
packaging/                .desktop, SVG icon, 256px PNG icon (the AppImage .DirIcon), metainfo
appimage/build.sh         AppImage + .zsync (host libs, not bundled); CI: appimage.yml
flatpak/                  manifest, build.sh, new-signing-key.sh; CI: flatpak.yml. `--filesystem=home`: an editor needs the files
docs/                     landing page (`site/index.html`), `screenshots/`, FLATPAK-SIGNING.md, FLATHUB.md, ICON-STYLE.md, UI-STYLE.md
dev/gen_po.py             writes the .po files from one table
scripts/ui-snapshot.sh    renders pages on a private Xvfb with canned data (env FASTEDIT_FIXTURES=empty|single|many, FASTEDIT_PAGE=main|quick|confirm|rename|trash|settings|about) to target/ui-snapshots/
scripts/docs-screenshots.sh   the screenshots of the README, metainfo and landing page
```

## Commands

```bash
cargo build --profile fast    # iteration build, no LTO
cargo build --release         # thin LTO
cargo test                    # unit tests
```

System deps: `libfontconfig-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libxcb1-dev`. No GL/Skia/femtovg. Runtime: `fc-match` (fontconfig) finds the monospace font.

## Code conventions: Editing code

- Use the Edit tool for code changes. Don't splice files with sed, awk, python or heredocs through Bash.
- After editing Rust, run `cargo fmt && cargo clippy -- -D warnings && cargo test`. Re-read the surrounding block to confirm no braces, lines or whole components (e.g. pages) were deleted.
- After changing dependencies (`Cargo.toml` or `Cargo.lock`), also run `cargo audit`: CI runs it and fails on known vulnerabilities (warnings such as "unmaintained" do not fail). Fix with `cargo update -p <crate>`.
- After any change, also run `cargo build --profile fast` so the binary is built and cached for the owner's manual testing.

## Architecture decisions

- **Software renderer only** (`winit` + `software`, forced in `main.rs` and in `Cargo.toml` features with `default-features = false`): ~27 MB RSS versus ~108 MB with the GL renderer.
- No async runtime. Work (the folder scan, the file dialogs, loading the grammars) runs in threads and comes back as an `Event` in `EVENTS`, with `thread-event` waking the window; the state lives on the window's thread and is not `Send`.
- Never hold a `RefCell` borrow while calling something that can come back into a handler (`ui.invoke_paste()` ends in `typed`). `relayout` uses `try_borrow_mut` for the same reason.
- Keep dependencies few and light. The editor adds `syntect` (only `default-syntaxes` + `regex-fancy`, no themes, no `plist-load`), `unicode-linebreak` and `rfd` (only `xdg-portal`, which reuses `zbus`), plus `rustix` (`fs`, already in the tree; the fast binary grew 2 KB) to list a file's ACL and tags before a save, which std cannot.

### The editor surface (why it is built this way)

Slint has no editable rich text, and one `TextInput` holding the whole file was measured: 4 ms per key at 100 lines, 38 ms at 1 000, 170 ms at 5 000 (Slint lays out the whole text on every edit). So `Editor` in `ui/editor.slint` only **draws**: the visual rows in view as colored `Text` items, the selection as rectangles under them, the caret over them. Rust (`crates/core/src/editor.rs`) owns the text, caret and selection and handles every key and click. Now a key costs about 1.6 ms at 5 000 lines and 7 ms at 100 000 (`FASTEDIT_BENCH=<keys>` in a debug build; build with `CARGO_PROFILE_DEV_OPT_LEVEL=3` to measure, the unoptimised numbers mean nothing).

- **The menu bar is ours (`ui/menubar.slint`), not Slint's `MenuBar`**: 1.19's answers the mouse only (no way to open or walk it from the keyboard), and its shortcuts fire before every handler, which took Ctrl+V away from text fields. Ours binds no keys: `shortcut` is a label, and a pick runs what the key runs (`run-item`: `app-key` or `editor.shortcut`). A new menu item with a shortcut needs the key handled there too. The menu model is the `menus` property of `Main`.
- **Alt opens it on release** with nothing in between (`alt-armed`, in `main-keys`' capture handlers), also while the bar is hidden. The find bar sits inside `main-keys` so Alt and the window shortcuts work from its box.
- **Alt and window switching** (test with a second window on the Xvfb): leaving with Alt held (Alt+Tab) delivers a made-up release before the deactivation, so a menu deactivated right after opening is dismissed (`fresh`). A menu deactivated later stays: it still has the keyboard on return. A window-manager shortcut (Alt+F10) grabs the keyboard, and winit answers the focus move with made-up (`is_synthetic`) Alt release/press events that Slint passes on; the `on_winit_window_event` hook in `main.rs` drops them and clears `alt-armed`, or the real release opens the menu. Untested on a real desktop. **Moving focus inside a `focus-lost` handler panics** ("RefCell already borrowed"): do it from a Timer.
- **A bare modifier key arrives as a control code** (Control is `\u{11}`, "Q"; right Control `\u{16}`, "V"; Super `\u{17}`, "W"). `ctrl_letter` returns `None` for the modifiers: read a shortcut's letter only through it. Backspace is `\u{8}`, which it still reads as `h` (the Ctrl+H arm checks the text).- **A 1 px invisible `TextInput` (the "sink") has the keyboard.** Its `key-pressed` sends non-text keys to Rust (`key`); text, dead keys (ç, ã) and input-method commits arrive through its `edited`, are handed to Rust (`typed`) and cleared. Copy puts the selection in a second `TextInput`, `clip` (`visible: false`), and calls `copy()`: in the sink a 10 MB copy took 3.6 s and 1 GB, because the sink is laid out. Paste calls the sink's `paste()` and gets it back as `typed`; it is still slow (about 4 s and 900 MB for 10 MB, as Slint places its cursor by laying out the pasted text), and was slower through `clip`. This keeps Slint's own clipboard and IME code without a dependency. The sink must be `single-line: false` (with `wrap: no-wrap`): a single-line input turns a pasted line break into a space. Window-wide shortcuts (Ctrl+E, Ctrl+S...) are taken one level up in `main-keys.capture-key-pressed`.
- **Ligatures**: Slint (parley) applies the font's default ligatures and has no `font-features` property, so "on" needs no code. "Off" (`settings.ligatures`) makes `Editor::spans` cut a run between two adjacent ASCII symbols; each run is its own `Text`, so the font cannot join them. The font list (`mono_families`, `fc-list`) is built when Preferences first opens.
- **Monospace is required**: a click becomes a row and column by dividing by `char-width` and `line-height`. Slint takes **one concrete font family name**, not `monospace`, so `main.rs` asks `fc-match monospace`.
- **Slint rounds measured heights up to whole pixels.** A row pitch from a 10-line probe was 0.004 px too big per row, and that is 30 px by row 7 000. `line-height` is measured on one line at 1000x the font size. Measure a long thing, never a short one multiplied.
- `line-height` is the row pitch: 1.25 x the font's line, rounded to whole pixels, with text centered in it. Column 0 is at `left` (`pad`): every x in the surface starts from it.
- The link completion list is part of the editor surface, not a popup window: while it is open the sink takes unmodified Up, Down, Enter, Tab and Esc before Rust sees them. Only a change of the text opens it (`App.completed` is the revision last looked at), so moving the caret into a link or Esc leaves it closed.
- The right-click menu is a zero-size `ContextMenuArea` opened with `show()`; its items go through `key` with Ctrl, so they use the shortcuts' clipboard path. A pick from its submenu leaves nothing with the keyboard once the menu closes (calling `focus()` inside `activated` is too early): `refocus` asks again from a Timer.
- **The measuring probes (`Text` at 1000x) leak their natural size into the layout they sit in.** `Editor` pins `preferred-width/height`/`min-*` to 0, or the editor becomes 8 000 px wide and `cols` 997.
- A child that sets only `width` is **centered** in its parent: a selection bar needs `x: 0px` and `height: parent.height`.
- `wrap.rs` must break rows exactly as Slint would (it no longer has to match a TextInput, but the width in columns and the UAX #14 rules are what people expect): words move whole, trailing spaces hang, a word longer than a row breaks anywhere.
- A column is a screen column: a tab goes to the next multiple of the document's tab width (`wrap::width`), counted from the start of the visual row, and `spans` sends it as spaces.
- More carets (`Editor::extra`) are bare offsets, valid only at revision `extra_rev`, so an edit that did not go through `at_each` drops them. A new editing key must go through `at_each` or call `single_caret`. Alt+click is mouse kind 4; it must clear `alt-armed` in `main.slint`, or releasing Alt opens the menu.
- Ctrl+/ arrives as `"/"` (seen on Xvfb), which `ctrl_letter` does not read: `on_key` takes it by itself.
- Known limits: every other character is one column (`shortcut:` in `wrap.rs`), so wide or combining characters drift; there is no caret affinity, so End on a wrapped row lands before the space that wraps.
- Lines over 10 000 bytes are not parsed for colors (`LONG_LINE`): it was 286 ms per key on a 500 KB line.
- Highlighting is parsed lazily (`highlight.rs`): the parser state is saved every 16 lines, the tokens of the lines in view are cached, and a view more than 2 000 lines past the last saved state starts afresh 100 lines above (a fence opened further up is then missed until the next one). The bundled Markdown grammar does not hand fenced code to the language's grammar, so `highlight.rs` parses the body with that grammar itself (`Snapshot::fence`), opening and closing where the Markdown grammar's `markup.raw.code-fence` scope does (it differs from CommonMark: no fences in quotes, and some indented openings are missed). What the inner grammar leaves plain stays `Role::Code`. It also does not see a heading that directly follows a paragraph line.

### Markdown lint

- Fixes run unasked on save, so a rule that could change what a document means warns instead. The marker-moving ones (`CHECKED` in `lint.rs`) are kept only when the text still parses to the same events.
- `Doc.problems` holds byte ranges for one revision (`Doc.linted`): never use them against a changed text. `refresh_editor` starts `lint_timer` when they are stale, so no key pays for a lint.
- `lint::tests::the_projects_notes_are_left_alone` keeps the repo's own `.md` files free of problems.

### Macros

Steps are recorded in `on_key`, `on_typed` and `on_editor_action` and played by `Editor::play` as one undo step (`Buffer::begin_group`). A new way to edit or move the caret must record a `Step` too. While playing nothing is wrapped (`Editor::playing`): a key that reads `wrapped` needs a by-lines branch, or it sees stale rows (wrapping after each step took 16 s on 20 000 lines).

### The Markdown view

- `Doc.view` (per tab, not saved) puts `MarkdownView` over the editor; `Editor.suspended` sends `focus-editor()` to the view, so keys never reach the hidden text. That only works when focus is asked for again: `arrive` does it after every tab change (without it, keys stayed with whatever was hidden). The blocks are built only when the view is shown (an empty model otherwise), and every block is instantiated, with no virtualization: about 47 MB at 5 000 lines and 119 MB at 20 000, a choice for big documents.
- Slint's `StyledText` (1.19, no feature flag) draws paragraphs and lists with bold, italic, strikethrough, code and links, wrapping across the mixed runs, and `link-clicked` works. It has **no headings** (a compile error in `@markdown`, `Err` from `from_markdown` at runtime), no images, quotes, rules or tables, and no font weight: so `markdown.rs` (pulldown-cmark, already pulled in by Slint) cuts those out as blocks. A heading is a plain `Text` (semibold, bigger; its inline markup is dropped) because `StyledText` has one font per block: a leading emoji is split off (`split_emoji`) and drawn in the emoji font (`emoji_family()`, from fontconfig), the only way to get color emoji without the emoji font's wide spaces. An emoji inside a paragraph still goes through fontconfig's fallback, which can pick a black-and-white symbol font. The view is left-aligned at the full width; a table is a grid of `StyledText` cells whose column widths come from the longest cell (taken from the view's width: the layout's own width would be a binding loop); an HTML block is shown as its source.
- A code block is a `StyledText` too: `markdown::code_markup` escapes the code and colors it with `<font color>`. The color is part of the text, so each block is built twice (light and dark) from the `SYNTAX` table in `main.rs`, which a test keeps equal to `Syntax` in `ui/editor.slint`. Not `selectable`: a copy would carry no-break spaces.
- The software renderer ignores `transform-rotation` on an `Image`: the tree's chevron is a `Path` with two sets of commands.
- In a `VerticalLayout` the blocks need `alignment: start`, or a short text is stretched into gaps. A `Rectangle` around a `Text` collapses to 0 height; give it a `VerticalLayout` child with padding instead.
- **Export as HTML** lives in the editor's right-click `Markdown` submenu (`if root.markdown`, `ui/editor.slint`), not in the File menu; the Markdown view has no right-click menu, so it is not offered there. (`crates/core/src/html.rs`, `Event::Export` in `main.rs`) uses pulldown-cmark's HTML writer (feature `html`) with the view's `options()`; only code blocks (colored as `<span class="tN">`, N = `Role`) and image targets are intercepted. The CSS is `export.css` + `export-dark.css` plus the `SYNTAX` colors (`export_css`). Raw HTML is turned into text, so a shared page runs no script. Not done: `javascript:` link targets are not filtered, headings get no ids. The save dialog (portal) is untested here.
- Images load from disk on the window's thread, relative to the file; remote images and failed loads show their alt text (no network code). Links: `http(s)`/`mailto` go to `xdg-open`, a path opens as a tab, and `#anchor` is ignored.

## Look

- Native Fluent widgets on purpose: apps follow the system accent and light/dark mode. In Slint 1.19 the `Palette` colours are read-only; only `Palette.color-scheme` can be set (the Appearance setting does that).
- The text colors are the exception: the `Syntax` global in `ui/editor.slint` has literal light and dark values per `Role` (the VS Code "2026 Dark"/"2026 Light" token colors, with the light comment gray darkened for contrast). They label code, not status, like a chart's series (see `docs/UI-STYLE.md`). Check new values for 4.5:1 on `#1C1C1C` and `#FAFAFA`. `Syntax.selection` (selection and find matches) is a faint literal blue, not the accent, which can be green; keep it faint, or links and dimmed markup on it stop being readable.
- Tabs are the kit's `TabItem`, one width each (168 px) in a scrolling strip with a close button; Rust shortens long names (`TAB_CHARS`). The kit's `TabBar` lays tabs out at their own width, start-aligned, so it is not used.
- Ctrl+Tab and Ctrl+Shift+Tab step through the tabs and wrap.
- Pinned tabs always come first (`Tabs::set_pinned` keeps that, and `Session.pinned` is only a count). `request_close` is the one guard: closing the window ignores pins.
- The files of a project are kept in `sessions/<project_key>.toml` beside the settings. `keep_session` runs from `refresh_chrome` and writes only on a change; `start_scan` must restore before the first refresh, or the empty window overwrites the list. What `restore` could not open is kept in `App.skipped` and written back by `Session::keep`.
- The file tree is resized with `ui/divider.slint` (copied from FastApiClient: drag, double-click or Enter to reset, arrows to nudge) and hidden with `SidebarToggle` at the left end of the tab row, which stays put in both states. `sidebar_width` is saved 400 ms after the drag stops.
- **Flatpak pointers:** the sandbox has no cursor theme, so resize and text pointers show as a plain arrow. `flatpak_cursor_theme()` in `main.rs` (same as FastApiClient) reads `cursor-theme`/`cursor-size` from the settings portal, and the manifest shares the host's icon folders read-only and sets `XCURSOR_PATH`. Only checkable in a real Flatpak run.

## Dialogs and overlays

- Dialogs are in-window overlays (the last children of `Main`), not second windows: closing Main always ends the app and `scripts/ui-snapshot.sh` can capture them (`FASTEDIT_PAGE=settings|about|quick|confirm`). `Dialog` (`ui/dialog.slint`) is the shared shell: dim background, Esc, Tab trap, card capped to the window height. `QuickOpen` is its own overlay because the search box must own the keyboard from the first frame.
- `Dialog`'s key scope wraps the card, so Tab walks its controls and Enter or Esc left over reach it; a 1 px `FocusScope` after the card (Tab skips a zero-size one) and the Shift+Tab check keep focus from leaving for the window behind.
- A dialog or overlay takes focus when it opens and must hand it back to the editor when it closes (`editor.focus-editor()`), or the next keys go nowhere.
- Theme and language are saved the moment they change (`theme-changed` / `language-changed`), and so are word wrap, text size and the sidebar (`editor-settings-changed`); each skipped when the value equals the stored one so start-up never writes. Window size only on a normal exit. Every save goes through `Settings::save_changes`, which writes only what this window changed over what is on disk: there is one window per project.

## Files, tabs and projects

- `watch.rs` watches open paths and their inodes with inotify. Directory events rearm the file watch after an atomic replacement. Watch results reach the window through `EVENTS`; only a current, clean tab can accept reloaded text. The loaded disk version also guards explicit saves, and a watch event never authorizes an overwrite.

- A file is never changed except by a save the person asked for. Saving writes a temp file next to the target and renames it over; it keeps permissions, follows a symlink to the real file (a hard link, another owner or group, an ACL or `user.*` attribute on the file or one the temp file got from the folder, or a folder that takes no new files is written in place instead; `security.*` does not count, or SELinux would make every save in place; if that write fails, the temp copy moves to a `.bad.` name that no later save reuses and `SaveError::Kept` shows it), and writes back the BOM and the line endings the file had (unless an `.editorconfig` sets `end_of_line`). A file that changed on disk after it was read is not overwritten: the first Ctrl+S says so, the second replaces the version that was warned about (`Doc::warned`). Read-only files are not replaced (renaming would ignore that). A file is read as UTF-16 (only with a BOM), else UTF-8, else Windows-1252 (every byte maps to a character and back), and saved in that encoding; a character Windows-1252 lacks refuses the save before anything is written (`SaveError::Unencodable`). The notice bar offers a conversion to UTF-8 (`notice-doc` is the document it is for, 0 for a plain notice; `Doc::suggest_utf8` leaves out `.reg/.bat/.cmd/.inf`); converting only marks the document modified. Text with NUL after decoding and broken UTF-16 open with `Buffer::read_only`: every public edit method of `Buffer` ignores the call (a new one must too) and `Doc::write` refuses, Save As included. Anything that is not a regular file (a pipe would freeze the window) is refused with a message. Files over `Tabs::limit` (the `max_file_mb` preference) get a question offering `Tabs::open_tail`: the last `limit` bytes, from a line start, `Doc::partial`, read-only (a save would lose the rest). `read_text` (search, link completion) has its own fixed 20 MB. A lone `\r` opens with a warning (`Doc::lone_cr`), because a save rewrites it.
- `.editorconfig` is read again on every save, so `Doc::write` can edit the buffer (`Editor::tidy`, one undo step), even when the save then fails: a new save path in `main.rs` must redraw the editor when `buf.revision()` changed. `Editor::set_name` resets the indent settings, so `Doc::indent_as` runs after it. `charset` and `max_line_length` are not read. The tab width is per document (`Buffer::tab`: `.editorconfig` `tab_width`, then `indent_size`, then Preferences); `refresh_editor` hands the preference to the document on screen.
- Ctrl+Shift+F is the quick-open overlay with `quick-lines` set. `project::grep` runs on a thread once the typing pauses for 200 ms (from 2 characters; `grep_timer`, and the open texts are copied only then); `grep_generation` stops older ones, and closing the overlay (`quick-closed`), and drops their answers (`Event::Found`). The old rows stay, under "Searching…", until the answer. The overlay's list is a `ListView`: 500 instantiated rows froze the window for 2 s in a debug build. Open tabs are searched from memory, other files through `doc::read_text` (same decoding as opening).
- **One window per project folder.** `instance.rs` is keyed by an FNV-1a hash of the canonical folder (`project_key`; `DefaultHasher` is not stable across builds, and a test pins the value). `fastedit DIR` brings the existing window forward; `fastedit FILE` goes to the window of the nearest open ancestor folder (as a tab), else opens its own window; a window that already has a project starts a new process for another folder. Starting with no arguments always opens a new window.
- `instance.rs` is shared with FastHello, which is the master; FastEdit's and FastHello's copies are identical. The other Fast apps still carry an older or app-specific copy (FastSync does not trim the command) and were not touched.

## Translations

- UI strings use `@tr()`; strings built in Rust go through the `Tr` global in `ui/main.slint`. Never `format!` user-visible text in Rust (the window title only joins names).
- `.po` files are generated by `dev/gen_po.py` (edit its table, run it, commit both). Slint's gettext context is the component name (`Main`, `SettingsDialog`, `QuickOpen`, `ConfirmDialog`, `Tr`...). A new `@tr` string needs an entry in every language. A string with a count needs its own singular string for `n == 1`, with its own entry.
- Language = `settings.language` (`""` = system locale). To check a translation run the snapshot script with `LC_ALL=pt_BR.UTF-8 LANGUAGE=` (`LANGUAGE`, often `en_US`, beats `LANG`) or put `language = "pt_BR"` in a scratch settings file.
- Appearance = `settings.theme` (`""` = follow the system, `"light"`, `"dark"`). `THEMES` and `theme_index` in `crates/app/src/main.rs` keep the order of the list, and a test checks they agree. `Family.dark` reads the drawn background, so it stays right in every state.

## Conventions

- Rust 2024, `rustfmt` max_width 120, clippy `-D warnings`. Comments explain *why*, not what. A shortcut with a known limit says `shortcut: <the limit>, <when to upgrade>`.
- Settings are serde TOML with `#[serde(default)]`; add a unit test for each new option so old files keep loading.
- Settings path: `$XDG_DATA_HOME/FastEdit/settings.toml`.
- Update `README.md` when behaviour changes, and this file when you learn something non-obvious.

## Testing

- `cargo test`. Manual harnesses go in `dev/`, must never capture the whole screen, and must never click or type at hard-coded coordinates.
- Never `pkill -f` with a pattern that appears in your own command line; kill by PID.
- Real keys on a private Xvfb: `xdotool windowfocus <id>` first (there is no window manager, so nothing has the focus otherwise), then `xdotool key/type` with no coordinates; `type` needs `--` before text that starts with `-`. Wait for the first paint (a black top-left pixel means nothing is drawn yet) before a capture, or it proves nothing. A debug build takes over a second to paint.
- A private `XDG_RUNTIME_DIR` (mode 0700) and `XDG_DATA_HOME` keep the single-instance sockets and the settings out of the real session.

### Verifying UI changes

- After any Slint UI change, run `scripts/ui-snapshot.sh <page>` and read the PNGs (empty, single, many) before saying the change is done. It uses a private Xvfb and canned data, so it never reads or changes the real system.
- Specifically check: rows don't stretch when a list has 1 item, selection bars sit at the left edge, text is not clipped by the window edge, the tab strip keeps the open tab visible, counts read right at 1, and empty or error states don't throw errors.
- Controls in a row are the same height (32 px); search boxes and dialog cards use the kit's components (`SearchBox`, the card in `docs/UI-STYLE.md`).
- If you can't launch it (a file dialog needs the portal), say so explicitly and list what the owner should test manually.

## GitHub flow and releases

Work on branches, PRs to `master`. CI: `ci.yml` (fmt, clippy, tests, MSRV, metainfo/desktop validation), `appimage.yml` (AppImage on every push/PR; on a `v*` tag it attaches to the release), `flatpak.yml` (bundle on every push/PR; on a `v*` tag it also publishes the signed remote and the landing page to GitHub Pages, then attaches the bundle), `virustotal.yml` (scans the AppImage and the Flatpak after their workflows; needs the `VIRUSTOTAL_API_KEY` secret). `RELEASING.md` has the one-time setup and the steps. Never commit or push on the owner's behalf.

Release gotchas (each one broke a first release):

- Bump the version in `Cargo.toml`, then run `cargo check` and commit `Cargo.lock`: CI uses `--locked`, so a stale lock fails every job.
- The metainfo needs a `<release version="X">` for the tag, or `flatpak.yml` fails.
- `appimagetool` builds `.DirIcon` from a PNG at the AppDir root, not from the SVG. The icon must follow `docs/ICON-STYLE.md` (the same tile shape for every Fast app, flat colors only; FastEdit is `#c2417f` with a text cursor). Regenerate `packaging/io.github.evandro777.FastEdit.png` when the SVG changes: `convert -background none -density 384 packaging/io.github.evandro777.FastEdit.svg -resize 256x256 packaging/io.github.evandro777.FastEdit.png`.
- The first tag needs the one-time setup in `RELEASING.md`: the signing key and its secret, Pages, and the `v*` tag rule on the `github-pages` environment.

## Flatpak

App id `io.github.evandro777.FastEdit`; `flatpak/build.sh --devel` installs `...FastEdit.Devel` next to a release. Needs `flatpak-builder` and `org.freedesktop.Sdk//26.08` + `org.freedesktop.Sdk.Extension.rust-stable//26.08`. The runtime version `26.08` appears in five places (the manifest, the container image tag, the rust-stable install and its `GITHUB_PATH` line in `flatpak.yml`, and the header of `flatpak/build.sh`): bump them together.

- Auto-update = our own signed OSTree remote on GitHub Pages (`flatpak.yml`: `bundle` + `test` → `pages` → `release`), deployed on `v*` tags only. Every deploy replaces the whole site, so never deploy Pages from another trigger. The public key is `flatpak/signing-key.b64` (base64 of the binary export, made by `flatpak/new-signing-key.sh`); the private half is the secret `FLATPAK_GPG_PRIVATE_KEY`. See `docs/FLATPAK-SIGNING.md`.
- `finish-args` has `--filesystem=home` on purpose (an editor reads and writes the person's projects; the file-chooser portal grants one file at a time). Nothing else beyond display and IPC. The build vendors crates (`cargo vendor`), so `flatpak/vendor` must not be in the manifest's `skip:`.
- Inside the sandbox `FLATPAK_ID` is set. The single-instance sockets live in `$XDG_RUNTIME_DIR/app/$FLATPAK_ID/`, the only directory shared between `flatpak run`s (`instance.rs` does this).
- **Flathub policy:** manifests must NOT contain AI-generated content and AI must not open the submission PR. Do not write a Flathub manifest or submission text for the owner; `docs/FLATHUB.md` explains the process.

## Open items

- Screenshots for the README, the metainfo and the landing page come from `scripts/docs-screenshots.sh` (`docs/screenshots/<page>-light|dark.png`): re-run it after a visible UI change and commit the PNGs.
- Not tested on a real desktop yet: the open/save/folder dialogs (xdg portal), Flatpak file access, dead keys and an input method with the real keyboard, and Wayland.
