//! Several editors in one app, for screens that Rust cannot reach by property. Each editor is a slot: the UI says
//! which slot an event comes from and draws the `View` published for it. Nothing here knows the app's generated
//! types; the `host!` macro binds them.
use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use code_edit::editor::{Editor, Frame, FrameOpts, Mods};

use crate::keys::{Clipboard, KeyOutcome, handle_key};

/// Two presses this close in time and place are a double click (and a third one a triple click).
const MULTI_CLICK: Duration = Duration::from_millis(400);
/// shortcut: a screen reader gets no text over this size, as it would be copied on every key.
const SPOKEN_TEXT: usize = 64 * 1024;

/// What the app is told. Sent after the host is done with the editor, so the app may call back into it.
#[derive(PartialEq, Eq, Debug)]
pub enum Event {
    /// The person changed the text.
    Changed,
    /// Ctrl+Space: offer completions.
    Complete,
    /// A completion was picked, by its place in the list given to `set_completions`.
    Pick(usize),
    /// A menu action of the UI, also the ones the editor has no use for.
    Action(String),
}

/// What a key asks of the surface that sent it.
#[derive(Default, PartialEq, Eq, Debug)]
pub struct Reply {
    pub handled: bool,
    pub paste: bool,
    pub copy: Option<String>,
}

/// All a surface shows of one editor. The counters ask for something once each time they change.
pub struct View {
    pub frame: Frame,
    pub caret_line: usize,
    pub has_selection: bool,
    pub completions: Vec<String>,
    /// Scroll the caret into view.
    pub reveal: i32,
    /// Take the keyboard.
    pub focus: i32,
    /// Scroll back to the top: another text was loaded.
    pub top: i32,
    /// Put `clip` on the clipboard.
    pub clip_count: i32,
    pub clip: String,
    /// The whole text, for a screen reader.
    pub spoken: String,
}

struct Slot {
    editor: Editor,
    first_row: usize,
    visible_rows: usize,
    wrap: bool,
    line_numbers: bool,
    completions: Vec<String>,
    reveal: i32,
    focus: i32,
    top: i32,
    clip_count: i32,
    clip: String,
    /// Where and when the last press was, and how many clicks it made.
    press: Option<(Instant, usize, usize, u8)>,
}

impl Slot {
    fn new() -> Self {
        Self {
            editor: Editor::new("", 80),
            first_row: 0,
            // Until the surface says its height: a screen's worth, so the first frame is not empty.
            visible_rows: 40,
            wrap: true,
            line_numbers: false,
            completions: Vec::new(),
            reveal: 0,
            focus: 0,
            top: 0,
            clip_count: 0,
            clip: String::new(),
            press: None,
        }
    }

    fn view(&mut self) -> View {
        let opts = FrameOpts {
            ligatures: false,
            wrap: self.wrap,
            line_numbers: self.line_numbers,
            ..FrameOpts::default()
        };
        let frame = self.editor.frame(self.first_row, self.visible_rows, &opts);
        let text = self.editor.buf.text();
        View {
            frame,
            caret_line: self.editor.line_col().0,
            has_selection: self.editor.buf.selection().is_some(),
            completions: self.completions.clone(),
            reveal: self.reveal,
            focus: self.focus,
            top: self.top,
            clip_count: self.clip_count,
            clip: self.clip.clone(),
            spoken: if text.len() <= SPOKEN_TEXT {
                text.to_string()
            } else {
                String::new()
            },
        }
    }
}

type Publish = Box<dyn Fn(usize, View)>;
type Listen = Rc<dyn Fn(&Host, usize, Event)>;

pub struct Host {
    slots: Vec<RefCell<Slot>>,
    publish: Publish,
    listen: RefCell<Listen>,
}

