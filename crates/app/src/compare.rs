//! Compare a tab with an older text: which two (a mark, then another file; or a git change), the compare on the tab,
//! what the panes at the left of the editor show, and taking a change over. The diff is `fastedit_core::compare`.
use super::*;
use fastedit_core::compare::{lines, take};
use std::time::Duration;

/// One side of a compare, named before its text is read.
#[derive(Clone)]
pub(super) enum Mark {
    Path(PathBuf),
    Doc(u64),
}

/// What a side is: its label, what tells it from another (a path, or the tab of an untitled text) and its text.
struct Side {
    label: String,
    id: String,
    text: String,
}

/// A tab with this path shows its buffer, unsaved changes included; any other file is read as opening it would.
fn side(app: &App, ui: &Main, mark: &Mark) -> Option<Side> {
    let doc = match mark {
        Mark::Doc(id) => app.tabs.docs().iter().find(|d| d.id == *id),
        Mark::Path(p) => app.tabs.docs().iter().find(|d| d.path.as_deref() == Some(p.as_path())),
    };
    let path = match (mark, doc) {
        (Mark::Path(p), _) => Some(p.clone()),
        (_, Some(d)) => d.path.clone(),
        _ => None,
    };
    let (label, id) = match &path {
        Some(p) => (file_name(p), p.display().to_string()),
        None => {
            let tab = doc?;
            let name = tab.title();
            let name = if name.is_empty() {
                ui.global::<Tr>().invoke_untitled().to_string()
            } else {
                name
            };
            (name, format!("#{}", tab.id))
        }
    };
    let text = match doc {
        Some(d) => d.editor.buf.text().to_string(),
        None => read_text(path.as_deref()?)?,
    };
    Some(Side { label, id, text })
}

/// Remembers a file as the left (old) side of the next compare.
pub(super) fn mark(app: &mut App, ui: &Main, mark: Mark) {
    let Some(side) = side(app, ui, &mark) else {
        return notice(ui, ui.global::<Tr>().invoke_cannot_compare());
    };
    app.compare_mark = Some(mark);
    ui.set_has_compare_mark(true);
    toned(ui, 2, ui.global::<Tr>().invoke_compare_marked(side.label.into()));
}

/// The marked file (the old text, at the left) against `right`, which is the one that is edited.
pub(super) fn against(app: &mut App, ui: &Main, right: Mark) {
    let Some(left) = app.compare_mark.clone() else { return };
    let Some(left) = side(app, ui, &left) else {
        return notice(ui, ui.global::<Tr>().invoke_cannot_compare());
    };
    // "Selected for compare" has done its job; `pair` may put a notice of its own after it.
    ui.set_notice("".into());
    pair(app, ui, left, &right);
}

/// The open tab (at the right, edited) against a file picked on disk (the old text).
pub(super) fn with_file(app: &mut App, ui: &Main, path: PathBuf) {
    let Some(id) = app.tabs.active().map(|d| d.id) else {
        return;
    };
    let Some(left) = side(app, ui, &Mark::Path(path)) else {
        return notice(ui, ui.global::<Tr>().invoke_cannot_compare());
    };
    pair(app, ui, left, &Mark::Doc(id));
}

fn pair(app: &mut App, ui: &Main, left: Side, right: &Mark) {
    let Some(right_side) = side(app, ui, right) else {
        return notice(ui, ui.global::<Tr>().invoke_cannot_compare());
    };
    let key = format!("{}\0{}", left.id, right_side.id);
    open_file_right(app, ui, right, &key, &left.label, &left.label, &left.text);
}

/// Puts the compare on the tab of `right` (opened first if it is a path): an ordinary tab, so it is edited and saved
/// as any other. Nothing is done when that file did not open (it asked about its size first) or only part of it did.
pub(super) fn open_file_right(
    app: &mut App,
    ui: &Main,
    right: &Mark,
    key: &str,
    left_title: &str,
    left_name: &str,
    old: &str,
) {
    let index = match right {
        Mark::Doc(id) => app.tabs.index_of(*id),
        Mark::Path(path) => {
            super::open_path(app, ui, path);
            app.tabs.position_of(path, None)
        }
    };
    let Some(index) = index else { return };
    let Some(doc) = app.tabs.doc_mut(index) else { return };
    if doc.partial.is_some() {
        return notice(ui, ui.global::<Tr>().invoke_cannot_compare());
    }
    if lines(old) == lines(doc.editor.buf.text()) {
        return toned(ui, 2, ui.global::<Tr>().invoke_no_differences());
    }
    doc.attach_compare(key, left_title, left_name, old);
    app.tabs.activate(index);
    super::arrive(app, ui);
}

