//! Canned data for `scripts/ui-snapshot.sh` (`FASTEDIT_FIXTURES=empty|single|many`): every page can be rendered with nothing
//! open, one short text or a project with several tabs, without reading anything from the real system.

use super::*;

/// Opens the dialog or state `FASTEDIT_PAGE` names, for the same script.
pub fn open_page(ui: &Main, app: &Rc<RefCell<App>>) {
    match std::env::var("FASTEDIT_PAGE").as_deref() {
        Ok(
            page @ ("settings"
            | "settings-editor"
            | "settings-languages"
            | "settings-files"
            | "settings-whitespace"
            | "settings-spelling"),
        ) => {
            ui.set_settings_tab(match page {
                "settings-editor" => 1,
                "settings-languages" => 2,
                "settings-files" => 3,
                "settings-whitespace" => 4,
                "settings-spelling" => 5,
                _ => 0,
            });
            if page == "settings-spelling" {
                ui.set_spell_check(true);
            }
            ui.set_settings_open(true);
        }
        // Marked words, without the system's dictionaries: one made of the text's own words but a few.
        // The status bar's Spelling button needs the switch on; `spell-off` is the same file switched off.
        Ok(page @ ("spell" | "spell-off")) => {
            ui.set_spell_check(true);
            let (weak, app, off) = (ui.as_weak(), app.clone(), page == "spell-off");
            // After the switch's own handler, which drops the marks.
            slint::Timer::single_shot(Duration::from_millis(200), move || {
                if let Some(ui) = weak.upgrade() {
                    let mut a = app.borrow_mut();
                    spelling::demo(&mut a, &ui);
                    if off {
                        spelling::action(&mut a, &ui, "spell-file");
                    }
                }
            });
        }
        // The screen with nothing open, with the recent lists of the mode.
        Ok("welcome") => {
            let mut a = app.borrow_mut();
            a.project = None;
            while !a.tabs.is_empty() {
                a.tabs.close(0);
            }
            refresh(&mut a, ui);
        }
        // How the status bar marks picks that are not the default.
        Ok("manual") => {
            let mut a = app.borrow_mut();
            if let Some(doc) = a.tabs.active() {
                doc.set_indent_by_hand(Some(false), Some(8));
                doc.set_crlf(true);
            }
            refresh_chrome(&mut a, ui);
        }
        Ok("whitespace") => {
            ui.set_show_leading(true);
            ui.set_show_inner(true);
            ui.set_show_trailing(true);
            ui.set_show_newlines(true);
        }
        Ok("about") => ui.set_about_open(true),
        Ok("bigfile") => {
            let error = OpenError::TooBig;
            report_open_error(&mut app.borrow_mut(), ui, Path::new("/demo/garden/server.log"), error);
        }
        Ok("recording") => toggle_recording(&mut app.borrow_mut(), ui),
        Ok("repeat") => ui.set_repeat_open(true),
        Ok("goto") => ask_goto(&mut app.borrow_mut(), ui),
        Ok("tree") => ui.set_tree_focus(true),
        // The Changes panel with canned `git status` (the demo folder is not a repository on disk), its question
        // before a discard, the tree's badges and a diff tab.
        Ok(
            page @ ("changes" | "changes-norepo" | "discard" | "tree-git" | "diff" | "diff-find" | "diff-staged"
            | "diff-selected" | "diff-scrolled"),
        ) => {
            let mut a = app.borrow_mut();
            if a.project.is_none() {
                let files = ["README.md", "docs/soil.md"].map(String::from).to_vec();
                a.project = Some(Project::new(PathBuf::from("/demo/garden"), files));
            }
            (a.git.repo, a.git.changes) = canned_changes(page == "changes-norepo");
            if a.git.repo == crate::git::Repo::Yes {
                a.git.branch = "feature/garden-notes".into();
            }
            git::show(&mut a, ui);
            match page {
                "tree-git" => ui.set_tree_focus(true),
                "diff" | "diff-find" | "diff-staged" | "diff-selected" | "diff-scrolled" => {
                    let cols = a.cols;
                    // Long: the same text with two lines added early and one removed late, to see the panes follow.
                    let filler = (1..=60).map(|i| format!("Line {i}\n")).collect::<String>();
                    let (old, new) = if page == "diff-scrolled" {
                        (
                            format!("{DIFF_OLD}{filler}end\n"),
                            format!("{DIFF_NEW}{filler}extra\nend\n"),
                        )
                    } else {
                        (DIFF_OLD.to_string(), DIFF_NEW.to_string())
                    };
                    let mut doc = if page == "diff-staged" {
                        Doc::read_only_text(
                            &ui.global::<Tr>().invoke_staged_title("docs/soil.md".into()),
                            "docs/soil.md",
                            DIFF_NEW,
                            cols,
                        )
                    } else {
                        Doc::demo("docs/soil.md", &new, cols)
                    };
                    doc.attach_compare(
                        "demo",
                        &if page == "diff-staged" {
                            ui.global::<Tr>().invoke_last_commit()
                        } else {
                            ui.global::<Tr>().invoke_staged_side()
                        },
                        "docs/soil.md",
                        &old,
                    );
                    a.tabs.add(doc);
                    arrive(&mut a, ui);
                    if page == "diff-selected" {
                        // The old editor's own selection, from "two" on line 3 to the start of line 5.
                        let (host, from) = (a.left.clone(), DIFF_OLD.find("two parts").unwrap_or(0));
                        let to = DIFF_OLD.find("Water").unwrap_or(0) + 6;
                        // Once the old text is in the editor (it is loaded by the first frame).
                        slint::Timer::single_shot(Duration::from_millis(300), move || {
                            if let Some(host) = &host {
                                host.select(0, from..to);
                            }
                        });
                    }
                    if page == "diff-scrolled" {
                        // Once laid out: the file's editor is scrolled and the old text must follow.
                        let weak = ui.as_weak();
                        slint::Timer::single_shot(Duration::from_millis(400), move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.invoke_compare_set_right(-600.0);
                            }
                        });
                    }
                    if page == "diff-find" {
                        ui.set_find_open(true);
                    }
                }
                _ => {
                    ui.set_sidebar_mode(1);
                    ui.set_changes_focus(true);
                    if page == "discard" {
                        git::ask_discard(&mut a, ui, "docs/soil.md");
                    }
                }
            }
        }
        Ok("stats") => {
            let mut a = app.borrow_mut();
            if let Some(doc) = a.tabs.active() {
                let end = doc.editor.buf.text().find("\n\n").unwrap_or(0);
                doc.editor.buf.select(0..end);
            }
            ask_stats(&mut a, ui);
        }
        Ok("notice") => {
            if let Some(doc) = app.borrow_mut().tabs.active() {
                let text = ui
                    .global::<Tr>()
                    .invoke_opened_legacy(doc.title().into(), "Windows-1252".into());
                offer_utf8(ui, doc.id, text);
            }
        }
        // Once the window has its size, or revealing the match scrolls an area with no height yet.
        Ok(page @ ("find" | "replace" | "find-none")) => {
            let (weak, app, replacing) = (ui.as_weak(), app.clone(), page == "replace");
            let query = if page == "find-none" { "zzz" } else { "the" };
            slint::Timer::single_shot(Duration::from_millis(200), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_find_replacing(replacing);
                    ui.set_find_open(true);
                    let mut a = app.borrow_mut();
                    a.find = std::env::var("FASTEDIT_QUERY").unwrap_or_else(|_| query.into());
                    find_step(&mut a, &ui, true, true);
                }
            });
        }
        Ok("quick") => {
            let mut a = app.borrow_mut();
            quick_open(&mut a, ui, "");
            if let Ok(q) = std::env::var("FASTEDIT_QUERY") {
                quick_search(&mut a, ui, &q);
            }
        }
        Ok("commands") => quick_open(&mut app.borrow_mut(), ui, ">"),
        // Once the window has its size, as when a person opens it: the list centers by its height.
        Ok("types") => {
            let (weak, app) = (ui.as_weak(), app.clone());
            slint::Timer::single_shot(Duration::from_millis(200), move || {
                if let Some(ui) = weak.upgrade() {
                    types_open(&mut app.borrow_mut(), &ui);
                }
            });
        }
        Ok("problems") => problems_open(&mut app.borrow_mut(), ui),
        Ok("grep") => {
            let mut a = app.borrow_mut();
            grep_open(&mut a, ui);
            let query = std::env::var("FASTEDIT_QUERY").unwrap_or_else(|_| "the".into());
            grep_start(&mut a, ui, &query);
        }
        Ok("complete") => {
            let mut a = app.borrow_mut();
            if let Some(doc) = a.tabs.active() {
                doc.editor.buf.set_cursor(0, false);
                doc.editor.insert("![soil](\n");
                doc.editor.buf.set_cursor("![soil](".len(), false);
                edited(&mut a, ui);
            }
        }
        Ok("view") => {
            let mut a = app.borrow_mut();
            toggle_view(&mut a, ui);
        }
        Ok("confirm") => {
            let mut a = app.borrow_mut();
            let i = a.tabs.dirty().first().copied().unwrap_or(0);
            request_close(&mut a, ui, i);
        }
        Ok("rename") => ask_rename(&mut app.borrow_mut(), ui, "docs/soil.md"),
        Ok("newfile") => ask_new(&mut app.borrow_mut(), ui, "docs", false),
        Ok("trash") => ask_delete(&mut app.borrow_mut(), ui, "docs/soil.md"),
        // The notices for a file with both line endings and for a folder too big to list.
        Ok("mixed-eol") => {
            if let Some(doc) = app.borrow().tabs.docs().get(app.borrow().tabs.active_index()) {
                warn(ui, ui.global::<Tr>().invoke_mixed_eol(doc.title().into()));
            }
        }
        Ok("too-many-files") => warn_too_many(ui),
        Ok("export") => ask_export(&mut app.borrow_mut(), ui),
        Ok("headings") => {
            let mut a = app.borrow_mut();
            // A long one, to see it cut.
            if let Some(doc) = a.tabs.active() {
                let end = doc.editor.buf.text().len();
                doc.editor.buf.set_cursor(end, false);
                doc.editor.insert(
                    "\n## A heading long enough that it cannot fit in the card and has to be cut short at its end\n",
                );
            }
            headings_open(&mut a, ui);
            if let Ok(q) = std::env::var("FASTEDIT_QUERY") {
                headings_list(&mut a, ui, &q);
            }
        }
        _ => {}
    }
}

