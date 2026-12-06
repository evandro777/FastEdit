//! What the window does about open files that change on disk; `watch.rs` is the thread that notices.

use super::*;
use fastedit_core::doc::Reload;

#[derive(PartialEq, Eq)]
pub(super) enum DiskIssue {
    Changed(DiskVersion),
    Missing,
    Failed(Option<DiskVersion>, OpenError),
}

pub(super) fn update_disk_notice(app: &mut App, ui: &Main) {
    let active = &mut app.tabs;
    let mut message = SharedString::from("");
    let mut can_reload = false;
    let mut discard_reload = false;
    if let Some(doc) = active.active()
        && let Some((issue, false)) = app.disk_issues.get(&doc.id)
    {
        let tr = ui.global::<Tr>();
        let name: SharedString = doc.title().into();
        message = match issue {
            DiskIssue::Changed(_) if doc.is_dirty() => {
                can_reload = true;
                discard_reload = true;
                tr.invoke_disk_dirty(name)
            }
            DiskIssue::Changed(_) => {
                can_reload = true;
                tr.invoke_disk_changed(name)
            }
            DiskIssue::Missing => tr.invoke_disk_missing(name),
            DiskIssue::Failed(_, OpenError::TooBig) => tr.invoke_disk_too_big(name),
            DiskIssue::Failed(_, OpenError::NotText) => tr.invoke_disk_not_file(name),
            DiskIssue::Failed(_, OpenError::Io(error)) => tr.invoke_disk_unreadable(name, error.into()),
        };
    }
    // Nothing wrong on disk: a text that came back from a crash says so, and can be thrown away for the disk's.
    if message.is_empty()
        && let Some(doc) = active.active()
        && doc.recovered
        && doc.is_dirty()
    {
        message = ui.global::<Tr>().invoke_recovered_here(doc.title().into());
        can_reload = true;
        discard_reload = true;
    }
    ui.set_disk_notice(message);
    ui.set_disk_can_reload(can_reload);
    ui.set_disk_discard_reload(discard_reload);
}

pub(super) fn probe_disk(app: &App, ui: &Main, id: u64, manual: bool) {
    let Some(watcher) = &app.watcher else { return };
    let Some(doc) = app.tabs.docs().iter().find(|doc| doc.id == id) else {
        return;
    };
    let Some(path) = doc.path.clone() else { return };
    watcher.probe(watch::Request {
        id,
        path,
        revision: doc.editor.buf.revision(),
        loaded: doc.disk_version,
        limit: app.tabs.limit(),
        tail: doc.partial,
        read: (manual || !doc.is_dirty()) && (manual || ui.get_auto_reload()),
        manual,
    });
}

/// The button of a text that came back from a crash: the disk's text replaces it. The watcher would find the file
/// unchanged, so the file is read here and goes the way of any other reload. A file that changed meanwhile is probed.
pub(super) fn reload_recovered(app: &mut App, ui: &Main, id: u64) {
    let Some(doc) = app.tabs.docs().iter().find(|doc| doc.id == id) else {
        return;
    };
    let (Some(path), Some(version)) = (doc.path.clone(), doc.disk_version) else {
        return probe_disk(app, ui, id, true);
    };
    let limit = app.tabs.limit();
    let request = watch::Request {
        id,
        path: path.clone(),
        revision: doc.editor.buf.revision(),
        loaded: doc.disk_version,
        limit,
        tail: doc.partial,
        read: true,
        manual: true,
    };
    match Reload::read(&path, version, limit, doc.partial) {
        Ok(Some(reload)) => apply_disk_probe(app, ui, request, watch::Outcome::Read(reload)),
        _ => probe_disk(app, ui, id, true),
    }
}

/// What a probe's answer asks of the window.
enum Next {
    /// The tab moved on since it was asked.
    Ignore,
    /// Ask again; `true` for a reload the person asked for.
    Probe(bool),
    Reload(Reload),
    /// What the notice says now; None when all is well.
    Issue(Option<DiskIssue>),
}

