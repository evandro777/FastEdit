# AGENTS.md: FastEdit

Notes for AI agents and contributors. Read this before changing anything.

## What this is

A **light and fast** Linux text editor in Rust + Slint, for Markdown notes first and source code too: syntax highlighting, a folder opened as a project (file tree, Ctrl+E quick open), tabs, one window per project folder. Priorities: fast start, low memory, simplicity. Started from the FastHello template (see its `docs/UI-STYLE.md` for the shared look of the Fast apps).

Not built yet (named so nobody assumes they exist): live watching of the project tree (it is scanned again when the window gets the focus and when quick open or the search opens: `scan_again`; `Event::Scanned` with `first: false` goes through `Project::refresh`, and a new way to change `Project` from the window must bump `Project::edits`), split panes, an IME composition preview (committed text works), reading `.markdownlint.yaml`.

The notice bar has a tone: `notice` is a failure (red), `warn` something to know (amber), `toned(…, 2)` neutral news.

## Layout

```txt
Cargo.toml                workspace, release/fast profiles
(the editor itself is the FastCodeEdit repo, `../FastCodeEdit`, a git dependency pinned by tag: see "The editor in FastCodeEdit")
  code-edit                 the editor without a window, shared with other apps and unaware of FastEdit: text and undo (buffer.rs), soft wrap (wrap.rs), keys, mouse and the colored runs (editor.rs), JSON/XML format (format.rs), syntect (highlight.rs)
  code-edit-slint           the Slint side: ui/editor.slint (the text surface, see below), ui/host.slint, src/keys.rs, host.rs
crates/core/              UI-independent logic. No Slint here, so it is unit-tested without a window
  editor.rs                 re-exports `code_edit::editor` and adds the Markdown editing (`MarkdownEditing`, `new_editor`)
  doc.rs                    reading and saving a file safely; the list of tabs
  complete.rs               what to offer inside a Markdown link target: folders, files, a file's headings
  editorconfig.rs           `.editorconfig`: indent rules on open and Save As, trim/newline/line ending read again at each save
  spell.rs                  spell check: Hunspell dictionaries (spellbook), what is checked, word splitting, word lists
  lint.rs                   markdownlint's rules and their fixes; runs on every save, so a fuzz test keeps it from panicking or losing a letter
  project.rs                scan a folder, tree rows, fuzzy ranking for Ctrl+E, grep for Ctrl+Shift+F
  syntax.rs                 the first syntax error of a JSON, XML, TOML or YAML text
  settings.rs, files.rs     settings TOML; private atomic writes (files.rs is the same in every Fast app)
crates/app/               Slint UI + main.rs; build.rs compiles ui/ and bundles translations/
  src/main.rs               the application state (`App`) and every handler; events from other threads come back through `EVENTS`
  src/disk.rs, quick.rs     what the window does about files changed on disk; what fills the quick-open overlay
  src/mdview.rs             what fills the Markdown view: blocks, images, the code colors (`SYNTAX`)
  src/tree.rs, routing.rs   the file tree's actions (new, rename, trash); which window opens what the command line names
  src/system.rs             other programs and fontconfig (`gio trash` runs on a thread: `Event::Trashed`), the export write
  src/prefs.rs              saves each preference as it changes
  src/instance.rs           single instance over a Unix socket, with an optional key (one per project folder). Same file in FastHello (the master)
  src/fixtures.rs           canned data for the snapshot script (debug builds only)
  ui/main.slint             the window, and FastEdit's right-click menu; sidebar.slint, quickopen.slint, dialog.slint, menubar.slint
  ui/mdview.slint           the Markdown view (Ctrl+M); crates/core/src/markdown.rs splits the text into its blocks
  ui/family.slint, about.slint, controls.slint   the Fast family kit, copied verbatim from FastHello
packaging/                .desktop, SVG icon, 256px PNG icon (the AppImage .DirIcon), metainfo
appimage/build.sh         AppImage + .zsync (host libs, not bundled); CI: appimage.yml
flatpak/                  manifest, build.sh, new-signing-key.sh; CI: flatpak.yml. `--filesystem=home`: an editor needs the files
docs/                     landing page (`site/index.html`), `screenshots/`, FLATPAK-SIGNING.md, FLATHUB.md, ICON-STYLE.md, UI-STYLE.md
dev/gen_po.py             writes the .po files from one table
scripts/ui-snapshot.sh    renders pages on a private Xvfb with canned data (env FASTEDIT_FIXTURES=empty|single|many, FASTEDIT_PAGE=main|welcome|quick|confirm|rename|trash|settings|settings-editor|settings-files|about|goto|tree...; the script's `PAGES` is the full list) to target/ui-snapshots/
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
- After editing Rust, run `cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test` (`--all-targets` as CI does, or test code is never linted). Re-read the surrounding block to confirm no braces, lines or whole components (e.g. pages) were deleted.
- After changing dependencies (`Cargo.toml` or `Cargo.lock`), also run `cargo audit`: CI runs it and fails on known vulnerabilities (warnings such as "unmaintained" do not fail). Fix with `cargo update -p <crate>`.
- After any change, also run `cargo build --profile fast` so the binary is built and cached for the owner's manual testing.

## Architecture decisions

- **Software renderer only** (`winit` + `software`, forced in `main.rs` and in `Cargo.toml` features with `default-features = false`): ~27 MB RSS versus ~108 MB with the GL renderer.
- No async runtime. Work (the folder scan, the file dialogs, loading the grammars) runs in threads and comes back as an `Event` in `EVENTS`, with `thread-event` waking the window; the state lives on the window's thread and is not `Send`.
- Never hold a `RefCell` borrow while calling something that can come back into a handler (`ui.invoke_paste()` ends in `typed`). `relayout` uses `try_borrow_mut` for the same reason.
- Keep dependencies few and light. The editor adds `syntect` (only `default-syntaxes` + `regex-fancy`, no themes, no `plist-load`), `unicode-linebreak` and `rfd` (only `xdg-portal`, which reuses `zbus`), plus `rustix` (`fs`, already in the tree; the fast binary grew 2 KB) to list a file's ACL and tags before a save, which std cannot, and `x11rb` (already in the tree through winit) to ask which windows are on this workspace, and `ignore` for its `gitignore` matcher only (with `globset`, about 70 KB of code in the fast binary), and `spellbook` (Hunspell dictionaries; the fast binary grew 0.55 MB; pt_BR + en_US add about 28 MB of memory while spell check is on, nothing while it is off), and `saphyr-parser` (YAML events only, to find the first syntax error; TOML uses the `toml` already here).

### The editor surface (why it is built this way)

Slint has no editable rich text, and one `TextInput` holding the whole file was measured: 4 ms per key at 100 lines, 38 ms at 1 000, 170 ms at 5 000 (Slint lays out the whole text on every edit). So `Editor` in `crates/code-edit-slint/ui/editor.slint` only **draws**: the visual rows in view as colored `Text` items, the selection as rectangles under them, the caret over them. Rust (`crates/code-edit/src/editor.rs`) owns the text, caret and selection and handles every key and click. Now a key costs about 1.6 ms at 5 000 lines and 7 ms at 100 000 (`FASTEDIT_BENCH=<keys>` in a debug build; build with `CARGO_PROFILE_DEV_OPT_LEVEL=3` to measure, the unoptimised numbers mean nothing).

- **The menu bar is ours (`ui/menubar.slint`), not Slint's `MenuBar`**: 1.19's answers the mouse only (no way to open or walk it from the keyboard), and its shortcuts fire before every handler, which took Ctrl+V away from text fields. Ours binds no keys: `shortcut` is a label, and a pick runs what the key runs (`run-item`: `app-key` or `editor.shortcut`). A new menu item with a shortcut needs the key handled there too. The menu model is the `menus` property of `Main`.
- **The command palette (Ctrl+Shift+P, or `>` in Ctrl+E) is that model** (`command_rows` in `quick.rs`), so a new menu item is listed by itself. Its group names are header rows, and each holds a placeholder in `App.commands`, so a row's index still finds its command. A pick calls `run-item` from a zero Timer: it takes `app` again, and one that opens a box must run after the palette is gone and the editor has the keyboard back.
- **Alt opens it on release** with nothing in between (`alt-armed`, in `main-keys`' capture handlers), also while the bar is hidden. The find bar sits inside `main-keys` so Alt and the window shortcuts work from its box.
- **Alt and window switching** (test with a second window on the Xvfb): leaving with Alt held (Alt+Tab) delivers a made-up release before the deactivation, so a menu deactivated right after opening is dismissed (`fresh`). A menu deactivated later stays: it still has the keyboard on return. A window-manager shortcut (Alt+F10) grabs the keyboard, and winit answers the focus move with made-up (`is_synthetic`) Alt release/press events that Slint passes on; the `on_winit_window_event` hook in `main.rs` drops them and clears `alt-armed`, or the real release opens the menu. Untested on a real desktop. **Moving focus inside a `focus-lost` handler panics** ("RefCell already borrowed"): do it from a Timer.
- **A bare modifier key arrives as a control code** (Control is `\u{11}`, "Q"; right Control `\u{16}`, "V"; Super `\u{17}`, "W"). `ctrl_letter` returns `None` for the modifiers: read a shortcut's letter only through it. Backspace is `\u{8}`, which it still reads as `h` (the Ctrl+H arm checks the text).- **A 1 px invisible `TextInput` (the "sink") has the keyboard.** Its `key-pressed` sends non-text keys to Rust (`key`); text, dead keys (ç, ã) and input-method commits arrive through its `edited`, are handed to Rust (`typed`) and cleared. Copy puts the selection in a second `TextInput`, `clip` (`visible: false`), and calls `copy()`: in the sink a 10 MB copy took 3.6 s and 1 GB, because the sink is laid out. Paste calls the sink's `paste()` and gets it back as `typed`; it is still slow (about 4 s and 900 MB for 10 MB, as Slint places its cursor by laying out the pasted text), and was slower through `clip`. This keeps Slint's own clipboard and IME code without a dependency. The sink must be `single-line: false` (with `wrap: no-wrap`): a single-line input turns a pasted line break into a space. Window-wide shortcuts (Ctrl+E, Ctrl+S...) are taken one level up in `main-keys.capture-key-pressed`.
- **Ligatures**: Slint (parley) applies the font's default ligatures and has no `font-features` property, so "on" needs no code. "Off" (`settings.ligatures`) makes `Editor::spans` cut a run between two adjacent ASCII symbols; each run is its own `Text`, so the font cannot join them. The font list (`mono_families`, `fc-list`) is built when Preferences first opens.
- **Whitespace marks** (`Editor::marks`) are their own layer of `Text` items under the colored runs, so the runs are not cut at every space. A tab comes as a run of its own (`→` padded to its width); `main.rs` splits those into `tab-marks`, drawn as a line and arrowhead as long as the tab, not as a glyph.
- **App features go through `Editor::ext` (`Extension`: paste, Ctrl+letter, menu action)**, not calls beside the editor, so macro replay reaches them. The surface names nothing of FastEdit's: underlines are `errors`/`warnings`, row backgrounds `blocks`, completion icons `kind-icons`, and an app with its own right-click menu sets `custom-menu` (FastEdit's is in `main.slint`). Its own strings (Cut, Copy, Paste, Select all) are in context `Editor`, so every app's `.po` table needs them.
- **Monospace is required**: a click becomes a row and column by dividing by `char-width` and `line-height`. Slint takes **one concrete font family name**, not `monospace`, so `main.rs` asks `fc-match monospace`.
- **Slint rounds measured heights up to whole pixels.** A row pitch from a 10-line probe was 0.004 px too big per row, and that is 30 px by row 7 000. `line-height` is measured on one line at 1000x the font size. Measure a long thing, never a short one multiplied.
- `line-height` is the row pitch: 1.4 x the font's line, rounded to whole pixels, with text centered in it. Column 0 is at `left` (`pad`): every x in the surface starts from it.
- The link completion list is part of the editor surface, not a popup window: while it is open the sink takes unmodified Up, Down, Enter, Tab and Esc before Rust sees them. Only a change of the text opens it (`App.completed` is the revision last looked at), so moving the caret into a link or Esc leaves it closed.
- The right-click menu is a zero-size `ContextMenuArea` opened with `show()`; its items go through `key` with Ctrl, so they use the shortcuts' clipboard path. A pick from its submenu leaves nothing with the keyboard once the menu closes (calling `focus()` inside `activated` is too early): `refocus` asks again from a Timer, unless `covered` (the pick opened a dialog, which must keep the keyboard: a new overlay opened from this menu depends on it).
- **The measuring probes (`Text` at 1000x) leak their natural size into the layout they sit in.** `Editor` pins `preferred-width/height`/`min-*` to 0, or the editor becomes 8 000 px wide and `cols` 997.
- An empty `Text` in a `HorizontalLayout` still takes room (about 17 px in the emoji font): give it `min-width` and `max-width` 0.
- A child that sets only `width` is **centered** in its parent: a selection bar needs `x: 0px` and `height: parent.height`.
- In Markdown, continuation rows hang under the text (`wrap::hang`, `Row::indent`): a column from `Wrapped` includes the indent, tab stops count from after it. With `limit_editor_width` the editor caps `cols` and moves `left` and the line numbers to center.
- `wrap.rs` must break rows exactly as Slint would (it no longer has to match a TextInput, but the width in columns and the UAX #14 rules are what people expect): words move whole, trailing spaces hang, a word longer than a row breaks anywhere.
- A column is a screen column: a tab goes to the next multiple of the document's tab width (`wrap::width`), counted from the start of the visual row, and `spans` sends it as spaces.
- More carets (`Editor::extra`) are bare offsets, valid only at revision `extra_rev`, so an edit that did not go through `at_each` drops them. A new editing key must go through `at_each` or call `single_caret`. Alt+click is mouse kind 4; it must clear `alt-armed` in `main.slint`, or releasing Alt opens the menu.
- Ctrl+/ arrives as `"/"` (seen on Xvfb), which `ctrl_letter` does not read: `keys::handle_key` takes it by itself. It also takes Shift+Insert: left to the sink, it pastes the X11 mouse selection instead of the clipboard.
- In JSON and XML, Enter after `{`, `[` or an opening tag indents one more and puts the closer on its own line (`Editor::opening_enter`).
- Known limits: every other character is one column (`shortcut:` in `wrap.rs`), so wide or combining characters drift; there is no caret affinity, so End on a wrapped row lands before the space that wraps.
- Lines over 10 000 bytes are not parsed for colors (`LONG_LINE`): it was 286 ms per key on a 500 KB line.
- Highlighting is parsed lazily (`highlight.rs`): the parser state is saved every 16 lines, the tokens of the lines in view are cached, and a view more than 2 000 lines past the last saved state starts afresh 100 lines above (a fence opened further up is then missed until the next one). The bundled Markdown grammar does not hand fenced code to the language's grammar, so `highlight.rs` parses the body with that grammar itself (`Snapshot::fence`), opening and closing where the Markdown grammar's `markup.raw.code-fence` scope does (it differs from CommonMark: no fences in quotes, and some indented openings are missed). What the inner grammar leaves plain stays `Role::Code`. It also does not see a heading that directly follows a paragraph line.

### The editor in FastCodeEdit

`code-edit` and `code-edit-slint` live in `../FastCodeEdit` (its README says how an app uses them). `crates/core` and `crates/app` depend on them by `git` + `tag` (three entries in `Cargo.toml`, plus the same tag in `flatpak/cargo-config.toml`, which must be changed together). FastDB and FastApiClient use the same crates, so a change there can break all three: build and test each. `FastApps/.cargo/config.toml`, a folder above the repos that CI never sees, patches the two crates to the sibling folder, so an edit there shows up here without a tag. It needs the git source to be loadable too: until the tag is pushed, build with a throwaway clone and git's `url.<clone>.insteadOf` and `CARGO_NET_GIT_FETCH_WITH_CLI=true`. After a new tag, bump it and run `cargo update -p code-edit -p code-edit-slint` with that override moved aside, so `Cargo.lock` names the git source.

### Git

- `crates/core/src/git.rs` parses `git status --porcelain=v1 -z --no-renames` (so every entry is one path; unstage and diff need no rename case). `crates/app/src/git.rs` runs the `git` program on threads (`Event::GitStatus`, `GitDone`, `GitDiff`), no library. Every call passes `-c core.fsmonitor=false`: status runs by itself on focus, and a downloaded folder's `.git/config` must not start a program. The diff uses `--no-ext-diff --no-textconv`. Hooks, signing and clean filters still run on commit/add: that is git's normal behavior.
- Status is asked for on the first scan, window focus (`Event::Rescan`), every save (`list_in_project`) and after every action; `generation` drops old answers. `App.git.changes` is sorted by `rel` (`git::badge` binary-searches it for the tree's letters).
- The Changes panel (`ui/changes.slint`) replaces the tree in the sidebar when `sidebar-mode` is 1 (Ctrl+Shift+G, View > Source control). A conflict is never "staged"; its discard is off. A file git does not know is moved to the Trash on discard (`confirm-kind` 6).
- A diff opens as an untitled read-only `Doc::from_diff` named `<rel>.diff` (`Doc.diff`: it has no path, so no session, recovery or save; `spell_off`; no "read-only" notice). The same file's diff reuses its tab. The colors are `markup.inserted/deleted` in code-edit's `classify` (FastCodeEdit: needs a tag and the three `Cargo.toml` entries bumped before a release build outside the sibling checkout).
- Flatpak: the runtime may not have `git`; the panel then says "git was not found". Untested in a real Flatpak.

### Spell check

- Marks are `lint::Problem`s with `rule: lint::SPELL` in `Doc.spelling`, apart from `Doc.problems`, and good only for revision `Doc.spelled`: read them through `Doc::spelling_now` or `spelling::marks`. Whatever changes the answer without changing the text (file type, dictionaries, word lists) calls `Doc::forget_spelling`.
- `Doc.spell_off` (View > Check spelling in this file, `spelling::action` `spell-file`) switches it off for one tab until it closes, not saved; `spelling::pending` is the one gate, so any new way to start a check must go through it.
- A check runs on a thread (highlighting a whole file is too slow for the window's) after the lint's pause, once per revision (`Doc.spell_asked`); a newer one cancels it.
- Dictionaries load on a thread only while the preference is on (about 130 ms for pt_BR + en_US). `pt_BR.aff` starts with a byte order mark, and some `.aff` files are Latin-1 (`spell::encoding`).
- The grammar splits source into comments (`Role::Muted`) and strings (`Role::Code`); Markdown goes by pulldown-cmark's `Text` events.
- The built-in tech list (`core/src/tech-words.txt`, from cspell's software-terms, license beside it) is not Hunspell: `Words::with_tech` adds it to the word lists, `Settings::spell_tech` switches it, and Preferences shows it as a first row named `spell::TECH` (its label is worded in `main.slint`; `dictionary_picked` handles it apart from `spell_languages`). It is letters only and 4+ long, because `split_words` splits at digits and humps: `PostgreSQL` is checked as `Postgre` + `SQL`, which no list helps.
- Snapshots never load the machine's dictionaries (`spelling::demo`, `fixtures::dictionaries`).

### Markdown lint

- JSON, XML, TOML and YAML use the same pipeline: `Doc::relint` gives one `lint::SYNTAX` problem (message in `Doc::syntax_error`) from `core/src/syntax.rs`. `Doc::syntax` says which: JSON and XML by grammar, TOML (no grammar) and YAML by the name. TOML and YAML are check-only, so they are not in `code_edit`'s `Lang`, which formats and FastApiClient uses. A duplicate JSON key is a check of FastEdit's only (`format::json_duplicate_key`), so formatting still works on it. `checked` in `main.rs` decides what is checked. `relint` must set `linted` even when it finds nothing or skips the text, or `lint_timer` restarts for ever.
- Ctrl+Shift+I on a `formattable` text is taken by the window (`format_document`), not by `code_edit`: FastApiClient has its own rules for when a body may be formatted.

- MD009 keeps what the parser reads as a hard break (`BREAK` flag), and only warns where removing blanks would leave a lone `\` that becomes one.
- MD022, MD031 and MD058 add no blank lines inside a list (`LIST` flag): one would make it loose.
- Each language has a check preference and an auto-format one. What a save formats is `Doc::auto_format`, set from the window by `set_auto_format` before every save; a new save path must call it. `markdown_format` is an `Option` only to take `markdown_lint`'s value from old files.
- Fixes run unasked on save, so a rule that could change what a document means warns instead. The marker-moving ones (`CHECKED` in `lint.rs`) are kept only when the text still parses to the same events.
- `Doc.problems` holds byte ranges for one revision (`Doc.linted`): never use them against a changed text. `refresh_editor` starts `lint_timer` when they are stale, so no key pays for a lint.
- `lint::tests::the_projects_notes_are_left_alone` keeps the repo's own `.md` files free of problems.

### Macros

Steps are recorded in `on_key`, `on_typed` and `on_editor_action` and played by `Editor::play` as one undo step (`Buffer::begin_group`). A new way to edit or move the caret must record a `Step` too. While playing nothing is wrapped (`Editor::playing`): a key that reads `wrapped` needs a by-lines branch, or it sees stale rows (wrapping after each step took 16 s on 20 000 lines).

### The Markdown view

- `Doc.view` (per tab, not saved) puts `MarkdownView` over the editor; `Editor.suspended` sends `focus-editor()` to the view, so keys never reach the hidden text. That only works when focus is asked for again: `arrive` does it after every tab change (without it, keys stayed with whatever was hidden). The blocks are built only when the view is shown (an empty model otherwise), and every block is instantiated, with no virtualization: about 47 MB at 5 000 lines and 119 MB at 20 000, a choice for big documents.
- Slint's `StyledText` (1.19, no feature flag) draws paragraphs and lists with bold, italic, strikethrough, code and links, wrapping across the mixed runs, and `link-clicked` works. It has **no headings** (a compile error in `@markdown`, `Err` from `from_markdown` at runtime), no images, quotes, rules or tables, and no font weight: so `markdown.rs` (pulldown-cmark, already pulled in by Slint) cuts those out as blocks. A heading is a plain `Text` (semibold, bigger; its inline markup is dropped) because `StyledText` has one font per block: a leading emoji is split off (`split_emoji`) and drawn in the emoji font (`emoji_family()`, from fontconfig), the only way to get color emoji without the emoji font's wide spaces. An emoji inside a paragraph still goes through fontconfig's fallback, which can pick a black-and-white symbol font. The view takes the full width, or is centered at about `settings.markdown_width` characters with `settings.limit_width`. `markdown::join_soft_breaks` runs on paragraphs and list items as they become `StyledText`, which would break the line at every newline. `StyledText` has no line height, so `markdown::list_items` cuts a list into rows (`ViewBlock.rows`) that the view spaces apart (`measure`, and `export_css` for the HTML); a table is a grid of `StyledText` cells whose column widths come from the longest cell (taken from the view's width: the layout's own width would be a binding loop); The view and the export parse with `markdown::gfm()` (task lists, alerts, footnotes); the lint stays on `options()`, since it rewrites files. `prepare` turns footnote references and definition labels into superscript numbers, and `<a href>` into a Markdown link. What `shown_as_source` lists is rendered by neither: keep the two in step. StyledText refuses every HTML tag but `<u>` and `<font>`, and one refused tag shows the whole paragraph as source: `prepare` turns inline HTML into Markdown or drops it (a table cell's `<br>` is done at the cell), and `html_blocks` draws an HTML block's text, headings, images and rules (page breaks too); only one with a table, `pre`, script or style is shown as source.
- A code block is a `StyledText` too: `markdown::code_markup` escapes the code and colors it with `<font color>`. The color is part of the text, so each block is built twice (light and dark) from the `SYNTAX` table in `mdview.rs`, which a test keeps equal to `Syntax` in code-edit-slint's `editor.slint`. Not `selectable`: a copy would carry no-break spaces.
- File icons: `project::file_kind` picks an index, `ui/fileicon.slint` the Seti glyph (`ui/icons/seti/`, MIT) and its color (tree, quick open, tabs; a tab makes room with `TabItem.lead`). A new kind goes at the end of all three lists.
- The software renderer ignores `transform-rotation` on an `Image`: the tree's chevron is a `Path` with two sets of commands.
- In a `VerticalLayout` the blocks need `alignment: start`, or a short text is stretched into gaps. A `Rectangle` around a `Text` collapses to 0 height; give it a `VerticalLayout` child with padding instead.
- **Export as HTML** is in the File menu (so it works from the Markdown view too) and in the editor's right-click `Markdown` submenu: one entry, which asks about local images first (`ask_export`, `confirm-kind` 5). (`crates/core/src/html.rs`, `Event::Export` in `main.rs`) uses pulldown-cmark's HTML writer (feature `html`) with the view's `options()`; only code blocks (colored as `<span class="tN">`, N = `Role`) and image targets are intercepted. The CSS is `export.css` + `export-dark.css` plus the `SYNTAX` colors (`export_css`). Raw HTML goes through `html::sanitize`: listed tags and attributes are written anew from `html::pieces` (`style` keeps only page-break declarations), comments go, other tags show as text, and `javascript:`, `vbscript:` and `data:` link targets become `#`, so a shared page runs no script from the document. The only script is `crates/core/src/copy.js`, added when there is a code block: it puts a Copy button on each `div.code` (not on HTML shown as source), only where the browser has `navigator.clipboard`. The page is built and written on a thread (`Event::Exported`) through a temporary file (`write_page`): not `files::write_atomic`, which makes the parent folder 0700, so never use it on a person's folder. Headings get GitHub's anchors as ids, taken from the view's blocks (`html::anchors`), so both always agree; the view jumps with `reveal_anchor` and `Block::anchor` (Slint cannot index repeated items, so the block that matches `reveal` reports its own `y`). Each view block carries the 12 px gap under it (no layout spacing), so a quote's bar can run on (`Block::joins`). The save dialog (portal) is untested here.
- Images load from disk on the window's thread, relative to the file; remote images and failed loads show their alt text (no network code). Links: `http(s)`/`mailto` go to `xdg-open`, a path opens as a tab, and `#anchor` jumps to a heading or footnote.

## Look

- Native Fluent widgets on purpose: apps follow the system accent and light/dark mode. In Slint 1.19 the `Palette` colours are read-only; only `Palette.color-scheme` can be set (the Appearance setting does that).
- The text colors are the exception: the `Syntax` global in code-edit-slint's `editor.slint` has literal light and dark values per `Role` (the VS Code "2026 Dark"/"2026 Light" token colors, with the comment gray darkened in light and lightened in dark, so it keeps 4.5:1 on `Syntax.selection` too). They label code, not status, like a chart's series (see `docs/UI-STYLE.md`). Check new values for 4.5:1 on `#1C1C1C` and `#FAFAFA`. `Syntax.selection` (selection and find matches) is a faint literal blue, not the accent, which can be green; keep it faint, or links and dimmed markup on it stop being readable. `Syntax.found` is the stronger step for the find bar's current match only; the other matches get a `Syntax.match-edge` outline; the current one is framed with `Syntax.found-edge`.
- Tabs are the kit's `TabItem`, as wide as their names (at least 100 px) in a scrolling strip with a close button; Rust cuts names over `TAB_CHARS` (35) in the middle with `...`. The open tab scrolls itself into view (`reveal-tab`), since only it knows where it is. The kit's `TabBar` lays tabs out at their own width, start-aligned, so it is not used. Once the tabs outgrow the strip, a chevron button lists every open file (`tab-list`).
- `Dialog.spare-height` keeps a card's top still while its height changes (the Preferences pages).
- The find box (`ui/find.slint`) floats over the top right of the text and takes no room. `Editor.cover` adds that much room above line 1 and shifts the scroll by it (`settle`), so the text stays put and no row is stuck under the box; at the very top it does not scroll, so line 1 moves down instead of hiding under the box. Vertical positions in the editor start at `origin`, not `pad`.
- Ctrl+Tab and Ctrl+Shift+Tab step through the tabs and wrap.
- Pinned tabs always come first (`Tabs::set_pinned` keeps that, and `Session.pinned` is only a count). `request_close` is the one guard: closing the window ignores pins. Dragging a tab goes through `Tabs::move_tab`, which keeps that order; in the UI, Slint sends `clicked` before the pointer's `up`, so `clicked` ignores the release while `drag-from` is set.
- A `Tooltip` goes inside the `TouchArea` that covers its element: placed under it, it never sees the pointer.
- The tree's keyboard walk (Alt+1, `tree-focus`): the sidebar only exists while shown, so it takes the keyboard from that flag (`init` and `changed`). Which row comes next is `Project::walk` (Slint has no loops).
- The recent lists (`Recent`, `recent.toml`) are read again on every change, because windows share them.
- The files of a project are kept in `sessions/<project_key>.toml` beside the settings. `keep_session` runs from `refresh_chrome` and writes only on a change; `start_scan` must restore before the first refresh, or the empty window overwrites the list. What `restore` could not open is kept in `App.skipped` and written back by `Session::keep`.
- Crash recovery (`settings::Recovery`): every 3 s each dirty text that changed is written to `recovery/<window>.<doc>.toml`; the window holds `<window>.lock` while it has copies. A normal exit removes them. A start takes over the copies whose lock is free, into the file's own tab (`Recovery::recover`: `Doc::take_recovered`, one undo step, `Doc::recovered` until saved, reloaded or dismissed; the notice is `update_disk_notice`'s, its button `reload_recovered`; nothing is written until a save), or as an untitled tab when the file cannot be opened or edited or its tab already holds another crash's text; call it only after `main`'s last early return. `Format::base` is the hash of the file the text was typed over: when it differs, the tab gets no `disk_version`, so the save warns. A taken copy is renamed to the tab's, never removed first. `release` is `panic = "abort"`, so no hook can do this instead. Every field `Doc::write` reads to build the bytes (`crlf`, `bom`, `encoding`) must be in `doc::Format` too, or Save As after a recovery changes the file; so must a flag that forbids an action (`part_utf8`). An untitled recovered tab has no `path`: a rule that depends on the file's name or folder asks `Doc::origin`.
- The file tree is resized with `ui/divider.slint` (copied from FastApiClient: drag, double-click or Enter to reset, arrows to nudge) and hidden with `SidebarToggle` at the left end of the tab row, which stays put in both states. `sidebar_width` is saved 400 ms after the drag stops.
- **Flatpak pointers:** the sandbox has no cursor theme, so resize and text pointers show as a plain arrow. `flatpak_cursor_theme()` in `main.rs` (same as FastApiClient) reads `cursor-theme`/`cursor-size` from the settings portal, and the manifest shares the host's icon folders read-only and sets `XCURSOR_PATH`. Only checkable in a real Flatpak run.

## Dialogs and overlays

- Dialogs are in-window overlays (the last children of `Main`), not second windows: closing Main always ends the app and `scripts/ui-snapshot.sh` can capture them (`FASTEDIT_PAGE=settings|about|quick|confirm`). `Dialog` (`ui/dialog.slint`) is the shared shell: dim background, Esc, Tab trap, card capped to the window height. `QuickOpen` is its own overlay because the search box must own the keyboard from the first frame.
- `Dialog`'s key scope wraps the card, so Tab walks its controls and Enter or Esc left over reach it; a 1 px `FocusScope` after the card (Tab skips a zero-size one) and the Shift+Tab check keep focus from leaving for the window behind.
- The type list centers its current row from a 30 ms Timer: in `init` the list has no height yet. The `types` fixture opens it after the window is sized for the same reason, as do `find` and `replace` (revealing a match in an area with no height scrolls it away).
- A dialog or overlay takes focus when it opens and must hand it back to the editor when it closes (`editor.focus-editor()`), or the next keys go nowhere.
- Theme and language are saved the moment they change (`theme-changed` / `language-changed`), and so are word wrap, text size and the sidebar (`editor-settings-changed`); each skipped when the value equals the stored one so start-up never writes. Window size only on a normal exit. Every save goes through `Settings::save_changes`, which writes only what this window changed over what is on disk: there is one window per project.

## Files, tabs and projects

- `scan_files` returns each empty folder as a `dir/` entry beside the files; `Project::new` splits them off (`Project::folders`), so `Project::files` stays files only. A new consumer of the scan must do the same.
- What the scan leaves out is `ScanRules` (`App.scan_rules`): the person's patterns decide first, then the nearest `.gitignore`. The walk is ours, not `ignore::WalkBuilder`, which would drop what `.gitignore` hides before a `!` pattern could bring it back. A rules change during a scan sets `App.rescan`, since `scan_again` does nothing then.

- `watch.rs` watches open paths and their inodes with inotify. Directory events rearm the file watch after an atomic replacement. Watch results reach the window through `EVENTS`; only a current, clean tab can accept reloaded text. A reload is one undo step (`Editor::replace_all_text`; read-only texts and changes over 1 MB are loaded afresh, without undo). The loaded disk version also guards explicit saves, and a watch event never authorizes an overwrite.

- A file is never changed except by a save the person asked for. Saving writes a temp file next to the target and renames it over; it keeps permissions, follows a symlink to the real file (a hard link, another owner or group, an ACL or `user.*` attribute on the file or one the temp file got from the folder, or a folder that takes no new files is written in place instead; `security.*` does not count, or SELinux would make every save in place; if that write fails, the temp copy moves to a `.bad.` name that no later save reuses and `SaveError::Kept` shows it), and writes back the BOM and the line endings the file had (unless an `.editorconfig` sets `end_of_line`). A file that changed on disk after it was read is not overwritten: the first Ctrl+S says so, the second replaces the version that was warned about (`Doc::warned`). Read-only files are not replaced (renaming would ignore that). A file is read as UTF-16 (only with a BOM), else UTF-8, else Windows-1252 (every byte maps to a character and back), and saved in that encoding; a character Windows-1252 lacks refuses the save before anything is written (`SaveError::Unencodable`). The notice bar offers a conversion to UTF-8 (`notice-doc` is the document it is for, 0 for a plain notice; `Doc::suggest_utf8` leaves out `.reg/.bat/.cmd/.inf`); converting only marks the document modified. A file that is only partly UTF-8 is never converted (`Doc::part_utf8`). Text with NUL after decoding and broken UTF-16 open with `Buffer::read_only`: every public edit method of `Buffer` ignores the call (a new one must too) and `Doc::write` refuses, Save As included. A rename uses `renameat2` with `NOREPLACE` (`rename_new`). Anything that is not a regular file (a pipe would freeze the window) is refused with a message. Files over `Tabs::limit` (the `max_file_mb` preference) get a question offering `Tabs::open_tail`: the last `limit` bytes, from a line start, `Doc::partial`, read-only (a save would lose the rest). `read_text` (search, link completion) has its own fixed 20 MB. A lone `\r` opens with a warning (`Doc::lone_cr`), because a save rewrites it.
- Turning `.editorconfig` off is a global flag read by `style_for` (`editorconfig::set_enabled`), so no caller can forget it. Open documents take it through `Doc::restyle`. A pick from the status bar sets `Doc::own_indent` / `own_eol`, and that text no longer follows the rule for that kind (a new reader of `Style::crlf` or the indent keys must honor them).
- `.editorconfig` is read again on every save, so `Doc::write` can edit the buffer (`Editor::tidy`, one undo step), even when the save then fails: a new save path in `main.rs` must redraw the editor when `buf.revision()` changed. `Editor::set_name` resets the indent settings, so `Doc::indent_as` runs after it. `charset` and `max_line_length` are not read. The tab width is per document (`Buffer::tab`: `.editorconfig` `tab_width`, then `indent_size`, then Preferences); `refresh_editor` hands the preference to the document on screen.
- Ctrl+Shift+F is the quick-open overlay with `quick-mode` at `QuickMode.lines` (one mode for every list the overlay shows). `project::grep` runs on a thread once the typing pauses for 200 ms (from 2 characters; `grep_timer`, and the open texts are copied only then); `grep_generation` stops older ones, and closing the overlay (`quick-closed`), and drops their answers (`Event::Found`). The old rows stay, under "Searching…", until the answer. The overlay's list is a `ListView`: 500 instantiated rows froze the window for 2 s in a debug build. Open tabs are searched from memory, other files through `doc::read_text` (same decoding as opening).
- **One window per project folder.** `instance.rs` is keyed by an FNV-1a hash of the canonical folder (`project_key`; `DefaultHasher` is not stable across builds, and a test pins the value). `fastedit DIR` brings the existing window forward; `fastedit FILE` goes to the window of the nearest open ancestor folder (as a tab), else to a window without a folder (below), else opens its own window; a window that already has a project starts a new process for another folder. A start with no folder goes to a window without one on the current workspace (`desktop.rs`: `new` with no arguments, else `open <file>` per file), else opens a window. The forwarding process exits at once, so there is no way to wait for the file to be closed (`$EDITOR` use). Such a window listens on a second socket, `x<X window id>` or `w<unique>` (Wayland has no workspaces to ask about, so any is taken), and removes it in `start_scan` and on exit (`App.loose`). So that start does not recover a crashed window's texts: the next one that opens a window does.
- `instance.rs` is shared with FastHello, which is the master; FastEdit's and FastHello's copies are identical. The other Fast apps still carry an older or app-specific copy (FastSync does not trim the command). `raise` is the same in every copy: on X11 it asks the window manager as a pager does (`activate_x11`, needs `x11rb`), which also switches to the window's workspace; winit's `focus_window` alone did not. Test it on Xvfb with `metacity` and `wmctrl` (without a window manager nothing happens).

## Translations

- UI strings use `@tr()`; strings built in Rust go through the `Tr` global in `ui/main.slint`. Never `format!` user-visible text in Rust (the window title only joins names).
- `.po` files are generated by `dev/gen_po.py` (edit its table, run it, commit both). Slint's gettext context is the component name (`Main`, `SettingsDialog`, `QuickOpen`, `ConfirmDialog`, `Tr`...), the innermost declared one: a string inside `RecentRow` is filed under `RecentRow`, not `Main`. A new `@tr` string needs an entry in every language. A string with a count needs its own singular string for `n == 1`, with its own entry.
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
- `finish-args` has `--filesystem=home` on purpose (an editor reads and writes the person's projects; the file-chooser portal grants one file at a time). `--filesystem=host-os:ro` is for spell check: the host's Hunspell dictionaries (untested in a real Flatpak). Nothing else beyond display and IPC. The build vendors crates (`cargo vendor`), `flatpak/vendor` is skipped in the `..` source and added back by its own `dir` source as `vendor`, where `cargo-config.toml` looks.
- Inside the sandbox `FLATPAK_ID` is set. The single-instance sockets live in `$XDG_RUNTIME_DIR/app/$FLATPAK_ID/`, the only directory shared between `flatpak run`s (`instance.rs` does this).
- **Flathub policy:** manifests must NOT contain AI-generated content and AI must not open the submission PR. Do not write a Flathub manifest or submission text for the owner; `docs/FLATHUB.md` explains the process.

## Open items

- Screenshots for the README, the metainfo and the landing page come from `scripts/docs-screenshots.sh` (`docs/screenshots/<page>-light|dark.png`): re-run it after a visible UI change and commit the PNGs.
- Not tested on a real desktop yet: the open/save/folder dialogs (xdg portal), Flatpak file access, dead keys and an input method with the real keyboard, and Wayland.