/// A right side with no file (what git has staged, a deleted file): a read-only tab. The same `key` again brings its
/// tab forward with the texts as they are now.
pub(super) struct Text<'a> {
    pub title: &'a str,
    pub name: &'a str,
    pub key: &'a str,
    pub left_title: &'a str,
    pub left_name: &'a str,
    pub old: &'a str,
    pub new: &'a str,
}

pub(super) fn open_text_right(app: &mut App, ui: &Main, t: Text) {
    if lines(t.old) == lines(t.new) {
        return toned(ui, 2, ui.global::<Tr>().invoke_no_differences());
    }
    let mut doc = Doc::read_only_text(t.title, t.name, t.new, app.cols.max(1));
    doc.attach_compare(t.key, t.left_title, t.left_name, t.old);
    let same = |d: &Doc| d.compare.as_ref().is_some_and(|c| c.key == t.key);
    match app.tabs.docs().iter().position(same) {
        Some(i) => {
            app.tabs.activate(i);
            if let Some(slot) = app.tabs.doc_mut(i) {
                *slot = doc;
            }
        }
        None => app.tabs.add(doc),
    }
    super::arrive(app, ui);
}

/// Shows or hides the old text at the left of the active tab.
pub(super) fn toggle(app: &mut App, ui: &Main) {
    let Some(doc) = app.tabs.active().filter(|d| d.compare.is_some()) else {
        return;
    };
    doc.compare_shown = !doc.compare_shown;
    // Preview would cover the editor.
    doc.view = false;
    refresh_chrome(app, ui);
    refresh_view(app, ui);
    refresh_editor(app, ui);
    ui.invoke_focus_editor();
}

/// The lines of `diff` that differ, as runs of lines for the tints: those of one side that are in view.
fn tints(first: usize, rows: usize, differs: impl Fn(usize) -> bool) -> Vec<SelRect> {
    let mut out: Vec<SelRect> = Vec::new();
    for line in (first..first + rows).filter(|&l| differs(l)) {
        match out.last_mut() {
            Some(t) if (t.row + t.len) as usize == line => t.len += 1,
            _ => out.push(SelRect {
                row: line as i32,
                col: 0,
                len: 1,
            }),
        }
    }
    out
}

/// What the compare shows for the lines in view of both editors; runs after every edit and every scroll.
pub(super) fn frame(app: &mut App, ui: &Main) {
    let doc = app.tabs.active().filter(|_| ui.get_comparing()).map(|d| &*d);
    let Some((doc, c)) = doc.and_then(|d| Some((d, d.compare.as_ref()?))) else {
        release(app, ui);
        return;
    };
    // The old editor holds this compare's text; a tab, or the same tab compared again, is another one.
    let want = (doc.id, c.key.clone(), c.generation);
    if app.left_for.as_ref() != Some(&want) {
        if let Some(host) = &app.left {
            host.set_text(0, &c.old);
            host.set_language(0, &c.left_name);
            host.set_read_only(0, true);
            // Its own `scroll-to(0)` for the new text comes later: until `loaded`, the file's editor leads.
            app.compare_loading = true;
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                post(&weak, Event::CompareLoaded);
            });
        }
        app.left_for = Some(want);
    }
    // Drawn by the same rules as the file's editor.
    let (ligatures, ws) = look(ui);
    let want = (
        ligatures,
        [ws.leading, ws.inner, ws.trailing, ws.newlines],
        doc.editor.buf.tab(),
    );
    if app.left_look != Some(want) {
        if let Some(host) = &app.left {
            host.set_look(0, ligatures, ws, want.2);
        }
        app.left_look = Some(want);
    }
    let (first, rows) = (
        ui.get_first_row().max(0) as usize,
        ui.get_visible_rows().max(0) as usize + 1,
    );
    let (left_first, left_rows) = (
        ui.get_compare_left_first().max(0) as usize,
        ui.get_compare_left_rows().max(0) as usize + 1,
    );
    let seen = |lo: usize, n: usize, a: usize, b: usize| a <= lo + n + 1 && b + 1 >= lo;
    let bands = c
        .diff
        .hunks
        .iter()
        .enumerate()
        .filter(|(_, h)| {
            seen(first, rows, h.right.start, h.right.end) || seen(left_first, left_rows, h.left.start, h.left.end)
        })
        .map(|(index, h)| CompareBand {
            l0: h.left.start as i32,
            l1: h.left.end as i32,
            r0: h.right.start as i32,
            r1: h.right.end as i32,
            index: index as i32,
        })
        .collect::<Vec<_>>();
    let tr = ui.global::<Tr>();
    ui.set_compare_title(c.left_title.as_str().into());
    ui.set_compare_right_title(match doc.title() {
        t if t.is_empty() => tr.invoke_untitled(),
        t => t.into(),
    });
    ui.set_compare_left_tints(model(tints(left_first, left_rows, |l| c.diff.left_differs(l))));
    ui.set_compare_right_tints(model(tints(first, rows, |l| c.diff.right_differs(l))));
    ui.set_compare_bands(model(bands));
    // Only for text as it is now: the rows are made again after a pause in typing.
    ui.set_compare_live(doc.compare_current() && !doc.editor.buf.read_only);
}

