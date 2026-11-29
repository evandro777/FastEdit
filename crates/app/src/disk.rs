//! What the window does about open files that change on disk; `watch.rs` is the thread that notices.

use super::*;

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

pub(super) fn apply_disk_probe(app: &mut App, ui: &Main, request: watch::Request, outcome: watch::Outcome) {
    use watch::Outcome;

    let Some(index) = app.tabs.index_of(request.id) else {
        return;
    };
    let Some(doc) = app.tabs.docs().get(index) else { return };
    if !request.targets(doc) {
        return;
    }
    let mut restore = false;
    let issue = match outcome {
        Outcome::Unchanged => None,
        Outcome::Changed(version) => {
            if ui.get_auto_reload() && !doc.is_dirty() {
                probe_disk(app, ui, request.id, false);
                return;
            }
            Some(DiskIssue::Changed(version))
        }
        Outcome::Missing => Some(DiskIssue::Missing),
        Outcome::Failed(version, error) => Some(DiskIssue::Failed(version, error)),
        // The file changed under the read: that change brings its own event. Only an asked-for reload tries at once.
        Outcome::Retry => {
            if request.manual {
                probe_disk(app, ui, request.id, true);
            }
            return;
        }
        Outcome::Read(reload) => {
            if !request.can_reload(doc, app.tabs.limit(), ui.get_auto_reload()) {
                probe_disk(app, ui, request.id, false);
                return;
            }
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
