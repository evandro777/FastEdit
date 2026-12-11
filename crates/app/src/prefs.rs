//! Saving what the person changes in Preferences and the View menu, as soon as it changes.

use fastedit_core::spell;

use super::*;

/// Wires the callbacks. Returns the settings and what was last read or written, for the save on exit.
pub(super) fn wire(
    ui: &Main,
    app: &Rc<RefCell<App>>,
    settings: Settings,
    fixture_run: bool,
) -> (Rc<RefCell<Settings>>, Rc<RefCell<Settings>>) {
    let weak = ui.as_weak();
    ui.set_color_scheme_index(theme_index(&settings.theme));
    // What was last read or written, so a save carries only what this window changed.
    let saved = Rc::new(RefCell::new(settings.clone()));
    let settings = Rc::new(RefCell::new(settings));
    // Saved as soon as it changes: a killed session would otherwise lose the choice.
    ui.on_theme_changed({
        let (settings, saved) = (settings.clone(), saved.clone());
        move |index| {
            let mut s = settings.borrow_mut();
            // Also fires once at start-up; saving then would rewrite the file (and, with fixtures, the real one).
            if Settings::change(&mut s.theme, theme_name(index)) {
                s.save_changes(&mut saved.borrow_mut());
            }
        }
    });
    ui.on_language_changed({
        let (settings, saved) = (settings.clone(), saved.clone());
        move |index| {
            let code = usize::try_from(index)
                .ok()
                .and_then(|i| LANGUAGES.get(i))
                .copied()
                .unwrap_or("");
            let mut s = settings.borrow_mut();
            // Same guard as the theme: the start-up notification must not rewrite the file.
            if Settings::change(&mut s.language, code) {
                s.save_changes(&mut saved.borrow_mut());
                select_language(&language(&s));
            }
        }
    });
    // The dictionaries are listed when their page can be seen: it reads the head of each.
    ui.on_spelling_opened({
        let (weak, settings) = (weak.clone(), settings.clone());
        move || {
            let ui = weak.unwrap();
            #[cfg(debug_assertions)]
            if fixture_run {
                return ui.set_dictionaries(model(fixtures::dictionaries()));
            }
            let installed = spell::dictionaries();
            let active = spell::languages(&settings.borrow().spell_languages, &installed, &spelling::locale());
            let names: Vec<String> = installed.into_iter().map(|(name, _)| name).collect();
            ui.set_dictionaries(model(spelling::choices(&names, &active, settings.borrow().spell_tech)));
        }
    });
    // The status bar's menu lists what is in use, read when it opens.
    ui.on_spell_menu_opening({
        let (weak, settings) = (weak.clone(), settings.clone());
        move || {
            let ui = weak.unwrap();
            let s = settings.borrow();
            ui.set_spell_tech(s.spell_tech);
            #[cfg(debug_assertions)]
            if fixture_run {
                let on = fixtures::dictionaries()
                    .into_iter()
                    .filter(|d| d.on && d.name != spell::TECH);
                return ui.set_spell_dicts(model(on.map(|d| d.label).collect::<Vec<slint::SharedString>>()));
            }
            let installed = spell::dictionaries();
            let active = spell::languages(&s.spell_languages, &installed, &spelling::locale());
            let labels = active.iter().map(|n| slint::SharedString::from(spell::label(n)));
            ui.set_spell_dicts(model(labels.collect::<Vec<slint::SharedString>>()));
        }
    });
    ui.on_dictionary_picked({
        let (weak, settings, saved, app) = (weak.clone(), settings.clone(), saved.clone(), app.clone());
        move |name, on| {
            let ui = weak.unwrap();
            let mut s = settings.borrow_mut();
            if name == spell::TECH {
                s.spell_tech = on;
                s.save_changes(&mut saved.borrow_mut());
                return spelling::set_tech(&mut app.borrow_mut(), &ui, on);
            }
            let installed = spell::dictionaries();
            // What is on screen, the system's language included when nothing was picked yet.
            let mut languages = spell::languages(&s.spell_languages, &installed, &spelling::locale());
            languages.retain(|l| l != name.as_str());
            if on {
                languages.push(name.to_string());
            }
            s.spell_languages = languages;
            s.save_changes(&mut saved.borrow_mut());
            // None left is the system's language again, and its switch comes back on.
            let active = spell::languages(&s.spell_languages, &installed, &spelling::locale());
            let rows = ui.get_dictionaries();
            for i in 0..rows.row_count() {
                if let Some(mut row) = rows.row_data(i) {
                    if row.name != spell::TECH {
                        row.on = active.iter().any(|l| l == row.name.as_str());
                    }
                    rows.set_row_data(i, row);
                }
            }
            let mut a = app.borrow_mut();
            a.spelling.chosen = s.spell_languages.clone();
            spelling::reload(&mut a, &ui);
        }
    });
    // Word wrap, text size and the sidebar are saved as soon as they change, too.
    // The sidebar width changes on every pixel of a drag, so the write waits until it has been still for a moment.
    let save_timer = Rc::new(slint::Timer::default());
    // The patterns change on every key typed: the folder is read again once they have been still for a moment.
    let scan_timer = slint::Timer::default();
    ui.on_editor_settings_changed({
        let (weak, settings, saved, app) = (weak.clone(), settings.clone(), saved.clone(), app.clone());
        move || {
            let (ui, mut s) = (weak.unwrap(), settings.borrow_mut());
            let before = s.clone();
            s.menu_bar = ui.get_menu_bar();
            if s.markdown_lint != ui.get_markdown_lint() {
                s.markdown_lint = ui.get_markdown_lint();
                refresh_editor(&mut app.borrow_mut(), &ui);
            }
            if s.spell_check != ui.get_spell_check() {
                s.spell_check = ui.get_spell_check();
                let mut a = app.borrow_mut();
                a.spelling.on = s.spell_check;
                spelling::reload(&mut a, &ui);
            }
            // Read at each save, so nothing on screen changes.
            s.markdown_format = Some(ui.get_markdown_format());
            (s.format_json, s.format_xml) = (ui.get_format_json(), ui.get_format_xml());
            let (json, xml) = (ui.get_check_json(), ui.get_check_xml());
            let (toml, yaml) = (ui.get_check_toml(), ui.get_check_yaml());
            if (s.check_json, s.check_xml, s.check_toml, s.check_yaml) != (json, xml, toml, yaml) {
                (s.check_json, s.check_xml, s.check_toml, s.check_yaml) = (json, xml, toml, yaml);
                refresh_editor(&mut app.borrow_mut(), &ui);
            }
            s.limit_editor_width = ui.get_limit_editor_width();
            s.limit_width = ui.get_limit_width();
            s.markdown_width = ui.get_markdown_width().max(1) as u32;
            if s.show_recent != ui.get_show_recent() {
                s.show_recent = ui.get_show_recent();
                let mut a = app.borrow_mut();
                a.keep_recent = s.show_recent && !fixture_run;
                if !s.show_recent && !fixture_run {
                    Recent::forget();
                }
                refresh_chrome(&mut a, &ui);
            }
            if s.editorconfig != ui.get_use_editorconfig() {
                s.editorconfig = ui.get_use_editorconfig();
                editorconfig::set_enabled(s.editorconfig);
                let mut a = app.borrow_mut();
                for i in 0..a.tabs.len() {
                    if let Some(doc) = a.tabs.doc_mut(i) {
                        doc.restyle();
                    }
                }
                refresh_editor(&mut a, &ui);
                refresh_chrome(&mut a, &ui);
            }
            if s.auto_reload != ui.get_auto_reload() {
                s.auto_reload = ui.get_auto_reload();
                if s.auto_reload {
                    let app = app.borrow();
                    for &id in app.disk_issues.keys() {
                        probe_disk(&app, &ui, id, false);
                    }
                }
            }
            let drawn = (
                ui.get_ligatures(),
                ui.get_show_leading(),
                ui.get_show_inner(),
                ui.get_show_trailing(),
                ui.get_show_newlines(),
            );
            if drawn
                != (
                    s.ligatures,
                    s.show_leading,
                    s.show_inner,
                    s.show_trailing,
                    s.show_newlines,
                )
            {
                (
                    s.ligatures,
                    s.show_leading,
                    s.show_inner,
                    s.show_trailing,
                    s.show_newlines,
                ) = drawn;
                refresh_editor(&mut app.borrow_mut(), &ui);
            }
            // Before the list is built (it waits for Preferences to open) the index means nothing.
            let names = ui.get_font_names();
            if names.row_count() > 0 {
                let index = ui.get_font_index().max(0) as usize;
                let pick = if index == 0 {
                    String::new()
                } else {
                    names.row_data(index).unwrap_or_default().to_string()
                };
                if s.font_family != pick {
                    s.font_family = pick;
                    ui.set_font_family(
                        if s.font_family.is_empty() {
                            monospace_family()
                        } else {
                            s.font_family.clone()
                        }
                        .into(),
                    );
                }
            }
            if s.indent_tabs != (ui.get_indent_index() == 1) {
                s.indent_tabs = ui.get_indent_index() == 1;
                refresh_editor(&mut app.borrow_mut(), &ui);
            }
            let max_file_mb = ui.get_max_file_mb().max(1) as u32;
            if s.max_file_mb != max_file_mb {
                s.max_file_mb = max_file_mb;
                app.borrow_mut().tabs.max_bytes = u64::from(max_file_mb) << 20;
            }
            if s.restore_tabs != ui.get_restore_tabs() {
                s.restore_tabs = ui.get_restore_tabs();
                let mut a = app.borrow_mut();
                a.restore = s.restore_tabs && !fixture_run;
                // Turned on: what is open now is what to remember, not what was there when it was turned off.
                a.session = Session::default();
                keep_session(&mut a);
            }
            // One write for all of the above; the ones below wait for the typing or the divider to stop.
            if *s != before {
                s.save_changes(&mut saved.borrow_mut());
            }
            let exclude = ui.get_exclude();
            let typed = s.exclude != exclude.as_str();
            if typed || s.use_gitignore != ui.get_use_gitignore() {
                // Kept at once, so the save on exit has it even before the timer fires.
                s.exclude = exclude.into();
                s.use_gitignore = ui.get_use_gitignore();
                let (weak, app) = (weak.clone(), app.clone());
                let (settings, saved) = (settings.clone(), saved.clone());
                let wait = Duration::from_millis(if typed { 500 } else { 0 });
                scan_timer.start(slint::TimerMode::SingleShot, wait, move || {
                    let s = settings.borrow();
                    s.save_changes(&mut saved.borrow_mut());
                    let mut a = app.borrow_mut();
                    a.scan_rules = project::ScanRules {
                        exclude: s.exclude.clone(),
                        gitignore: s.use_gitignore,
                    };
                    if a.scanning {
                        a.rescan = true;
                    } else {
                        scan_again(&mut a, &weak);
                    }
                });
            }
            let now = (
                ui.get_wrap(),
                ui.get_line_numbers(),
                ui.get_text_size() as u32,
                ui.get_sidebar_visible(),
                ui.get_sidebar_width().max(0) as u32,
                ui.get_tab_size().max(1) as u32,
            );
            // Also fires once at start-up (and with fixtures): saving then would rewrite the file for nothing.
            let stored = (
                s.wrap,
                s.line_numbers,
                s.font_size,
                s.sidebar,
                s.sidebar_width,
                s.tab_width,
            );
            if stored != now {
                (
                    s.wrap,
                    s.line_numbers,
                    s.font_size,
                    s.sidebar,
                    s.sidebar_width,
                    s.tab_width,
                ) = now;
                let (settings, saved) = (settings.clone(), saved.clone());
                save_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(400), move || {
                    settings.borrow().save_changes(&mut saved.borrow_mut());
                });
            }
        }
    });
    (settings, saved)
}
