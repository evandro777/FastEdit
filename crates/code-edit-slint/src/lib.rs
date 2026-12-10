//! The Slint side of `code-edit`. An app compiles the `.slint` files itself, so what it generates (structs, setters)
//! lives in the app: give `UI_DIR` to `slint_build` as the library `code-edit`, then import `@code-edit/editor.slint`
//! (one editor, wired by hand) or `@code-edit/host.slint` (several, wired by `host!`).
//!
//! A `build.rs` needs only `UI_DIR`: it depends on this crate with `default-features = false`.
pub const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui");

#[cfg(feature = "rust")]
pub mod host;
#[cfg(feature = "rust")]
pub mod keys;

#[cfg(feature = "rust")]
pub use code_edit;
#[cfg(feature = "rust")]
#[doc(hidden)]
pub use slint;

/// `host!(ui, slots)`: an `Rc<host::Host>` with `slots` editors wired to the `EditorHost` global of `ui`. Call it
/// where the app's generated `EditorHost`, `EditorView`, `KeyReply`, `Span`, `SelRect` and `GutterRow` are in scope
/// (the app's root `.slint` file exports `EditorHost`). It also loads the grammars.
#[cfg(feature = "rust")]
#[macro_export]
macro_rules! host {
    ($ui:expr, $slots:expr) => {{
        use $crate::code_edit::editor::{Mods, Rect, RowSpan};
        use $crate::slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};

        fn model<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
            ModelRc::new(VecModel::from_iter(items))
        }
        fn rects(rects: Vec<Rect>) -> ModelRc<SelRect> {
            model(rects.into_iter().map(|r| SelRect {
                row: r.row as i32,
                col: r.col as i32,
                len: r.len as i32,
            }))
        }
        fn spans(spans: Vec<RowSpan>) -> ModelRc<Span> {
            model(spans.into_iter().map(|s| Span {
                row: s.row as i32,
                col: s.col as i32,
                text: s.text.into(),
                role: s.role as i32,
                emoji: s.emoji,
            }))
        }

        let ui = $ui;
        let slots: usize = $slots;
        let views = ::std::rc::Rc::new(VecModel::<EditorView>::from_iter(
            (0..slots).map(|_| EditorView::default()),
        ));
        let global = ui.global::<EditorHost>();
        global.set_views(views.clone().into());
        let host = $crate::host::Host::new(slots, move |slot, view| {
            let f = view.frame;
            views.set_row_data(
                slot,
                EditorView {
                    total_rows: f.total_rows as i32,
                    max_cols: f.max_cols as i32,
                    spans: spans(f.spans),
                    marks: spans(f.marks),
                    tab_marks: rects(f.tabs),
                    selection: rects(f.selection),
                    carets: rects(f.carets),
                    brackets: rects(f.brackets),
                    gutter_rows: model(f.gutter.into_iter().map(|(row, line)| GutterRow {
                        row: row as i32,
                        line: line as i32,
                    })),
                    gutter_digits: f.gutter_digits as i32,
                    caret_row: f.caret_row as i32,
                    caret_col: f.caret_col as i32,
                    caret_line: view.caret_line as i32,
                    has_selection: view.has_selection,
                    completions: model(view.completions.into_iter().map(SharedString::from)),
                    reveal: view.reveal,
                    focus: view.focus,
                    top: view.top,
                    clip_count: view.clip_count,
                    clip: view.clip.into(),
                    spoken: view.spoken.into(),
                },
            );
        });
        let h = host.clone();
        global.on_key(move |slot, text, ctrl, shift, alt| {
            let reply = h.key(slot as usize, &text, Mods { ctrl, shift, alt });
            KeyReply {
                handled: reply.handled,
                paste: reply.paste,
                copy: reply.copy.is_some(),
                text: reply.copy.unwrap_or_default().into(),
            }
        });
        let h = host.clone();
        global.on_typed(move |slot, text| h.typed(slot as usize, &text));
        let h = host.clone();
        global.on_mouse(move |slot, kind, row, col, shift| {
            h.mouse(slot as usize, kind, row.max(0) as usize, col.max(0) as usize, shift)
        });
        let h = host.clone();
        global.on_layout(move |slot, first, rows, cols, wrap, numbers| {
            let size = |n: i32| n.max(0) as usize;
            h.layout(slot as usize, size(first), size(rows), size(cols), wrap, numbers)
        });
        let h = host.clone();
        global.on_action(move |slot, name| h.action(slot as usize, &name));
        let h = host.clone();
        global.on_pick(move |slot, index| h.pick(slot as usize, index.max(0) as usize));
        let h = host.clone();
        global.on_dismiss(move |slot| h.set_completions(slot as usize, Vec::new()));
        let h = host.clone();
        global.on_grammars_ready(move || h.grammars_loaded());
        let weak = ui.as_weak();
        $crate::code_edit::highlight::load_in_background(move || {
            let _ = weak.upgrade_in_event_loop(|ui| ui.global::<EditorHost>().invoke_grammars_ready());
        });
        host
    }};
}
