//! Spell check in the window: loading the dictionaries and checking on threads, the marks, and the right-click menu.

use std::{ops::Range, path::PathBuf, sync::atomic::AtomicBool};

use fastedit_core::{
    highlight::syntax_set,
    spell::{self, Speller, Words},
};

use super::*;

/// How many replacements the right-click menu offers.
const SUGGESTIONS: usize = 5;

#[derive(Default)]
pub(super) struct Spelling {
    pub on: bool,
    /// The dictionaries picked in Preferences; empty is the system's language.
    pub chosen: Vec<String>,
    /// The built-in tech list is accepted too.
    pub tech: bool,
    /// None while off or loading.
    speller: Option<Arc<Speller>>,
    words: Arc<Words>,
    /// Numbers the loads, so an outdated one is dropped.
    wanted: u64,
    /// Where the pointer last was over the text (row, column).
    pub pointer: (usize, usize),
    /// The marked word of the open right-click menu (document, revision, bytes), and what it offers instead.
    clicked: Option<(u64, u64, Range<usize>)>,
    suggestions: Vec<String>,
}

impl Spelling {
    pub fn new(on: bool, chosen: Vec<String>, tech: bool) -> Self {
        Self {
            on,
            chosen,
            tech,
            ..Self::default()
        }
    }
}

/// The system's language, as `pt_BR.UTF-8`.
pub(super) fn locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|l| !l.is_empty()))
        .unwrap_or_default()
}

/// Every mark of `doc` that fits its text as it is now, in order: the lint's when `lint` says they do, and spelling.
pub(super) fn marks(doc: &Doc, lint: bool) -> Vec<&Problem> {
    let linted: &[Problem] = if lint { &doc.problems } else { &[] };
    let mut all: Vec<&Problem> = linted.iter().chain(doc.spelling_now()).collect();
    all.sort_by_key(|p| p.range.start);
    all
}

fn forget_all(app: &mut App) {
    for i in 0..app.tabs.len() {
        if let Some(doc) = app.tabs.doc_mut(i) {
            doc.forget_spelling();
        }
    }
}

/// Drops the dictionaries and, when spell check is on, reads them again on a thread: after the switch or the list of
/// languages changed. Off, they take no memory.
pub(super) fn reload(app: &mut App, ui: &Main) {
    app.spelling.wanted += 1;
    app.spelling.speller = None;
    forget_all(app);
    // A snapshot must not depend on the dictionaries of the machine that takes it.
    #[cfg(debug_assertions)]
    if fixtures::mode().is_some() {
        return refresh_editor(app, ui);
    }
    if app.spelling.on {
        reload_words(app);
        let (weak, wanted, chosen) = (ui.as_weak(), app.spelling.wanted, app.spelling.chosen.clone());
        std::thread::spawn(move || {
            let installed = spell::dictionaries();
            let names = spell::languages(&chosen, &installed, &locale());
            let speller = Arc::new(Speller::load(&names, &installed));
            post(&weak, Event::Speller { wanted, speller });
        });
    }
    refresh_editor(app, ui);
}

pub(super) fn loaded(app: &mut App, ui: &Main, wanted: u64, speller: Arc<Speller>) {
    if app.spelling.wanted == wanted && app.spelling.on {
        app.spelling.speller = Some(speller);
        refresh_editor(app, ui);
    }
}

/// Reads the person's and the project's words again: another window or a `git pull` may have added some.
pub(super) fn reload_words(app: &mut App) {
    if !app.spelling.on {
        return;
    }
    let lists: Vec<PathBuf> = [spell::personal_words(), project_words(app)]
        .into_iter()
        .flatten()
        .collect();
    let mut words = Words::load(lists.iter().map(PathBuf::as_path));
    if app.spelling.tech {
        words = words.with_tech();
    }
    if *app.spelling.words != words {
        app.spelling.words = Arc::new(words);
        forget_all(app);
    }
}

/// The tech list was switched in Preferences: no dictionary is read again for that.
pub(super) fn set_tech(app: &mut App, ui: &Main, on: bool) {
    app.spelling.tech = on;
    reload_words(app);
    refresh_editor(app, ui);
}

fn project_words(app: &App) -> Option<PathBuf> {
    app.project.as_ref().map(|p| p.root.join(spell::PROJECT_WORDS))
}

/// Whether the open text waits for a check that nobody has started.
pub(super) fn pending(spelling: &Spelling, doc: &Doc) -> bool {
    let revision = doc.editor.buf.revision();
    // Before the grammars, a source file would be checked as plain text.
    spelling.speller.is_some()
        && syntax_set().is_some()
        && !doc.editor.buf.read_only
        && !doc.spell_off
        && doc.spelled != Some(revision)
        && doc.spell_asked.as_ref().is_none_or(|(asked, _)| *asked != revision)
}

/// Checks the open text on a thread, giving up on the check of an older one.
pub(super) fn start(app: &mut App, ui: &Main) {
    let Some(speller) = app.spelling.speller.clone() else {
        return;
    };
    let words = app.spelling.words.clone();
    let spelling = &app.spelling;
    let Some(doc) = app.tabs.active().filter(|d| pending(spelling, d)) else {
        return;
    };
    let revision = doc.editor.buf.revision();
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some((_, older)) = doc.spell_asked.replace((revision, cancel.clone())) {
        older.store(true, Ordering::Relaxed);
    }
    let (weak, id) = (ui.as_weak(), doc.id);
    let (text, name, markdown) = (
        doc.editor.buf.text().to_string(),
        doc.editor.name().to_string(),
        doc.is_markdown(),
    );
    std::thread::spawn(move || {
        let stop = || cancel.load(Ordering::Relaxed);
        if let Some(found) = spell::misspelled(&speller, &words, &text, &name, markdown, stop) {
            post(
                &weak,
                Event::Spelled {
                    doc: id,
                    revision,
                    cancel,
                    found,
                },
            );
        }
    });
}