/// The dictionaries of Preferences: none, one, or more than fit.
pub fn dictionaries() -> Vec<DictionaryChoice> {
    let names = [
        "en_US",
        "pt_BR",
        "pt_PT",
        "es_DO",
        "fr_CH",
        "it_CH",
        "de_DE_frami",
        "ru_RU",
    ];
    let count = [0, 1, names.len()][mode().unwrap_or(0)];
    let installed: Vec<String> = names.iter().take(count).map(|n| n.to_string()).collect();
    spelling::choices(&installed, &["en_US".to_string()], true)
}

/// 0 empty, 1 single, 2 many; `None` when the variable is unset or unknown.
pub fn mode() -> Option<usize> {
    match std::env::var("FASTEDIT_FIXTURES").ok()?.as_str() {
        "empty" => Some(0),
        "single" => Some(1),
        "many" => Some(2),
        _ => None,
    }
}

/// What `git status` says in the fixtures: nothing, one change, or one of each kind (the mode, as for every page).
fn canned_changes(no_repo: bool) -> (git::Repo, Vec<fastedit_core::git::Change>) {
    use fastedit_core::git::Change;
    if no_repo {
        return (git::Repo::No, Vec::new());
    }
    let change = |rel: &str, pair: &str| {
        let mut c = pair.chars();
        Change {
            rel: rel.into(),
            staged: c.next().unwrap_or(' '),
            unstaged: c.next().unwrap_or(' '),
        }
    };
    let mut list = match mode().unwrap_or(2) {
        0 => vec![],
        1 => vec![change("docs/soil.md", " M")],
        _ => vec![
            change("Cargo.toml", "M "),
            change("README.md", "MM"),
            change("docs/soil.md", " M"),
            change(
                "docs/a-rather-long-file-name-for-the-watering-calendar-of-spring.md",
                "??",
            ),
            change("docs/watering.md", " D"),
            change("plan.md", "A "),
            change("seeds/basil.md", "??"),
            change("src/main.rs", "UU"),
        ],
    };
    list.sort_by(|a, b| a.rel.cmp(&b.rel));
    (git::Repo::Yes, list)
}