impl Host {
    /// `slots` editors, each shown through `publish`. Use `host!` to get one wired to an app's UI.
    pub fn new(slots: usize, publish: impl Fn(usize, View) + 'static) -> Rc<Self> {
        let host = Rc::new(Self {
            slots: (0..slots).map(|_| RefCell::new(Slot::new())).collect(),
            publish: Box::new(publish),
            listen: RefCell::new(Rc::new(|_, _, _| {})),
        });
        (0..slots).for_each(|slot| host.refresh(slot));
        host
    }

    /// Who is told what the person does. One listener: a second call replaces it.
    pub fn listen(&self, listen: impl Fn(&Host, usize, Event) + 'static) {
        *self.listen.borrow_mut() = Rc::new(listen);
    }

    fn emit(&self, slot: usize, event: Event) {
        let listen = self.listen.borrow().clone();
        listen(self, slot, event);
    }

    pub fn refresh(&self, slot: usize) {
        let Some(cell) = self.slots.get(slot) else { return };
        let view = cell.borrow_mut().view();
        (self.publish)(slot, view);
    }

    /// Runs `change` on a slot, publishes it, and says whether the text is another one after it.
    fn with<T: Default>(&self, slot: usize, change: impl FnOnce(&mut Slot) -> T) -> (T, bool) {
        let Some(cell) = self.slots.get(slot) else {
            return (T::default(), false);
        };
        let (out, changed) = {
            let s = &mut *cell.borrow_mut();
            let revision = s.editor.buf.revision();
            let out = change(s);
            (out, s.editor.buf.revision() != revision)
        };
        self.refresh(slot);
        (out, changed)
    }

    /// Like `with`, for what the person did: the app hears of a changed text.
    fn edit<T: Default>(&self, slot: usize, change: impl FnOnce(&mut Slot) -> T) -> T {
        let (out, changed) = self.with(slot, change);
        if changed {
            self.emit(slot, Event::Changed);
        }
        out
    }

    pub fn text(&self, slot: usize) -> String {
        let text = |s: &RefCell<Slot>| s.borrow().editor.buf.text().to_string();
        self.slots.get(slot).map_or_else(String::new, text)
    }

    /// The byte offset of the caret.
    pub fn cursor(&self, slot: usize) -> usize {
        self.slots.get(slot).map_or(0, |s| s.borrow().editor.buf.cursor())
    }

    /// Loads another text: no undo into the one before, and the view goes back to the top. Not told to the listener.
    pub fn set_text(&self, slot: usize, text: &str) {
        self.with(slot, |s| {
            s.editor.load(text);
            s.completions.clear();
            s.top += 1;
        });
    }

    /// The grammar of the file `name` ("body.json", "a.xml"; "" for plain text).
    pub fn set_language(&self, slot: usize, name: &str) {
        if self.slots.get(slot).is_none_or(|s| s.borrow().editor.name() == name) {
            return;
        }
        self.with(slot, |s| {
            // `set_name` goes back to the file kind's indent: keep the one the app chose.
            let chosen = (s.editor.buf.tabs, s.editor.buf.indent_size);
            s.editor.set_name(name);
            if chosen.1.is_some() {
                s.editor.buf.tabs = chosen.0;
                s.editor.set_indent(chosen.1, None);
            }
        });
    }

    pub fn set_indent(&self, slot: usize, spaces: usize) {
        let set = (Some(false), Some(spaces));
        let same = |s: &RefCell<Slot>| (s.borrow().editor.buf.tabs, s.borrow().editor.buf.indent_size) == set;
        if self.slots.get(slot).is_none_or(same) {
            return;
        }
        self.with(slot, |s| {
            s.editor.buf.tabs = set.0;
            s.editor.set_indent(set.1, None);
        });
    }

    pub fn set_read_only(&self, slot: usize, read_only: bool) {
        let same = |s: &RefCell<Slot>| s.borrow().editor.buf.read_only == read_only;
        if self.slots.get(slot).is_none_or(same) {
            return;
        }
        self.with(slot, |s| s.editor.buf.read_only = read_only);
    }