/// No compare is showing: empties what it shows, and the old editor's text so it costs no memory.
fn release(app: &mut App, ui: &Main) {
    app.left_look = None;
    if app.left_for.take().is_some() {
        if let Some(host) = &app.left {
            host.set_text(0, "");
        }
        app.compare_loading = false;
        ui.set_compare_left_tints(model(Vec::new()));
        ui.set_compare_right_tints(model(Vec::new()));
        ui.set_compare_bands(model(Vec::new()));
        ui.set_compare_live(false);
    }
}

/// Moves the editor that was not scrolled level with the one that was, around the middle of the view (the lines
/// there are the ones being read, so they are the ones that must meet). A scroll of ours is told apart from a
/// person's by the values we left both editors at (`compare_synced`), so one pane setting the other can never set
/// it back. `follow_file` makes the file's editor lead whatever moved (a new text, new rows).
pub(super) fn sync(app: &mut App, ui: &Main, follow_file: bool) {
    let Some(diff) = app.tabs.active().and_then(|d| d.compare.as_ref().map(|c| &c.diff)) else {
        return;
    };
    let (file, old) = (ui.get_compare_right_scroll(), ui.get_compare_left_scroll());
    let (was_file, was_old) = app.compare_synced;
    // Half a pixel: a scroll that was clamped again is not a person's.
    let (file_moved, old_moved) = ((file - was_file).abs() > 0.5, (old - was_old).abs() > 0.5);
    if !follow_file && !file_moved && !old_moved {
        return;
    }
    let lead_old = !follow_file && !app.compare_loading && old_moved && !file_moved;
    let (lh, mid) = (
        ui.get_compare_line_height() as f64,
        ui.get_compare_view_height() as f64 / 2.0,
    );
    if lh <= 0.0 {
        return;
    }
    let (file_top, old_top) = (ui.get_compare_right_top() as f64, ui.get_compare_left_top() as f64);
    // The line in the middle of the view, with a fraction for how far into it.
    let at = |scroll: f32, top: f64| (mid - scroll as f64 - top) / lh;
    let scroll_for = |line: f64, top: f64| (mid - top - line * lh) as f32;
    if lead_old {
        let target = scroll_for(diff.left_to_right(at(old, old_top)), file_top);
        ui.invoke_compare_set_right(target);
    } else {
        let target = scroll_for(diff.right_to_left(at(file, file_top)), old_top);
        ui.invoke_compare_set_left(target);
    }
    // What each ended at, clamped as the editors clamp: our own change comes back as this and is let go.
    app.compare_synced = (ui.get_compare_right_scroll(), ui.get_compare_left_scroll());
}

/// A scroll in either editor: the other follows, and the bands and tints are chosen again.
pub(super) fn scrolled(app: &mut App, ui: &Main) {
    if !ui.get_comparing() {
        return;
    }
    sync(app, ui, app.compare_loading);
    frame(app, ui);
}

/// The old editor had time to take its text: the file's editor leads from here.
pub(super) fn loaded(app: &mut App, ui: &Main) {
    app.compare_loading = false;
    if ui.get_comparing() {
        sync(app, ui, true);
        frame(app, ui);
    }
}

/// Takes change `index` from the old text into the tab's text, as one undo step.
pub(super) fn take_change(app: &mut App, ui: &Main, index: usize) {
    let Some(doc) = app.tabs.active() else { return };
    if doc.editor.buf.read_only {
        return;
    }
    // The rows are for older text: making them again is all this click does, since the change may have moved.
    if !doc.compare_current() {
        doc.refresh_compare();
        refresh_editor(app, ui);
        return sync(app, ui, true);
    }
    let Some(c) = &doc.compare else { return };
    let Some(hunk) = c.diff.hunks.get(index) else { return };
    let (range, text) = take(&c.old, doc.editor.buf.text(), hunk);
    doc.editor.replace_range(range, &text);
    doc.refresh_compare();
    super::edited(app, ui);
    sync(app, ui, true);
}

/// The rows were made again (the text changed): the old and the new meet at other lines now.
pub(super) fn refreshed(app: &mut App, ui: &Main) {
    if ui.get_comparing() {
        sync(app, ui, true);
        frame(app, ui);
    }
}