const DIFF_OLD: &str = "# Soil\n\nMix two parts compost with one part sand.\n\nWater lightly after planting.\n\nKeep it out of direct sun until the second week, then move the pots to a bright windowsill and turn them a quarter every few days.\n\nRemoved line.\n";
const DIFF_NEW: &str = "# Soil\n\nMix two parts compost with one part sand,\nand a handful of perlite for drainage.\n\nWater lightly after planting.\n\nKeep it out of direct sun until the second week, then move the pots to a bright windowsill and turn them a quarter every few days.\n";

/// The font picker's families, the same on every machine.
pub fn font_families() -> Vec<String> {
    ["DejaVu Sans Mono", "Fira Code", "JetBrains Mono", "Liberation Mono"]
        .map(String::from)
        .to_vec()
}

/// A Markdown note that exercises the wrap: a long paragraph, a URL, an unbreakable word, trailing spaces, a tab,
/// accents and the sequences a ligature font would merge.
const NOTE: &str = "# Wrap check\n\n\
The quick brown fox jumps over the lazy dog, and then keeps running through a paragraph that is long enough to wrap onto several visual rows at any window width.\n\n\
- [a link](https://example.com/a/very/long/path/that/has/no/spaces/at/all/but/does/have/slashes?query=1&other=2)\n\
- Pneumonoultramicroscopicsilicovolcanoconiosis-and-then-some-more-letters-without-any-break-opportunity\n\n\
trailing spaces   \n\
\tindented with a tab\n\
Accents: ação, coração, ünïcödé, naïve café.\n\
A [missing file](nowhere.md) and https://example.com in a sentence.\n\
Ligatures: -> => != == <= >= ::  /* */ //\n\
Emoji: 🏷️ 📥 📤 🧩 🔍 ✅\n";