pub(super) fn checked_text(app: &mut App, ui: &Main, id: u64, revision: u64, cancel: &AtomicBool, found: Vec<Problem>) {
    // Cancelled after it was posted: the dictionaries or the file type have changed.
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let Some(i) = app.tabs.index_of(id) else { return };
    let Some(doc) = app.tabs.doc_mut(i) else { return };
    if doc.editor.buf.revision() != revision {
        return;
    }
    (doc.spelling, doc.spelled) = (found, Some(revision));
    if i == app.tabs.active_index() {
        refresh_editor(app, ui);
    }
}

/// Fills the right-click menu: for a click at `row`, `col`, or below 0 for the Menu key, which means the caret.
pub(super) fn open_menu(app: &mut App, ui: &Main, row: i32, col: i32) {
    app.spelling.clicked = None;
    app.spelling.suggestions = Vec::new();
    if let (Some(speller), Some(doc)) = (app.spelling.speller.clone(), app.tabs.active()) {
        let at = if row < 0 {
            doc.editor.buf.cursor()
        } else {
            doc.editor.wrapped().offset_at(row as usize, col.max(0) as usize)
        };
        let word = doc
            .spelling_now()
            .iter()
            .find(|p| p.range.start <= at && at <= p.range.end)
            .map(|p| p.range.clone());
        if let Some(range) = word {
            app.spelling.suggestions = speller.suggest(&doc.editor.buf.text()[range.clone()], SUGGESTIONS);
            app.spelling.clicked = Some((doc.id, doc.editor.buf.revision(), range));
        }
    }
    ui.set_spell_word(app.spelling.clicked.is_some());
    ui.set_spell_project(app.project.is_some());
    let suggestions = app.spelling.suggestions.iter().map(Into::into);
    ui.set_spell_suggestions(model(suggestions.collect::<Vec<slint::SharedString>>()));
}

/// The menu's `spell-N`, `add-word`, `add-project-word` and `spell-file`. False for any other action.
pub(super) fn action(app: &mut App, ui: &Main, name: &str) -> bool {
    if name == "spell-file" {
        // Off for this tab only, and not saved. Forgetting drops the marks and stops a running check; on again, the
        // text is simply checked afresh.
        if let Some(doc) = app.tabs.active() {
            doc.spell_off = !doc.spell_off;
            doc.forget_spelling();
        }
        refresh_chrome(app, ui);
        refresh_editor(app, ui);
        return true;
    }
    let pick = name.strip_prefix("spell-").and_then(|n| n.parse::<usize>().ok());
    let list = match name {
        "add-word" => spell::personal_words(),
        "add-project-word" => project_words(app),
        _ if pick.is_some() => None,
        _ => return false,
    };
    let Some((id, revision, range)) = app.spelling.clicked.take() else {
        return true;
    };
    let Some(doc) = app
        .tabs
        .active()
        .filter(|d| d.id == id && d.editor.buf.revision() == revision)
    else {
        return true;
    };
    if let Some(word) = pick.and_then(|i| app.spelling.suggestions.get(i)) {
        // shortcut: not recorded in a macro, like what else the mouse picks.
        doc.editor.single_caret();
        doc.editor.replace_range(range, word);
        edited(app, ui);
    } else if let Some(path) = list {
        let word = doc.editor.buf.text()[range].to_string();
        match spell::add_word(&path, &word) {
            Ok(()) => reload_words(app),
            Err(e) => notice(
                ui,
                ui.global::<Tr>()
                    .invoke_words_failed(path.display().to_string().into(), e.to_string().into()),
            ),
        }
        refresh_editor(app, ui);
    }
    true
}

/// The snapshot's marks, checked at once so the picture cannot be taken before them.
#[cfg(debug_assertions)]
pub(super) fn demo(app: &mut App, ui: &Main) {
    const WRONG: [&str; 6] = ["water", "garden", "soil", "seeds", "quick", "sentence"];
    let Some(doc) = app.tabs.active() else { return };
    let text = doc.editor.buf.text();
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty() && !WRONG.contains(&w.to_lowercase().as_str()))
        .collect();
    let speller = Speller::parse("SET UTF-8\n", &format!("{}\n{}\n", words.len(), words.join("\n")));
    let found = spell::misspelled(
        &speller,
        &Words::default(),
        text,
        doc.editor.name(),
        doc.is_markdown(),
        || false,
    );
    doc.spelled = Some(doc.editor.buf.revision());
    doc.spelling = found.unwrap_or_default();
    app.spelling.speller = Some(Arc::new(speller));
    refresh_editor(app, ui);
}

/// The rows of Preferences: every installed dictionary, those in use first.
pub(super) fn choices(installed: &[String], active: &[String], tech: bool) -> Vec<DictionaryChoice> {
    let mut rows: Vec<DictionaryChoice> = installed
        .iter()
        .map(|name| DictionaryChoice {
            name: name.into(),
            label: spell::label(name).into(),
            on: active.contains(name),
        })
        .collect();
    rows.sort_by_key(|r| !r.on);
    // Not a language: first, so a long list does not hide it, and the window words its label (`spell::TECH`).
    rows.insert(
        0,
        DictionaryChoice {
            name: spell::TECH.into(),
            label: "".into(),
            on: tech,
        },
    );
    rows
}
