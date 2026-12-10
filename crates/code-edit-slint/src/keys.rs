//! What Slint's key events mean to the editor.
use code_edit::editor::{Editor, Key, Mods, Shortcut, Step};
use slint::platform::Key as SlintKey;

/// A key that is not text, and whether Shift is implied (Backtab).
pub fn special_key(text: &str) -> Option<(Key, bool)> {
    let mut chars = text.chars();
    let c = chars.next().filter(|_| chars.as_str().is_empty())?;
    let is = |k: SlintKey| c == char::from(k);
    let key = if is(SlintKey::LeftArrow) {
        Key::Left
    } else if is(SlintKey::RightArrow) {
        Key::Right
    } else if is(SlintKey::UpArrow) {
        Key::Up
    } else if is(SlintKey::DownArrow) {
        Key::Down
    } else if is(SlintKey::Home) {
        Key::Home
    } else if is(SlintKey::End) {
        Key::End
    } else if is(SlintKey::PageUp) {
        Key::PageUp
    } else if is(SlintKey::PageDown) {
        Key::PageDown
    } else if is(SlintKey::Backspace) {
        Key::Backspace
    } else if is(SlintKey::Delete) {
        Key::Delete
    } else if is(SlintKey::Return) {
        Key::Enter
    } else if is(SlintKey::Tab) {
        Key::Tab
    } else if is(SlintKey::Backtab) {
        return Some((Key::Tab, true));
    } else {
        return None;
    };
    Some((key, false))
}

/// The letter of a Ctrl+letter, lower case. Some platforms report it as a control code (Ctrl+A is U+0001).
pub fn ctrl_letter(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let c = chars.next().filter(|_| chars.as_str().is_empty())?;
    // A modifier pressed alone arrives in the same range: right Control would read as V and paste.
    use SlintKey::{Alt, AltGr, CapsLock, Control, ControlR, Meta, MetaR, Shift, ShiftR};
    if [Shift, ShiftR, Control, ControlR, Alt, AltGr, CapsLock, Meta, MetaR]
        .map(char::from)
        .contains(&c)
    {
        return None;
    }
    match c {
        '\u{1}'..='\u{1a}' => Some((b'a' + c as u8 - 1) as char),
        c if c.is_alphabetic() => c.to_lowercase().next(),
        _ => None,
    }
}

/// What the window has to do with the clipboard after a key, which only it can reach.
#[derive(PartialEq, Eq, Debug)]
pub enum Clipboard {
    Copy(String),
    /// Paste into the editor's input; the text comes back as typed text.
    Paste,
}

pub enum KeyOutcome {
    /// Not the editor's: let the key through (a letter reaches the input as text).
    Ignored,
    Used {
        /// What a macro would record. A paste records nothing here, only when its text arrives.
        step: Option<Step>,
        clipboard: Option<Clipboard>,
    },
}

/// Hands a key press that may not be text to the editor.
pub fn handle_key(editor: &mut Editor, text: &str, mut mods: Mods, page_rows: usize) -> KeyOutcome {
    let used = |step| KeyOutcome::Used { step, clipboard: None };
    if text.starts_with(char::from(SlintKey::Escape)) && !mods.ctrl && !mods.alt {
        if !editor.single_caret() {
            return KeyOutcome::Ignored;
        }
        return used(Some(Step::Action("single-caret".into())));
    }
    if let Some((key, implied_shift)) = special_key(text) {
        mods.shift |= implied_shift;
        if !editor.key(key, mods, page_rows) {
            return KeyOutcome::Ignored;
        }
        return used(Some(Step::Key(key, mods)));
    }
    // The older clipboard keys. Left to the input, Shift+Insert pastes the mouse selection on X11, not the clipboard.
    let insert = text.starts_with(char::from(SlintKey::Insert));
    let letter = match (mods.ctrl, mods.shift, mods.alt) {
        (false, true, false) if insert => Some('v'),
        (true, false, false) if insert => Some('c'),
        (true, _, false) if text == "/" => Some('/'),
        (true, _, false) => ctrl_letter(text),
        _ => None,
    };
    let Some(letter) = letter else {
        return KeyOutcome::Ignored;
    };
    let shift = mods.shift && !insert;
    let step = Some(Step::Shortcut(letter, shift));
    match editor.shortcut(letter, shift) {
        Shortcut::Ignored => KeyOutcome::Ignored,
        Shortcut::Handled => used(step),
        Shortcut::Copy(s) => KeyOutcome::Used {
            step,
            clipboard: Some(Clipboard::Copy(s)),
        },
        Shortcut::Paste => KeyOutcome::Used {
            step: None,
            clipboard: Some(Clipboard::Paste),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_letters_arrive_as_a_letter_or_as_a_control_code() {
        assert_eq!(ctrl_letter("v"), Some('v'));
        assert_eq!(ctrl_letter("V"), Some('v'));
        assert_eq!(ctrl_letter("\u{1}"), Some('a'));
        assert_eq!(ctrl_letter("\u{1a}"), Some('z'));
        assert_eq!(ctrl_letter("1"), None);
        assert_eq!(ctrl_letter("ab"), None);
        // A modifier on its own is not a letter.
        for key in [SlintKey::Shift, SlintKey::Control, SlintKey::ControlR, SlintKey::Meta] {
            assert_eq!(ctrl_letter(&String::from(char::from(key))), None);
        }
    }

    #[test]
    fn insert_pastes_with_shift_and_copies_with_ctrl() {
        let mut e = Editor::new("one", 80);
        let insert = String::from(char::from(SlintKey::Insert));
        let mods = |ctrl, shift| Mods {
            ctrl,
            shift,
            alt: false,
        };
        let clipboard = |e: &mut Editor, ctrl, shift| match handle_key(e, &insert, mods(ctrl, shift), 10) {
            KeyOutcome::Used { clipboard, .. } => clipboard,
            KeyOutcome::Ignored => None,
        };
        assert_eq!(clipboard(&mut e, false, true), Some(Clipboard::Paste));
        assert_eq!(clipboard(&mut e, true, false), Some(Clipboard::Copy("one".into())));
        assert_eq!(clipboard(&mut e, false, false), None);
    }

    #[test]
    fn slint_keys_map_to_editor_keys_and_shift_tab_implies_shift() {
        assert_eq!(
            special_key(&String::from(char::from(SlintKey::LeftArrow))),
            Some((Key::Left, false))
        );
        assert_eq!(
            special_key(&String::from(char::from(SlintKey::Backtab))),
            Some((Key::Tab, true))
        );
        assert_eq!(
            special_key(&String::from(char::from(SlintKey::Return))),
            Some((Key::Enter, false))
        );
        // Text is not a key: it goes to the hidden input.
        assert_eq!(special_key("a"), None);
        assert_eq!(special_key("ab"), None);
        assert_eq!(special_key(""), None);
    }
}