const README: &str = concat!(
    "# Garden notes\n\n\
A small project for the plants on the balcony: what grows, what needs water, and when to repot.\n\n\
## 🧩 Contents\n\n\
- [Watering](docs/watering.md) and the calendar\n\
- [Soil](docs/soil.md): mixes, pH, and what to avoid\n\n\
- Seeds saved for next spring\n\n\
> Water in the morning. Leaves that stay wet overnight invite trouble.\n\n\
```sh\n\
make calendar > watering.md\n\
```\n\n\
---\n\n\
### ⚠️ Plants\n\n\
Tags: 🏷️ water, 📤 repot, ✅ done.\n\n\
| **Plant** | Where it lives | Days between waterings |\n|---|:-:|--:|\n| **Basil** | the sunny end of the balcony, away from the wind | 2 |\n| Aloe | `indoors` | 14 |\n\n\
Some **bold**, *italic*, ~~struck~~ and `inline code`, then a [web link](https://example.com), a [missing note](gone.md) and a long sentence that has to wrap across more than one row of the window.\n\n\
1. First step\n2. Second step\n\n\
![The app icon](",
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/io.github.evandro777.FastEdit.png)\n\n\
![A remote picture](https://example.com/none.png)\n\n\
<div align=\"center\">\n\n### Centered, with a [link](docs/soil.md) and `code`\n\n[![Back to the plants](none.png)](#-plants)\n\n</div>\n\n\
> [!TIP]\n> Mulch early.\n>\n> It keeps the soil damp.\n\n\
- [x] Sown\n- [ ] Repotted\n\n\
> [!WARNING]\n> Frost tonight.\n\n\
See the almanac[^1] and <a href=\"docs/soil.md\">the soil page</a>.\n\n[^1]: The 2026 edition.\n\n\
Press <kbd>Ctrl</kbd>+<kbd>S</kbd><br>on a new line, <b>bold</b> from HTML.<!-- hidden -->\n\n\
| Pot | Notes |\n|---|---|\n| small | one<br>two |\n\n\
<div style=\"page-break-before: always; break-before: page;\"></div>\n\n\
<p align=\"center\">After the <em>page break</em></p>\n"
);