    /// Replaces the text as one undo step, with the caret at `caret`: for formatting and completion. The listener
    /// hears of it. Nothing happens in a read-only slot.
    pub fn replace(&self, slot: usize, text: &str, caret: usize) {
        self.edit(slot, |s| {
            if s.editor.buf.read_only {
                return;
            }
            if s.editor.buf.text() != text {
                s.editor.replace_all_text(text);
            }
            let mut caret = caret.min(s.editor.buf.text().len());
            while !s.editor.buf.text().is_char_boundary(caret) {
                caret -= 1;
            }
            s.editor.buf.set_cursor(caret, false);
            s.reveal += 1;
        });
    }

    /// Selects bytes of the text and shows them; offsets past the end or inside a character are moved back.
    pub fn select(&self, slot: usize, range: Range<usize>) {
        self.with(slot, |s| {
            let text = s.editor.buf.text();
            let snap = |mut at: usize| {
                at = at.min(text.len());
                while !text.is_char_boundary(at) {
                    at -= 1;
                }
                at
            };
            let range = snap(range.start)..snap(range.end);
            s.editor.buf.select(range);
            s.reveal += 1;
        });
    }

    /// Puts `text` on the clipboard and selects the editor's whole text, to show what was copied. The app passes the
    /// text so that it is the one it loaded, with its own line breaks.
    pub fn copy(&self, slot: usize, text: &str) {
        self.with(slot, |s| {
            s.editor.buf.select_all();
            s.clip = text.to_string();
            s.clip_count += 1;
        });
    }

    pub fn focus(&self, slot: usize) {
        self.with(slot, |s| s.focus += 1);
    }

    pub fn set_completions(&self, slot: usize, completions: Vec<String>) {
        self.with(slot, |s| s.completions = completions);
    }

    /// The grammars have loaded (see `code_edit::highlight::load_in_background`): color the texts.
    pub fn grammars_loaded(&self) {
        for slot in 0..self.slots.len() {
            self.with(slot, |s| s.editor.grammars_loaded());
        }
    }

    pub fn key(&self, slot: usize, text: &str, mods: Mods) -> Reply {
        if mods.ctrl && !mods.alt && text == " " {
            self.emit(slot, Event::Complete);
            return Reply {
                handled: true,
                ..Reply::default()
            };
        }
        self.edit(slot, |s| match handle_key(&mut s.editor, text, mods, s.visible_rows) {
            KeyOutcome::Ignored => Reply::default(),
            KeyOutcome::Used { clipboard, .. } => {
                // The caret may have left what was being completed.
                s.completions.clear();
                let paste = clipboard == Some(Clipboard::Paste);
                s.reveal += 1;
                Reply {
                    handled: true,
                    paste,
                    copy: match clipboard {
                        Some(Clipboard::Copy(text)) => Some(text),
                        _ => None,
                    },
                }
            }
        })
    }

    pub fn typed(&self, slot: usize, text: &str) {
        self.edit(slot, |s| {
            s.editor.insert(text);
            s.reveal += 1;
        });
    }

    /// `kind` as `editor.slint` reports it: 0 press, 1 drag, 4 Alt+press.
    pub fn mouse(&self, slot: usize, kind: i32, row: usize, col: usize, shift: bool) {
        if !matches!(kind, 0 | 1 | 4) {
            return;
        }
        self.edit(slot, |s| {
            match kind {
                0 => {
                    let clicks = match s.press {
                        Some((at, r, c, n)) if at.elapsed() < MULTI_CLICK && (r, c) == (row, col) && n < 3 => n + 1,
                        _ => 1,
                    };
                    s.press = Some((Instant::now(), row, col, clicks));
                    s.completions.clear();
                    s.editor.press(row, col, shift, clicks);
                }
                1 => s.editor.drag(row, col),
                _ => s.editor.press_alt(row, col),
            }
            s.reveal += 1;
        });
    }

    /// The surface's size and scroll position, in rows and columns.
    pub fn layout(&self, slot: usize, first_row: usize, rows: usize, cols: usize, wrap: bool, line_numbers: bool) {
        self.with(slot, |s| {
            (s.first_row, s.visible_rows) = (first_row, rows);
            (s.wrap, s.line_numbers) = (wrap, line_numbers);
            s.editor.set_cols(cols);
        });
    }