/// Apart from the window so a test can hold it: this decides when the disk replaces the text.
fn next_step(request: &watch::Request, doc: &Doc, outcome: watch::Outcome, limit: u64, auto_reload: bool) -> Next {
    use watch::Outcome;

    if !request.targets(doc) {
        return Next::Ignore;
    }
    match outcome {
        Outcome::Unchanged => Next::Issue(None),
        Outcome::Changed(_) if auto_reload && !doc.is_dirty() => Next::Probe(false),
        Outcome::Changed(version) => Next::Issue(Some(DiskIssue::Changed(version))),
        Outcome::Missing => Next::Issue(Some(DiskIssue::Missing)),
        Outcome::Failed(version, error) => Next::Issue(Some(DiskIssue::Failed(version, error))),
        // The file changed under the read: that change brings its own event. Only an asked-for reload tries at once.
        Outcome::Retry if request.manual => Next::Probe(true),
        Outcome::Retry => Next::Ignore,
        Outcome::Read(reload) if request.can_reload(doc, limit, auto_reload) => Next::Reload(reload),
        Outcome::Read(_) => Next::Probe(false),
    }
}

pub(super) fn apply_disk_probe(app: &mut App, ui: &Main, request: watch::Request, outcome: watch::Outcome) {
    let Some(index) = app.tabs.index_of(request.id) else {
        return;
    };
    let Some(doc) = app.tabs.docs().get(index) else { return };
    let mut restore = false;
    let issue = match next_step(&request, doc, outcome, app.tabs.limit(), ui.get_auto_reload()) {
        Next::Ignore => return,
        Next::Probe(manual) => return probe_disk(app, ui, request.id, manual),
        Next::Issue(issue) => issue,
        Next::Reload(reload) => {
            let active = index == app.tabs.active_index();
            if active {
                remember_scroll(app, ui);
            }
            let Some(doc) = app.tabs.doc_mut(index) else { return };
            let line_height = ui.get_editor_line_height().max(1.0);
            let top = (-doc.scroll / line_height).max(0.0);
            let anchor = doc.editor.scroll_anchor(top as usize);
            let (line, col) = doc.editor.line_col();
            doc.reload(reload);
            if doc.editor.buf.revision() != request.revision {
                doc.scroll = if top == 0.0 {
                    0.0
                } else {
                    -(doc.editor.anchored_row(anchor) as f32 + top.fract()) * line_height
                };
                doc.editor.restore_caret(line, col);
            }
            // The tab's modified mark and the title: a reload that discards edits makes the tab clean.
            refresh_bars(app, ui);
            if active {
                refresh_editor(app, ui);
                refresh_view(app, ui);
                app.completed = text_state(app);
                show_completion(app, ui, Default::default());
                restore = true;
            }
            None
        }
    };
    if let Some(issue) = issue {
        if app
            .disk_issues
            .get(&request.id)
            .is_none_or(|(previous, _)| *previous != issue)
        {
            app.disk_issues.insert(request.id, (issue, false));
        }
    } else {
        app.disk_issues.remove(&request.id);
    }
    update_disk_notice(app, ui);
    if restore {
        restore_scroll(app, ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use watch::Outcome;

    #[test]
    fn a_change_on_disk_never_replaces_unsaved_text_by_itself() {
        let path = std::env::temp_dir().join(format!("fastedit-next-{}", std::process::id()));
        std::fs::write(&path, "disk").unwrap();
        let mut doc = Doc::open_within(&path, 80, 100).unwrap();
        let version = doc.disk_version.unwrap();
        let request = |doc: &Doc, manual| watch::Request {
            id: doc.id,
            path: path.clone(),
            revision: doc.editor.buf.revision(),
            loaded: doc.disk_version,
            limit: 100,
            tail: None,
            read: true,
            manual,
        };
        let read = || Outcome::Read(Reload::read(&path, version, 100, None).unwrap().unwrap());
        let step = |doc: &Doc, manual, outcome| next_step(&request(doc, manual), doc, outcome, 100, true);
        assert!(matches!(step(&doc, false, read()), Next::Reload(_)));
        assert!(matches!(
            step(&doc, false, Outcome::Changed(version)),
            Next::Probe(false)
        ));
        doc.editor.insert("mine");
        assert!(matches!(step(&doc, false, read()), Next::Probe(false)));
        let changed = step(&doc, false, Outcome::Changed(version));
        assert!(matches!(changed, Next::Issue(Some(DiskIssue::Changed(_)))));
        assert!(matches!(step(&doc, true, read()), Next::Reload(_)), "asked for");
        std::fs::remove_file(&path).unwrap();
    }
}