// A raw string: a `\` continuation would eat the indentation.
const RUST: &str = r#"use std::collections::HashMap;

/// Days between waterings, by plant.
fn schedule() -> HashMap<&'static str, u32> {
    let mut days = HashMap::new();
    days.insert("basil", 2); // thirsty
    days.insert("aloe", 14);
    days
}

fn main() {
    for (plant, every) in schedule() {
        println!("{plant}: every {every} days");
    }
}
"#;

const TODO: &str = "Buy a bigger pot for the basil\nCheck the aloe\nOrder seeds\n";

/// 5 000 lines of prose (FASTEDIT_LINES to change it), some long enough to wrap, for the typing benchmark.
pub fn long_text() -> String {
    let lines = std::env::var("FASTEDIT_LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    (0..lines)
        .map(|i| match i % 5 {
            0 => format!("## Section {i}"),
            1 => String::new(),
            2 => "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco.".to_string(),
            3 => format!("- item {i} with `code` and a [link](https://example.com/{i})"),
            _ => "short".to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The empty screen's recent lists: none, one file, or full ones.
pub fn recent(mode: usize) -> fastedit_core::settings::Recent {
    let paths = |names: &[&str]| {
        names
            .iter()
            .map(|n| std::path::Path::new("/demo/garden").join(n))
            .collect()
    };
    fastedit_core::settings::Recent {
        files: match mode {
            0 => vec![],
            1 => paths(&["README.md"]),
            _ => paths(&["README.md", "plan.md", "todo.txt", "docs/soil.md", "docs/watering.md"]),
        },
        folders: if mode == 2 {
            paths(&["docs", "seeds", "src"])
        } else {
            vec![]
        },
        commands: match mode {
            0 => &[][..],
            1 => &["0:,:false"],
            _ => &[
                "2:upper:false",
                "0:g:false",
                "6:wrap:false",
                "2:align:false",
                "0:,:false",
            ],
        }
        .iter()
        .map(|id| id.to_string())
        .collect(),
    }
}

/// A text open in a tab: its name, its content and whether it has unsaved changes.
pub struct Tab {
    pub name: &'static str,
    pub text: String,
    pub dirty: bool,
}

pub struct Demo {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// The tab to pin (it moves to the front).
    pub pinned: Option<usize>,
    /// The files of the project folder, when there is one.
    pub project: Option<Vec<String>>,
}

fn tab(name: &'static str, text: &str, dirty: bool) -> Tab {
    Tab {
        name,
        text: text.to_string(),
        dirty,
    }
}

pub fn demo(mode: usize) -> Demo {
    match mode {
        0 => Demo {
            tabs: vec![],
            active: 0,
            pinned: None,
            project: None,
        },
        1 => Demo {
            tabs: vec![tab("note.md", NOTE, false)],
            active: 0,
            pinned: None,
            project: None,
        },
        _ => Demo {
            tabs: vec![
                tab("README.md", README, false),
                Tab {
                    name: "plan.md",
                    text: long_text(),
                    dirty: true,
                },
                tab("src/main.rs", RUST, false),
                // Longer than a tab shows: cut, and the tab is wider than the others.
                tab("a-rather-long-name-for-the-watering-calendar-of-spring.md", TODO, false),
                tab("todo.txt", TODO, false),
                // Same name as the first tab: both show their folder.
                tab("seeds/README.md", TODO, false),
            ],
            // The typing benchmark types into the long text.
            active: usize::from(std::env::var_os("FASTEDIT_BENCH").is_some()),
            // README.md: first already, so the order does not change.
            pinned: Some(0),
            project: Some(
                [
                    "README.md",
                    "plan.md",
                    "todo.txt",
                    "docs/soil.md",
                    "docs/watering.md",
                    "docs/img/notes.md",
                    "src/main.rs",
                    "src/schedule.rs",
                    "seeds/basil.md",
                    "seeds/aloe.md",
                    "seeds/README.md",
                    "Cargo.toml",
                    "water.sh",
                    "plot.png",
                    "Makefile",
                    ".gitignore",
                ]
                .map(String::from)
                .to_vec(),
            ),
        },
    }
}