    pub fn action(&self, slot: usize, name: &str) {
        self.edit(slot, |s| s.editor.action(name));
        self.emit(slot, Event::Action(name.to_string()));
    }

    pub fn pick(&self, slot: usize, index: usize) {
        self.emit(slot, Event::Pick(index));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::Key as SlintKey;
    use std::cell::Cell;

    type Heard = Rc<RefCell<Vec<(usize, Event)>>>;

    fn host() -> (Rc<Host>, Heard) {
        let host = Host::new(2, |_, _| {});
        let heard = Rc::new(RefCell::new(Vec::new()));
        let to = heard.clone();
        host.listen(move |_, slot, event| to.borrow_mut().push((slot, event)));
        (host, heard)
    }

    fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            ..Mods::default()
        }
    }

    #[test]
    fn what_the_person_does_is_heard_and_what_the_app_loads_is_not() {
        let (host, heard) = host();
        host.set_text(0, "abc");
        host.set_text(9, "no such slot");
        assert!(heard.borrow().is_empty());
        host.typed(1, "x");
        assert_eq!((host.text(0), host.text(1)), ("abc".into(), "x".into()));
        assert_eq!(*heard.borrow(), [(1, Event::Changed)]);
        // Undo does not reach a text loaded before.
        host.set_text(1, "new");
        assert!(host.key(1, "z", ctrl()).handled);
        assert_eq!(host.text(1), "new");
    }

    #[test]
    fn keys_ask_the_surface_for_the_clipboard() {
        let (host, heard) = host();
        host.set_text(0, "one two");
        host.select(0, 0..3);
        assert_eq!(host.key(0, "c", ctrl()).copy.as_deref(), Some("one"));
        assert!(host.key(0, "v", ctrl()).paste);
        assert!(heard.borrow().is_empty());
        assert_eq!(host.key(0, "x", ctrl()).copy.as_deref(), Some("one"));
        let tab = String::from(char::from(SlintKey::Tab));
        assert!(host.key(0, &tab, Mods::default()).handled);
        assert_eq!(*heard.borrow(), [(0, Event::Changed), (0, Event::Changed)]);
        assert_eq!(host.key(0, "a", Mods::default()), Reply::default());
        assert!(host.key(0, " ", ctrl()).handled);
        assert_eq!(heard.borrow().last(), Some(&(0, Event::Complete)));
    }

    #[test]
    fn a_read_only_slot_keeps_its_text() {
        let (host, heard) = host();
        host.set_text(0, "{}");
        host.set_read_only(0, true);
        host.typed(0, "x");
        host.replace(0, "other", 0);
        host.set_text(0, "[é]");
        host.select(0, 2..99);
        assert_eq!(host.text(0), "[é]");
        assert!(heard.borrow().is_empty());
        assert_eq!(host.key(0, "c", ctrl()).copy.as_deref(), Some("é]"));
    }

    #[test]
    fn the_indent_survives_a_change_of_language() {
        let (host, _) = host();
        let tab = String::from(char::from(SlintKey::Tab));
        host.set_indent(0, 2);
        host.set_language(0, "a.json");
        // Also over a text that is indented with tabs.
        host.set_text(0, "\ta\n");
        host.select(0, 3..3);
        host.key(0, &tab, Mods::default());
        assert_eq!(host.text(0), "\ta\n  ");
        host.set_language(0, "a.xml");
        host.key(0, &tab, Mods::default());
        assert_eq!(host.text(0), "\ta\n    ");
    }

    #[test]
    fn the_listener_may_call_back() {
        let (host, _) = host();
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        host.listen(move |host, slot, _| {
            count.set(count.get() + 1);
            host.set_completions(slot, vec![host.text(slot)]);
        });
        host.typed(0, "{{");
        assert_eq!(calls.get(), 1);
    }
}
